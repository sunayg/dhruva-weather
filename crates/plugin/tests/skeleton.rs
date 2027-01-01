// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin skeleton under the Dhruva test kit. Needs the wasm:
//! `scripts/build-plugin.sh` first (CI does this before `cargo test`).

use dhruva_plugin_testkit::protocol::{EffectClass, EventKind, UiKind};
use dhruva_plugin_testkit::{CallError, Kit, KitBuilder, Permission};
use std::path::PathBuf;

const ALL: &[Permission] = &[
    Permission::Network,
    Permission::Files,
    Permission::RoutesRead,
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
}

fn manifest() -> toml::Table {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../plugin.toml");
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("cannot read plugin.toml: {e}"))
        .parse()
        .expect("plugin.toml is valid TOML")
}

#[test]
fn manifest_has_no_position_permission() {
    let m = manifest();
    assert_eq!(m["id"].as_str(), Some("org.dhruva.weather"));
    assert_eq!(m["name"].as_str(), Some("Weather"));
    assert_eq!(m["version"].as_str(), Some("0.2.0"));
    assert_eq!(m["api"].as_str(), Some("0.2.0"));
    assert_eq!(m["licence"].as_str(), Some("GPL-3.0-or-later"));
    assert_eq!(
        m["source"].as_str(),
        Some("https://github.com/sunayg/dhruva-weather")
    );
    assert_eq!(m["icon"].as_str(), Some("wind"));
    assert_eq!(m["memory_mib"].as_integer(), Some(256));
    assert_eq!(m["storage_mib"].as_integer(), Some(256));
    let perms = m["permissions"].as_table().expect("a [permissions] table");
    assert!(
        !perms.contains_key("position"),
        "weather never asks for position"
    );
    let mut names: Vec<_> = perms.keys().map(String::as_str).collect();
    names.sort();
    assert_eq!(names, ["files", "network", "routes_read"]);
    // What for, after the app has said what it may do.
    let why = |name: &str| perms[name].as_str();
    assert_eq!(why("network"), Some("Download forecasts"));
    assert_eq!(why("files"), Some("GRIB files"));
    assert_eq!(why("routes_read"), Some("For the area along your route"));
}

#[test]
fn manifest_hosts_are_bosun_and_nomads() {
    let m = manifest();
    let hosts: Vec<_> = m["network"]["hosts"]
        .as_array()
        .expect("[network] hosts")
        .iter()
        .map(|h| h.as_str().unwrap())
        .collect();
    assert_eq!(hosts, ["grib.bosun.io", "nomads.ncep.noaa.gov"]);
}

#[test]
fn offers_jobs_and_settings() {
    let mut kit = plugin()
        .permissions(ALL)
        .start()
        .expect("the plugin starts");
    let offers = kit.offers().clone();

    let job = |name: &str| {
        offers
            .commands
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no command {name}"))
    };
    assert_eq!(job("download").effect, EffectClass::Network);
    assert_eq!(job("open-file").effect, EffectClass::Reads);
    assert_eq!(job("delete-dataset").effect, EffectClass::Computes);
    for name in ["download", "open-file", "delete-dataset"] {
        assert!(job(name).is_job, "{name} is a job");
        assert!(!job(name).takes_position, "{name} takes no position");
        assert!(!job(name).title.is_empty());
    }
    assert_eq!(offers.commands.len(), 3);

    let ids: Vec<_> = offers.panels.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["main", "get", "what", "here"]);
    assert_eq!(offers.panels[0].title, "Weather");
    // Only the main panel is in the menu.
    let menu: Vec<_> = offers.panels.iter().map(|p| p.menu).collect();
    assert_eq!(menu, [true, false, false, false]);
    assert!(offers.layers.is_empty());
    assert_eq!(
        offers.wants,
        [
            EventKind::FieldsChanged,
            EventKind::ChartTime,
            EventKind::ForecastAsked
        ]
    );

    let schema: serde_json::Value = serde_json::from_str(
        offers
            .settings_schema
            .as_deref()
            .expect("a settings schema"),
    )
    .expect("the schema is JSON");
    let props = &schema["properties"];
    assert_eq!(props.as_object().unwrap().len(), 2);
    let ask = &props["ask_above_mb"];
    assert_eq!(ask["type"], "number");
    assert_eq!(ask["default"], 10);
    assert_eq!(ask["minimum"], 1);
    let keep = &props["keep_mb"];
    assert_eq!(keep["type"], "number");
    assert_eq!(keep["default"], 200);
    assert_eq!(keep["minimum"], 20);
    for p in [ask, keep] {
        assert!(p["title"].as_str().is_some_and(|t| !t.is_empty()));
        assert!(p["description"].as_str().is_some_and(|t| !t.is_empty()));
    }

    // The panel is the real one (its tests are in `panel.rs`).
    let panel = kit.panel("main").expect("a panel");
    assert_eq!(panel.id, "root");
    assert!(matches!(panel.kind, UiKind::Column));
    assert_eq!(panel.children.len(), 1);

    // A download with no arguments is a plain error, never a crash.
    match kit.job(1, "download", &[]) {
        Err(CallError::Failed(t)) => assert!(t.contains("Model needed"), "download: {t}"),
        other => panic!("download: want a plain error, got {other:?}"),
    }
    // Field events are accepted and ignored for now.
    kit.field_dropped("x").expect("field-dropped is accepted");
    kit.field_replaced("x").expect("field-replaced is accepted");
    assert!(kit.problems().is_empty(), "{:?}", kit.problems());
}

#[test]
fn wasm_exports_dhruva_plugin_0_1_0() {
    let out = std::process::Command::new("wasm-tools")
        .args(["component", "wit"])
        .arg(wasm_path())
        .output()
        .expect("wasm-tools is installed (cargo install wasm-tools)");
    assert!(
        out.status.success(),
        "wasm-tools failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let wit = String::from_utf8(out.stdout).expect("WIT is text");
    let has = |line: &str| wit.lines().any(|l| l.trim() == line);
    assert!(has("export dhruva:plugin/guest@0.2.0;"), "{wit}");
    assert!(has("export dhruva:plugin/time-guest@0.2.0;"), "{wit}");
    assert!(has("export dhruva:plugin/forecast-guest@0.2.0;"), "{wit}");
    assert!(has("import dhruva:plugin/types@0.2.0;"), "{wit}");
    assert!(has("import dhruva:plugin/ui@0.2.0;"), "{wit}");
    // Nothing from another version of the package.
    for l in wit.lines().map(str::trim) {
        if l.starts_with("import dhruva:") || l.starts_with("export dhruva:") {
            assert!(l.ends_with("@0.2.0;"), "unexpected version: {l}");
        }
    }
}
