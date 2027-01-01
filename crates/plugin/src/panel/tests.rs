// SPDX-License-Identifier: GPL-3.0-or-later
//! The panel's words and flows, natively: the wording table of the approved
//! design, the presses and the ids.

use super::*;
use crate::datasets::{self, DatasetIndex, Listing, SavedRequest};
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

/// The name in the model's row.
fn line_title(t: &Node) -> String {
    match &find(t, ids::MODEL).expect("the model").kind {
        UiKind::Rows(r) => r.rows[0].title.clone(),
        _ => panic!("the model is no row"),
    }
}

/// What the Weather panel says about storage.
fn said_saved(st: &PanelState, id: &str) -> String {
    let root = Node::new("root", UiKind::Column, saved_notes(st));
    text_of(&root, id)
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
    render_get(st, &inp())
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

/// The ids of a list's rows.
fn listed(t: &Node, id: &str) -> Vec<String> {
    rows_of(t, id).rows.iter().map(|r| r.id.clone()).collect()
}

fn rows_of<'a>(t: &'a Node, id: &str) -> &'a UiRows {
    match &find(t, id).unwrap_or_else(|| panic!("no node {id}")).kind {
        UiKind::Rows(r) => r,
        other => panic!("{id} is no list: {:?}", std::mem::discriminant(other)),
    }
}

/// The line under a row's name.
fn line_of(t: &Node, id: &str, row: usize) -> String {
    match &rows_of(t, id).rows[row].detail[..] {
        [Cell::Text(t)] => t.clone(),
        other => panic!("{} cells", other.len()),
    }
}

fn open_models(st: &mut PanelState) {
    st.handle(
        ids::MODEL,
        UiAction::PickRow(st.model_id().to_string()),
        &inp(),
    );
}

#[test]
fn the_model_is_one_row_that_opens_the_list() {
    let mut st = PanelState::default();
    let t = tree(&st);
    let row = &rows_of(&t, ids::MODEL).rows[0];
    assert_eq!(rows_of(&t, ids::MODEL).rows.len(), 1);
    assert_eq!(row.title, "GFS");
    assert_eq!(
        line_of(&t, ids::MODEL, 0),
        "Good first choice. 16 days, 15 nm detail"
    );
    assert_eq!(
        find(&t, ids::MODEL).unwrap().hints,
        vec![("opens".to_string(), "more".to_string())]
    );
    assert!(!has(&t, ids::PICK_WIND));

    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    open_models(&mut st);
    let t = tree(&st);
    assert!(!has(&t, ids::MODEL));
    assert_eq!(rows_of(&t, ids::PICK_WIND).label, "Wind, waves and rain");
    assert_eq!(
        listed(&t, ids::PICK_WIND),
        ["gfs", "ecmwf0p25", "dwdicon0p25"]
    );
    assert_eq!(rows_of(&t, ids::PICK_WIND).selected.as_deref(), Some("gfs"));
    assert_eq!(rows_of(&t, ids::PICK_CUR).label, "Sea currents");
    assert_eq!(listed(&t, ids::PICK_CUR), ["smoc0p083"]);
    assert_eq!(text_of(&t, ids::MORE), "More models");
    assert_eq!(
        text_of(&t, ids::MODEL_NOTE),
        "GFS is from NOAA, the rest from grib.bosun.io, a community server. \
         Each sees the area you ask for."
    );
    for gone in [ids::DAYS, ids::WIND_ONLY, ids::OPEN_FILE, ids::DOWNLOAD] {
        assert!(!has(&t, gone), "{gone} while the list is open");
    }

    st.handle(ids::MORE, UiAction::Press, &inp());
    let t = tree(&st);
    assert!(!has(&t, ids::MORE));
    assert_eq!(
        listed(&t, ids::PICK_WIND),
        [
            "gfs",
            "ecmwf0p25",
            "dwdicon0p25",
            "ecmwf0p1",
            "dwdicon0p125",
            "ecmwfaifs0p25",
            "arpege0p25",
            "gdps0p15"
        ]
    );
    assert_eq!(
        listed(&t, ids::PICK_CUR),
        ["smoc0p083", "rtofs0p25", "rtofs0p1"]
    );

    st.handle(
        ids::PICK_WIND,
        UiAction::PickRow("arpege0p25".into()),
        &inp(),
    );
    assert_eq!(st.model_id(), "arpege0p25");
    let t = tree(&st);
    assert!(!has(&t, ids::PICK_WIND) && has(&t, ids::DOWNLOAD));

    // Opened again: short, with the one picked still in it.
    open_models(&mut st);
    let t = tree(&st);
    assert_eq!(
        listed(&t, ids::PICK_WIND),
        ["gfs", "ecmwf0p25", "dwdicon0p25", "arpege0p25"]
    );
}

/// Every model can be reached from the list.
#[test]
fn every_model_is_in_the_list() {
    let mut st = PanelState::default();
    open_models(&mut st);
    st.handle(ids::MORE, UiAction::Press, &inp());
    let t = tree(&st);
    let n = listed(&t, ids::PICK_WIND).len() + listed(&t, ids::PICK_CUR).len();
    assert_eq!(n, download::catalogue().models().len());
}
#[test]
fn the_ask_says_the_size_and_offers_download_or_cancel() {
    let mut st = PanelState::default();
    pick_model(&mut st, "ecmwf0p25");
    drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
    choose_days(&mut st, "5");
    let e = st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    assert!(matches!(e, Effect::None), "nothing starts before the yes");
    let t = tree(&st);
    let ask = text_of(&t, ids::ASK);
    assert!(ask.ends_with(" MB. Download?"), "{ask}");
    assert!(!ask.contains("About"), "{ask}");
    assert_eq!(text_of(&t, ids::ASK_YES), "Download");
    assert_eq!(text_of(&t, ids::ASK_NO), "Cancel");
    assert!(
        !has(&t, ids::DOWNLOAD),
        "the ask takes the place of the button"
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
    // The bar stands in the main button\'s place.
    assert!(!has(&t, ids::DOWNLOAD));
    assert_eq!(
        off_of(&t, ids::OPEN_FILE).as_deref(),
        Some("Wait, or cancel first")
    );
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
    assert_eq!(
        text_of(&t, ids::FULL_OFFER),
        "Delete the oldest (GFS, 12 MB)?"
    );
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
            "not_shown":["air temperature","humidity"],
            "bad":[{"name":"message 14","reason":"PNG"},{"name":"message 15","reason":"damaged"}]}),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "Opened: wind, pressure, waves");
    assert_eq!(text_of(&t, "msg-1"), "Not shown: air temperature, humidity");
    assert_eq!(text_of(&t, "msg-2"), "Unreadable: messages 14, 15");
}

#[test]
fn a_file_too_large_to_open_says_so_and_what_will_open() {
    let mut st = PanelState::default();
    ended(
        &mut st,
        "open-file",
        serde_json::json!({"status":"failed","reason":datasets::TOO_MUCH,"bad":[]}),
    );
    let t = tree(&st);
    assert_eq!(
        text_of(&t, "msg-0"),
        "Too much in this file. Try a smaller area or fewer days"
    );
    assert!(!has(&t, "msg-1"));
    assert_eq!(
        job_line(
            "open-file",
            Ok(&json(serde_json::json!(
            {"status":"failed","reason":datasets::TOO_MUCH})))
        ),
        Err("Too much in this file".to_string())
    );
    // The person still has the forecast they had.
    assert!(download::is_plain_failure(datasets::TOO_MUCH));
}

#[test]
fn what_was_left_out_for_size_is_not_called_unreadable() {
    let size = "is part of a file too large to show at once (more than 24 million values in all)";
    let half = "has no matching V component at 2026-12-21 00:00 UTC on the same grid";
    let mut st = PanelState::default();
    ended(
        &mut st,
        "open-file",
        serde_json::json!({"status":"opened","on_chart":[{"label":"Pressure"}],
            "bad":[{"name":"message 23","reason":half},{"name":"message 24","reason":size},
                   {"name":"Wind","reason":"is too big to keep (91 MB; the most is 48 MB)"}]}),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "Opened: pressure");
    assert_eq!(
        text_of(&t, "msg-1"),
        "Some left out: too much in this file. Try a smaller area or fewer days"
    );
    assert!(!has(&t, "msg-2"));
    // What is damaged as well is still named.
    ended(
        &mut st,
        "open-file",
        serde_json::json!({"status":"opened","on_chart":[{"label":"Pressure"}],
            "bad":[{"name":"message 2","reason":"uses PNG packing (5.41), not supported"},
                   {"name":"message 24","reason":size}]}),
    );
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-2"), "Unreadable: messages 2");
    // A half of a pair with no limit reached is damage.
    ended(
        &mut st,
        "open-file",
        serde_json::json!({"status":"opened","on_chart":[{"label":"Pressure"}],
            "bad":[{"name":"message 3","reason":half}]}),
    );
    assert_eq!(text_of(&tree(&st), "msg-1"), "Unreadable: messages 3");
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
fn a_failed_delete_speaks_in_the_weather_panel() {
    let mut st = PanelState::default();
    st.job_ended(
        1,
        "delete-dataset",
        Err("Still saving. Try again."),
        download::catalogue(),
    );
    assert_eq!(said_saved(&st, ids::SAVED_MSG), "Still saving. Try again.");
    assert!(!has(&tree(&st), "msg-0"), "not in Get forecast");
    // The next delete clears it.
    st.job_ended(2, "delete-dataset", Ok("{}"), download::catalogue());
    assert!(saved_notes(&st).is_empty());
}
#[test]
fn over_the_limit_offers_the_oldest_one_that_is_not_shown() {
    let mut st = PanelState::default();
    let g = gfs_saved();
    let id_g = g.index.id.clone();
    st.set_saved(view(vec![g.clone()], &[&id_g], 200.0));
    assert!(
        saved_notes(&st).is_empty(),
        "storage is named only when full"
    );
    st.set_saved(view(vec![g, ecmwf_saved(41)], &[&id_g], 40.0));
    assert_eq!(
        said_saved(&st, ids::OFFER),
        "Over your 40 MB limit. Delete the oldest (ECMWF 00Z, 41 MB)?"
    );
    assert_eq!(said_saved(&st, ids::OFFER_DELETE), "Delete");
    let (name, args) = start(st.handle(ids::OFFER_DELETE, UiAction::Press, &inp()));
    assert_eq!(name, "delete-dataset");
    assert!(
        matches!(arg(&args, "dataset"), Some(Value::Text(t)) if t == "ecmwf0p25-2026121800-bbbbbbbb")
    );
}
// ---------------------------------------------------------------- flows

#[test]
fn the_area_is_the_route_when_there_is_one_else_the_widget() {
    let mut st = PanelState::default();
    assert_eq!(text_of(&tree(&st), ids::AREA), "Area");
    st.set_route(Some(region(38.0, 46.0, -12.0, -4.0)));
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::AREA), "Area · along route");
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
fn the_yes_starts_the_confirmed_download_and_cancel_drops_the_ask() {
    let mut st = PanelState::default();
    pick_model(&mut st, "ecmwf0p25");
    drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
    choose_days(&mut st, "5");
    st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    st.handle(ids::ASK_NO, UiAction::Press, &inp());
    let t = tree(&st);
    assert!(!has(&t, ids::ASK) && has(&t, ids::DOWNLOAD));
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
fn use_gfs_chooses_gfs_and_clears_the_failure() {
    let mut st = PanelState::default();
    pick_model(&mut st, "ecmwf0p25");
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
    assert_eq!(line_title(&t), "GFS");
}

/// Looking at the list and picking the same one changes nothing: the job's
/// words and Resume stay.
#[test]
fn picking_the_model_already_picked_keeps_resume() {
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
    assert!(has(&tree(&st), ids::RESUME));
    open_models(&mut st);
    st.handle(ids::PICK_WIND, UiAction::PickRow("gfs".into()), &inp());
    let t = tree(&st);
    assert!(has(&t, ids::DOWNLOAD) && has(&t, ids::RESUME));
}

#[test]
fn use_gfs_closes_an_open_model_list() {
    let mut st = PanelState::default();
    pick_model(&mut st, "ecmwf0p25");
    ended(
        &mut st,
        "download",
        serde_json::json!({"status":"failed","reason":"grib.bosun.io: model out of date",
            "offer_gfs":true,"source":"grib.bosun.io","name":"ECMWF IFS 0.25°"}),
    );
    st.picking = true;
    st.handle(ids::USE_GFS, UiAction::Press, &inp());
    let t = tree(&st);
    assert!(!has(&t, ids::PICK_WIND) && has(&t, ids::DOWNLOAD));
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
    // The bar stands in the main button\'s place.
    assert!(!has(&tree(&st), ids::DOWNLOAD));
    assert!(st.lose_job());
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "Stopped");
    assert_eq!(off_of(&t, ids::OPEN_FILE), None);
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
    assert_eq!(text_of(&tree(&st), "msg-0"), "Wait, or cancel first");
}

#[test]
fn a_press_does_nothing_while_a_job_runs() {
    let mut st = PanelState::default();
    st.started(1, "download", vec![]);
    for id in [ids::OPEN_FILE, ids::OFFER_DELETE] {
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
    st.handle(ids::WIND_ONLY, UiAction::SetBool(true), &inp());
    states.push(("wind only".into(), st.clone()));
    st.set_saved(view(rows.clone(), &[&id_g], 40.0));
    states.push(("saved and offer".into(), st.clone()));
    let mut list = PanelState::default();
    open_models(&mut list);
    states.push(("model list".into(), list.clone()));
    list.handle(ids::MORE, UiAction::Press, &inp());
    states.push(("more models".into(), list));
    let mut ask = PanelState::default();
    pick_model(&mut ask, "ecmwf0p25");
    drawn(&mut ask, 15.0, 65.0, -70.0, -20.0);
    choose_days(&mut ask, "5");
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
    // A route and a view, and a failed delete's line.
    let mut s = PanelState::default();
    s.set_route(Some(region(38.0, 46.0, -12.0, -4.0)));
    drawn(&mut s, 10.0, 12.0, 20.0, 22.0);
    assert!(has(&tree(&s), ids::WHERE));
    states.push(("route and view".into(), s.clone()));
    s.set_saved(view(rows.clone(), &[], 200.0));
    s.job_ended(
        1,
        "delete-dataset",
        Err("Still saving. Try again."),
        download::catalogue(),
    );
    assert!(!saved_notes(&s).is_empty());
    states.push(("saved msg".into(), s));

    for (name, st) in &states {
        assert_unique(&tree(st), name);
    }
}

/// No sentence is a sentence: the table's words, no more.
#[test]
fn no_text_is_longer_than_the_table_needs() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    // The line under the model's name is the one place for sentences (the
    // list's rows and its caption; see `the_model_is_one_row_that_opens`).
    for w in words(&tree(&st)) {
        assert!(w.split(' ').count() <= 6, "{w:?} is long");
        assert!(!w.contains("Please") && !w.ends_with('.'), "{w:?}");
    }
}

// ---------------------------------------------------------------- fix round 1

fn big_ecmwf() -> PanelState {
    let mut st = PanelState::default();
    pick_model(&mut st, "ecmwf0p25");
    drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
    choose_days(&mut st, "5");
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
    // "Wind only" changes the size: it drops the ask.
    let mut st = PanelState::default();
    drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
    st.handle(ids::DOWNLOAD, UiAction::Press, &low());
    assert!(has(&tree(&st), ids::ASK), "asked");
    st.handle(ids::WIND_ONLY, UiAction::SetBool(true), &inp());
    assert!(!has(&tree(&st), ids::ASK), "the ask is gone");
    // A change the panel did not see is sized again on the yes: a bigger
    // download is asked again, never started on the old yes.
    st.handle(ids::DOWNLOAD, UiAction::Press, &low());
    let asked = text_of(&tree(&st), ids::ASK);
    st.wind_only = false;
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
    // The route clears after the panel showed "along route": nothing starts,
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
    st.handle(ids::WHERE, UiAction::SetChoice(1), &inp());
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
    choose_days(&mut st, "2");
    assert_eq!(text_of(&tree(&st), ids::DAYS), "2");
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
    // The only hint is the area's: the app picks it on the chart.
    assert!(nodes(&t).iter().all(|n| n.hints.is_empty()
        || [ids::AREA, ids::MODEL, ids::OPEN_FILE, ids::DOWNLOAD].contains(&n.id.as_str())));
}

#[test]
fn while_a_job_runs_every_job_control_is_off_busy_but_cancel_is_not() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    st.started(3, "download", Vec::new());
    let t = tree(&st);
    // The bar stands in the main button\'s place.
    assert!(!has(&t, ids::DOWNLOAD));
    assert_eq!(
        off_of(&t, ids::OPEN_FILE).as_deref(),
        Some("Wait, or cancel first")
    );
    // The progress bar (Cancel) is never off.
    assert_eq!(off_of(&t, ids::PROGRESS), None);
    // And a press that crossed with the update does nothing.
    for node in [
        ids::DOWNLOAD,
        ids::OPEN_FILE,
        ids::RESUME,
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
    // Storage nearly full: the offer to delete waits too.
    let off = |st: &PanelState| saved_notes(st).last().expect("a button").off.clone();
    let mut st = PanelState::default();
    st.set_saved(view(vec![gfs_saved(), ecmwf_saved(300)], &[], 200.0));
    assert_eq!(off(&st), None);
    st.started(4, "download", Vec::new());
    assert_eq!(off(&st).as_deref(), Some("Wait, or cancel first"));
}

#[test]
fn a_size_over_the_limit_says_too_big_and_download_is_off() {
    let mut st = PanelState::default();
    drawn(&mut st, 15.0, 65.0, -70.0, -20.0);
    choose_days(&mut st, "10");
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::DOWNLOAD), "Get GFS");
    assert_eq!(
        off_of(&t, ids::DOWNLOAD).as_deref(),
        Some("Too big: zoom in")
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
    pick_model(&mut st, "ecmwf0p25");
    drawn(&mut st, -60.0, 60.0, -90.0, 90.0);
    choose_days(&mut st, "3");
    let t = tree(&st);
    assert_eq!(
        off_of(&t, ids::DOWNLOAD).as_deref(),
        Some("Area too big for 3 days or more")
    );
    assert!(
        words(&t).iter().all(|w| !w.contains("square degrees")),
        "{:?}",
        words(&t)
    );
    let e = st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    assert!(matches!(e, Effect::None));
    // A smaller area is taken.
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    assert_eq!(off_of(&tree(&st), ids::DOWNLOAD), None);
}

#[test]
fn a_size_the_job_would_take_still_shows_its_megabytes() {
    let st = big_ecmwf();
    let t = tree(&st);
    let words_ = text_of(&t, ids::DOWNLOAD);
    assert!(
        words_.starts_with("Get ECMWF, ") && words_.ends_with(" MB"),
        "{words_}"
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
        "Not shown: air temperature, humidity, storm energy, other (2)"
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
        Ok("GFS 06Z ready".to_string())
    );
    assert_eq!(
        line(
            "download",
            serde_json::json!({"status":"done","name":"GFS 0.25° (NOAA)","run":"2026122106",
                "on_chart":[],"not_on_chart":[{"unit":{"label":"Wind"},"reason":"x"}]})
        ),
        Err("Saved, not on chart".to_string())
    );
    assert_eq!(
        line("download", serde_json::json!({"status":"up-to-date"})),
        Ok("Up to date".to_string())
    );
}

/// Another plugin may wait for the forecast: a job that left nothing, or no
/// wind, in the field store is not done. A lost minor field is no error.
#[test]
fn a_download_without_its_wind_in_the_store_is_an_error() {
    let unit = |label: &str| serde_json::json!({ "label": label });
    let lost = |label: &str| serde_json::json!({"unit":{"label":label},"reason":"x"});
    let none = Vec::<serde_json::Value>::new;
    for status in ["done", "up-to-date"] {
        let ready = if status == "done" {
            "GFS ready"
        } else {
            "Up to date"
        };
        let not_there = Err("Saved, not on chart".to_string());
        for (on_chart, not_on_chart, waiting, bad, want) in [
            // Minor fields refused, waiting or skipped.
            (
                vec!["Wind"],
                vec!["Rain", "Gusts"],
                none(),
                none(),
                Ok(ready.to_string()),
            ),
            (
                vec!["Wind"],
                vec![],
                vec![unit("Pressure")],
                none(),
                Ok(ready.to_string()),
            ),
            // The wind.
            (
                vec!["Pressure"],
                vec!["Wind"],
                none(),
                none(),
                not_there.clone(),
            ),
            (
                vec!["Pressure"],
                vec![],
                vec![unit("Wind")],
                none(),
                not_there.clone(),
            ),
            (
                vec!["Pressure"],
                vec![],
                none(),
                vec![serde_json::json!({"name":"Wind","reason":"too big"})],
                not_there.clone(),
            ),
            // Nothing at all.
            (
                vec![],
                vec![],
                vec![unit("Current")],
                none(),
                not_there.clone(),
            ),
            (vec![], vec![], none(), none(), not_there.clone()),
        ] {
            let j = serde_json::json!({"status":status,"name":"GFS",
                "on_chart": on_chart.into_iter().map(unit).collect::<Vec<_>>(),
                "not_on_chart": not_on_chart.into_iter().map(lost).collect::<Vec<_>>(),
                "waiting": waiting, "bad": bad});
            assert_eq!(line("download", j.clone()), want, "{j}");
        }
    }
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
        Ok("34 MB. Confirm in Weather.".to_string())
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
        job_line("delete-dataset", Err("Still saving. Try again.")),
        Err("Still saving. Try again.".to_string())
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
fn a_long_reason_with_no_short_form_points_to_the_panel() {
    let long = "x".repeat(300);
    let e = line(
        "download",
        serde_json::json!({"status":"failed","reason":long}),
    )
    .unwrap_err();
    assert_eq!(e, "Failed. Tap for the reason");
    assert_eq!(
        job_line("open-file", Err(&long)),
        Err("Failed. Tap for the reason".to_string())
    );
}

#[test]
fn the_chip_is_short_and_the_panel_says_it_all() {
    let why = "Can't reach NOAA. If this Wi-Fi needs a sign-in, do that first";
    let answer = serde_json::json!({"status":"failed","reason":why});
    assert_eq!(
        line("download", answer.clone()),
        Err("No connection to NOAA".to_string())
    );
    let mut st = PanelState::default();
    st.job_ended(1, "download", Ok(&json(answer)), download::catalogue());
    assert!(words(&tree(&st)).iter().any(|w| w == why));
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
    // The press the Weather panel's Update makes.
    let up = format!("up-{id}");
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
    // The one on show, told by the plugin: not the newest saved.
    st.set_showing(Some(NOW - 31 * HOUR));
    ended(&mut st, "download", failed("No internet"));
    // In the form what went wrong stands with the button, the rest after it.
    let t = tree(&st);
    assert_eq!(text_of(&t, "msg-0"), "No internet");
    assert_eq!(text_of(&t, ids::STILL), "Still showing the one 31 h old.");
    assert!(!has(find(&t, ids::FOOT).unwrap(), ids::STILL));
    // In the Weather panel it is one line.
    assert_eq!(
        text_of(&report_nodes(&st, &inp())[0], "msg-0"),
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

// ---------------------------------------------------------------- the short panel

fn options(n: &Node, id: &str) -> Vec<String> {
    match &find(n, id).unwrap_or_else(|| panic!("no node {id}")).kind {
        UiKind::Choice(c) => c.options.clone(),
        other => panic!("{id} is no choice: {:?}", std::mem::discriminant(other)),
    }
}

fn choose_days(st: &mut PanelState, days: &str) {
    let i = options(&tree(st), ids::DAYS)
        .iter()
        .position(|o| o == days)
        .unwrap_or_else(|| panic!("no {days}"));
    st.handle(ids::DAYS, UiAction::SetChoice(i as u32), &inp());
}

fn model_at(st: &mut PanelState, id: &str) {
    pick_model(st, id);
}

fn pick_model(st: &mut PanelState, id: &str) {
    st.handle(ids::PICK_WIND, UiAction::PickRow(id.to_string()), &inp());
}

fn route() -> Region {
    region(40.0, 46.0, -12.0, -4.0)
}

#[test]
fn the_form_is_in_order_with_the_button_last_and_pinned() {
    let mut st = PanelState::default();
    st.set_route(Some(route()));
    let root = tree(&st);
    let t = find(&root, ids::GET).unwrap();
    let ids_: Vec<&str> = t.children.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(
        ids_,
        [
            "where",
            "area",
            "model",
            "days",
            "wind-only",
            "open-file",
            "download"
        ]
    );
    let pinned = ("pin".to_string(), "bottom".to_string());
    let pin = vec![pinned.clone()];
    assert!(find(t, ids::DOWNLOAD).unwrap().hints.contains(&pinned));
    assert_eq!(
        find(t, ids::OPEN_FILE).unwrap().hints,
        vec![("look".to_string(), "quiet".to_string())]
    );
    assert_eq!(text_of(t, ids::OPEN_FILE), "Open file");
    // A big download asks first, in the button's place, pinned the same.
    st.handle(ids::WHERE, UiAction::SetChoice(0), &inp());
    drawn(&mut st, 20.0, 60.0, -60.0, 0.0);
    st.handle(ids::DOWNLOAD, UiAction::Press, &inp());
    let t = tree(&st);
    let last = find(&t, ids::GET).unwrap().children.last().unwrap();
    assert_eq!(last.id, ids::ASK_BOX);
    assert_eq!(last.hints, pin);
    assert!(has(last, ids::ASK_YES) && !has(&t, ids::DOWNLOAD));
}
#[test]
fn the_area_asks_the_app_for_the_view() {
    let t = tree(&PanelState::default());
    assert_eq!(
        find(&t, ids::AREA).unwrap().hints,
        vec![("area".to_string(), "view".to_string())]
    );
}

#[test]
fn opening_with_a_route_starts_around_route_and_a_set_area_switches_to_this_view() {
    let mut st = PanelState::default();
    assert!(!has(&tree(&st), ids::WHERE), "no route, no choice");
    st.set_route(Some(route()));
    let t = tree(&st);
    assert_eq!(options(&t, ids::WHERE), ["This view", "Along route"]);
    assert_eq!(text_of(&t, ids::WHERE), "Along route");
    assert_eq!(st.area(), Some(route()));
    drawn(&mut st, 50.0, 52.0, 0.0, 2.0);
    assert_eq!(text_of(&tree(&st), ids::WHERE), "This view");
    assert_eq!(st.area(), Some(region(50.0, 52.0, 0.0, 2.0)));
    st.handle(ids::WHERE, UiAction::SetChoice(1), &inp());
    assert_eq!(st.area(), Some(route()));
    st.handle(ids::WHERE, UiAction::SetChoice(0), &inp());
    assert_eq!(st.area(), Some(region(50.0, 52.0, 0.0, 2.0)));
}

#[test]
fn the_button_says_the_size_and_too_big_says_zoom_in() {
    let mut st = PanelState::default();
    let t = tree(&st);
    assert_eq!(text_of(&t, ids::DOWNLOAD), "Get GFS");
    assert_eq!(off_of(&t, ids::DOWNLOAD).as_deref(), Some("Set area"));
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    let label = text_of(&tree(&st), ids::DOWNLOAD);
    assert!(
        label.starts_with("Get GFS, ") && label.ends_with(" MB"),
        "{label}"
    );
    drawn(&mut st, -60.0, 60.0, -170.0, 170.0);
    choose_days(&mut st, "10");
    let t = tree(&st);
    assert_eq!(
        off_of(&t, ids::DOWNLOAD).as_deref(),
        Some("Too big: zoom in")
    );
}
#[test]
fn days_fall_back_to_the_most_the_model_has() {
    let mut st = PanelState::default();
    let t = tree(&st);
    assert_eq!(options(&t, ids::DAYS), ["2", "3", "5", "7", "10"]);
    assert_eq!(text_of(&t, ids::DAYS), "3");
    choose_days(&mut st, "10");
    model_at(&mut st, "arpege0p25");
    let t = tree(&st);
    assert_eq!(options(&t, ids::DAYS), ["2", "3", "4"]);
    assert_eq!(text_of(&t, ids::DAYS), "4");
}

#[test]
fn every_model_has_a_short_name_and_an_about_line() {
    for m in download::catalogue().models() {
        assert!(
            !m.short.is_empty() && m.short.chars().count() <= 12,
            "{}: {:?}",
            m.id,
            m.short
        );
        assert!(!m.about.is_empty() && m.about.len() <= 120, "{}", m.id);
    }
    let t = tree(&PanelState::default());
    assert_eq!(line_title(&t), "GFS");
}

#[test]
fn wind_only_is_for_noaa_and_asks_for_wind_alone() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    let (_, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
    assert!(
        matches!(arg(&args, "params"), Some(Value::Text(p)) if p == "gust,pressure,waves,rain")
    );
    st.handle(ids::WIND_ONLY, UiAction::SetBool(true), &inp());
    let (_, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
    assert!(matches!(arg(&args, "params"), Some(Value::Text(p)) if p == "wind"));
    model_at(&mut st, "ecmwf0p25");
    assert!(!has(&tree(&st), ids::WIND_ONLY));
}

#[test]
fn the_step_is_3_h_or_6_h_for_aifs() {
    for (model, step) in [("gfs", 3), ("ecmwf0p25", 3), ("ecmwfaifs0p25", 6)] {
        let mut st = PanelState::default();
        drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
        model_at(&mut st, model);
        let (_, args) = start(st.handle(ids::DOWNLOAD, UiAction::Press, &inp()));
        assert!(
            matches!(arg(&args, "step_h"), Some(Value::Int(h)) if *h == step),
            "{model}"
        );
    }
}

#[test]
fn waiting_for_the_file_picker_says_so() {
    let bar = |name: &str| {
        let mut st = PanelState::default();
        st.started(1, name, Vec::new());
        let t = tree(&st);
        match &find(&t, ids::PROGRESS).expect("a bar").kind {
            UiKind::Progress(p) => p.text.clone(),
            _ => panic!("not a bar"),
        }
    };
    assert_eq!(bar("open-file"), "Waiting for your file");
    // Any other job is only starting.
    assert_eq!(bar("download"), "Starting");
}

fn is_back(n: &Node, title: &str) -> bool {
    matches!(&n.kind, UiKind::Button(b) if b.label == format!("‹ {title}"))
        && n.hints.iter().any(|(k, v)| k == "nav" && v == "back")
}

#[test]
fn the_model_list_has_a_way_back_that_keeps_the_pick() {
    let mut st = PanelState::default();
    let before = st.model_id().to_string();
    open_models(&mut st);
    let t = tree(&st);
    assert!(is_back(find(&t, ids::MODELS_BACK).unwrap(), "Model"));
    // Only one way back on the page, also when a page back is added.
    assert!(find(&with_back(t, "Get forecast"), ids::BACK).is_none());
    st.handle(ids::MODELS_BACK, UiAction::Press, &inp());
    assert_eq!(st.model_id(), before);
    let t = tree(&st);
    assert!(!has(&t, ids::PICK_WIND) && has(&t, ids::DOWNLOAD));
}

#[test]
fn a_page_back_comes_first() {
    let st = PanelState::default();
    let t = with_back(tree(&st), "Get forecast");
    assert_eq!(t.children[0].id, ids::BACK);
    assert!(is_back(&t.children[0], "Get forecast"));
}

#[test]
fn no_internet_is_said_in_the_form_which_keeps_what_was_chosen() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    choose_days(&mut st, "3");
    let before = text_of(&tree(&st), ids::DOWNLOAD);
    st.started(7, "download", Vec::new());
    st.job_ended(
        7,
        "download",
        Ok(&json(
            serde_json::json!({"status":"failed","reason":"No internet"}),
        )),
        download::catalogue(),
    );
    let t = tree(&st);
    let at = |id: &str| nodes(&t).iter().position(|n| n.id == id).expect(id);
    // Both stay in view: the message right above the button.
    let foot = find(&t, ids::FOOT).unwrap();
    assert_eq!(foot.hints, [("pin".to_string(), "bottom".to_string())]);
    assert!(has(foot, "msg-0") && has(foot, ids::DOWNLOAD));
    assert!(at("msg-0") < at(ids::DOWNLOAD));
    assert_eq!(text_of(&t, ids::DOWNLOAD), before);
    assert_eq!(off_of(&t, ids::DOWNLOAD), None, "try again at once");
}

#[test]
fn get_can_be_pressed_again_after_a_download_with_the_form_open() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    st.started(7, "download", Vec::new());
    assert!(st.set_progress(7, Some(0.5), "Downloading"));
    st.job_ended(
        7,
        "download",
        Ok(&json(serde_json::json!({"status":"done"}))),
        download::catalogue(),
    );
    assert_eq!(off_of(&tree(&st), ids::DOWNLOAD), None);
}

#[test]
fn the_next_form_starts_around_the_route_once_a_forecast_came() {
    let mut st = PanelState::default();
    st.set_route(Some(route()));
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    st.started(7, "download", Vec::new());
    st.open_form();
    assert!(!st.around_route(), "nothing came yet: as it was left");
    st.set_progress(7, Some(0.5), "Downloading");
    assert!(!st.around_route(), "never under the person's eyes");
    st.open_form();
    assert!(st.around_route());
}

#[test]
fn another_forecast_starts_without_the_last_good_news() {
    let mut st = PanelState {
        report: Report::line(Tone::Info, "Forecast ready"),
        ..PanelState::default()
    };
    st.open_form();
    assert!(!has(&tree(&st), "msg-0"));
    // What went wrong stays.
    st.report = Report::line(Tone::Warn, "No internet");
    st.open_form();
    assert!(has(&tree(&st), "msg-0"));
}

#[test]
fn only_one_line_stands_with_the_main_button() {
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    st.report = Report {
        lines: vec![
            (Tone::Info, "Forecast ready".to_string()),
            (Tone::Info, "Not shown: Waves".to_string()),
        ],
        ..Report::default()
    };
    let t = tree(&st);
    let foot = find(&t, ids::FOOT).unwrap();
    assert!(has(foot, "msg-0") && has(foot, ids::DOWNLOAD));
    assert!(!has(foot, "msg-1") && has(&t, "msg-1"));
}

#[test]
fn the_buttons_that_start_a_download_close_the_form_once_it_is_on_its_way() {
    let hinted = |t: &Node, id: &str| {
        find(t, id)
            .unwrap()
            .hints
            .contains(&("closes".to_string(), "job".to_string()))
    };
    let mut st = PanelState::default();
    drawn(&mut st, 44.0, 46.0, -6.0, -4.0);
    assert!(hinted(&tree(&st), ids::DOWNLOAD));
    assert!(!hinted(&tree(&st), ids::OPEN_FILE));
    st.ask = Some(300.0);
    assert!(hinted(&tree(&st), ids::ASK_YES));
}

#[test]
fn resume_after_a_job_the_panel_did_not_start_asks_for_that_job_again() {
    let args = |model: &str| vec![("model".to_string(), Value::Text(model.to_string()))];
    let mut st = PanelState::default();
    st.started(1, "download", args("gfs"));
    ended(&mut st, "download", serde_json::json!({"status":"done"}));
    // Another plugin's press: the app starts the job, not the panel.
    st.runs(2, args("ecmwf0p25"));
    st.job_ended(
        2,
        "download",
        Ok(&json(
            serde_json::json!({"status":"failed","reason":"No internet",
            "steps_kept":1,"of":3,"run":"2026122100"}),
        )),
        download::catalogue(),
    );
    let resume = st.report().resume.clone().expect("can resume");
    assert!(
        resume
            .iter()
            .any(|(n, v)| n == "model" && matches!(v, Value::Text(t) if t == "ecmwf0p25")),
        "{resume:?}"
    );
}
