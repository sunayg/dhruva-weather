// SPDX-License-Identifier: GPL-3.0-or-later
//! The weather panel under the Dhruva test kit: presses go through `Kit::ui`,
//! the jobs they start run as in the app, and the panel is read back. Needs
//! the wasm: `scripts/build-plugin.sh` first. No test touches the network:
//! replies are recorded, and a request with no reply fails the job.
//!
//! The panel's words and flows are also tested natively in `src/panel/`.

use dhruva_plugin_testkit::protocol::{GeoBox, UiAction, UiKind, UiNode, Value};
use dhruva_plugin_testkit::{CallError, Kit, KitBuilder, Permission};
use sources::{Area, Catalogue, ParamSet, Request, RunInfo, plan};
use std::path::PathBuf;

const ALL: &[Permission] = &[
    Permission::Network,
    Permission::Files,
    Permission::RoutesRead,
    Permission::Notices,
];
const PANEL: &str = "weather";
const RUN: &str = "2026122100";
const MODELS: &str =
    r#"[{"name":"ecmwf0p25","lastrun":"2026122100","status":"ok","maxlength":360}]"#;
const MODELS_URL: &str = "https://grib.bosun.io/models";

fn wasm_path() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    target.join("plugins/weather.wasm")
}

fn plugin() -> KitBuilder {
    let wasm = Kit::read_wasm(&wasm_path())
        .unwrap_or_else(|e| panic!("{e} (run scripts/build-plugin.sh first)"));
    Kit::builder(wasm)
        .permissions(ALL)
        .memory_bytes(256 << 20)
        .storage_bytes(64 << 20)
}

fn testdata(name: &str) -> Vec<u8> {
    let p = format!("{}/../../testdata/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn pair(url: &str, status: u16, body: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "request": {"method": "GET", "url": url},
        "reply": {"status": status, "body_hex": hex(body)},
    })
}

fn find<'a>(n: &'a UiNode, id: &str) -> Option<&'a UiNode> {
    if n.id == id {
        return Some(n);
    }
    n.children.iter().find_map(|c| find(c, id))
}

fn panel(kit: &Kit) -> UiNode {
    kit.panel(PANEL).expect("the panel is set")
}

fn node(kit: &Kit, id: &str) -> UiNode {
    find(&panel(kit), id)
        .unwrap_or_else(|| panic!("no node {id}"))
        .clone()
}

fn has(kit: &Kit, id: &str) -> bool {
    find(&panel(kit), id).is_some()
}

/// The words of a node: text, status, button or toggle text, a choice's
/// selected option, a number's or an area's label.
fn said(kit: &Kit, id: &str) -> String {
    let n = node(kit, id);
    match &n.kind {
        UiKind::Text { text, .. } | UiKind::Status { text, .. } => text.clone(),
        UiKind::Button { label, .. }
        | UiKind::Toggle { label, .. }
        | UiKind::Number { label, .. }
        | UiKind::Area { label, .. } => label.clone(),
        UiKind::Choice {
            options, selected, ..
        } => options[*selected as usize].clone(),
        UiKind::Section { title } => title.clone(),
        UiKind::Progress { text, .. } => text.clone(),
        other => panic!("{id} says nothing: {other:?}"),
    }
}

fn press(kit: &mut Kit, id: &str) {
    kit.ui(PANEL, id, UiAction::Press)
        .unwrap_or_else(|e| panic!("press {id}: {e:?}"));
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
    assert!(kit.warnings().is_empty(), "{:?}", kit.warnings());
}

fn act(kit: &mut Kit, id: &str, a: UiAction) {
    kit.ui(PANEL, id, a)
        .unwrap_or_else(|e| panic!("{id}: {e:?}"));
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
    assert!(kit.warnings().is_empty(), "{:?}", kit.warnings());
}

fn area(s: f64, n: f64, w: f64, e: f64) -> UiAction {
    UiAction::SetArea(GeoBox {
        south_deg: s,
        west_deg: w,
        north_deg: n,
        east_deg: e,
    })
}

const SPAIN: (f64, f64, f64, f64) = (44.0, 46.0, -6.0, -4.0);

fn set_spain(kit: &mut Kit) {
    act(kit, "area", area(SPAIN.0, SPAIN.1, SPAIN.2, SPAIN.3));
}

/// What a job answered the engine: one short line, or why it failed.
fn line(v: &Result<Value, CallError>) -> Result<String, String> {
    let text = match v {
        Ok(Value::Text(t)) => Ok(t.clone()),
        Err(CallError::Failed(e)) => Err(e.clone()),
        other => panic!("a text or a plain error, not {other:?}"),
    };
    {
        let (Ok(t) | Err(t)) = &text;
        assert!(!t.contains('{') && t.chars().count() <= 60, "{t:?}");
    }
    text
}

/// The saved forecast the plugin put on the chart first.
fn dataset(kit: &Kit) -> String {
    kit.published_fields()[0].dataset.clone()
}

/// Why a panel item is off, if it is.
fn off(kit: &Kit, id: &str) -> Option<String> {
    node(kit, id).off.clone()
}

fn bosun_url() -> String {
    let req = Request {
        model: "ecmwf0p25".into(),
        area: Area {
            south: SPAIN.0,
            north: SPAIN.1,
            west: SPAIN.2,
            east: SPAIN.3,
        },
        hours: 24,
        step_h: 3,
        params: ParamSet::default(),
    };
    plan(
        &req,
        &Catalogue::builtin(),
        RunInfo::from_ymdh(RUN).unwrap(),
        None,
    )
    .unwrap()
    .remove(0)
    .url
}

/// The 400 the community server gives for an area that is too large, as the
/// kit records it (the file reply is lost, the repeat in memory has the text).
fn bosun_too_large() -> serde_json::Value {
    let url = bosun_url();
    serde_json::json!([
        pair(MODELS_URL, 200, MODELS.as_bytes()),
        pair(&url, 400, b""),
        pair(&url, 400, b"requested area is too large"),
    ])
}

const ROUTE: [(f64, f64); 3] = [(40.0, -10.0), (44.0, -6.0), (42.0, -8.0)];

#[test]
fn panel_has_download_and_open_side_by_side() {
    let kit = plugin().start().expect("the plugin starts");
    let root = panel(&kit);
    assert_eq!(root.id, "root");
    assert_eq!(said(&kit, "get"), "Get forecast");
    assert_eq!(said(&kit, "saved"), "Saved");
    let actions = node(&kit, "actions");
    assert!(matches!(actions.kind, UiKind::Row));
    let ids: Vec<_> = actions.children.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["download", "open-file"]);
    assert_eq!(said(&kit, "download"), "Download");
    assert_eq!(said(&kit, "open-file"), "Open file…");
    assert_eq!(said(&kit, "footer"), "0 of 200 MB");
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}

#[test]
fn area_defaults_to_route_when_active_else_pick() {
    // No active route: the widget, "Not set" (the app says it), and Download
    // wants an area.
    let mut kit = plugin().start().unwrap();
    assert_eq!(said(&kit, "area"), "Area");
    assert!(matches!(
        node(&kit, "area").kind,
        UiKind::Area { at: None, .. }
    ));
    assert_eq!(off(&kit, "download").as_deref(), Some("Set area"));
    // An off Download does nothing: no job, no warning.
    press(&mut kit, "download");
    assert!(!has(&kit, "msg-0"));
    assert!(kit.started_jobs().is_empty());
    // Picking sets it.
    set_spain(&mut kit);
    let n = node(&kit, "area");
    match &n.kind {
        UiKind::Area { at: Some(b), .. } => {
            assert_eq!((b.south_deg, b.north_deg, b.west_deg, b.east_deg), SPAIN)
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(said(&kit, "area"), "Area");

    // An active route: its box and 2°, "around route".
    let mut kit = plugin()
        .route("r1", "Cadiz to Madeira", &ROUTE)
        .active_route("r1", None)
        .start()
        .unwrap();
    assert_eq!(said(&kit, "area"), "Area · around route");
    let n = node(&kit, "area");
    match &n.kind {
        UiKind::Area { at: Some(b), .. } => assert_eq!(
            (b.south_deg, b.north_deg, b.west_deg, b.east_deg),
            (38.0, 46.0, -12.0, -4.0)
        ),
        other => panic!("{other:?}"),
    }
    // Drawing replaces it.
    set_spain(&mut kit);
    assert_eq!(said(&kit, "area"), "Area");
}

#[test]
fn gfs_from_noaa_default_bosun_labelled() {
    let mut kit = plugin().start().unwrap();
    assert_eq!(said(&kit, "model"), "GFS 0.25° (NOAA)");
    assert_eq!(said(&kit, "model-note"), "0.25° · 16 days · NOAA");
    set_spain(&mut kit);
    assert_eq!(said(&kit, "privacy"), "NOAA sees the area");
    // GFS is the one choice among the wind models; the currents follow.
    let n = node(&kit, "model");
    let UiKind::Choice { options, .. } = &n.kind else {
        panic!("a choice");
    };
    assert!(options.iter().any(|o| o == "GFS 0.25° (NOAA)"));
    assert_eq!(options.last().unwrap(), "NOAA RTOFS 0.1°");
    // A community model says so, and names its server.
    act(&mut kit, "model", UiAction::SetChoice(0));
    assert_eq!(said(&kit, "model"), "ECMWF IFS 0.25°");
    assert_eq!(
        said(&kit, "model-note"),
        "0.25° · 15 days · ECMWF IFS, CC BY 4.0 · community server"
    );
    assert_eq!(said(&kit, "privacy"), "grib.bosun.io sees the area");
    assert!(!has(&kit, "more"), "a community server sends its whole set");
    // NOAA has More: Step and what to get.
    act(
        &mut kit,
        "model",
        UiAction::SetChoice(
            options
                .iter()
                .position(|o| o == "GFS 0.25° (NOAA)")
                .unwrap() as u32,
        ),
    );
    act(&mut kit, "more", UiAction::SetBool(true));
    assert_eq!(said(&kit, "step"), "Every 3 h");
    assert_eq!(said(&kit, "gust"), "Gusts");
    assert_eq!(said(&kit, "rain"), "Rain");
}

#[test]
fn above_limit_asks_in_panel() {
    let mut kit = plugin().start().unwrap();
    act(&mut kit, "model", UiAction::SetChoice(0));
    act(&mut kit, "area", area(15.0, 65.0, -70.0, -20.0));
    act(&mut kit, "length", UiAction::SetNumber(5.0));
    press(&mut kit, "download");
    // Asked in place; nothing started, nothing asked of the network.
    let ask = said(&kit, "ask");
    assert!(ask.ends_with(" MB. Download?"), "{ask}");
    assert_eq!(said(&kit, "ask-yes"), "Download");
    assert_eq!(said(&kit, "ask-no"), "Cancel");
    assert!(kit.started_jobs().is_empty());
    assert!(kit.unrecorded_fetches().is_empty());
    // Cancel drops the ask.
    press(&mut kit, "ask-no");
    assert!(!has(&kit, "ask") && has(&kit, "download"));
    // The yes starts the job, confirmed (it has no recorded reply: it fails).
    press(&mut kit, "download");
    press(&mut kit, "ask-yes");
    let jobs = kit.started_jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].name, "download");
    assert!(
        jobs[0]
            .args
            .contains(&("confirmed".to_string(), Value::Bool(true)))
    );
    assert!(
        jobs[0]
            .args
            .contains(&("model".to_string(), Value::Text("ecmwf0p25".into())))
    );
    assert_eq!(
        line(&jobs[0].result),
        Err("No answer from grib.bosun.io".to_string())
    );
    assert_eq!(said(&kit, "msg-0"), "No answer from grib.bosun.io");
    assert!(!has(&kit, "progress"), "the bar is gone when the job ends");
}

#[test]
fn a_small_download_starts_without_asking() {
    let mut kit = plugin().start().unwrap();
    act(&mut kit, "model", UiAction::SetChoice(0));
    set_spain(&mut kit);
    act(&mut kit, "length", UiAction::SetNumber(1.0));
    assert!(said(&kit, "size").starts_with("About "));
    press(&mut kit, "download");
    let jobs = kit.started_jobs();
    assert_eq!(jobs.len(), 1);
    assert!(!jobs[0].args.iter().any(|(n, _)| n == "confirmed"));
    assert!(!has(&kit, "ask"));
}

#[test]
fn failure_offers_gfs_one_tap() {
    let mut kit = plugin()
        .recorded_replies(&bosun_too_large().to_string())
        .start()
        .unwrap();
    act(&mut kit, "model", UiAction::SetChoice(0));
    set_spain(&mut kit);
    act(&mut kit, "length", UiAction::SetNumber(1.0));
    press(&mut kit, "download");
    assert_eq!(kit.started_jobs().len(), 1);
    // The server's reason as given, and GFS from NOAA one tap away.
    assert_eq!(
        said(&kit, "msg-0"),
        "grib.bosun.io: requested area is too large"
    );
    assert_eq!(said(&kit, "use-gfs"), "Use NOAA GFS");
    assert_eq!(said(&kit, "model"), "ECMWF IFS 0.25°");
    // One tap: GFS is chosen and the failure is gone. Download starts it.
    press(&mut kit, "use-gfs");
    assert_eq!(said(&kit, "model"), "GFS 0.25° (NOAA)");
    assert!(!has(&kit, "use-gfs") && !has(&kit, "msg-0"));
    assert_eq!(kit.started_jobs().len(), 1, "choosing starts nothing");
    assert!(has(&kit, "download"));
}

#[test]
fn open_file_shows_what_opened_and_lists_it_saved() {
    let mut kit = plugin()
        .picked_file("gfs-biscay.grb2", testdata("nomads_gfs_f024_10x10.grb2"))
        .start()
        .unwrap();
    press(&mut kit, "open-file");
    let jobs = kit.started_jobs();
    assert_eq!(jobs[0].name, "open-file");
    let r = line(&jobs[0].result).unwrap();
    assert!(r.starts_with("Opened: wind, pressure"), "{r}");
    assert!(said(&kit, "msg-0").starts_with("Opened: wind, pressure"));
    let id = dataset(&kit);
    assert_eq!(said(&kit, &format!("ds-{id}-title")), "gfs-biscay.grb2");
    let info = said(&kit, &format!("ds-{id}-info"));
    assert!(
        info.ends_with(" · loaded") && info.contains("now"),
        "{info}"
    );
    assert!(said(&kit, "footer").ends_with(" of 200 MB"));
    // The job's progress went to the bar without a refusal.
    assert!(!kit.progress().is_empty());
    let logs = kit.logs();
    assert!(logs.iter().all(|l| !l.text.contains("Cannot")), "{logs:?}");
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}

#[test]
fn delete_asks_in_place() {
    let mut kit = plugin()
        .picked_file("gfs-biscay.grb2", testdata("nomads_gfs_f024_10x10.grb2"))
        .start()
        .unwrap();
    press(&mut kit, "open-file");
    let id = dataset(&kit);
    // Delete asks in the row: no job.
    press(&mut kit, &format!("del-{id}"));
    assert_eq!(kit.started_jobs().len(), 1);
    assert_eq!(said(&kit, &format!("ds-{id}-ask")), "Delete?");
    assert_eq!(said(&kit, &format!("del-yes-{id}")), "Delete");
    assert_eq!(said(&kit, &format!("del-no-{id}")), "Keep");
    // Keep: the row is as it was, the forecast is still on the chart.
    press(&mut kit, &format!("del-no-{id}"));
    assert!(has(&kit, &format!("del-{id}")) && !has(&kit, &format!("del-yes-{id}")));
    assert!(!kit.published_fields().iter().all(|f| f.removed));
    // Delete, then Delete: the job runs and the row goes.
    press(&mut kit, &format!("del-{id}"));
    press(&mut kit, &format!("del-yes-{id}"));
    let jobs = kit.started_jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[1].name, "delete-dataset");
    assert!(jobs[1].result.is_ok(), "{:?}", jobs[1].result);
    assert!(!has(&kit, &format!("ds-{id}")));
    assert!(kit.published_fields().iter().all(|f| f.removed));
    assert_eq!(said(&kit, "footer"), "0 of 200 MB");
}

#[test]
fn no_duplicate_node_ids() {
    // A press that starts a job within a moment of one that ended is
    // ignored (a queued double tap), so each job here comes last in its step.
    let mut kit = plugin()
        .route("r1", "Cadiz to Madeira", &ROUTE)
        .active_route("r1", None)
        .picked_file("a.grb2", testdata("nomads_gfs_f024_10x10.grb2"))
        .start()
        .unwrap();
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
    act(&mut kit, "more", UiAction::SetBool(true));
    act(&mut kit, "gust", UiAction::SetBool(false));
    act(&mut kit, "model", UiAction::SetChoice(0));
    act(&mut kit, "length", UiAction::SetNumber(5.0));
    act(&mut kit, "area", area(15.0, 65.0, -70.0, -20.0));
    assert!(has(&kit, "use-route"));
    press(&mut kit, "download");
    assert!(has(&kit, "ask"));
    press(&mut kit, "ask-no");
    press(&mut kit, "use-route");
    assert!(!has(&kit, "use-route"));
    press(&mut kit, "open-file");
    let id = dataset(&kit);
    press(&mut kit, &format!("del-{id}"));
    assert!(has(&kit, &format!("del-yes-{id}")));
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}

// ---------------------------------------------------------------- C6

#[test]
fn download_too_big_says_why_and_is_off() {
    let mut kit = plugin().start().unwrap();
    act(&mut kit, "area", area(15.0, 65.0, -70.0, -20.0));
    act(&mut kit, "length", UiAction::SetNumber(16.0));
    assert_eq!(said(&kit, "size"), "Too big: smaller area");
    assert_eq!(
        off(&kit, "download").as_deref(),
        Some("Too big: smaller area")
    );
    assert_eq!(off(&kit, "open-file"), None);
    // The press does nothing: no job, no ask, no line.
    press(&mut kit, "download");
    assert!(kit.started_jobs().is_empty());
    assert!(!has(&kit, "ask") && !has(&kit, "msg-0"));
    assert!(kit.unrecorded_fetches().is_empty());
    // A smaller area, and Download is on again.
    set_spain(&mut kit);
    assert!(said(&kit, "size").starts_with("About "));
    assert_eq!(off(&kit, "download"), None);
    assert!(kit.warnings().is_empty(), "{:?}", kit.warnings());
}

#[test]
fn nothing_is_off_in_a_ready_panel() {
    let mut kit = plugin().start().unwrap();
    set_spain(&mut kit);
    fn walk(n: &UiNode, out: &mut Vec<String>) {
        if n.off.is_some() {
            out.push(n.id.clone());
        }
        n.children.iter().for_each(|c| walk(c, out));
    }
    let mut offs = Vec::new();
    walk(&panel(&kit), &mut offs);
    assert!(offs.is_empty(), "{offs:?}");
    assert!(
        panel_hints(&panel(&kit)),
        "1.0 defines no hints: none are sent"
    );
}

fn panel_hints(n: &UiNode) -> bool {
    n.hints.is_empty() && n.children.iter().all(panel_hints)
}

#[test]
fn each_job_returns_a_short_line() {
    let mut kit = plugin()
        .picked_file("gfs-biscay.grb2", testdata("nomads_gfs_f024_10x10.grb2"))
        .start()
        .unwrap();
    press(&mut kit, "open-file");
    let id = dataset(&kit);
    let opened = line(&kit.started_jobs()[0].result).unwrap();
    assert!(opened.starts_with("Opened: wind, pressure"), "{opened}");
    press(&mut kit, &format!("del-{id}"));
    press(&mut kit, &format!("del-yes-{id}"));
    assert_eq!(
        line(&kit.started_jobs()[1].result),
        Ok("Deleted".to_string())
    );
    // A file that is not there: the picker says no, and the line says so.
    let mut kit = plugin().start().unwrap();
    press(&mut kit, "open-file");
    assert_eq!(
        line(&kit.started_jobs()[0].result),
        Ok("No file".to_string())
    );
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}
