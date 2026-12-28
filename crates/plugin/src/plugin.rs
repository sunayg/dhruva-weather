// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin: glue between the host API and the rest of the crate.

use crate::offers::{self, PANEL};
use dhruva_plugin_sdk::prelude::*;

const NOT_BUILT: &str = "Weather cannot do this yet: it is not built yet.";

fn warn(text: String) {
    log::log(&LogLine {
        level: LogLevel::Warn,
        text,
    });
}

struct Weather;

impl Guest for Weather {
    fn init(_ctx: InitContext) -> Result<Offers, String> {
        // Best effort: a refusal is only logged.
        if let Err(e) = ui::set_panel(PANEL, &offers::placeholder_panel()) {
            warn(format!("Cannot set the panel: {e:?}"));
        }
        Ok(offers::offers())
    }

    fn on_event(_e: Event) {}

    fn on_ui(_panel: String, _node: String, _action: UiAction) {}

    fn run_command(name: String, _args: Vec<Arg>) -> Result<Value, String> {
        Err(format!("unknown command {name}"))
    }

    fn run_job(_job: u64, name: String, _args: Vec<Arg>) -> Result<Value, String> {
        match name.as_str() {
            offers::JOB_DOWNLOAD | offers::JOB_OPEN_FILE | offers::JOB_DELETE_DATASET => {
                Err(NOT_BUILT.to_string())
            }
            other => Err(format!("unknown job {other}")),
        }
    }
}

impl TimeGuest for Weather {
    // Field events arrive here. Nothing to do until the field list exists.
    fn on_time_event(_e: TimeEvent) {}
}

dhruva_plugin_sdk::export_plugin_with_time!(Weather);
