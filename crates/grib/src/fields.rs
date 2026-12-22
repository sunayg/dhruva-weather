// SPDX-License-Identifier: GPL-3.0-or-later

//! From messages to fields.
//!
//! [`read_file`] opens a file, reads every message, keeps the sailing set
//! (wind, gust, MSL pressure, waves, rain, current) and joins the messages of
//! one quantity, level and grid into one [`Field`] with all its steps.
//!
//! Fields come out in the plugin's fixed units: wind and current in m/s (u
//! east, v north), pressure in Pa, wave height in m, wave period in s, wave
//! direction in degrees true (where the waves come from) and rain in
//! kg m-2 s-1. Grids run south to north and west to east, with longitudes in
//! -180..180. `NaN` is "no data".
//!
//! # Rain
//!
//! Files hold rain as a total over a period. Each total gives a mean rate
//! over its period, in kg m-2 s-1, shown at the end of the period:
//!
//! * A total from the start of the run (NOAA 0-N h, ECMWF) is differenced
//!   against the one before it: `(acc[t] - acc[t-1]) / (t - (t-1))`. The
//!   first one is divided by its own length. A total of length zero (ECMWF
//!   at hour 0) is the starting point and gives no step.
//! * A total over its own window (NOAA 18-24 h) is divided by the window.
//! * Where several give a rate that ends at the same time (NOAA sends 0-24 h
//!   and 18-24 h), the one over the shortest period is used: it is counted
//!   once and has the finest time resolution.
//! * A rate is never below zero.
//! * A file with totals and also a rain rate message (`PRATE`) uses the
//!   totals only.

use std::collections::{BTreeMap, HashMap};

use crate::error::MsgError;
use crate::grib2::sections::{Grib2Meta, GridDef, Level};
use crate::params::{Quantity, quantity};
use crate::scan::RawMessage;
use crate::{decode_meta, gaussian_to_latlon, open, scan, unpack_message};

/// What a [`Field`] measures. The names match the plugin interface's
/// `field-quantity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FieldQuantity {
    /// 10 m wind, m/s. A vector field.
    Wind,
    /// Wind gust, m/s.
    Gust,
    /// Pressure at mean sea level, Pa.
    PressureMsl,
    /// Significant wave height, m.
    WaveHeight,
    /// Wave direction in degrees true, the direction the waves come from.
    WaveDirFrom,
    /// Wave period, s.
    WavePeriod,
    /// Rain rate, kg m-2 s-1.
    Rain,
    /// Surface current, m/s. A vector field.
    Current,
}

/// One quantity on one grid, with all its time steps.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub quantity: FieldQuantity,
    /// True for wind and current: each grid holds all u values, then all v.
    pub vector: bool,
    /// Height above the ground for wind and gust (10), else `None`.
    pub height_m: Option<f32>,
    pub lat_south: f64,
    pub lat_north: f64,
    /// West and east edges, in -180..180, of the first and last column.
    pub lon_west: f64,
    pub lon_east: f64,
    pub columns: u32,
    pub rows: u32,
    /// Valid time of each step in UTC milliseconds, increasing.
    pub valid_ms: Vec<i64>,
    /// One grid per step: `rows` rows from south to north, each `columns`
    /// values from west to east. A vector field's grid is u then v.
    pub grids: Vec<Vec<f32>>,
}

/// Everything `read_file` found.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FileResult {
    pub fields: Vec<Field>,
    /// Messages (and files) that could not be used, each with its reason.
    pub skipped: Vec<MsgError>,
    /// Parameters in the file outside the sailing set, by name, once each.
    pub not_shown: Vec<String>,
    /// The model, from the centre and process in the file, if known.
    pub model: Option<String>,
    /// The earliest reference time of the messages (the run), UTC ms; 0 if
    /// no message could be read.
    pub run_ms: i64,
}

/// Read a GRIB file (GRIB1 or GRIB2, optionally `.gz` or `.bz2`).
///
/// Never panics: a bad message goes in `skipped` and the others still load.
pub fn read_file(bytes: &[u8]) -> FileResult {
    let mut out = FileResult::default();
    let data = match open(bytes) {
        Ok(d) => d,
        Err(e) => {
            out.skipped
                .push(MsgError::new(0, format!("the file cannot be opened: {e}")));
            return out;
        }
    };

    let mut groups: Vec<(Key, Vec<Rec>)> = Vec::new();
    let mut at: HashMap<Key, usize> = HashMap::new();
    let mut run: Option<i64> = None;

    for item in scan(&data) {
        let m = match item {
            Ok(m) => m,
            Err(e) => {
                out.skipped.push(e);
                continue;
            }
        };
        let meta = match decode_meta(&m) {
            Ok(x) => x,
            Err(e) => {
                out.skipped.push(e);
                continue;
            }
        };
        run = Some(run.map_or(meta.ref_time_ms, |r| r.min(meta.ref_time_ms)));
        let origin = origin(&m);
        if out.model.is_none() {
            out.model = origin.and_then(|(c, p)| model_name(m.edition, c, p));
        }
        let centre = origin.map(|(c, _)| c);
        let class = match classify(&meta, centre) {
            Ok(c) => c,
            Err(name) => {
                if !out.not_shown.contains(&name) {
                    out.not_shown.push(name);
                }
                continue;
            }
        };
        match pieces(&m, &meta, class.scale) {
            Ok(list) => {
                for (geom, values) in list {
                    let key = Key {
                        quantity: class.quantity,
                        level: class.level_key,
                        geom,
                    };
                    let slot = *at.entry(key).or_insert_with(|| {
                        groups.push((key, Vec::new()));
                        groups.len() - 1
                    });
                    groups[slot].1.push(Rec {
                        index: m.index,
                        comp: class.comp,
                        rain: class.rain,
                        valid_ms: meta.product.forecast_end_ms,
                        ref_ms: meta.ref_time_ms,
                        interval: meta.product.interval,
                        values,
                    });
                }
            }
            Err(reason) => out.skipped.push(MsgError::new(m.index, reason)),
        }
    }
    out.run_ms = run.unwrap_or(0);

    // Currents at several depths: only the shallowest of a grid is shown.
    let mut shallowest: HashMap<Geom, i64> = HashMap::new();
    for (k, _) in &groups {
        if k.quantity == FieldQuantity::Current {
            let e = shallowest.entry(k.geom).or_insert(k.level.1);
            *e = (*e).min(k.level.1);
        }
    }
    for (key, recs) in groups {
        if key.quantity == FieldQuantity::Current && shallowest.get(&key.geom) != Some(&key.level.1)
        {
            let name = format!("Ocean current at {}", level_text(key.level));
            if !out.not_shown.contains(&name) {
                out.not_shown.push(name);
            }
            continue;
        }
        build_field(key, recs, &mut out);
    }
    out.skipped.sort_by_key(|e| e.index);
    out
}

// ---- classification ---------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
enum Comp {
    Scalar,
    U,
    V,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum RainKind {
    None,
    /// A total over a period, kg m-2.
    Total,
    /// A rate, kg m-2 s-1.
    Rate,
}

struct Class {
    quantity: FieldQuantity,
    comp: Comp,
    rain: RainKind,
    /// Factor to bring the file's values to the field's unit.
    scale: f32,
    /// Level kind and value in thousandths, for quantities where it counts.
    level_key: (u8, i64),
}

/// Level code table 4.5 types used here.
const SURFACE: u8 = 1;
const ISOBARIC: u8 = 100;
const ABOVE_GROUND: u8 = 103;
const BELOW_SEA: u8 = 160;

fn milli(v: f64) -> i64 {
    (v * 1000.0).round() as i64
}

fn level_text(l: (u8, i64)) -> String {
    let v = l.1 as f64 / 1000.0;
    match l.0 {
        ISOBARIC => format!("{} hPa", v / 100.0),
        ABOVE_GROUND => format!("{v} m above ground"),
        BELOW_SEA => format!("{v} m below sea level"),
        SURFACE => "the surface".to_string(),
        101 => "mean sea level".to_string(),
        k => format!("level type {k}"),
    }
}

fn level_pair(l: &Level) -> (u8, i64) {
    (l.kind, milli(l.value))
}

/// Say what a message is, or `Err(name)` for what is not shown.
fn classify(meta: &Grib2Meta, centre: Option<u16>) -> Result<Class, String> {
    let l = &meta.product.level;
    let lp = level_pair(l);
    let ten_m = l.kind == ABOVE_GROUND && (l.value - 10.0).abs() < 1e-6;
    let plain = |quantity, comp, rain| Class {
        quantity,
        comp,
        rain,
        scale: 1.0,
        level_key: (0, 0),
    };
    let wrong_level = |what: &str| Err(format!("{what} at {}", level_text(lp)));
    match quantity(meta) {
        Quantity::WindU | Quantity::WindV if !ten_m => wrong_level("Wind"),
        Quantity::WindU => Ok(plain(FieldQuantity::Wind, Comp::U, RainKind::None)),
        Quantity::WindV => Ok(plain(FieldQuantity::Wind, Comp::V, RainKind::None)),
        // NOAA writes the gust on the surface, ECMWF at 10 m.
        Quantity::Gust if ten_m || l.kind == SURFACE => {
            Ok(plain(FieldQuantity::Gust, Comp::Scalar, RainKind::None))
        }
        Quantity::Gust => wrong_level("Wind gust"),
        Quantity::PressureMsl => Ok(plain(
            FieldQuantity::PressureMsl,
            Comp::Scalar,
            RainKind::None,
        )),
        Quantity::WaveHeight => Ok(plain(
            FieldQuantity::WaveHeight,
            Comp::Scalar,
            RainKind::None,
        )),
        Quantity::WaveDirFrom => Ok(plain(
            FieldQuantity::WaveDirFrom,
            Comp::Scalar,
            RainKind::None,
        )),
        Quantity::WavePeriod => Ok(plain(
            FieldQuantity::WavePeriod,
            Comp::Scalar,
            RainKind::None,
        )),
        Quantity::RainRate => Ok(plain(FieldQuantity::Rain, Comp::Scalar, RainKind::Rate)),
        Quantity::RainAccum => Ok(plain(FieldQuantity::Rain, Comp::Scalar, RainKind::Total)),
        Quantity::CurrentU | Quantity::CurrentV => {
            let near = l.kind == SURFACE || (l.kind == BELOW_SEA && l.value <= 10.0);
            if !near {
                return wrong_level("Ocean current");
            }
            let comp = if quantity(meta) == Quantity::CurrentU {
                Comp::U
            } else {
                Comp::V
            };
            let mut c = plain(FieldQuantity::Current, comp, RainKind::None);
            c.level_key = lp;
            Ok(c)
        }
        Quantity::Other(name) => {
            let p = &meta.product;
            // ECMWF's own code for total precipitation, in metres of water.
            if centre == Some(98) && (p.discipline, p.category, p.number) == (0, 1, 193) {
                let mut c = plain(FieldQuantity::Rain, Comp::Scalar, RainKind::Total);
                c.scale = 1000.0;
                return Ok(c);
            }
            Err(name)
        }
    }
}

/// Centre and generating process of a message, if its header is long enough.
fn origin(m: &RawMessage) -> Option<(u16, u16)> {
    let b = m.bytes;
    if m.edition == 1 {
        // PDS starts at octet 9: centre is its octet 5, process octet 6.
        return Some((u16::from(*b.get(12)?), u16::from(*b.get(13)?)));
    }
    let centre = u16::from_be_bytes([*b.get(21)?, *b.get(22)?]);
    // Walk to section 4: the generating process is its octet 14.
    let mut pos = 16usize;
    while pos + 5 <= b.len() {
        let len = u32::from_be_bytes(b.get(pos..pos + 4)?.try_into().ok()?) as usize;
        if *b.get(pos + 4)? == 4 {
            return Some((centre, u16::from(*b.get(pos + 13)?)));
        }
        pos = pos.checked_add(len.max(5))?;
    }
    Some((centre, 255))
}

fn model_name(edition: u8, centre: u16, process: u16) -> Option<String> {
    let name = match (centre, process) {
        (7, 81 | 82 | 96) => "NCEP GFS",
        (7, 11) if edition == 2 => "NCEP GFS-Wave",
        (7, _) => "NCEP",
        (98, _) => "ECMWF",
        (78, _) => "DWD",
        (85, _) => "Météo-France",
        (74, _) => "UK Met Office",
        (54, _) => "Environment Canada",
        (34, _) => "JMA",
        (58, _) => "FNMOC",
        _ => return None,
    };
    Some(name.to_string())
}

// ---- grids ------------------------------------------------------------------------

/// A grid in micro-degrees, to tell grids apart without float compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Geom {
    columns: u32,
    rows: u32,
    south: i64,
    north: i64,
    west: i64,
    east: i64,
}

impl Geom {
    fn degrees(&self) -> (f64, f64, f64, f64) {
        let d = |v: i64| v as f64 / 1e6;
        (d(self.south), d(self.north), d(self.west), d(self.east))
    }
}

fn micro(v: f64) -> i64 {
    (v * 1e6).round() as i64
}

fn round6(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

/// Longitude into -180..180 (180 becomes -180).
fn norm_lon(x: f64) -> f64 {
    round6((round6(x) + 180.0).rem_euclid(360.0) - 180.0)
}

/// The most grid points a message may have.
const MAX_POINTS: u64 = 64 << 20;

struct Piece {
    /// File column of each output column, west to east.
    cols: Vec<usize>,
    west: f64,
    east: f64,
}

struct Layout {
    ni: usize,
    nj: usize,
    south: f64,
    north: f64,
    /// File row of each output row, south to north.
    row_map: Vec<usize>,
    pieces: Vec<Piece>,
}

fn layout(grid: &GridDef) -> Result<Layout, String> {
    let GridDef::LatLon {
        ni,
        nj,
        lat1,
        lon1,
        lat2,
        lon2,
        di,
        scan,
        ..
    } = grid
    else {
        let t = match grid {
            GridDef::Unsupported(t) => format!("grid template {t}"),
            _ => "this grid".to_string(),
        };
        return Err(format!(
            "uses {t}, which is not supported (only regular and Gaussian latitude/longitude grids are read)"
        ));
    };
    let (ni, nj, scan) = (*ni as usize, *nj as usize, *scan);
    if ni == 0 || nj == 0 {
        return Err("has an empty grid".into());
    }
    if (ni as u64) * (nj as u64) > MAX_POINTS {
        return Err(format!(
            "has a grid of {ni} x {nj} points, which is too big"
        ));
    }
    if scan & 0x20 != 0 {
        return Err("points run along columns (scan flag 0x20), which is not supported".into());
    }
    if scan & 0x10 != 0 {
        return Err("rows alternate in direction (scan flag 0x10), which is not supported".into());
    }
    if ![*lat1, *lon1, *lat2, *lon2, *di]
        .iter()
        .all(|v| v.is_finite())
        || lat1.abs() > 90.0
        || lat2.abs() > 90.0
    {
        return Err("has a grid with impossible corner coordinates".into());
    }

    // Rows. The first and last latitude say which way the rows run; the scan
    // flag has to agree.
    let north_first = lat1 > lat2;
    if nj > 1 {
        if lat1 == lat2 {
            return Err("has a grid whose first and last latitude are the same".into());
        }
        if north_first != (scan & 0x40 == 0) {
            return Err("has scan flags that disagree with its first and last latitude".into());
        }
    }
    let row_map: Vec<usize> = (0..nj)
        .map(|i| if north_first { nj - 1 - i } else { i })
        .collect();

    // Columns, west to east.
    let reversed = scan & 0x80 != 0;
    let (west_in, east_in) = if reversed {
        (*lon2, *lon1)
    } else {
        (*lon1, *lon2)
    };
    let mut span = (east_in - west_in).rem_euclid(360.0);
    if ni > 1 && span < 1e-9 {
        // First and last point agree: a full circle with the seam repeated.
        if *di > 0.0 {
            span = (ni - 1) as f64 * di;
        } else {
            return Err("has a grid with no longitude step".into());
        }
    }
    let step = if ni > 1 { span / (ni - 1) as f64 } else { 0.0 };
    let tol = 0.01 * step + 1e-6;
    // The last column repeats the first when the grid goes all the way round.
    let n_eff = if ni > 1 && span >= 360.0 - tol {
        ni - 1
    } else {
        ni
    };
    let global = n_eff > 1 && n_eff as f64 * step >= 360.0 - tol;

    let lons: Vec<f64> = (0..n_eff)
        .map(|j| norm_lon(west_in + j as f64 * step))
        .collect();
    let file_col = |j: usize| if reversed { ni - 1 - j } else { j };
    let wraps: Vec<usize> = (1..n_eff).filter(|&j| lons[j] < lons[j - 1]).collect();
    let make = |range: Vec<usize>| -> Piece {
        Piece {
            west: lons[range[0]],
            east: lons[range[range.len() - 1]],
            cols: range.into_iter().map(file_col).collect(),
        }
    };
    let pieces = match wraps.as_slice() {
        [] => vec![make((0..n_eff).collect())],
        [w] if global => vec![make((*w..n_eff).chain(0..*w).collect())],
        [w] => vec![make((0..*w).collect()), make((*w..n_eff).collect())],
        _ => return Err("has longitudes that wrap round more than once".into()),
    };
    Ok(Layout {
        ni,
        nj,
        south: lat1.min(*lat2),
        north: lat1.max(*lat2),
        row_map,
        pieces,
    })
}

/// Unpack a message and cut it into pieces on the output grid, each with its
/// geometry and values scaled by `scale`.
fn pieces(m: &RawMessage, meta: &Grib2Meta, scale: f32) -> Result<Vec<(Geom, Vec<f32>)>, String> {
    // Check the grid before the (possibly slow) unpacking.
    let (lay, values) = match &meta.grid {
        GridDef::Gaussian { .. } => {
            let values = unpack_message(m, meta).map_err(|e| e.reason)?;
            let (grid, values) = gaussian_to_latlon(&meta.grid, &values)
                .map_err(|e| format!("has a Gaussian grid that cannot be regridded: {e}"))?;
            (layout(&grid)?, values)
        }
        grid => {
            let lay = layout(grid)?;
            (lay, unpack_message(m, meta).map_err(|e| e.reason)?)
        }
    };
    if values.len() != lay.ni * lay.nj {
        return Err(format!(
            "has {} values for a grid of {} x {}",
            values.len(),
            lay.ni,
            lay.nj
        ));
    }
    let mut out = Vec::new();
    for p in &lay.pieces {
        let mut v = Vec::with_capacity(p.cols.len() * lay.nj);
        for &r in &lay.row_map {
            let row = &values[r * lay.ni..(r + 1) * lay.ni];
            v.extend(p.cols.iter().map(|&c| row[c] * scale));
        }
        let geom = Geom {
            columns: p.cols.len() as u32,
            rows: lay.nj as u32,
            south: micro(lay.south),
            north: micro(lay.north),
            west: micro(p.west),
            east: micro(p.east),
        };
        out.push((geom, v));
    }
    Ok(out)
}

// ---- joining ----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    quantity: FieldQuantity,
    /// Level of a current; (0, 0) for everything else.
    level: (u8, i64),
    geom: Geom,
}

struct Rec {
    index: usize,
    comp: Comp,
    rain: RainKind,
    valid_ms: i64,
    ref_ms: i64,
    interval: Option<(i64, i64)>,
    values: Vec<f32>,
}

fn build_field(key: Key, recs: Vec<Rec>, out: &mut FileResult) {
    let vector = matches!(key.quantity, FieldQuantity::Wind | FieldQuantity::Current);
    let (valid_ms, grids) = match key.quantity {
        _ if vector => vector_steps(&recs, &mut out.skipped),
        FieldQuantity::Rain => rain_steps(&recs, &mut out.skipped),
        _ => scalar_steps(&recs),
    };
    if valid_ms.is_empty() {
        return;
    }
    let (lat_south, lat_north, lon_west, lon_east) = key.geom.degrees();
    out.fields.push(Field {
        quantity: key.quantity,
        vector,
        height_m: matches!(key.quantity, FieldQuantity::Wind | FieldQuantity::Gust).then_some(10.0),
        lat_south,
        lat_north,
        lon_west,
        lon_east,
        columns: key.geom.columns,
        rows: key.geom.rows,
        valid_ms,
        grids,
    });
}

/// Steps in time order; of two messages for one time the first in the file wins.
fn scalar_steps(recs: &[Rec]) -> (Vec<i64>, Vec<Vec<f32>>) {
    let mut steps: BTreeMap<i64, &Vec<f32>> = BTreeMap::new();
    for r in recs {
        steps.entry(r.valid_ms).or_insert(&r.values);
    }
    steps.into_iter().map(|(t, v)| (t, v.clone())).unzip()
}

fn vector_steps(recs: &[Rec], skipped: &mut Vec<MsgError>) -> (Vec<i64>, Vec<Vec<f32>>) {
    type Slot<'a> = Option<(usize, &'a Vec<f32>)>;
    let mut steps: BTreeMap<i64, (Slot, Slot)> = BTreeMap::new();
    for r in recs {
        let e = steps.entry(r.valid_ms).or_default();
        let slot = if r.comp == Comp::V {
            &mut e.1
        } else {
            &mut e.0
        };
        slot.get_or_insert((r.index, &r.values));
    }
    let mut times = Vec::new();
    let mut grids = Vec::new();
    for (t, (u, v)) in steps {
        match (u, v) {
            (Some((_, u)), Some((_, v))) => {
                times.push(t);
                grids.push([u.as_slice(), v.as_slice()].concat());
            }
            (Some((i, _)), None) => skipped.push(MsgError::new(
                i,
                format!("has no matching V component at {} on the same grid", utc(t)),
            )),
            (None, Some((i, _))) => skipped.push(MsgError::new(
                i,
                format!("has no matching U component at {} on the same grid", utc(t)),
            )),
            (None, None) => {}
        }
    }
    (times, grids)
}

/// Rate from the rain messages of one grid. See the module text for the rule.
fn rain_steps(recs: &[Rec], skipped: &mut Vec<MsgError>) -> (Vec<i64>, Vec<Vec<f32>>) {
    struct Total<'a> {
        start: i64,
        end: i64,
        from_run_start: bool,
        rec: &'a Rec,
    }
    struct Sample {
        duration: i64,
        rate: Vec<f32>,
    }

    let totals: Vec<&Rec> = recs.iter().filter(|r| r.rain == RainKind::Total).collect();
    if totals.is_empty() {
        let rates: Vec<&Rec> = recs.iter().filter(|r| r.rain == RainKind::Rate).collect();
        let mut steps: BTreeMap<i64, Vec<f32>> = BTreeMap::new();
        for r in rates {
            steps
                .entry(r.valid_ms)
                .or_insert_with(|| r.values.iter().map(|&x| non_negative(x)).collect());
        }
        return steps.into_iter().unzip();
    }

    // Each total with its period. A total with no period is from the start.
    let mut seen: Vec<(i64, i64)> = Vec::new();
    let mut list: Vec<Total> = Vec::new();
    for r in totals {
        let (start, end) = r.interval.unwrap_or((r.ref_ms, r.valid_ms));
        if end < start {
            skipped.push(MsgError::new(
                r.index,
                "has a rain total that ends before it starts",
            ));
            continue;
        }
        if seen.contains(&(start, end)) {
            continue; // a repeat: the first one stays
        }
        seen.push((start, end));
        list.push(Total {
            start,
            end,
            from_run_start: start == r.ref_ms,
            rec: r,
        });
    }

    let rate = |cur: &[f32], before: Option<&[f32]>, seconds: f64| -> Vec<f32> {
        cur.iter()
            .enumerate()
            .map(|(i, &c)| {
                let b = before.map_or(0.0, |b| f64::from(b[i]));
                non_negative(((f64::from(c) - b) / seconds) as f32)
            })
            .collect()
    };

    // Samples by the time they end; the shortest period wins.
    let mut best: BTreeMap<i64, Sample> = BTreeMap::new();
    let mut offer = |end: i64, duration: i64, rate: Vec<f32>| {
        if best.get(&end).is_none_or(|s| duration < s.duration) {
            best.insert(end, Sample { duration, rate });
        }
    };
    for t in list.iter().filter(|t| !t.from_run_start && t.end > t.start) {
        let d = t.end - t.start;
        offer(t.end, d, rate(&t.rec.values, None, d as f64 / 1000.0));
    }
    let mut cumulative: Vec<&Total> = list.iter().filter(|t| t.from_run_start).collect();
    cumulative.sort_by_key(|t| t.end);
    let mut prev: Option<&Total> = None;
    for t in cumulative {
        if t.end > t.start {
            let (from, before) = match prev {
                Some(p) if p.end < t.end => (p.end, Some(p.rec.values.as_slice())),
                _ => (t.start, None),
            };
            let d = t.end - from;
            offer(t.end, d, rate(&t.rec.values, before, d as f64 / 1000.0));
        }
        prev = Some(t);
    }
    best.into_iter().map(|(t, s)| (t, s.rate)).unzip()
}

/// Below zero becomes zero; `NaN` stays `NaN`.
fn non_negative(x: f32) -> f32 {
    if x < 0.0 { 0.0 } else { x }
}

// ---- small helpers ------------------------------------------------------------------

/// "2026-12-21 03:00 UTC".
fn utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60
    )
}
