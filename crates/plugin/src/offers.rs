// SPDX-License-Identifier: GPL-3.0-or-later
//! What the plugin offers the engine: jobs, the settings page, the panel and
//! the events it wants.

use crate::chart;
use crate::settings;
use dhruva_plugin_sdk::prelude::*;

/// A delete job with no forecast named.
pub const FORECAST_NEEDED: &str = "Forecast needed";
/// The panel in the menu.
pub const PANEL: &str = "main";
/// Download a forecast (network).
pub const JOB_DOWNLOAD: &str = "download";
/// Open a GRIB file the user picks (reads it).
pub const JOB_OPEN_FILE: &str = "open-file";
/// Delete a stored forecast (works on the plugin's own data).
pub const JOB_DELETE_DATASET: &str = "delete-dataset";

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
        panels: [
            (PANEL, "Weather", true),
            (chart::GET, "Get forecast", false),
            (chart::WHAT, "What to show", false),
            (chart::HERE, "Get forecast", false),
        ]
        .into_iter()
        .map(|(id, title, menu)| PanelInfo {
            id: id.to_string(),
            title: title.to_string(),
            menu,
        })
        .collect(),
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
        // Told when another plugin or the user drops or replaces a field, and
        // asked when another plugin wants a forecast.
        wants: vec![
            EventKind::FieldsChanged,
            EventKind::ChartTime,
            EventKind::ForecastAsked,
        ],
    }
}
