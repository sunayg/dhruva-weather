// SPDX-License-Identifier: GPL-3.0-or-later
//! Opening GRIB files, keeping them, and publishing them again at start,
//! under the Dhruva test kit. Needs the wasm: `scripts/build-plugin.sh` first.
//!
//! The kit's field store has no byte budget (only the 64 field, 4 million
//! point and 241 step limits), so the budget rules are tested natively in
//! `src/publish.rs` against a fake field store with a byte budget.

use dhruva_plugin_testkit::protocol::Value;
use dhruva_plugin_testkit::{Kit, KitBuilder, Permission, PublishedField};
use std::path::{Path, PathBuf};

#[path = "../../grib/tests/common/mod.rs"]
mod common;
use common::{Msg, file};

const ALL: &[Permission] = &[
    Permission::Network,
    Permission::Files,
    Permission::RoutesRead,
    Permission::Notices,
];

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

/// A folder for a kit's data, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let p = std::env::temp_dir().join(format!("weather-c2-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn result(v: Value) -> serde_json::Value {
    match v {
        Value::Text(t) => serde_json::from_str(&t).expect("the result is JSON text"),
        other => panic!("a text value, not {other:?}"),
    }
}

/// The quantity's name, such as `WindMps`.
fn q(f: &PublishedField) -> String {
    let t = format!("{:?}", f.quantity);
    t.rsplit("::").next().unwrap_or(&t).to_string()
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(files_under(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

#[test]
fn open_file_publishes_wind_and_pressure() {
    let mut kit = plugin()
        .picked_file("gfs-biscay.grb2", testdata("nomads_gfs_f024_10x10.grb2"))
        .start()
        .expect("the plugin starts");
    let r = result(kit.job(1, "open-file", &[]).expect("the job runs"));
    assert_eq!(r["status"], "opened", "{r}");
    let id = r["dataset"].as_str().unwrap().to_string();
    assert!(id.starts_with("file-"), "{id}");
    assert_eq!(r["name"], "gfs-biscay.grb2");
    let shown: Vec<_> = r["on_chart"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["label"].as_str().unwrap().to_string())
        .collect();
    assert!(shown.contains(&"Wind".to_string()), "{shown:?}");
    assert!(shown.contains(&"Pressure".to_string()), "{shown:?}");
    assert_eq!(r["bad"].as_array().unwrap().len(), 0, "{r}");

    let fields = kit.published_fields();
    let wind = fields.iter().find(|f| q(f) == "WindMps").expect("wind");
    let pressure = fields
        .iter()
        .find(|f| q(f) == "PressureMslPa")
        .expect("pressure");
    for f in [wind, pressure] {
        assert_eq!(f.dataset, id);
        assert_eq!(f.source, "gfs-biscay.grb2", "the source is the file name");
        assert_eq!(f.part, 0);
        assert_eq!(f.valid_times_ms.len(), 1);
        assert_eq!(
            (
                f.area.south_deg,
                f.area.north_deg,
                f.area.west_deg,
                f.area.east_deg
            ),
            (40.0, 50.0, -10.0, 0.0)
        );
    }
    // A vector point has two values.
    let (c, rows) = wind.grid_shapes[0];
    assert_eq!(wind.value_count, 2 * (c * rows) as usize);
    assert_eq!(pressure.value_count, (c * rows) as usize);
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}

#[test]
fn a_cancelled_picker_is_not_an_error() {
    let mut kit = plugin().start().expect("the plugin starts");
    let r = result(kit.job(1, "open-file", &[]).expect("the job runs"));
    assert_eq!(r["status"], "cancelled");
    assert!(kit.published_fields().is_empty());
}

#[test]
fn file_with_bad_messages_loads_good_and_names_bad() {
    // Wind, pressure, one message with PNG packing, one cut-off message.
    let vals: Vec<f32> = (0..6).map(|i| i as f32).collect();
    let mut png = Msg::new(0, 3, 1, 3, vals.clone()).at_level(101, 0);
    png.packing = 41;
    let mut bytes = file(&[
        Msg::u(0, vals.clone()),
        Msg::v(0, vals.clone()),
        Msg::new(0, 3, 1, 0, vals.clone()).at_level(101, 0),
        png,
    ]);
    let cut = file(&[Msg::new(0, 3, 1, 3, vals).at_level(101, 0)]);
    bytes.extend_from_slice(&cut[..cut.len() - 20]);

    let mut kit = plugin()
        .picked_file("mixed.grb2", bytes)
        .start()
        .expect("the plugin starts");
    let r = result(kit.job(1, "open-file", &[]).expect("the job runs"));
    assert_eq!(r["status"], "opened", "{r}");
    let bad = r["bad"].as_array().unwrap();
    assert!(
        bad.iter()
            .any(|b| b["name"] == "message 4" && b["reason"].as_str().unwrap().contains("PNG")),
        "the PNG message is named: {bad:?}"
    );
    assert!(bad.len() >= 2, "the cut message is named too: {bad:?}");
    assert!(
        bad.iter()
            .all(|b| b["name"].as_str().unwrap().starts_with("message "))
    );
    let got: Vec<_> = kit.published_fields().iter().map(q).collect();
    assert!(got.contains(&"WindMps".to_string()), "{got:?}");
    assert!(got.contains(&"PressureMslPa".to_string()), "{got:?}");
}

#[test]
fn antimeridian_file_publishes_two_parts() {
    // 170..190 east in 5 degree steps: five columns, 180 is the third.
    let g = |m: Msg| m.grid(5, 2, 10.0, 170.0, 11.0, 190.0);
    let vals: Vec<f32> = (0..10).map(|i| i as f32).collect();
    let bytes = file(&[
        g(Msg::u(0, vals.clone())),
        g(Msg::v(0, vals.iter().map(|v| v + 100.0).collect())),
        g(Msg::u(3, vals.clone())),
        g(Msg::v(3, vals.iter().map(|v| v + 100.0).collect())),
    ]);
    let mut kit = plugin()
        .picked_file("pacific.grb2", bytes)
        .start()
        .expect("the plugin starts");
    let r = result(kit.job(1, "open-file", &[]).expect("the job runs"));
    assert_eq!(r["status"], "opened", "{r}");
    assert_eq!(r["bad"].as_array().unwrap().len(), 0, "{r}");
    assert!(r["reason"].is_null(), "{r}");
    let mut winds: Vec<_> = kit
        .published_fields()
        .into_iter()
        .filter(|f| q(f) == "WindMps")
        .collect();
    winds.sort_by_key(|f| f.part);
    assert_eq!(winds.len(), 2, "two parts: {winds:?}");
    let (p0, p1) = (&winds[0], &winds[1]);
    assert_eq!((p0.part, p1.part), (0, 1));
    assert_eq!(p0.dataset, p1.dataset);
    // Part 0 ends at 180, part 1 starts at -180.
    assert_eq!((p0.area.west_deg, p0.area.east_deg), (170.0, 180.0));
    assert_eq!((p1.area.west_deg, p1.area.east_deg), (-180.0, -170.0));
    assert_eq!(p0.grid_shapes, vec![(3, 2); 2]);
    assert_eq!(p1.grid_shapes, vec![(3, 2); 2]);
    assert_eq!(p0.valid_times_ms.len(), 2);
}

#[test]
fn datasets_published_again_at_init() {
    let dir = Scratch::new("again");
    let id;
    let first: Vec<(String, u8, usize)>;
    {
        let mut kit = plugin()
            .data_dir(&dir.0)
            .picked_file("gfs.grb2", testdata("nomads_gfs_f024_10x10.grb2"))
            .start()
            .expect("the plugin starts");
        let r = result(kit.job(1, "open-file", &[]).expect("the job runs"));
        assert_eq!(r["status"], "opened", "{r}");
        id = r["dataset"].as_str().unwrap().to_string();
        first = kit
            .published_fields()
            .iter()
            .map(|f| (q(f), f.part, f.value_count))
            .collect();
        assert!(!first.is_empty());
    }
    // The GRIB file is not needed to publish again: take it away.
    let grib = files_under(&dir.0)
        .into_iter()
        .find(|p| p.ends_with("file.grib"))
        .expect("a copy of the file is kept");
    assert!(grib.to_string_lossy().contains(&id));
    std::fs::remove_file(&grib).unwrap();

    let kit = plugin()
        .data_dir(&dir.0)
        .start()
        .expect("the plugin starts again");
    let mut again: Vec<(String, u8, usize)> = kit
        .published_fields()
        .iter()
        .map(|f| (q(f), f.part, f.value_count))
        .collect();
    let mut first = first;
    first.sort();
    again.sort();
    assert_eq!(
        again, first,
        "the same fields are on the chart after a restart"
    );
    for f in kit.published_fields() {
        assert_eq!(f.dataset, id);
        assert_eq!(f.source, "gfs.grb2");
    }
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}

#[test]
fn quota_full_says_so() {
    let dir = Scratch::new("quota");
    // Room for the copy of the file, not for its fields.
    let mut kit = plugin()
        .data_dir(&dir.0)
        .storage_bytes(30_000)
        .picked_file("gfs.grb2", testdata("nomads_gfs_f024_10x10.grb2"))
        .start()
        .expect("the plugin starts");
    let r = result(kit.job(1, "open-file", &[]).expect("the job runs"));
    assert_eq!(r["status"], "failed", "{r}");
    let why = r["reason"].as_str().unwrap();
    assert!(why.contains("no room"), "{why}");
    assert!(r["dataset"].is_null());
    assert!(kit.published_fields().is_empty());
    // Nothing half-written is left in the folder.
    let left: Vec<_> = files_under(&dir.0);
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn delete_dataset_takes_it_off_the_chart_and_removes_its_files() {
    let dir = Scratch::new("delete");
    let mut kit = plugin()
        .data_dir(&dir.0)
        .picked_file("gfs.grb2", testdata("nomads_gfs_f024_10x10.grb2"))
        .start()
        .expect("the plugin starts");
    let r = result(kit.job(1, "open-file", &[]).expect("the job runs"));
    let id = r["dataset"].as_str().unwrap().to_string();
    assert!(!files_under(&dir.0).is_empty());
    let d = result(
        kit.job(2, "delete-dataset", &[("dataset", Value::Text(id.clone()))])
            .expect("the job runs"),
    );
    assert_eq!(d["dataset"], id.as_str());
    assert_eq!(d["name"], "gfs.grb2");
    assert!(files_under(&dir.0).is_empty(), "{:?}", files_under(&dir.0));
    let fields = kit.published_fields();
    assert!(!fields.is_empty());
    assert!(fields.iter().all(|f| f.removed), "all taken off the chart");
    // Without a name, or with a bad one, a plain error and nothing deleted.
    assert!(kit.job(3, "delete-dataset", &[]).is_err());
    assert!(
        kit.job(
            4,
            "delete-dataset",
            &[("dataset", Value::Text("../x".into()))]
        )
        .is_err()
    );
}

#[test]
fn a_big_file_opens_within_the_plugin_memory() {
    // Wind and pressure on 2000 x 1500 points: 9 million values, 36 MB as
    // floats, from a file of a few hundred bytes (constant fields). The
    // plugin must not hold the file's fields, the converted copies and the
    // published ones all at once.
    let grid = |m: Msg| m.grid(2000, 1500, -37.5, -50.0, 37.45, 49.95).constant(5.0);
    let bytes = file(&[
        grid(Msg::u(0, vec![])),
        grid(Msg::v(0, vec![])),
        grid(Msg::new(0, 3, 0, 0, vec![]).at_level(101, 0)),
    ]);
    let scratch = Scratch::new("big");
    let mut kit = plugin()
        .data_dir(&scratch.0)
        .picked_file("big.grb2", bytes)
        .start()
        .expect("the plugin starts");
    let r = result(kit.job(1, "open-file", &[]).expect("the job runs"));
    assert_eq!(r["status"], "opened", "{r}");
    let fields = kit.published_fields();
    assert_eq!(fields.len(), 2, "wind and pressure: {fields:?}");
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}
