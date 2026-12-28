// SPDX-License-Identifier: GPL-3.0-or-later
//! The settings page and the values read from it.

use serde::Deserialize;

/// Download size above which the plugin asks once more, in MB.
pub const ASK_ABOVE_MB_DEFAULT: f64 = 10.0;
/// How much forecast data to keep before the oldest goes, in MB.
pub const KEEP_MB_DEFAULT: f64 = 200.0;
const ASK_ABOVE_MB_MIN: f64 = 1.0;
const KEEP_MB_MIN: f64 = 20.0;
/// The most the plugin's own storage allows (manifest `storage_mib`).
const KEEP_MB_MAX: f64 = 256.0;

/// The settings page, as the JSON Schema subset of the plugin API. No
/// `x-unit`: "MB" is not one of the units the engine knows, so the unit is
/// in the title.
pub const SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "ask_above_mb": {
      "type": "number",
      "title": "Ask before a download bigger than (MB)",
      "description": "Weather shows the size of every download first. Above this size it asks once more before it starts.",
      "default": 10,
      "minimum": 1
    },
    "keep_mb": {
      "type": "number",
      "title": "Keep up to (MB)",
      "description": "How much forecast data to keep on the device. When it is full, the oldest forecast goes first.",
      "default": 200,
      "minimum": 20,
      "maximum": 256
    }
  }
}"#;

/// The values of the settings page.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub ask_above_mb: f64,
    pub keep_mb: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            ask_above_mb: ASK_ABOVE_MB_DEFAULT,
            keep_mb: KEEP_MB_DEFAULT,
        }
    }
}

impl Settings {
    /// Settings from the host's JSON. A missing or bad value falls back to
    /// its default, and each number is held inside the range of the schema.
    pub fn parse(json: &str) -> Settings {
        // One bad field must not throw away the other: read them one by one.
        let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
        let num = |name: &str, default: f64| {
            v.get(name)
                .and_then(serde_json::Value::as_f64)
                .filter(|n| n.is_finite())
                .unwrap_or(default)
        };
        Settings {
            ask_above_mb: num("ask_above_mb", ASK_ABOVE_MB_DEFAULT).max(ASK_ABOVE_MB_MIN),
            keep_mb: num("keep_mb", KEEP_MB_DEFAULT).clamp(KEEP_MB_MIN, KEEP_MB_MAX),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_or_bad_json_gives_the_defaults() {
        for json in ["", "{}", "null", "[1]", "not json"] {
            assert_eq!(Settings::parse(json), Settings::default(), "{json:?}");
        }
    }

    #[test]
    fn values_are_read_and_held_in_range() {
        let s = Settings::parse(r#"{"ask_above_mb": 25.5, "keep_mb": 100}"#);
        assert_eq!((s.ask_above_mb, s.keep_mb), (25.5, 100.0));
        let s = Settings::parse(r#"{"ask_above_mb": 0, "keep_mb": 5}"#);
        assert_eq!((s.ask_above_mb, s.keep_mb), (1.0, 20.0));
        let s = Settings::parse(r#"{"keep_mb": 100000}"#);
        assert_eq!(s.keep_mb, 256.0);
    }

    #[test]
    fn one_bad_value_keeps_the_other() {
        let s = Settings::parse(r#"{"ask_above_mb": "lots", "keep_mb": 50}"#);
        assert_eq!((s.ask_above_mb, s.keep_mb), (10.0, 50.0));
    }

    #[test]
    fn the_schema_defaults_match_the_constants() {
        let v: serde_json::Value = serde_json::from_str(SCHEMA).unwrap();
        let p = &v["properties"];
        assert_eq!(p["ask_above_mb"]["default"], ASK_ABOVE_MB_DEFAULT);
        assert_eq!(p["keep_mb"]["default"], KEEP_MB_DEFAULT);
        assert_eq!(p["ask_above_mb"]["minimum"], ASK_ABOVE_MB_MIN);
        assert_eq!(p["keep_mb"]["minimum"], KEEP_MB_MIN);
        assert_eq!(p["keep_mb"]["maximum"], KEEP_MB_MAX);
    }
}
