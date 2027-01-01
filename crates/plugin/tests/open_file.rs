// SPDX-License-Identifier: GPL-3.0-or-later
//! Opening GRIB files, keeping them, and publishing them again at start,
//! under the Dhruva test kit. Needs the wasm: `scripts/build-plugin.sh` first.
//!
//! The kit's field store has no byte budget (only the 64 field, 4 million
//! point and 241 step limits), so the budget rules are tested natively in
//! `src/publish.rs` against a fake field store with a byte budget.

use dhruva_plugin_testkit::protocol::Value;
use dhruva_plugin_testkit::{CallError, Kit, KitBuilder, Permission, PublishedField};
use std::path::{Path, PathBuf};

#[path = "common/grib.rs"]
mod common;
use common::{Msg, file};

const ALL: &[Permission] = &[
    Permission::Network,
    Permission::Files,
    Permission::RoutesRead,
    Permission::Notices,
];

fn warnings(kit: &Kit) -> Vec<String> {
    kit.warnings()
}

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

/// What a job answers the engine: one short line, or why it failed. The
/// detail is in the panel (`said`).
fn line(r: Result<Value, CallError>) -> Result<String, String> {
    let text = match r {
        Ok(Value::Text(t)) => Ok(t),
        Err(CallError::Failed(e)) => Err(e),
        other => panic!("a text or a plain error, not {other:?}"),
    };
    {
        let (Ok(t) | Err(t)) = &text;
        assert!(!t.contains('{') && t.chars().count() <= 100, "{t:?}");
    }
    text
}

/// Every status line in the panel: what the last job said.
fn said(kit: &Kit) -> Vec<String> {
    fn walk(n: &dhruva_plugin_testkit::protocol::UiNode, out: &mut Vec<String>) {
        if let dhruva_plugin_testkit::protocol::UiKind::Status { text, .. } = &n.kind {
            out.push(text.clone());
        }
        n.children.iter().for_each(|c| walk(c, out));
    }
    let mut out = Vec::new();
    if let Some(p) = kit.panel("main") {
        walk(&p, &mut out);
    }
    out
}

/// The dataset the plugin put on the chart first.
fn first_dataset(kit: &Kit) -> String {
    kit.published_fields()[0].dataset.clone()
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
            } else if p.file_name().is_none_or(|n| n != "view.json") {
                // What shows is kept apart from the forecasts.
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
    let r = line(kit.job(1, "open-file", &[])).unwrap();
    assert!(r.starts_with("Opened: wind, pressure"), "{r}");
    let id = first_dataset(&kit);
    assert!(id.starts_with("file-"), "{id}");
    assert!(
        said(&kit).iter().all(|t| !t.starts_with("Unreadable")),
        "{:?}",
        said(&kit)
    );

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
    let r = line(kit.job(1, "open-file", &[]));
    assert_eq!(r, Ok("No file".to_string()));
    assert!(said(&kit).is_empty(), "nothing to say about no file");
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
    let r = line(kit.job(1, "open-file", &[])).unwrap();
    assert!(r.starts_with("Opened: wind, pressure"), "{r}");
    // The panel names the messages that could not be read: the PNG one
    // (4th) and the cut one.
    let said = said(&kit);
    let bad = said
        .iter()
        .find_map(|t| t.strip_prefix("Unreadable: messages "))
        .unwrap_or_else(|| panic!("an Unreadable line: {said:?}"));
    let numbers: Vec<_> = bad.split(", ").collect();
    assert!(numbers.contains(&"4"), "the PNG message is named: {bad}");
    assert!(numbers.len() >= 2, "the cut message is named too: {bad}");
    let got: Vec<_> = kit.published_fields().iter().map(q).collect();
    assert!(got.contains(&"WindMps".to_string()), "{got:?}");
    assert!(got.contains(&"PressureMslPa".to_string()), "{got:?}");
}

/// 10 m wind over the world at 0.25 degrees, as constant fields.
fn world_wind(steps: u32) -> Vec<Msg> {
    let world = |m: Msg| m.grid(1440, 721, -90.0, 0.0, 90.0, 359.75).constant(5.0);
    (0..steps)
        .flat_map(|t| {
            [
                world(Msg::u(3 * t, Vec::new())),
                world(Msg::v(3 * t, Vec::new())),
            ]
        })
        .collect()
}

#[test]
fn a_very_large_file_is_called_too_large() {
    // 13 steps are over the reader's values, 11 over one field's bytes.
    for steps in [13, 11] {
        let mut kit = plugin()
            .picked_file("world.grb2", file(&world_wind(steps)))
            .start()
            .expect("the plugin starts");
        let r = line(kit.job(1, "open-file", &[]));
        assert_eq!(r, Err("Too much in this file".to_string()), "{steps}");
        assert_eq!(
            said(&kit),
            ["Too much in this file. Try a smaller area or fewer days"],
            "{steps}"
        );
        assert!(kit.published_fields().is_empty());
    }
}

#[test]
fn what_fits_of_a_very_large_file_opens_and_says_what_happened() {
    let mut msgs = vec![Msg::new(0, 3, 1, 0, vec![1.0; 6]).at_level(101, 0)];
    msgs.extend(world_wind(13));
    let mut kit = plugin()
        .picked_file("world.grb2", file(&msgs))
        .start()
        .expect("the plugin starts");
    let r = line(kit.job(1, "open-file", &[]));
    assert_eq!(r, Ok("Opened: pressure".to_string()));
    assert_eq!(
        said(&kit),
        [
            "Opened: pressure",
            "Some left out: too much in this file. Try a smaller area or fewer days"
        ]
    );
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
    let r = line(kit.job(1, "open-file", &[])).unwrap();
    assert!(r.starts_with("Opened: wind"), "{r}");
    let said = said(&kit);
    assert!(
        said.iter()
            .all(|t| !t.starts_with("Unreadable") && !t.starts_with("Saved, not")),
        "{said:?}"
    );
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
        let r = line(kit.job(1, "open-file", &[])).unwrap();
        assert!(r.starts_with("Opened: wind, pressure"), "{r}");
        id = first_dataset(&kit);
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
    let why = line(kit.job(1, "open-file", &[])).unwrap_err();
    assert!(why.contains("Storage full"), "{why}");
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
    line(kit.job(1, "open-file", &[])).unwrap();
    let id = first_dataset(&kit);
    assert!(!files_under(&dir.0).is_empty());
    let d = line(kit.job(2, "delete-dataset", &[("dataset", Value::Text(id))]));
    assert_eq!(d, Ok("Deleted".to_string()));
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
    let r = line(kit.job(1, "open-file", &[])).unwrap();
    assert!(r.starts_with("Opened: wind, pressure"), "{r}");
    let fields = kit.published_fields();
    assert_eq!(fields.len(), 2, "wind and pressure: {fields:?}");
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}

/// Wind (u and v) for `hours` steps on a constant grid.
fn wind_file(columns: u32, rows: u32, hours: u32) -> Vec<u8> {
    let lat2 = -30.0 + f64::from(rows - 1) * 0.05;
    let lon2 = -50.0 + f64::from(columns - 1) * 0.05;
    let grid = |m: Msg| {
        m.grid(columns, rows, -30.0, -50.0, lat2, lon2)
            .constant(5.0)
    };
    let mut msgs = Vec::new();
    for h in 0..hours {
        msgs.push(grid(Msg::u(h, vec![])));
        msgs.push(grid(Msg::v(h, vec![])));
    }
    file(&msgs)
}

#[test]
fn a_field_too_big_to_keep_is_too_much_and_the_plugin_stays_up() {
    // The reviewer's probe: wind on 1400 x 700 points, 11 steps, 86 MB of
    // values. It used to run the plugin out of memory.
    let dir = Scratch::new("toobig");
    let mut kit = plugin()
        .data_dir(&dir.0)
        .picked_file("big.grb2", wind_file(1400, 700, 11))
        .start()
        .expect("the plugin starts");
    let why = line(kit.job(1, "open-file", &[])).unwrap_err();
    assert!(!why.is_empty(), "the job fails with a reason");
    // Too big to keep is not damage, and nothing is called unreadable.
    assert_eq!(
        said(&kit),
        ["Too much in this file. Try a smaller area or fewer days"]
    );
    assert!(kit.published_fields().is_empty());
    assert!(
        files_under(&dir.0).is_empty(),
        "nothing is kept: {:?}",
        files_under(&dir.0)
    );
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}

#[test]
fn a_big_forecast_opens_restarts_and_can_be_deleted_in_256_mib() {
    // 1000 x 500 points, 11 steps: 44 MB of values, just under the cap.
    let dir = Scratch::new("bigrestart");
    let id;
    {
        let mut kit = plugin()
            .data_dir(&dir.0)
            .picked_file("big.grb2", wind_file(1000, 500, 11))
            .start()
            .expect("the plugin starts");
        let r = line(kit.job(1, "open-file", &[])).unwrap();
        assert!(r.starts_with("Opened: wind"), "{r}");
        id = first_dataset(&kit);
        let f = kit.published_fields();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].value_count, 2 * 1000 * 500 * 11);
        assert!(kit.problems().is_empty(), "{:?}", kit.problems());
    }
    // Every start loads it again, with no file to decode and no fault.
    let mut kit = plugin()
        .data_dir(&dir.0)
        .start()
        .expect("the plugin starts again with the big forecast saved");
    let f = kit.published_fields();
    assert_eq!(f.len(), 1, "it is on the chart again");
    assert_eq!(f[0].value_count, 2 * 1000 * 500 * 11);
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
    // And it can be deleted.
    let d = line(kit.job(2, "delete-dataset", &[("dataset", Value::Text(id))]));
    assert_eq!(d, Ok("Deleted".to_string()));
    assert!(files_under(&dir.0).is_empty(), "{:?}", files_under(&dir.0));
    assert!(kit.published_fields().iter().all(|f| f.removed));
}

#[test]
fn a_saved_forecast_with_a_field_over_the_cap_loads_and_can_be_deleted() {
    use weather_plugin::datasets::{DatasetIndex, FieldEntry};
    use weather_plugin::grids::Quantity;
    // A folder as an older version may have left it: the index says one
    // field has 86 MB of values (the grids file need not even hold them:
    // they are never read).
    let dir = Scratch::new("legacy");
    let id = "file-0badf00d";
    let folder = dir.0.join("datasets").join(id);
    std::fs::create_dir_all(&folder).unwrap();
    let index = DatasetIndex {
        request: None,
        version: 1,
        id: id.to_string(),
        name: "old.grb2".to_string(),
        source: "old.grb2".to_string(),
        model: None,
        run_ms: 1_797_811_200_000,
        area: None,
        size_bytes: 4,
        hash: String::new(),
        saved_ms: 1_797_811_200_001,
        skipped: Vec::new(),
        not_shown: Vec::new(),
        fields: vec![FieldEntry {
            quantity: Quantity::Wind,
            height_m: Some(10.0),
            part: 0,
            columns: 1400,
            rows: 700,
            steps: 11,
            first_ms: 1_797_811_200_000,
            last_ms: 1_797_811_200_000 + 10 * 3_600_000,
            south: -30.0,
            north: 4.95,
            west: -50.0,
            east: 19.95,
            offset: 10,
            len: 56 + 8 * 11 + 4 * 2 * 1400 * 700 * 11,
        }],
    };
    std::fs::write(
        folder.join("index.json"),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
    std::fs::write(folder.join("file.grib"), b"GRIB").unwrap();
    // grids.bin: the header and one record of the length the index says (its
    // values are zeros).
    let entry = &index.fields[0];
    let mut head = b"DWGR    ".to_vec();
    head.extend_from_slice(&((entry.len - 4) as u32).to_le_bytes());
    head.extend_from_slice(&[1, 1]);
    head.extend_from_slice(&10f32.to_le_bytes());
    head.extend_from_slice(&[0, 0]);
    head.extend_from_slice(&1400u32.to_le_bytes());
    head.extend_from_slice(&700u32.to_le_bytes());
    head.extend_from_slice(&11u32.to_le_bytes());
    for v in [-30.0f64, 4.95, -50.0, 19.95] {
        head.extend_from_slice(&v.to_le_bytes());
    }
    for i in 0..11i64 {
        head.extend_from_slice(&(1_797_811_200_000 + i * 3_600_000).to_le_bytes());
    }
    let grids = std::fs::File::create(folder.join("grids.bin")).unwrap();
    std::io::Write::write_all(&mut &grids, &head).unwrap();
    grids.set_len(entry.offset + entry.len).unwrap();

    let mut kit = plugin()
        .data_dir(&dir.0)
        .storage_bytes(256 << 20)
        .start()
        .expect("the plugin starts with it saved");
    assert!(kit.published_fields().is_empty());
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
    let d = line(kit.job(
        1,
        "delete-dataset",
        &[("dataset", Value::Text(id.to_string()))],
    ));
    assert_eq!(d, Ok("Deleted".to_string()));
    assert!(files_under(&dir.0).is_empty(), "{:?}", files_under(&dir.0));
}

#[test]
fn what_is_not_shown_has_plain_names_never_grib_codes() {
    let vals: Vec<f32> = (0..6).map(|i| i as f32).collect();
    let bytes = file(&[
        Msg::u(0, vals.clone()),
        Msg::v(0, vals.clone()),
        Msg::new(0, 0, 0, 0, vals.clone()),
        Msg::new(0, 1, 1, 0, vals.clone()),
        Msg::new(0, 7, 6, 0, vals.clone()),
        Msg::new(0, 19, 11, 0, vals),
    ]);
    let mut kit = plugin()
        .picked_file("more.grb2", bytes)
        .start()
        .expect("the plugin starts");
    let r = line(kit.job(1, "open-file", &[])).unwrap();
    assert!(r.starts_with("Opened: wind"), "{r}");
    let said = said(&kit);
    assert!(
        said.contains(&"Not shown: air temperature, humidity, storm energy, other (1)".to_string()),
        "{said:?}"
    );
    assert!(said.iter().all(|t| !t.contains("discipline")), "{said:?}");
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
    assert!(warnings(&kit).is_empty(), "{:?}", warnings(&kit));
}
