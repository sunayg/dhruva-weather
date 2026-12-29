// SPDX-License-Identifier: GPL-3.0-or-later
//! The panel's words and flows, natively: the wording table of the approved
//! design, the presses and the ids.

use super::*;
use crate::datasets::{DatasetIndex, Listing, SavedRequest};
use sources::Catalogue;
use std::collections::HashSet;

const NOW: i64 = 1_800_000_000_000; // a Thursday, UTC
const HOUR: i64 = 3_600_000;

fn inp() -> Inputs<'static> {
    Inputs {
        cat: download::catalogue(),
        ask_above_mb: 10.0,
        now_ms: NOW,
    }
}

fn find<'a>(n: &'a Node, id: &str) -> Option<&'a Node> {
    if n.id == id {
        return Some(n);
    }
    n.children.iter().find_map(|c| find(c, id))
}

fn all<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
    out.push(n);
    for c in &n.children {
        all(c, out);
    }
}

fn nodes(n: &Node) -> Vec<&Node> {
    let mut v = Vec::new();
    all(n, &mut v);
    v
}

/// Every piece of text on the tree: labels, texts, statuses, buttons,
/// options and section titles.
fn words(n: &Node) -> Vec<String> {
    let mut out = Vec::new();
    for n in nodes(n) {
        match &n.kind {
            UiKind::Text(t) => out.push(t.text.clone()),
            UiKind::Status(s) => out.push(s.text.clone()),
            UiKind::Button(b) => out.push(b.label.clone()),
            UiKind::Toggle(t) => out.push(t.label.clone()),
            UiKind::Choice(c) => {
                out.push(c.label.clone());
                out.extend(c.options.iter().cloned());
            }
            UiKind::Number(x) => out.push(x.label.clone()),
            UiKind::Area(a) => out.push(a.label.clone()),
            UiKind::Section(t) => out.push(t.clone()),
            UiKind::Progress(p) => out.push(p.text.clone()),
            _ => {}
        }
    }
    out
}

fn text_of(n: &Node, id: &str) -> String {
    match &find(n, id).unwrap_or_else(|| panic!("no node {id}")).kind {
        UiKind::Text(t) => t.text.clone(),
        UiKind::Status(s) => s.text.clone(),
        UiKind::Button(b) => b.label.clone(),
        UiKind::Toggle(t) => t.label.clone(),
        UiKind::Number(x) => x.label.clone(),
        UiKind::Area(a) => a.label.clone(),
        UiKind::Choice(c) => c.options[c.selected as usize].clone(),
        UiKind::Section(t) => t.clone(),
        other => panic!("{id} has no text: {:?}", std::mem::discriminant(other)),
    }
}

/// The reason a node is off, as the node itself says it.
fn off_of(n: &Node, id: &str) -> Option<String> {
    find(n, id)
        .unwrap_or_else(|| panic!("no node {id}"))
        .off
        .clone()
}

fn has(n: &Node, id: &str) -> bool {
    find(n, id).is_some()
}

fn tree(st: &PanelState) -> Node {
    render(st, &inp())
}

fn drawn(st: &mut PanelState, s: f64, n: f64, w: f64, e: f64) {
    let b = GeoBox {
        south_deg: s,
        west_deg: w,
        north_deg: n,
        east_deg: e,
    };
    st.handle(ids::AREA, UiAction::SetArea(b), &inp());
}

fn region(s: f64, n: f64, w: f64, e: f64) -> Region {
    Region {
        south: s,
        north: n,
        west: w,
        east: e,
    }
}

fn arg<'a>(args: &'a [Arg], name: &str) -> Option<&'a Value> {
    args.iter().find(|(n, _)| n == name).map(|(_, v)| v)
}

fn start(e: Effect) -> (&'static str, Vec<Arg>) {
    match e {
        Effect::Start { name, args } => (name, args),
        Effect::None => panic!("no job was started"),
    }
}

fn index(id: &str, name: &str, model: Option<&str>, run_ms: i64, saved_ms: i64) -> DatasetIndex {
    DatasetIndex {
        version: 1,
        id: id.to_string(),
        name: name.to_string(),
        source: String::new(),
        model: model.map(str::to_string),
        run_ms,
        area: None,
        size_bytes: 0,
        hash: String::new(),
        saved_ms,
        skipped: Vec::new(),
        not_shown: Vec::new(),
        fields: Vec::new(),
        request: None,
    }
}

fn saved(idx: DatasetIndex, bytes: u64) -> Saved {
    Saved { index: idx, bytes }
}

fn gfs_saved() -> Saved {
    // Run 06Z, saved 3 h ago, 8.4 MB.
    let run = (NOW / (24 * HOUR)) * 24 * HOUR + 6 * HOUR;
    saved(
        index(
            "gfs-2026122106-aaaaaaaa",
            "GFS 0.25° (NOAA)",
            Some("gfs"),
            run,
            NOW - 3 * HOUR,
        ),
        8_400_000,
    )
}

fn ecmwf_saved(mb: u64) -> Saved {
    let run = (NOW / (24 * HOUR)) * 24 * HOUR - 3 * 24 * HOUR;
    saved(
        index(
            "ecmwf0p25-2026121800-bbbbbbbb",
            "ECMWF IFS 0.25°",
            Some("ecmwf0p25"),
            run,
            NOW - 72 * HOUR,
        ),
        mb * 1_000_000,
    )
}

fn view(rows: Vec<Saved>, on_chart: &[&str], keep_mb: f64) -> SavedView {
    let l = Listing {
        datasets: rows,
        ..Listing::default()
    };
    let on: BTreeSet<String> = on_chart.iter().map(|s| s.to_string()).collect();
    SavedView::from_listing(&l, &on, keep_mb)
}

fn json(j: serde_json::Value) -> String {
    j.to_string()
}

fn ended(st: &mut PanelState, name: &str, j: serde_json::Value) {
    st.job_ended(1, name, Ok(&json(j)), download::catalogue());
}

// ---------------------------------------------------------------- the wording table

#[test]
fn headings_and_defaults_use_the_table_words() {
    let st = PanelState::default();
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::GET), "Get forecast");
    assert_eq!(text_of(&t, ids::SAVED), "Saved");
    assert_eq!(text_of(&t, ids::AREA), "Area");
    assert_eq!(text_of(&t, ids::MODEL), "GFS 0.25° (NOAA)");
    assert_eq!(text_of(&t, ids::MODEL_NOTE), "0.25° · 16 days · NOAA");
    assert_eq!(text_of(&t, ids::LENGTH), "Length (days)");
    assert_eq!(length(&t), (3.0, 16.0));
    assert_eq!(text_of(&t, ids::MORE), "More");
    assert_eq!(text_of(&t, ids::DOWNLOAD), "Download");
    assert_eq!(text_of(&t, ids::OPEN_FILE), "Open file…");
    // No area: no size yet, and the area widget says "Not set" itself.
    assert!(!has(&t, ids::SIZE));
    match &find(&t, ids::AREA).unwrap().kind {
        UiKind::Area(a) => assert!(a.at.is_none()),
        _ => panic!("an area widget"),
    }
}

/// The length slider's value and top.
fn length(n: &Node) -> (f64, f64) {
    match &find(n, ids::LENGTH).unwrap().kind {
        UiKind::Number(x) => (x.value, x.max),
        _ => panic!("a number"),
    }
}

#[test]
fn the_length_shows_its_value_once_and_never_offers_more_than_the_model() {
    let mut st = PanelState::default();
    st.handle(ids::LENGTH, UiAction::SetNumber(1.0), &inp());
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::LENGTH), "Length (days)");
    assert_eq!(length(&t).0, 1.0);
    // A model that goes one day offers one day, and no slider.
    let one = Catalogue::parse(
        r#"[[model]]
id = "x"
server = "bosun"
title = "X"
resolution_deg = 0.25
max_hours = 24
steps_h = [3]
fields = 5
licence_text = "X"
group = "wind"
community = true
"#,
    )
    .unwrap();
    let inp1 = Inputs {
        cat: &one,
        ask_above_mb: 10.0,
        now_ms: NOW,
    };
    let mut st = PanelState::default();
    st.handle(ids::MODEL, UiAction::SetChoice(0), &inp1);
    let t = render(&st, &inp1);
    match &find(&t, ids::LENGTH).unwrap().kind {
        UiKind::Number(x) => assert_eq!((x.max, x.slider), (1.0, false)),
        _ => panic!("a number"),
    }
}

#[test]
fn size_and_privacy_lines() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    let t = tree(&st);
    let size = text_of(&t, ids::SIZE);
    assert!(
        size.starts_with("About ") && size.ends_with(" MB"),
        "{size}"
    );
    assert_eq!(text_of(&t, ids::PRIVACY), "NOAA sees the area");
    // A community server's model names its server.
    st.handle(ids::MODEL, UiAction::SetChoice(0), &inp());
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::PRIVACY), "grib.bosun.io sees the area");
    assert_eq!(
        text_of(&t, ids::MODEL_NOTE),
        "0.25° · 15 days · ECMWF IFS, CC BY 4.0 · community server"
    );
}

#[test]
fn more_opens_step_and_parameters_for_noaa_only() {
    let mut st = PanelState::default();
    let t = tree(&st);
    for id in [ids::STEP, ids::GUST, ids::PRESSURE, ids::WAVES, ids::RAIN] {
        assert!(!has(&t, id), "{id} is closed");
    }
    st.handle(ids::MORE, UiAction::SetBool(true), &inp());
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::STEP), "Every 3 h");
    assert_eq!(text_of(&t, ids::GUST), "Gusts");
    assert_eq!(text_of(&t, ids::PRESSURE), "Pressure");
    assert_eq!(text_of(&t, ids::WAVES), "Waves");
    assert_eq!(text_of(&t, ids::RAIN), "Rain");
    // Bosun sends its whole set: no More at all.
    st.handle(ids::MODEL, UiAction::SetChoice(0), &inp());
    let t = tree(&st);
    for id in [ids::MORE, ids::STEP, ids::GUST, ids::RAIN] {
        assert!(!has(&t, id), "{id} is NOAA only");
    }
}

#[test]
fn models_wind_first_then_currents_and_gfs_is_chosen() {
    let st = PanelState::default();
    let t = tree(&st);
    let UiKind::Choice(c) = &find(&t, ids::MODEL).unwrap().kind else {
        panic!("a choice");
    };
    let cat = download::catalogue();
    let models = ordered_models(cat);
    assert_eq!(c.options.len(), cat.models().len());
    let first_current = models
        .iter()
        .position(|m| m.group == Group::Currents)
        .unwrap();
    assert!(
        models[..first_current]
            .iter()
            .all(|m| m.group == Group::Wind)
    );
    assert!(
        models[first_current..]
            .iter()
            .all(|m| m.group == Group::Currents)
    );
    assert_eq!(models[c.selected as usize].id, "gfs");
    assert_eq!(c.options[c.selected as usize], "GFS 0.25° (NOAA)");
}

#[test]
fn the_ask_says_the_size_and_offers_download_or_cancel() {
    let mut st = PanelState::default();
    st.handle(ids::MODEL, UiAction::SetChoice(0), &inp());
    drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
    st.handle(ids::LENGTH, UiAction::SetNumber(5.0), &inp());
    let e = st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    assert!(matches!(e, Effect::None), "nothing starts before the yes");
    let t = tree(&st);
    let ask = text_of(&t, ids::ASK);
    assert!(ask.ends_with(" MB. Download?"), "{ask}");
    assert!(!ask.contains("About"), "{ask}");
    assert_eq!(text_of(&t, ids::ASK_YES), "Download");
    assert_eq!(text_of(&t, ids::ASK_NO), "Cancel");
    assert!(
        !has(&t, ids::ACTIONS),
        "the ask takes the place of the buttons"
    );
}

#[test]
fn progress_and_cancel_are_the_engines_progress_node() {
    let mut st = PanelState::default();
    st.started(7, "download", Vec::new());
    assert!(st.set_progress(7, Some(0.3), "12 of 41 steps"));
    assert!(!st.set_progress(8, Some(0.9), "other job"));
    let t = tree(&st);
    let UiKind::Progress(p) = &find(&t, ids::PROGRESS).unwrap().kind else {
        panic!("progress");
    };
    assert_eq!(p.job, Some(7));
    assert_eq!(p.text, "12 of 41 steps");
    assert_eq!(p.fraction, Some(0.3));
    // Nothing else can be started meanwhile: the buttons are off.
    assert_eq!(off_of(&t, ids::ACTIONS).as_deref(), Some("Busy"));
    assert!(!has(&t, ids::ASK));
    drawn(&mut st, 40.0, 41.0, 1.0, 2.0);
    let e = st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    assert!(matches!(e, Effect::None));
}

#[test]
fn done_stopped_and_up_to_date() {
    let mut st = PanelState::default();
    ended(
        &mut st,
        "download",
        serde_json::json!({"status":"done","name":"GFS 0.25° (NOAA)","run":"2026122106",
            "on_chart":[{"label":"Wind"}]}),
    );
    assert_eq!(text_of(&tree(&st), "msg-0"), "Forecast ready: GFS 06Z");

    ended(
        &mut st,
        "download",
        serde_json::json!({"status":"up-to-date"}),
    );
    assert_eq!(text_of(&tree(&st), "msg-0"), "Up to date");

    st.started(
        2,
        "download",
        vec![("model".into(), Value::Text("gfs".into()))],
    );
    st.job_ended(
        2,
        "download",
        Ok(&json(
            serde_json::json!({"status":"stopped","steps_kept":12,"of":41,"run":"2026122106"}),
        )),
        download::catalogue(),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "Stopped. 12 of 41 steps kept.");
    assert_eq!(text_of(&t, ids::RESUME), "Resume");
}

#[test]
fn stopped_with_nothing_kept_has_no_resume() {
    let mut st = PanelState::default();
    st.started(2, "download", vec![]);
    st.job_ended(
        2,
        "download",
        Ok(&json(
            serde_json::json!({"status":"stopped","steps_kept":0,"of":5,"run":"2026122106"}),
        )),
        download::catalogue(),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "Stopped.");
    assert!(!has(&t, ids::RESUME));
}

#[test]
fn failures_say_the_reason_as_given() {
    let mut st = PanelState::default();
    let cases = [
        ("grib.bosun.io: requested area is too large", true),
        ("No answer from grib.bosun.io", true),
        ("NOAA: too many requests. Try later.", false),
        ("Storage full", false),
    ];
    for (reason, gfs) in cases {
        ended(
            &mut st,
            "download",
            serde_json::json!({"status":"failed","reason":reason,"offer_gfs":gfs,
                "source":"grib.bosun.io","name":"ECMWF IFS 0.25°"}),
        );
        let t = tree(&st);
        assert_eq!(text_of(&t, "msg-0"), reason);
        assert_eq!(has(&t, ids::USE_GFS), gfs, "{reason}");
        if gfs {
            assert_eq!(text_of(&t, ids::USE_GFS), "Use NOAA GFS");
        }
        assert!(!has(&t, "msg-1"), "{reason}: one line only");
    }
}

#[test]
fn a_failure_part_way_says_what_is_kept_and_can_resume() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    let (_, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
    st.started(4, "download", args);
    st.job_ended(
        4,
        "download",
        Ok(&json(serde_json::json!({"status":"failed",
            "reason":"NOAA: too many requests. Try later.","offer_gfs":false,
            "steps_kept":3,"of":8,"run":"2026122106"}))),
        download::catalogue(),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "NOAA: too many requests. Try later.");
    assert_eq!(text_of(&t, "msg-1"), "3 of 8 steps kept");
    assert_eq!(text_of(&t, ids::RESUME), "Resume");
    let (name, args) = start(st.handle(ids::RESUME, UiAction::Press, &inp()));
    assert_eq!(name, "download");
    assert!(matches!(arg(&args, "run"), Some(Value::Text(r)) if r == "2026122106"));
    // Nothing kept: the reason alone, no Resume.
    ended(
        &mut st,
        "download",
        serde_json::json!({"status":"failed","reason":"x","steps_kept":0,"of":8,
            "run":"2026122106"}),
    );
    let t = tree(&st);
    assert!(!has(&t, "msg-1") && !has(&t, ids::RESUME));
}

#[test]
fn storage_full_shows_the_offer_to_delete_the_oldest() {
    let mut st = PanelState::default();
    ended(
        &mut st,
        "download",
        serde_json::json!({"status":"failed","reason":"Storage full",
            "offer":{"dataset":"d1","name":"GFS 0.25° (NOAA)","size_mb":12.0,
                "on_chart":false}}),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "Storage full");
    assert_eq!(text_of(&t, ids::FULL_OFFER), "Delete oldest (GFS, 12 MB)?");
    assert_eq!(text_of(&t, ids::FULL_DELETE), "Delete");
    let (name, args) = start(st.handle(ids::FULL_DELETE, UiAction::Press, &inp()));
    assert_eq!(name, "delete-dataset");
    assert!(matches!(arg(&args, "dataset"), Some(Value::Text(d)) if d == "d1"));
    // Without an offer there is no button.
    ended(
        &mut st,
        "download",
        serde_json::json!({"status":"failed","reason":"Storage full"}),
    );
    assert!(!has(&tree(&st), ids::FULL_OFFER));
}

#[test]
fn currents_with_no_answer_say_there_is_no_other_source() {
    let mut st = PanelState::default();
    ended(
        &mut st,
        "download",
        serde_json::json!({"status":"failed","reason":"RTOFS is not answering",
            "offer_gfs":false,"source":"grib.bosun.io","name":"NOAA RTOFS 0.25°"}),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "RTOFS is not answering");
    assert_eq!(text_of(&t, "msg-1"), "No other source");
    assert!(!has(&t, ids::USE_GFS), "no button");
}

#[test]
fn an_opened_file_names_what_is_shown_not_shown_and_unreadable() {
    let mut st = PanelState::default();
    ended(
        &mut st,
        "open-file",
        serde_json::json!({"status":"opened",
            "on_chart":[{"label":"Wind"},{"label":"Pressure"},{"label":"Wave height"},
                        {"label":"Wave period"},{"label":"Wind"}],
            "not_shown":["air temp","humidity"],
            "bad":[{"name":"message 14","reason":"PNG"},{"name":"message 15","reason":"damaged"}]}),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "Opened: wind, pressure, waves");
    assert_eq!(text_of(&t, "msg-1"), "Not shown: air temp, humidity");
    assert_eq!(text_of(&t, "msg-2"), "Unreadable: messages 14, 15");
}

#[test]
fn a_file_that_is_saved_but_not_drawn_says_so() {
    let mut st = PanelState::default();
    ended(
        &mut st,
        "open-file",
        serde_json::json!({"status":"opened","on_chart":[],
            "not_on_chart":[{"unit":{"label":"Wind"},"reason":"x"}]}),
    );
    assert_eq!(text_of(&tree(&st), "msg-0"), "Saved, not on chart");
    ended(
        &mut st,
        "download",
        serde_json::json!({"status":"done","name":"GFS 0.25° (NOAA)","run":"2026122106",
            "on_chart":[],"not_on_chart":[{"unit":{"label":"Wind"},"reason":"x"}]}),
    );
    assert_eq!(text_of(&tree(&st), "msg-0"), "Saved, not on chart");
}

#[test]
fn a_cancelled_pick_says_nothing() {
    let mut st = PanelState::default();
    ended(
        &mut st,
        "open-file",
        serde_json::json!({"status":"cancelled"}),
    );
    assert!(!has(&tree(&st), "msg-0"));
}

#[test]
fn a_job_that_fails_outright_shows_its_text() {
    let mut st = PanelState::default();
    st.job_ended(
        1,
        "open-file",
        Err("Forecast needed"),
        download::catalogue(),
    );
    assert_eq!(text_of(&tree(&st), "msg-0"), "Forecast needed");
}

#[test]
fn a_failed_delete_speaks_beside_the_saved_list() {
    let mut st = PanelState::default();
    st.job_ended(
        1,
        "delete-dataset",
        Err("Storage busy"),
        download::catalogue(),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::SAVED_MSG), "Storage busy");
    assert!(!has(&t, "msg-0"), "not in Get forecast");
    let saved = find(&t, ids::SAVED).unwrap();
    assert!(find(saved, ids::SAVED_MSG).is_some());
    // The next delete clears it.
    st.job_ended(2, "delete-dataset", Ok("{}"), download::catalogue());
    assert!(!has(&tree(&st), ids::SAVED_MSG));
}

#[test]
fn saved_rows_footer_and_marks() {
    let mut st = PanelState::default();
    let g = gfs_saved();
    let e = ecmwf_saved(41);
    let id_g = g.index.id.clone();
    st.set_saved(view(vec![e, g], &[&id_g], 200.0));
    let t = tree(&st);
    let row = format!("{}{id_g}", ids::DS);
    assert_eq!(text_of(&t, &format!("{row}-title")), "GFS 0.25°");
    assert_eq!(
        text_of(&t, &format!("{row}-info")),
        "06Z · 3 h ago · 8.4 MB · loaded"
    );
    let other = "ds-ecmwf0p25-2026121800-bbbbbbbb";
    assert_eq!(text_of(&t, &format!("{other}-title")), "ECMWF IFS 0.25°");
    assert_eq!(
        text_of(&t, &format!("{other}-info")),
        "00Z · 3 d ago · 41 MB"
    );
    assert_eq!(text_of(&t, ids::FOOTER), "49 of 200 MB");
    assert_eq!(text_of(&t, &format!("del-{id_g}")), "Delete");
    assert!(!has(&t, ids::OFFER), "under the limit: no offer");
}

#[test]
fn over_the_limit_offers_the_oldest_one_that_is_not_shown() {
    let mut st = PanelState::default();
    let g = gfs_saved();
    let id_g = g.index.id.clone();
    st.set_saved(view(vec![g, ecmwf_saved(41)], &[&id_g], 40.0));
    let t = tree(&st);
    assert_eq!(
        text_of(&t, ids::OFFER),
        "Over 40 MB. Delete oldest (ECMWF IFS 00Z, 41 MB)?"
    );
    assert_eq!(text_of(&t, ids::OFFER_DELETE), "Delete");
    let (name, args) = start(st.handle(ids::OFFER_DELETE, UiAction::Press, &inp()));
    assert_eq!(name, "delete-dataset");
    assert!(
        matches!(arg(&args, "dataset"), Some(Value::Text(t)) if t == "ecmwf0p25-2026121800-bbbbbbbb")
    );
}

#[test]
fn delete_asks_in_place_then_starts_the_job_or_keeps() {
    let mut st = PanelState::default();
    let g = gfs_saved();
    let id = g.index.id.clone();
    st.set_saved(view(vec![g], &[], 200.0));
    // One tap on Delete: the row asks, nothing starts.
    let e = st.handle(&format!("del-{id}"), UiAction::Press, &inp());
    assert!(matches!(e, Effect::None));
    let t = tree(&st);
    assert_eq!(text_of(&t, &format!("ds-{id}-ask")), "Delete?");
    assert_eq!(text_of(&t, &format!("del-yes-{id}")), "Delete");
    assert_eq!(text_of(&t, &format!("del-no-{id}")), "Keep");
    assert!(!has(&t, &format!("del-{id}")));
    // Keep: back to the plain row.
    st.handle(&format!("del-no-{id}"), UiAction::Press, &inp());
    let t = tree(&st);
    assert!(has(&t, &format!("del-{id}")) && !has(&t, &format!("del-yes-{id}")));
    // Delete, then Delete again: the job.
    st.handle(&format!("del-{id}"), UiAction::Press, &inp());
    let (name, args) = start(st.handle(&format!("del-yes-{id}"), UiAction::Press, &inp()));
    assert_eq!(name, "delete-dataset");
    assert!(matches!(arg(&args, "dataset"), Some(Value::Text(t)) if *t == id));
}

#[test]
fn an_empty_store_still_has_its_footer() {
    let mut st = PanelState::default();
    st.set_saved(view(vec![], &[], 200.0));
    assert_eq!(text_of(&tree(&st), ids::FOOTER), "0 of 200 MB");
}

// ---------------------------------------------------------------- flows

#[test]
fn the_area_is_the_route_when_there_is_one_else_the_widget() {
    let mut st = PanelState::default();
    assert_eq!(text_of(&tree(&st), ids::AREA), "Area");
    st.set_route(Some(region(38.0, 46.0, -12.0, -4.0)));
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::AREA), "Area · around route");
    match &find(&t, ids::AREA).unwrap().kind {
        UiKind::Area(a) => {
            let b = a.at.as_ref().expect("the route's box");
            assert_eq!(
                (b.south_deg, b.north_deg, b.west_deg, b.east_deg),
                (38.0, 46.0, -12.0, -4.0)
            );
        }
        _ => panic!("area"),
    }
    // The download asks for the route's box.
    let (_, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
    // ...as the box the panel shows, so the job and the size agree.
    assert!(arg(&args, "around_route").is_none());
    assert!(matches!(arg(&args, "west"), Some(Value::Float(w)) if *w == -12.0));
    assert!(matches!(arg(&args, "north"), Some(Value::Float(n)) if *n == 46.0));
    // Drawing an area replaces the route, and a route never replaces it.
    drawn(&mut st, 10.0, 12.0, 20.0, 22.0);
    assert_eq!(text_of(&tree(&st), ids::AREA), "Area");
    st.set_route(Some(region(30.0, 36.0, -20.0, -14.0)));
    assert_eq!(text_of(&tree(&st), ids::AREA), "Area");
    st.set_route(None);
    assert_eq!(text_of(&tree(&st), ids::AREA), "Area");
    assert!(!has(&tree(&st), ids::USE_ROUTE));
    // "Use route" goes back, only while a route is active.
    st.set_route(Some(region(30.0, 36.0, -20.0, -14.0)));
    assert_eq!(text_of(&tree(&st), ids::USE_ROUTE), "Use route");
    st.handle(ids::USE_ROUTE, UiAction::Press, &inp());
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::AREA), "Area · around route");
    assert!(!has(&t, ids::USE_ROUTE), "nothing to go back from");
    // No route and nothing drawn: not set.
    let mut st = PanelState::default();
    st.set_route(Some(region(38.0, 46.0, -12.0, -4.0)));
    st.set_route(None);
    assert!(
        matches!(&find(&tree(&st), ids::AREA).unwrap().kind, UiKind::Area(a) if a.at.is_none())
    );
}

#[test]
fn an_area_over_180_goes_to_the_job_as_it_is() {
    let mut st = PanelState::default();
    drawn(&mut st, -20.0, -12.0, 176.0, -170.0);
    let (name, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
    assert_eq!(name, "download");
    assert!(matches!(arg(&args, "west"), Some(Value::Float(w)) if *w == 176.0));
    assert!(matches!(arg(&args, "east"), Some(Value::Float(e)) if *e == -170.0));
}

#[test]
fn download_without_an_area_is_off_and_starts_nothing() {
    let mut st = PanelState::default();
    let t = tree(&st);
    assert_eq!(off_of(&t, ids::DOWNLOAD).as_deref(), Some("Set area"));
    assert_eq!(off_of(&t, ids::OPEN_FILE), None, "Open file… needs no area");
    // A press that crossed an update is dropped quietly: no job, no line.
    let e = st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    assert!(matches!(e, Effect::None));
    assert!(!has(&tree(&st), "msg-0"), "no warning after the press");
}

#[test]
fn a_small_download_starts_at_once_with_the_choices() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    st.handle(ids::MORE, UiAction::SetBool(true), &inp());
    st.handle(ids::RAIN, UiAction::SetBool(false), &inp());
    st.handle(ids::STEP, UiAction::SetChoice(2), &inp());
    st.handle(ids::LENGTH, UiAction::SetNumber(2.0), &inp());
    let (name, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
    assert_eq!(name, "download");
    assert!(matches!(arg(&args, "model"), Some(Value::Text(m)) if m == "gfs"));
    assert!(matches!(arg(&args, "days"), Some(Value::Int(2))));
    assert!(matches!(arg(&args, "step_h"), Some(Value::Int(6))));
    assert!(matches!(arg(&args, "params"), Some(Value::Text(p)) if p == "gust,pressure,waves"));
    assert!(arg(&args, "confirmed").is_none());
}

#[test]
fn the_yes_starts_the_confirmed_download_and_cancel_drops_the_ask() {
    let mut st = PanelState::default();
    st.handle(ids::MODEL, UiAction::SetChoice(0), &inp());
    drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
    st.handle(ids::LENGTH, UiAction::SetNumber(5.0), &inp());
    st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    st.handle(ids::ASK_NO, UiAction::Press, &inp());
    let t = tree(&st);
    assert!(!has(&t, ids::ASK) && has(&t, ids::ACTIONS));
    st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    let (name, args) = start(st.handle(ids::ASK_YES, UiAction::Press, &inp()));
    assert_eq!(name, "download");
    assert!(matches!(arg(&args, "confirmed"), Some(Value::Bool(true))));
    // A community server sends its own set at its own step.
    assert!(matches!(arg(&args, "step_h"), Some(Value::Int(3))));
    assert!(arg(&args, "params").is_none());
}

#[test]
fn a_job_that_asks_for_the_yes_shows_the_ask() {
    let mut st = PanelState::default();
    ended(
        &mut st,
        "download",
        serde_json::json!({"status":"needs-confirm","size_mb":34.2}),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::ASK), "34 MB. Download?");
}

#[test]
fn open_file_starts_its_job() {
    let mut st = PanelState::default();
    let (name, args) = start(st.handle(ids::OPEN_FILE, UiAction::Press, &inp()));
    assert_eq!((name, args.len()), ("open-file", 0));
}

#[test]
fn a_new_model_keeps_length_and_step_inside_what_it_can_do() {
    let mut st = PanelState::default();
    st.handle(ids::LENGTH, UiAction::SetNumber(16.0), &inp());
    assert_eq!(length(&tree(&st)).0, 16.0);
    // ARPEGE goes four days.
    let models = ordered_models(download::catalogue());
    let i = models.iter().position(|m| m.id == "arpege0p25").unwrap();
    st.handle(ids::MODEL, UiAction::SetChoice(i as u32), &inp());
    assert_eq!(length(&tree(&st)).0, 4.0);
    // AIFS has only 6 h.
    let i = models.iter().position(|m| m.id == "ecmwfaifs0p25").unwrap();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    st.handle(ids::MODEL, UiAction::SetChoice(i as u32), &inp());
    st.handle(ids::LENGTH, UiAction::SetNumber(1.0), &inp());
    let (_, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
    assert!(matches!(arg(&args, "step_h"), Some(Value::Int(6))));
}

#[test]
fn use_gfs_chooses_gfs_and_clears_the_failure() {
    let mut st = PanelState::default();
    st.handle(ids::MODEL, UiAction::SetChoice(0), &inp());
    ended(
        &mut st,
        "download",
        serde_json::json!({"status":"failed","reason":"grib.bosun.io: model out of date",
            "offer_gfs":true,"source":"grib.bosun.io","name":"ECMWF IFS 0.25°"}),
    );
    assert!(has(&tree(&st), ids::USE_GFS));
    let e = st.handle(ids::USE_GFS, UiAction::Press, &inp());
    assert!(matches!(e, Effect::None), "it chooses; Download starts");
    assert_eq!(st.model_id(), "gfs");
    let t = tree(&st);
    assert!(!has(&t, ids::USE_GFS) && !has(&t, "msg-0"));
    assert_eq!(text_of(&t, ids::MODEL), "GFS 0.25° (NOAA)");
}

#[test]
fn resume_asks_for_the_rest_of_that_run() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    let (_, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
    st.started(4, "download", args);
    st.job_ended(
        4,
        "download",
        Ok(&json(
            serde_json::json!({"status":"stopped","steps_kept":12,"of":41,"run":"2026122106"}),
        )),
        download::catalogue(),
    );
    let (name, args) = start(st.handle(ids::RESUME, UiAction::Press, &inp()));
    assert_eq!(name, "download");
    assert!(matches!(arg(&args, "run"), Some(Value::Text(r)) if r == "2026122106"));
    assert!(matches!(arg(&args, "confirmed"), Some(Value::Bool(true))));
    assert!(matches!(arg(&args, "model"), Some(Value::Text(m)) if m == "gfs"));
    assert_eq!(args.iter().filter(|(n, _)| n == "run").count(), 1);
    assert!(!has(&tree(&st), ids::RESUME), "one press, one job");
}

#[test]
fn a_job_that_never_ran_is_stopped_not_busy() {
    // A job cancelled before it ran never ends: the next call that is not a
    // job finds it still "running" and says Stopped.
    let mut st = PanelState::default();
    assert!(!st.lose_job(), "nothing was running");
    st.started(7, "download", vec![]);
    assert_eq!(off_of(&tree(&st), ids::ACTIONS).as_deref(), Some("Busy"));
    assert!(st.lose_job());
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "Stopped");
    assert_eq!(off_of(&t, ids::ACTIONS), None);
    assert!(!has(&t, ids::PROGRESS));
    assert!(!st.lose_job(), "once");
    // A press works again.
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    let e = st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    assert!(matches!(e, Effect::Start { .. }));
}

#[test]
fn busy_is_said_in_the_panel() {
    let mut st = PanelState::default();
    st.start_failed(true);
    assert_eq!(text_of(&tree(&st), "msg-0"), "Busy");
}

#[test]
fn a_press_does_nothing_while_a_job_runs() {
    let mut st = PanelState::default();
    st.started(1, "download", vec![]);
    for id in [ids::OPEN_FILE, ids::OFFER_DELETE, "del-x", "del-yes-x"] {
        assert!(
            matches!(st.handle(id, UiAction::Press, &inp()), Effect::None),
            "{id}"
        );
    }
}

// ---------------------------------------------------------------- ids and limits

fn assert_unique(n: &Node, what: &str) {
    let mut seen = HashSet::new();
    for x in nodes(n) {
        assert!(seen.insert(x.id.clone()), "{what}: {} twice", x.id);
        assert!(x.id.len() <= 128, "{what}: {} is too long", x.id);
    }
    assert!(seen.len() <= 2000, "{what}: too many nodes");
}

#[test]
fn ids_stay_unique_and_short_in_every_state() {
    let g = gfs_saved();
    let id_g = g.index.id.clone();
    let rows = vec![g, ecmwf_saved(41)];
    let mut states: Vec<(String, PanelState)> = Vec::new();

    let mut st = PanelState::default();
    states.push(("fresh".into(), st.clone()));
    st.set_route(Some(region(38.0, 46.0, -12.0, -4.0)));
    states.push(("route".into(), st.clone()));
    st.handle(ids::MORE, UiAction::SetBool(true), &inp());
    states.push(("more".into(), st.clone()));
    st.set_saved(view(rows.clone(), &[&id_g], 40.0));
    states.push(("saved and offer".into(), st.clone()));
    st.handle(&format!("del-{id_g}"), UiAction::Press, &inp());
    states.push(("delete ask".into(), st.clone()));
    let mut ask = PanelState::default();
    ask.handle(ids::MODEL, UiAction::SetChoice(0), &inp());
    drawn(&mut ask, 15.0, 65.0, -70.0, -20.0);
    ask.handle(ids::LENGTH, UiAction::SetNumber(5.0), &inp());
    ask.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    states.push(("ask".into(), ask));
    let mut run = PanelState::default();
    run.started(3, "download", vec![]);
    states.push(("running".into(), run));
    for (i, j) in [
        serde_json::json!({"status":"done","name":"GFS 0.25° (NOAA)","run":"2026122106","on_chart":[{"label":"Wind"}],
            "not_shown":["a"],"bad":[{"name":"message 1","reason":"x"}]}),
        serde_json::json!({"status":"stopped","steps_kept":1,"of":4,"run":"2026122106"}),
        serde_json::json!({"status":"failed","reason":"x","offer_gfs":true}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut s = PanelState::default();
        s.started(1, "download", vec![]);
        s.set_saved(view(rows.clone(), &[], 200.0));
        s.job_ended(1, "download", Ok(&json(j)), download::catalogue());
        states.push((format!("report {i}"), s));
    }
    // Many saved forecasts.
    let many: Vec<Saved> = (0..60)
        .map(|i| {
            saved(
                index(
                    &format!("file-{i:08x}"),
                    &format!("f{i}.grb"),
                    None,
                    0,
                    NOW - i * HOUR,
                ),
                1_000_000,
            )
        })
        .collect();
    let mut s = PanelState::default();
    s.set_saved(view(many, &[], 20.0));
    states.push(("many".into(), s));
    // "Use route" (a route and a drawn area), and a failed delete's line.
    let mut s = PanelState::default();
    s.set_route(Some(region(38.0, 46.0, -12.0, -4.0)));
    drawn(&mut s, 10.0, 12.0, 20.0, 22.0);
    assert!(has(&tree(&s), ids::USE_ROUTE));
    states.push(("use route".into(), s.clone()));
    s.set_saved(view(rows.clone(), &[], 200.0));
    s.job_ended(
        1,
        "delete-dataset",
        Err("Storage busy"),
        download::catalogue(),
    );
    assert!(has(&tree(&s), ids::SAVED_MSG));
    states.push(("saved msg".into(), s));

    for (name, st) in &states {
        assert_unique(&tree(st), name);
    }
}

#[test]
fn files_without_a_model_keep_their_name() {
    let mut st = PanelState::default();
    st.set_saved(view(
        vec![saved(
            index("file-0123abcd", "club.grb2", None, 5 * HOUR, NOW - HOUR),
            1_200_000,
        )],
        &[],
        200.0,
    ));
    let t = tree(&st);
    assert_eq!(text_of(&t, "ds-file-0123abcd-title"), "club.grb2");
    assert_eq!(text_of(&t, "ds-file-0123abcd-info"), "1 h ago · 1.2 MB");
}

/// No sentence is a sentence: the table's words, no more.
#[test]
fn no_text_is_longer_than_the_table_needs() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    st.handle(ids::MORE, UiAction::SetBool(true), &inp());
    for w in words(&tree(&st)) {
        assert!(w.split(' ').count() <= 6, "{w:?} is long");
        assert!(!w.contains("Please") && !w.ends_with('.'), "{w:?}");
    }
}

// ---------------------------------------------------------------- fix round 1

fn big_ecmwf() -> PanelState {
    let mut st = PanelState::default();
    st.handle(ids::MODEL, UiAction::SetChoice(0), &inp());
    drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
    st.handle(ids::LENGTH, UiAction::SetNumber(5.0), &inp());
    st
}

fn low() -> Inputs<'static> {
    Inputs {
        ask_above_mb: 1.0,
        ..inp()
    }
}

#[test]
fn the_ask_goes_when_a_choice_changes_and_a_bigger_download_is_asked_again() {
    // The parameters change the size: every toggle drops the ask.
    for toggle in [ids::GUST, ids::PRESSURE, ids::WAVES, ids::RAIN] {
        let mut st = PanelState::default();
        drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
        st.handle(ids::LENGTH, UiAction::SetNumber(3.0), &inp());
        st.handle(ids::MORE, UiAction::SetBool(true), &inp());
        st.handle(ids::DOWNLOAD, UiAction::Press, &low());
        assert!(has(&tree(&st), ids::ASK), "{toggle}: asked");
        st.handle(toggle, UiAction::SetBool(false), &inp());
        assert!(!has(&tree(&st), ids::ASK), "{toggle}: the ask is gone");
    }
    // A change the panel did not see is sized again on the yes: a bigger
    // download is asked again, never started on the old yes.
    let mut st = PanelState::default();
    drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
    st.handle(ids::LENGTH, UiAction::SetNumber(3.0), &inp());
    st.handle(ids::MORE, UiAction::SetBool(true), &inp());
    st.handle(ids::WAVES, UiAction::SetBool(false), &inp());
    st.handle(ids::DOWNLOAD, UiAction::Press, &low());
    let asked = text_of(&tree(&st), ids::ASK);
    st.params.waves = true;
    let e = st.handle(ids::ASK_YES, UiAction::Press, &low());
    assert!(matches!(e, Effect::None), "bigger: asked again");
    assert_ne!(text_of(&tree(&st), ids::ASK), asked);
    let (_, args) = start(st.handle(ids::ASK_YES, UiAction::Press, &low()));
    assert!(matches!(arg(&args, "confirmed"), Some(Value::Bool(true))));
}

#[test]
fn a_changed_route_never_swaps_the_area_under_a_press() {
    // A drawn area stays what is sent, whatever the route does.
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    st.mark_shown();
    st.set_route(Some(region(30.0, 36.0, -20.0, -14.0)));
    let (_, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
    assert!(arg(&args, "around_route").is_none());
    // The route clears after the panel showed "around route": nothing starts,
    // the panel shows the new area first.
    let mut st = PanelState::default();
    st.set_route(Some(region(38.0, 46.0, -12.0, -4.0)));
    st.mark_shown();
    st.set_route(None);
    let e = st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    assert!(matches!(e, Effect::None));
    assert_eq!(text_of(&tree(&st), ids::AREA), "Area");
    assert!(!has(&tree(&st), "msg-0"), "no message: it only shows");
    st.mark_shown();
    st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    assert_eq!(
        off_of(&tree(&st), ids::DOWNLOAD).as_deref(),
        Some("Set area")
    );
    assert!(!has(&tree(&st), "msg-0"));
    // The yes of an ask, too.
    let mut st = big_ecmwf();
    st.set_route(Some(region(38.0, 46.0, -12.0, -4.0)));
    st.handle(ids::USE_ROUTE, UiAction::Press, &inp());
    st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    st.mark_shown();
    st.set_route(Some(region(10.0, 14.0, 0.0, 4.0)));
    let e = st.handle(ids::ASK_YES, UiAction::Press, &inp());
    assert!(matches!(e, Effect::None));
}

#[test]
fn a_press_that_waited_for_a_job_starts_nothing() {
    for id in [ids::DOWNLOAD, ids::OPEN_FILE, ids::RESUME] {
        let mut st = big_ecmwf();
        st.report.resume = Some(vec![]);
        st.set_ended(NOW);
        let soon = Inputs {
            now_ms: NOW + 200,
            ..inp()
        };
        assert!(
            matches!(st.handle(id, UiAction::Press, &soon), Effect::None),
            "{id}"
        );
        assert!(!has(&tree(&st), ids::ASK), "{id}: not even the ask");
    }
    // After the second, a press is a new request.
    let mut st = big_ecmwf();
    st.set_ended(NOW);
    let later = Inputs {
        now_ms: NOW + 1500,
        ..inp()
    };
    assert!(matches!(
        st.handle(ids::OPEN_FILE, UiAction::Press, &later),
        Effect::Start { .. }
    ));
    // The yes waits too; choices do not.
    let mut st = big_ecmwf();
    st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    st.set_ended(NOW);
    let soon = Inputs {
        now_ms: NOW + 200,
        ..inp()
    };
    assert!(matches!(
        st.handle(ids::ASK_YES, UiAction::Press, &soon),
        Effect::None
    ));
    st.handle(ids::LENGTH, UiAction::SetNumber(2.0), &soon);
    assert_eq!(length(&tree(&st)).0, 2.0);
}

#[test]
fn resume_is_the_same_request_even_if_the_route_changed() {
    let mut st = PanelState::default();
    st.set_route(Some(region(38.0, 46.0, -12.0, -4.0)));
    let (_, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
    st.started(4, "download", args);
    st.job_ended(
        4,
        "download",
        Ok(&json(
            serde_json::json!({"status":"stopped","steps_kept":2,"of":9,"run":"2026122106"}),
        )),
        download::catalogue(),
    );
    // The route moves somewhere else, and bigger, before Resume.
    st.set_route(Some(region(-60.0, 60.0, -170.0, 170.0)));
    st.mark_shown();
    let (_, args) = start(st.handle(ids::RESUME, UiAction::Press, &inp()));
    assert!(
        arg(&args, "around_route").is_none(),
        "no route is read again"
    );
    let f = |n: &str| match arg(&args, n) {
        Some(Value::Float(v)) => *v,
        other => panic!("{n}: {other:?}"),
    };
    assert_eq!(
        (f("south"), f("north"), f("west"), f("east")),
        (38.0, 46.0, -12.0, -4.0)
    );
    // The yes covers that request and no other: same model, days, step.
    assert!(matches!(arg(&args, "days"), Some(Value::Int(3))));
}

// ---------------------------------------------------------------- C6: off, plain words, job lines

#[test]
fn nothing_is_off_when_a_download_can_start() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    let t = tree(&st);
    for n in nodes(&t) {
        assert_eq!(n.off, None, "{} is off", n.id);
    }
    assert!(n_hints_empty(&t));
}

fn n_hints_empty(t: &Node) -> bool {
    nodes(t).iter().all(|n| n.hints.is_empty())
}

#[test]
fn while_a_job_runs_every_job_control_is_off_busy_but_cancel_is_not() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    let g = gfs_saved();
    let id = g.index.id.clone();
    st.set_saved(view(vec![g], &[], 200.0));
    st.started(3, "download", Vec::new());
    let t = tree(&st);
    // One reason for the row of buttons, one for the saved list.
    assert_eq!(off_of(&t, ids::ACTIONS).as_deref(), Some("Busy"));
    assert_eq!(off_of(&t, ids::SAVED).as_deref(), Some("Busy"));
    assert!(has(&t, ids::DOWNLOAD) && has(&t, ids::OPEN_FILE));
    assert!(has(&t, &format!("del-{id}")));
    // The progress bar (Cancel) is never off.
    assert_eq!(off_of(&t, ids::PROGRESS), None);
    // And a press that crossed with the update does nothing.
    for node in [
        ids::DOWNLOAD,
        ids::OPEN_FILE,
        ids::RESUME,
        "del-x",
        ids::OFFER_DELETE,
    ] {
        assert!(matches!(
            st.handle(node, UiAction::Press, &inp()),
            Effect::None
        ));
    }
}

#[test]
fn resume_and_delete_oldest_are_off_busy_too() {
    let mut st = PanelState::default();
    st.started(
        2,
        "download",
        vec![("model".into(), Value::Text("gfs".into()))],
    );
    st.job_ended(
        2,
        "download",
        Ok(&json(
            serde_json::json!({"status":"stopped","steps_kept":3,"of":9,"run":"2026122106"}),
        )),
        download::catalogue(),
    );
    assert_eq!(off_of(&tree(&st), ids::RESUME), None);
    st.started(3, "download", Vec::new());
    // Resume is not shown while a job runs, so the progress row stands alone.
    assert!(!has(&tree(&st), ids::RESUME));
    // The offer's Delete oldest sits in the saved list, which is off.
    let mut st = PanelState::default();
    st.set_saved(view(vec![gfs_saved(), ecmwf_saved(300)], &[], 200.0));
    assert!(has(&tree(&st), ids::OFFER_DELETE));
    assert_eq!(off_of(&tree(&st), ids::OFFER_DELETE), None);
    st.started(4, "download", Vec::new());
    assert_eq!(off_of(&tree(&st), ids::SAVED).as_deref(), Some("Busy"));
}

#[test]
fn a_size_over_the_limit_says_too_big_and_download_is_off() {
    let mut st = PanelState::default();
    drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
    st.handle(ids::LENGTH, UiAction::SetNumber(16.0), &inp());
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::SIZE), "Too big: smaller area");
    assert_eq!(
        off_of(&t, ids::DOWNLOAD).as_deref(),
        Some("Too big: smaller area")
    );
    let e = st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    assert!(matches!(e, Effect::None));
    assert!(!has(&tree(&st), "msg-0") && !has(&tree(&st), ids::ASK));
}

#[test]
fn a_request_the_planner_refuses_turns_download_off_with_a_short_phrase() {
    // grib.bosun.io takes no area over 20 000 square degrees for 3 days or
    // more: Download is off, and the planner's long sentence never shows.
    let mut st = PanelState::default();
    st.handle(ids::MODEL, UiAction::SetChoice(0), &inp());
    drawn(&mut st, -60.0, 60.0, -90.0, 90.0);
    st.handle(ids::LENGTH, UiAction::SetNumber(3.0), &inp());
    let t = tree(&st);
    assert_eq!(
        off_of(&t, ids::DOWNLOAD).as_deref(),
        Some("Area too big for 3+ days")
    );
    assert!(
        words(&t).iter().all(|w| !w.contains("square degrees")),
        "{:?}",
        words(&t)
    );
    let e = st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    assert!(matches!(e, Effect::None));
    // A shorter forecast is taken.
    st.handle(ids::LENGTH, UiAction::SetNumber(1.0), &inp());
    assert_eq!(off_of(&tree(&st), ids::DOWNLOAD), None);
}

#[test]
fn a_size_the_job_would_take_still_shows_its_megabytes() {
    let st = big_ecmwf();
    let t = tree(&st);
    let size = text_of(&t, ids::SIZE);
    assert!(
        size.starts_with("About ") && size.ends_with(" MB"),
        "{size}"
    );
    assert_eq!(off_of(&t, ids::DOWNLOAD), None, "above 10 MB only asks");
}

#[test]
fn not_shown_uses_plain_names_and_counts_the_rest() {
    let mut st = PanelState::default();
    ended(
        &mut st,
        "open-file",
        serde_json::json!({"status":"opened","on_chart":[{"label":"Wind"}],
            "not_shown":[
                "Temperature (discipline 0, category 0, number 0)",
                "Relative humidity (discipline 0, category 1, number 1)",
                "Temperature (discipline 0, category 0, number 0)",
                "CAPE (discipline 0, category 7, number 6)",
                "parameter (discipline 3, category 4, number 5)",
                "GRIB1 parameter 7 (table 2)"]}),
    );
    assert_eq!(
        text_of(&tree(&st), "msg-1"),
        "Not shown: air temp, humidity, CAPE, other (2)"
    );
    // Only unknown ones: a count alone.
    ended(
        &mut st,
        "open-file",
        serde_json::json!({"status":"opened","on_chart":[{"label":"Wind"}],
            "not_shown":["parameter (discipline 3, category 4, number 5)"]}),
    );
    assert_eq!(text_of(&tree(&st), "msg-1"), "Not shown: other (1)");
    // No code ever reaches the panel.
    assert!(
        !words(&tree(&st)).iter().any(|w| w.contains("discipline")),
        "raw codes"
    );
}

#[test]
fn a_saved_row_says_loaded_never_on_chart() {
    let mut st = PanelState::default();
    let g = gfs_saved();
    let id = g.index.id.clone();
    st.set_saved(view(vec![g], &[&id], 200.0));
    let t = tree(&st);
    let info = text_of(&t, &format!("ds-{id}-info"));
    assert!(info.ends_with(" · loaded"), "{info}");
    assert!(!words(&t).iter().any(|w| w.contains("on chart")));
}

// What the job says when it ends: the line the app shows on the chip.

fn line(name: &str, j: serde_json::Value) -> Result<String, String> {
    job_line(name, Ok(&json(j)))
}

#[test]
fn a_finished_download_says_what_is_ready() {
    assert_eq!(
        line(
            "download",
            serde_json::json!({"status":"done","name":"GFS 0.25° (NOAA)","run":"2026122106",
                "on_chart":[{"label":"Wind"}]})
        ),
        Ok("GFS 0.25° 06Z ready".to_string())
    );
    assert_eq!(
        line(
            "download",
            serde_json::json!({"status":"done","name":"GFS 0.25° (NOAA)","run":"2026122106",
                "on_chart":[],"not_on_chart":[{"unit":{"label":"Wind"},"reason":"x"}]})
        ),
        Ok("Saved, not on chart".to_string())
    );
    assert_eq!(
        line("download", serde_json::json!({"status":"up-to-date"})),
        Ok("Up to date".to_string())
    );
}

#[test]
fn a_stopped_download_says_how_far_it_got() {
    assert_eq!(
        line(
            "download",
            serde_json::json!({"status":"stopped","steps_kept":12,"of":41})
        ),
        Ok("Stopped: 12 of 41 steps".to_string())
    );
    assert_eq!(
        line(
            "download",
            serde_json::json!({"status":"stopped","steps_kept":0,"of":41})
        ),
        Ok("Stopped".to_string())
    );
}

#[test]
fn a_failed_download_is_an_error_with_its_reason() {
    assert_eq!(
        line(
            "download",
            serde_json::json!({"status":"failed","reason":"grib.bosun.io: area too large"})
        ),
        Err("grib.bosun.io: area too large".to_string())
    );
    assert_eq!(
        line("download", serde_json::json!({"status":"failed"})),
        Err("Failed".to_string())
    );
}

#[test]
fn a_download_that_needs_the_yes_says_so() {
    assert_eq!(
        line(
            "download",
            serde_json::json!({"status":"needs-confirm","size_mb":34.2})
        ),
        Ok("34 MB: confirm in the panel".to_string())
    );
}

#[test]
fn file_and_delete_lines() {
    assert_eq!(
        line(
            "open-file",
            serde_json::json!({"status":"opened","on_chart":[{"label":"Wind"},{"label":"Pressure"}]})
        ),
        Ok("Opened: wind, pressure".to_string())
    );
    assert_eq!(
        line(
            "open-file",
            serde_json::json!({"status":"opened","on_chart":[]})
        ),
        Ok("Saved, not on chart".to_string())
    );
    assert_eq!(
        line("open-file", serde_json::json!({"status":"cancelled"})),
        Ok("No file".to_string())
    );
    assert_eq!(
        line(
            "open-file",
            serde_json::json!({"status":"failed","reason":"File too big (up to 48 MB)"})
        ),
        Err("File too big (up to 48 MB)".to_string())
    );
    assert_eq!(
        line(
            "delete-dataset",
            serde_json::json!({"dataset":"x","name":"GFS","freed_mb":8.4})
        ),
        Ok("Deleted".to_string())
    );
    assert_eq!(
        job_line("delete-dataset", Err("Storage busy")),
        Err("Storage busy".to_string())
    );
}

#[test]
fn a_job_line_is_short_and_has_no_json() {
    for j in [
        serde_json::json!({"status":"done","name":"ECMWF IFS 0.25° (ECMWF)","run":"2026122100","on_chart":[{"label":"Wind"}]}),
        serde_json::json!({"status":"stopped","steps_kept":12,"of":41}),
        serde_json::json!({"status":"up-to-date"}),
        serde_json::json!({"status":"needs-confirm","size_mb":477.0}),
    ] {
        let l = line("download", j).unwrap();
        assert!(l.chars().count() <= 60 && !l.contains('{'), "{l}");
    }
}

#[test]
fn a_long_reason_is_cut_to_a_line() {
    let long = "x".repeat(300);
    let e = line(
        "download",
        serde_json::json!({"status":"failed","reason":long}),
    )
    .unwrap_err();
    assert!(e.chars().count() <= 80, "{}", e.chars().count());
}

// ---------------------------------------------------------------- update

fn asked(mut idx: Saved, params: &str, step_h: u32) -> Saved {
    idx.index.request = Some(SavedRequest {
        area: crate::datasets::Area {
            south: 40.0,
            west: -10.0,
            north: 50.0,
            east: 0.0,
        },
        days: 5,
        step_h,
        params: params.to_string(),
    });
    idx
}

#[test]
fn update_asks_for_the_same_area_days_and_contents() {
    let mut st = PanelState::default();
    st.set_saved(view(vec![asked(gfs_saved(), "waves", 6)], &[], 200.0));
    let id = "gfs-2026122106-aaaaaaaa";
    let up = format!("up-{id}");
    assert_eq!(text_of(&tree(&st), &up), "Update");
    let (name, args) = start(st.handle(&up, UiAction::Press, &inp()));
    assert_eq!(name, "download");
    let a = download::parse_args(&args).unwrap();
    assert_eq!(a.model, "gfs");
    assert_eq!(a.days, 5);
    assert_eq!(a.step_h, 6);
    assert_eq!(
        (
            a.params.waves,
            a.params.gust,
            a.params.pressure,
            a.params.rain
        ),
        (true, false, false, false)
    );
    let b = a.area.unwrap();
    assert_eq!((b.south, b.north, b.west, b.east), (40.0, 50.0, -10.0, 0.0));
    // The newest run, and no second yes for what was said yes to before.
    assert_eq!(a.run, None);
    assert!(a.confirmed);
}

#[test]
fn an_opened_file_or_an_older_download_has_no_update() {
    let mut st = PanelState::default();
    st.set_saved(view(vec![gfs_saved()], &[], 200.0));
    let t = tree(&st);
    assert!(!nodes(&t).iter().any(|n| n.id.starts_with("up-")));
    let e = st.handle("up-gfs-2026122106-aaaaaaaa", UiAction::Press, &inp());
    assert!(matches!(e, Effect::None));
}

#[test]
fn update_waits_its_turn() {
    let mut st = PanelState::default();
    st.set_saved(view(vec![asked(gfs_saved(), "wind", 3)], &[], 200.0));
    let up = "up-gfs-2026122106-aaaaaaaa";
    st.set_ended(NOW - 100);
    assert!(matches!(
        st.handle(up, UiAction::Press, &inp()),
        Effect::None
    ));
}

#[test]
fn no_internet_says_what_still_shows() {
    let failed = |reason: &str| serde_json::json!({"status": "failed", "name": "GFS 0.25° (NOAA)", "reason": reason});
    // Nothing saved.
    let mut st = PanelState::default();
    ended(&mut st, "download", failed("No internet"));
    assert_eq!(text_of(&tree(&st), "msg-0"), "No internet");
    // A forecast on the chart, its run 31 h old.
    let mut old = gfs_saved();
    old.index.run_ms = NOW - 31 * HOUR;
    let id = old.index.id.clone();
    let mut st = PanelState::default();
    st.set_saved(view(vec![old], &[&id], 200.0));
    ended(&mut st, "download", failed("No internet"));
    assert_eq!(
        text_of(&tree(&st), "msg-0"),
        "No internet. Still showing the one 31 h old."
    );
}

#[test]
fn a_silent_server_is_named() {
    let mut st = PanelState::default();
    ended(
        &mut st,
        "download",
        serde_json::json!({"status": "failed", "reason": "ECMWF is not answering",
                           "offer_gfs": true}),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "ECMWF is not answering");
    assert_eq!(text_of(&t, ids::USE_GFS), "Use NOAA GFS");
}
