// SPDX-License-Identifier: GPL-3.0-or-later
//! The weather panel: one tree, built from the plugin's state.
//!
//! [`render`] is a pure function of a [`PanelState`] and the [`Inputs`]; so
//! is [`PanelState::handle`], which turns a press or a value change into the
//! job to start (if any). Nothing here calls the host: `plugin.rs` gathers
//! the inputs, starts the job and sets the panel, so all of this runs
//! natively in tests.
//!
//! The wording is short on purpose: phrases, not sentences, and nothing the
//! widgets already show (the area widget says "Not set" itself, a slider
//! shows its value).

use crate::chart::Ended;
use crate::datasets::{
    Area as SavedArea, Asked, DatasetIndex, Listing, MB, Saved, SavedRequest, keep_check,
};
use crate::download::{self, GFS_MODEL};
use crate::settings::Settings;
use dhruva_plugin_sdk::prelude::*;
use serde_json::Value as Json;
use sources::{Area as Region, Catalogue, Group, Model, ParamSet, Server};
use std::collections::BTreeSet;

/// Node ids. The saved rows add the dataset id to a prefix.
pub mod ids {
    pub const ROOT: &str = "root";
    pub const GET: &str = "get";
    pub const AREA: &str = "area";
    pub const MODEL: &str = "model";
    pub const MODEL_NOTE: &str = "model-note";
    /// "This view" or "Around route"; only with an active route.
    pub const WHERE: &str = "where";
    pub const DAYS: &str = "days";
    pub const WIND_ONLY: &str = "wind-only";
    pub const PROGRESS: &str = "progress";
    pub const ASK: &str = "ask";
    pub const ASK_ROW: &str = "ask-row";
    pub const ASK_YES: &str = "ask-yes";
    pub const ASK_NO: &str = "ask-no";
    pub const ACTIONS: &str = "actions";
    pub const DOWNLOAD: &str = "download";
    pub const OPEN_FILE: &str = "open-file";
    /// Opens the "Get forecast" panel.
    pub const GET_ANOTHER: &str = "get-another";
    pub const RESUME: &str = "resume";
    /// The line that says the forecast on show has ended.
    pub const ENDED: &str = "ended";
    /// Before the id of the Update button under that line.
    pub const ENDED_PREFIX: &str = "ended-";
    pub const USE_GFS: &str = "use-gfs";
    pub const SAVED_MSG: &str = "saved-msg";
    /// `msg-0`, `msg-1`…: what the last job said.
    pub const MSG: &str = "msg-";
    pub const SAVED: &str = "saved";
    pub const OFFER: &str = "offer";
    pub const OFFER_DELETE: &str = "offer-delete";
    /// "Storage full" after a download: the oldest forecast to delete.
    pub const FULL_OFFER: &str = "full-offer";
    pub const FULL_DELETE: &str = "full-delete";
    pub const FOOTER: &str = "footer";
    /// `ds-<id>`: one saved forecast (its parts add `-title`, `-info`, `-row`).
    pub const DS: &str = "ds-";
    /// `del-<id>`: Delete. `del-yes-<id>` and `del-no-<id>` answer the ask.
    pub const DEL: &str = "del-";
    pub const DEL_YES: &str = "del-yes-";
    pub const DEL_NO: &str = "del-no-";
    /// `up-<id>`: Update.
    pub const UP: &str = "up-";
}

/// Every word the panel shows itself (the job's own answers add the rest).
pub mod text {
    pub const GET: &str = "Get forecast";
    pub const SAVED: &str = "Saved";
    pub const AREA: &str = "Area";
    pub const AREA_ROUTE: &str = "Area · around route";
    pub const WHERE: &str = "Where";
    pub const THIS_VIEW: &str = "This view";
    pub const AROUND_ROUTE: &str = "Around route";
    pub const MODEL: &str = "Model";
    pub const DAYS: &str = "Days ahead";
    pub const WIND_ONLY: &str = "Wind only";
    pub const GET_BUTTON: &str = "Get forecast";
    pub const DOWNLOAD: &str = "Download";
    pub const OPEN_FILE: &str = "Open file…";
    pub const GET_ANOTHER: &str = "Get another forecast";
    pub const CANCEL: &str = "Cancel";
    pub const RESUME: &str = "Resume";
    pub const FORECAST: &str = "Forecast";
    pub const AROUND: &str = "Around";
    pub const USE_GFS: &str = "Use NOAA GFS";
    pub const DELETE: &str = "Delete";
    pub const UPDATE: &str = "Update";
    pub const DELETE_ASK: &str = "Delete?";
    pub const KEEP: &str = "Keep";
    pub const BUSY: &str = "Busy";
    pub const SET_AREA: &str = "Set area";
    pub const TOO_BIG: &str = crate::download::TOO_BIG;
    pub const STARTING: &str = "Starting";
    pub const UP_TO_DATE: &str = "Up to date";
    pub const NO_OTHER_SOURCE: &str = "No other source";
    pub const SAVED_NOT_ON_CHART: &str = "Saved, not on chart";
    /// Not "on chart": the app does not tell the plugin if a layer is shown.
    pub const LOADED: &str = "loaded";
    pub const CANT_START: &str = "Can't start";
    pub const STOPPED: &str = "Stopped";
}

/// A job-starting press this soon after a job ended (ms) is ignored.
pub const QUIET_MS: i64 = 400;

/// What the panel needs from outside, each time it is built.
pub struct Inputs<'a> {
    pub cat: &'a Catalogue,
    /// Ask before a download above this (MB).
    pub ask_above_mb: f64,
    /// Now, UTC ms (the age of a saved forecast).
    pub now_ms: i64,
}

impl<'a> Inputs<'a> {
    pub fn new(settings: &Settings, now_ms: i64) -> Inputs<'a> {
        Inputs {
            cat: download::catalogue(),
            ask_above_mb: settings.ask_above_mb,
            now_ms,
        }
    }
}

// ---------------------------------------------------------------- what the plugin remembers

/// What a job asks the plugin to start.
#[derive(Debug, Clone)]
pub enum Effect {
    None,
    Start { name: &'static str, args: Vec<Arg> },
}

/// How a line of a report is said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Warn,
}

/// What the last job said, and what the person may do about it.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub lines: Vec<(Tone, String)>,
    /// A download that was cut short, to fetch the rest: its arguments.
    pub resume: Option<Vec<Arg>>,
    /// GFS from NOAA is one tap away.
    pub use_gfs: bool,
    /// "Storage full": the oldest forecast the person may delete.
    pub offer: Option<OfferView>,
    /// The model the download was of.
    model: Option<String>,
}

impl Report {
    fn line(tone: Tone, text: impl Into<String>) -> Report {
        Report {
            lines: vec![(tone, text.into())],
            ..Report::default()
        }
    }
}

#[derive(Debug, Clone)]
struct Running {
    job: u64,
    fraction: Option<f32>,
    text: String,
}

/// One saved forecast as the panel lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedRow {
    pub id: String,
    pub title: String,
    /// The hour of the model run, UTC.
    pub run_hour: Option<u32>,
    pub saved_ms: i64,
    pub size_mb: f64,
    pub on_chart: bool,
    pub model: Option<String>,
    pub run_ms: i64,
    /// The middle of its area (latitude, longitude), when another saved
    /// forecast of its model would read the same.
    pub around: Option<(f64, f64)>,
    /// What Update asks for; `None` for a file and for an older download.
    pub update: Option<SavedRequest>,
}

/// The oldest forecast the person may delete to get under the limit.
#[derive(Debug, Clone, PartialEq)]
pub struct OfferView {
    pub id: String,
    pub text: String,
}

/// What is saved: read when the plugin starts and after each job.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SavedView {
    pub rows: Vec<SavedRow>,
    pub used_mb: f64,
    pub keep_mb: f64,
    pub offer: Option<OfferView>,
}

/// "ECMWF" for a model's title; anything else as it is.
fn short_name(title: &str) -> String {
    download::catalogue()
        .models()
        .iter()
        .find(|m| m.title == title)
        .map_or_else(|| title.to_string(), |m| m.short.clone())
}

fn title_of(index: &DatasetIndex) -> String {
    if index.model.is_some() {
        short_name(&index.name)
    } else {
        index.name.clone()
    }
}

fn run_hour(index: &DatasetIndex) -> Option<u32> {
    (index.model.is_some() && index.run_ms > 0)
        .then(|| (index.run_ms.div_euclid(3_600_000).rem_euclid(24)) as u32)
}

/// The same request again, for the newest run. The size was said yes to (or
/// needed no yes) when it was first asked.
fn update_args(model: &str, r: &SavedRequest) -> Vec<Arg> {
    let mut a: Vec<Arg> = vec![
        ("model".to_string(), Value::Text(model.to_string())),
        ("days".to_string(), Value::Int(i64::from(r.days))),
    ];
    for (n, v) in [
        ("west", r.area.west),
        ("south", r.area.south),
        ("east", r.area.east),
        ("north", r.area.north),
    ] {
        a.push((n.to_string(), Value::Float(v)));
    }
    a.push(("step_h".to_string(), Value::Int(i64::from(r.step_h))));
    a.push(("params".to_string(), Value::Text(r.params.clone())));
    a.push(("confirmed".to_string(), Value::Bool(true)));
    a
}

/// The middle of an area, which may cross 180°.
fn middle(a: &SavedArea) -> (f64, f64) {
    let width = (a.east - a.west).rem_euclid(360.0);
    let lon = (a.west + width / 2.0 + 180.0).rem_euclid(360.0) - 180.0;
    ((a.south + a.north) / 2.0, lon)
}

impl SavedView {
    /// The saved forecasts, newest first, with the keep limit applied.
    pub fn from_listing(listing: &Listing, on_chart: &BTreeSet<String>, keep_mb: f64) -> Self {
        let mut saved: Vec<&Saved> = listing.datasets.iter().collect();
        saved.sort_by_key(|s| std::cmp::Reverse((s.index.saved_ms, s.index.id.clone())));
        let rows = saved
            .iter()
            .map(|s| SavedRow {
                id: s.index.id.clone(),
                title: title_of(&s.index),
                run_hour: run_hour(&s.index),
                saved_ms: s.index.saved_ms,
                size_mb: s.bytes as f64 / MB,
                on_chart: on_chart.contains(&s.index.id),
                model: s.index.model.clone(),
                run_ms: s.index.run_ms,
                update: s.index.model.as_ref().and(s.index.request.clone()),
                around: s
                    .index
                    .area
                    .filter(|_| {
                        listing
                            .datasets
                            .iter()
                            .filter(|o| o.index.source == s.index.source)
                            .count()
                            > 1
                    })
                    .map(|a| middle(&a)),
            })
            .collect();
        let keep = keep_check(&listing.datasets, keep_mb, on_chart, None);
        let offer = keep.offer.and_then(|o| {
            let s = listing.datasets.iter().find(|s| s.index.id == o.dataset)?;
            let name = if s.index.model.is_some() {
                short_name(&s.index.name)
            } else {
                s.index.name.clone()
            };
            let who = match run_hour(&s.index) {
                Some(h) => format!("{name} {h:02}Z"),
                None => name,
            };
            Some(OfferView {
                id: o.dataset,
                text: format!(
                    "Over {} MB. Delete oldest ({who}, {} MB)?",
                    num(keep_mb),
                    fmt_mb(o.size_mb)
                ),
            })
        });
        SavedView {
            rows,
            used_mb: keep.used_mb,
            keep_mb,
            offer,
        }
    }
}

/// The panel's state: what the person chose, what the last job said, and
/// what is running.
#[derive(Debug, Clone)]
pub struct PanelState {
    model: String,
    days: u32,
    /// NOAA only: leave out all but the wind, for a slow link.
    wind_only: bool,
    /// Around the route rather than the view, while there is a route.
    use_route: bool,
    /// The view's box, as the app sent it (or the one typed).
    drawn: Option<Region>,
    /// The box around the active route, with its margin.
    route: Option<Region>,
    /// The size to confirm, in MB: the ask is showing.
    ask: Option<f64>,
    running: Option<Running>,
    report: Report,
    delete_ask: Option<String>,
    /// The arguments of the download last started from here.
    started: Option<Vec<Arg>>,
    saved: SavedView,
    /// When the last job ended (UTC ms): a press queued during it is not a
    /// new request.
    ended_ms: Option<i64>,
    /// The area and its kind as last shown: a press on another one starts
    /// nothing.
    shown: Option<(Option<Region>, bool)>,
    /// `use_route` and `shown` of the form opened "here", which keeps its
    /// own: see [`as_here`](Self::as_here).
    here_route: bool,
    here_shown: Option<(Option<Region>, bool)>,
    /// What a failed delete said, shown beside the saved list.
    saved_msg: Option<String>,
    /// Set when the forecast on show has no data left.
    forecast_ended: Option<Ended>,
}

impl Default for PanelState {
    fn default() -> Self {
        PanelState {
            model: GFS_MODEL.to_string(),
            days: 3,
            wind_only: false,
            use_route: true,
            drawn: None,
            route: None,
            ask: None,
            running: None,
            report: Report::default(),
            delete_ask: None,
            started: None,
            saved: SavedView::default(),
            ended_ms: None,
            shown: None,
            here_route: false,
            here_shown: None,
            saved_msg: None,
            forecast_ended: None,
        }
    }
}

/// Wind models first, then currents, each in the catalogue's order.
pub fn ordered_models(cat: &Catalogue) -> Vec<&Model> {
    let mut v: Vec<&Model> = cat.models().iter().collect();
    v.sort_by_key(|m| m.group == Group::Currents);
    v
}

fn max_days(m: &Model) -> u32 {
    (m.max_hours / 24).max(1)
}

/// The lengths offered, cut to what the model has.
fn day_options(m: &Model) -> Vec<u32> {
    let max = max_days(m);
    let mut v: Vec<u32> = [2, 3, 5, 7, 10].into_iter().filter(|d| *d <= max).collect();
    if max < 10 && v.last() != Some(&max) {
        v.push(max);
    }
    v
}

/// The step every request is made with: 3 h, or the model's own (AIFS, 6 h).
fn step_of(m: &Model) -> u32 {
    if m.steps_h.contains(&3) {
        3
    } else {
        m.steps_h.first().copied().unwrap_or(3)
    }
}

fn region_of(b: &GeoBox) -> Region {
    Region {
        south: b.south_deg,
        north: b.north_deg,
        west: b.west_deg,
        east: b.east_deg,
    }
}

fn geo_box(r: &Region) -> GeoBox {
    GeoBox {
        south_deg: r.south,
        west_deg: r.west,
        north_deg: r.north,
        east_deg: r.east,
    }
}

impl PanelState {
    /// The saved forecasts changed.
    pub fn set_saved(&mut self, saved: SavedView) {
        self.saved = saved;
        // An ask about a forecast that is gone is dropped.
        if let Some(id) = &self.delete_ask
            && !self.saved.rows.iter().any(|r| &r.id == id)
        {
            self.delete_ask = None;
        }
    }

    /// The active route's box changed (or there is none). The view's box is
    /// never dropped for it.
    pub fn set_route(&mut self, route: Option<Region>) {
        self.route = route;
    }

    fn area_key(&self) -> (Option<Region>, bool) {
        (self.area(), self.around_route())
    }

    /// Runs `f` as the Get form opened from "No forecast here": it starts on
    /// this view, also with a route, and what is picked there stays there.
    pub fn as_here<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let swap = |st: &mut Self| {
            std::mem::swap(&mut st.use_route, &mut st.here_route);
            std::mem::swap(&mut st.shown, &mut st.here_shown);
        };
        swap(self);
        let r = f(self);
        swap(self);
        r
    }

    /// The panel was set from this state: what the person sees is the area
    /// in it.
    pub fn mark_shown(&mut self) {
        self.shown = Some(self.area_key());
    }

    /// A job ended at this time.
    pub fn set_ended(&mut self, now_ms: i64) {
        self.ended_ms = Some(now_ms);
    }

    /// The area in use: around the route, or the view's.
    pub fn area(&self) -> Option<Region> {
        if self.around_route() {
            self.route
        } else {
            self.drawn
        }
    }

    fn around_route(&self) -> bool {
        self.use_route && self.route.is_some()
    }

    pub fn set_forecast_ended(&mut self, ended: Option<Ended>) {
        self.forecast_ended = ended;
    }

    pub fn forecast_ended(&self) -> Option<&Ended> {
        self.forecast_ended.as_ref()
    }

    /// How far the running job said it is.
    pub fn fraction(&self) -> Option<f32> {
        self.running.as_ref().and_then(|r| r.fraction)
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Chooses a model, as picking it in the list does.
    pub fn choose(&mut self, id: &str) {
        self.choose_model(id, download::catalogue());
    }

    /// Takes up what was last asked for, after a restart. Not its area: the
    /// next forecast is for what is on screen then.
    pub fn recall(&mut self, model: &str, days: u32, wind_only: bool) {
        let cat = download::catalogue();
        let Some(m) = cat.get(model) else { return };
        self.model = m.id.clone();
        self.days = days.clamp(1, max_days(m));
        self.wind_only = wind_only;
    }

    /// Shows a download the app was closed or killed in, to resume.
    pub fn restore(&mut self, asked: &Asked) {
        let r = &asked.request;
        self.recall(&asked.model, r.days, r.params == "wind");
        let mut args = update_args(&asked.model, r);
        args.push(("run".to_string(), Value::Text(asked.run.clone())));
        self.report = Report {
            resume: Some(args),
            model: Some(asked.model.clone()),
            ..Report::line(Tone::Info, text::STOPPED)
        };
    }

    /// The model chosen (a catalogue id).
    pub fn model_id(&self) -> &str {
        &self.model
    }

    fn model<'a>(&self, cat: &'a Catalogue) -> &'a Model {
        cat.get(&self.model)
            .or_else(|| cat.get(GFS_MODEL))
            .or_else(|| cat.models().first())
            .expect("the catalogue has models")
    }

    fn choose_model(&mut self, id: &str, cat: &Catalogue) {
        let Some(m) = cat.get(id) else { return };
        self.model = m.id.clone();
        self.days = self.days.clamp(1, max_days(m));
        self.report = Report::default();
        self.ask = None;
    }

    /// The arguments of the download job for what is chosen now.
    fn download_args(&self, cat: &Catalogue, confirmed: bool) -> Vec<Arg> {
        let m = self.model(cat);
        let mut a: Vec<Arg> = vec![
            ("model".to_string(), Value::Text(m.id.clone())),
            ("days".to_string(), Value::Int(i64::from(self.days))),
        ];
        // Always the box itself, never "around the route": the job reads the
        // route again when it runs, so a Resume could download another area.
        if let Some(r) = self.area() {
            for (n, v) in [
                ("west", r.west),
                ("south", r.south),
                ("east", r.east),
                ("north", r.north),
            ] {
                a.push((n.to_string(), Value::Float(v)));
            }
        }
        a.push(("step_h".to_string(), Value::Int(i64::from(step_of(m)))));
        if m.server == Server::Nomads {
            a.push((
                "params".to_string(),
                Value::Text(download::params_text(&self.params())),
            ));
        }
        if confirmed {
            a.push(("confirmed".to_string(), Value::Bool(true)));
        }
        a
    }

    /// What is asked of NOAA besides wind.
    fn params(&self) -> ParamSet {
        let on = !self.wind_only;
        ParamSet {
            gust: on,
            pressure: on,
            waves: on,
            rain: on,
        }
    }

    /// The request the choices make, when there is an area.
    fn request(&self, cat: &Catalogue) -> Option<sources::Request> {
        let m = self.model(cat);
        let area = self.area()?;
        let params = if m.server == Server::Nomads {
            self.params()
        } else {
            ParamSet::default()
        };
        Some(download::make_request(
            m,
            area,
            self.days,
            step_of(m),
            params,
        ))
    }

    /// About how big the download is, in MB.
    fn size_mb(&self, cat: &Catalogue) -> Option<f64> {
        let req = self.request(cat)?;
        Some(sources::estimate_bytes(&req, cat) as f64 / MB)
    }

    /// Why Download cannot work now, when it cannot (a running job is the
    /// whole row's reason, not this one's).
    fn download_off(&self, inp: &Inputs) -> Option<&'static str> {
        let Some(r) = self.request(inp.cat) else {
            return Some(text::SET_AREA);
        };
        if let Some(why) = download::plan_refusal(&r, inp.now_ms) {
            return Some(why);
        }
        download::too_big(&r, inp.now_ms).then_some(text::TOO_BIG)
    }

    // ------------------------------------------------------------ presses

    /// A press or a changed value. Returns the job to start, if any: the
    /// caller starts it and says how it went ([`started`](Self::started),
    /// [`start_failed`](Self::start_failed)).
    pub fn handle(&mut self, node: &str, action: UiAction, inp: &Inputs) -> Effect {
        let node = node.strip_prefix(ids::ENDED_PREFIX).unwrap_or(node);
        let cat = inp.cat;
        let press = matches!(action, UiAction::Press);
        match (node, &action) {
            (ids::AREA, UiAction::SetArea(b)) => {
                self.drawn = Some(region_of(b));
                self.use_route = false;
                self.ask = None;
            }
            (ids::MODEL, UiAction::SetChoice(i)) => {
                if let Some(m) = ordered_models(cat).get(*i as usize) {
                    let id = m.id.clone();
                    self.choose_model(&id, cat);
                }
            }
            (ids::WHERE, UiAction::SetChoice(i)) => {
                self.use_route = *i == 1;
                self.ask = None;
            }
            (ids::DAYS, UiAction::SetChoice(i)) => {
                if let Some(d) = day_options(self.model(cat)).get(*i as usize) {
                    self.days = *d;
                    self.ask = None;
                }
            }
            (ids::WIND_ONLY, UiAction::SetBool(on)) => {
                self.wind_only = *on;
                self.ask = None;
            }
            _ if !press => {}
            _ if self.running.is_some() => {}
            // A press that was waiting while a job ran is not a new request.
            _ if (matches!(
                node,
                ids::DOWNLOAD | ids::ASK_YES | ids::RESUME | ids::OPEN_FILE
            ) || node.starts_with(ids::UP))
                && self
                    .ended_ms
                    .is_some_and(|t| (0..QUIET_MS).contains(&(inp.now_ms - t))) => {}
            // The area changed (the route) since it was shown: show it first.
            (ids::DOWNLOAD | ids::ASK_YES, _)
                if self.shown.is_some_and(|k| k != self.area_key()) => {}
            // Off (no area, too big): a press that crossed an update.
            (ids::DOWNLOAD, _) if self.download_off(inp).is_some() => {}
            (ids::DOWNLOAD, _) => {
                self.report = Report::default();
                let ask = self
                    .request(cat)
                    .and_then(|r| download::ask_size_mb(&r, inp.ask_above_mb, inp.now_ms));
                match ask {
                    Some(mb) => self.ask = Some(mb),
                    None => return self.start_download(cat, false),
                }
            }
            (ids::ASK_YES, _) if self.ask.is_some() => {
                let asked = self.ask.take().unwrap_or(0.0);
                // What is chosen now may be bigger than what was asked.
                let now = self
                    .request(cat)
                    .and_then(|r| download::ask_size_mb(&r, inp.ask_above_mb, inp.now_ms));
                match now {
                    Some(mb) if mb > asked + 0.05 => self.ask = Some(mb),
                    _ => return self.start_download(cat, true),
                }
            }
            (ids::ASK_NO, _) => self.ask = None,
            (ids::OPEN_FILE, _) => {
                self.report = Report::default();
                self.ask = None;
                return Effect::Start {
                    name: "open-file",
                    args: Vec::new(),
                };
            }
            (ids::RESUME, _) => {
                if let Some(args) = self.report.resume.take() {
                    self.report = Report::default();
                    return Effect::Start {
                        name: "download",
                        args,
                    };
                }
            }
            (ids::USE_GFS, _) => {
                self.choose_model(GFS_MODEL, cat);
            }
            (ids::OFFER_DELETE, _) => {
                if let Some(o) = &self.saved.offer {
                    return delete_job(&o.id);
                }
            }
            (ids::FULL_DELETE, _) => {
                if let Some(o) = self.report.offer.take() {
                    return delete_job(&o.id);
                }
            }
            _ => {
                if let Some(id) = node.strip_prefix(ids::DEL_YES) {
                    self.delete_ask = None;
                    self.saved_msg = None;
                    return delete_job(id);
                } else if node.strip_prefix(ids::DEL_NO).is_some() {
                    self.delete_ask = None;
                } else if let Some(id) = node.strip_prefix(ids::DEL) {
                    self.delete_ask = Some(id.to_string());
                } else if let Some(id) = node.strip_prefix(ids::UP)
                    && let Some(row) = self.saved.rows.iter().find(|r| r.id == id)
                    && let (Some(model), Some(request)) = (&row.model, &row.update)
                {
                    let args = update_args(model, request);
                    self.report = Report::default();
                    self.ask = None;
                    return Effect::Start {
                        name: "download",
                        args,
                    };
                }
            }
        }
        Effect::None
    }

    fn start_download(&mut self, cat: &Catalogue, confirmed: bool) -> Effect {
        let args = self.download_args(cat, confirmed);
        Effect::Start {
            name: "download",
            args,
        }
    }

    /// The job was started: show its progress. The arguments of a download
    /// are kept, for Resume.
    pub fn started(&mut self, job: u64, name: &str, args: Vec<Arg>) {
        self.running = Some(Running {
            job,
            fraction: None,
            text: text::STARTING.to_string(),
        });
        self.report = Report::default();
        self.ask = None;
        if name == "download" {
            self.started = Some(args);
            // The next forecast starts from what is on screen then.
            self.drawn = None;
            self.use_route = true;
            self.here_route = false;
        }
    }

    /// A call that is not a job found the job still shown as running. Calls
    /// come one at a time, so that job is gone (it was cancelled before it
    /// ran, and never ended): show it stopped. True if it was shown.
    pub fn lose_job(&mut self) -> bool {
        if self.running.take().is_none() {
            return false;
        }
        self.ask = None;
        self.report = Report::line(Tone::Info, text::STOPPED);
        true
    }

    /// The engine would not start the job.
    pub fn start_failed(&mut self, busy: bool) {
        let t = if busy { text::BUSY } else { text::CANT_START };
        self.report = Report::line(Tone::Warn, t);
    }

    /// The job says how far it is. True if this is the job shown.
    pub fn set_progress(&mut self, job: u64, fraction: Option<f32>, text: &str) -> bool {
        match &mut self.running {
            Some(r) if r.job == job => {
                r.fraction = fraction;
                r.text = text.to_string();
                true
            }
            _ => false,
        }
    }

    /// A job ended. `result` is its JSON answer, or why it failed.
    pub fn job_ended(&mut self, job: u64, name: &str, result: Result<&str, &str>, cat: &Catalogue) {
        if self.running.as_ref().is_some_and(|r| r.job == job) {
            self.running = None;
        }
        self.ask = None;
        if name == "delete-dataset" {
            self.saved_msg = None;
        }
        let json = result.map(|t| serde_json::from_str::<Json>(t).unwrap_or(Json::Null));
        self.report = match (name, json) {
            ("delete-dataset", Err(why)) => {
                self.saved_msg = Some(why.to_string());
                Report::default()
            }
            (_, Err(why)) => Report::line(Tone::Warn, why),
            ("download", Ok(j)) => {
                if j["status"] == "needs-confirm" {
                    // The panel asks first; a job started elsewhere asks here.
                    self.ask = j["size_mb"].as_f64();
                    Report::default()
                } else {
                    report_download(&j, self.started.as_deref(), cat)
                }
            }
            ("open-file", Ok(j)) => report_open(&j),
            _ => Report::default(),
        };
    }

    #[cfg(test)]
    pub fn report(&self) -> &Report {
        &self.report
    }
}

fn delete_job(id: &str) -> Effect {
    Effect::Start {
        name: "delete-dataset",
        args: vec![("dataset".to_string(), Value::Text(id.to_string()))],
    }
}

// ---------------------------------------------------------------- what a job said

fn s(j: &Json, key: &str) -> Option<String> {
    j[key]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

fn list(j: &Json, key: &str) -> Vec<String> {
    j[key]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// "Not shown: …" and "Unreadable: …", for a file or a download that has them.
fn extra_lines(j: &Json) -> Vec<(Tone, String)> {
    let mut out = Vec::new();
    let not_shown = plain_names(&list(j, "not_shown"));
    if !not_shown.is_empty() {
        out.push((Tone::Info, format!("Not shown: {}", not_shown.join(", "))));
    }
    let bad: Vec<String> = j["bad"]
        .as_array()
        .map(|a| a.iter().filter_map(|b| s(b, "name")).collect())
        .unwrap_or_default();
    if !bad.is_empty() {
        out.push((Tone::Warn, format!("Unreadable: {}", unreadable(&bad))));
    }
    out
}

/// What a GRIB parameter is called, for the ones a sailor may ask about.
fn plain_name(raw: &str) -> Option<&'static str> {
    let base = raw.split(" (discipline").next().unwrap_or(raw);
    Some(match base {
        "Temperature" => "air temp",
        "Dew point temperature" => "dew point",
        "Relative humidity" => "humidity",
        "Precipitable water" => "water vapour",
        "Wind direction" => "wind direction",
        "Wind speed" => "wind speed",
        "Pressure" => "surface pressure",
        "Geopotential height" => "height",
        "Total cloud cover" => "cloud",
        "CAPE" => "CAPE",
        "Direction of wind waves"
        | "Significant height of wind waves"
        | "Mean period of wind waves" => "wind waves",
        "Direction of swell waves"
        | "Significant height of swell waves"
        | "Mean period of swell waves" => "swell",
        "Water temperature" => "sea temp",
        _ => return None,
    })
}

/// Plain names, each once; what has none is counted: "other (2)". A name
/// that is plain already stays as it is.
fn plain_names(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut other: Vec<&str> = Vec::new();
    for r in raw {
        let coded = r.contains("(discipline") || r.starts_with("GRIB1 parameter");
        let name = if coded {
            plain_name(r).map(str::to_string)
        } else {
            Some(r.clone())
        };
        match name {
            Some(n) if !out.contains(&n) => out.push(n),
            Some(_) => {}
            None if !other.contains(&r.as_str()) => other.push(r),
            None => {}
        }
    }
    if !other.is_empty() {
        out.push(format!("other ({})", other.len()));
    }
    out
}

/// "message 14", "message 15" are "messages 14, 15"; other names as they are.
fn unreadable(names: &[String]) -> String {
    let numbers: Vec<&str> = names
        .iter()
        .filter_map(|n| n.strip_prefix("message "))
        .collect();
    if numbers.len() == names.len() {
        format!("messages {}", numbers.join(", "))
    } else {
        names.join(", ")
    }
}

/// "Wind, Pressure, Wave height" are "wind, pressure, waves".
fn on_chart_names(j: &Json) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in j["on_chart"].as_array().into_iter().flatten() {
        let label = s(u, "label").unwrap_or_default().to_lowercase();
        let name = if label.starts_with("wave") {
            "waves".to_string()
        } else {
            label
        };
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

fn report_open(j: &Json) -> Report {
    let mut r = Report::default();
    match j["status"].as_str() {
        Some("opened") => {
            let names = on_chart_names(j);
            if names.is_empty() {
                r.lines
                    .push((Tone::Warn, text::SAVED_NOT_ON_CHART.to_string()));
            } else {
                r.lines
                    .push((Tone::Info, format!("Opened: {}", names.join(", "))));
            }
            r.lines.extend(extra_lines(j));
        }
        Some("failed") => {
            let why = s(j, "reason").unwrap_or_else(|| "Failed".to_string());
            r.lines.push((Tone::Warn, why));
            r.lines.extend(extra_lines(j));
        }
        _ => {}
    }
    r
}

/// "2026122106" is "06Z".
fn run_text(run: &str) -> Option<String> {
    (run.len() == 10 && run.bytes().all(|b| b.is_ascii_digit())).then(|| format!("{}Z", &run[8..]))
}

fn report_download(j: &Json, started: Option<&[Arg]>, cat: &Catalogue) -> Report {
    let mut r = Report {
        model: s(j, "name")
            .and_then(|n| cat.models().iter().find(|m| m.title == n))
            .map(|m| m.id.clone()),
        ..Report::default()
    };
    match j["status"].as_str() {
        Some("done") => {
            let on_chart = !on_chart_names(j).is_empty();
            if !on_chart && j["not_on_chart"].as_array().is_some_and(|a| !a.is_empty()) {
                r.lines
                    .push((Tone::Warn, text::SAVED_NOT_ON_CHART.to_string()));
            } else {
                let name = s(j, "name").map(|n| short_name(&n)).unwrap_or_default();
                let run = s(j, "run").and_then(|t| run_text(&t));
                let what = [Some(name), run]
                    .into_iter()
                    .flatten()
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                r.lines.push((
                    Tone::Info,
                    format!("Forecast ready: {what}").trim_end().to_string(),
                ));
            }
            r.lines.extend(extra_lines(j));
        }
        Some("up-to-date") => r.lines.push((Tone::Info, text::UP_TO_DATE.to_string())),
        Some("stopped") => {
            let kept = j["steps_kept"].as_u64().unwrap_or(0);
            match (kept, j["of"].as_u64()) {
                (k, Some(n)) if k > 0 => r
                    .lines
                    .push((Tone::Info, format!("Stopped. {k} of {n} steps kept."))),
                _ => r.lines.push((Tone::Info, "Stopped.".to_string())),
            }
            r.resume = resume_args(j, started);
        }
        Some("failed") => {
            let why = s(j, "reason").unwrap_or_else(|| "Failed".to_string());
            r.lines.push((Tone::Warn, why.clone()));
            // Part of it was kept: say so, and the rest can be fetched.
            if let (k @ 1.., Some(n)) = (j["steps_kept"].as_u64().unwrap_or(0), j["of"].as_u64()) {
                r.lines.push((Tone::Info, format!("{k} of {n} steps kept")));
                r.resume = resume_args(j, started);
            }
            if j["offer_gfs"].as_bool() == Some(true) {
                r.use_gfs = true;
            } else if no_other_source(j, &why, cat) {
                r.lines
                    .push((Tone::Warn, text::NO_OTHER_SOURCE.to_string()));
            }
            if let (Some(id), Some(name)) = (s(&j["offer"], "dataset"), s(&j["offer"], "name")) {
                r.offer = Some(OfferView {
                    id,
                    text: format!(
                        "Delete oldest ({}, {} MB)?",
                        short_name(&name),
                        fmt_mb(j["offer"]["size_mb"].as_f64().unwrap_or(0.0))
                    ),
                });
            }
        }
        _ => {}
    }
    r
}

/// "No internet. Still showing the one 31 h old.": the newest of that model
/// on the chart, else the newest of any.
fn still_showing(st: &PanelState, why: &str, now_ms: i64) -> String {
    if !download::is_plain_failure(why) {
        return why.to_string();
    }
    let shown = || st.saved.rows.iter().filter(|r| r.on_chart && r.run_ms > 0);
    let row = shown()
        .filter(|r| r.model == st.report.model)
        .max_by_key(|r| r.run_ms)
        .or_else(|| shown().max_by_key(|r| r.run_ms));
    match row {
        Some(r) => {
            let h = (now_ms - r.run_ms).max(0) / 3_600_000;
            format!("{why}. Still showing the one {h} h old.")
        }
        None => why.to_string(),
    }
}

/// The rest of a cut download: the same request, that run, yes. `None` when
/// nothing was kept or the run is not known.
fn resume_args(j: &Json, started: Option<&[Arg]>) -> Option<Vec<Arg>> {
    let kept = j["steps_kept"].as_u64().unwrap_or(0);
    let (true, Some(run), Some(args)) = (kept > 0, s(j, "run"), started) else {
        return None;
    };
    let mut a: Vec<Arg> = args
        .iter()
        .filter(|(n, _)| n != "run" && n != "confirmed")
        .cloned()
        .collect();
    a.push(("run".to_string(), Value::Text(run)));
    a.push(("confirmed".to_string(), Value::Bool(true)));
    Some(a)
}

/// A currents model that did not answer: GFS has no currents.
fn no_other_source(j: &Json, why: &str, cat: &Catalogue) -> bool {
    let bosun = j["source"].as_str() == Some(Server::Bosun.host());
    let currents = s(j, "name")
        .and_then(|n| cat.models().iter().find(|m| m.title == n))
        .is_some_and(|m| m.group == Group::Currents);
    bosun && currents && download::is_no_answer(why)
}

/// The most characters of a reason the chip shows.
const REASON_MAX: usize = 100;

fn cut(t: &str) -> String {
    if t.chars().count() <= REASON_MAX {
        t.to_string()
    } else {
        let head: String = t.chars().take(REASON_MAX - 1).collect();
        format!("{}…", head.trim_end())
    }
}

/// The line a finished job returns to the engine, which the app shows on the
/// chip when the panel is closed: a short phrase, or the reason it failed.
/// `result` is the job's own JSON answer (what the panel reads), or its
/// error.
pub fn job_line(name: &str, result: Result<&str, &str>) -> Result<String, String> {
    let j = match result {
        Ok(t) => serde_json::from_str::<Json>(t).unwrap_or(Json::Null),
        Err(why) => return Err(cut(why)),
    };
    let failed = |j: &Json| Err(cut(&s(j, "reason").unwrap_or_else(|| "Failed".to_string())));
    match (name, j["status"].as_str()) {
        ("download", Some("done")) => {
            if on_chart_names(&j).is_empty()
                && j["not_on_chart"].as_array().is_some_and(|a| !a.is_empty())
            {
                return Ok(text::SAVED_NOT_ON_CHART.to_string());
            }
            let what = s(&j, "name").map(|n| short_name(&n));
            let run = s(&j, "run").and_then(|t| run_text(&t));
            Ok(match (what, run) {
                (Some(w), Some(r)) => format!("{w} {r} ready"),
                (Some(w), None) => format!("{w} ready"),
                _ => "Forecast ready".to_string(),
            })
        }
        ("download", Some("up-to-date")) => Ok(text::UP_TO_DATE.to_string()),
        ("download", Some("stopped")) => {
            let kept = j["steps_kept"].as_u64().unwrap_or(0);
            Ok(match (kept, j["of"].as_u64()) {
                (k, Some(n)) if k > 0 => format!("Stopped: {k} of {n} steps"),
                _ => "Stopped".to_string(),
            })
        }
        ("download", Some("needs-confirm")) => Ok(format!(
            "{} MB: confirm in the panel",
            fmt_mb(j["size_mb"].as_f64().unwrap_or(0.0))
        )),
        ("open-file", Some("opened")) => {
            let names = on_chart_names(&j);
            Ok(if names.is_empty() {
                text::SAVED_NOT_ON_CHART.to_string()
            } else {
                format!("Opened: {}", names.join(", "))
            })
        }
        ("open-file", Some("cancelled")) => Ok("No file".to_string()),
        (_, Some("failed")) => failed(&j),
        ("delete-dataset", _) => Ok("Deleted".to_string()),
        _ => Ok("Done".to_string()),
    }
}

// ---------------------------------------------------------------- words and numbers

/// A whole number, or one decimal.
fn num(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{}", v.round())
    } else {
        format!("{v:.1}")
    }
}

/// Megabytes: one decimal under 10, whole above.
fn fmt_mb(v: f64) -> String {
    if v <= 0.0 {
        "0".to_string()
    } else if v < 10.0 {
        format!("{:.1}", v.max(0.1))
    } else {
        format!("{:.0}", v)
    }
}

fn ago(now_ms: i64, then_ms: i64) -> String {
    let h = (now_ms - then_ms).max(0) / 3_600_000;
    match h {
        0 => "now".to_string(),
        1..=47 => format!("{h} h ago"),
        _ => format!("{} d ago", h / 24),
    }
}

/// Whose model, how fine and how far, and who learns the area.
fn model_note(m: &Model) -> String {
    format!("{} {} sees the area.", m.about, who(m))
}

fn who(m: &Model) -> &'static str {
    match m.server {
        Server::Nomads => Server::Nomads.host(),
        Server::Bosun => Server::Bosun.host(),
    }
}

// ---------------------------------------------------------------- the tree

fn node(id: &str, kind: UiKind, children: Vec<Node>) -> Node {
    Node::new(id, kind, children)
}

fn label(id: &str, text: &str, style: TextStyle) -> Node {
    node(
        id,
        UiKind::Text(UiText {
            text: text.to_string(),
            style,
        }),
        vec![],
    )
}

fn status(id: &str, tone: Tone, text: &str) -> Node {
    node(
        id,
        UiKind::Status(UiStatus {
            level: match tone {
                Tone::Info => Level::Info,
                Tone::Warn => Level::Warning,
            },
            text: text.to_string(),
        }),
        vec![],
    )
}

fn button(id: &str, text: &str, style: ButtonStyle) -> Node {
    node(
        id,
        UiKind::Button(UiButton {
            label: text.to_string(),
            style,
        }),
        vec![],
    )
}

fn toggle(id: &str, text: &str, on: bool) -> Node {
    node(
        id,
        UiKind::Toggle(UiToggle {
            label: text.to_string(),
            on,
        }),
        vec![],
    )
}

/// The progress bar: with the job's id, the app adds Cancel.
pub fn progress_node(state: &PanelState) -> Option<Node> {
    let r = state.running.as_ref()?;
    Some(node(
        ids::PROGRESS,
        UiKind::Progress(UiProgress {
            job: Some(r.job),
            fraction: r.fraction,
            text: r.text.clone(),
        }),
        vec![],
    ))
}

/// The menu's panel: the Get form while nothing is saved, else what the last
/// job said, "Get another forecast" and the saved forecasts.
pub fn render_main(state: &PanelState, inp: &Inputs) -> Node {
    if state.saved.rows.is_empty() {
        return render(state, inp);
    }
    let mut kids = Vec::new();
    if let Some(e) = &state.forecast_ended {
        kids.push(node(
            ids::ENDED,
            UiKind::Rows(UiRows {
                label: text::FORECAST.to_string(),
                rows: vec![UiRow {
                    id: ids::ENDED.to_string(),
                    title: format!("{} ended", e.name),
                    detail: vec![Cell::Time(e.at_ms)],
                    value: None,
                    level: Level::Warning,
                }],
                selected: None,
            }),
            vec![],
        ));
        if let Some(id) = &e.update {
            let update = button(
                &format!("{}{}{id}", ids::ENDED_PREFIX, ids::UP),
                &format!("{} {}", text::UPDATE, e.name),
                ButtonStyle::Primary,
            );
            kids.push(update.off_if(state.running.as_ref().map(|_| text::BUSY)));
        }
    }
    kids.extend(report_nodes(state, inp));
    kids.push(button(
        ids::GET_ANOTHER,
        text::GET_ANOTHER,
        ButtonStyle::Primary,
    ));
    kids.push(saved_section(state, inp));
    node(ids::ROOT, UiKind::Column, kids)
}

/// The "Get forecast" panel.
pub fn render_get(state: &PanelState, inp: &Inputs) -> Node {
    node(ids::ROOT, UiKind::Column, vec![get_section(state, inp)])
}

/// The form and the saved forecasts together.
pub fn render(state: &PanelState, inp: &Inputs) -> Node {
    node(
        ids::ROOT,
        UiKind::Column,
        vec![get_section(state, inp), saved_section(state, inp)],
    )
}

fn get_section(st: &PanelState, inp: &Inputs) -> Node {
    let cat = inp.cat;
    let models = ordered_models(cat);
    let m = st.model(cat);
    let mut kids = Vec::new();

    kids.push(
        node(
            ids::AREA,
            UiKind::Area(UiArea {
                label: if st.around_route() {
                    text::AREA_ROUTE
                } else {
                    text::AREA
                }
                .to_string(),
                // Only the route's box moves the chart. With none, the app
                // takes what is on screen: an old box handed back would
                // jump the chart to it.
                at: st.route.filter(|_| st.use_route).map(|r| geo_box(&r)),
            }),
            vec![],
        )
        // The app picks the area on the live chart; without that, this is
        // the area field.
        .hint("area", "view"),
    );

    if st.route.is_some() {
        kids.push(node(
            ids::WHERE,
            UiKind::Choice(UiChoice {
                label: text::WHERE.to_string(),
                options: vec![text::THIS_VIEW.to_string(), text::AROUND_ROUTE.to_string()],
                selected: u32::from(st.around_route()),
            }),
            vec![],
        ));
    }

    kids.push(node(
        ids::MODEL,
        UiKind::Choice(UiChoice {
            label: text::MODEL.to_string(),
            options: models.iter().map(|x| x.short.clone()).collect(),
            selected: models.iter().position(|x| x.id == m.id).unwrap_or(0) as u32,
        }),
        vec![],
    ));
    kids.push(label(ids::MODEL_NOTE, &model_note(m), TextStyle::Caption));

    let days = st.days.clamp(1, max_days(m));
    let options = day_options(m);
    kids.push(node(
        ids::DAYS,
        UiKind::Choice(UiChoice {
            label: text::DAYS.to_string(),
            selected: options.iter().rposition(|d| *d <= days).unwrap_or(0) as u32,
            options: options.iter().map(u32::to_string).collect(),
        }),
        vec![],
    ));

    if m.server == Server::Nomads {
        kids.push(toggle(ids::WIND_ONLY, text::WIND_ONLY, st.wind_only));
    }

    let busy = st.running.is_some();
    kids.extend(report_nodes(st, inp));
    match st.ask {
        Some(mb) if !busy => {
            kids.push(status(
                ids::ASK,
                Tone::Warn,
                &format!("{} MB. Download?", fmt_mb(mb)),
            ));
            kids.push(node(
                ids::ASK_ROW,
                UiKind::Row,
                vec![
                    button(ids::ASK_YES, text::DOWNLOAD, ButtonStyle::Primary),
                    button(ids::ASK_NO, text::CANCEL, ButtonStyle::Normal),
                ],
            ));
        }
        _ => {
            // While a job runs the whole row is off, with one reason.
            let off = st.download_off(inp);
            let words = match st.size_mb(cat) {
                Some(mb) if off != Some(text::TOO_BIG) => {
                    format!("{}, {} MB", text::GET_BUTTON, fmt_mb(mb))
                }
                _ => text::GET_BUTTON.to_string(),
            };
            let download = button(ids::DOWNLOAD, &words, ButtonStyle::Primary).off_if(if busy {
                None
            } else {
                off
            });
            let row = node(
                ids::ACTIONS,
                UiKind::Row,
                vec![
                    download,
                    button(ids::OPEN_FILE, text::OPEN_FILE, ButtonStyle::Normal),
                ],
            );
            kids.push(if busy { row.off(text::BUSY) } else { row });
        }
    }

    node(ids::GET, UiKind::Section(text::GET.to_string()), kids)
}

/// The running job's bar, or what the last one said and what the person may
/// do about it.
pub fn report_nodes(st: &PanelState, inp: &Inputs) -> Vec<Node> {
    let mut kids = Vec::new();
    if let Some(p) = progress_node(st) {
        kids.push(p);
    } else {
        for (i, (tone, t)) in st.report.lines.iter().enumerate() {
            let t = still_showing(st, t, inp.now_ms);
            kids.push(status(&format!("{}{i}", ids::MSG), *tone, &t));
        }
        if st.report.resume.is_some() {
            kids.push(button(ids::RESUME, text::RESUME, ButtonStyle::Primary));
        }
        if st.report.use_gfs {
            kids.push(button(ids::USE_GFS, text::USE_GFS, ButtonStyle::Primary));
        }
        if let Some(o) = &st.report.offer {
            kids.push(status(ids::FULL_OFFER, Tone::Warn, &o.text));
            kids.push(button(ids::FULL_DELETE, text::DELETE, ButtonStyle::Danger));
        }
    }
    kids
}

fn saved_section(st: &PanelState, inp: &Inputs) -> Node {
    let mut kids = Vec::new();
    if let Some(m) = &st.saved_msg {
        kids.push(status(ids::SAVED_MSG, Tone::Warn, m));
    }
    if let Some(o) = &st.saved.offer {
        kids.push(status(ids::OFFER, Tone::Warn, &o.text));
        kids.push(button(ids::OFFER_DELETE, text::DELETE, ButtonStyle::Danger));
    }
    for row in &st.saved.rows {
        kids.push(saved_row(st, row, inp));
    }
    kids.push(label(
        ids::FOOTER,
        &format!(
            "{} of {} MB",
            fmt_mb(st.saved.used_mb),
            num(st.saved.keep_mb)
        ),
        TextStyle::Caption,
    ));
    let section = node(ids::SAVED, UiKind::Section(text::SAVED.to_string()), kids);
    // One reason for the whole list while a job runs.
    if st.running.is_some() {
        section.off(text::BUSY)
    } else {
        section
    }
}

fn saved_row(st: &PanelState, row: &SavedRow, inp: &Inputs) -> Node {
    let mut parts = Vec::new();
    if let Some(h) = row.run_hour {
        parts.push(format!("{h:02}Z"));
    }
    parts.push(ago(inp.now_ms, row.saved_ms));
    parts.push(format!("{} MB", fmt_mb(row.size_mb)));
    let mut info = parts.join(" · ");
    if row.on_chart {
        info.push_str(" · ");
        info.push_str(text::LOADED);
    }
    let id = &row.id;
    let buttons = if st.delete_ask.as_deref() == Some(id) {
        node(
            &format!("{}{id}-row", ids::DS),
            UiKind::Row,
            vec![
                label(
                    &format!("{}{id}-ask", ids::DS),
                    text::DELETE_ASK,
                    TextStyle::Body,
                ),
                button(
                    &format!("{}{id}", ids::DEL_YES),
                    text::DELETE,
                    ButtonStyle::Danger,
                ),
                button(
                    &format!("{}{id}", ids::DEL_NO),
                    text::KEEP,
                    ButtonStyle::Normal,
                ),
            ],
        )
    } else {
        let delete = button(
            &format!("{}{id}", ids::DEL),
            text::DELETE,
            ButtonStyle::Normal,
        );
        if row.update.is_some() {
            let update = button(
                &format!("{}{id}", ids::UP),
                text::UPDATE,
                ButtonStyle::Normal,
            );
            node(
                &format!("{}{id}-row", ids::DS),
                UiKind::Row,
                vec![update, delete],
            )
        } else {
            delete
        }
    };
    let mut kids = vec![label(
        &format!("{}{id}-title", ids::DS),
        &row.title,
        TextStyle::Body,
    )];
    if let Some((lat, lon)) = row.around {
        // A position is written by the app, the person's way.
        let at = format!("{}{id}-around", ids::DS);
        kids.push(node(
            &at,
            UiKind::Rows(UiRows {
                label: String::new(),
                rows: vec![UiRow {
                    id: at.clone(),
                    title: text::AROUND.to_string(),
                    detail: vec![Cell::Position(LatLon {
                        lat_deg: lat,
                        lon_deg: lon,
                    })],
                    value: None,
                    level: Level::Info,
                }],
                selected: None,
            }),
            vec![],
        ));
    }
    kids.push(label(
        &format!("{}{id}-info", ids::DS),
        &info,
        TextStyle::Caption,
    ));
    kids.push(buttons);
    node(&format!("{}{id}", ids::DS), UiKind::Column, kids)
}

#[cfg(test)]
mod tests;
