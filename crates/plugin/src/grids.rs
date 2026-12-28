// SPDX-License-Identifier: GPL-3.0-or-later
//! Fields as the plugin keeps and publishes them: `grids.bin`, and the step
//! from what the GRIB reader gives to what the field store wants.
//!
//! # `grids.bin`, version 1 (all numbers little-endian)
//!
//! ```text
//! file    = "DWGR" | version u16 (= 1) | count u32 | record * count
//! record  = length u32 (the bytes after this number)
//!         | quantity u8 | flags u8 (bit 0: has a height) | height_m f32
//!         | part u8 (0, or 1 for the eastern part at 180 degrees) | 0 u8
//!         | columns u32 | rows u32 | steps u32
//!         | south f64 | north f64 | west f64 | east f64   (degrees)
//!         | valid time of each step, i64 ms * steps
//!         | values, f32 * steps * (columns * rows * (2 if vector else 1))
//! ```
//!
//! A record is one field exactly as `fields.publish` wants it: rows run from
//! north to south, columns from west to east, a vector's grid is all u values
//! then all v values, and part 0 ends at 180 where part 1 starts at -180. So
//! publishing at start needs no decoding of the GRIB file and no
//! rearranging. `index.json` holds each record's offset and length, so one
//! field is read at a time. Reading never panics: every length is checked
//! against the bytes there before anything is allocated.

use grib::{Field, FieldQuantity};
use serde::{Deserialize, Serialize};
use std::fmt;

pub const MAGIC: [u8; 4] = *b"DWGR";
pub const VERSION: u16 = 1;
/// Bytes before the first record.
pub const HEADER_LEN: usize = 10;
/// The field store takes at most 241 steps a field (hourly for 10 days).
pub const MAX_STEPS: usize = 241;
/// The field store takes at most 4,000,000 points in a grid.
pub const MAX_POINTS: u64 = 4_000_000;

/// What a field measures: the sailing set. Declared in the order of
/// importance, which is the order fields are published in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quantity {
    Wind,
    PressureMsl,
    Gust,
    WaveHeight,
    WaveDir,
    WavePeriod,
    Rain,
    Current,
}

impl Quantity {
    /// The number in `grids.bin`. Never changes.
    pub fn code(self) -> u8 {
        match self {
            Quantity::Wind => 1,
            Quantity::Gust => 2,
            Quantity::PressureMsl => 3,
            Quantity::WaveHeight => 4,
            Quantity::WaveDir => 5,
            Quantity::WavePeriod => 6,
            Quantity::Rain => 7,
            Quantity::Current => 8,
        }
    }

    pub fn from_code(code: u8) -> Option<Quantity> {
        Some(match code {
            1 => Quantity::Wind,
            2 => Quantity::Gust,
            3 => Quantity::PressureMsl,
            4 => Quantity::WaveHeight,
            5 => Quantity::WaveDir,
            6 => Quantity::WavePeriod,
            7 => Quantity::Rain,
            8 => Quantity::Current,
            _ => return None,
        })
    }

    /// Wind and current have two values for each point.
    pub fn is_vector(self) -> bool {
        matches!(self, Quantity::Wind | Quantity::Current)
    }

    /// A plain name for people.
    pub fn label(self) -> &'static str {
        match self {
            Quantity::Wind => "Wind",
            Quantity::PressureMsl => "Pressure",
            Quantity::Gust => "Gusts",
            Quantity::WaveHeight => "Wave height",
            Quantity::WaveDir => "Wave direction",
            Quantity::WavePeriod => "Wave period",
            Quantity::Rain => "Rain",
            Quantity::Current => "Current",
        }
    }

    pub fn from_grib(q: FieldQuantity) -> Quantity {
        match q {
            FieldQuantity::Wind => Quantity::Wind,
            FieldQuantity::Gust => Quantity::Gust,
            FieldQuantity::PressureMsl => Quantity::PressureMsl,
            FieldQuantity::WaveHeight => Quantity::WaveHeight,
            FieldQuantity::WaveDirFrom => Quantity::WaveDir,
            FieldQuantity::WavePeriod => Quantity::WavePeriod,
            FieldQuantity::Rain => Quantity::Rain,
            FieldQuantity::Current => Quantity::Current,
        }
    }
}

/// One field (or one half of one at 180°), ready to publish.
#[derive(Debug, Clone, PartialEq)]
pub struct PubField {
    pub quantity: Quantity,
    /// 10 for wind and gusts at 10 m; `None` is the surface.
    pub height_m: Option<f32>,
    /// 0, or 1 for the eastern part of a field across 180°.
    pub part: u8,
    pub south: f64,
    pub north: f64,
    pub west: f64,
    pub east: f64,
    pub columns: u32,
    pub rows: u32,
    /// Strictly ascending, UTC ms.
    pub valid_ms: Vec<i64>,
    /// One grid for each step, one after the other.
    pub values: Vec<f32>,
}

impl PubField {
    pub fn steps(&self) -> usize {
        self.valid_ms.len()
    }

    /// Values in one grid: two for a vector.
    pub fn per_grid(&self) -> usize {
        let comps = if self.quantity.is_vector() { 2 } else { 1 };
        comps * self.columns as usize * self.rows as usize
    }

    /// Whether the field store will take it.
    pub fn validate(&self) -> Result<(), GridsError> {
        let bad = |t: &str| Err(GridsError(t.to_string()));
        if self.part > 1 {
            return bad("the part is not 0 or 1");
        }
        if self.columns < 2 {
            return bad("has only one column");
        }
        if self.rows < 2 {
            return bad("has only one row");
        }
        if self.valid_ms.is_empty() {
            return bad("has no time steps");
        }
        if self.valid_ms.len() > MAX_STEPS {
            return Err(GridsError(format!(
                "has {} time steps; the most is {MAX_STEPS}",
                self.valid_ms.len()
            )));
        }
        if u64::from(self.columns) * u64::from(self.rows) > MAX_POINTS {
            return bad("has too many points in a grid");
        }
        if self.valid_ms.windows(2).any(|w| w[0] >= w[1]) {
            return bad("has times that do not ascend");
        }
        let ok_lat = |v: f64| v.is_finite() && (-90.0..=90.0).contains(&v);
        let ok_lon = |v: f64| v.is_finite() && (-180.0..=180.0).contains(&v);
        if !(ok_lat(self.south) && ok_lat(self.north) && self.south < self.north) {
            return bad("has a bad latitude range");
        }
        if !(ok_lon(self.west) && ok_lon(self.east) && self.west < self.east) {
            return bad("has a bad longitude range");
        }
        if let Some(h) = self.height_m
            && !(h.is_finite() && h >= 0.0)
        {
            return bad("has a bad height");
        }
        if self.values.len() != self.steps() * self.per_grid() {
            return bad("has the wrong number of values");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridsError(pub String);

impl fmt::Display for GridsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GridsError {}

/// The start of a `grids.bin` with `count` records.
pub fn encode_header(count: u32) -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    h[..4].copy_from_slice(&MAGIC);
    h[4..6].copy_from_slice(&VERSION.to_le_bytes());
    h[6..10].copy_from_slice(&count.to_le_bytes());
    h
}

/// A reader that checks every length.
struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], GridsError> {
        let end = self.pos.checked_add(n);
        match end.and_then(|e| self.b.get(self.pos..e)) {
            Some(s) => {
                self.pos += n;
                Ok(s)
            }
            None => Err(GridsError("the grids file is cut short".into())),
        }
    }
    fn u8(&mut self) -> Result<u8, GridsError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, GridsError> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().unwrap_or([0; 2]),
        ))
    }
    fn u32(&mut self) -> Result<u32, GridsError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().unwrap_or([0; 4]),
        ))
    }
    fn f32(&mut self) -> Result<f32, GridsError> {
        Ok(f32::from_le_bytes(
            self.take(4)?.try_into().unwrap_or([0; 4]),
        ))
    }
    fn f64(&mut self) -> Result<f64, GridsError> {
        Ok(f64::from_le_bytes(
            self.take(8)?.try_into().unwrap_or([0; 8]),
        ))
    }
    fn i64(&mut self) -> Result<i64, GridsError> {
        Ok(i64::from_le_bytes(
            self.take(8)?.try_into().unwrap_or([0; 8]),
        ))
    }
    fn left(&self) -> usize {
        self.b.len() - self.pos
    }
}

/// The number of records a `grids.bin` starts with.
pub fn decode_header(bytes: &[u8]) -> Result<u32, GridsError> {
    let mut r = Reader { b: bytes, pos: 0 };
    if r.take(4)? != MAGIC {
        return Err(GridsError("this is not a Weather grids file".into()));
    }
    let v = r.u16()?;
    if v != VERSION {
        return Err(GridsError(format!("grids file version {v} is not known")));
    }
    r.u32()
}

/// One record, with its length in front.
pub fn encode_record(f: &PubField) -> Result<Vec<u8>, GridsError> {
    f.validate()?;
    let body = 1 + 1 + 4 + 1 + 1 + 12 + 32 + 8 * f.valid_ms.len() + 4 * f.values.len();
    let mut out = Vec::with_capacity(4 + body);
    out.extend_from_slice(&(body as u32).to_le_bytes());
    out.push(f.quantity.code());
    out.push(u8::from(f.height_m.is_some()));
    out.extend_from_slice(&f.height_m.unwrap_or(0.0).to_le_bytes());
    out.push(f.part);
    out.push(0);
    out.extend_from_slice(&f.columns.to_le_bytes());
    out.extend_from_slice(&f.rows.to_le_bytes());
    out.extend_from_slice(&(f.valid_ms.len() as u32).to_le_bytes());
    for v in [f.south, f.north, f.west, f.east] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for t in &f.valid_ms {
        out.extend_from_slice(&t.to_le_bytes());
    }
    for v in &f.values {
        out.extend_from_slice(&v.to_le_bytes());
    }
    Ok(out)
}

/// One record, exactly: any byte more or less is an error.
pub fn decode_record(bytes: &[u8]) -> Result<PubField, GridsError> {
    let mut r = Reader { b: bytes, pos: 0 };
    let len = r.u32()? as usize;
    if len != r.left() {
        return Err(GridsError("a field record has the wrong length".into()));
    }
    let code = r.u8()?;
    let quantity = Quantity::from_code(code)
        .ok_or_else(|| GridsError(format!("a field has a quantity ({code}) not known here")))?;
    let flags = r.u8()?;
    let height = r.f32()?;
    let part = r.u8()?;
    let _reserved = r.u8()?;
    let columns = r.u32()?;
    let rows = r.u32()?;
    let steps = r.u32()? as usize;
    let (south, north, west, east) = (r.f64()?, r.f64()?, r.f64()?, r.f64()?);
    // Check the sizes against the bytes there before allocating anything.
    let comps: u64 = if quantity.is_vector() { 2 } else { 1 };
    let per_grid = u64::from(columns)
        .checked_mul(u64::from(rows))
        .and_then(|p| p.checked_mul(comps));
    let values = per_grid.and_then(|g| g.checked_mul(steps as u64));
    let need = values
        .and_then(|v| v.checked_mul(4))
        .and_then(|v| v.checked_add(8 * steps as u64));
    if need != Some(r.left() as u64) {
        return Err(GridsError("a field record is not the size it says".into()));
    }
    let valid_ms = (0..steps).map(|_| r.i64()).collect::<Result<Vec<_>, _>>()?;
    let n = values.unwrap_or(0) as usize;
    let vals = r.take(4 * n)?;
    let values = vals
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    let f = PubField {
        quantity,
        height_m: (flags & 1 != 0).then_some(height),
        part,
        south,
        north,
        west,
        east,
        columns,
        rows,
        valid_ms,
        values,
    };
    f.validate()?;
    Ok(f)
}

/// A whole file in memory (for tests and tools; the plugin reads records
/// one at a time).
pub fn encode_file(fields: &[PubField]) -> Result<Vec<u8>, GridsError> {
    let mut out = encode_header(fields.len() as u32).to_vec();
    for f in fields {
        out.extend_from_slice(&encode_record(f)?);
    }
    Ok(out)
}

pub fn decode_file(bytes: &[u8]) -> Result<Vec<PubField>, GridsError> {
    let count = decode_header(bytes)?;
    let mut pos = HEADER_LEN;
    let mut out = Vec::new();
    for _ in 0..count {
        let head = bytes
            .get(pos..pos + 4)
            .ok_or_else(|| GridsError("the grids file is cut short".into()))?;
        let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let end = pos
            .checked_add(4)
            .and_then(|p| p.checked_add(len))
            .ok_or_else(|| GridsError("a field record is too long".into()))?;
        let rec = bytes
            .get(pos..end)
            .ok_or_else(|| GridsError("the grids file is cut short".into()))?;
        out.push(decode_record(rec)?);
        pos = end;
    }
    if pos != bytes.len() {
        return Err(GridsError(
            "the grids file has extra bytes at the end".into(),
        ));
    }
    Ok(out)
}

/// A field or message the plugin could not put on the chart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skipped {
    pub what: String,
    pub reason: String,
}

/// From the GRIB reader's fields to fields the store takes. See the module
/// notes of the reader for the grids it gives (south to north, west to east,
/// longitudes -180..180, one piece on each side of 180°).
pub fn from_grib(fields: &[Field]) -> (Vec<PubField>, Vec<Skipped>) {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    let mut used = vec![false; fields.len()];
    for i in 0..fields.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let a = &fields[i];
        let what = Quantity::from_grib(a.quantity).label().to_string();
        let partner = (0..fields.len()).find(|&j| !used[j] && meets(a, &fields[j]));
        let made = match partner {
            Some(j) => {
                used[j] = true;
                pair(a, &fields[j])
            }
            None => single(a),
        };
        match made {
            Ok(parts) => {
                for p in parts {
                    match p.validate() {
                        Ok(()) => out.push(p),
                        Err(e) => skipped.push(Skipped {
                            what: what.clone(),
                            reason: e.0,
                        }),
                    }
                }
            }
            Err(reason) => skipped.push(Skipped { what, reason }),
        }
    }
    (out, skipped)
}

fn lon_step(f: &Field) -> Option<f64> {
    (f.columns > 1).then(|| (f.lon_east - f.lon_west) / f64::from(f.columns - 1))
}

fn same_grid_kind(a: &Field, b: &Field) -> bool {
    a.quantity == b.quantity
        && a.vector == b.vector
        && a.height_m == b.height_m
        && a.rows == b.rows
        && (a.lat_south - b.lat_south).abs() < 1e-6
        && (a.lat_north - b.lat_north).abs() < 1e-6
        && a.valid_ms == b.valid_ms
        && a.grids.len() == b.grids.len()
}

/// `b` continues `a` to the east across 180°, with one step between them.
fn meets(a: &Field, b: &Field) -> bool {
    if !same_grid_kind(a, b) || a.columns < 1 || b.columns < 1 {
        return false;
    }
    let step = match (lon_step(a), lon_step(b)) {
        (Some(x), Some(y)) if (x - y).abs() > 1e-3 * x.abs().max(1e-9) => return false,
        (Some(x), _) | (None, Some(x)) => x,
        (None, None) => return false,
    };
    if step <= 0.0 {
        return false;
    }
    let gap = b.lon_west + 360.0 - a.lon_east;
    a.lon_east > b.lon_west && (gap - step).abs() <= 1e-4 * step + 1e-6
}

fn comps(f: &Field) -> usize {
    if f.vector { 2 } else { 1 }
}

/// The value at `lon` 180 between column `ca` of `a` and column `cb` of `b`,
/// for every step, component and row (south to north): `[step][comp][row]`.
fn seam(a: &Field, ca: usize, b: &Field, cb: usize, t: f64) -> Vec<f32> {
    let (rows, n) = (a.rows as usize, comps(a));
    let circular = a.quantity == FieldQuantity::WaveDirFrom;
    let mut out = Vec::with_capacity(a.grids.len() * n * rows);
    for s in 0..a.grids.len() {
        for c in 0..n {
            for r in 0..rows {
                let va = a.grids[s][c * rows * a.columns as usize + r * a.columns as usize + ca];
                let vb = b.grids[s][c * rows * b.columns as usize + r * b.columns as usize + cb];
                out.push(blend(va, vb, t, circular));
            }
        }
    }
    out
}

fn blend(a: f32, b: f32, t: f64, circular: bool) -> f32 {
    if t <= 1e-9 {
        return a;
    }
    if t >= 1.0 - 1e-9 {
        return b;
    }
    if a.is_nan() || b.is_nan() {
        return f32::NAN;
    }
    if circular {
        let mut d = (f64::from(b) - f64::from(a)).rem_euclid(360.0);
        if d > 180.0 {
            d -= 360.0;
        }
        return (f64::from(a) + d * t).rem_euclid(360.0) as f32;
    }
    (f64::from(a) + (f64::from(b) - f64::from(a)) * t) as f32
}

/// The columns `cols` of `f`, rows flipped to north first, with an optional
/// seam column on each side.
fn assemble(
    f: &Field,
    left: Option<&[f32]>,
    right: Option<&[f32]>,
    cols: std::ops::Range<usize>,
) -> Vec<f32> {
    let (rows, n, ncols) = (f.rows as usize, comps(f), f.columns as usize);
    let width = cols.len() + usize::from(left.is_some()) + usize::from(right.is_some());
    let mut out = Vec::with_capacity(f.grids.len() * n * rows * width);
    let clean = |v: f32| if v.is_infinite() { f32::NAN } else { v };
    for (s, g) in f.grids.iter().enumerate() {
        for c in 0..n {
            for out_row in 0..rows {
                let r = rows - 1 - out_row;
                if let Some(l) = left {
                    out.push(clean(l[(s * n + c) * rows + r]));
                }
                let base = c * rows * ncols + r * ncols;
                out.extend(
                    g[base + cols.start..base + cols.end]
                        .iter()
                        .map(|&v| clean(v)),
                );
                if let Some(rt) = right {
                    out.push(clean(rt[(s * n + c) * rows + r]));
                }
            }
        }
    }
    out
}

fn shaped(f: &Field, part: u8, west: f64, east: f64, columns: usize, values: Vec<f32>) -> PubField {
    PubField {
        quantity: Quantity::from_grib(f.quantity),
        height_m: f.height_m,
        part,
        south: f.lat_south,
        north: f.lat_north,
        west,
        east,
        columns: columns as u32,
        rows: f.rows,
        valid_ms: f.valid_ms.clone(),
        values,
    }
}

/// Whether the grids are the sizes the field says (a damaged reader result
/// must not index out of range here).
fn consistent(f: &Field) -> bool {
    let per = comps(f) * f.rows as usize * f.columns as usize;
    f.grids.len() == f.valid_ms.len() && f.grids.iter().all(|g| g.len() == per)
}

fn single(f: &Field) -> Result<Vec<PubField>, String> {
    if !consistent(f) {
        return Err("has grids that do not match its size".into());
    }
    if f.columns < 2 {
        return Err("has only one column".into());
    }
    if f.rows < 2 {
        return Err("has only one row".into());
    }
    let n = f.columns as usize;
    let step = lon_step(f).unwrap_or(0.0);
    let tol = 0.01 * step + 1e-6;
    let global = step > 0.0 && (f.lon_east - f.lon_west) + step >= 360.0 - tol;
    if !global {
        let v = assemble(f, None, None, 0..n);
        return Ok(vec![shaped(f, 0, f.lon_west, f.lon_east, n, v)]);
    }
    if (f.lon_west + 180.0).abs() < 1e-6 {
        // From -180: repeat the first column at 180.
        let first = seam(f, 0, f, 0, 0.0);
        let v = assemble(f, None, Some(&first), 0..n);
        return Ok(vec![shaped(f, 0, -180.0, 180.0, n + 1, v)]);
    }
    // A world grid that does not start on the seam: 180 lies between its
    // last and first columns.
    let t = (180.0 - f.lon_east) / step;
    let at180 = seam(f, n - 1, f, 0, t);
    let east = assemble(f, None, Some(&at180), 0..n);
    let west_cols = assemble(f, Some(&at180), None, 0..1);
    Ok(vec![
        shaped(f, 0, f.lon_west, 180.0, n + 1, east),
        shaped(f, 1, -180.0, f.lon_west, 2, west_cols),
    ])
}

fn pair(a: &Field, b: &Field) -> Result<Vec<PubField>, String> {
    if !consistent(a) || !consistent(b) {
        return Err("has grids that do not match its size".into());
    }
    if a.rows < 2 {
        return Err("has only one row".into());
    }
    let gap = b.lon_west + 360.0 - a.lon_east;
    let (na, nb) = (a.columns as usize, b.columns as usize);
    let t = ((180.0 - a.lon_east) / gap).clamp(0.0, 1.0);
    let at180 = seam(a, na - 1, b, 0, t);
    let need_right = a.lon_east < 180.0 - 1e-9;
    let need_left = b.lon_west > -180.0 + 1e-9;
    let pa = assemble(a, None, need_right.then_some(&at180[..]), 0..na);
    let pb = assemble(b, need_left.then_some(&at180[..]), None, 0..nb);
    let ca = na + usize::from(need_right);
    let cb = nb + usize::from(need_left);
    Ok(vec![
        shaped(
            a,
            0,
            a.lon_west,
            if need_right { 180.0 } else { a.lon_east },
            ca,
            pa,
        ),
        shaped(
            b,
            1,
            if need_left { -180.0 } else { b.lon_west },
            b.lon_east,
            cb,
            pb,
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar(q: Quantity) -> PubField {
        PubField {
            quantity: q,
            height_m: None,
            part: 0,
            south: 40.0,
            north: 41.0,
            west: -10.0,
            east: -9.0,
            columns: 2,
            rows: 2,
            valid_ms: vec![1_000, 2_000],
            values: vec![1.0, 2.0, 3.0, f32::NAN, 5.0, 6.0, 7.0, 8.0],
        }
    }

    fn wind() -> PubField {
        PubField {
            quantity: Quantity::Wind,
            height_m: Some(10.0),
            part: 1,
            values: (0..16).map(|i| i as f32).collect(),
            ..scalar(Quantity::Wind)
        }
    }

    #[test]
    fn quantity_codes_round_trip_and_never_change() {
        let all = [
            (Quantity::Wind, 1),
            (Quantity::Gust, 2),
            (Quantity::PressureMsl, 3),
            (Quantity::WaveHeight, 4),
            (Quantity::WaveDir, 5),
            (Quantity::WavePeriod, 6),
            (Quantity::Rain, 7),
            (Quantity::Current, 8),
        ];
        for (q, code) in all {
            assert_eq!(q.code(), code, "{q:?}");
            assert_eq!(Quantity::from_code(code), Some(q));
        }
        assert_eq!(Quantity::from_code(0), None);
        assert_eq!(Quantity::from_code(9), None);
    }

    #[test]
    fn grids_bin_round_trips_scalar_and_vector() {
        let fields = vec![scalar(Quantity::PressureMsl), wind()];
        let bytes = encode_file(&fields).unwrap();
        assert_eq!(&bytes[..4], b"DWGR");
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 1);
        let back = decode_file(&bytes).unwrap();
        assert_eq!(back.len(), 2);
        // NaN is not equal to itself: compare by bits.
        for (a, b) in fields.iter().zip(&back) {
            assert_eq!(a.quantity, b.quantity);
            assert_eq!(a.height_m, b.height_m);
            assert_eq!(a.part, b.part);
            assert_eq!(a.valid_ms, b.valid_ms);
            assert_eq!(
                (a.south, a.north, a.west, a.east),
                (b.south, b.north, b.west, b.east)
            );
            let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&a.values), bits(&b.values));
        }
    }

    #[test]
    fn a_record_is_read_by_itself() {
        let rec = encode_record(&wind()).unwrap();
        let f = decode_record(&rec).unwrap();
        assert_eq!(f.part, 1);
        assert_eq!(f.per_grid(), 8);
        // Not a byte more or less.
        assert!(decode_record(&rec[..rec.len() - 1]).is_err());
        let mut longer = rec.clone();
        longer.push(0);
        assert!(decode_record(&longer).is_err());
    }

    #[test]
    fn reading_never_panics_on_truncated_or_damaged_bytes() {
        let bytes = encode_file(&[scalar(Quantity::Rain), wind()]).unwrap();
        // Every prefix: an error, never a panic, and never a field.
        for n in 0..bytes.len() {
            assert!(decode_file(&bytes[..n]).is_err(), "prefix {n}");
        }
        // Every byte flipped, then ten thousand random damages.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for i in 0..bytes.len() {
            let mut b = bytes.clone();
            b[i] ^= 0xff;
            let _ = decode_file(&b);
        }
        for _ in 0..10_000 {
            let mut b = bytes.clone();
            for _ in 0..1 + next() % 4 {
                let i = (next() % b.len() as u64) as usize;
                b[i] = next() as u8;
            }
            let _ = decode_file(&b);
        }
        // A tiny record that claims a huge grid: refused before any
        // allocation.
        let mut huge = encode_record(&scalar(Quantity::Rain)).unwrap();
        huge[4 + 8..4 + 12].copy_from_slice(&u32::MAX.to_le_bytes()); // columns
        huge[4 + 12..4 + 16].copy_from_slice(&u32::MAX.to_le_bytes()); // rows
        huge[4 + 16..4 + 20].copy_from_slice(&u32::MAX.to_le_bytes()); // steps
        assert!(decode_record(&huge).is_err());
    }

    #[test]
    fn a_wrong_magic_or_version_is_named() {
        let mut bytes = encode_file(&[scalar(Quantity::Rain)]).unwrap();
        bytes[0] = b'X';
        assert!(decode_file(&bytes).unwrap_err().0.contains("not a Weather"));
        let mut bytes = encode_file(&[scalar(Quantity::Rain)]).unwrap();
        bytes[4] = 9;
        assert!(decode_file(&bytes).unwrap_err().0.contains("version"));
    }

    #[test]
    fn a_field_the_store_would_refuse_is_not_encoded() {
        let mut f = scalar(Quantity::Rain);
        f.columns = 1;
        f.values = vec![0.0; 4];
        assert!(f.validate().is_err());
        let mut f = scalar(Quantity::Rain);
        f.valid_ms = vec![5, 5];
        assert!(f.validate().is_err(), "valid times must ascend");
        let mut f = scalar(Quantity::Rain);
        f.values.pop();
        assert!(encode_record(&f).is_err(), "wrong number of values");
    }

    // ---- from the GRIB reader

    fn gfield(
        q: FieldQuantity,
        (west, east): (f64, f64),
        columns: u32,
        rows: u32,
        grids: Vec<Vec<f32>>,
    ) -> Field {
        Field {
            quantity: q,
            vector: matches!(q, FieldQuantity::Wind | FieldQuantity::Current),
            height_m: None,
            lat_south: 10.0,
            lat_north: 11.0,
            lon_west: west,
            lon_east: east,
            columns,
            rows,
            valid_ms: (0..grids.len() as i64).map(|i| 1_000 + i * 1_000).collect(),
            grids,
        }
    }

    #[test]
    fn rows_are_flipped_to_north_first_and_u_v_separately() {
        // 3 columns, 2 rows. South row first in the reader's grid.
        let u = [1.0, 2.0, 3.0, /* north */ 4.0, 5.0, 6.0];
        let v = [11.0, 12.0, 13.0, /* north */ 14.0, 15.0, 16.0];
        let g: Vec<f32> = u.iter().chain(&v).copied().collect();
        let mut f = gfield(FieldQuantity::Wind, (-10.0, -8.0), 3, 2, vec![g]);
        f.height_m = Some(10.0);
        let (out, skipped) = from_grib(&[f]);
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(out.len(), 1);
        let p = &out[0];
        assert_eq!((p.part, p.columns, p.rows), (0, 3, 2));
        assert_eq!(p.height_m, Some(10.0));
        assert_eq!(
            p.values,
            [
                4.0, 5.0, 6.0, 1.0, 2.0, 3.0, 14.0, 15.0, 16.0, 11.0, 12.0, 13.0
            ]
        );
        // The north-west corner is the first value.
        assert_eq!(p.values[0], 4.0);
        assert_eq!(
            (p.south, p.north, p.west, p.east),
            (10.0, 11.0, -10.0, -8.0)
        );
    }

    #[test]
    fn a_split_across_180_gets_a_seam_column_at_180() {
        // 170..190 in 5 degree steps, five columns: the reader gives 170, 175
        // and -180, -175, -170. Two rows, one scalar step.
        let east = gfield(
            FieldQuantity::PressureMsl,
            (170.0, 175.0),
            2,
            2,
            vec![vec![0.0, 1.0, 5.0, 6.0]],
        );
        let west = gfield(
            FieldQuantity::PressureMsl,
            (-180.0, -170.0),
            3,
            2,
            vec![vec![2.0, 3.0, 4.0, 7.0, 8.0, 9.0]],
        );
        let (out, skipped) = from_grib(&[east, west]);
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(out.len(), 2);
        let (p0, p1) = (&out[0], &out[1]);
        assert_eq!((p0.part, p1.part), (0, 1));
        // Part 0 ends at 180 with the point at -180 (the first of part 1).
        assert_eq!((p0.west, p0.east, p0.columns), (170.0, 180.0, 3));
        assert_eq!(p0.values, [5.0, 6.0, 7.0, 0.0, 1.0, 2.0]);
        // Part 1 starts at -180.
        assert_eq!((p1.west, p1.east, p1.columns), (-180.0, -170.0, 3));
        assert_eq!(p1.values, [7.0, 8.0, 9.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn a_split_with_the_seam_between_columns_is_interpolated() {
        // Columns at 170.5 ... 179.5 and -179.5 ... -170.5, one degree
        // apart: 180 is half way between 179.5 and -179.5.
        let east = gfield(
            FieldQuantity::PressureMsl,
            (178.5, 179.5),
            2,
            2,
            vec![vec![10.0, 20.0, 1.0, 2.0]],
        );
        let west = gfield(
            FieldQuantity::PressureMsl,
            (-179.5, -178.5),
            2,
            2,
            vec![vec![40.0, 50.0, 3.0, 4.0]],
        );
        let (out, _) = from_grib(&[east, west]);
        assert_eq!(out.len(), 2);
        // 180 is half way between 20 and 40: 30; and between 2 and 3: 2.5.
        assert_eq!(
            (out[0].west, out[0].east, out[0].columns),
            (178.5, 180.0, 3)
        );
        assert_eq!(out[0].values, [1.0, 2.0, 2.5, 10.0, 20.0, 30.0]);
        assert_eq!(
            (out[1].west, out[1].east, out[1].columns),
            (-180.0, -178.5, 3)
        );
        assert_eq!(out[1].values, [2.5, 3.0, 4.0, 30.0, 40.0, 50.0]);
    }

    #[test]
    fn a_world_grid_from_minus_180_is_closed_at_180() {
        // 4 columns at -180, -90, 0, 90: the reader's rolled global grid.
        let g = gfield(
            FieldQuantity::PressureMsl,
            (-180.0, 90.0),
            4,
            2,
            vec![vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]],
        );
        let (out, skipped) = from_grib(&[g]);
        assert!(skipped.is_empty());
        assert_eq!(out.len(), 1);
        let p = &out[0];
        assert_eq!((p.part, p.west, p.east, p.columns), (0, -180.0, 180.0, 5));
        // The column at 180 is a copy of the one at -180.
        assert_eq!(p.values, [5.0, 6.0, 7.0, 8.0, 5.0, 1.0, 2.0, 3.0, 4.0, 1.0]);
    }

    #[test]
    fn a_world_grid_offset_from_the_seam_is_split_in_two_parts() {
        // Columns at -135, -45, 45, 135: 180 is half way between 135 and -135.
        let g = gfield(
            FieldQuantity::PressureMsl,
            (-135.0, 135.0),
            4,
            2,
            vec![vec![0.0, 10.0, 20.0, 30.0, 100.0, 110.0, 120.0, 130.0]],
        );
        let (out, skipped) = from_grib(&[g]);
        assert!(skipped.is_empty());
        assert_eq!(out.len(), 2);
        // Seam value: half way between 30 and 0 is 15 (north: 130 and 100).
        assert_eq!((out[0].part, out[0].west, out[0].east), (0, -135.0, 180.0));
        assert_eq!(
            out[0].values,
            [
                100.0, 110.0, 120.0, 130.0, 115.0, 0.0, 10.0, 20.0, 30.0, 15.0
            ]
        );
        assert_eq!((out[1].part, out[1].west, out[1].east), (1, -180.0, -135.0));
        assert_eq!(out[1].values, [115.0, 100.0, 15.0, 0.0]);
    }

    #[test]
    fn wave_directions_cross_the_seam_the_short_way() {
        let east = gfield(
            FieldQuantity::WaveDirFrom,
            (178.5, 179.5),
            2,
            2,
            vec![vec![350.0; 4]],
        );
        let west = gfield(
            FieldQuantity::WaveDirFrom,
            (-179.5, -178.5),
            2,
            2,
            vec![vec![10.0; 4]],
        );
        let (out, _) = from_grib(&[east, west]);
        // Half way between 350 and 10 is 0 (360), not 180.
        let seam = out[0].values[2];
        assert!(seam.abs() < 1e-3 || (seam - 360.0).abs() < 1e-3, "{seam}");
    }

    #[test]
    fn one_column_or_one_row_is_skipped_with_a_reason() {
        let one_col = gfield(FieldQuantity::Rain, (0.0, 0.0), 1, 2, vec![vec![1.0, 2.0]]);
        let one_row = gfield(FieldQuantity::Gust, (0.0, 1.0), 2, 1, vec![vec![1.0, 2.0]]);
        let ok = gfield(
            FieldQuantity::Rain,
            (0.0, 1.0),
            2,
            2,
            vec![vec![1.0, 2.0, 3.0, 4.0]],
        );
        let (out, skipped) = from_grib(&[one_col, one_row, ok]);
        assert_eq!(out.len(), 1);
        assert_eq!(skipped.len(), 2);
        assert!(skipped[0].reason.contains("column"), "{skipped:?}");
        assert!(skipped[1].reason.contains("row"), "{skipped:?}");
        assert_eq!(skipped[0].what, "Rain");
    }

    #[test]
    fn too_many_steps_is_skipped_with_a_reason() {
        let grids: Vec<Vec<f32>> = (0..242).map(|_| vec![0.0; 4]).collect();
        let f = gfield(FieldQuantity::Rain, (0.0, 1.0), 2, 2, grids);
        let (out, skipped) = from_grib(&[f]);
        assert!(out.is_empty());
        assert!(skipped[0].reason.contains("242"), "{skipped:?}");
    }

    #[test]
    fn infinite_values_become_no_data() {
        let f = gfield(
            FieldQuantity::Rain,
            (0.0, 1.0),
            2,
            2,
            vec![vec![1.0, f32::INFINITY, f32::NEG_INFINITY, 4.0]],
        );
        let (out, _) = from_grib(&[f]);
        assert_eq!(out[0].values[0..2].iter().filter(|v| v.is_nan()).count(), 1);
        assert!(out[0].values.iter().all(|v| !v.is_infinite()));
    }
}
