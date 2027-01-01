// SPDX-License-Identifier: GPL-3.0-or-later
//! Downloading a forecast from NOAA NOMADS or grib.bosun.io, keeping it and
//! putting it on the chart.
//!
//! # Order of work
//!
//! 1. The request is checked (`sources::plan`), and its size estimated. Above
//!    `ask_above_mb` the job needs `confirmed` or answers `needs-confirm`.
//! 2. grib.bosun.io: `/models` says which run is the latest. A run that is
//!    not newer than the one saved means nothing is fetched.
//!    NOMADS: the newest cycle, then the one before it if the newest is not
//!    posted yet.
//! 3. One file at a time is fetched into the data folder under the flat name
//!    `dl-<dataset>-<n>`, checked (`GRIB`), and moved to
//!    `datasets/<dataset>/<n>.grib`. A cut download leaves those files; a
//!    second run fetches only the ones missing.
//! 4. When all are there they are joined into `file.grib`, decoded together
//!    (rain is differenced across steps, so the steps cannot be read apart),
//!    saved as `grids.bin` and put on the chart under the new dataset id.
//!
//! Nothing that is saved or on the chart is touched before step 4, and step
//! 4 only adds: a failed or stopped download never takes a forecast away.
//!
//! The job answers with a [`DownloadResult`], as JSON text. Every text the
//! person may see is a short phrase.

use crate::datasets::{
    self, Bad, DatasetIndex, DatasetWriter, Fnv, GRIB_UNPACK_LIMIT, LeftOut, Listing,
    MAX_FILE_BYTES, MB, NewDataset, Offer, SavedRequest, SavedState, part_number, part_path,
    put_on_chart,
};
use crate::grids;
use crate::offers;
use crate::publish::{self, Clock, FieldSink, Publisher, UnitInfo, Unplaced};
use crate::store::{self, Appender, Store, StoreError};
use dhruva_plugin_sdk::prelude::{HostError, Value};
use serde::Serialize;
use sources::{
    Area as GeoBox, Catalogue, Fetch, Group, Model, ParamSet, PlanError, ReplyError, Request,
    RunInfo, Server, check_reply, estimate_bytes, is_web_page, latest_run, nomads_cycle, plan,
};

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::OnceLock;

/// NOMADS is asked at most once a second (half of what it allows).
pub const NOMADS_GAP_MS: u64 = 1000;
/// How much of a reply is read to check it (enough for an HTML `<title>`).
const HEAD_BYTES: u32 = 2048;
/// The waits before a request that got no answer is made again: a download is
/// up to hundreds of requests, and one lost on the way must not end it.
const RETRY_WAITS_MS: [u64; 2] = [2000, 5000];
/// The model the panel offers when a community server fails.
pub const GFS_MODEL: &str = "gfs";

pub fn catalogue() -> &'static Catalogue {
    static CAT: OnceLock<Catalogue> = OnceLock::new();
    CAT.get_or_init(Catalogue::builtin)
}

/// How the person knows a server.
fn label(server: Server) -> &'static str {
    match server {
        Server::Nomads => "NOAA",
        Server::Bosun => "grib.bosun.io",
    }
}

// ---------------------------------------------------------------- the host, as small traits

/// Why a request got no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// The folder has no room for the reply.
    NoRoom,
    /// A reply into memory was bigger than the engine passes on.
    TooLarge,
    /// The plugin may not use the network (the person turned it off).
    NotAllowed,
    /// There is no internet.
    Offline,
    /// It took too long.
    TimedOut,
    /// No answer, or the engine refused. The words are for logs.
    Failed(String),
}

/// A net failure, by its case alone: any words with it are for logs. Into a
/// file, "too large" is the storage quota; into memory it is the reply.
pub fn net_error(e: HostError, to_file: bool) -> NetError {
    match e {
        HostError::Offline => NetError::Offline,
        HostError::TimedOut => NetError::TimedOut,
        HostError::NoRoom => NetError::NoRoom,
        HostError::TooLarge if to_file => NetError::NoRoom,
        HostError::TooLarge => NetError::TooLarge,
        HostError::NotAllowed => NetError::NotAllowed,
        other => NetError::Failed(format!("{other:?}")),
    }
}

/// The network, as far as downloads use it.
pub trait Net {
    /// GET, the body going to the file `to_file` in the data folder (flat
    /// name). Gives the status. A reply that is not 2xx leaves no file and
    /// its body is lost (as in the engine).
    fn get_to_file(&mut self, url: &str, to_file: &str) -> Result<u16, NetError>;
    /// GET into memory, for small replies only.
    fn get(&mut self, url: &str) -> Result<(u16, Vec<u8>), NetError>;
}

/// Spaces out requests to a server that asks for it.
pub trait Pacer {
    /// Called before every request to NOMADS: returns when it may go.
    fn pace(&mut self);
    /// Waits this long, before a request that got no answer is made again.
    fn rest(&mut self, ms: u64);
}

/// A [`Pacer`] that lets requests start at least `gap_ms` apart.
pub struct GapPacer<'a> {
    clock: &'a dyn Clock,
    sleep: &'a dyn Fn(u64),
    gap_ms: u64,
    last: Option<u64>,
}

impl<'a> GapPacer<'a> {
    pub fn new(clock: &'a dyn Clock, sleep: &'a dyn Fn(u64), gap_ms: u64) -> GapPacer<'a> {
        GapPacer {
            clock,
            sleep,
            gap_ms,
            last: None,
        }
    }
}

impl GapPacer<'_> {
    /// A pacer that knows when the last request of an earlier job started
    /// (on the same clock): the first request of this job waits for it too.
    #[must_use]
    pub fn after(mut self, last_start_ms: Option<u64>) -> Self {
        self.last = last_start_ms;
        self
    }

    /// When the last request started, on the clock.
    pub fn last_start_ms(&self) -> Option<u64> {
        self.last
    }
}

impl Pacer for GapPacer<'_> {
    fn pace(&mut self) {
        let now = self.clock.now_ms();
        if let Some(last) = self.last {
            let due = last.saturating_add(self.gap_ms);
            if now < due {
                (self.sleep)(due - now);
            }
        }
        self.last = Some(self.clock.now_ms());
    }

    fn rest(&mut self, ms: u64) {
        (self.sleep)(ms);
    }
}

/// The job this download runs in.
pub trait Job {
    fn is_cancelled(&self) -> bool;
    fn progress(&self, fraction: Option<f32>, text: &str);
}

/// Everything a download works with.
pub struct Deps<'a, S: Store, F: FieldSink> {
    pub store: &'a S,
    pub sink: &'a mut F,
    pub clock: &'a dyn Clock,
    pub net: &'a mut dyn Net,
    pub pacer: &'a mut dyn Pacer,
    pub job: &'a dyn Job,
    /// Fields still waiting to go on the chart; a finished download goes in.
    pub backlog: &'a mut Publisher,
}

/// What a download needs to know about now and the settings.
pub struct DownloadCtx<'a> {
    /// UTC ms now.
    pub wall_ms: i64,
    pub keep_mb: f64,
    pub ask_above_mb: f64,
    /// Datasets on the chart now.
    pub on_chart: &'a BTreeSet<String>,
}

// ---------------------------------------------------------------- the job's arguments

/// What the person asked for (the job's arguments).
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadArgs {
    pub model: String,
    /// The box; `None` with `around_route`, until the plugin has worked it out.
    pub area: Option<GeoBox>,
    pub around_route: bool,
    pub days: u32,
    pub step_h: u32,
    /// NOAA only.
    pub params: ParamSet,
    pub confirmed: bool,
    /// A run to fetch (`YYYYMMDDHH`): for resuming one that was cut short,
    /// whichever cycle it was.
    pub run: Option<String>,
}

fn arg<'a>(args: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    args.iter().find(|(n, _)| n == name).map(|(_, v)| v)
}

fn number(args: &[(String, Value)], name: &str) -> Result<Option<f64>, String> {
    match arg(args, name) {
        None => Ok(None),
        Some(Value::Float(f)) if f.is_finite() => Ok(Some(*f)),
        Some(Value::Int(i)) => Ok(Some(*i as f64)),
        Some(_) => Err(format!("{name}: number needed")),
    }
}

fn whole(args: &[(String, Value)], name: &str, default: u32) -> Result<u32, String> {
    match number(args, name)? {
        None => Ok(default),
        Some(n) if n >= 1.0 && n <= f64::from(u32::MAX) && n.fract() == 0.0 => Ok(n as u32),
        Some(_) => Err(format!("{name}: whole number needed")),
    }
}

/// Reads the job's arguments: `model` (text), `west`, `south`, `east`,
/// `north` (numbers) or `around_route` (bool), `days`, `step_h` (whole
/// numbers), `params` (text: some of `gust,pressure,waves,rain`; all when
/// left out; NOAA only), `confirmed` (bool), `run` (text, `YYYYMMDDHH`).
pub fn parse_args(args: &[(String, Value)]) -> Result<DownloadArgs, String> {
    let model = match arg(args, "model") {
        Some(Value::Text(t)) if !t.trim().is_empty() => t.trim().to_string(),
        _ => return Err("Model needed".to_string()),
    };
    let around_route = matches!(arg(args, "around_route"), Some(Value::Bool(true)));
    let area = if around_route {
        None
    } else {
        let side = |name: &str| number(args, name)?.ok_or_else(|| format!("{name} needed"));
        Some(GeoBox {
            south: side("south")?,
            north: side("north")?,
            west: side("west")?,
            east: side("east")?,
        })
    };
    let params = match arg(args, "params") {
        None => ParamSet::default(),
        Some(Value::Text(t)) => {
            let mut p = ParamSet {
                gust: false,
                pressure: false,
                waves: false,
                rain: false,
            };
            for word in t.split(',').map(str::trim).filter(|w| !w.is_empty()) {
                match word {
                    "wind" => {}
                    "gust" => p.gust = true,
                    "pressure" => p.pressure = true,
                    "waves" => p.waves = true,
                    "rain" => p.rain = true,
                    other => return Err(format!("{UNKNOWN_PARAMETER}: {other}")),
                }
            }
            p
        }
        Some(_) => return Err("params: text needed".to_string()),
    };
    let confirmed = matches!(arg(args, "confirmed"), Some(Value::Bool(true)));
    let run = match arg(args, "run") {
        None => None,
        Some(Value::Text(t)) if RunInfo::from_ymdh(t).is_some() => Some(t.trim().to_string()),
        Some(_) => return Err("run: like 2026122100".to_string()),
    };
    Ok(DownloadArgs {
        model,
        area,
        around_route,
        days: whole(args, "days", 5)?,
        step_h: whole(args, "step_h", 3)?,
        params,
        confirmed,
        run,
    })
}

// ---------------------------------------------------------------- names

/// The `source` text of a model's fields: stable per model, with the licence
/// wording the provider asks for. The app shows the newest run of each source.
pub fn source_text(m: &Model) -> String {
    let title = short_title(m);
    // "ECMWF IFS, CC BY 4.0, via grib.bosun.io, community server, best effort"
    // is shown as "ECMWF IFS, CC BY 4.0 · via grib.bosun.io".
    let licence = m
        .licence_text
        .split(", via ")
        .next()
        .unwrap_or(&m.licence_text);
    // The provider is not said twice: "ECMWF IFS 0.25° · ECMWF IFS, CC BY"
    // is "ECMWF IFS 0.25° · ECMWF, CC BY".
    let licence = match licence.split_once(", ") {
        Some((who, rest)) if title.starts_with(who) && who.contains(' ') => {
            let first = who.split(' ').next().unwrap_or(who);
            format!("{first}, {rest}")
        }
        _ => licence.to_string(),
    };
    let mut s = format!("{title} · {licence}");
    if m.server == Server::Bosun {
        s.push_str(" · via grib.bosun.io");
    }
    s.chars().take(100).collect()
}

/// The model's title without a note in brackets ("GFS 0.25° (NOAA)").
fn short_title(m: &Model) -> &str {
    match m.title.split_once(" (") {
        Some((head, _)) => head,
        None => m.title.as_str(),
    }
}

/// The job's `params` argument for what is asked besides wind.
pub fn params_text(p: &ParamSet) -> String {
    let v: Vec<&str> = [
        (p.gust, "gust"),
        (p.pressure, "pressure"),
        (p.waves, "waves"),
        (p.rain, "rain"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    if v.is_empty() {
        "wind".to_string()
    } else {
        v.join(",")
    }
}

/// 8 hex digits for what the request asks for besides the model and run:
/// the area, the length, and for NOAA the step and the parameters.
pub fn request_hash(m: &Model, req: &Request) -> String {
    let a = &req.area;
    // "m1": asked for with a margin. Parts fetched without it are of another
    // grid and must not be joined with these.
    let mut text = format!(
        "m1|{:.3},{:.3},{:.3},{:.3}|{}h",
        a.south, a.north, a.west, a.east, req.hours
    );
    if m.server == Server::Nomads {
        let p = &req.params;
        text.push_str(&format!(
            "|{}|g{}p{}w{}r{}",
            req.step_h,
            u8::from(p.gust),
            u8::from(p.pressure),
            u8::from(p.waves),
            u8::from(p.rain)
        ));
    }
    let mut h = Fnv::default();
    h.update(text.as_bytes());
    h.short_hex()
}

/// `<model>-<yyyymmddhh>-<8 hex of the request>`.
pub fn dataset_id(m: &Model, run: &RunInfo, req: &Request) -> String {
    format!(
        "{}-{}{:02}-{}",
        m.id,
        run.date_ymd(),
        run.hour(),
        request_hash(m, req)
    )
}

fn run_text(run: &RunInfo) -> String {
    format!("{}{:02}", run.date_ymd(), run.hour())
}

// ---------------------------------------------------------------- the answer

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Done,
    NeedsConfirm,
    UpToDate,
    Stopped,
    Failed,
}

/// What the `download` job answers, as JSON text. The panel reads it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DownloadResult {
    pub status: Status,
    pub dataset: Option<String>,
    /// The model's name.
    pub name: Option<String>,
    /// The server asked: `grib.bosun.io` or `nomads.ncep.noaa.gov`.
    pub source: Option<String>,
    /// The run, `YYYYMMDDHH`: give it back as `run` to resume.
    pub run: Option<String>,
    /// `needs-confirm`: about how big the download is.
    pub size_mb: Option<f64>,
    /// `stopped` and `failed`: steps (or files) already kept, and in all.
    pub steps_kept: Option<u32>,
    pub of: Option<u32>,
    /// A short phrase; for a server's 400 what it said, after its name.
    pub reason: Option<String>,
    /// `failed` on a community server: GFS from NOAA is one tap away.
    pub offer_gfs: bool,
    /// Done: what is on the chart now, and what is not and why.
    pub on_chart: Vec<UnitInfo>,
    pub not_on_chart: Vec<Unplaced>,
    pub waiting: Vec<UnitInfo>,
    pub not_shown: Vec<String>,
    pub bad: Vec<Bad>,
    /// A dataset the person can delete to make room.
    pub offer: Option<Offer>,
    pub over_keep_limit: bool,
    pub used_mb: f64,
}

impl DownloadResult {
    fn new(status: Status) -> DownloadResult {
        DownloadResult {
            status,
            dataset: None,
            name: None,
            source: None,
            run: None,
            size_mb: None,
            steps_kept: None,
            of: None,
            reason: None,
            offer_gfs: false,
            on_chart: Vec::new(),
            not_on_chart: Vec::new(),
            waiting: Vec::new(),
            not_shown: Vec::new(),
            bad: Vec::new(),
            offer: None,
            over_keep_limit: false,
            used_mb: 0.0,
        }
    }

    pub fn to_value(&self) -> Value {
        Value::Text(serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string()))
    }
}

fn mb(bytes: u64) -> f64 {
    (bytes as f64 / MB * 1000.0).round() / 1000.0
}

pub fn simple_failure(reason: impl Into<String>) -> DownloadResult {
    let mut r = DownloadResult::new(Status::Failed);
    r.reason = Some(reason.into());
    r
}

// ---------------------------------------------------------------- the download

/// The request a set of choices makes. The job and the panel both use it, so
/// they size the same download.
pub fn make_request(
    model: &Model,
    area: GeoBox,
    days: u32,
    step_h: u32,
    params: ParamSet,
) -> Request {
    Request {
        model: model.id.clone(),
        area,
        hours: days.saturating_mul(24),
        step_h,
        params,
    }
}

/// The size in MB to ask the person about before the job starts: `Some` when
/// the job would answer `needs-confirm`. A request the job refuses (the
/// planner, or too big to keep) is `None`: the job gives the reason.
/// True when the job would refuse the request as too big to keep (and the
/// planner would take it otherwise): the panel says so before the press.
pub fn too_big(req: &Request, wall_ms: i64) -> bool {
    let cat = catalogue();
    let probe = RunInfo {
        run_ms: wall_ms,
        max_hours: None,
    };
    plan(req, cat, probe, None).is_ok() && estimate_bytes(req, cat) > MAX_FILE_BYTES
}

pub fn ask_size_mb(req: &Request, ask_above_mb: f64, wall_ms: i64) -> Option<f64> {
    let cat = catalogue();
    let probe = RunInfo {
        run_ms: wall_ms,
        max_hours: None,
    };
    plan(req, cat, probe, None).ok()?;
    let bytes = estimate_bytes(req, cat);
    (bytes <= MAX_FILE_BYTES && bytes as f64 > ask_above_mb * MB).then(|| bytes as f64 / MB)
}

/// Why the planner refuses a request, in a short phrase (never its sentence).
pub fn refusal_phrase(e: &PlanError, hours: u32) -> &'static str {
    match e {
        PlanError::UnknownModel(_) => "Unknown model",
        PlanError::BadArea(_) => "Bad area",
        PlanError::BadStep(_) => "Step not offered",
        PlanError::TooLong { .. } => "Too long. Pick fewer days.",
        PlanError::AreaTooLarge { .. } if hours >= 72 => "Area too big for 3 days or more",
        PlanError::AreaTooLarge { .. } => TOO_BIG,
    }
}

/// The short phrase for why the planner refuses the request, if it does.
pub fn plan_refusal(req: &Request, wall_ms: i64) -> Option<&'static str> {
    let probe = RunInfo {
        run_ms: wall_ms,
        max_hours: None,
    };
    plan(req, catalogue(), probe, None)
        .err()
        .map(|e| refusal_phrase(&e, req.hours))
}

/// What is being downloaded, worked out once.
struct Task<'a> {
    model: &'a Model,
    req: Request,
    /// Fetches that make one forecast step (waves and the two halves of an
    /// area over 180° are more than one).
    per_step: usize,
    /// Something has answered in this download.
    heard: Cell<bool>,
}

impl Task<'_> {
    fn base(&self, status: Status) -> DownloadResult {
        let mut r = DownloadResult::new(status);
        r.name = Some(self.model.title.clone());
        r.source = Some(self.model.server.host().to_string());
        r
    }

    fn failed(&self, reason: impl Into<String>) -> DownloadResult {
        let mut r = self.base(Status::Failed);
        r.reason = Some(reason.into());
        r
    }

    /// The server failed (not us, not the person's request): a community
    /// server's wind forecast has NOAA's GFS as the way out. GFS has no
    /// other source, and GFS has no currents.
    fn server_failed(&self, reason: impl Into<String>) -> DownloadResult {
        let mut r = self.failed(reason);
        r.offer_gfs = self.model.server == Server::Bosun && self.model.group == Group::Wind;
        r
    }

    fn who(&self) -> &'static str {
        label(self.model.server)
    }

    /// The name in a failure the person reads: the server's, or the model's
    /// short one.
    fn name(&self) -> &str {
        match self.model.server {
            Server::Nomads => label(Server::Nomads),
            Server::Bosun => &self.model.short,
        }
    }

    fn damaged(&self) -> String {
        format!("{DAMAGED_START}{} {DAMAGED_END}", self.name())
    }

    /// No answer after all the tries. What the engine said only tells whether
    /// there was any internet to ask over.
    fn no_answer(&self, why: &NetError) -> Stop {
        match why {
            NetError::Offline => Stop::NoNet(NO_INTERNET.to_string()),
            NetError::TimedOut => Stop::Failed(format!("{} {NOT_ANSWERING}", self.name())),
            // Most sign-in pages cannot answer for a secure address.
            _ => Stop::Failed(format!("{CANT_REACH}{}. {SIGN_IN}", self.name())),
        }
    }
}

/// How a fetch went wrong.
enum Stop {
    Cancelled,
    /// The run is not on the server (yet): the first fetch of a cycle that
    /// is not posted. Another cycle may be.
    NotThere(String),
    /// The server (or the way to it) failed.
    Failed(String),
    /// Our own storage failed.
    Local(String),
    /// The plugin may not use the network: no other source helps.
    NoNet(String),
    NoRoom,
}

enum Attempt {
    Finished(DownloadResult),
    NotThere(DownloadResult),
}

const STORAGE_FULL: &str = "Storage full";
/// The server could not be reached.
pub const NO_INTERNET: &str = "No internet";
/// Ends the reason when a server was reached and gave nothing.
pub const NOT_ANSWERING: &str = "is not answering";
/// Ends the reason when a server turned us away for now.
pub const BUSY_SERVER: &str = "is busy. Try again in a few minutes";
/// Ends the reason when a server has broken down.
pub const FAULT: &str = "has a fault. Try later, or another model";
/// Ends the reasons a Wi-Fi that wants a sign-in can give.
pub const SIGN_IN: &str = "If this Wi-Fi needs a sign-in, do that first";
const CANT_REACH: &str = "Can't reach ";
/// Before the sign-in hint, when a page came in place of a forecast.
const WEB_PAGE: &str = "sent a web page, not a forecast";
const MODELS_UNREADABLE: &str = "model list unreadable";
const UNKNOWN_PARAMETER: &str = "Unknown parameter";

/// True when the server was asked and nothing came of it.
pub fn is_no_answer(why: &str) -> bool {
    why.ends_with(NOT_ANSWERING) || (why.starts_with(CANT_REACH) && why.ends_with(SIGN_IN))
}
const DAMAGED_START: &str = "The file from ";
const DAMAGED_END: &str = "is damaged";

/// True for a failure that leaves the person with the forecast they had, so
/// the panel says which one that is.
pub fn is_plain_failure(why: &str) -> bool {
    why == NO_INTERNET
        || why == datasets::FILE_DAMAGED
        || why == datasets::NO_WEATHER
        || why == datasets::TOO_MUCH
        || is_no_answer(why)
        || why.ends_with(SIGN_IN)
        || why.ends_with(BUSY_SERVER)
        || why.ends_with(FAULT)
        || (why.starts_with(DAMAGED_START) && why.ends_with(DAMAGED_END))
}
const NET_OFF: &str = "Plugins can't use the internet. Turn it on in Settings, Plugins.";
/// [`NET_OFF`] on the job chip.
const NET_OFF_CHIP: &str = "Internet off for plugins";

/// The most characters of a failure the job chip shows whole.
const CHIP_MAX: usize = 32;

/// A failure's reason in the few words the job chip has room for. The panel
/// shows `why` itself; a tap on the chip opens it.
pub fn chip_reason(why: &str) -> String {
    let fits = |t: &str| t.chars().count() <= CHIP_MAX;
    if why == NET_OFF {
        return NET_OFF_CHIP.to_string();
    }
    // These lose their advice however long the name is.
    if let Some(head) = why.strip_suffix(SIGN_IN).and_then(|r| r.strip_suffix(". ")) {
        if let Some(who) = head.strip_prefix(CANT_REACH) {
            return format!("No connection to {who}");
        }
        if let Some(who) = head.strip_suffix(WEB_PAGE) {
            return format!("{who}sent no forecast");
        }
    }
    if let Some(who) = why.strip_suffix(BUSY_SERVER) {
        return format!("{who}is busy");
    }
    if let Some(who) = why.strip_suffix(FAULT) {
        return format!("{who}has a fault");
    }
    if fits(why) {
        return why.to_string();
    }
    if let Some(who) = why
        .strip_prefix(DAMAGED_START)
        .and_then(|r| r.strip_suffix(DAMAGED_END))
    {
        return format!("Damaged file from {}", who.trim_end());
    }
    if why == datasets::NO_WEATHER {
        return "No weather Dhruva can show".to_string();
    }
    // Ours, with the engine's words or the person's after them.
    for start in [
        datasets::READ_FAILED,
        datasets::SAVE_FAILED,
        datasets::CHART_REMOVE_FAILED,
        offers::FORECAST_NEEDED,
        UNKNOWN_PARAMETER,
    ] {
        if why.starts_with(start) {
            return start.to_string();
        }
    }
    if why.starts_with(store::MISSING_START) && why.ends_with(store::MISSING_END) {
        return "A saved file is missing".to_string();
    }
    let server = [Server::Nomads, Server::Bosun]
        .into_iter()
        .map(label)
        .find_map(|who| Some((who, why.strip_prefix(who)?.strip_prefix(": ")?)));
    if let Some((who, MODELS_UNREADABLE)) = server {
        return format!("{who}: bad model list");
    }
    let first = why.split(". ").next().and_then(|s| s.lines().next());
    if let Some(first) = first.map(|s| s.trim_end_matches('.'))
        && fits(first)
    {
        return first.to_string();
    }
    match server {
        // What the server said of the request, at length.
        Some((who, _)) => format!("{who}: request refused"),
        None => "Failed. Tap for the reason".to_string(),
    }
}
/// Why a download over the size the plugin can keep is refused.
pub const TOO_BIG: &str = "Too big: zoom in";

/// Runs a download. Always answers with a result; a problem is in `reason`.
/// The job chip says how it ended when the panel is closed.
pub fn download<S: Store, F: FieldSink>(
    d: &mut Deps<S, F>,
    ctx: &DownloadCtx,
    args: &DownloadArgs,
) -> DownloadResult {
    run(d, ctx, args)
}

fn run<S: Store, F: FieldSink>(
    d: &mut Deps<S, F>,
    ctx: &DownloadCtx,
    args: &DownloadArgs,
) -> DownloadResult {
    let cat = catalogue();
    let Some(model) = cat.get(&args.model) else {
        return simple_failure("Unknown model");
    };
    let Some(area) = args.area else {
        return simple_failure("No area");
    };
    let req = make_request(model, area, args.days, args.step_h, args.params);
    let per_step = match model.server {
        Server::Nomads => {
            (1 + usize::from(req.params.waves)) * if area.crosses_180() { 2 } else { 1 }
        }
        Server::Bosun => 1,
    };
    let task = Task {
        model,
        req,
        per_step,
        heard: Cell::new(false),
    };

    // 1. Is the request one the server can answer? Nothing is asked yet.
    let probe = RunInfo {
        run_ms: ctx.wall_ms,
        max_hours: None,
    };
    if let Err(e) = plan(&task.req, cat, probe, None) {
        return task.failed(refusal_phrase(&e, task.req.hours));
    }
    let bytes = estimate_bytes(&task.req, cat);
    // Too big to keep, however it is asked: refused before any download
    // (the parts would all be fetched, then none could be opened).
    if bytes > MAX_FILE_BYTES {
        return task.failed(TOO_BIG);
    }
    if bytes as f64 > ctx.ask_above_mb * MB && !args.confirmed {
        let mut r = task.base(Status::NeedsConfirm);
        r.size_mb = Some(mb(bytes));
        r.reason = Some(format!(
            "About {} MB. Download?",
            (bytes as f64 / MB).round().max(1.0)
        ));
        return r;
    }

    let listing = match datasets::list_datasets(d.store) {
        Ok(l) => l,
        Err(_) => return task.failed(datasets::STILL_SAVING),
    };

    // 2. Which run.
    let forced = args.run.as_deref().and_then(RunInfo::from_ymdh);
    let runs: Vec<RunInfo> = match (model.server, forced) {
        (_, Some(run)) => vec![run],
        (Server::Bosun, None) => match bosun_run(d, &task) {
            Ok(run) => vec![run],
            Err(r) => return *r,
        },
        (Server::Nomads, None) => nomads_cycle(ctx.wall_ms).to_vec(),
    };
    let last = runs.len() - 1;
    for (i, run) in runs.iter().enumerate() {
        match attempt(d, ctx, &task, &listing, run, forced.is_none()) {
            Attempt::Finished(r) => return r,
            Attempt::NotThere(r) if i == last => return r,
            Attempt::NotThere(_) => {}
        }
    }
    task.failed("Nothing to download")
}

/// The words for a reply that is not usable.
fn plain_reply(task: &Task, e: &ReplyError) -> String {
    match e {
        ReplyError::Refused(_) => format!("{} {BUSY_SERVER}", task.name()),
        ReplyError::Http(500..=599) => format!("{} {FAULT}", task.name()),
        ReplyError::NotGrib => task.damaged(),
        ReplyError::WebPage => {
            format!("{} {WEB_PAGE}. {SIGN_IN}", task.name())
        }
        other => reply_text(task.who(), other),
    }
}

/// What a reply that is not usable is called.
fn reply_text(who: &str, e: &ReplyError) -> String {
    match e {
        ReplyError::NotGrib => format!("{who}: not a GRIB file"),
        ReplyError::WebPage => format!("{who}: sent a web page"),
        ReplyError::ServerSaid(t) if !t.is_empty() => format!("{who}: {t}"),
        ReplyError::ServerSaid(_) => format!("{who}: request refused"),
        ReplyError::Refused(_) => format!("{who}: too many requests. Try later."),
        ReplyError::Http(404) => format!("{who}: not posted yet"),
        ReplyError::Http(c) => format!("{who}: HTTP {c}"),
        ReplyError::BadModelsReply(_) => format!("{who}: {MODELS_UNREADABLE}"),
        ReplyError::ModelMissing(_) => format!("{who}: model not listed"),
        ReplyError::ModelOutdated(_) => format!("{who}: model out of date"),
    }
}

/// Makes a request, and makes it again when there was no answer (only then:
/// a server that answers, whatever it says, is not asked twice). Waits
/// first, unless the job was stopped.
fn with_retries<S: Store, F: FieldSink, T>(
    d: &mut Deps<S, F>,
    task: &Task,
    mut ask: impl FnMut(&mut dyn Net) -> Result<T, NetError>,
) -> Result<T, NetError> {
    let server = task.model.server;
    let mut answer = ask(d.net);
    let mut time_outs = 0;
    for wait in RETRY_WAITS_MS {
        let Err(why @ (NetError::Failed(_) | NetError::Offline | NetError::TimedOut)) = &answer
        else {
            break;
        };
        // A time-out is half a minute gone. With nothing heard yet, or no
        // internet at all, say so now; part-way, one more try.
        let timed_out = *why == NetError::TimedOut;
        time_outs += u32::from(timed_out);
        let hopeless = !task.heard.get() && (timed_out || *why == NetError::Offline);
        if hopeless || time_outs > 1 || d.job.is_cancelled() {
            break;
        }
        d.pacer.rest(wait);
        if d.job.is_cancelled() {
            break;
        }
        if server == Server::Nomads {
            d.pacer.pace();
        }
        answer = ask(d.net);
    }
    if answer.is_ok() {
        task.heard.set(true);
    }
    answer
}

/// Deletes what other downloads that were cut short left. Only the latest
/// can be resumed; the others would fill the storage and show nowhere.
fn drop_other_parts<S: Store>(store: &S, id: &str) {
    let Ok(listing) = datasets::list_datasets(store) else {
        return;
    };
    for p in listing.partial.iter().filter(|p| p.dataset != id) {
        datasets::discard(store, &p.dataset, false);
    }
}

/// grib.bosun.io: the latest run of the model, from `/models`.
fn bosun_run<S: Store, F: FieldSink>(
    d: &mut Deps<S, F>,
    task: &Task,
) -> Result<RunInfo, Box<DownloadResult>> {
    d.job.progress(None, "Checking grib.bosun.io");
    let who = task.who();
    let (status, body) = match with_retries(d, task, |net| net.get("https://grib.bosun.io/models"))
    {
        Ok(v) => v,
        Err(NetError::NoRoom) => return Err(Box::new(task.failed(STORAGE_FULL))),
        Err(NetError::NotAllowed) => return Err(Box::new(task.failed(NET_OFF))),
        Err(NetError::TooLarge) => {
            return Err(Box::new(
                task.server_failed(format!("{who}: reply too large")),
            ));
        }
        Err(why @ (NetError::Failed(_) | NetError::Offline | NetError::TimedOut)) => {
            if d.job.is_cancelled() {
                return Err(Box::new(stopped(task, &task.base(Status::Failed), 0, 1)));
            }
            return Err(Box::new(match task.no_answer(&why) {
                Stop::NoNet(why) => task.failed(why),
                Stop::Failed(why) => task.server_failed(why),
                _ => task.failed("No answer"),
            }));
        }
    };
    if is_web_page(status, &body) {
        return Err(Box::new(
            task.server_failed(plain_reply(task, &ReplyError::WebPage)),
        ));
    }
    match status {
        200 => {}
        403 | 429 => {
            return Err(Box::new(task.server_failed(plain_reply(
                task,
                &ReplyError::Refused(Server::Bosun),
            ))));
        }
        other => {
            return Err(Box::new(
                task.server_failed(plain_reply(task, &ReplyError::Http(other))),
            ));
        }
    }
    latest_run(&String::from_utf8_lossy(&body), &task.model.id)
        .map_err(|e| Box::new(task.server_failed(reply_text(who, &e))))
}

fn saved_request(req: &Request) -> SavedRequest {
    SavedRequest {
        area: datasets::Area {
            south: req.area.south,
            west: req.area.west,
            north: req.area.north,
            east: req.area.east,
        },
        days: req.hours / 24,
        step_h: req.step_h,
        params: params_text(&req.params),
    }
}

/// How long a server may say nothing before the job says it is waiting.
const QUIET_MS: u64 = 10_000;

/// What the job says while a server has been quiet for `quiet_ms`.
pub fn waiting(who: &str, quiet_ms: u64) -> Option<String> {
    (quiet_ms >= QUIET_MS).then(|| format!("Waiting for {who}"))
}

/// The name a person knows a model's server by: the server's, or the model's
/// short one.
pub fn server_name(model: &str) -> String {
    match catalogue().get(model) {
        Some(m) if m.server == Server::Bosun => m.short.clone(),
        _ => label(Server::Nomads).to_string(),
    }
}

/// The newest run saved for this model and request.
fn newest_saved<'a>(listing: &'a Listing, model: &str, hash: &str) -> Option<&'a DatasetIndex> {
    let prefix = format!("{model}-");
    let suffix = format!("-{hash}");
    listing
        .datasets
        .iter()
        .filter(|s| s.index.id.starts_with(&prefix) && s.index.id.ends_with(&suffix))
        .map(|s| &s.index)
        .max_by_key(|i| i.run_ms)
}

fn attempt<S: Store, F: FieldSink>(
    d: &mut Deps<S, F>,
    ctx: &DownloadCtx,
    task: &Task,
    listing: &Listing,
    run: &RunInfo,
    may_skip_old: bool,
) -> Attempt {
    let cat = catalogue();
    let fetches = match plan(&task.req, cat, *run, None) {
        Ok(f) => f,
        Err(e) => return Attempt::Finished(task.failed(refusal_phrase(&e, task.req.hours))),
    };
    let id = dataset_id(task.model, run, &task.req);
    let mut base = task.base(Status::Failed);
    base.dataset = Some(id.clone());
    base.run = Some(run_text(run));

    // Nothing to do when this run, or a newer one, is already saved.
    let hash = request_hash(task.model, &task.req);
    let saved_newer = may_skip_old
        && newest_saved(listing, &task.model.id, &hash).is_some_and(|i| i.run_ms >= run.run_ms);
    let complete = match datasets::saved_state(d.store, &id) {
        SavedState::Complete(_) => true,
        SavedState::Absent | SavedState::Damaged(_) => false,
        SavedState::Unreadable(_) => {
            return Attempt::Finished(task.failed(datasets::STILL_SAVING));
        }
    };
    if complete || saved_newer {
        let mut r = task.base(Status::UpToDate);
        r.dataset = Some(id.clone());
        r.run = Some(run_text(run));
        r.reason = Some("Up to date".to_string());
        // The one that is up to date: this run, or a newer one of the same
        // request. It may have left the field store since it was saved.
        let saved = match datasets::saved_state(d.store, &id) {
            SavedState::Complete(index) => Some(*index),
            _ => newest_saved(listing, &task.model.id, &hash).cloned(),
        };
        if let Some(index) = saved {
            r.dataset = Some(index.id.clone());
            publish_again(d, ctx, &index, &mut r);
        }
        return Attempt::Finished(r);
    }

    // What an earlier try left: finished parts stay, a fetch that was cut
    // short left a `dl-` file that is no use.
    let files = match d.store.list() {
        Ok(f) => f,
        Err(_) => return Attempt::Finished(task.failed(datasets::STILL_SAVING)),
    };
    let leftovers = format!("dl-{id}-");
    for (name, _) in &files {
        if name.starts_with(&leftovers) {
            let _ = d.store.remove(name);
        }
    }
    let prefix = format!("{}/", datasets::dir(&id));
    let mut have: BTreeSet<usize> = files
        .iter()
        .filter_map(|(n, size)| {
            let n = n.strip_prefix(&prefix)?;
            part_number(n).filter(|_| *size > 0)
        })
        .collect();
    let total_steps = (fetches.len() / task.per_step).max(1) as u32;
    let steps_kept = |have: &BTreeSet<usize>| -> u32 {
        (0..fetches.len() / task.per_step)
            .filter(|s| (0..task.per_step).all(|k| have.contains(&(s * task.per_step + k + 1))))
            .count() as u32
    };
    let unit = if task.model.server == Server::Nomads {
        "steps"
    } else {
        "files"
    };

    // On disk before the first fetch: the app may be killed in any of them.
    let asked = datasets::Asked {
        model: task.model.id.clone(),
        run: run_text(run),
        asked_ms: ctx.wall_ms,
        request: saved_request(&task.req),
    };
    if let Ok(text) = serde_json::to_vec(&asked) {
        // Without it there is only no Resume after a kill.
        let _ = store::write_new(d.store, &datasets::request_path(&id), &text);
    }
    // Forgets the request again when a try leaves nothing to resume.
    let forget_if_empty = |store: &S, have: &BTreeSet<usize>| {
        if have.is_empty() {
            let _ = store.remove(&datasets::request_path(&id));
        }
    };

    // A new cycle is asked for its LAST fetch first: NOAA posts the first
    // step hours before the last, so the last one says the whole cycle is
    // there. It is part of the dataset anyway.
    let mut order: Vec<usize> = (0..fetches.len()).collect();
    if task.model.server == Server::Nomads && have.is_empty() && order.len() > 1 {
        order.rotate_right(1);
    }
    let first_asked = order.first().copied();
    for i in order {
        let f = &fetches[i];
        let n = i + 1;
        if have.contains(&n) {
            continue;
        }
        if d.job.is_cancelled() {
            forget_if_empty(d.store, &have);
            return Attempt::Finished(stopped(task, &base, steps_kept(&have), total_steps));
        }
        if task.model.server == Server::Nomads {
            d.pacer.pace();
            if d.job.is_cancelled() {
                forget_if_empty(d.store, &have);
                return Attempt::Finished(stopped(task, &base, steps_kept(&have), total_steps));
            }
        }
        // Only the first fetch of a cycle may find the cycle missing.
        let probing = have.is_empty() && Some(i) == first_asked;
        match fetch_part(d, task, &id, n, f, probing) {
            Ok(()) => {
                if have.is_empty() {
                    drop_other_parts(d.store, &id);
                }
                have.insert(n);
                let kept = steps_kept(&have);
                let text = if fetches.len() == 1 {
                    "Downloading".to_string()
                } else {
                    format!("{kept} of {total_steps} {unit}")
                };
                d.job
                    .progress(Some(have.len() as f32 / fetches.len() as f32), &text);
            }
            Err(Stop::Cancelled) => {
                forget_if_empty(d.store, &have);
                return Attempt::Finished(stopped(task, &base, steps_kept(&have), total_steps));
            }
            Err(Stop::NotThere(why)) => {
                let mut r = task.server_failed(why);
                r.run = base.run.clone();
                forget_if_empty(d.store, &have);
                return Attempt::NotThere(r);
            }
            Err(Stop::NoRoom) => {
                let mut r = task.failed(STORAGE_FULL);
                r.offer = offer_for_room(d.store, ctx);
                forget_if_empty(d.store, &have);
                return Attempt::Finished(partial(r, &base, steps_kept(&have), total_steps));
            }
            Err(Stop::Failed(why)) => {
                let r = task.server_failed(why);
                forget_if_empty(d.store, &have);
                return Attempt::Finished(partial(r, &base, steps_kept(&have), total_steps));
            }
            Err(Stop::Local(why) | Stop::NoNet(why)) => {
                let r = task.failed(why);
                forget_if_empty(d.store, &have);
                return Attempt::Finished(partial(r, &base, steps_kept(&have), total_steps));
            }
        }
    }
    d.job.progress(None, "Putting the forecast together");
    Attempt::Finished(finish(d, ctx, task, &id, run, &fetches, base))
}

/// Puts a saved forecast into the field store, unless all of it is there,
/// and says in `r` what is there now.
fn publish_again<S: Store, F: FieldSink>(
    d: &mut Deps<S, F>,
    ctx: &DownloadCtx,
    index: &DatasetIndex,
    r: &mut DownloadResult,
) {
    let there = d.sink.list().is_ok_and(|fields| {
        let mine = fields.iter().filter(|(_, m)| m.dataset == index.id);
        mine.count() >= index.fields.len()
    });
    if there {
        let units = publish::plan_units(std::slice::from_ref(index));
        r.on_chart = units.iter().map(publish::Unit::info).collect();
        return;
    }
    let put = put_on_chart(
        d.store,
        d.sink,
        d.clock,
        index,
        ctx.on_chart,
        ctx.keep_mb,
        d.backlog,
    );
    r.on_chart = put.on_chart;
    r.not_on_chart = put.not_on_chart;
    r.waiting = put.waiting;
    wait_for_store(d, &index.id, r);
}

/// How often, and how far apart, a busy field store is asked again.
const STORE_TRIES: u32 = 20;
const STORE_WAIT_MS: u64 = 500;

/// Puts on the chart what the engine was too busy for, before the job ends:
/// who waits for the forecast reads it when the job is done.
fn wait_for_store<S: Store, F: FieldSink>(
    d: &mut Deps<S, F>,
    dataset: &str,
    r: &mut DownloadResult,
) {
    for _ in 0..STORE_TRIES {
        if r.waiting.is_empty() || d.job.is_cancelled() {
            return;
        }
        d.pacer.rest(STORE_WAIT_MS);
        let report = d.backlog.step(d.store, d.sink, d.clock, u64::MAX);
        let mine = |u: &UnitInfo| u.dataset == dataset;
        r.on_chart.extend(report.published.into_iter().filter(mine));
        r.not_on_chart
            .extend(report.not_on_chart.into_iter().filter(|u| mine(&u.unit)));
        r.waiting = d.backlog.waiting_of(dataset);
    }
}

fn stopped(task: &Task, base: &DownloadResult, kept: u32, of: u32) -> DownloadResult {
    let mut r = task.base(Status::Stopped);
    r.dataset = base.dataset.clone();
    r.run = base.run.clone();
    r.steps_kept = Some(kept);
    r.of = Some(of);
    r.reason = Some(format!("Stopped: {kept} of {of} steps kept"));
    r
}

/// A failure part-way: what is kept, and the run to resume.
fn partial(mut r: DownloadResult, base: &DownloadResult, kept: u32, of: u32) -> DownloadResult {
    r.dataset = base.dataset.clone();
    r.run = base.run.clone();
    r.steps_kept = Some(kept);
    r.of = Some(of);
    r
}

fn offer_for_room<S: Store>(store: &S, ctx: &DownloadCtx) -> Option<Offer> {
    let l = datasets::list_datasets(store).ok()?;
    datasets::oldest_offer(&l.datasets, ctx.on_chart, None, false)
}

/// Fetches one file, checks it and puts it in the dataset's folder.
fn fetch_part<S: Store, F: FieldSink>(
    d: &mut Deps<S, F>,
    task: &Task,
    id: &str,
    n: usize,
    f: &Fetch,
    probing: bool,
) -> Result<(), Stop> {
    let tmp = format!("dl-{id}-{n}");
    let who = task.who();
    let status = match with_retries(d, task, |net| net.get_to_file(&f.url, &tmp)) {
        Ok(s) => s,
        Err(NetError::NoRoom) => return Err(Stop::NoRoom),
        Err(NetError::NotAllowed) => {
            let _ = d.store.remove(&tmp);
            return Err(Stop::NoNet(NET_OFF.to_string()));
        }
        Err(NetError::TooLarge) => {
            let _ = d.store.remove(&tmp);
            return Err(Stop::Failed(format!("{who}: reply too large")));
        }
        Err(why @ (NetError::Failed(_) | NetError::Offline | NetError::TimedOut)) => {
            let _ = d.store.remove(&tmp);
            if d.job.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            return Err(task.no_answer(&why));
        }
    };
    // The body is only in the file when the answer was 200. A "not allowed"
    // is asked once more, into memory: it may be a Wi-Fi's sign-in page.
    let head = match status {
        200 => d.store.read(&tmp, 0, HEAD_BYTES).unwrap_or_default(),
        401 | 403 | 407 => {
            if task.model.server == Server::Nomads {
                d.pacer.pace();
            }
            match d.net.get(&f.url) {
                Ok((again, body)) if again == status => body,
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    };
    let e = match check_reply(task.model.server, status, &head) {
        Ok(()) => {
            return d
                .store
                .rename(&tmp, &part_path(id, n))
                .map_err(|e| match e {
                    StoreError::NoRoom => Stop::NoRoom,
                    _ => Stop::Local("Cannot keep the download".to_string()),
                });
        }
        Err(e) => e,
    };
    let _ = d.store.remove(&tmp);
    if d.job.is_cancelled() {
        return Err(Stop::Cancelled);
    }
    let text = match &e {
        // To a file the body is lost: the same request is made once more,
        // into memory, only to read why the server said no.
        // NOMADS answers 400 with a page, not a reason, and is not asked
        // twice.
        ReplyError::ServerSaid(_) if task.model.server == Server::Bosun => {
            match d.net.get(&f.url) {
                Ok((400, body)) => match check_reply(task.model.server, 400, &body) {
                    Err(again) => reply_text(who, &again),
                    Ok(()) => reply_text(who, &e),
                },
                _ => reply_text(who, &e),
            }
        }
        other => plain_reply(task, other),
    };
    let not_posted = matches!(e, ReplyError::Http(404) | ReplyError::NotGrib)
        || (e == ReplyError::WebPage && status == 200);
    if probing && not_posted {
        return Err(Stop::NotThere(text));
    }
    Err(Stop::Failed(text))
}

/// Joins the parts, decodes them together, saves and puts on the chart.
fn finish<S: Store, F: FieldSink>(
    d: &mut Deps<S, F>,
    ctx: &DownloadCtx,
    task: &Task,
    id: &str,
    run: &RunInfo,
    fetches: &[Fetch],
    base: DownloadResult,
) -> DownloadResult {
    let store = d.store;
    let fail = |why: &str, no_room: bool| {
        let mut r = task.failed(why);
        r.dataset = base.dataset.clone();
        r.run = base.run.clone();
        if no_room {
            r.offer = offer_for_room(store, ctx);
        }
        r
    };
    let room = |e: StoreError| match e {
        StoreError::NoRoom => fail(STORAGE_FULL, true),
        _ => fail("Cannot keep the download", false),
    };

    // The parts, in order, as one file. Parts stay until the dataset is
    // saved, so a failure here costs nothing.
    let mut total = 0u64;
    for n in 1..=fetches.len() {
        match store.size(&part_path(id, n)) {
            Ok(Some(s)) => total += s,
            Ok(None) => return fail(&format!("Part {n} missing"), false),
            Err(e) => return room(e),
        }
    }
    if total > MAX_FILE_BYTES {
        // The estimate said it would fit. The parts are no use.
        for n in 1..=fetches.len() {
            let _ = store.remove(&part_path(id, n));
        }
        let _ = store.remove(&datasets::request_path(id));
        return fail(TOO_BIG, false);
    }
    let joined = format!("{}/concat.tmp", datasets::dir(id));
    let mut bytes: Vec<u8> = Vec::with_capacity(total as usize);
    let joined_ok = (|| -> Result<(), StoreError> {
        let mut out = Appender::create(store, &joined)?;
        for n in 1..=fetches.len() {
            let part = store::read_all(store, &part_path(id, n))?;
            out.append(&part)?;
            bytes.extend_from_slice(&part);
        }
        store.rename(&joined, &datasets::file_path(id))
    })();
    if let Err(e) = joined_ok {
        let _ = store.remove(&joined);
        return room(e);
    }

    let read = grib::read_file_with_limit(&bytes, GRIB_UNPACK_LIMIT);
    drop(bytes);
    let grib::FileResult {
        fields,
        skipped,
        not_shown,
        ..
    } = read;
    let mut bad: Vec<Bad> = skipped
        .iter()
        .map(|e| Bad {
            name: format!("message {}", e.index + 1),
            reason: e.reason.clone(),
        })
        .collect();

    let mut writer = match DatasetWriter::begin(store, id) {
        Ok(w) => w,
        Err(e) => {
            datasets::discard(store, id, true);
            return room(e);
        }
    };
    let mut skipped_fields = Vec::new();
    if let Err(e) = grids::convert(fields, &mut skipped_fields, |p| writer.push(&p)) {
        datasets::discard(store, id, true);
        return room(e);
    }
    bad.extend(skipped_fields.into_iter().map(|s| Bad {
        name: s.what,
        reason: s.reason,
    }));
    if writer.is_empty() {
        datasets::discard(store, id, true);
        // What came back is no use, and fetching it again would give the
        // same: the parts go.
        for n in 1..=fetches.len() {
            let _ = store.remove(&part_path(id, n));
        }
        let _ = store.remove(&datasets::file_path(id));
        let _ = store.remove(&datasets::request_path(id));
        let too_much = bad
            .iter()
            .any(|b| datasets::left_out(&b.reason) == LeftOut::ForSize);
        let mut r = if too_much {
            fail(datasets::TOO_MUCH, false)
        } else {
            let mut r = fail(&task.damaged(), false);
            r.bad = bad;
            r
        };
        r.not_shown = not_shown;
        return r;
    }
    let meta = NewDataset {
        id: id.to_string(),
        name: task.model.title.clone(),
        source: source_text(task.model),
        model: Some(task.model.id.clone()),
        run_ms: run.run_ms,
        saved_ms: ctx.wall_ms,
        skipped: bad.clone(),
        not_shown: not_shown.clone(),
        hash: String::new(),
        request: Some(saved_request(&task.req)),
    };
    let index: DatasetIndex = match writer.finish(meta, total) {
        Ok(i) => i,
        Err(e) => {
            datasets::discard(store, id, true);
            return room(e);
        }
    };
    // Saved: the parts and the request have done their work.
    let _ = store.remove(&datasets::request_path(id));
    for n in 1..=fetches.len() {
        let _ = store.remove(&part_path(id, n));
    }

    d.job.progress(None, "Putting it on the chart");
    let put = put_on_chart(
        store,
        d.sink,
        d.clock,
        &index,
        ctx.on_chart,
        ctx.keep_mb,
        d.backlog,
    );
    let mut r = task.base(Status::Done);
    r.dataset = Some(id.to_string());
    r.run = base.run;
    r.on_chart = put.on_chart;
    r.not_on_chart = put.not_on_chart;
    r.waiting = put.waiting;
    r.not_shown = not_shown;
    r.bad = bad;
    r.bad.extend(put.bad);
    r.reason = put.reason;
    r.over_keep_limit = put.over_keep_limit;
    r.used_mb = put.used_mb;
    r.offer = put.offer;
    wait_for_store(d, id, &mut r);
    if r.waiting.is_empty() && r.not_on_chart.is_empty() {
        r.reason = None;
    }

    // The older one goes only when the new one is saved and shown whole.
    let whole = !r.on_chart.is_empty()
        && r.not_on_chart.is_empty()
        && r.waiting.is_empty()
        && r.bad.is_empty();
    if whole {
        let gone = datasets::replace_older(store, d.sink, &index);
        for old in &gone {
            d.backlog.forget(old);
        }
        if !gone.is_empty()
            && let Ok(l) = datasets::list_datasets(store)
        {
            let shown = d.backlog.shown_datasets();
            let keep = datasets::keep_check(&l.datasets, ctx.keep_mb, &shown, Some(id));
            r.over_keep_limit = keep.over_limit;
            r.used_mb = keep.used_mb;
            r.offer = keep.offer;
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grib_common::{Msg, file};
    use crate::testing::*;
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, VecDeque};
    use std::rc::Rc;

    /// 2026-12-21 00:00 UTC, the run of the test GRIB messages.
    const T0: i64 = 1_797_811_200_000;
    const H: i64 = 3_600_000;
    const RUN: &str = "2026122100";
    const MODELS: &str =
        r#"[{"name":"ecmwf0p25","lastrun":"2026122100","status":"ok","maxlength":360}]"#;
    const OUTDATED: &str =
        r#"[{"name":"ecmwf0p25","lastrun":"2026122100","status":"outdated","maxlength":360}]"#;

    fn testdata(name: &str) -> Vec<u8> {
        let p = format!("{}/../../testdata/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
    }

    #[derive(Clone)]
    enum Reply {
        Ok(u16, Vec<u8>),
        Down(String),
        Net(NetError),
    }

    type Log = Rc<RefCell<Vec<String>>>;

    /// A network that answers from a script and writes to-file bodies into
    /// the folder like the engine. The last reply for a URL repeats.
    struct FakeNet<'a> {
        store: &'a MemStore,
        routes: HashMap<String, VecDeque<Reply>>,
        log: Log,
        clock: Option<Rc<FakeClock>>,
        /// Each request takes this long on `clock`.
        took_ms: u64,
        /// Cancel the job after this many to-file fetches.
        cancel_after: Option<(usize, Rc<Cell<bool>>)>,
        files: usize,
    }

    impl<'a> FakeNet<'a> {
        fn new(store: &'a MemStore, log: Log) -> FakeNet<'a> {
            FakeNet {
                store,
                routes: HashMap::new(),
                log,
                clock: None,
                took_ms: 0,
                cancel_after: None,
                files: 0,
            }
        }
        fn on(mut self, url: &str, r: Reply) -> Self {
            self.routes.entry(url.to_string()).or_default().push_back(r);
            self
        }
        fn answer(&mut self, kind: &str, url: &str) -> Reply {
            self.log.borrow_mut().push(format!("{kind} {url}"));
            if let Some(c) = &self.clock {
                c.advance(self.took_ms);
            }
            let q = self.routes.get_mut(url);
            match q {
                Some(q) if q.len() > 1 => q.pop_front().unwrap(),
                Some(q) if q.len() == 1 => q[0].clone(),
                _ => Reply::Down(format!("no reply recorded for {url}")),
            }
        }
    }

    impl Net for FakeNet<'_> {
        fn get_to_file(&mut self, url: &str, to_file: &str) -> Result<u16, NetError> {
            let r = self.answer("FILE", url);
            self.files += 1;
            if let Some((n, flag)) = &self.cancel_after
                && self.files >= *n
            {
                flag.set(true);
            }
            match r {
                Reply::Down(m) => Err(NetError::Failed(m)),
                Reply::Net(e) => Err(e),
                Reply::Ok(status, body) => {
                    if (200..300).contains(&status) {
                        store::write_new(self.store, to_file, &body).map_err(|e| match e {
                            StoreError::NoRoom => NetError::NoRoom,
                            o => NetError::Failed(o.to_string()),
                        })?;
                    }
                    Ok(status)
                }
            }
        }
        fn get(&mut self, url: &str) -> Result<(u16, Vec<u8>), NetError> {
            match self.answer("GET", url) {
                Reply::Down(m) => Err(NetError::Failed(m)),
                Reply::Net(e) => Err(e),
                Reply::Ok(s, b) => Ok((s, b)),
            }
        }
    }

    struct FakePacer(Log);
    impl Pacer for FakePacer {
        fn pace(&mut self) {
            self.0.borrow_mut().push("PACE".to_string());
        }
        fn rest(&mut self, ms: u64) {
            self.0.borrow_mut().push(format!("REST {ms}"));
        }
    }

    #[derive(Default)]
    struct FakeJob {
        cancelled: Rc<Cell<bool>>,
        progress: RefCell<Vec<String>>,
    }
    impl Job for FakeJob {
        fn is_cancelled(&self) -> bool {
            self.cancelled.get()
        }
        fn progress(&self, _f: Option<f32>, text: &str) {
            self.progress.borrow_mut().push(text.to_string());
        }
    }

    fn args(model: &str) -> DownloadArgs {
        DownloadArgs {
            model: model.to_string(),
            area: Some(GeoBox {
                south: 40.0,
                north: 50.0,
                west: -10.0,
                east: 0.0,
            }),
            around_route: false,
            days: 1,
            step_h: 6,
            params: ParamSet {
                gust: false,
                pressure: true,
                waves: false,
                rain: false,
            },
            confirmed: false,
            run: Some(RUN.to_string()),
        }
    }

    /// The plan's fetches for `a` at `run`.
    fn fetches(a: &DownloadArgs, run: &str) -> Vec<Fetch> {
        let req = Request {
            model: a.model.clone(),
            area: a.area.unwrap(),
            hours: a.days * 24,
            step_h: a.step_h,
            params: a.params,
        };
        plan(&req, catalogue(), RunInfo::from_ymdh(run).unwrap(), None).unwrap()
    }

    /// One GFS step: wind and pressure for forecast hour `h`.
    fn step_body(h: u32) -> Vec<u8> {
        let x = h as f32;
        file(&[
            Msg::u(h, vec![x, x + 1.0, x + 2.0, x, x + 1.0, x + 2.0]),
            Msg::v(h, vec![1.0; 6]),
            Msg::new(0, 3, 1, h, vec![101_300.0 + x; 6]).at_level(101, 0),
        ])
    }

    fn nomads_net<'a>(store: &'a MemStore, log: Log, a: &DownloadArgs, run: &str) -> FakeNet<'a> {
        let mut net = FakeNet::new(store, log);
        for (i, f) in fetches(a, run).iter().enumerate() {
            net = net.on(&f.url, Reply::Ok(200, step_body(i as u32 * a.step_h)));
        }
        net
    }

    struct Rig {
        store: MemStore,
        sink: RefCell<FakeSink>,
        clock: FakeClock,
        job: FakeJob,
        backlog: RefCell<Publisher>,
        log: Log,
        on_chart: BTreeSet<String>,
    }

    impl Rig {
        fn new() -> Rig {
            Rig {
                store: MemStore::default(),
                sink: RefCell::default(),
                clock: FakeClock::default(),
                job: FakeJob::default(),
                backlog: RefCell::default(),
                log: Log::default(),
                on_chart: BTreeSet::new(),
            }
        }

        fn run(&self, net: &mut dyn Net, a: &DownloadArgs, ask_above_mb: f64) -> DownloadResult {
            let ctx = DownloadCtx {
                wall_ms: T0 + 5 * H,
                keep_mb: 200.0,
                ask_above_mb,
                on_chart: &self.on_chart,
            };
            let mut pacer = FakePacer(self.log.clone());
            let mut d = Deps {
                store: &self.store,
                sink: &mut *self.sink.borrow_mut(),
                clock: &self.clock,
                net,
                pacer: &mut pacer,
                job: &self.job,
                backlog: &mut self.backlog.borrow_mut(),
            };
            download(&mut d, &ctx, a)
        }

        fn requests(&self) -> Vec<String> {
            self.log
                .borrow()
                .iter()
                .filter(|l| !l.starts_with("PACE") && !l.starts_with("REST"))
                .cloned()
                .collect()
        }

        fn names(&self) -> Vec<String> {
            self.store.names()
        }
    }

    fn reason(r: &DownloadResult) -> &str {
        r.reason.as_deref().unwrap_or("")
    }

    #[test]
    fn nomads_download_41_steps_paced() {
        let rig = Rig::new();
        let mut a = args("gfs");
        a.days = 10;
        assert_eq!(fetches(&a, RUN).len(), 41);
        // The real pacer, on a clock that only moves when asked: each reply
        // takes 150 ms, and a sleep moves the clock.
        let clock = Rc::new(FakeClock::default());
        let slept = Cell::new(0u64);
        let sleep = |ms: u64| {
            slept.set(slept.get() + ms);
            clock.advance(ms);
        };
        let mut pacer = GapPacer::new(&*clock, &sleep, NOMADS_GAP_MS);
        let starts = Rc::new(RefCell::new(Vec::new()));
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        net.clock = Some(clock.clone());
        net.took_ms = 150;
        struct Stamp<'a>(&'a mut dyn Net, Rc<FakeClock>, Rc<RefCell<Vec<u64>>>);
        impl Net for Stamp<'_> {
            fn get_to_file(&mut self, url: &str, f: &str) -> Result<u16, NetError> {
                self.2.borrow_mut().push(self.1.now_ms());
                self.0.get_to_file(url, f)
            }
            fn get(&mut self, url: &str) -> Result<(u16, Vec<u8>), NetError> {
                self.0.get(url)
            }
        }
        let mut stamped = Stamp(&mut net, clock.clone(), starts.clone());
        let ctx = DownloadCtx {
            wall_ms: T0 + 5 * H,
            keep_mb: 200.0,
            ask_above_mb: 10.0,
            on_chart: &rig.on_chart,
        };
        let r = download(
            &mut Deps {
                store: &rig.store,
                sink: &mut *rig.sink.borrow_mut(),
                clock: &rig.clock,
                net: &mut stamped,
                pacer: &mut pacer,
                job: &rig.job,
                backlog: &mut rig.backlog.borrow_mut(),
            },
            &ctx,
            &a,
        );
        assert_eq!(r.status, Status::Done, "{r:?}");
        let starts = starts.borrow();
        assert_eq!(starts.len(), 41, "one request a step");
        for w in starts.windows(2) {
            assert!(w[1] - w[0] >= 1000, "requests {} ms apart", w[1] - w[0]);
        }
        assert_eq!(slept.get(), 40 * 850, "waits the rest of each second");

        // One dataset, with every step in each field.
        let id = r.dataset.clone().unwrap();
        assert!(id.starts_with("gfs-2026122100-"), "{id}");
        assert_eq!(id.len(), "gfs-2026122100-".len() + 8);
        let sink = rig.sink.borrow();
        let metas = sink.of_dataset(&id);
        assert_eq!(metas.len(), 2, "wind and pressure");
        for m in &metas {
            assert_eq!(m.valid_times_ms.len(), 41);
            assert_eq!(m.valid_times_ms[40] - m.valid_times_ms[0], 240 * H);
            assert_eq!(m.source, "GFS 0.25° · NOAA");
            assert_eq!(m.run_time_ms, T0);
        }
        // Steps and parts are gone, the dataset is whole.
        let names = rig.names();
        assert!(names.iter().all(|n| !n.starts_with("dl-")), "{names:?}");
        assert!(
            !names
                .iter()
                .any(|n| n.ends_with("1.grib") && !n.ends_with("file.grib"))
        );
        for f in ["file.grib", "grids.bin", "index.json"] {
            assert!(names.contains(&format!("datasets/{id}/{f}")), "{names:?}");
        }
        let progress = rig.job.progress.borrow();
        let last_steps = progress.iter().rfind(|t| t.ends_with("steps")).unwrap();
        assert_eq!(last_steps.as_str(), "41 of 41 steps");
    }

    #[test]
    fn a_reply_too_large_to_open_is_not_called_damaged() {
        let rig = Rig::new();
        let a = args("gfs");
        // 13 steps of wind over the world, in place of the small box.
        let world = |m: Msg| m.grid(1440, 721, -90.0, 0.0, 90.0, 359.75).constant(5.0);
        let big: Vec<Msg> = (0..13)
            .flat_map(|t| {
                [
                    world(Msg::u(3 * t, Vec::new())),
                    world(Msg::v(3 * t, Vec::new())),
                ]
            })
            .collect();
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        for f in fetches(&a, RUN) {
            net.routes
                .insert(f.url, VecDeque::from([Reply::Ok(200, file(&big))]));
        }
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Failed, "{r:?}");
        assert_eq!(reason(&r), datasets::TOO_MUCH, "{r:?}");
        assert!(r.bad.is_empty(), "{:?}", r.bad);
        // Nothing is left to resume: it would be the same again.
        assert!(rig.names().is_empty(), "{:?}", rig.names());
    }

    #[test]
    fn every_nomads_request_waits_and_bosun_ones_do_not() {
        let rig = Rig::new();
        let a = args("gfs");
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done);
        let log = rig.log.borrow();
        assert_eq!(log.len(), 10, "5 steps, each a wait and a request");
        for pair in log.chunks(2) {
            assert_eq!(pair[0], "PACE");
            assert!(pair[1].starts_with("FILE https://nomads.ncep.noaa.gov/"));
        }
        drop(log);

        let rig = Rig::new();
        let b = bosun_args();
        let mut net = bosun_net(&rig.store, rig.log.clone(), &b, MODELS);
        assert_eq!(rig.run(&mut net, &b, 10.0).status, Status::Done);
        assert!(!rig.log.borrow().iter().any(|l| l == "PACE"));
    }

    fn bosun_args() -> DownloadArgs {
        let mut a = args("ecmwf0p25");
        a.area = Some(GeoBox {
            south: 44.0,
            north: 46.0,
            west: -6.0,
            east: -4.0,
        });
        a.step_h = 3;
        a.run = None;
        a
    }

    fn bosun_url(a: &DownloadArgs) -> String {
        fetches(a, RUN)[0].url.clone()
    }

    fn bosun_net<'a>(store: &'a MemStore, log: Log, a: &DownloadArgs, models: &str) -> FakeNet<'a> {
        FakeNet::new(store, log)
            .on(
                "https://grib.bosun.io/models",
                Reply::Ok(200, models.as_bytes().to_vec()),
            )
            .on(
                &bosun_url(a),
                Reply::Ok(200, testdata("bosun_ecmwf0p25_ccsds_small.grb2")),
            )
    }

    #[test]
    fn bosun_download_single_file_published() {
        let rig = Rig::new();
        let a = bosun_args();
        let mut net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        let id = r.dataset.clone().unwrap();
        assert!(id.starts_with("ecmwf0p25-2026122100-"), "{id}");
        assert_eq!(
            rig.requests(),
            [
                "GET https://grib.bosun.io/models".to_string(),
                format!("FILE {}", bosun_url(&a))
            ]
        );
        assert!(!r.on_chart.is_empty(), "{r:?}");
        let sink = rig.sink.borrow();
        let metas = sink.of_dataset(&id);
        assert!(!metas.is_empty());
        for m in &metas {
            assert_eq!(
                m.source,
                "ECMWF IFS 0.25° · ECMWF, CC BY 4.0 · via grib.bosun.io"
            );
            assert_eq!(m.run_time_ms, T0);
        }
        // The download itself is the saved file.
        let saved = store::read_all(&rig.store, &format!("datasets/{id}/file.grib")).unwrap();
        assert_eq!(saved, testdata("bosun_ecmwf0p25_ccsds_small.grb2"));
        assert!(
            rig.names()
                .iter()
                .all(|n| !n.starts_with("dl-") && !n.ends_with("/1.grib"))
        );
        assert_eq!(r.source.as_deref(), Some("grib.bosun.io"));
        assert!(!r.offer_gfs);
    }

    #[test]
    fn ask_above_10_mb_needs_confirm() {
        let rig = Rig::new();
        let mut a = bosun_args();
        a.area = Some(GeoBox {
            south: 15.0,
            north: 65.0,
            west: -70.0,
            east: -20.0,
        });
        a.days = 5;
        let req = Request {
            model: a.model.clone(),
            area: a.area.unwrap(),
            hours: 120,
            step_h: 3,
            params: a.params,
        };
        let bytes = estimate_bytes(&req, catalogue());
        assert!(bytes > 10_000_000, "{bytes}");
        let mut net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::NeedsConfirm, "{r:?}");
        assert_eq!(r.size_mb, Some(mb(bytes)));
        assert!(reason(&r).starts_with("About "), "{}", reason(&r));
        assert!(rig.requests().is_empty(), "nothing is asked before the yes");
        assert!(rig.names().is_empty());

        // The same with the yes goes ahead (the recorded file is small).
        a.confirmed = true;
        let r = rig.run(&mut net, &a, 10.0);
        assert!(!rig.requests().is_empty());
        assert_ne!(r.status, Status::NeedsConfirm);

        // A higher limit needs no yes.
        let rig = Rig::new();
        a.confirmed = false;
        let mut net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
        let r = rig.run(&mut net, &a, 100.0);
        assert_ne!(r.status, Status::NeedsConfirm);
    }

    #[test]
    fn the_panel_asks_exactly_when_the_job_does() {
        let cat = catalogue();
        let big = GeoBox {
            south: 15.0,
            north: 65.0,
            west: -70.0,
            east: -20.0,
        };
        let small = GeoBox {
            south: 44.0,
            north: 46.0,
            west: -6.0,
            east: -4.0,
        };
        let cases = [
            ("ecmwf0p25", big, 5),
            ("ecmwf0p25", small, 1),
            ("gfs", big, 5),
            ("gfs", small, 3),
        ];
        for (model, area, days) in cases {
            let rig = Rig::new();
            let mut a = bosun_args();
            a.model = model.to_string();
            a.area = Some(area);
            a.days = days;
            let req = make_request(cat.get(model).unwrap(), area, days, 3, a.params);
            let ask = ask_size_mb(&req, 10.0, 0);
            let mut net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
            let r = rig.run(&mut net, &a, 10.0);
            assert_eq!(
                ask.is_some(),
                r.status == Status::NeedsConfirm,
                "{model} {days} d: ask {ask:?}, job {:?}",
                r.status
            );
            if let Some(mb_asked) = ask {
                assert_eq!(Some(mb((mb_asked * MB) as u64)), r.size_mb);
            }
        }
    }

    /// Run A fully, so there is a forecast on the chart.
    fn with_old_forecast(rig: &Rig) -> String {
        let mut old = args("gfs");
        old.run = Some("2026122018".to_string());
        let mut net = nomads_net(&rig.store, rig.log.clone(), &old, "2026122018");
        let r = rig.run(&mut net, &old, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        rig.log.borrow_mut().clear();
        rig.sink.borrow_mut().calls.clear();
        r.dataset.unwrap()
    }

    #[test]
    fn cancel_keeps_finished_steps_and_old_forecast() {
        let rig = Rig::new();
        let old = with_old_forecast(&rig);
        let a = args("gfs");
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        net.cancel_after = Some((2, rig.job.cancelled.clone()));
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Stopped, "{r:?}");
        assert_eq!((r.steps_kept, r.of), (Some(2), Some(5)));
        assert_eq!(reason(&r), "Stopped: 2 of 5 steps kept");
        assert_eq!(r.run.as_deref(), Some(RUN), "the run to resume");
        // Stopped between fetches: no third request.
        assert_eq!(rig.requests().len(), 2);
        // The finished steps wait in the dataset's folder: the last step
        // (fetched first, as the check) and the first.
        let id = r.dataset.clone().unwrap();
        let names = rig.names();
        for n in [5, 1] {
            assert!(
                names.contains(&format!("datasets/{id}/{n}.grib")),
                "{names:?}"
            );
        }
        assert!(!names.contains(&format!("datasets/{id}/3.grib")));
        assert!(names.iter().all(|n| !n.starts_with("dl-")));
        // It is a download to resume, not a damaged forecast.
        let l = datasets::list_datasets(&rig.store).unwrap();
        assert_eq!(l.partial.len(), 1);
        assert_eq!(
            (l.partial[0].dataset.as_str(), l.partial[0].parts),
            (id.as_str(), 2)
        );
        assert!(l.bad.is_empty(), "{:?}", l.bad);
        // The shown forecast is untouched and the new one is not on the chart.
        assert_eq!(rig.sink.borrow().datasets(), std::slice::from_ref(&old));
        assert!(
            rig.sink.borrow().calls.iter().all(|c| c == "list"),
            "{:?}",
            rig.sink.borrow().calls
        );
        assert!(matches!(
            datasets::saved_state(&rig.store, &old),
            SavedState::Complete(_)
        ));
    }

    #[test]
    fn resume_fetches_only_missing() {
        let rig = Rig::new();
        let old = with_old_forecast(&rig);
        let a = args("gfs");
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        net.cancel_after = Some((2, rig.job.cancelled.clone()));
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Stopped);
        rig.job.cancelled.set(false);
        rig.log.borrow_mut().clear();

        // Resume with the run the first result gave.
        let mut again = a.clone();
        again.run = r.run.clone();
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        let r = rig.run(&mut net, &again, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        let want: Vec<String> = fetches(&a, RUN)[1..4]
            .iter()
            .map(|f| format!("FILE {}", f.url))
            .collect();
        assert_eq!(rig.requests(), want, "only steps 2 to 4");
        let id = r.dataset.unwrap();
        let sink = rig.sink.borrow();
        let metas = sink.of_dataset(&id);
        assert_eq!(metas[0].valid_times_ms.len(), 5);
        // Whole now, so the old one it covers is gone.
        assert_eq!(rig.sink.borrow().datasets(), std::slice::from_ref(&id));
        assert!(!rig.names().iter().any(|n| n.contains(&old)));
        assert!(rig.names().iter().all(|n| !n.ends_with("/3.grib")));
    }

    #[test]
    fn a_cut_download_picks_up_without_naming_the_run() {
        // No `run` argument: the cycle that has parts is the one resumed.
        let rig = Rig::new();
        let mut a = args("gfs");
        a.run = None;
        let cycles = nomads_cycle(T0 + 5 * H);
        let run0 = run_text(&cycles[0]);
        assert_eq!(run0, RUN);
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        net.cancel_after = Some((3, rig.job.cancelled.clone()));
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!((r.status, r.steps_kept), (Status::Stopped, Some(3)));
        rig.job.cancelled.set(false);
        rig.log.borrow_mut().clear();
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done);
        assert_eq!(rig.requests().len(), 2);
    }

    #[test]
    fn the_newest_cycle_not_posted_falls_back_to_the_one_before() {
        let rig = Rig::new();
        let mut a = args("gfs");
        a.run = None;
        // 00Z is not there (an HTML page, as the filter answers), 18Z is.
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, "2026122018");
        // The check is the LAST step of the cycle.
        let first = fetches(&a, RUN).pop().unwrap();
        net = net.on(
            &first.url,
            Reply::Ok(
                200,
                b"<html><title>Data File Not Found</title></html>".to_vec(),
            ),
        );
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        assert!(r.dataset.unwrap().starts_with("gfs-2026122018-"));
        // The missing page left nothing behind.
        assert!(rig.names().iter().all(|n| !n.starts_with("dl-")));
        // 404 is the same.
        let rig = Rig::new();
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, "2026122018");
        net = net.on(&first.url, Reply::Ok(404, Vec::new()));
        assert_eq!(rig.run(&mut net, &a, 10.0).status, Status::Done);
    }

    #[test]
    fn a_cycle_with_its_early_steps_only_falls_back_to_the_one_before() {
        // NOAA posts f000 hours before the last steps: step 0 is there, the
        // last step is not. The cycle is not used (nothing of it is kept) and
        // the one before, which is whole, is.
        let rig = Rig::new();
        let mut a = args("gfs");
        a.run = None;
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, "2026122018");
        let new = fetches(&a, RUN);
        for (i, f) in new.iter().enumerate() {
            let reply = if i == 0 {
                Reply::Ok(200, step_body(0))
            } else {
                Reply::Ok(404, Vec::new())
            };
            net = net.on(&f.url, reply);
        }
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        let id = r.dataset.unwrap();
        assert!(id.starts_with("gfs-2026122018-"), "{id}");
        // One request for the newest cycle (its last step), then the older
        // cycle in full.
        let asked = rig.requests();
        assert_eq!(asked[0], format!("FILE {}", new[4].url));
        assert!(
            asked[1..]
                .iter()
                .all(|l| !new.iter().any(|f| l.ends_with(&f.url)))
        );
        // Nothing of the newest cycle is left in the folder.
        let names = rig.names();
        assert!(names.iter().all(|n| !n.contains("2026122100")), "{names:?}");
    }

    #[test]
    fn a_nomads_400_is_not_asked_again() {
        let rig = Rig::new();
        let a = args("gfs");
        let fs = fetches(&a, RUN);
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        net = net.on(&fs[4].url, Reply::Ok(400, b"bad variable".to_vec()));
        net.routes.get_mut(&fs[4].url).unwrap().pop_front();
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Failed, "{r:?}");
        assert_eq!(reason(&r), "NOAA: request refused");
        // One request, no repeat in memory, nothing else.
        assert_eq!(rig.requests(), [format!("FILE {}", fs[4].url)]);
        assert!(!r.offer_gfs);
    }

    #[test]
    fn currents_and_local_failures_do_not_offer_gfs() {
        // A currents model has no fallback: GFS has no currents.
        for id in ["rtofs0p25", "smoc0p083"] {
            let rig = Rig::new();
            let mut a = bosun_args();
            a.model = id.to_string();
            a.step_h = catalogue().get(id).unwrap().steps_h[0];
            let mut net = FakeNet::new(&rig.store, rig.log.clone())
                .on("https://grib.bosun.io/models", Reply::Ok(503, Vec::new()));
            let r = rig.run(&mut net, &a, 10.0);
            assert_eq!(r.status, Status::Failed, "{id}");
            assert!(
                reason(&r).ends_with("has a fault. Try later, or another model"),
                "{r:?}"
            );
            assert!(!r.offer_gfs, "{id}");
        }
        // A wind model on a community server does.
        let rig = Rig::new();
        let a = bosun_args();
        let mut net = FakeNet::new(&rig.store, rig.log.clone())
            .on("https://grib.bosun.io/models", Reply::Ok(503, Vec::new()));
        assert!(rig.run(&mut net, &a, 10.0).offer_gfs);

        // Our own storage failing is not the server's fault.
        let rig = Rig::new();
        rig.store.quota.set(Some(4096 * 2));
        let mut net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(reason(&r), "Storage full", "{r:?}");
        assert!(!r.offer_gfs);
        // Nor is a request the planner refuses.
        let rig = Rig::new();
        let mut bad = bosun_args();
        bad.step_h = 4;
        let mut net = FakeNet::new(&rig.store, rig.log.clone());
        let r = rig.run(&mut net, &bad, 10.0);
        assert_eq!(r.status, Status::Failed);
        assert!(!r.offer_gfs);
        assert!(rig.requests().is_empty());
    }

    #[test]
    fn the_planners_refusal_is_a_short_phrase() {
        let rig = Rig::new();
        let mut a = bosun_args();
        a.area = Some(GeoBox {
            south: -60.0,
            north: 60.0,
            west: -90.0,
            east: 90.0,
        });
        a.days = 3;
        let mut net = FakeNet::new(&rig.store, rig.log.clone());
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(reason(&r), "Area too big for 3 days or more", "{r:?}");
        assert!(rig.requests().is_empty());
        let mut bad = bosun_args();
        bad.step_h = 4;
        let mut net = FakeNet::new(&rig.store, rig.log.clone());
        assert_eq!(reason(&rig.run(&mut net, &bad, 10.0)), "Step not offered");
    }

    #[test]
    fn a_net_error_is_named_as_it_is() {
        const NET_OFF_WORDS: &str =
            "Plugins can't use the internet. Turn it on in Settings, Plugins.";
        for (e, want, offer) in [
            (NetError::TooLarge, "grib.bosun.io: reply too large", true),
            (NetError::NotAllowed, NET_OFF_WORDS, false),
            (
                NetError::Failed("x".into()),
                "Can't reach ECMWF. If this Wi-Fi needs a sign-in, do that first",
                true,
            ),
        ] {
            let rig = Rig::new();
            let a = bosun_args();
            let mut net = FakeNet::new(&rig.store, rig.log.clone())
                .on("https://grib.bosun.io/models", Reply::Net(e));
            let r = rig.run(&mut net, &a, 10.0);
            assert_eq!(reason(&r), want);
            assert_eq!(r.offer_gfs, offer, "{want}");
        }
        // The same on a file.
        let rig = Rig::new();
        let a = args("gfs");
        let fs = fetches(&a, RUN);
        let mut net = FakeNet::new(&rig.store, rig.log.clone())
            .on(&fs[4].url, Reply::Net(NetError::NotAllowed));
        assert_eq!(reason(&rig.run(&mut net, &a, 10.0)), NET_OFF_WORDS);
    }

    #[test]
    fn a_request_that_got_no_answer_is_tried_again() {
        // One lost request in a long download is not the end of it.
        let rig = Rig::new();
        let a = args("gfs");
        let fs = fetches(&a, RUN);
        let mut net = FakeNet::new(&rig.store, rig.log.clone());
        for (i, f) in fs.iter().enumerate() {
            if i == 2 {
                net = net
                    .on(&f.url, Reply::Net(NetError::TimedOut))
                    .on(&f.url, Reply::Down("could not connect".into()));
            }
            net = net.on(&f.url, Reply::Ok(200, step_body(i as u32 * a.step_h)));
        }
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        let asked = |url: &str| {
            let want = format!("FILE {url}");
            rig.requests().iter().filter(|l| **l == want).count()
        };
        assert_eq!(asked(&fs[2].url), 3);
        assert_eq!(asked(&fs[1].url), 1);
        // NOAA is waited for before every try, and longer after each failure.
        let log = rig.log.borrow();
        assert_eq!(log.iter().filter(|l| *l == "PACE").count(), fs.len() + 2);
        let rests: Vec<_> = log.iter().filter(|l| l.starts_with("REST")).collect();
        assert_eq!(rests, ["REST 2000", "REST 5000"]);
    }

    #[test]
    fn no_answer_says_what_went_wrong_after_three_tries() {
        for (failure, want) in [
            (NetError::TimedOut, "NOAA is not answering"),
            (
                NetError::Failed("could not connect".into()),
                "Can't reach NOAA. If this Wi-Fi needs a sign-in, do that first",
            ),
            (
                NetError::Failed("x".into()),
                "Can't reach NOAA. If this Wi-Fi needs a sign-in, do that first",
            ),
        ] {
            let rig = Rig::new();
            let a = args("gfs");
            let last = fetches(&a, RUN).pop().unwrap().url;
            let mut net =
                FakeNet::new(&rig.store, rig.log.clone()).on(&last, Reply::Net(failure.clone()));
            let r = rig.run(&mut net, &a, 10.0);
            assert_eq!(r.status, Status::Failed);
            assert_eq!(reason(&r), want);
            // Nothing was heard before it: a time-out is not waited twice.
            let tries = if failure == NetError::TimedOut { 1 } else { 3 };
            assert_eq!(rig.requests().len(), tries, "{failure:?}");
        }
    }

    #[test]
    fn stop_ends_the_tries() {
        let rig = Rig::new();
        let a = args("gfs");
        let mut net = FakeNet::new(&rig.store, rig.log.clone());
        net.cancel_after = Some((1, rig.job.cancelled.clone()));
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Stopped, "{r:?}");
        assert_eq!(rig.requests().len(), 1);
    }

    #[test]
    fn a_refusal_is_not_tried_again() {
        for status in [403, 429] {
            let rig = Rig::new();
            let a = args("gfs");
            let last = fetches(&a, RUN).pop().unwrap().url;
            let mut net =
                FakeNet::new(&rig.store, rig.log.clone()).on(&last, Reply::Ok(status, Vec::new()));
            let r = rig.run(&mut net, &a, 10.0);
            assert_eq!(reason(&r), "NOAA is busy. Try again in a few minutes");
            let asked = if status == 403 { 2 } else { 1 };
            assert_eq!(rig.requests().len(), asked, "{status}");
        }
    }

    #[test]
    fn what_another_cut_download_left_makes_room() {
        // Parts are kept for a resume, but only of the latest download: the
        // rest would fill the plugin's storage unseen.
        let rig = Rig::new();
        let old = rig_with_old_and_part(&rig);
        let a = args("gfs");
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        let names = rig.names();
        assert!(
            !names.iter().any(|n| n.contains("gfs-2026122000-")),
            "{names:?}"
        );
        assert!(
            !names.iter().any(|n| n.contains(&old)),
            "replaced: {names:?}"
        );
    }

    fn rig_with_old_and_part(rig: &Rig) -> String {
        let old = with_old_forecast(rig);
        store::write_new(
            &rig.store,
            &part_path("gfs-2026122000-00000000", 1),
            b"GRIB",
        )
        .unwrap();
        old
    }

    #[test]
    fn a_request_too_big_to_keep_is_refused_before_anything_is_asked() {
        // 80° x 80° at 0.25°, 10 days hourly: one wind field alone is far
        // over 48 MB. It is refused, with the yes or without it.
        let rig = Rig::new();
        let mut a = args("gfs");
        a.area = Some(GeoBox {
            south: -40.0,
            north: 40.0,
            west: -60.0,
            east: 20.0,
        });
        a.days = 10;
        a.step_h = 1;
        for confirmed in [false, true] {
            a.confirmed = confirmed;
            let mut net = FakeNet::new(&rig.store, rig.log.clone());
            let r = rig.run(&mut net, &a, 10.0);
            assert_eq!(r.status, Status::Failed, "{r:?}");
            assert_eq!(reason(&r), "Too big: zoom in");
            assert!(!r.offer_gfs);
            assert!(rig.requests().is_empty());
            assert!(rig.names().is_empty());
        }
        // Over the file cap, though no single field is.
        let mut big = bosun_args();
        big.area = Some(GeoBox {
            south: 0.0,
            north: 70.0,
            west: -80.0,
            east: 80.0,
        });
        big.days = 15;
        big.step_h = 3;
        big.confirmed = true;
        let mut net = FakeNet::new(&rig.store, rig.log.clone());
        let r = rig.run(&mut net, &big, 10.0);
        assert_eq!(reason(&r), "Too big: zoom in", "{r:?}");
        assert!(rig.requests().is_empty());
    }

    #[test]
    fn the_second_job_waits_for_the_first_ones_last_request() {
        let clock = FakeClock::default();
        let waits = RefCell::new(Vec::new());
        let sleep = |ms: u64| {
            waits.borrow_mut().push(ms);
            clock.advance(ms);
        };
        let mut first = GapPacer::new(&clock, &sleep, 1000);
        first.pace();
        let last = first.last_start_ms();
        assert_eq!(last, Some(0));
        // A resume 300 ms later is held for the rest of the second.
        clock.advance(300);
        let mut second = GapPacer::new(&clock, &sleep, 1000).after(last);
        second.pace();
        assert_eq!(*waits.borrow(), [700]);
        assert_eq!(second.last_start_ms(), Some(1000));
    }

    #[test]
    fn bosun_400_reason_shown_and_gfs_offered() {
        let rig = Rig::new();
        let old = with_old_forecast(&rig);
        let a = bosun_args();
        let url = bosun_url(&a);
        // The first answer is lost with to-file; the repeat gives the reason.
        let mut net = FakeNet::new(&rig.store, rig.log.clone())
            .on(
                "https://grib.bosun.io/models",
                Reply::Ok(200, MODELS.as_bytes().to_vec()),
            )
            .on(&url, Reply::Ok(400, Vec::new()))
            .on(
                &url,
                Reply::Ok(400, b"requested area is too large\n".to_vec()),
            )
            .on(
                &url,
                Reply::Ok(200, testdata("bosun_ecmwf0p25_ccsds_small.grb2")),
            );
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Failed, "{r:?}");
        assert_eq!(reason(&r), "grib.bosun.io: requested area is too large");
        assert!(r.offer_gfs);
        assert_eq!(r.source.as_deref(), Some("grib.bosun.io"));
        // One request, one repeat in memory, and no more.
        assert_eq!(
            rig.requests(),
            [
                "GET https://grib.bosun.io/models".to_string(),
                format!("FILE {url}"),
                format!("GET {url}")
            ]
        );
        assert_eq!(rig.sink.borrow().datasets(), [old]);
        assert!(rig.sink.borrow().calls.iter().all(|c| c == "list"));
    }

    #[test]
    fn bosun_outdated_offers_gfs() {
        for (models, want) in [
            (
                Reply::Ok(200, OUTDATED.as_bytes().to_vec()),
                "grib.bosun.io: model out of date",
            ),
            (Reply::Net(NetError::TimedOut), "ECMWF is not answering"),
            (
                Reply::Ok(503, b"busy".to_vec()),
                "ECMWF has a fault. Try later, or another model",
            ),
            (
                Reply::Ok(429, Vec::new()),
                "ECMWF is busy. Try again in a few minutes",
            ),
        ] {
            let rig = Rig::new();
            let a = bosun_args();
            let mut net = FakeNet::new(&rig.store, rig.log.clone())
                .on("https://grib.bosun.io/models", models);
            let r = rig.run(&mut net, &a, 10.0);
            assert_eq!(r.status, Status::Failed, "{want}");
            assert_eq!(reason(&r), want);
            assert!(r.offer_gfs, "{want}");
            assert!(
                rig.requests().iter().all(|r| r.starts_with("GET ")),
                "no file is asked for: {want}"
            );
        }
        // GFS itself has no other source to offer.
        let rig = Rig::new();
        let a = args("gfs");
        let mut net = FakeNet::new(&rig.store, rig.log.clone());
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Failed);
        assert!(!r.offer_gfs);
    }

    #[test]
    fn html_reply_refused() {
        let rig = Rig::new();
        let a = args("gfs");
        let fs = fetches(&a, RUN);
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        net = net.on(
            &fs[1].url,
            Reply::Ok(
                200,
                b"<html><head><title>Bad request</title></head></html>".to_vec(),
            ),
        );
        net.routes.get_mut(&fs[1].url).unwrap().pop_front();
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Failed, "{r:?}");
        assert_eq!(
            reason(&r),
            "NOAA sent a web page, not a forecast. If this Wi-Fi needs a sign-in, do that first"
        );
        assert!(!r.offer_gfs);
        // It stops there: the last step, step 1, then the page; the page is
        // not kept, the two good steps are.
        assert_eq!(rig.requests().len(), 3);
        let names = rig.names();
        assert!(names.iter().all(|n| !n.starts_with("dl-")), "{names:?}");
        assert!(names.iter().any(|n| n.ends_with("/1.grib")));
        assert!(names.iter().any(|n| n.ends_with("/5.grib")));
        assert!(!names.iter().any(|n| n.ends_with("/2.grib")));
        assert_eq!((r.steps_kept, r.of), (Some(2), Some(5)));
        // Nothing but the failure is published.
        assert!(rig.sink.borrow().datasets().is_empty());
    }

    #[test]
    fn _429_stops_no_retry() {
        for (model, status) in [("gfs", 429u16), ("gfs", 403), ("ecmwf0p25", 429)] {
            let rig = Rig::new();
            let (a, mut net);
            if model == "gfs" {
                a = args("gfs");
                net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
                let url = &fetches(&a, RUN)[2].url;
                net.routes
                    .insert(url.clone(), VecDeque::from([Reply::Ok(status, Vec::new())]));
            } else {
                a = bosun_args();
                net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
                net.routes.insert(
                    bosun_url(&a),
                    VecDeque::from([
                        Reply::Ok(status, Vec::new()),
                        Reply::Ok(200, testdata("bosun_ecmwf0p25_ccsds_small.grb2")),
                    ]),
                );
            }
            let r = rig.run(&mut net, &a, 10.0);
            assert_eq!(r.status, Status::Failed, "{model} {status}");
            let who = if model == "gfs" { "NOAA" } else { "ECMWF" };
            assert_eq!(
                reason(&r),
                format!("{who} is busy. Try again in a few minutes")
            );
            assert_eq!(r.offer_gfs, model != "gfs");
            assert_eq!(
                r.source.as_deref(),
                Some(if model == "gfs" {
                    "nomads.ncep.noaa.gov"
                } else {
                    "grib.bosun.io"
                })
            );
            // Stopped at the refusal: no repeat, no later step.
            let n = rig.requests().len();
            assert_eq!(
                n,
                match (model, status) {
                    // A "not allowed" is read once more, for a sign-in page.
                    ("gfs", 403) => 5,
                    ("gfs", _) => 4,
                    _ => 2,
                },
                "{:?}",
                rig.requests()
            );
            if model == "gfs" {
                assert_eq!(r.steps_kept, Some(3));
            }
        }
    }

    #[test]
    fn no_request_without_lastrun_change() {
        let rig = Rig::new();
        let a = bosun_args();
        let mut net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
        assert_eq!(rig.run(&mut net, &a, 10.0).status, Status::Done);
        rig.log.borrow_mut().clear();
        rig.sink.borrow_mut().calls.clear();
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::UpToDate, "{r:?}");
        assert_eq!(reason(&r), "Up to date");
        assert_eq!(
            rig.requests(),
            ["GET https://grib.bosun.io/models".to_string()]
        );
        // Looked at, and left as it is: all of it is there.
        assert_eq!(rig.sink.borrow().calls, ["list"]);

        // A newer run is fetched.
        let newer = MODELS.replace("2026122100", "2026122112");
        let mut net = bosun_net(&rig.store, rig.log.clone(), &a, &newer);
        let url = fetches(&a, "2026122112")[0].url.clone();
        net = net.on(
            &url,
            Reply::Ok(200, testdata("bosun_ecmwf0p25_ccsds_small.grb2")),
        );
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        assert!(r.dataset.unwrap().starts_with("ecmwf0p25-2026122112-"));
        // The newer run replaces it.
        assert_eq!(
            datasets::list_datasets(&rig.store).unwrap().datasets.len(),
            1
        );
    }

    #[test]
    fn up_to_date_puts_the_saved_forecast_back_in_the_store() {
        let rig = Rig::new();
        let a = bosun_args();
        let mut net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
        let first = rig.run(&mut net, &a, 10.0);
        let id = first.dataset.clone().unwrap();
        let fields = rig.sink.borrow().fields.len();
        // The store made room for something else.
        rig.sink.borrow_mut().fields.clear();
        *rig.backlog.borrow_mut() = Publisher::default();
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::UpToDate, "{r:?}");
        assert_eq!(r.dataset, Some(id));
        assert_eq!(rig.sink.borrow().fields.len(), fields);
        assert_eq!(r.on_chart.len(), first.on_chart.len());
        assert!(r.not_on_chart.is_empty() && r.waiting.is_empty());

        // No room for it: said, so the job can fail.
        let mut sink = FakeSink::with_budget(1);
        sink.fields.clear();
        *rig.sink.borrow_mut() = sink;
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::UpToDate, "{r:?}");
        assert!(r.on_chart.is_empty() && !r.not_on_chart.is_empty(), "{r:?}");
    }

    #[test]
    fn a_busy_store_is_waited_for() {
        let rig = Rig::new();
        rig.sink.borrow_mut().busy = 3;
        let a = bosun_args();
        let mut net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        assert!(r.waiting.is_empty(), "{r:?}");
        assert!(r.not_on_chart.is_empty() && !r.on_chart.is_empty());
        assert_eq!(rig.sink.borrow().fields.len(), r.on_chart.len());
        assert_eq!(r.reason, None);

        // Busy for good: the job ends all the same.
        let rig = Rig::new();
        rig.sink.borrow_mut().busy = u32::MAX;
        let mut net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
        let r = rig.run(&mut net, &a, 10.0);
        assert!(!r.waiting.is_empty(), "{r:?}");
    }

    #[test]
    fn nomads_up_to_date_and_a_missing_newest_cycle() {
        let rig = Rig::new();
        let mut a = args("gfs");
        a.run = None;
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        assert_eq!(rig.run(&mut net, &a, 10.0).status, Status::Done);
        rig.log.borrow_mut().clear();
        // Same cycle again: nothing is asked.
        assert_eq!(rig.run(&mut net, &a, 10.0).status, Status::UpToDate);
        assert!(rig.requests().is_empty());
    }

    #[test]
    fn a_full_folder_keeps_the_parts_and_names_the_oldest_forecast() {
        let rig = Rig::new();
        let old = with_old_forecast(&rig);
        let used = rig.store.used();
        rig.store.quota.set(Some(used + 4096 * 3 + 2000));
        let a = args("gfs");
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Failed, "{r:?}");
        assert_eq!(reason(&r), "Storage full");
        assert!(!r.offer_gfs);
        assert_eq!(
            r.offer.as_ref().map(|o| o.dataset.clone()),
            Some(old.clone())
        );
        assert!(r.steps_kept.is_some());
        assert!(matches!(
            datasets::saved_state(&rig.store, &old),
            SavedState::Complete(_)
        ));
        assert_eq!(rig.sink.borrow().datasets(), [old]);
    }

    #[test]
    fn bad_requests_fail_before_anything_is_asked() {
        let rig = Rig::new();
        let mut a = args("gfs");
        a.step_h = 2;
        let mut net = FakeNet::new(&rig.store, rig.log.clone());
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Failed);
        assert!(rig.requests().is_empty());
        let mut a = args("nope");
        a.run = None;
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(reason(&r), "Unknown model");
    }

    #[test]
    fn the_gap_pacer_waits_for_the_rest_of_the_second() {
        let clock = FakeClock::default();
        let waits = RefCell::new(Vec::new());
        let sleep = |ms: u64| {
            waits.borrow_mut().push(ms);
            clock.advance(ms);
        };
        let mut p = GapPacer::new(&clock, &sleep, 1000);
        p.pace(); // the first goes at once
        clock.advance(300);
        p.pace();
        clock.advance(1500);
        p.pace(); // already late
        p.pace();
        assert_eq!(*waits.borrow(), [700, 1000]);
    }

    #[test]
    fn dataset_ids_tell_requests_apart() {
        let cat = catalogue();
        let gfs = cat.get("gfs").unwrap();
        let a = args("gfs");
        let req = |f: &dyn Fn(&mut Request)| {
            let mut r = Request {
                model: "gfs".into(),
                area: a.area.unwrap(),
                hours: 48,
                step_h: 6,
                params: a.params,
            };
            f(&mut r);
            dataset_id(gfs, &RunInfo::from_ymdh(RUN).unwrap(), &r)
        };
        let base = req(&|_| {});
        assert_eq!(base, req(&|_| {}));
        assert_ne!(base, req(&|r| r.step_h = 3), "step");
        assert_ne!(base, req(&|r| r.hours = 72), "length");
        assert_ne!(base, req(&|r| r.params.waves = true), "parameters");
        assert_ne!(base, req(&|r| r.area.east = 1.0), "area");
        // A community model ignores the step and the parameters.
        let ec = cat.get("ecmwf0p25").unwrap();
        let mk = |step, waves| {
            let r = Request {
                model: "ecmwf0p25".into(),
                area: a.area.unwrap(),
                hours: 48,
                step_h: step,
                params: ParamSet { waves, ..a.params },
            };
            request_hash(ec, &r)
        };
        assert_eq!(mk(3, true), mk(6, false));
    }

    #[test]
    fn source_text_is_stable_and_has_the_licence() {
        let cat = catalogue();
        assert_eq!(source_text(cat.get("gfs").unwrap()), "GFS 0.25° · NOAA");
        assert_eq!(
            source_text(cat.get("ecmwf0p25").unwrap()),
            "ECMWF IFS 0.25° · ECMWF, CC BY 4.0 · via grib.bosun.io"
        );
        for m in cat.models() {
            assert!(source_text(m).chars().count() <= 100, "{}", m.id);
            if m.server == Server::Bosun {
                assert!(source_text(m).len() > 20);
            }
        }
    }

    #[test]
    fn arguments_are_read() {
        let t = |s: &str| Value::Text(s.to_string());
        let a = parse_args(&[
            ("model".into(), t("gfs")),
            ("west".into(), Value::Float(-10.0)),
            ("south".into(), Value::Int(40)),
            ("east".into(), Value::Float(0.0)),
            ("north".into(), Value::Float(50.0)),
            ("days".into(), Value::Int(3)),
            ("step_h".into(), Value::Int(6)),
            ("params".into(), t("gust, waves")),
            ("confirmed".into(), Value::Bool(true)),
            ("run".into(), t(RUN)),
        ])
        .unwrap();
        assert_eq!((a.days, a.step_h, a.confirmed), (3, 6, true));
        assert_eq!(a.area.unwrap().south, 40.0);
        assert_eq!(
            (a.params.gust, a.params.waves, a.params.rain),
            (true, true, false)
        );
        let d = parse_args(&[
            ("model".into(), t("gfs")),
            ("around_route".into(), Value::Bool(true)),
        ])
        .unwrap();
        assert!(d.area.is_none() && d.params == ParamSet::default() && !d.confirmed);
        assert!(parse_args(&[]).is_err());
        assert!(parse_args(&[("model".into(), t("gfs"))]).is_err());
        assert!(
            parse_args(&[
                ("model".into(), t("gfs")),
                ("around_route".into(), Value::Bool(true)),
                ("days".into(), Value::Int(0))
            ])
            .is_err()
        );
    }
    // ------------------------------------------------ update and replace

    fn saved_ids(rig: &Rig) -> Vec<String> {
        datasets::list_datasets(&rig.store)
            .unwrap()
            .datasets
            .into_iter()
            .map(|s| s.index.id)
            .collect()
    }

    fn get_new(rig: &Rig, a: &DownloadArgs) -> DownloadResult {
        let mut net = nomads_net(&rig.store, rig.log.clone(), a, RUN);
        rig.run(&mut net, a, 10.0)
    }

    #[test]
    fn a_download_remembers_what_was_asked() {
        let rig = Rig::new();
        let id = with_old_forecast(&rig);
        let l = datasets::list_datasets(&rig.store).unwrap();
        let r = l.datasets[0]
            .index
            .request
            .clone()
            .expect("kept for Update");
        assert_eq!(l.datasets[0].index.id, id);
        assert_eq!(
            (r.area.south, r.area.north, r.area.west, r.area.east),
            (40.0, 50.0, -10.0, 0.0)
        );
        assert_eq!((r.days, r.step_h, r.params.as_str()), (1, 6, "pressure"));
    }

    #[test]
    fn a_whole_new_run_replaces_the_old_one_it_covers() {
        let rig = Rig::new();
        let old = with_old_forecast(&rig);
        let r = get_new(&rig, &args("gfs"));
        assert_eq!(r.status, Status::Done, "{r:?}");
        let new = r.dataset.clone().unwrap();
        assert_eq!(saved_ids(&rig), std::slice::from_ref(&new));
        assert_eq!(rig.sink.borrow().datasets(), std::slice::from_ref(&new));
        assert!(rig.names().iter().all(|n| !n.contains(&old)));
        assert!(!rig.backlog.borrow().shown_datasets().contains(&old));
        // The old one goes only after the new one is on the chart.
        let calls = rig.sink.borrow().calls.clone();
        let removed = calls
            .iter()
            .position(|c| *c == format!("remove-dataset {old}"))
            .expect("the old one is taken off");
        assert!(
            calls[removed..].iter().all(|c| !c.starts_with("publish")),
            "{calls:?}"
        );
        // The room it took is not counted any more.
        let used: u64 = datasets::list_datasets(&rig.store).unwrap().datasets[0].bytes;
        assert_eq!(r.used_mb, mb(used));
    }

    #[test]
    fn a_new_run_with_less_in_it_keeps_the_old_one() {
        let rig = Rig::new();
        let old = with_old_forecast(&rig);
        let a = args("gfs");
        let mut net = FakeNet::new(&rig.store, rig.log.clone());
        for (i, f) in fetches(&a, RUN).iter().enumerate() {
            let h = i as u32 * a.step_h;
            let wind_only = file(&[Msg::u(h, vec![1.0; 6]), Msg::v(h, vec![1.0; 6])]);
            net = net.on(&f.url, Reply::Ok(200, wind_only));
        }
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        let ids = saved_ids(&rig);
        assert!(ids.len() == 2 && ids.contains(&old), "{ids:?}");
    }

    #[test]
    fn a_failed_or_partial_update_keeps_the_old_one() {
        // The server stops answering part-way.
        let rig = Rig::new();
        let old = with_old_forecast(&rig);
        let a = args("gfs");
        let mut net = FakeNet::new(&rig.store, rig.log.clone());
        for (i, f) in fetches(&a, RUN).iter().enumerate() {
            net = net.on(
                &f.url,
                if i == 2 {
                    Reply::Net(NetError::TimedOut)
                } else {
                    Reply::Ok(200, step_body(i as u32 * a.step_h))
                },
            );
        }
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Failed, "{r:?}");
        assert_eq!(saved_ids(&rig), std::slice::from_ref(&old));
        assert_eq!(rig.sink.borrow().datasets(), std::slice::from_ref(&old));

        // The chart has no room for both: the new one is saved, the old stays.
        let rig = Rig::new();
        let old = with_old_forecast(&rig);
        let n = rig.sink.borrow().fields.len();
        rig.sink.borrow_mut().max_fields = n;
        let r = get_new(&rig, &args("gfs"));
        assert_eq!(r.status, Status::Done, "{r:?}");
        assert!(!r.not_on_chart.is_empty());
        assert!(saved_ids(&rig).contains(&old));
        assert_eq!(rig.sink.borrow().datasets(), std::slice::from_ref(&old));

        // The engine is busy with part of it: not whole on the chart yet.
        let rig = Rig::new();
        let old = with_old_forecast(&rig);
        rig.sink.borrow_mut().busy_after = Some(1);
        rig.sink.borrow_mut().busy_then = u32::MAX;
        let r = get_new(&rig, &args("gfs"));
        assert!(!r.waiting.is_empty(), "{r:?}");
        assert!(saved_ids(&rig).contains(&old));
    }

    #[test]
    fn no_internet_and_a_silent_server_are_told_apart() {
        for (failure, want, gfs) in [
            (NetError::Offline, "No internet", false),
            (NetError::TimedOut, "ECMWF is not answering", true),
            (
                NetError::Failed("x".into()),
                "Can't reach ECMWF. If this Wi-Fi needs a sign-in, do that first",
                true,
            ),
        ] {
            let rig = Rig::new();
            let a = bosun_args();
            let mut net = FakeNet::new(&rig.store, rig.log.clone())
                .on("https://grib.bosun.io/models", Reply::Net(failure.clone()));
            let r = rig.run(&mut net, &a, 10.0);
            assert_eq!(r.status, Status::Failed);
            assert_eq!((reason(&r), r.offer_gfs), (want, gfs), "{failure:?}");
        }
    }

    fn silent() -> Reply {
        Reply::Net(NetError::TimedOut)
    }

    #[test]
    fn each_failure_has_plain_words() {
        let page = b"<html><head><title>Error</title></head></html>".to_vec();
        for (reply, noaa, ecmwf) in [
            (Reply::Net(NetError::Offline), "No internet", "No internet"),
            (silent(), "NOAA is not answering", "ECMWF is not answering"),
            (
                Reply::Down("could not connect".into()),
                "Can't reach NOAA. If this Wi-Fi needs a sign-in, do that first",
                "Can't reach ECMWF. If this Wi-Fi needs a sign-in, do that first",
            ),
            (
                Reply::Ok(429, Vec::new()),
                "NOAA is busy. Try again in a few minutes",
                "ECMWF is busy. Try again in a few minutes",
            ),
            (
                Reply::Ok(403, Vec::new()),
                "NOAA is busy. Try again in a few minutes",
                "ECMWF is busy. Try again in a few minutes",
            ),
            (
                Reply::Ok(500, Vec::new()),
                "NOAA has a fault. Try later, or another model",
                "ECMWF has a fault. Try later, or another model",
            ),
            (
                Reply::Ok(503, Vec::new()),
                "NOAA has a fault. Try later, or another model",
                "ECMWF has a fault. Try later, or another model",
            ),
            (
                Reply::Ok(200, page.clone()),
                "NOAA sent a web page, not a forecast. If this Wi-Fi needs a sign-in, do that first",
                "ECMWF sent a web page, not a forecast. If this Wi-Fi needs a sign-in, do that first",
            ),
            (
                Reply::Ok(511, Vec::new()),
                "NOAA sent a web page, not a forecast. If this Wi-Fi needs a sign-in, do that first",
                "ECMWF sent a web page, not a forecast. If this Wi-Fi needs a sign-in, do that first",
            ),
            (
                Reply::Ok(403, page.clone()),
                "NOAA sent a web page, not a forecast. If this Wi-Fi needs a sign-in, do that first",
                "ECMWF sent a web page, not a forecast. If this Wi-Fi needs a sign-in, do that first",
            ),
            (
                Reply::Ok(200, b"not a forecast".to_vec()),
                "The file from NOAA is damaged",
                "The file from ECMWF is damaged",
            ),
        ] {
            let rig = Rig::new();
            let a = args("gfs");
            let url = fetches(&a, RUN)[1].url.clone();
            let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
            net.routes.insert(url, VecDeque::from([reply.clone()]));
            assert_eq!(reason(&rig.run(&mut net, &a, 10.0)), noaa);

            let rig = Rig::new();
            let a = bosun_args();
            let mut net = bosun_net(&rig.store, rig.log.clone(), &a, MODELS);
            net.routes.insert(bosun_url(&a), VecDeque::from([reply]));
            assert_eq!(reason(&rig.run(&mut net, &a, 10.0)), ecmwf);
        }
    }

    #[test]
    fn a_silent_server_gives_up_after_one_time_out() {
        for model in ["gfs", "ecmwf0p25"] {
            let rig = Rig::new();
            let a = if model == "gfs" {
                args("gfs")
            } else {
                bosun_args()
            };
            let url = if model == "gfs" {
                fetches(&a, RUN).pop().unwrap().url
            } else {
                "https://grib.bosun.io/models".to_string()
            };
            let mut net = FakeNet::new(&rig.store, rig.log.clone()).on(&url, silent());
            let r = rig.run(&mut net, &a, 10.0);
            assert_eq!(r.status, Status::Failed);
            assert_eq!(rig.requests().len(), 1, "{model}");
            assert!(rig.log.borrow().iter().all(|l| !l.starts_with("REST")));
            assert!(
                rig.names().is_empty(),
                "nothing to resume: {:?}",
                rig.names()
            );
        }
    }

    #[test]
    fn silence_part_way_is_tried_once_more() {
        let rig = Rig::new();
        let a = args("gfs");
        let url = fetches(&a, RUN)[2].url.clone();
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        net.routes.insert(url.clone(), VecDeque::from([silent()]));
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(reason(&r), "NOAA is not answering");
        let want = format!("FILE {url}");
        assert_eq!(rig.requests().iter().filter(|l| **l == want).count(), 2);
    }

    #[test]
    fn a_server_fault_keeps_the_parts_for_resume() {
        let rig = Rig::new();
        let a = args("gfs");
        let url = fetches(&a, RUN)[2].url.clone();
        let mut net = nomads_net(&rig.store, rig.log.clone(), &a, RUN);
        net.routes
            .insert(url, VecDeque::from([Reply::Ok(500, Vec::new())]));
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!((r.steps_kept, r.of), (Some(3), Some(5)));
        let l = datasets::list_datasets(&rig.store).unwrap();
        let asked = l.partial[0].request.as_ref().expect("the request");
        assert_eq!((asked.model.as_str(), asked.run.as_str()), ("gfs", RUN));
        assert_eq!(asked.request.days, 1);
        assert_eq!(asked.request.area.north, 50.0);
        assert_eq!(asked.request.params, "pressure");
    }

    /// Says whether the request was on disk when the first fetch was made.
    struct Looking<'a>(FakeNet<'a>, Option<bool>);

    impl Looking<'_> {
        fn look(&mut self) {
            if self.1.is_none() {
                let l = datasets::list_datasets(self.0.store).unwrap();
                self.1 = Some(l.partial.iter().any(|p| p.request.is_some()));
            }
        }
    }

    impl Net for Looking<'_> {
        fn get_to_file(&mut self, url: &str, to_file: &str) -> Result<u16, NetError> {
            self.look();
            self.0.get_to_file(url, to_file)
        }
        fn get(&mut self, url: &str) -> Result<(u16, Vec<u8>), NetError> {
            self.0.get(url)
        }
    }

    #[test]
    fn the_request_is_on_disk_before_the_first_fetch_and_gone_after() {
        let rig = Rig::new();
        let a = args("gfs");
        let mut net = Looking(nomads_net(&rig.store, rig.log.clone(), &a, RUN), None);
        let r = rig.run(&mut net, &a, 10.0);
        assert_eq!(r.status, Status::Done, "{r:?}");
        assert_eq!(net.1, Some(true));
        assert!(rig.names().iter().all(|n| !n.ends_with("/request.json")));
    }

    #[test]
    fn a_quiet_server_is_waited_for_in_words() {
        assert_eq!(waiting("NOAA", 9_999), None);
        assert_eq!(waiting("NOAA", 10_000).as_deref(), Some("Waiting for NOAA"));
    }

    #[test]
    fn the_name_waited_for_is_the_one_in_the_failures() {
        assert_eq!(server_name("gfs"), "NOAA");
        assert_eq!(server_name("ecmwf0p25"), "ECMWF");
    }

    #[test]
    fn a_long_reason_has_a_short_form_for_the_chip() {
        // The longest name a failure can give, from the list itself.
        let x = catalogue()
            .models()
            .iter()
            .map(|m| m.short.as_str())
            .max_by_key(|n| n.chars().count())
            .unwrap();
        let server = label(Server::Bosun);
        let table: Vec<(String, String)> = vec![
            (NET_OFF.into(), "Internet off for plugins".into()),
            (
                format!("{CANT_REACH}{x}. {SIGN_IN}"),
                format!("No connection to {x}"),
            ),
            (
                format!("{x} {WEB_PAGE}. {SIGN_IN}"),
                format!("{x} sent no forecast"),
            ),
            (format!("{x} {BUSY_SERVER}"), format!("{x} is busy")),
            (format!("{x} {FAULT}"), format!("{x} has a fault")),
            (
                format!("{DAMAGED_START}{x} {DAMAGED_END}"),
                format!("Damaged file from {x}"),
            ),
            (
                datasets::NO_WEATHER.into(),
                "No weather Dhruva can show".into(),
            ),
            (
                format!("{server}: {MODELS_UNREADABLE}"),
                format!("{server}: bad model list"),
            ),
            (
                reply_text(server, &ReplyError::Refused(Server::Bosun)),
                format!("{server}: too many requests"),
            ),
            // What a server said: its first sentence, or that it refused.
            (
                format!("{server}: area too large. Ask for a smaller one"),
                format!("{server}: area too large"),
            ),
            (
                format!("{server}: requested area is too large"),
                format!("{server}: request refused"),
            ),
            (
                "NOAA: the value given for toplat is out of range".into(),
                "NOAA: request refused".into(),
            ),
            // Errors with the engine's words in them.
            (
                format!(
                    "{}: Failed(\"the picked file went away\")",
                    datasets::READ_FAILED
                ),
                datasets::READ_FAILED.into(),
            ),
            (
                format!(
                    "{}: the file datasets/a/index.json is missing",
                    datasets::SAVE_FAILED
                ),
                datasets::SAVE_FAILED.into(),
            ),
            (
                format!("{}: Unavailable(\"no\")", datasets::CHART_REMOVE_FAILED),
                datasets::CHART_REMOVE_FAILED.into(),
            ),
            (
                "the file datasets/file-0123abcd/index.json is missing".into(),
                "A saved file is missing".into(),
            ),
            (
                format!("{UNKNOWN_PARAMETER}: humidity at two metres"),
                UNKNOWN_PARAMETER.into(),
            ),
            (
                crate::offers::FORECAST_NEEDED.to_string() + " (argument \"dataset\")",
                crate::offers::FORECAST_NEEDED.into(),
            ),
            (
                "Something nobody wrote a short form for".into(),
                "Failed. Tap for the reason".into(),
            ),
            (
                "It broke. And here is a long story about how".into(),
                "It broke".into(),
            ),
        ];
        for (long, short) in &table {
            assert_eq!(&chip_reason(long), short, "{long}");
            assert!(short.chars().count() <= 32, "{short}");
        }
    }

    #[test]
    fn every_reason_fits_the_chip_whatever_the_name() {
        let mut names: Vec<&str> = catalogue()
            .models()
            .iter()
            .map(|m| m.short.as_str())
            .collect();
        names.push(label(Server::Nomads));
        names.push(label(Server::Bosun));
        let replies = [
            ReplyError::NotGrib,
            ReplyError::WebPage,
            ReplyError::ServerSaid(String::new()),
            ReplyError::Refused(Server::Bosun),
            ReplyError::Http(404),
            ReplyError::Http(418),
            ReplyError::BadModelsReply("x".into()),
            ReplyError::ModelMissing("x".into()),
            ReplyError::ModelOutdated("x".into()),
        ];
        let mut all: Vec<String> = vec![format!("{}: reply too large", label(Server::Bosun))];
        for x in names {
            all.extend([
                format!("{CANT_REACH}{x}. {SIGN_IN}"),
                format!("{x} {WEB_PAGE}. {SIGN_IN}"),
                format!("{x} {BUSY_SERVER}"),
                format!("{x} {FAULT}"),
                format!("{x} {NOT_ANSWERING}"),
                format!("{DAMAGED_START}{x} {DAMAGED_END}"),
            ]);
        }
        for server in [Server::Nomads, Server::Bosun] {
            all.extend(replies.iter().map(|e| reply_text(label(server), e)));
        }
        for reason in all {
            let short = chip_reason(&reason);
            assert!(short.chars().count() <= 32, "{short}");
            assert_ne!(short, "Failed. Tap for the reason", "{reason}");
        }
    }

    #[test]
    fn a_reason_that_fits_is_left_alone() {
        for why in [
            NO_INTERNET,
            STORAGE_FULL,
            TOO_BIG,
            datasets::FILE_DAMAGED,
            "NOAA is not answering",
            "The file from NOAA is damaged",
            "grib.bosun.io: area too large",
            "Too many similar forecasts saved",
        ] {
            assert_eq!(chip_reason(why), why);
        }
    }

    #[test]
    fn errors_are_matched_by_case() {
        use dhruva_plugin_sdk::prelude::HostError as E;
        // The words are for logs: they decide nothing.
        for to_file in [false, true] {
            assert_eq!(net_error(E::Offline, to_file), NetError::Offline);
            assert_eq!(net_error(E::TimedOut, to_file), NetError::TimedOut);
            assert_eq!(net_error(E::NoRoom, to_file), NetError::NoRoom);
            for words in ["x", "no internet", "no room", "the request timed out"] {
                assert!(matches!(
                    net_error(E::Failed(words.into()), to_file),
                    NetError::Failed(_)
                ));
                // The internet switched off for plugins is "not allowed".
                assert!(matches!(
                    net_error(E::Unavailable(words.into()), to_file),
                    NetError::Failed(_)
                ));
            }
        }
    }
}
