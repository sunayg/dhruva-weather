// SPDX-License-Identifier: GPL-3.0-or-later

//! Download size estimates.

use crate::catalogue::{Catalogue, Group, Model, Server};
use crate::plan::{ParamSet, Request, forecast_hours};

/// Calibration point (research note W1): a 10° × 10° box at 0.25° (41 × 41 points)
/// gave 2.6 KB per field and step.
const CAL_BYTES: f64 = 2600.0;
const CAL_POINTS: f64 = 41.0 * 41.0;
/// Bosun (ECMWF, CCSDS-packed) calibration. A real 10° × 10° request, 5 days, 3-hourly
/// (41 steps × 12 messages) was 580 KB; the small test file (8 × 8 points, 3 steps,
/// 36 messages) was 8,518 bytes, so each message also has a fixed cost of about 200
/// bytes (headers) and then about 0.58 bytes per grid point.
const BOSUN_MESSAGE_BYTES: f64 = 200.0;
const BOSUN_POINT_BYTES: f64 = 0.58;
/// Margin on the total shown to the user.
pub(crate) const MARGIN: f64 = 1.25;

/// Grid points in a box of `width` × `height` degrees at `res` degrees.
pub(crate) fn grid_points(width: f64, height: f64, res: f64) -> f64 {
    ((width / res).ceil() + 1.0) * ((height / res).ceil() + 1.0)
}

/// Fields per step: from the parameters for NOMADS, from the catalogue otherwise.
pub(crate) fn fields_per_step(model: &Model, params: &ParamSet) -> u32 {
    match model.server {
        Server::Nomads => {
            2 + u32::from(params.gust)
                + u32::from(params.pressure)
                + u32::from(params.rain)
                + if params.waves { 3 } else { 0 }
        }
        Server::Bosun => model.fields,
    }
}

/// Bytes without the margin.
pub(crate) fn raw_bytes(server: Server, points: f64, fields: u32, steps: usize) -> f64 {
    let messages = f64::from(fields) * steps as f64;
    match server {
        Server::Nomads => points * messages * (CAL_BYTES / CAL_POINTS),
        Server::Bosun => messages * (BOSUN_MESSAGE_BYTES + points * BOSUN_POINT_BYTES),
    }
}

/// The number of steps in a request, also for a request `plan` would refuse.
pub(crate) fn step_count(model: &Model, hours: u32, step_h: u32) -> usize {
    match forecast_hours(model, hours, step_h) {
        Ok(h) => h.len(),
        // Refused by `plan`: count with the hours cut to the model's longest forecast,
        // so no input makes this slow or overflow.
        Err(_) => (hours.min(model.max_hours) / step_h.max(1)) as usize + 1,
    }
}

/// The size of a download's fields once decoded: 4 bytes for each value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Decoded {
    /// All fields together.
    pub total: u64,
    /// The biggest one field: the wind, or the current.
    pub largest_field: u64,
}

/// Values a community server's wind model gives for each point and step, of
/// those the plugin shows: wind (2), gust, pressure, rain, wave height,
/// direction and period. Measured for ecmwf0p25; others are taken to send
/// as much. A currents model has the two of the current.
const COMMUNITY_VALUES: u64 = 8;

/// What the field store will hold of `req`, erring high. Zero for a model not
/// in the catalogue.
pub fn decoded_size(req: &Request, cat: &Catalogue) -> Decoded {
    let Some(model) = cat.get(&req.model) else {
        return Decoded::default();
    };
    let area = req.area.with_margin(model.resolution_deg);
    let (width, height) = (area.width_deg(), area.height_deg());
    let mut points = grid_points(width, height, model.resolution_deg);
    // Across 180° it is two parts, which both have the column there.
    if area.crosses_180() {
        points += grid_points(0.0, height, model.resolution_deg);
    }
    let p = &req.params;
    let (values, step_h) = match (model.server, model.group) {
        (Server::Nomads, _) => (
            2 + u64::from(p.gust)
                + u64::from(p.pressure)
                + u64::from(p.rain)
                + if p.waves { 3 } else { 0 },
            req.step_h,
        ),
        // A community server sends all its steps, whatever is asked for.
        (Server::Bosun, group) => (
            if group == Group::Currents {
                2
            } else {
                COMMUNITY_VALUES
            },
            model.steps_h.iter().copied().min().unwrap_or(req.step_h),
        ),
    };
    let steps = step_count(model, req.hours, step_h) as f64;
    // A float to whole number cast stops at the ends: nothing overflows.
    let one = (4.0 * points * steps) as u64;
    Decoded {
        total: one.saturating_mul(values),
        largest_field: one.saturating_mul(2),
    }
}

/// The download size shown before the user taps Download: grid points × fields ×
/// steps × bytes per point, plus 25 %. Returns 0 for a model not in the catalogue.
/// It is rough for community-server models, which send the model's whole set.
pub fn estimate_bytes(req: &Request, cat: &Catalogue) -> u64 {
    let Some(model) = cat.get(&req.model) else {
        return 0;
    };
    // What is asked for, not only what was drawn.
    let area = req.area.with_margin(model.resolution_deg);
    let points = grid_points(area.width_deg(), area.height_deg(), model.resolution_deg);
    let fields = fields_per_step(model, &req.params);
    let steps = step_count(model, req.hours, req.step_h);
    let bytes = raw_bytes(model.server, points, fields, steps) * MARGIN;
    if bytes.is_finite() && bytes > 0.0 {
        bytes.ceil() as u64
    } else {
        0
    }
}
