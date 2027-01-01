// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin: glue between the host API and the rest of the crate.
//!
//! The logic is in `datasets.rs` and `publish.rs` and runs natively in tests.
//! Here the host's calls are made to fit their small traits.

use crate::area;
use crate::ask;
use crate::chart::{self, Outcome};
use crate::datasets::{self, DatasetIndex, OpenCtx, OpenResult, PickedSource};
use crate::download::{self, Deps, DownloadCtx, GapPacer};
use crate::offers::{self, PANEL};
use crate::panel::{self, Effect, Inputs, PanelState, SavedView};
use crate::publish::{self, Clock, FieldSink, Publisher, SinkError};
use crate::settings::Settings;
use crate::store::{self, Store, StoreError};
use crate::view::{Field, Look, View, needs_show, show_list};
use dhruva_plugin_sdk::dhruva::plugin::fields::FieldMeta;
use dhruva_plugin_sdk::dhruva::plugin::fields::{FieldLook, FieldShow};
use dhruva_plugin_sdk::dhruva::plugin::forecast_events::ForecastEvent;
use dhruva_plugin_sdk::dhruva::plugin::forecasts;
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
        HostError::NoRoom => StoreError::NoRoom,
        HostError::Busy => StoreError::Busy,
        HostError::NotFound => StoreError::Missing("no such file".into()),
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

/// Where what shows is kept between starts.
const VIEW_FILE: &str = "view.json";

/// What the plugin remembers between calls: the fields still waiting to go
/// on the chart, and which datasets are on it.
#[derive(Default)]
struct State {
    publisher: Publisher,
    /// When the last NOAA request started (on `Mono`): a job that follows a
    /// stop keeps the gap.
    last_nomads_ms: Option<u64>,
    /// What the panel shows and what the person chose in it.
    panel: PanelState,
    /// What the chart shows.
    view: View,
    /// The saved forecasts, as last read.
    saved: Vec<DatasetIndex>,
    /// The Which panel is asking about a delete.
    delete_asking: bool,
    /// The person lets the plugin use the network.
    network: bool,
    /// A job is in this call: presses come to it while it waits.
    in_job: bool,
    /// The job that is ending brought a new forecast.
    new_data: bool,
    /// A person has just picked what shows.
    picked: bool,
    /// What `fields.show` was last given.
    last_shown: Option<Vec<crate::view::FieldShow>>,
    /// The models with no data left, as last shown.
    ended: Vec<String>,
    /// When the progress bar was last sent (on `Mono`), at most ten a second.
    last_bar_ms: Option<u64>,
    /// The text the bar last showed: a new text is always sent.
    last_bar_text: String,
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
/// True if something went on the chart (the panel's "on chart" may change).
fn drain() -> bool {
    STATE.with(|s| {
        let Ok(mut st) = s.try_borrow_mut() else {
            return false;
        };
        let p = &mut st.publisher;
        if p.remaining() == 0 {
            return false;
        }
        let report = p.step(&HostStore, &mut HostSink, &Mono, publish::CALL_BUDGET_MS);
        warn_bad(&report);
        !report.published.is_empty()
    })
}

/// A call that is not a job: a job still shown as running never ended (it
/// was cancelled before it ran). True if the panel changed.
fn lose_job() -> bool {
    STATE.with(|s| {
        let st = &mut *s.borrow_mut();
        !st.in_job && st.panel.lose_job()
    })
}

/// Drains the backlog; the panel follows if the chart changed.
fn drain_and_show() {
    let lost = lose_job();
    if drain() || lost {
        refresh_saved();
        show_panel();
    }
}

/// The store dropped one of our fields to make room (or it was removed):
/// forget that it is on the chart.
/// True if a forecast went off the chart.
fn field_dropped(id: &str) -> bool {
    STATE.with(|s| {
        if let Ok(mut st) = s.try_borrow_mut()
            && let Some(dataset) = st.publisher.dropped(id)
        {
            warn(format!(
                "The forecast {dataset} was taken off the chart to make room."
            ));
            return true;
        }
        false
    })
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
    let progress = |t: &str| report_progress(job, None, t);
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

/// The network, through the host.
struct HostNet {
    job: u64,
    /// The server's name, for "Waiting for ...".
    who: String,
}

impl HostNet {
    fn fetch(&self, url: &str, to_file: Option<&str>) -> Result<FetchResponse, download::NetError> {
        self.answering_presses(&FetchRequest {
            method: HttpMethod::Get,
            url: url.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
            to_file: to_file.map(str::to_string),
        })
        .map_err(|e| download::net_error(e, to_file.is_some()))
    }

    /// Like `jobs::fetch`: presses that come while the server is slow are
    /// handled, and a long silence is said.
    fn answering_presses(&self, req: &FetchRequest) -> Result<FetchResponse, HostError> {
        let mine = net::start_fetch(req)?;
        let asked = Mono.now_ms();
        let mut said = false;
        loop {
            match jobs::wait(self.job, 1000)? {
                Wake::Nothing => {}
                Wake::Cancelled => return Err(HostError::Failed("cancelled".into())),
                Wake::Press(p) => ui_press(p.panel, p.node, p.action),
                Wake::Fetched((n, result)) if n == mine => return result,
                Wake::Fetched(_) => {}
            }
            let quiet = Mono.now_ms().saturating_sub(asked);
            if let Some(t) = download::waiting(&self.who, quiet).filter(|_| !said) {
                said = true;
                let at = STATE.with(|s| s.borrow().panel.fraction());
                report_progress(self.job, at, &t);
            }
        }
    }
}

impl download::Net for HostNet {
    fn get_to_file(&mut self, url: &str, to_file: &str) -> Result<u16, download::NetError> {
        self.fetch(url, Some(to_file)).map(|r| r.status)
    }
    fn get(&mut self, url: &str) -> Result<(u16, Vec<u8>), download::NetError> {
        self.fetch(url, None).map(|r| (r.status, r.body))
    }
}

/// The running job, through the host.
struct HostJob(u64);

impl download::Job for HostJob {
    fn is_cancelled(&self) -> bool {
        jobs::is_cancelled(self.0)
    }
    fn progress(&self, fraction: Option<f32>, text: &str) {
        report_progress(self.0, fraction, text);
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

/// The panel's view of the active route: its box, or none.
fn refresh_route() {
    let r = route_box().ok();
    STATE.with(|s| {
        if let Ok(mut st) = s.try_borrow_mut() {
            st.panel.set_route(r);
        }
    });
}

/// What is saved, read again (after a job, a drop, a start).
fn refresh_saved() {
    let keep_mb = Settings::parse(&settings::get()).keep_mb;
    let listing = match datasets::list_datasets(&HostStore) {
        Ok(l) => l,
        Err(e) => return warn(format!("Cannot list the saved forecasts: {e}")),
    };
    STATE.with(|s| {
        if let Ok(mut st) = s.try_borrow_mut() {
            st.saved = listing.datasets.iter().map(|s| s.index.clone()).collect();
            let shown = st.publisher.shown_datasets();
            st.panel
                .set_saved(SavedView::from_listing(&listing, &shown, keep_mb));
        }
    });
}

fn load_view() -> View {
    store::read_all(&HostStore, VIEW_FILE)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_view() {
    let text = STATE.with(|s| serde_json::to_vec(&s.borrow().view));
    let Ok(text) = text else { return };
    if let Err(e) = store::write_new(&HostStore, VIEW_FILE, &text) {
        warn(format!("Cannot keep what shows: {e}"));
    }
}

/// What was last asked for.
#[derive(serde::Serialize, serde::Deserialize)]
struct Last {
    model: String,
    days: u32,
    wind_only: bool,
}

const LAST_FILE: &str = "last.json";

fn save_last(a: &download::DownloadArgs) {
    if a.area.is_none() {
        return;
    }
    let last = Last {
        model: a.model.clone(),
        days: a.days,
        wind_only: download::params_text(&a.params) == "wind",
    };
    let Ok(text) = serde_json::to_vec(&last) else {
        return;
    };
    if let Err(e) = store::write_new(&HostStore, LAST_FILE, &text) {
        warn(format!("Cannot keep what was asked: {e}"));
    }
}

fn load_last() -> Option<Last> {
    store::read_all(&HostStore, LAST_FILE)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

/// The panel as it was: the last request, and a download to resume. Parts
/// without a request (0.1) cannot be resumed and are dropped.
fn restore_panel() {
    let last = load_last();
    let partial = match datasets::list_datasets(&HostStore) {
        Ok(l) => l.partial,
        Err(e) => return warn(format!("Cannot list the saved forecasts: {e}")),
    };
    for p in partial.iter().filter(|p| p.request.is_none()) {
        datasets::discard(&HostStore, &p.dataset, false);
    }
    let asked = partial
        .into_iter()
        .filter_map(|p| p.request)
        .max_by_key(|a| a.asked_ms);
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        if let Some(l) = last {
            st.panel.recall(&l.model, l.days, l.wind_only);
        }
        if let Some(a) = asked {
            st.panel.restore(&a);
        }
    });
}

/// Changes the view if it has to, and keeps it.
fn update_view(change: impl FnOnce(&mut View, &[Field])) {
    let changed = STATE.with(|s| {
        let mut st = s.borrow_mut();
        let fields = chart::saved_fields(&st.saved);
        let before = st.view.clone();
        change(&mut st.view, &fields);
        st.view != before
    });
    if changed {
        save_view();
    }
}

/// Our fields on the engine.
fn published_fields() -> Vec<Field> {
    let listed = match fields::list_fields() {
        Ok(l) => l,
        Err(e) => {
            warn(format!("Cannot list the fields: {e:?}"));
            return Vec::new();
        }
    };
    listed
        .into_iter()
        .filter_map(|f| {
            Some(Field {
                quantity: publish::from_sdk(f.meta.quantity)?,
                id: f.id,
                source: f.meta.source,
                run_ms: f.meta.run_time_ms,
            })
        })
        .collect()
}

fn field_look(look: Look) -> FieldLook {
    match look {
        Look::Barbs => FieldLook::Barbs,
        Look::Arrows => FieldLook::Arrows,
        Look::Isolines => FieldLook::Isolines,
        Look::Shading => FieldLook::Shading,
    }
}

fn set_panel(panel: &str, tree: Node) {
    if let Err(e) = ui::set_panel(panel, &tree.flatten()) {
        warn(format!("Cannot set the panel: {e:?}"));
    }
}

/// Sets the panels and the buttons, and says what to draw, from the state.
fn show_panel() {
    let settings = Settings::parse(&settings::get());
    let published = published_fields();
    let inp = Inputs::new(&settings, wall_ms());
    STATE.with(|s| {
        let st = &mut *s.borrow_mut();
        st.ended = chart::ended_sources(&st.saved, inp.now_ms);
        let showing = chart::shown_run_ms(&st.view, &st.saved, inp.now_ms);
        st.panel.set_showing(showing);
    });
    let (main, get, what, buttons, list) = STATE.with(|s| {
        let st = s.borrow();
        let main = if st.saved.is_empty() {
            panel::render_get(&st.panel, &inp)
        } else {
            let mut messages = panel::report_nodes(&st.panel, &inp);
            messages.extend(panel::saved_notes(&st.panel));
            chart::weather_panel(
                &st.view,
                &st.saved,
                &published,
                inp.now_ms,
                st.delete_asking,
                st.panel.is_running(),
                messages,
            )
        };
        // The other pages go back to the panel, once it is more than the
        // form itself.
        let back = |page, title| {
            if st.saved.is_empty() {
                page
            } else {
                panel::with_back(page, title)
            }
        };
        (
            main,
            back(panel::render_get(&st.panel, &inp), "Get forecast"),
            back(
                chart::what_panel(&st.view, &st.saved, &published),
                "What to show",
            ),
            chart::buttons(&st.view, &st.saved, inp.now_ms),
            show_list(&st.view, &published),
        )
    });
    let here = STATE.with(|s| {
        let st = &mut *s.borrow_mut();
        st.panel.mark_shown();
        let page = st.panel.as_here(|p| {
            p.mark_shown();
            panel::render_get(p, &inp)
        });
        if st.saved.is_empty() {
            page
        } else {
            panel::with_back(page, "Get forecast")
        }
    });
    set_panel(PANEL, main);
    set_panel(chart::HERE, here);
    set_panel(chart::GET, get);
    set_panel(chart::WHAT, what);
    if let Err(e) = ui::set_chart_buttons(&buttons) {
        warn(format!("Cannot set the chart buttons: {e:?}"));
    }
    let shown: Vec<FieldShow> = list
        .iter()
        .map(|f| FieldShow {
            field: f.field.clone(),
            look: field_look(f.look),
        })
        .collect();
    let ask = STATE.with(|s| {
        let st = s.borrow();
        needs_show(
            st.in_job,
            st.new_data,
            st.picked,
            &list,
            st.last_shown.as_deref(),
        )
    });
    STATE.with(|s| s.borrow_mut().picked = false);
    if ask {
        match fields::show(&shown) {
            // An app without the call yet draws by its own layer switches.
            Ok(()) | Err(HostError::Unavailable(_)) => {}
            Err(e) => warn(format!("Cannot draw the forecast: {e:?}")),
        }
        STATE.with(|s| s.borrow_mut().last_shown = Some(list));
    }
}

fn open_panel(panel: &str) {
    if let Err(e) = ui::open_panel(panel) {
        warn(format!("Cannot open the panel: {e:?}"));
    }
}

/// A job says how far it is: to the engine, and to the bar in the panel (at
/// most ten a second).
fn report_progress(job: u64, fraction: Option<f32>, text: &str) {
    let _ = jobs::progress(job, fraction, text);
    let node = STATE.with(|s| {
        let Ok(mut st) = s.try_borrow_mut() else {
            return None;
        };
        if !st.panel.set_progress(job, fraction, text) {
            return None;
        }
        let now = Mono.now_ms();
        let same = st.last_bar_text == text;
        if same && st.last_bar_ms.is_some_and(|t| now.saturating_sub(t) < 100) {
            return None;
        }
        st.last_bar_ms = Some(now);
        st.last_bar_text = text.to_string();
        panel::progress_node(&st.panel)
    });
    let Some(n) = node else { return };
    let n = n.flatten();
    for panel in [PANEL, chart::GET, chart::HERE] {
        if let Err(e) = ui::update_node(panel, &n) {
            warn(format!("Cannot update the progress bar: {e:?}"));
        }
    }
}

/// A job ended: what it said goes to the panel.
fn job_ended(job: u64, name: &str, result: &Result<Value, String>) {
    let text = match result {
        Ok(Value::Text(t)) => Ok(t.as_str()),
        Ok(_) => Ok(""),
        Err(e) => Err(e.as_str()),
    };
    STATE.with(|s| {
        if let Ok(mut st) = s.try_borrow_mut() {
            st.panel
                .job_ended(job, name, text, crate::download::catalogue());
            st.panel.set_ended(wall_ms());
        }
    });
    refresh_saved();
    refresh_route();
    let new = text.ok().and_then(new_dataset);
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.new_data = new.is_some();
        // A question about what was saved before is no longer the same one.
        st.delete_asking = false;
    });
    update_view(|view, fields| {
        if let Some(source) = new.and_then(|id| source_of(&id)) {
            view.downloaded(&source, fields);
        }
        view.settle(fields);
    });
    show_panel();
}

/// The dataset a finished download or an opened file made, or the saved one
/// a download found up to date.
fn new_dataset(answer: &str) -> Option<String> {
    let j: serde_json::Value = serde_json::from_str(answer).ok()?;
    matches!(j["status"].as_str(), Some("done" | "up-to-date" | "opened"))
        .then(|| j["dataset"].as_str().map(str::to_string))?
}

fn source_of(dataset: &str) -> Option<String> {
    let index = store::read_all(&HostStore, &datasets::index_path(dataset)).ok()?;
    serde_json::from_slice::<DatasetIndex>(&index)
        .ok()
        .map(|i| i.source)
}

/// A press or a pick in one of our panels, from `on-ui` or from a job that
/// is waiting.
fn ui_press(panel: String, node: String, action: UiAction) {
    drain();
    match panel.as_str() {
        PANEL | chart::GET | chart::HERE if node == panel::ids::GET_ANOTHER => {
            STATE.with(|s| s.borrow_mut().panel.open_form());
            show_panel();
            open_panel(chart::GET)
        }
        chart::GET | chart::HERE | chart::WHAT if node == panel::ids::BACK => {
            STATE.with(|s| s.borrow_mut().panel.close_models());
            show_panel();
            open_panel(PANEL)
        }
        chart::GET | chart::HERE => panel_press(&panel, &node, action),
        // What is not the pick panel's own goes on to the form in it.
        PANEL | chart::WHAT => chart_press(&panel, &node, action),
        _ => {}
    }
}

/// A press or a pick in the What or Weather panel.
fn chart_press(panel: &str, node: &str, action: UiAction) {
    lose_job();
    let published = published_fields();
    let outcome = STATE.with(|s| {
        let st = &mut *s.borrow_mut();
        // Choose among what is saved: a field may still be on its way.
        let fields = if panel == chart::WHAT || node == "models" {
            chart::saved_fields(&st.saved)
        } else {
            published
        };
        chart::handle(
            panel,
            node,
            &action,
            &mut st.view,
            &st.saved,
            &fields,
            wall_ms(),
            &mut st.delete_asking,
        )
    });
    match outcome {
        // Not the pick panel's own: the job's bar and messages are in it too.
        Outcome::None => return panel_press(panel, node, action),
        Outcome::Redraw => {}
        Outcome::Changed => {
            STATE.with(|s| s.borrow_mut().picked = true);
            save_view();
        }
        Outcome::GetCurrent => {
            STATE.with(|s| s.borrow_mut().panel.choose("smoc0p083"));
            show_panel();
            return open_panel(chart::GET);
        }
        Outcome::Open(p) => return open_panel(p),
        Outcome::Update(id) => {
            return panel_press(panel, &format!("{}{id}", panel::ids::UP), UiAction::Press);
        }
        Outcome::Delete(ids) => {
            if !STATE.with(|s| s.borrow().panel.is_running()) {
                // One argument: the host refuses two of the same name.
                let args = vec![("dataset".to_string(), Value::Text(ids.join(",")))];
                start(offers::JOB_DELETE_DATASET, args);
            }
        }
    }
    show_panel();
}

/// Starts a job and says so in the panel.
fn start(name: &'static str, args: Vec<Arg>) {
    match jobs::start(name, &args) {
        Ok(job) => STATE.with(|s| s.borrow_mut().panel.started(job, name, args)),
        Err(e) => {
            warn(format!("Cannot start {name}: {e:?}"));
            let busy = matches!(e, HostError::Busy);
            STATE.with(|s| s.borrow_mut().panel.start_failed(busy));
        }
    }
}

/// A press in the menu's panel or the Get panel.
fn panel_press(panel: &str, node: &str, action: UiAction) {
    lose_job();
    refresh_route();
    let settings = Settings::parse(&settings::get());
    let effect = STATE.with(|s| {
        let inp = Inputs::new(&settings, wall_ms());
        let st = &mut *s.borrow_mut();
        if panel == chart::HERE {
            st.panel.as_here(|p| p.handle(node, action, &inp))
        } else {
            st.panel.handle(node, action, &inp)
        }
    });
    if let Effect::Start { name, args } = effect {
        start(name, args);
    }
    show_panel();
    // GFS is chosen: show the form that has the button.
    if node == panel::ids::USE_GFS && panel != chart::GET && panel != chart::HERE {
        open_panel(chart::GET);
    }
}

fn download_job(job: u64, args: &[Arg]) -> Result<Value, String> {
    let mut a = download::parse_args(args)?;
    STATE.with(|s| s.borrow_mut().panel.runs(job, args.to_vec()));
    if a.around_route {
        match route_box() {
            Ok(b) => a.area = Some(b),
            Err(why) => return Ok(download::simple_failure(why).to_value()),
        }
    }
    save_last(&a);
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
            net: &mut HostNet {
                job,
                who: download::server_name(&a.model),
            },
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

/// Deletes each forecast in the "dataset" argument: one id, or several
/// joined with "," (an id cannot hold one).
fn delete_dataset(args: &[Arg]) -> Result<Value, String> {
    let ids: Vec<&str> = args
        .iter()
        .filter_map(|(n, v)| match v {
            Value::Text(t) if n == "dataset" => Some(t),
            _ => None,
        })
        .flat_map(|t| t.split(','))
        .collect();
    let mut last = None;
    for id in &ids {
        let r = datasets::delete_dataset(&HostStore, &mut HostSink, id)?;
        STATE.with(|s| s.borrow_mut().publisher.forget(id));
        last = Some(r);
    }
    last.map(|r| r.to_value())
        .ok_or_else(|| format!("{} (argument \"dataset\")", offers::FORECAST_NEEDED))
}

/// Answers another plugin's ask at once, from what is already known. Nothing
/// of the panel or the settings changes.
fn answer_ask(number: u64, want: &forecasts::Want) {
    let network = STATE.with(|s| s.borrow().network);
    let last = load_last();
    let held = STATE.with(|s| {
        let st = s.borrow();
        let on_chart = st.publisher.shown_datasets();
        ask::held_bytes(&st.saved, st.view.source.as_deref(), &on_chart)
    });
    let offers = ask::offers(
        want,
        wall_ms(),
        last.as_ref().map(|l| l.model.as_str()),
        network,
        held,
    );
    if let Err(e) = forecasts::answer(number, &offers) {
        warn(format!("Cannot offer a forecast: {e:?}"));
        // Still an answer, so the asker is not left waiting.
        let _ = forecasts::answer(number, &[]);
    }
}

struct Weather;

impl Guest for Weather {
    fn init(ctx: InitContext) -> Result<Offers, String> {
        STATE.with(|s| s.borrow_mut().network = ctx.permissions.contains(&Permission::Network));
        publish_saved();
        // Best effort: a refusal is only logged.
        refresh_saved();
        refresh_route();
        restore_panel();
        STATE.with(|s| s.borrow_mut().view = load_view());
        // Only changes something when the shown model is gone, or nothing
        // was ever chosen.
        update_view(|view, fields| view.settle(fields));
        show_panel();
        Ok(offers::offers())
    }

    fn on_event(_e: Event) {
        drain_and_show();
    }

    fn on_ui(panel: String, node: String, action: UiAction) {
        ui_press(panel, node, action);
    }

    fn run_command(name: String, _args: Vec<Arg>) -> Result<Value, String> {
        Err(format!("unknown command {name}"))
    }

    fn run_job(job: u64, name: String, args: Vec<Arg>) -> Result<Value, String> {
        STATE.with(|s| s.borrow_mut().in_job = true);
        let result = match name.as_str() {
            offers::JOB_OPEN_FILE => open_file(job),
            offers::JOB_DELETE_DATASET => delete_dataset(&args),
            offers::JOB_DOWNLOAD => download_job(job, &args),
            other => return Err(format!("unknown job {other}")),
        };
        // The structured answer goes into the panel's state; what goes back
        // to the engine is one short line, which the app shows on the job
        // chip when the panel is closed (or the reason, if it failed).
        job_ended(job, &name, &result);
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            (st.in_job, st.new_data) = (false, false);
        });
        match &result {
            Ok(Value::Text(t)) => panel::job_line(&name, Ok(t)),
            Ok(_) => Ok("Done".to_string()),
            Err(e) => panel::job_line(&name, Err(e)),
        }
        .map(Value::Text)
    }
}

impl TimeGuest for Weather {
    // Field events arrive here. A dropped field (the store made room, or it
    // was removed) is forgotten; a replace needs nothing. Either way the
    // call is a chance to put more of the backlog on the chart.
    fn on_time_event(e: TimeEvent) {
        let lost = lose_job();
        let dropped = matches!(&e, TimeEvent::FieldDropped(id) if field_dropped(id));
        let drained = drain();
        // The hour moved on: a forecast may be over.
        let over = STATE.with(|s| {
            let st = s.borrow();
            chart::ended_sources(&st.saved, wall_ms()) != st.ended
        });
        if lost || dropped || drained || over {
            refresh_saved();
            show_panel();
        }
    }
}

impl ForecastGuest for Weather {
    // Weather only supplies: the other events are for a plugin that asks.
    fn on_forecast_event(e: ForecastEvent) {
        if let ForecastEvent::Asked((number, want)) = e {
            answer_ask(number, &want);
        }
    }
}

dhruva_plugin_sdk::export_plugin_with_time_and_forecasts!(Weather);
