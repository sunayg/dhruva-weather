// SPDX-License-Identifier: GPL-3.0-or-later

//! Turning a request into the downloads that fetch it.

use std::fmt;

use crate::catalogue::{Catalogue, Model, Server};
use crate::size::{fields_per_step, grid_points, raw_bytes};

/// A box on the chart in degrees. `west > east` means it crosses 180°.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub south: f64,
    pub north: f64,
    pub west: f64,
    pub east: f64,
}

impl Area {
    /// True when the area crosses the 180° meridian.
    pub fn crosses_180(&self) -> bool {
        self.west > self.east
    }

    /// East–west width in degrees, across 180° when needed.
    pub fn width_deg(&self) -> f64 {
        if self.crosses_180() {
            self.east - self.west + 360.0
        } else {
            self.east - self.west
        }
    }

    pub fn height_deg(&self) -> f64 {
        self.north - self.south
    }

    pub fn sq_deg(&self) -> f64 {
        self.width_deg() * self.height_deg()
    }

    /// The box to ask a server for: this one with a little over one grid
    /// square of `res` degrees more on every side.
    ///
    /// Servers send the grid points inside the box. An area smaller than a
    /// grid square has one or none: grib.bosun.io then sends one point, which
    /// cannot be drawn, and NOAA one point or the whole world. With the
    /// margin there are always two rows and two columns, wherever the grid
    /// starts, and the forecast reaches the edges of the area.
    ///
    /// The margin stops at the poles and at 180°, so an area that does not
    /// cross 180° never starts to.
    pub(crate) fn with_margin(&self, res: f64) -> Area {
        // 5% over, for the rounding in the URL and in the catalogue.
        let m = res * 1.05;
        let mut a = *self;
        a.south = (a.south - m).max(-90.0);
        a.north = (a.north + m).min(90.0);
        if a.crosses_180() {
            // Nearly all the way round: the sides must not pass each other.
            if a.width_deg() + 2.0 * m < 360.0 {
                a.west -= m;
                a.east += m;
            }
        } else {
            a.west = (a.west - m).max(-180.0);
            a.east = (a.east + m).min(180.0);
        }
        a
    }

    fn validate(&self) -> Result<(), PlanError> {
        let ok_lat = |v: f64| (-90.0..=90.0).contains(&v);
        let ok_lon = |v: f64| (-180.0..=180.0).contains(&v);
        if !(ok_lat(self.south) && ok_lat(self.north) && ok_lon(self.west) && ok_lon(self.east)) {
            return Err(PlanError::BadArea("coordinates out of range".into()));
        }
        if self.north <= self.south {
            return Err(PlanError::BadArea("north must be above south".into()));
        }
        // West 180 and east -180 is as wide as nothing, not the whole world.
        if self.east == self.west || self.width_deg() <= 0.0 {
            return Err(PlanError::BadArea("the area has no width".into()));
        }
        Ok(())
    }
}

/// What to get. Wind is always included. Only NOMADS honours the flags: a
/// community server sends the model's whole set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParamSet {
    pub gust: bool,
    pub pressure: bool,
    pub waves: bool,
    pub rain: bool,
}

impl Default for ParamSet {
    /// Everything on, as the panel starts.
    fn default() -> Self {
        ParamSet {
            gust: true,
            pressure: true,
            waves: true,
            rain: true,
        }
    }
}

/// A forecast the user asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// Catalogue id.
    pub model: String,
    pub area: Area,
    /// Forecast length in hours.
    pub hours: u32,
    pub step_h: u32,
    pub params: ParamSet,
}

/// A model run: its start time and, from `/models`, the longest forecast it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunInfo {
    /// Start of the run, UTC milliseconds.
    pub run_ms: i64,
    pub max_hours: Option<u32>,
}

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

impl RunInfo {
    /// `YYYYMMDD` of the run, UTC.
    pub fn date_ymd(&self) -> String {
        let (y, m, d) = civil_from_days(self.run_ms.div_euclid(DAY_MS));
        format!("{y:04}{m:02}{d:02}")
    }

    /// Hour of the run, UTC, 0–23.
    pub fn hour(&self) -> u32 {
        (self.run_ms.rem_euclid(DAY_MS) / HOUR_MS) as u32
    }

    /// A run from `YYYYMMDDHH` (UTC), as the dataset names and `/models` write it.
    /// `None` for anything else, or a date that is not on the calendar.
    pub fn from_ymdh(text: &str) -> Option<RunInfo> {
        let t = text.trim();
        if t.len() != 10 || !t.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let y: i64 = t[0..4].parse().ok()?;
        let (m, d, h): (u32, u32, i64) = (
            t[4..6].parse().ok()?,
            t[6..8].parse().ok()?,
            t[8..10].parse().ok()?,
        );
        if !(1..=12).contains(&m) || h > 23 {
            return None;
        }
        let days = civil_days(y, m, d);
        // A day that does not exist (31 February) does not come back the same.
        if civil_from_days(days) != (y, m, d) {
            return None;
        }
        Some(RunInfo {
            run_ms: (days * 86_400 + h * 3600) * 1000,
            max_hours: None,
        })
    }
}

/// Days since 1970-01-01 to (year, month, day). Hinnant's algorithm.
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// The newest NOMADS cycle (00, 06, 12 or 18 UTC) at or before `now_ms`, then the one
/// before it. A new cycle appears on the server a few hours late, so try the first and
/// fall back to the second.
pub fn nomads_cycle(now_ms: i64) -> [RunInfo; 2] {
    let newest = now_ms.div_euclid(6 * HOUR_MS) * 6 * HOUR_MS;
    [
        RunInfo {
            run_ms: newest,
            max_hours: None,
        },
        RunInfo {
            run_ms: newest - 6 * HOUR_MS,
            max_hours: None,
        },
    ]
}

/// One file to download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetch {
    pub url: String,
    /// A plain file name for the plugin's folder.
    pub file: String,
    /// About how many bytes the reply will have.
    pub expect_bytes: u64,
}

/// Why a request cannot be planned. Nothing has been requested yet.
#[derive(Clone, Debug, PartialEq)]
pub enum PlanError {
    UnknownModel(String),
    BadArea(String),
    BadStep(u32),
    /// The forecast length is zero or over what the model has.
    TooLong {
        hours: u32,
        max_hours: u32,
    },
    /// The area is over the server's limit for this length.
    AreaTooLarge {
        sq_deg: f64,
        limit_sq_deg: f64,
    },
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::UnknownModel(m) => write!(f, "unknown model {m}"),
            PlanError::BadArea(why) => write!(f, "bad area: {why}"),
            PlanError::BadStep(s) => write!(f, "this model has no {s} h step"),
            PlanError::TooLong { hours, max_hours } => {
                write!(
                    f,
                    "{hours} h is not available; this model goes to {max_hours} h"
                )
            }
            PlanError::AreaTooLarge {
                sq_deg,
                limit_sq_deg,
            } => write!(
                f,
                "the area is {sq_deg:.0} square degrees; the limit is {limit_sq_deg:.0} for forecasts of 72 h or more"
            ),
        }
    }
}

impl std::error::Error for PlanError {}

/// Forecast hours 0, step, 2·step… up to `hours`. NOAA's GFS is hourly only to 120 h,
/// then 3-hourly, so a 1 h step switches to 3 h after 120.
pub(crate) fn forecast_hours(
    model: &Model,
    hours: u32,
    step_h: u32,
) -> Result<Vec<u32>, PlanError> {
    if !model.steps_h.contains(&step_h) {
        return Err(PlanError::BadStep(step_h));
    }
    if hours > model.max_hours {
        return Err(PlanError::TooLong {
            hours,
            max_hours: model.max_hours,
        });
    }
    let mut out = Vec::new();
    let mut h = 0u32;
    while h <= hours {
        out.push(h);
        let inc = if model.server == Server::Nomads && h >= 120 && step_h < 3 {
            3
        } else {
            step_h
        };
        // `hours` is at most the model's maximum, so this cannot overflow in practice.
        h = match h.checked_add(inc) {
            Some(n) if inc > 0 => n,
            _ => break,
        };
    }
    Ok(out)
}

fn num(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() {
        "0".into()
    } else {
        s.into()
    }
}

/// Splits a request into the downloads that fetch it.
///
/// NOMADS: one `Fetch` per forecast step (and per wave file when waves are asked for;
/// two per step when the area crosses 180°). A community server: one `Fetch`, or area
/// tiles when `expect_bytes / link_bps` is over 300 s (`link_bps` is bits per second).
/// Everything that can be refused is refused here, before any request.
/// The servers are asked for a little more than the area ([`Area::with_margin`]).
pub fn plan(
    req: &Request,
    cat: &Catalogue,
    run: RunInfo,
    link_bps: Option<f64>,
) -> Result<Vec<Fetch>, PlanError> {
    let model = cat
        .get(&req.model)
        .ok_or_else(|| PlanError::UnknownModel(req.model.clone()))?;
    req.area.validate()?;
    let max_hours = run
        .max_hours
        .map_or(model.max_hours, |m| m.min(model.max_hours));
    // Before the step list is built: `hours` can be anything.
    if !model.steps_h.contains(&req.step_h) {
        return Err(PlanError::BadStep(req.step_h));
    }
    if req.hours == 0 || req.hours > max_hours {
        return Err(PlanError::TooLong {
            hours: req.hours,
            max_hours,
        });
    }
    let steps = forecast_hours(model, req.hours, req.step_h)?;
    let req = &Request {
        area: req.area.with_margin(model.resolution_deg),
        ..req.clone()
    };
    if req.hours >= 72
        && let Some(limit) = model.area_limits.max_sq_deg_72h
        && req.area.sq_deg() > limit
    {
        return Err(PlanError::AreaTooLarge {
            sq_deg: req.area.sq_deg(),
            limit_sq_deg: limit,
        });
    }
    if let Some(limit) = model.area_limits.max_sq_deg_hours
        && req.area.sq_deg() * f64::from(req.hours + 1) > limit
    {
        return Err(PlanError::AreaTooLarge {
            sq_deg: req.area.sq_deg(),
            limit_sq_deg: limit / f64::from(req.hours + 1),
        });
    }
    match model.server {
        Server::Nomads => Ok(plan_nomads(req, model, run, &steps)),
        Server::Bosun => Ok(plan_bosun(req, model, run, steps.len(), link_bps)),
    }
}

fn plan_nomads(req: &Request, model: &Model, run: RunInfo, steps: &[u32]) -> Vec<Fetch> {
    let a = &req.area;
    // (suffix, west, east) pieces; GFS longitudes are cut on each side of 180°.
    let pieces: Vec<(&str, f64, f64)> = if a.crosses_180() {
        vec![("_w", a.west, 180.0), ("_e", -180.0, a.east)]
    } else {
        vec![("", a.west, a.east)]
    };
    let date = run.date_ymd();
    let hh = format!("{:02}", run.hour());
    let atmos_fields = fields_per_step(
        model,
        &ParamSet {
            waves: false,
            ..req.params
        },
    );
    let mut atmos_vars = String::from("&var_UGRD=on&var_VGRD=on&lev_10_m_above_ground=on");
    if req.params.gust {
        atmos_vars.push_str("&var_GUST=on");
    }
    if req.params.pressure {
        atmos_vars.push_str("&var_PRMSL=on&lev_mean_sea_level=on");
    }
    if req.params.rain {
        atmos_vars.push_str("&var_APCP=on");
    }
    // The surface level serves both gust and rain: ask for it once.
    if req.params.gust || req.params.rain {
        atmos_vars.push_str("&lev_surface=on");
    }
    let mut out = Vec::new();
    for &h in steps {
        for (suffix, west, east) in &pieces {
            let region = format!(
                "&subregion=&leftlon={}&rightlon={}&toplat={}&bottomlat={}",
                num(*west),
                num(*east),
                num(a.north),
                num(a.south)
            );
            let points = grid_points(east - west, a.height_deg(), model.resolution_deg);
            let atmos_file = format!("gfs.t{hh}z.pgrb2.0p25.f{h:03}");
            out.push(Fetch {
                url: format!(
                    "https://nomads.ncep.noaa.gov/cgi-bin/filter_gfs_0p25.pl?dir=%2Fgfs.{date}%2F{hh}%2Fatmos&file={atmos_file}{atmos_vars}{region}"
                ),
                file: format!("gfs_{date}_{hh}z_f{h:03}{suffix}.grib2"),
                expect_bytes: raw_bytes(model.server, points, atmos_fields, 1).ceil() as u64,
            });
            if req.params.waves {
                let wave_file = format!("gfswave.t{hh}z.global.0p25.f{h:03}.grib2");
                out.push(Fetch {
                    url: format!(
                        "https://nomads.ncep.noaa.gov/cgi-bin/filter_gfswave.pl?dir=%2Fgfs.{date}%2F{hh}%2Fwave%2Fgridded&file={wave_file}&var_HTSGW=on&var_PERPW=on&var_DIRPW=on{region}"
                    ),
                    file: format!("gfswave_{date}_{hh}z_f{h:03}{suffix}.grib2"),
                    expect_bytes: raw_bytes(model.server, points, 3, 1).ceil() as u64,
                });
            }
        }
    }
    out
}

/// The longest a single download should take on the user's link before it is split.
const TILE_SECONDS: f64 = 300.0;
/// Never more tiles than this.
const MAX_TILES: usize = 100;

fn plan_bosun(
    req: &Request,
    model: &Model,
    run: RunInfo,
    steps: usize,
    link_bps: Option<f64>,
) -> Vec<Fetch> {
    let a = &req.area;
    let (w, h) = (a.width_deg(), a.height_deg());
    let total = raw_bytes(
        model.server,
        grid_points(w, h, model.resolution_deg),
        model.fields,
        steps,
    );
    let tiles = match link_bps {
        Some(bps) if bps > 0.0 && bps.is_finite() => {
            let secs = total * 8.0 / bps;
            ((secs / TILE_SECONDS).ceil() as usize).clamp(1, MAX_TILES)
        }
        _ => 1,
    };
    let stamp = format!("{}_{:02}z", run.date_ymd(), run.hour());
    let url = |south: f64, north: f64, west: f64, east: f64| {
        format!(
            "https://grib.bosun.io/grib?model={}&latmin={}&latmax={}&lonmin={}&lonmax={}&length={}&encoding=ccsds",
            model.id,
            num(south),
            num(north),
            num(west),
            num(east),
            req.hours
        )
    };
    if tiles == 1 {
        return vec![Fetch {
            url: url(a.south, a.north, a.west, a.east),
            file: format!("{}_{stamp}.grib2", model.id),
            expect_bytes: total.ceil() as u64,
        }];
    }
    // A grid of rows × cols tiles, at least `tiles` of them, in unwrapped longitude.
    let rows = ((tiles as f64 * h / w).sqrt().round() as usize).clamp(1, tiles);
    let cols = tiles.div_ceil(rows);
    let wrap_start = |v: f64| if v >= 180.0 { v - 360.0 } else { v };
    let wrap_end = |v: f64| if v > 180.0 { v - 360.0 } else { v };
    let mut out = Vec::new();
    for r in 0..rows {
        let s = a.south + h * r as f64 / rows as f64;
        let n = if r + 1 == rows {
            a.north
        } else {
            a.south + h * (r + 1) as f64 / rows as f64
        };
        for c in 0..cols {
            let u0 = a.west + w * c as f64 / cols as f64;
            let u1 = if c + 1 == cols {
                a.west + w
            } else {
                a.west + w * (c + 1) as f64 / cols as f64
            };
            let tile_pts = grid_points(u1 - u0, n - s, model.resolution_deg);
            out.push(Fetch {
                url: url(s, n, wrap_start(u0), wrap_end(u1)),
                file: format!("{}_{stamp}_t{:02}.grib2", model.id, r * cols + c + 1),
                expect_bytes: raw_bytes(model.server, tile_pts, model.fields, steps).ceil() as u64,
            });
        }
    }
    out
}

/// (year, month, day) to days since 1970-01-01. Hinnant's algorithm.
pub(crate) fn civil_days(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
