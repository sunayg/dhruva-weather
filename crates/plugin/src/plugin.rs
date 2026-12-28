// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin: glue between the host API and the rest of the crate.
//!
//! The logic is in `datasets.rs` and `publish.rs` and runs natively in tests.
//! Here the host's calls are made to fit their small traits.

use crate::area;
use crate::datasets::{self, OpenCtx, OpenResult, PickedSource};
use crate::download::{self, Deps, DownloadCtx, GapPacer, NoticeLevel};
use crate::offers::{self, PANEL};
use crate::publish::{self, Clock, FieldSink, Publisher, SinkError};
use crate::settings::Settings;
use crate::store::{Store, StoreError};
use dhruva_plugin_sdk::dhruva::plugin::fields::FieldMeta;
use dhruva_plugin_sdk::dhruva::plugin::storage as raw;
use dhruva_plugin_sdk::prelude::*;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// File types the picker offers.
const EXTENSIONS: [&str; 6] = ["grb", "grb2", "grib", "grib2", "gz", "bz2"];

fn warn(text: String) {
    log::log(&LogLine {
        level: LogLevel::Warn,
        text,
    });
}

/// Tries a storage call again while the engine says `busy`.
fn retry<T>(mut f: impl FnMut() -> Result<T, HostError>) -> Result<T, HostError> {
    let mut wait = Duration::from_millis(10);
    for _ in 0..5 {
        match f() {
            Err(HostError::Busy) => {
                std::thread::sleep(wait);
                wait *= 2;
            }
            other => return other,
        }
    }
    f()
}

fn store_error(e: HostError) -> StoreError {
    match e {
        HostError::TooLarge => StoreError::NoRoom,
        HostError::Unavailable(m) if m.starts_with("no room") => StoreError::NoRoom,
        HostError::Busy => StoreError::Busy,
        HostError::InvalidInput(m) if m.contains("no such file") => StoreError::Missing(m),
        other => StoreError::Other(format!("{other:?}")),
    }
}

/// The plugin's data folder, through the host.
struct HostStore;

impl Store for HostStore {
    fn read(&self, name: &str, offset: u64, len: u32) -> Result<Vec<u8>, StoreError> {
        retry(|| raw::read(name, offset, len)).map_err(store_error)
    }
    fn write(&self, name: &str, offset: u64, data: &[u8]) -> Result<(), StoreError> {
        retry(|| raw::write(name, offset, data)).map_err(store_error)
    }
    fn size(&self, name: &str) -> Result<Option<u64>, StoreError> {
        retry(|| raw::size(name)).map_err(store_error)
    }
    fn list(&self) -> Result<Vec<(String, u64)>, StoreError> {
        retry(raw::list)
            .map(|v| v.into_iter().map(|f| (f.name, f.size_bytes)).collect())
            .map_err(store_error)
    }
    fn remove(&self, name: &str) -> Result<(), StoreError> {
        retry(|| raw::remove(name)).map_err(store_error)
    }
    fn rename(&self, from: &str, to: &str) -> Result<(), StoreError> {
        retry(|| raw::rename(from, to)).map_err(store_error)
    }
    fn set_size(&self, name: &str, size: u64) -> Result<(), StoreError> {
        retry(|| raw::set_size(name, size)).map_err(store_error)
    }
}

fn sink_error(e: HostError) -> SinkError {
    match e {
        HostError::TooLarge => SinkError::TooLarge,
        HostError::Busy | HostError::RateLimited => SinkError::Busy,
        HostError::InvalidInput(m) => SinkError::Invalid(m),
        other => SinkError::Other(format!("{other:?}")),
    }
}

/// The engine's field store, through the host.
struct HostSink;

impl FieldSink for HostSink {
    fn list(&mut self) -> Result<Vec<(String, FieldMeta)>, SinkError> {
        fields::list_fields()
            .map(|v| v.into_iter().map(|f| (f.id, f.meta)).collect())
            .map_err(sink_error)
    }
    fn publish(&mut self, meta: FieldMeta, grids: Vec<fields::Grid>) -> Result<String, SinkError> {
        fields::publish(&meta, &grids).map_err(sink_error)
    }
    fn replace(
        &mut self,
        id: &str,
        meta: FieldMeta,
        grids: Vec<fields::Grid>,
    ) -> Result<(), SinkError> {
        fields::replace(id, &meta, &grids).map_err(sink_error)
    }
    fn remove(&mut self, id: &str) -> Result<(), SinkError> {
        fields::remove(id).map_err(sink_error)
    }
    fn remove_dataset(&mut self, dataset: &str) -> Result<(), SinkError> {
        fields::remove_dataset(dataset).map_err(sink_error)
    }
}

/// Milliseconds on a clock that only goes forward.
struct Mono;

impl Clock for Mono {
    fn now_ms(&self) -> u64 {
        thread_local! { static START: Instant = Instant::now(); }
        START.with(|s| s.elapsed().as_millis() as u64)
    }
}

fn wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

struct Picked(files::PickedFile);

impl PickedSource for Picked {
    fn name(&self) -> String {
        self.0.name()
    }
    fn size(&self) -> u64 {
        self.0.size_bytes()
    }
    fn read(&self, offset: u64, len: u64) -> Result<Vec<u8>, String> {
        self.0.read(offset, len).map_err(|e| format!("{e:?}"))
    }
}

/// What the plugin remembers between calls: the fields still waiting to go
/// on the chart, and which datasets are on it.
#[derive(Default)]
struct State {
    publisher: Publisher,
    /// When the last NOAA request started (on `Mono`): a job that follows a
    /// stop keeps the gap.
    last_nomads_ms: Option<u64>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn warn_bad(report: &publish::Report) {
    for b in &report.bad {
        warn(format!(
            "Saved forecast {} cannot be used: {}",
            b.name, b.reason
        ));
    }
}

/// Puts the saved forecasts on the chart, within the time `init` has.
fn publish_saved() {
    let store = HostStore;
    let listing = match datasets::list_datasets(&store) {
        Ok(l) => l,
        Err(e) => return warn(format!("Cannot list the saved forecasts: {e}")),
    };
    for b in &listing.bad {
        warn(format!(
            "Saved forecast {} cannot be used: {}",
            b.name, b.reason
        ));
    }
    let index: Vec<_> = listing.datasets.iter().map(|s| s.index.clone()).collect();
    let mut p = Publisher::new(publish::plan_units(&index));
    let report = p.step(&store, &mut HostSink, &Mono, publish::INIT_BUDGET_MS);
    warn_bad(&report);
    STATE.with(|s| {
        if let Ok(mut st) = s.try_borrow_mut() {
            st.publisher = p;
        }
    });
}

/// Puts a little more of what is waiting on the chart. Called from every
/// call the plugin gets; does nothing when nothing waits.
fn drain() {
    STATE.with(|s| {
        let Ok(mut st) = s.try_borrow_mut() else {
            return;
        };
        let p = &mut st.publisher;
        if p.remaining() == 0 {
            return;
        }
        let report = p.step(&HostStore, &mut HostSink, &Mono, publish::CALL_BUDGET_MS);
        warn_bad(&report);
    });
}

/// The store dropped one of our fields to make room (or it was removed):
/// forget that it is on the chart.
fn field_dropped(id: &str) {
    STATE.with(|s| {
        if let Ok(mut st) = s.try_borrow_mut()
            && let Some(dataset) = st.publisher.dropped(id)
        {
            warn(format!(
                "The forecast {dataset} was taken off the chart to make room."
            ));
        }
    });
}

fn open_file(job: u64) -> Result<Value, String> {
    let exts: Vec<String> = EXTENSIONS.iter().map(|e| (*e).to_string()).collect();
    let picked = match files::pick_file("Open GRIB file", &exts) {
        Ok(Some(f)) => Picked(f),
        Ok(None) => return Ok(OpenResult::cancelled().to_value()),
        Err(e) => {
            warn(format!("File picker: {e:?}"));
            return Ok(OpenResult::failed(None, "Can't open file picker".to_string()).to_value());
        }
    };
    let keep_mb = Settings::parse(&settings::get()).keep_mb;
    // The backlog is taken out while the file opens, and put back after.
    let mut backlog = STATE.with(|s| std::mem::take(&mut s.borrow_mut().publisher));
    let on_chart: BTreeSet<String> = backlog.shown_datasets();
    let ctx = OpenCtx {
        keep_mb,
        on_chart: &on_chart,
        wall_ms: wall_ms(),
    };
    let progress = |t: &str| {
        let _ = jobs::progress(job, None, t);
    };
    let result = datasets::open_file(
        &HostStore,
        &mut HostSink,
        &Mono,
        &picked,
        &ctx,
        &mut backlog,
        &progress,
    );
    STATE.with(|s| s.borrow_mut().publisher = backlog);
    Ok(result.to_value())
}

/// A net failure, named as it is. Into a file, "too large" is the storage
/// quota; into memory it is the reply.
fn net_error(e: HostError, to_file: bool) -> download::NetError {
    match e {
        HostError::TooLarge if to_file => download::NetError::NoRoom,
        HostError::TooLarge => download::NetError::TooLarge,
        HostError::NotAllowed => download::NetError::NotAllowed,
        other => {
            let text = format!("{other:?}");
            if text.to_lowercase().contains("no room") {
                download::NetError::NoRoom
            } else {
                download::NetError::Failed(text)
            }
        }
    }
}

/// The network, through the host.
struct HostNet;

impl HostNet {
    fn fetch(url: &str, to_file: Option<&str>) -> Result<FetchResponse, download::NetError> {
        net::fetch(&FetchRequest {
            method: HttpMethod::Get,
            url: url.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
            to_file: to_file.map(str::to_string),
        })
        .map_err(|e| net_error(e, to_file.is_some()))
    }
}

impl download::Net for HostNet {
    fn get_to_file(&mut self, url: &str, to_file: &str) -> Result<u16, download::NetError> {
        HostNet::fetch(url, Some(to_file)).map(|r| r.status)
    }
    fn get(&mut self, url: &str) -> Result<(u16, Vec<u8>), download::NetError> {
        HostNet::fetch(url, None).map(|r| (r.status, r.body))
    }
}

/// The running job, through the host.
struct HostJob(u64);

impl download::Job for HostJob {
    fn is_cancelled(&self) -> bool {
        jobs::is_cancelled(self.0)
    }
    fn progress(&self, fraction: Option<f32>, text: &str) {
        let _ = jobs::progress(self.0, fraction, text);
    }
    fn notify(&self, level: NoticeLevel, title: &str, text: &str) {
        // One a minute: a refusal is only logged.
        let n = Notice {
            title: title.to_string(),
            text: text.to_string(),
            level: match level {
                NoticeLevel::Info => Level::Info,
                NoticeLevel::Warning => Level::Warning,
            },
            sound: false,
        };
        if let Err(e) = notices::raise(&n) {
            warn(format!("Cannot raise a notice: {e:?}"));
        }
    }
}

/// The box around the active route, plus the margin.
fn route_box() -> Result<sources::Area, String> {
    let active = routes::read_active(2000).map_err(|_| "No route".to_string())?;
    if active.route.is_none() {
        return Err("No active route".to_string());
    }
    let points: Vec<(f64, f64)> = active
        .points
        .iter()
        .map(|p| (p.lat_deg, p.lon_deg))
        .collect();
    area::route_area(&points, area::ROUTE_MARGIN_DEG).ok_or_else(|| "No active route".to_string())
}

fn download_job(job: u64, args: &[Arg]) -> Result<Value, String> {
    let mut a = download::parse_args(args)?;
    if a.around_route {
        match route_box() {
            Ok(b) => a.area = Some(b),
            Err(why) => return Ok(download::simple_failure(why).to_value()),
        }
    }
    let settings = Settings::parse(&settings::get());
    let mut backlog = STATE.with(|s| std::mem::take(&mut s.borrow_mut().publisher));
    let on_chart: BTreeSet<String> = backlog.shown_datasets();
    let ctx = DownloadCtx {
        wall_ms: wall_ms(),
        keep_mb: settings.keep_mb,
        ask_above_mb: settings.ask_above_mb,
        on_chart: &on_chart,
    };
    let sleep = |ms: u64| std::thread::sleep(Duration::from_millis(ms));
    let mut pacer = GapPacer::new(&Mono, &sleep, download::NOMADS_GAP_MS)
        .after(STATE.with(|s| s.borrow().last_nomads_ms));
    let result = download::download(
        &mut Deps {
            store: &HostStore,
            sink: &mut HostSink,
            clock: &Mono,
            net: &mut HostNet,
            pacer: &mut pacer,
            job: &HostJob(job),
            backlog: &mut backlog,
        },
        &ctx,
        &a,
    );
    let last = pacer.last_start_ms();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.publisher = backlog;
        s.last_nomads_ms = last.or(s.last_nomads_ms);
    });
    Ok(result.to_value())
}

fn delete_dataset(args: &[Arg]) -> Result<Value, String> {
    let id = args
        .iter()
        .find_map(|(n, v)| match v {
            Value::Text(t) if n == "dataset" => Some(t.clone()),
            _ => None,
        })
        .ok_or_else(|| "Forecast needed (argument \"dataset\")".to_string())?;
    let r = datasets::delete_dataset(&HostStore, &mut HostSink, &id)?;
    STATE.with(|s| s.borrow_mut().publisher.forget(&id));
    Ok(r.to_value())
}

struct Weather;

impl Guest for Weather {
    fn init(_ctx: InitContext) -> Result<Offers, String> {
        // Best effort: a refusal is only logged.
        if let Err(e) = ui::set_panel(PANEL, &offers::placeholder_panel()) {
            warn(format!("Cannot set the panel: {e:?}"));
        }
        publish_saved();
        Ok(offers::offers())
    }

    fn on_event(_e: Event) {
        drain();
    }

    fn on_ui(_panel: String, _node: String, _action: UiAction) {
        drain();
    }

    fn run_command(name: String, _args: Vec<Arg>) -> Result<Value, String> {
        Err(format!("unknown command {name}"))
    }

    fn run_job(job: u64, name: String, args: Vec<Arg>) -> Result<Value, String> {
        match name.as_str() {
            offers::JOB_OPEN_FILE => open_file(job),
            offers::JOB_DELETE_DATASET => delete_dataset(&args),
            offers::JOB_DOWNLOAD => download_job(job, &args),
            other => Err(format!("unknown job {other}")),
        }
    }
}

impl TimeGuest for Weather {
    // Field events arrive here. A dropped field (the store made room, or it
    // was removed) is forgotten; a replace needs nothing. Either way the
    // call is a chance to put more of the backlog on the chart.
    fn on_time_event(e: TimeEvent) {
        if let TimeEvent::FieldDropped(id) = &e {
            field_dropped(id);
        }
        drain();
    }
}

dhruva_plugin_sdk::export_plugin_with_time!(Weather);
