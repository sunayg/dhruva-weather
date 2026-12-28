// SPDX-License-Identifier: GPL-3.0-or-later
//! Downloads under the Dhruva test kit, with recorded replies and no
//! network. Needs the wasm: `scripts/build-plugin.sh` first.
//!
//! The kit matches a request to a reply by its exact URL, and the last reply
//! for a URL repeats. To show that a request is *not* made again, a test ends
//! a list of replies with one that would change the result. NOMADS steps are
//! paced at one a second for real, so these tests use one day at 6 h (5 steps)
//! at most; the long run (41 steps) is tested natively with a fake pacer in
//! `src/download.rs`. The kit cannot cancel a job while it runs (`job` holds
//! the kit), so cancelling mid-way is tested natively; here a cancel that
//! arrives before the job starts is.

use dhruva_plugin_testkit::protocol::Value;
use dhruva_plugin_testkit::{Kit, KitBuilder, Permission};
use sources::{Area, Catalogue, ParamSet, Request, RunInfo, plan};
use std::path::PathBuf;

#[path = "../../grib/tests/common/mod.rs"]
mod common;
use common::{Msg, file};

const ALL: &[Permission] = &[
    Permission::Network,
    Permission::Files,
    Permission::RoutesRead,
    Permission::Notices,
];
const RUN: &str = "2026122100";
const MODELS: &str =
    r#"[{"name":"ecmwf0p25","lastrun":"2026122100","status":"ok","maxlength":360}]"#;

fn wasm_path() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    target.join("plugins/weather.wasm")
}

fn plugin(replies: &serde_json::Value) -> KitBuilder {
    let wasm = Kit::read_wasm(&wasm_path())
        .unwrap_or_else(|e| panic!("{e} (run scripts/build-plugin.sh first)"));
    Kit::builder(wasm)
        .permissions(ALL)
        .memory_bytes(256 << 20)
        .storage_bytes(64 << 20)
        .recorded_replies(&replies.to_string())
}

fn testdata(name: &str) -> Vec<u8> {
    let p = format!("{}/../../testdata/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// One recorded pair.
fn pair(url: &str, status: u16, body: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "request": {"method": "GET", "url": url},
        "reply": {"status": status, "body_hex": hex(body)},
    })
}

const BOSUN_FILE: &str = "bosun_ecmwf0p25_ccsds_small.grb2";
const MODELS_URL: &str = "https://grib.bosun.io/models";

fn area(s: f64, n: f64, w: f64, e: f64) -> Area {
    Area {
        south: s,
        north: n,
        west: w,
        east: e,
    }
}

fn plan_urls(
    model: &str,
    a: Area,
    days: u32,
    step_h: u32,
    params: ParamSet,
    run: &str,
) -> Vec<String> {
    let req = Request {
        model: model.to_string(),
        area: a,
        hours: days * 24,
        step_h,
        params,
    };
    plan(
        &req,
        &Catalogue::builtin(),
        RunInfo::from_ymdh(run).unwrap(),
        None,
    )
    .unwrap()
    .into_iter()
    .map(|f| f.url)
    .collect()
}

fn pressure_only() -> ParamSet {
    ParamSet {
        gust: false,
        pressure: true,
        waves: false,
        rain: false,
    }
}

const BISCAY: (f64, f64, f64, f64) = (40.0, 50.0, -10.0, 0.0);
const SPAIN: (f64, f64, f64, f64) = (44.0, 46.0, -6.0, -4.0);

fn box_args(
    model: &str,
    b: (f64, f64, f64, f64),
    days: i64,
    step_h: i64,
) -> Vec<(&'static str, Value)> {
    vec![
        ("model", Value::Text(model.to_string())),
        ("south", Value::Float(b.0)),
        ("north", Value::Float(b.1)),
        ("west", Value::Float(b.2)),
        ("east", Value::Float(b.3)),
        ("days", Value::Int(days)),
        ("step_h", Value::Int(step_h)),
    ]
}

fn gfs_args(extra: &[(&'static str, Value)]) -> Vec<(&'static str, Value)> {
    let mut a = box_args("gfs", BISCAY, 1, 6);
    a.push(("params", Value::Text("pressure".into())));
    a.push(("run", Value::Text(RUN.into())));
    a.extend(extra.iter().cloned());
    a
}

fn bosun_args(extra: &[(&'static str, Value)]) -> Vec<(&'static str, Value)> {
    let mut a = box_args("ecmwf0p25", SPAIN, 1, 3);
    a.extend(extra.iter().cloned());
    a
}

fn bosun_url() -> String {
    let b = SPAIN;
    plan_urls(
        "ecmwf0p25",
        area(b.0, b.1, b.2, b.3),
        1,
        3,
        ParamSet::default(),
        RUN,
    )
    .remove(0)
}

fn step_body(h: u32) -> Vec<u8> {
    let x = h as f32;
    file(&[
        Msg::u(h, vec![x, x + 1.0, x + 2.0, x, x + 1.0, x + 2.0]),
        Msg::v(h, vec![1.0; 6]),
        Msg::new(0, 3, 1, h, vec![101_300.0 + x; 6]).at_level(101, 0),
    ])
}

fn gfs_urls() -> Vec<String> {
    let b = BISCAY;
    plan_urls("gfs", area(b.0, b.1, b.2, b.3), 1, 6, pressure_only(), RUN)
}

fn result(v: Value) -> serde_json::Value {
    match v {
        Value::Text(t) => serde_json::from_str(&t).expect("the result is JSON text"),
        other => panic!("a text value, not {other:?}"),
    }
}

fn q(f: &dhruva_plugin_testkit::PublishedField) -> String {
    let t = format!("{:?}", f.quantity);
    t.rsplit("::").next().unwrap_or(&t).to_string()
}

fn files_in(kit: &Kit) -> Vec<String> {
    fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p.to_string_lossy().into_owned());
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(kit.data_path().expect("a data folder"), &mut out);
    out
}

#[test]
fn bosun_download_single_file_published() {
    let replies = serde_json::json!([
        pair(MODELS_URL, 200, MODELS.as_bytes()),
        pair(&bosun_url(), 200, &testdata(BOSUN_FILE)),
    ]);
    let mut kit = plugin(&replies).start().expect("the plugin starts");
    let r = result(
        kit.job(1, "download", &bosun_args(&[]))
            .expect("the job runs"),
    );
    assert_eq!(r["status"], "done", "{r}");
    let id = r["dataset"].as_str().unwrap().to_string();
    assert!(id.starts_with("ecmwf0p25-2026122100-"), "{id}");
    assert_eq!(r["source"], "grib.bosun.io");
    let fields = kit.published_fields();
    let wind = fields.iter().find(|f| q(f) == "WindMps").expect("wind");
    assert_eq!(wind.dataset, id);
    assert_eq!(
        wind.source,
        "ECMWF IFS 0.25° · ECMWF, CC BY 4.0 · via grib.bosun.io"
    );
    assert!(fields.iter().any(|f| q(f) == "PressureMslPa"));
    // The download is the saved file; its fields are saved with it.
    let files = files_in(&kit);
    for f in ["file.grib", "grids.bin", "index.json"] {
        assert!(
            files.iter().any(|n| n.ends_with(&format!("{id}/{f}"))),
            "{files:?}"
        );
    }
    assert!(files.iter().all(|n| !n.contains("dl-")), "{files:?}");
    // One notice, and nothing was asked that was not recorded.
    let n = kit.notices();
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(n[0].value.text.starts_with("ECMWF IFS 0.25°"));
    assert!(kit.unrecorded_fetches().is_empty());
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
    // The same download again is a no-op, with only `/models` asked for.
    let r = result(kit.job(2, "download", &bosun_args(&[])).unwrap());
    assert_eq!(r["status"], "up-to-date", "{r}");
}

#[test]
fn ask_above_10_mb_needs_confirm() {
    let mut a = box_args("ecmwf0p25", (15.0, 65.0, -70.0, -20.0), 5, 3);
    let mut kit = plugin(&serde_json::json!([])).start().unwrap();
    let r = result(kit.job(1, "download", &a).unwrap());
    assert_eq!(r["status"], "needs-confirm", "{r}");
    assert!(r["size_mb"].as_f64().unwrap() > 10.0, "{r}");
    assert!(
        kit.unrecorded_fetches().is_empty(),
        "nothing is asked before the yes"
    );
    assert!(kit.notices().is_empty());
    // With the yes it goes on (and finds no reply recorded: it fails).
    a.push(("confirmed", Value::Bool(true)));
    let r = result(kit.job(2, "download", &a).unwrap());
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(r["reason"], "No answer from grib.bosun.io");
    assert_eq!(kit.unrecorded_fetches().len(), 1);
}

#[test]
fn nomads_download_publishes_every_step() {
    let urls = gfs_urls();
    assert_eq!(urls.len(), 5);
    let replies: Vec<_> = urls
        .iter()
        .enumerate()
        .map(|(i, u)| pair(u, 200, &step_body(i as u32 * 6)))
        .collect();
    let mut kit = plugin(&replies.into()).start().unwrap();
    let r = result(kit.job(1, "download", &gfs_args(&[])).unwrap());
    assert_eq!(r["status"], "done", "{r}");
    let fields = kit.published_fields();
    assert_eq!(fields.len(), 2, "{fields:?}");
    for f in &fields {
        assert_eq!(f.valid_times_ms.len(), 5);
        assert_eq!(f.source, "GFS 0.25° · NOAA");
    }
    let progress: Vec<_> = kit.progress().into_iter().map(|p| p.2).collect();
    assert!(
        progress.contains(&"5 of 5 steps".to_string()),
        "{progress:?}"
    );
    assert_eq!(kit.notices().len(), 1);
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}

#[test]
fn bosun_400_reason_shown_and_gfs_offered() {
    let url = bosun_url();
    let replies = serde_json::json!([
        pair(MODELS_URL, 200, MODELS.as_bytes()),
        // Lost with the file; the repeat in memory gives the reason; a third
        // request would succeed and show up as a "done".
        pair(&url, 400, b""),
        pair(&url, 400, b"requested area is too large"),
        pair(&url, 200, &testdata(BOSUN_FILE)),
    ]);
    let mut kit = plugin(&replies).start().unwrap();
    let r = result(kit.job(1, "download", &bosun_args(&[])).unwrap());
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(r["reason"], "grib.bosun.io: requested area is too large");
    assert_eq!(r["offer_gfs"], true);
    assert_eq!(r["source"], "grib.bosun.io");
    assert!(kit.published_fields().is_empty());
    assert!(files_in(&kit).is_empty(), "{:?}", files_in(&kit));
    let n = kit.notices();
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].value.title, "Download failed");
}

#[test]
fn bosun_outdated_offers_gfs() {
    let outdated = MODELS.replace("ok", "outdated");
    let replies = serde_json::json!([
        pair(MODELS_URL, 200, outdated.as_bytes()),
        pair(&bosun_url(), 200, &testdata(BOSUN_FILE)),
    ]);
    let mut kit = plugin(&replies).start().unwrap();
    let r = result(kit.job(1, "download", &bosun_args(&[])).unwrap());
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(r["reason"], "grib.bosun.io: model out of date");
    assert_eq!(r["offer_gfs"], true);
    assert!(
        kit.published_fields().is_empty(),
        "the file was not fetched"
    );

    // The offer is a plain GFS download that works.
    let urls = gfs_urls();
    let replies: Vec<_> = urls
        .iter()
        .enumerate()
        .map(|(i, u)| pair(u, 200, &step_body(i as u32 * 6)))
        .collect();
    let mut kit = plugin(&replies.into()).start().unwrap();
    let r = result(kit.job(1, "download", &gfs_args(&[])).unwrap());
    assert_eq!(r["status"], "done");
}

#[test]
fn html_reply_refused() {
    let urls = gfs_urls();
    let mut replies: Vec<_> = urls
        .iter()
        .enumerate()
        .map(|(i, u)| pair(u, 200, &step_body(i as u32 * 6)))
        .collect();
    replies[1] = pair(
        &urls[1],
        200,
        b"<html><head><title>Bad request</title></head></html>",
    );
    let mut kit = plugin(&replies.into()).start().unwrap();
    let r = result(kit.job(1, "download", &gfs_args(&[])).unwrap());
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(r["reason"], "NOAA: not a GRIB file (Bad request)");
    assert_eq!(r["offer_gfs"], false);
    assert_eq!(
        (r["steps_kept"].as_u64(), r["of"].as_u64()),
        (Some(2), Some(5)),
        "the last step, fetched first, and step 1"
    );
    let files = files_in(&kit);
    assert!(files.iter().all(|n| !n.contains("dl-")), "{files:?}");
    assert!(files.iter().any(|n| n.ends_with("/1.grib")));
    assert!(kit.published_fields().is_empty());
}

#[test]
fn _429_stops_no_retry() {
    let urls = gfs_urls();
    let mut replies: Vec<_> = urls
        .iter()
        .enumerate()
        .map(|(i, u)| pair(u, 200, &step_body(i as u32 * 6)))
        .collect();
    // Step 3 is refused; a second ask would get the good file.
    replies[2] = pair(&urls[2], 429, b"");
    replies.insert(3, pair(&urls[2], 200, &step_body(12)));
    let mut kit = plugin(&replies.into()).start().unwrap();
    let r = result(kit.job(1, "download", &gfs_args(&[])).unwrap());
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(r["reason"], "NOAA: too many requests. Try later.");
    assert_eq!(r["source"], "nomads.ncep.noaa.gov");
    // The last step is fetched first, then 1 and 2; step 3 is refused.
    assert_eq!(r["steps_kept"], 3);
    assert!(kit.published_fields().is_empty());
}

#[test]
fn resume_fetches_only_missing() {
    let urls = gfs_urls();
    // Steps 1 and 2 answer once; asking again would be refused, so a resume
    // that fetched them again would fail. Step 3 is refused once, then good.
    let mut replies = Vec::new();
    for (i, u) in urls.iter().enumerate() {
        let body = step_body(i as u32 * 6);
        replies.push(match i {
            0 | 1 => vec![pair(u, 200, &body), pair(u, 429, b"")],
            2 => vec![pair(u, 429, b""), pair(u, 200, &body)],
            _ => vec![pair(u, 200, &body)],
        });
    }
    let replies: Vec<_> = replies.into_iter().flatten().collect();
    let mut kit = plugin(&replies.into()).start().unwrap();
    let r = result(kit.job(1, "download", &gfs_args(&[])).unwrap());
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(r["steps_kept"], 3, "the last step, then 1 and 2");
    assert!(kit.published_fields().is_empty());
    // Resume: same request, and the run the failure named.
    let run = r["run"].as_str().unwrap().to_string();
    let r = result(
        kit.job(2, "download", &gfs_args(&[("run", Value::Text(run))]))
            .unwrap(),
    );
    assert_eq!(r["status"], "done", "{r}");
    let fields = kit.published_fields();
    assert_eq!(fields.len(), 2);
    assert!(fields.iter().all(|f| f.valid_times_ms.len() == 5));
    let files = files_in(&kit);
    assert!(
        files
            .iter()
            .all(|n| !n.ends_with("/1.grib") && !n.contains("dl-")),
        "{files:?}"
    );
}

#[test]
fn cancel_keeps_finished_steps_and_old_forecast() {
    // The old forecast: a full run. The new one is cancelled before its
    // first request (the kit cannot cancel while a job runs).
    let old_urls = {
        let b = BISCAY;
        plan_urls(
            "gfs",
            area(b.0, b.1, b.2, b.3),
            1,
            6,
            pressure_only(),
            "2026122018",
        )
    };
    let replies: Vec<_> = old_urls
        .iter()
        .enumerate()
        .map(|(i, u)| pair(u, 200, &step_body(i as u32 * 6)))
        .collect();
    let mut kit = plugin(&replies.into()).start().unwrap();
    let mut old = gfs_args(&[]);
    old.retain(|(n, _)| *n != "run");
    old.push(("run", Value::Text("2026122018".into())));
    let r = result(kit.job(1, "download", &old).unwrap());
    assert_eq!(r["status"], "done", "{r}");
    let old_id = r["dataset"].as_str().unwrap().to_string();
    let shown = kit.published_fields().len();
    assert_eq!(shown, 2);

    kit.cancel_job(2);
    let r = result(kit.job(2, "download", &gfs_args(&[])).unwrap());
    assert_eq!(r["status"], "stopped", "{r}");
    assert_eq!(
        (r["steps_kept"].as_u64(), r["of"].as_u64()),
        (Some(0), Some(5))
    );
    assert_eq!(r["reason"], "Stopped: 0 of 5 steps kept");
    // The old forecast is still published, whole, and still saved.
    let fields = kit.published_fields();
    assert_eq!(fields.len(), shown);
    assert!(fields.iter().all(|f| f.dataset == old_id && !f.removed));
    assert!(
        files_in(&kit)
            .iter()
            .any(|n| n.ends_with(&format!("{old_id}/index.json")))
    );
    // A stop is no news: only the first download raised a notice.
    assert_eq!(kit.notices().len(), 1);
}

#[test]
fn download_around_the_active_route() {
    // A route over the 180° line: the box is 2° wider on each side and
    // crosses it, so NOMADS is asked in two pieces, and the plan for that
    // box is what the replies are recorded for.
    let wanted = area(-19.5, -12.0, 176.0, -170.0);
    let urls = plan_urls("gfs", wanted, 1, 6, pressure_only(), RUN);
    assert_eq!(urls.len(), 10, "two pieces for each of 5 steps");
    let replies: Vec<_> = urls
        .iter()
        .enumerate()
        .map(|(i, u)| pair(u, 200, &step_body((i as u32 / 2) * 6)))
        .collect();
    let route = [(-17.0, 178.0), (-17.5, -179.0), (-14.0, -172.0)];
    let mut kit = plugin(&replies.into())
        .route("r1", "Fiji to Samoa", &route)
        .active_route("r1", None)
        .start()
        .unwrap();
    let args = [
        ("model", Value::Text("gfs".into())),
        ("around_route", Value::Bool(true)),
        ("days", Value::Int(1)),
        ("step_h", Value::Int(6)),
        ("params", Value::Text("pressure".into())),
        ("run", Value::Text(RUN.into())),
    ];
    let r = result(kit.job(1, "download", &args).unwrap());
    assert!(
        kit.unrecorded_fetches().is_empty(),
        "{:?}",
        kit.unrecorded_fetches()
    );
    assert_eq!(r["status"], "done", "{r}");
    assert!(!kit.published_fields().is_empty());
}
