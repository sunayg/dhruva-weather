// SPDX-License-Identifier: GPL-3.0-or-later
//! Another plugin asks for a forecast, under the Dhruva test kit. Needs the
//! wasm: `scripts/build-plugin.sh` first.

use dhruva_plugin_testkit::protocol::{EventKind, Value};
use dhruva_plugin_testkit::{
    Bbox, FieldQuantity, ForecastOffer, ForecastWant, Kit, KitBuilder, Permission,
};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const ALL: &[Permission] = &[
    Permission::Network,
    Permission::Files,
    Permission::RoutesRead,
];
const DAY_MS: i64 = 86_400_000;

fn plugin() -> KitBuilder {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let wasm = Kit::read_wasm(&target.join("plugins/weather.wasm"))
        .unwrap_or_else(|e| panic!("{e} (run scripts/build-plugin.sh first)"));
    Kit::builder(wasm)
        .memory_bytes(256 << 20)
        .storage_bytes(64 << 20)
}

/// From now (the plugin reads the real clock) for `days`.
fn want(days: i64) -> ForecastWant {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let now = i64::try_from(now.as_millis()).unwrap();
    ForecastWant {
        area: Bbox {
            south_deg: 44.0,
            north_deg: 46.0,
            west_deg: -6.0,
            east_deg: -4.0,
        },
        from_ms: now,
        to_ms: now + days * DAY_MS,
        quantities: vec![FieldQuantity::WindMps],
    }
}

fn ask(kit: &mut Kit, days: i64) -> Vec<ForecastOffer> {
    kit.ask_forecast(want(days))
        .expect("the ask is handled")
        .expect("an answer, also an empty one")
}

#[test]
fn an_ask_is_answered_without_network_and_changes_nothing() {
    let mut kit = plugin().permissions(ALL).start().expect("starts");
    assert!(kit.offers().wants.contains(&EventKind::ForecastAsked));
    let panels = |kit: &Kit| ["main", "get", "what", "here"].map(|p| format!("{:?}", kit.panel(p)));
    let before = panels(&kit);
    let offers = ask(&mut kit, 1);
    assert_eq!(offers[0].title, "GFS 2 days");
    assert!(offers.len() > 1 && offers.len() <= 8);
    assert_eq!(panels(&kit), before);
    assert!(kit.unrecorded_fetches().is_empty(), "no network call");
    assert!(kit.started_jobs().is_empty());
    assert!(kit.published_fields().is_empty());
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
    // Too far ahead: an answer still.
    let mut far = want(1);
    far.from_ms += 30 * DAY_MS;
    far.to_ms += 31 * DAY_MS;
    assert_eq!(kit.ask_forecast(far).unwrap().map(|o| o.len()), Some(0));
}

#[test]
fn without_the_network_permission_the_answer_is_empty() {
    let mut kit = plugin()
        .permissions(&[Permission::Files, Permission::RoutesRead])
        .start()
        .expect("starts");
    assert!(ask(&mut kit, 1).is_empty());
}

/// The job of an offer, run as the engine runs it.
fn get(kit: &mut Kit, job: u64, o: &ForecastOffer) -> Result<String, String> {
    let args: Vec<(&str, Value)> = o
        .args
        .iter()
        .map(|(n, v)| (n.as_str(), v.clone()))
        .collect();
    match kit.job(job, &o.job, &args) {
        Ok(Value::Text(t)) => Ok(t),
        Err(dhruva_plugin_testkit::CallError::Failed(e)) => Err(e),
        other => panic!("{other:?}"),
    }
}

fn ecmwf(offers: &[ForecastOffer]) -> ForecastOffer {
    offers
        .iter()
        .find(|o| o.title == "ECMWF 2 days")
        .expect("ECMWF is offered")
        .clone()
}

fn replies() -> String {
    let file = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/bosun_ecmwf0p25_ccsds_small.grb2"
    ))
    .unwrap();
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let models = br#"[{"name":"ecmwf0p25","lastrun":"2026122100","status":"ok","maxlength":360}]"#;
    let url = "https://grib.bosun.io/grib?model=ecmwf0p25&latmin=43.737&latmax=46.263\
               &lonmin=-6.263&lonmax=-3.737&length=48&encoding=ccsds";
    serde_json::json!([
        {"request": {"method": "GET", "url": "https://grib.bosun.io/models"},
         "reply": {"status": 200, "body_hex": hex(models)}},
        {"request": {"method": "GET", "url": url},
         "reply": {"status": 200, "body_hex": hex(&file)}},
    ])
    .to_string()
}

#[test]
fn the_job_of_an_offer_publishes_the_forecast() {
    let mut kit = plugin()
        .permissions(ALL)
        .recorded_replies(&replies())
        .start()
        .expect("starts");
    let offer = ecmwf(&ask(&mut kit, 1));
    let said = get(&mut kit, 1, &offer);
    assert!(
        kit.unrecorded_fetches().is_empty(),
        "{:?}",
        kit.unrecorded_fetches()
    );
    assert_eq!(said, Ok("ECMWF 00Z ready".to_string()));
    assert!(!kit.published_fields().is_empty());
    assert!(!kit.shown_fields().is_empty(), "shown as its own download");
    // The model last downloaded is offered first from then on.
    assert_eq!(ask(&mut kit, 1)[0].title, "ECMWF 2 days");
    // Asked again, the same run is there: done, not an error.
    assert_eq!(get(&mut kit, 2, &offer), Ok("Up to date".to_string()));
}

#[test]
fn a_job_that_gets_nothing_is_an_error_with_one_line() {
    // No recorded reply: the server cannot be reached.
    let mut kit = plugin().permissions(ALL).start().expect("starts");
    let offers = ask(&mut kit, 1);
    let why = get(&mut kit, 1, &offers[0]).expect_err("nothing was downloaded");
    assert!(why.chars().count() <= 40 && !why.contains('\n'), "{why:?}");
    assert!(kit.published_fields().is_empty());
}
