// SPDX-License-Identifier: GPL-3.0-or-later
//! What the plugin offers the engine: jobs, the settings page, the panel and
//! the events it wants.

use crate::settings;
use dhruva_plugin_sdk::prelude::*;

/// The one panel.
pub const PANEL: &str = "weather";
/// Download a forecast (network).
pub const JOB_DOWNLOAD: &str = "download";
/// Open a GRIB file the user picks (reads it).
pub const JOB_OPEN_FILE: &str = "open-file";
/// Delete a stored forecast (works on the plugin's own data).
pub const JOB_DELETE_DATASET: &str = "delete-dataset";

/// Text of the placeholder panel, until the real one (task C1b).
pub const PANEL_PLACEHOLDER: &str = "Weather panel coming soon.";

fn job(name: &str, title: &str, effect: EffectClass) -> CommandInfo {
    CommandInfo {
        name: name.to_string(),
        title: title.to_string(),
        effect,
        is_job: true,
        takes_position: false,
    }
}

/// The answer to `init`.
pub fn offers() -> Offers {
    Offers {
        layers: Vec::new(),
        panels: vec![PanelInfo {
            id: PANEL.to_string(),
            title: "Weather".to_string(),
        }],
        commands: vec![
            job(JOB_DOWNLOAD, "Download a forecast", EffectClass::Network),
            job(JOB_OPEN_FILE, "Open a GRIB file", EffectClass::Reads),
            job(
                JOB_DELETE_DATASET,
                "Delete a forecast",
                EffectClass::Computes,
            ),
        ],
        settings_schema: Some(settings::SCHEMA.to_string()),
        // Told when another plugin or the user drops or replaces a field.
        wants: vec![EventKind::FieldsChanged],
    }
}

/// The panel until task C1b: one line of text.
pub fn placeholder_panel() -> UiTree {
    Node::new(
        "root",
        UiKind::Text(UiText {
            text: PANEL_PLACEHOLDER.to_string(),
            style: TextStyle::Body,
        }),
        vec![],
    )
    .flatten()
}
