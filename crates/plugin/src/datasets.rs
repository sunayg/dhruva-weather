// SPDX-License-Identifier: GPL-3.0-or-later
//! Saved forecasts: what is in the data folder, opening a GRIB file, the
//! keep limit and deleting.
//!
//! # Layout
//!
//! ```text
//! datasets/<id>/file.grib    the file as it was (a download, or the opened file)
//! datasets/<id>/grids.bin    its fields, ready to publish (see `grib::grids`)
//! datasets/<id>/index.json   what is in them (written last: a folder without
//!                            one is an unfinished dataset)
//! ```
//!
//! Ids are `file-<8 hex of a hash of the content>` for an opened file.
//! Sizes in "MB" are 1,000,000 bytes.

use crate::grids::{self, PubField, Quantity};
use crate::publish::{self, Clock, FieldSink, Publisher, UnitInfo, Unplaced};
use crate::store::{self, Appender, Store, StoreError};
use dhruva_plugin_sdk::prelude::Value;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const ROOT: &str = "datasets";
/// The biggest file opened at once. The reader needs the file in memory
/// and a second copy while it unpacks; the plugin has 256 MiB.
pub const MAX_FILE_BYTES: u64 = 48 << 20;
/// The most a `.gz` or `.bz2` file may unpack to. The plugin holds the packed
/// file (up to 48 MiB), the unpacked bytes and the fields it reads from them.
pub const GRIB_UNPACK_LIMIT: usize = 64 << 20;
/// How many files may share one short id before the next is refused.
const MAX_SAME_ID: u32 = 9;
/// Bytes in a "MB" of the settings page.
pub const MB: f64 = 1_000_000.0;
const INDEX_VERSION: u32 = 1;

pub fn dir(id: &str) -> String {
    format!("{ROOT}/{id}")
}
pub fn file_path(id: &str) -> String {
    format!("{ROOT}/{id}/file.grib")
}
pub fn grids_path(id: &str) -> String {
    format!("{ROOT}/{id}/grids.bin")
}
pub fn index_path(id: &str) -> String {
    format!("{ROOT}/{id}/index.json")
}

/// A dataset id the plugin may use as a folder name and a field `dataset`.
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// A small stable hash (FNV-1a, 64 bit) of the file's bytes.
#[derive(Debug, Clone, Copy)]
pub struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    pub fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    /// All 64 bits, as 16 hex digits. Kept in the index, to tell two files
    /// with the same short id apart.
    pub fn hex(&self) -> String {
        format!("{:016x}", self.0)
    }

    /// 8 hex digits (the 64 bits folded to 32).
    pub fn short_hex(&self) -> String {
        format!("{:08x}", (self.0 >> 32) as u32 ^ self.0 as u32)
    }

    /// `file-` and 8 hex digits.
    pub fn file_id(&self) -> String {
        format!("file-{}", self.short_hex())
    }
}

/// A message or dataset that could not be used, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bad {
    pub name: String,
    pub reason: String,
}

/// A box in degrees. A west edge above the east edge means it crosses 180°.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub south: f64,
    pub west: f64,
    pub north: f64,
    pub east: f64,
}

/// One field in `grids.bin`: what it is and where its record is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldEntry {
    pub quantity: Quantity,
    pub height_m: Option<f32>,
    pub part: u8,
    pub columns: u32,
    pub rows: u32,
    pub steps: u32,
    pub first_ms: i64,
    pub last_ms: i64,
    pub south: f64,
    pub north: f64,
    pub west: f64,
    pub east: f64,
    /// Where the record starts in `grids.bin`, and how long it is.
    pub offset: u64,
    pub len: u64,
}

/// What a download asked for, kept so Update can ask for it again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedRequest {
    pub area: Area,
    pub days: u32,
    pub step_h: u32,
    /// What was asked besides wind, as the job's `params` argument.
    pub params: String,
}

/// An opened file that cannot be read.
pub const FILE_DAMAGED: &str = "This file is damaged";
/// Nothing of a file can be opened because of a size limit: its advice is
/// what will open.
pub const TOO_MUCH: &str = "Too much in this file. Try a smaller area or fewer days";
/// Part of a file was opened; the rest is over a size limit.
pub const LEFT_OUT: &str = "Some left out: too much in this file. Try a smaller area or fewer days";
/// An opened file with nothing we show.
pub const NO_WEATHER: &str = "No weather in this file that Dhruva can show";

/// Starts the reasons that go on with what the engine said.
pub const READ_FAILED: &str = "Cannot read file";
pub const SAVE_FAILED: &str = "Cannot save";
pub const CHART_REMOVE_FAILED: &str = "Cannot remove from chart";

/// Why the reader (or `grids`) left something out, as far as it matters here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOut {
    /// It is over a size limit.
    ForSize,
    /// A U or a V with no partner. When a limit was also reached, the limit
    /// took the partner.
    HalfPair,
    Other,
}

/// The reader says why only in words. Every match on them is here, with a
/// test that provokes the reader's own words.
pub fn left_out(reason: &str) -> LeftOut {
    const SIZE: [&str; 7] = [
        // the values in all of the file
        "too large to show at once",
        // the points of one grid
        "points, which is too big",
        "output grid would have",
        // the bytes after unpacking
        "once unpacked",
        // one field's points, steps and bytes
        "too many points",
        "time steps; the most",
        "too big to keep",
    ];
    if SIZE.iter().any(|words| reason.contains(words)) {
        LeftOut::ForSize
    } else if reason.starts_with("has no matching ") {
        LeftOut::HalfPair
    } else {
        LeftOut::Other
    }
}

/// `index.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetIndex {
    pub version: u32,
    pub id: String,
    /// The file's name, or the model's.
    pub name: String,
    /// The `source` text the fields are published with (stable per model or
    /// file; the app shows the newest run of each source).
    pub source: String,
    pub model: Option<String>,
    /// The model run, UTC ms (the first valid time if the file does not say).
    pub run_ms: i64,
    pub area: Option<Area>,
    /// The size of `file.grib`.
    pub size_bytes: u64,
    /// A hash of the file's content (16 hex digits); empty if not known.
    #[serde(default)]
    pub hash: String,
    /// When it was saved, UTC ms.
    pub saved_ms: i64,
    /// Messages and fields that could not be used.
    pub skipped: Vec<Bad>,
    /// Parameters in the file that are not shown yet.
    pub not_shown: Vec<String>,
    pub fields: Vec<FieldEntry>,
    /// Downloads only, from 0.2: an opened file and an older index have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<SavedRequest>,
}

/// What `save_dataset` needs besides the fields.
#[derive(Debug, Clone)]
pub struct NewDataset {
    pub id: String,
    pub name: String,
    pub source: String,
    pub model: Option<String>,
    pub run_ms: i64,
    pub saved_ms: i64,
    pub skipped: Vec<Bad>,
    pub not_shown: Vec<String>,
    /// [`Fnv::hex`] of the file.
    pub hash: String,
    pub request: Option<SavedRequest>,
}

/// A dataset on disk with the space it takes (all its files).
#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub index: DatasetIndex,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Listing {
    pub datasets: Vec<Saved>,
    /// Folders that cannot be used, by name.
    pub bad: Vec<Bad>,
    /// Downloads that were cut short and can be resumed: the dataset id and
    /// the parts already there (they are not in `bad`).
    pub partial: Vec<Partial>,
}

/// A download that stopped part-way. Its finished parts are kept.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Partial {
    pub dataset: String,
    pub parts: u32,
    pub bytes: u64,
    /// What was asked; `None` for the parts 0.1 left.
    pub request: Option<Asked>,
}

/// `request.json` in a download's folder, written before its first fetch, so
/// a download the app was killed in can be resumed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Asked {
    pub model: String,
    /// `YYYYMMDDHH`.
    pub run: String,
    /// When it was asked, UTC ms.
    pub asked_ms: i64,
    #[serde(flatten)]
    pub request: SavedRequest,
}

const REQUEST_FILE: &str = "request.json";

pub fn request_path(id: &str) -> String {
    format!("{ROOT}/{id}/{REQUEST_FILE}")
}

/// `datasets/<id>/<n>.grib`: the n-th file of a download.
pub fn part_path(id: &str, n: usize) -> String {
    format!("{ROOT}/{id}/{n}.grib")
}

/// The n of a part file name (`3.grib`).
pub fn part_number(file: &str) -> Option<usize> {
    let n = file.strip_suffix(".grib")?;
    if n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    n.parse().ok()
}

/// The files of one dataset folder.
pub(crate) fn files_of<S: Store>(store: &S, id: &str) -> Result<Vec<(String, u64)>, StoreError> {
    let prefix = format!("{}/", dir(id));
    Ok(store
        .list()?
        .into_iter()
        .filter(|(n, _)| n.starts_with(&prefix))
        .collect())
}

fn remove_files<S: Store>(store: &S, id: &str) {
    if let Ok(files) = files_of(store, id) {
        for (n, _) in files {
            let _ = store.remove(&n);
        }
    }
}

/// The area of a dataset: that of its biggest grid, joined to its eastern
/// part if it crosses 180° (then the west edge is above the east edge).
fn area_of(fields: &[FieldEntry]) -> Option<Area> {
    let a = fields
        .iter()
        .filter(|e| e.part == 0)
        .max_by_key(|e| u64::from(e.columns) * u64::from(e.rows))?;
    let east = fields
        .iter()
        .find(|e| e.part == 1 && e.quantity == a.quantity && e.height_m == a.height_m)
        .map_or(a.east, |e| e.east);
    Some(Area {
        south: a.south,
        west: a.west,
        north: a.north,
        east,
    })
}

/// Writes `grids.bin` one field at a time, so a big file is never held a
/// second time in memory. The dataset is not "saved" until [`finish`]
/// writes its index.
///
/// [`finish`]: DatasetWriter::finish
pub struct DatasetWriter<'a, S: Store> {
    store: &'a S,
    id: String,
    tmp: String,
    ap: Appender<'a, S>,
    entries: Vec<FieldEntry>,
}

impl<'a, S: Store> DatasetWriter<'a, S> {
    pub fn begin(store: &'a S, id: &str) -> Result<Self, StoreError> {
        // A saved copy that is there stays until the new one is complete.
        let tmp = format!("{}/grids.tmp", dir(id));
        let mut ap = Appender::create(store, &tmp)?;
        ap.append(&grids::encode_header(0))?;
        Ok(DatasetWriter {
            store,
            id: id.to_string(),
            tmp,
            ap,
            entries: Vec::new(),
        })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, f: &PubField) -> Result<(), StoreError> {
        let head = grids::record_head(f).map_err(|e| StoreError::Other(e.0))?;
        self.entries.push(FieldEntry {
            quantity: f.quantity,
            height_m: f.height_m,
            part: f.part,
            columns: f.columns,
            rows: f.rows,
            steps: f.steps() as u32,
            first_ms: f.valid_ms.first().copied().unwrap_or(0),
            last_ms: f.valid_ms.last().copied().unwrap_or(0),
            south: f.south,
            north: f.north,
            west: f.west,
            east: f.east,
            offset: self.ap.pos(),
            len: head.len() as u64 + 4 * f.values.len() as u64,
        });
        self.ap.append(&head)?;
        let mut buf = Vec::with_capacity(store::PART);
        for chunk in f.values.chunks(store::PART / 4) {
            buf.clear();
            for v in chunk {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            self.ap.append(&buf)?;
        }
        Ok(())
    }

    /// Writes the index, then puts `grids.bin` and the index in place (the
    /// only steps that need no room), the old ones going only at the end.
    pub fn finish(self, meta: NewDataset, size_bytes: u64) -> Result<DatasetIndex, StoreError> {
        let id = &self.id;
        // The count at the start of the file was a placeholder.
        let count = (self.entries.len() as u32).to_le_bytes();
        self.store.write(&self.tmp, 6, &count)?;
        let run_ms = if meta.run_ms > 0 {
            meta.run_ms
        } else {
            self.entries.iter().map(|e| e.first_ms).min().unwrap_or(0)
        };
        let index = DatasetIndex {
            version: INDEX_VERSION,
            id: id.clone(),
            name: meta.name,
            source: meta.source,
            model: meta.model,
            run_ms,
            area: area_of(&self.entries),
            size_bytes,
            hash: meta.hash,
            saved_ms: meta.saved_ms,
            skipped: meta.skipped,
            not_shown: meta.not_shown,
            fields: self.entries,
            request: meta.request,
        };
        let text =
            serde_json::to_vec_pretty(&index).map_err(|e| StoreError::Other(e.to_string()))?;
        let tmp = format!("{}/index.tmp", dir(id));
        store::write_new(self.store, &tmp, &text)?;
        // Without its index a dataset is unfinished: a crash between these
        // steps leaves nothing that looks saved but wrong.
        let _ = self.store.remove(&index_path(id));
        self.store.rename(&self.tmp, &grids_path(id))?;
        self.store.rename(&tmp, &index_path(id))?;
        Ok(index)
    }
}

/// Takes away what a failed save made. Files that were there before the
/// save are never removed: only the temporary ones, or all of them when the
/// folder is new.
pub(crate) fn discard<S: Store>(store: &S, id: &str, had_files: bool) {
    if had_files {
        for n in ["grids.tmp", "index.tmp"] {
            let _ = store.remove(&format!("{}/{n}", dir(id)));
        }
    } else {
        remove_files(store, id);
    }
}

/// Writes a dataset: the file, then its fields, then the index. If it
/// cannot be finished (no room), what it wrote is taken away again; files
/// that were there before stay.
pub fn save_dataset<S: Store>(
    store: &S,
    meta: NewDataset,
    file_bytes: &[u8],
    fields: &[PubField],
) -> Result<DatasetIndex, StoreError> {
    let id = meta.id.clone();
    let had_files = !files_of(store, &id)?.is_empty();
    let run = || {
        store::write_new(store, &file_path(&id), file_bytes)?;
        let mut w = DatasetWriter::begin(store, &id)?;
        for f in fields {
            w.push(f)?;
        }
        w.finish(meta, file_bytes.len() as u64)
    };
    run().inspect_err(|_| discard(store, &id, had_files))
}

/// What is saved under an id.
#[derive(Debug, Clone, PartialEq)]
pub enum SavedState {
    /// Index, grids and file are all there.
    Complete(Box<DatasetIndex>),
    /// Nothing saved under this id.
    Absent,
    /// Something is there, but it cannot be used (and why).
    Damaged(String),
    /// The store could not say (it is busy, say): nothing is known.
    Unreadable(StoreError),
}

/// Looks at what is saved under an id. A store that cannot answer is
/// `Unreadable`, never taken for "nothing there".
pub fn saved_state<S: Store>(store: &S, id: &str) -> SavedState {
    use SavedState::*;
    match store.size(&index_path(id)) {
        Ok(Some(_)) => {}
        Ok(None) => return Absent,
        Err(e) => return Unreadable(e),
    }
    let bytes = match store::read_all(store, &index_path(id)) {
        Ok(b) => b,
        Err(StoreError::Missing(_)) => return Absent,
        Err(e) => return Unreadable(e),
    };
    let index: DatasetIndex = match serde_json::from_slice(&bytes) {
        Ok(i) => i,
        Err(e) => return Damaged(format!("bad index: {e}")),
    };
    if index.version != INDEX_VERSION || index.id != id || index.fields.is_empty() {
        return Damaged("the index cannot be used".to_string());
    }
    let grids_size = match store.size(&grids_path(id)) {
        Ok(Some(n)) => n,
        Ok(None) => return Damaged("its fields are missing".to_string()),
        Err(e) => return Unreadable(e),
    };
    let end = index
        .fields
        .iter()
        .map(|e| e.offset.saturating_add(e.len))
        .max()
        .unwrap_or(0);
    if end > grids_size {
        return Damaged("its fields are cut short".to_string());
    }
    match store.size(&file_path(id)) {
        Ok(Some(_)) => Complete(Box::new(index)),
        Ok(None) => Damaged("the copy of the file is missing".to_string()),
        Err(e) => Unreadable(e),
    }
}

/// Every saved dataset, and the folders that are not usable.
pub fn list_datasets<S: Store>(store: &S) -> Result<Listing, StoreError> {
    // id -> (bytes, has an index, finished parts of a download, other files)
    let mut folders: BTreeMap<String, (u64, bool, u32, u32)> = BTreeMap::new();
    let mut asked: BTreeSet<String> = BTreeSet::new();
    for (name, size) in store.list()? {
        let Some(rest) = name.strip_prefix("datasets/") else {
            continue;
        };
        let Some((id, file)) = rest.split_once('/') else {
            continue;
        };
        let e = folders.entry(id.to_string()).or_default();
        e.0 += size;
        e.1 |= file == "index.json";
        if file == REQUEST_FILE {
            asked.insert(id.to_string());
        } else if part_number(file).is_some() {
            e.2 += 1;
        } else if !matches!(file, "concat.tmp" | "grids.tmp" | "index.tmp") {
            e.3 += 1;
        }
    }
    let mut out = Listing::default();
    for (id, (bytes, has_index, parts, others)) in folders {
        // A download cut short, or one the app was killed in (which may
        // have got as far as joining the parts).
        let request = asked
            .contains(&id)
            .then(|| store::read_all(store, &request_path(&id)).ok())
            .flatten()
            .and_then(|b| serde_json::from_slice::<Asked>(&b).ok());
        if !has_index && (request.is_some() || (parts > 0 && others == 0)) {
            out.partial.push(Partial {
                dataset: id,
                parts,
                bytes,
                request,
            });
            continue;
        }
        if !has_index {
            out.bad.push(Bad {
                name: id,
                reason: "it was never finished (no index)".to_string(),
            });
            continue;
        }
        let parsed = store::read_all(store, &index_path(&id))
            .map_err(|e| e.to_string())
            .and_then(|b| {
                serde_json::from_slice::<DatasetIndex>(&b).map_err(|e| format!("bad index: {e}"))
            })
            .and_then(|i| {
                if i.version != INDEX_VERSION {
                    Err(format!("index version {} is not known", i.version))
                } else if i.id != id {
                    Err("the index belongs to another forecast".to_string())
                } else {
                    Ok(i)
                }
            });
        match parsed {
            Ok(index) => out.datasets.push(Saved { index, bytes }),
            Err(reason) => out.bad.push(Bad { name: id, reason }),
        }
    }
    Ok(out)
}

/// A dataset the person may delete to make room.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Offer {
    pub dataset: String,
    pub name: String,
    pub size_mb: f64,
    /// It is on the chart now.
    pub on_chart: bool,
}

/// The age of a dataset: its run, or the time it was saved.
fn age_ms(d: &DatasetIndex) -> i64 {
    if d.run_ms > 0 { d.run_ms } else { d.saved_ms }
}

fn mb(bytes: u64) -> f64 {
    (bytes as f64 / MB * 1000.0).round() / 1000.0
}

/// The oldest dataset (not `exclude`), preferring those not on the chart.
/// With `only_unshown` a dataset on the chart is never offered.
pub fn oldest_offer(
    saved: &[Saved],
    on_chart: &BTreeSet<String>,
    exclude: Option<&str>,
    only_unshown: bool,
) -> Option<Offer> {
    let pick = |unshown_only: bool| {
        saved
            .iter()
            .filter(|s| Some(s.index.id.as_str()) != exclude)
            .filter(|s| !unshown_only || !on_chart.contains(&s.index.id))
            .min_by_key(|s| (age_ms(&s.index), s.index.id.clone()))
    };
    let s = pick(true).or_else(|| if only_unshown { None } else { pick(false) })?;
    Some(Offer {
        dataset: s.index.id.clone(),
        name: s.index.name.clone(),
        size_mb: mb(s.bytes),
        on_chart: on_chart.contains(&s.index.id),
    })
}

/// How much is kept, against the limit.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Keep {
    pub used_mb: f64,
    pub limit_mb: f64,
    pub over_limit: bool,
    /// The oldest dataset that is not on the chart, when over the limit.
    pub offer: Option<Offer>,
}

pub fn keep_check(
    saved: &[Saved],
    keep_mb: f64,
    on_chart: &BTreeSet<String>,
    exclude: Option<&str>,
) -> Keep {
    let used: u64 = saved.iter().map(|s| s.bytes).sum();
    let over_limit = used as f64 > keep_mb * MB;
    Keep {
        used_mb: mb(used),
        limit_mb: keep_mb,
        over_limit,
        offer: if over_limit {
            oldest_offer(saved, on_chart, exclude, true)
        } else {
            None
        },
    }
}

/// True when `new` has all that `old` has: every quantity, over all of its
/// area and at least as far ahead.
pub(crate) fn covers(new: &DatasetIndex, old: &DatasetIndex) -> bool {
    // Two runs of one request can differ in the last digits.
    const EPS: f64 = 1e-3;
    old.fields.iter().all(|o| {
        new.fields.iter().any(|n| {
            n.quantity == o.quantity
                && n.height_m == o.height_m
                && n.south <= o.south + EPS
                && n.north >= o.north - EPS
                && n.west <= o.west + EPS
                && n.east >= o.east - EPS
                && n.last_ms >= o.last_ms
        })
    })
}

/// Deletes the older downloads of the same model that `new` has all of. Only
/// for a forecast that is saved and on the chart whole. A file the person
/// opened is never deleted here. One that cannot be deleted stays. Returns
/// the ids deleted.
pub fn replace_older<S: Store, F: FieldSink>(
    store: &S,
    sink: &mut F,
    new: &DatasetIndex,
) -> Vec<String> {
    let Ok(listing) = list_datasets(store) else {
        return Vec::new();
    };
    listing
        .datasets
        .iter()
        .map(|s| &s.index)
        .filter(|old| {
            old.id != new.id
                && old.model.is_some()
                && old.model == new.model
                // An opened file has the hash of its content.
                && old.hash.is_empty()
                && old.run_ms <= new.run_ms
                && covers(new, old)
        })
        .filter(|old| delete_dataset(store, sink, &old.id).is_ok())
        .map(|old| old.id.clone())
        .collect()
}

/// The store would not answer, as when another job is saving.
pub const STILL_SAVING: &str = "Still saving. Try again.";

/// A file the person picked.
pub trait PickedSource {
    fn name(&self) -> String;
    fn size(&self) -> u64;
    fn read(&self, offset: u64, len: u64) -> Result<Vec<u8>, String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Opened,
    Cancelled,
    Failed,
}

/// What the `open-file` job answers, as JSON text (the job value type has no
/// lists). The panel reads it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenResult {
    pub status: Status,
    pub dataset: Option<String>,
    pub name: Option<String>,
    /// What is on the chart now from this file.
    pub on_chart: Vec<UnitInfo>,
    /// Saved with the file, but not on the chart, each with the reason.
    pub not_on_chart: Vec<Unplaced>,
    /// Still to go on the chart (the engine was busy); the plugin does it on
    /// its next calls.
    pub waiting: Vec<UnitInfo>,
    /// Parameters in the file that are not shown yet.
    pub not_shown: Vec<String>,
    /// Messages and fields that could not be used, each named.
    pub bad: Vec<Bad>,
    /// A plain reason, when something did not work or did not fit.
    pub reason: Option<String>,
    /// A dataset the person can delete to make room.
    pub offer: Option<Offer>,
    pub over_keep_limit: bool,
    pub used_mb: f64,
}

impl OpenResult {
    fn new(status: Status, name: Option<String>) -> OpenResult {
        OpenResult {
            status,
            dataset: None,
            name,
            on_chart: Vec::new(),
            not_on_chart: Vec::new(),
            waiting: Vec::new(),
            not_shown: Vec::new(),
            bad: Vec::new(),
            reason: None,
            offer: None,
            over_keep_limit: false,
            used_mb: 0.0,
        }
    }

    pub fn failed(name: Option<String>, reason: impl Into<String>) -> OpenResult {
        let mut r = OpenResult::new(Status::Failed, name);
        r.reason = Some(reason.into());
        r
    }

    /// The person picked nothing.
    pub fn cancelled() -> OpenResult {
        OpenResult::new(Status::Cancelled, None)
    }

    pub fn to_value(&self) -> Value {
        Value::Text(serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string()))
    }
}

/// What `open_file` needs to know.
pub struct OpenCtx<'a> {
    pub keep_mb: f64,
    /// Datasets on the chart now (from start-up and earlier opens).
    pub on_chart: &'a BTreeSet<String>,
    /// UTC ms now.
    pub wall_ms: i64,
}

/// A plain failure to save: no room, with the oldest dataset as the offer.
fn save_failed<S: Store>(
    store: &S,
    e: &StoreError,
    name: &str,
    exclude: Option<&str>,
    ctx: &OpenCtx,
) -> OpenResult {
    let mut r = OpenResult::failed(
        Some(name.to_string()),
        if *e == StoreError::NoRoom {
            "Storage full".to_string()
        } else {
            format!("{SAVE_FAILED}: {e}")
        },
    );
    if *e == StoreError::NoRoom
        && let Ok(l) = list_datasets(store)
    {
        r.offer = oldest_offer(&l.datasets, ctx.on_chart, exclude, false);
    }
    r
}

/// Opens a GRIB file: keeps a copy, saves its fields and puts them on the
/// chart. Always answers with a result; a problem is in `reason`.
///
/// Fields that could not go on the chart because the engine was busy are
/// left in `backlog` (with the datasets put on the chart so far), which the
/// plugin keeps working on in its later calls.
///
/// Memory: the file is read once and held while it is hashed, copied and
/// decoded, then given up; the fields are converted, written to `grids.bin`
/// and dropped one group at a time; each is put on the chart straight from
/// storage (see `publish.rs`).
///
/// Nothing that was saved before is removed: a save that fails takes away
/// only what it wrote itself.
pub fn open_file<S: Store, F: FieldSink>(
    store: &S,
    sink: &mut F,
    clock: &dyn Clock,
    src: &dyn PickedSource,
    ctx: &OpenCtx,
    backlog: &mut Publisher,
    progress: &dyn Fn(&str),
) -> OpenResult {
    let name = src.name();
    let some_name = Some(name.clone());
    let size = src.size();
    if size == 0 {
        return OpenResult::failed(some_name, FILE_DAMAGED);
    }
    if size > MAX_FILE_BYTES {
        return OpenResult::failed(
            some_name,
            format!("File too big (up to {} MB)", MAX_FILE_BYTES >> 20),
        );
    }
    progress("Reading the file");
    let incoming = format!("{ROOT}/incoming/file.grib");
    let cleanup_incoming = || {
        let _ = store.remove(&incoming);
    };
    let mut bytes: Vec<u8> = Vec::new();
    let mut hash = Fnv::default();
    while (bytes.len() as u64) < size {
        let want = (size - bytes.len() as u64).min(store::PART as u64);
        let chunk = match src.read(bytes.len() as u64, want) {
            Ok(b) if !b.is_empty() => b,
            Ok(_) => return OpenResult::failed(some_name, FILE_DAMAGED),
            Err(e) => {
                return OpenResult::failed(some_name, format!("{READ_FAILED}: {e}"));
            }
        };
        hash.update(&chunk);
        bytes.extend_from_slice(&chunk);
    }
    let hash_hex = hash.hex();

    // Which id: the short id of the content, or the next free one if another
    // file has it. The same file again finds its own copy.
    let base = hash.file_id();
    let mut chosen: Option<(String, Option<Box<DatasetIndex>>)> = None;
    for n in 1..=MAX_SAME_ID {
        let id = if n == 1 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        match saved_state(store, &id) {
            SavedState::Complete(i) if i.hash == hash_hex && i.size_bytes == size => {
                chosen = Some((id, Some(i)));
                break;
            }
            SavedState::Complete(_) => continue,
            SavedState::Absent | SavedState::Damaged(_) => {
                chosen = Some((id, None));
                break;
            }
            SavedState::Unreadable(_) => {
                return OpenResult::failed(some_name, STILL_SAVING.to_string());
            }
        }
    }
    let Some((id, saved)) = chosen else {
        return OpenResult::failed(some_name, "Too many similar forecasts saved");
    };
    let had_files = match files_of(store, &id) {
        Ok(f) => !f.is_empty(),
        Err(_) => {
            return OpenResult::failed(some_name, STILL_SAVING);
        }
    };

    let (index, bad, not_shown) = if let Some(index) = saved {
        // The same file again: what is saved is all there, so use it.
        drop(bytes);
        let (bad, not_shown) = (index.skipped.clone(), index.not_shown.clone());
        (*index, bad, not_shown)
    } else {
        // A copy of the file, written under a temporary name; it is moved
        // into place once the fields are saved.
        let copied = Appender::create(store, &incoming)
            .and_then(|mut copy| bytes.chunks(store::PART).try_for_each(|c| copy.append(c)));
        if let Err(e) = copied {
            cleanup_incoming();
            return save_failed(store, &e, &name, None, ctx);
        }
        progress("Reading the forecast");
        let read = grib::read_file_with_limit(&bytes, GRIB_UNPACK_LIMIT);
        drop(bytes);
        let grib::FileResult {
            fields,
            skipped,
            not_shown,
            model,
            run_ms,
        } = read;
        let mut bad: Vec<Bad> = skipped
            .iter()
            .map(|e| {
                let name = if e.reason.starts_with("the file cannot be opened") {
                    name.clone()
                } else {
                    format!("message {}", e.index + 1)
                };
                Bad {
                    name,
                    reason: e.reason.clone(),
                }
            })
            .collect();

        // Messages that could not be read, as against none that are shown.
        let damaged = !skipped.is_empty() || (bad.is_empty() && not_shown.is_empty());

        progress("Saving a copy");
        let fail_store = |e: StoreError| {
            cleanup_incoming();
            discard(store, &id, had_files);
            save_failed(store, &e, &name, Some(&id), ctx)
        };
        let mut writer = match DatasetWriter::begin(store, &id) {
            Ok(w) => w,
            Err(e) => return fail_store(e),
        };
        let mut skipped_fields = Vec::new();
        if let Err(e) = grids::convert(fields, &mut skipped_fields, |p| writer.push(&p)) {
            return fail_store(e);
        }
        bad.extend(skipped_fields.into_iter().map(|s| Bad {
            name: s.what,
            reason: s.reason,
        }));
        if writer.is_empty() {
            cleanup_incoming();
            discard(store, &id, had_files);
            if bad.is_empty() && not_shown.is_empty() {
                bad.push(Bad {
                    name: name.clone(),
                    reason: "no GRIB messages were found in it".to_string(),
                });
            }
            // A limit explains the rest: what it cut short looks damaged.
            let too_much = bad.iter().any(|b| left_out(&b.reason) == LeftOut::ForSize);
            let why = if too_much {
                bad.clear();
                TOO_MUCH
            } else if damaged {
                FILE_DAMAGED
            } else {
                NO_WEATHER
            };
            let mut r = OpenResult::failed(some_name, why);
            r.bad = bad;
            r.not_shown = not_shown;
            return r;
        }
        let meta = NewDataset {
            id: id.clone(),
            name: name.clone(),
            source: name.chars().take(100).collect(),
            model,
            run_ms,
            saved_ms: ctx.wall_ms,
            skipped: bad.clone(),
            not_shown: not_shown.clone(),
            hash: hash_hex,
            request: None,
        };
        let saved = store
            .rename(&incoming, &file_path(&id))
            .and_then(|()| writer.finish(meta, size));
        match saved {
            Ok(index) => (index, bad, not_shown),
            Err(e) => return fail_store(e),
        }
    };

    progress("Putting it on the chart");
    let put = put_on_chart(
        store,
        sink,
        clock,
        &index,
        ctx.on_chart,
        ctx.keep_mb,
        backlog,
    );

    let mut r = OpenResult::new(Status::Opened, some_name);
    r.dataset = Some(id.clone());
    r.on_chart = put.on_chart;
    r.not_on_chart = put.not_on_chart;
    r.waiting = put.waiting;
    r.not_shown = not_shown;
    r.bad = bad;
    r.bad.extend(put.bad);
    r.reason = put.reason;
    r.over_keep_limit = put.over_keep_limit;
    r.used_mb = put.used_mb;
    r.offer = put.offer;
    r
}

/// What happened when a saved dataset was put on the chart.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PutOnChart {
    /// On the chart now.
    pub on_chart: Vec<UnitInfo>,
    /// Saved, but not on the chart, each with the reason.
    pub not_on_chart: Vec<Unplaced>,
    /// Still to go on the chart (the engine was busy).
    pub waiting: Vec<UnitInfo>,
    /// Saved fields that could not be read.
    pub bad: Vec<Bad>,
    /// A plain reason, when not all of it is on the chart.
    pub reason: Option<String>,
    pub over_keep_limit: bool,
    pub used_mb: f64,
    /// A dataset the person can delete to make room.
    pub offer: Option<Offer>,
}

/// Puts a saved dataset on the chart, as a file just opened or a forecast
/// just downloaded. Fields that were not placed because the engine was busy
/// stay in `backlog`. Nothing is removed from the chart or from the folder.
pub fn put_on_chart<S: Store, F: FieldSink>(
    store: &S,
    sink: &mut F,
    clock: &dyn Clock,
    index: &DatasetIndex,
    on_chart: &BTreeSet<String>,
    keep_mb: f64,
    backlog: &mut Publisher,
) -> PutOnChart {
    let id = &index.id;
    let units = publish::plan_units(std::slice::from_ref(index));
    let mut local = Publisher::new(units);
    let report = local.step(store, sink, clock, u64::MAX);
    let waiting = local.waiting_of(id);
    // What the engine was too busy for stays in the plugin's backlog, and
    // what went on the chart is remembered there.
    backlog.absorb(local);

    let mut r = PutOnChart {
        on_chart: report.published,
        not_on_chart: report.not_on_chart,
        waiting,
        bad: report.bad,
        ..PutOnChart::default()
    };
    if report.full {
        r.reason = Some("Saved, not on chart".to_string());
    } else if !r.not_on_chart.is_empty() {
        r.reason = Some("Some not shown".to_string());
    } else if !r.waiting.is_empty() {
        r.reason = Some("Still loading the rest".to_string());
    }
    if let Ok(l) = list_datasets(store) {
        let mut shown = on_chart.clone();
        if !r.on_chart.is_empty() {
            shown.insert(id.clone());
        }
        let keep = keep_check(&l.datasets, keep_mb, &shown, Some(id));
        r.over_keep_limit = keep.over_limit;
        r.used_mb = keep.used_mb;
        r.offer = if report.full {
            oldest_offer(&l.datasets, &shown, Some(id), false)
        } else {
            keep.offer
        };
    }
    r
}

/// What `delete-dataset` answers.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeleteResult {
    pub dataset: String,
    pub name: Option<String>,
    pub freed_mb: f64,
}

impl DeleteResult {
    pub fn to_value(&self) -> Value {
        Value::Text(serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string()))
    }
}

/// Takes a dataset off the chart and deletes its files.
pub fn delete_dataset<S: Store, F: FieldSink>(
    store: &S,
    sink: &mut F,
    id: &str,
) -> Result<DeleteResult, String> {
    if !is_valid_id(id) {
        return Err("Unknown forecast".to_string());
    }
    let files = files_of(store, id).map_err(|e| e.to_string())?;
    if files.is_empty() {
        return Err("No such forecast".to_string());
    }
    let name = list_datasets(store)
        .ok()
        .and_then(|l| l.datasets.into_iter().find(|s| s.index.id == id))
        .map(|s| s.index.name);
    // Off the chart first: if that fails nothing is deleted.
    sink.remove_dataset(id)
        .map_err(|e| format!("{CHART_REMOVE_FAILED}: {e:?}"))?;
    let mut freed = 0;
    for (n, size) in files {
        store.remove(&n).map_err(|e| e.to_string())?;
        freed += size;
    }
    Ok(DeleteResult {
        dataset: id.to_string(),
        name,
        freed_mb: mb(freed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    const T0: i64 = 1_797_811_200_000;
    const H: i64 = 3_600_000;

    fn testdata(name: &str) -> Vec<u8> {
        let p = format!("{}/../../testdata/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
    }

    struct MemSource {
        name: String,
        bytes: Vec<u8>,
    }

    impl PickedSource for MemSource {
        fn name(&self) -> String {
            self.name.clone()
        }
        fn size(&self) -> u64 {
            self.bytes.len() as u64
        }
        fn read(&self, offset: u64, len: u64) -> Result<Vec<u8>, String> {
            assert!(len <= (1 << 20), "a read over 1 MiB");
            let from = (offset as usize).min(self.bytes.len());
            let to = (from + len as usize).min(self.bytes.len());
            Ok(self.bytes[from..to].to_vec())
        }
    }

    fn src(name: &str, bytes: Vec<u8>) -> MemSource {
        MemSource {
            name: name.to_string(),
            bytes,
        }
    }

    fn open(
        store: &MemStore,
        sink: &mut FakeSink,
        s: &MemSource,
        on_chart: &BTreeSet<String>,
        keep_mb: f64,
    ) -> OpenResult {
        let ctx = OpenCtx {
            keep_mb,
            on_chart,
            wall_ms: T0 + 99 * H,
        };
        open_file(
            store,
            sink,
            &FakeClock::default(),
            s,
            &ctx,
            &mut Publisher::default(),
            &|_| {},
        )
    }

    fn labels(r: &OpenResult) -> Vec<String> {
        r.on_chart.iter().map(|u| u.label.clone()).collect()
    }

    #[test]
    fn ids_are_stable_for_the_same_content() {
        let hash = |b: &[u8]| {
            let mut h = Fnv::default();
            h.update(b);
            h.file_id()
        };
        let a = hash(b"GRIB one");
        assert_eq!(a, hash(b"GRIB one"));
        assert_ne!(a, hash(b"GRIB two"));
        // Hashing in pieces gives the same id.
        let mut h = Fnv::default();
        h.update(b"GRIB ");
        h.update(b"one");
        assert_eq!(h.file_id(), a);
        assert!(a.starts_with("file-") && a.len() == 13, "{a}");
        assert!(is_valid_id(&a));
        for bad in ["", ".x", "a/b", "a b", &"x".repeat(65), "..", "ü"] {
            assert!(!is_valid_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_saved_dataset_lists_with_its_index_and_size() {
        let store = MemStore::default();
        let mut f = pub_field(Quantity::Wind, 3, 2, 2, T0);
        f.height_m = Some(10.0);
        let idx = put(
            &store,
            "ds1",
            "GFS 0.25",
            T0,
            vec![f, pub_field(Quantity::Rain, 3, 2, 2, T0)],
        );
        assert_eq!(idx.fields.len(), 2);
        assert_eq!(idx.source, "GFS 0.25");
        assert_eq!(idx.size_bytes, 12);
        let area = idx.area.expect("an area");
        assert_eq!(
            (area.south, area.west, area.north, area.east),
            (40.0, -10.0, 50.0, 0.0)
        );
        let l = list_datasets(&store).unwrap();
        assert!(l.bad.is_empty());
        assert_eq!(l.datasets.len(), 1);
        assert_eq!(l.datasets[0].index, idx);
        let total: u64 = store.list().unwrap().iter().map(|f| f.1).sum();
        assert_eq!(l.datasets[0].bytes, total);
        // The field records are where the index says.
        let e = &idx.fields[0];
        let rec = store::read_range(&store, &grids_path("ds1"), e.offset, e.len).unwrap();
        let back = grids::decode_record(&rec).unwrap();
        assert_eq!(back.quantity, Quantity::Wind);
        assert_eq!((e.first_ms, e.last_ms, e.steps), (T0, T0 + H, 2));
        // index.json is plain JSON with the facts the panel needs.
        let text = store::read_all(&store, &index_path("ds1")).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&text).unwrap();
        for key in [
            "name",
            "run_ms",
            "area",
            "size_bytes",
            "saved_ms",
            "skipped",
            "not_shown",
        ] {
            assert!(v.get(key).is_some(), "index.json has {key}");
        }
    }

    #[test]
    fn an_unfinished_or_damaged_folder_is_named_not_fatal() {
        let store = MemStore::default();
        put(
            &store,
            "good",
            "GFS",
            T0,
            vec![pub_field(Quantity::Wind, 3, 2, 1, T0)],
        );
        // Copying stopped before the index was written.
        store::write_new(&store, "datasets/half/file.grib", b"GRIB").unwrap();
        // A damaged index.
        store::write_new(&store, "datasets/broken/index.json", b"{ not json").unwrap();
        let l = list_datasets(&store).unwrap();
        assert_eq!(l.datasets.len(), 1);
        let mut names: Vec<_> = l.bad.iter().map(|b| b.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["broken", "half"]);
        assert!(l.bad.iter().all(|b| !b.reason.is_empty()));
    }

    #[test]
    fn open_file_publishes_wind_and_pressure() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let r = open(
            &store,
            &mut sink,
            &src("gfs-biscay.grb2", testdata("nomads_gfs_f024_10x10.grb2")),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.status, Status::Opened, "{:?}", r.reason);
        let id = r.dataset.clone().unwrap();
        assert!(id.starts_with("file-"));
        assert_eq!(r.name.as_deref(), Some("gfs-biscay.grb2"));
        let l = labels(&r);
        assert!(l.contains(&"Wind".to_string()), "{l:?}");
        assert!(l.contains(&"Pressure".to_string()), "{l:?}");
        assert!(r.bad.is_empty(), "{:?}", r.bad);
        assert_eq!(sink.datasets(), std::slice::from_ref(&id));
        for m in sink.of_dataset(&id) {
            assert_eq!(m.source, "gfs-biscay.grb2", "the source is the file name");
            assert!(m.run_time_ms > 0);
        }
        // A copy of the file is kept, with its index.
        assert_eq!(
            store.size(&file_path(&id)).unwrap(),
            Some(testdata("nomads_gfs_f024_10x10.grb2").len() as u64)
        );
        assert!(store.size(&index_path(&id)).unwrap().is_some());
        assert!(!r.over_keep_limit);
    }

    #[test]
    fn file_with_bad_messages_loads_good_and_names_bad() {
        // The good file, then a copy with its pressure message changed to a
        // PNG-packed one (data representation template 5.41).
        let good = testdata("nomads_gfs_f024_10x10.grb2");
        let mut bytes = good.clone();
        let mut damaged = good.clone();
        let mut at = 0;
        let mut patched = 0;
        while at + 16 <= damaged.len() && &damaged[at..at + 4] == b"GRIB" {
            let len = u64::from_be_bytes(damaged[at + 8..at + 16].try_into().unwrap()) as usize;
            let mut s = at + 16;
            while s + 5 <= at + len - 4 {
                let sl = u32::from_be_bytes(damaged[s..s + 4].try_into().unwrap()) as usize;
                if damaged[s + 4] == 5 {
                    damaged[s + 9..s + 11].copy_from_slice(&41u16.to_be_bytes());
                    patched += 1;
                }
                s += sl;
            }
            at += len;
        }
        assert_eq!(patched, 5, "every message of the fixture is patched");
        // Keep the first message good, damage the rest: the first has the
        // pressure.
        let first = u64::from_be_bytes(good[8..16].try_into().unwrap()) as usize;
        bytes.truncate(first);
        bytes.extend_from_slice(&damaged[first..]);
        // And a cut-off message at the end.
        bytes.extend_from_slice(&good[..40]);

        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let r = open(
            &store,
            &mut sink,
            &src("mixed.grb2", bytes),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.status, Status::Opened, "{:?}", r.reason);
        assert_eq!(labels(&r), ["Pressure"], "the good message loads");
        assert!(r.bad.len() >= 4, "each bad message is named: {:?}", r.bad);
        assert!(
            r.bad
                .iter()
                .any(|b| b.name == "message 2" && b.reason.contains("PNG")),
            "{:?}",
            r.bad
        );
        assert!(
            r.bad.iter().all(|b| b.name.starts_with("message ")),
            "{:?}",
            r.bad
        );
        assert_eq!(sink.of_dataset(r.dataset.as_deref().unwrap()).len(), 1);
    }

    #[test]
    fn what_is_in_the_file_but_not_shown_is_listed() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let r = open(
            &store,
            &mut sink,
            &src("ecmwf.grb2", testdata("bosun_ecmwf0p25_ccsds_small.grb2")),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.status, Status::Opened, "{:?}", r.reason);
        assert!(!r.not_shown.is_empty(), "temperature, CAPE and others");
        assert!(r.not_shown.len() < 40);
        let id = r.dataset.clone().unwrap();
        let l = list_datasets(&store).unwrap();
        assert_eq!(l.datasets[0].index.not_shown, r.not_shown);
        assert_eq!(l.datasets[0].index.id, id);
    }

    #[test]
    fn opening_the_same_file_twice_replaces_its_fields() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let bytes = testdata("nomads_gfs_f024_10x10.grb2");
        let a = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes.clone()),
            &BTreeSet::new(),
            200.0,
        );
        let n = sink.fields.len();
        let b = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(a.dataset, b.dataset, "the same content has the same id");
        assert_eq!(sink.fields.len(), n, "no second copy on the chart");
        assert_eq!(b.status, Status::Opened);
        assert_eq!(list_datasets(&store).unwrap().datasets.len(), 1);
    }

    #[test]
    fn reopening_a_saved_file_with_no_room_keeps_the_saved_copy() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let bytes = testdata("nomads_gfs_f024_10x10.grb2");
        let a = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes.clone()),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(a.status, Status::Opened);
        let before = store.files.borrow().clone();
        // Not a byte of room left, then the same file again.
        store.quota.set(Some(store.used()));
        let b = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(b.status, Status::Opened, "{:?}", b.reason);
        assert_eq!(b.dataset, a.dataset);
        assert_eq!(*store.files.borrow(), before, "the saved copy is untouched");
        assert!(!b.on_chart.is_empty(), "and it is on the chart");
        assert_eq!(b.not_shown, a.not_shown);
    }

    /// The files of the store as they are now, to compare later.
    fn snapshot(store: &MemStore) -> BTreeMap<String, Vec<u8>> {
        store.files.borrow().clone()
    }

    #[test]
    fn a_store_that_cannot_be_read_does_not_cost_a_saved_forecast() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let bytes = testdata("nomads_gfs_f024_10x10.grb2");
        let a = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes.clone()),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(a.status, Status::Opened);
        let before = snapshot(&store);
        // A busy answer while its size is looked at, and no room to save again.
        *store.fail_size.borrow_mut() = Some(("grids.bin".to_string(), StoreError::Busy));
        store.quota.set(Some(store.used()));
        let b = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(b.status, Status::Failed, "{b:?}");
        assert!(
            b.reason
                .as_deref()
                .unwrap()
                .contains("Still saving. Try again."),
            "{b:?}"
        );
        *store.fail_size.borrow_mut() = None;
        assert_eq!(snapshot(&store), before, "nothing was touched");
    }

    #[test]
    fn a_damaged_saved_forecast_survives_a_save_that_has_no_room() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let bytes = testdata("nomads_gfs_f024_10x10.grb2");
        let a = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes.clone()),
            &BTreeSet::new(),
            200.0,
        );
        let id = a.dataset.clone().unwrap();
        // The grids file is cut short: the saved forecast cannot be used.
        let grids = grids_path(&id);
        let n = store.files.borrow()[&grids].len();
        store.set_size(&grids, (n / 2) as u64).unwrap();
        let before = snapshot(&store);
        store.quota.set(Some(store.used()));
        let b = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes.clone()),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(b.status, Status::Failed, "{b:?}");
        assert_eq!(
            snapshot(&store),
            before,
            "the old files are all still there"
        );
        // With room it is made good again.
        store.quota.set(None);
        let c = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(c.status, Status::Opened, "{c:?}");
        assert_eq!(c.dataset.as_deref(), Some(id.as_str()));
        assert!(matches!(saved_state(&store, &id), SavedState::Complete(_)));
    }

    #[test]
    fn a_file_with_the_same_short_id_but_other_content_gets_its_own_copy() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let bytes = testdata("nomads_gfs_f024_10x10.grb2");
        let mut h = Fnv::default();
        h.update(&bytes);
        let id = h.file_id();
        // Another file saved under this id (a clash of the short hash).
        let other = put(
            &store,
            &id,
            "other.grb2",
            T0,
            vec![pub_field(Quantity::Wind, 4, 4, 2, T0)],
        );
        let before = snapshot(&store);
        let r = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes.clone()),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.status, Status::Opened, "{r:?}");
        let got = r.dataset.clone().unwrap();
        assert_eq!(got, format!("{id}-2"));
        assert!(is_valid_id(&got));
        for (n, b) in &before {
            assert_eq!(&snapshot(&store)[n], b, "{n} of the other one is untouched");
        }
        assert_eq!(
            sink.of_dataset(&got).len(),
            2.max(sink.of_dataset(&got).len())
        );
        assert!(
            sink.of_dataset(&id).is_empty(),
            "the other one is not shown"
        );
        assert_eq!(other.id, id);
        // The same file again finds its own copy.
        let again = open(
            &store,
            &mut sink,
            &src("a.grb2", bytes),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(again.dataset.as_deref(), Some(got.as_str()));
        assert_eq!(list_datasets(&store).unwrap().datasets.len(), 2);
    }

    #[test]
    fn a_busy_store_while_opening_leaves_the_rest_in_the_backlog() {
        let store = MemStore::default();
        let bytes = testdata("nomads_gfs_f024_10x10.grb2");
        // The first field goes, then the engine says busy.
        let mut sink = FakeSink {
            busy_after: Some(1),
            ..FakeSink::default()
        };
        let none = BTreeSet::new();
        let ctx = OpenCtx {
            keep_mb: 200.0,
            on_chart: &none,
            wall_ms: T0,
        };
        let mut backlog = Publisher::default();
        let r = open_file(
            &store,
            &mut sink,
            &FakeClock::default(),
            &src("a.grb2", bytes),
            &ctx,
            &mut backlog,
            &|_| {},
        );
        assert_eq!(r.status, Status::Opened, "{r:?}");
        assert_eq!(r.on_chart.len(), 1, "{r:?}");
        assert!(!r.waiting.is_empty(), "the rest is named: {r:?}");
        assert_eq!(r.reason.as_deref(), Some("Still loading the rest"), "{r:?}");
        assert_eq!(backlog.remaining(), r.waiting.len());
        assert!(
            backlog
                .shown_datasets()
                .contains(r.dataset.as_deref().unwrap())
        );
        // The next call puts it on the chart.
        let rep = backlog.step(&store, &mut sink, &FakeClock::default(), u64::MAX);
        assert_eq!(rep.published.len(), r.waiting.len());
        assert_eq!(backlog.remaining(), 0);
    }

    #[test]
    fn a_zip_that_unpacks_past_the_limit_is_too_much() {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(&vec![0u8; GRIB_UNPACK_LIMIT + 1]).unwrap();
        let gz = e.finish().unwrap();
        assert!(gz.len() < MAX_FILE_BYTES as usize);
        let store = MemStore::default();
        let r = open(
            &store,
            &mut FakeSink::default(),
            &src("zeros.grb2.gz", gz),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.status, Status::Failed, "{r:?}");
        assert_eq!(r.reason.as_deref(), Some(TOO_MUCH), "{r:?}");
        assert!(r.bad.is_empty(), "{r:?}");
        assert!(
            store.names().is_empty(),
            "nothing is kept: {:?}",
            store.names()
        );
    }

    /// 10 m wind over the world at 0.25 degrees: 1,038,240 points, two
    /// messages a step. Constant, so the file is a few kilobytes.
    fn world_wind(steps: u32) -> Vec<crate::grib_common::Msg> {
        use crate::grib_common::Msg;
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

    /// A message with a packing the reader does not take.
    fn broken() -> crate::grib_common::Msg {
        let mut m = crate::grib_common::Msg::new(0, 3, 1, 0, vec![1.0; 6]).at_level(101, 0);
        m.packing = 41;
        m
    }

    /// Opens `msgs` and checks that nothing of it was kept.
    fn refused(msgs: &[crate::grib_common::Msg]) -> OpenResult {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let bytes = crate::grib_common::file(msgs);
        let r = open(
            &store,
            &mut sink,
            &src("big.grb2", bytes),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.status, Status::Failed);
        assert!(store.names().is_empty(), "{:?}", store.names());
        assert!(sink.fields.is_empty());
        r
    }

    #[test]
    fn more_values_than_the_reader_keeps_is_too_much_not_damage() {
        // 13 steps: 27 million values.
        let r = refused(&world_wind(13));
        assert_eq!(r.reason.as_deref(), Some(TOO_MUCH), "{r:?}");
        assert!(r.bad.is_empty(), "no message numbers: {:?}", r.bad);
    }

    #[test]
    fn a_field_too_big_to_keep_is_too_much_not_damage() {
        // 11 steps: under the reader's limit, but 91 MB of wind.
        let r = refused(&world_wind(11));
        assert_eq!(r.reason.as_deref(), Some(TOO_MUCH), "{r:?}");
        assert!(r.bad.is_empty(), "{:?}", r.bad);
    }

    #[test]
    fn a_file_both_damaged_and_too_large_is_too_much() {
        let mut msgs = vec![broken()];
        msgs.extend(world_wind(13));
        let r = refused(&msgs);
        assert_eq!(r.reason.as_deref(), Some(TOO_MUCH), "{r:?}");
        assert!(r.bad.is_empty(), "{:?}", r.bad);
        // The damage alone is still damage.
        let r = refused(&[broken()]);
        assert_eq!(r.reason.as_deref(), Some(FILE_DAMAGED), "{r:?}");
        assert!(!r.bad.is_empty());
    }

    #[test]
    fn what_fits_of_a_too_large_file_is_opened() {
        use crate::grib_common::Msg;
        let mut msgs = vec![Msg::new(0, 3, 1, 0, vec![1.0; 6]).at_level(101, 0)];
        msgs.extend(world_wind(13));
        let store = MemStore::default();
        let r = open(
            &store,
            &mut FakeSink::default(),
            &src("big.grb2", crate::grib_common::file(&msgs)),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.status, Status::Opened, "{r:?}");
        assert_eq!(r.on_chart.len(), 1, "{r:?}");
        // The wind is there to say why it is not on the chart.
        assert!(
            r.bad
                .iter()
                .any(|b| left_out(&b.reason) == LeftOut::ForSize),
            "{:?}",
            r.bad
        );
    }

    /// The reader says why only in words: these are its own words, so a
    /// changed text fails here.
    #[test]
    fn the_readers_reasons_are_told_apart() {
        use crate::grib_common::{Msg, file};
        let reasons = |msgs: &[Msg]| -> Vec<String> {
            let r = grib::read_file(&file(msgs));
            r.skipped.into_iter().map(|e| e.reason).collect()
        };
        let made = |msgs: &[Msg]| -> Vec<String> {
            let (_, skipped) = grids::from_grib(&grib::read_file(&file(msgs)).fields);
            skipped.into_iter().map(|s| s.reason).collect()
        };
        let one = |reasons: Vec<String>, want: LeftOut| {
            assert!(!reasons.is_empty(), "nothing was said for {want:?}");
            for r in reasons {
                assert_eq!(left_out(&r), want, "{r}");
            }
        };

        // The values of the whole file; the U left without its V.
        let said = reasons(&world_wind(12));
        for want in [LeftOut::ForSize, LeftOut::HalfPair] {
            assert!(said.iter().any(|r| left_out(r) == want), "{said:?}");
        }
        assert!(said.iter().all(|r| left_out(r) != LeftOut::Other));
        // One grid over the reader's points.
        let huge = Msg::u(0, Vec::new())
            .grid(10_000, 5_001, -50.0, 0.0, 50.0, 99.99)
            .constant(1.0);
        one(reasons(&[huge]), LeftOut::ForSize);
        // Unpacked.
        let r = grib::read_file_with_limit(&file(&world_wind(1)), 10);
        one(
            r.skipped.into_iter().map(|e| e.reason).collect(),
            LeftOut::ForSize,
        );
        // The bytes of one field.
        one(made(&world_wind(6)), LeftOut::ForSize);
        // The points of one field.
        let wide = Msg::new(0, 3, 1, 0, Vec::new())
            .at_level(101, 0)
            .grid(2_001, 2_000, -50.0, 0.0, 50.0, 100.0)
            .constant(1.0);
        one(made(&[wide]), LeftOut::ForSize);
        // The time steps of one field.
        let long: Vec<Msg> = (0..242)
            .map(|h| Msg::new(0, 3, 1, h, vec![1.0; 6]).at_level(101, 0))
            .collect();
        one(made(&long), LeftOut::ForSize);
        // A Gaussian grid whose regular form is too big: two rows, one
        // very long and one of a single point.
        let long_row = 25_000_001;
        let grid = grib::GridDef::Gaussian {
            ni: 0,
            nj: 2,
            lat1: 35.264_389_682_754_654,
            lon1: 0.0,
            lat2: -35.264_389_682_754_654,
            lon2: 359.0,
            di: 0.0,
            n: 1,
            scan: 0,
            pl: Some(vec![long_row, 1]),
        };
        let values = vec![0.0; long_row as usize + 1];
        one(
            vec![grib::gaussian_to_latlon(&grid, &values).unwrap_err()],
            LeftOut::ForSize,
        );
        // Damage is none of these.
        one(reasons(&[broken()]), LeftOut::Other);
    }

    #[test]
    fn a_file_with_nothing_usable_is_not_kept() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let r = open(
            &store,
            &mut sink,
            &src("notes.grb", b"this is not a grib file".to_vec()),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.status, Status::Failed);
        assert!(r.reason.as_deref() == Some(FILE_DAMAGED), "{:?}", r.reason);
        assert!(!r.bad.is_empty(), "named: {:?}", r.bad);
        assert!(store.names().is_empty(), "{:?}", store.names());
        assert!(sink.fields.is_empty());
    }

    #[test]
    fn a_good_file_with_nothing_we_show_says_so() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        // Air temperature only.
        let bytes =
            crate::grib_common::file(&[crate::grib_common::Msg::new(0, 0, 0, 0, vec![280.0; 6])]);
        let r = open(
            &store,
            &mut sink,
            &src("temp.grb2", bytes),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.reason.as_deref(), Some(NO_WEATHER), "{r:?}");
    }

    #[test]
    fn an_empty_or_huge_file_is_refused_with_a_reason() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let r = open(
            &store,
            &mut sink,
            &src("e.grb", Vec::new()),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.status, Status::Failed);
        assert_eq!(r.reason.as_deref(), Some(FILE_DAMAGED));
        struct Huge;
        impl PickedSource for Huge {
            fn name(&self) -> String {
                "huge.grb2".into()
            }
            fn size(&self) -> u64 {
                MAX_FILE_BYTES + 1
            }
            fn read(&self, _: u64, _: u64) -> Result<Vec<u8>, String> {
                panic!("a file over the limit is not read")
            }
        }
        let ctx = OpenCtx {
            keep_mb: 200.0,
            on_chart: &BTreeSet::new(),
            wall_ms: 1,
        };
        let r = open_file(
            &store,
            &mut sink,
            &FakeClock::default(),
            &Huge,
            &ctx,
            &mut Publisher::default(),
            &|_| {},
        );
        assert_eq!(r.status, Status::Failed);
        assert!(r.reason.unwrap().contains("48 MB"));
    }

    fn three(store: &MemStore) {
        // Oldest first by run; sizes about the same.
        put(
            store,
            "oldest",
            "A",
            T0,
            vec![pub_field(Quantity::Wind, 30, 30, 2, T0)],
        );
        put(
            store,
            "middle",
            "B",
            T0 + H,
            vec![pub_field(Quantity::Wind, 30, 30, 2, T0)],
        );
        put(
            store,
            "newest",
            "C",
            T0 + 2 * H,
            vec![pub_field(Quantity::Wind, 30, 30, 2, T0)],
        );
    }

    #[test]
    fn over_keep_limit_offers_oldest_never_shown() {
        let store = MemStore::default();
        three(&store);
        let saved = list_datasets(&store).unwrap().datasets;
        // The oldest is on the chart; the middle one never was.
        let shown: BTreeSet<String> = ["oldest".to_string(), "newest".to_string()].into();
        let k = keep_check(&saved, 0.001, &shown, None);
        assert!(k.over_limit);
        let o = k.offer.expect("an offer");
        assert_eq!(o.dataset, "middle");
        assert_eq!(o.name, "B");
        assert!(!o.on_chart);
        assert!(o.size_mb > 0.0);
        // Nothing has been deleted.
        assert_eq!(list_datasets(&store).unwrap().datasets.len(), 3);
        // Under the limit: no offer.
        let k = keep_check(&saved, 200.0, &shown, None);
        assert!(!k.over_limit && k.offer.is_none());
        // Everything on the chart: over the limit, but nothing to offer.
        let all: BTreeSet<String> = ["oldest", "middle", "newest"].map(String::from).into();
        let k = keep_check(&saved, 0.001, &all, None);
        assert!(k.over_limit && k.offer.is_none());
        // The one just opened is never the offer.
        let none = BTreeSet::new();
        let k = keep_check(&saved, 0.001, &none, Some("oldest"));
        assert_eq!(k.offer.unwrap().dataset, "middle");
    }

    #[test]
    fn opening_over_the_keep_limit_says_so_and_deletes_nothing() {
        let store = MemStore::default();
        three(&store);
        let mut sink = FakeSink::default();
        let r = open(
            &store,
            &mut sink,
            &src("n.grb2", testdata("nomads_gfs_f024_10x10.grb2")),
            &BTreeSet::new(),
            0.01,
        );
        assert_eq!(r.status, Status::Opened);
        assert!(r.over_keep_limit);
        assert_eq!(r.offer.as_ref().unwrap().dataset, "oldest");
        assert_eq!(list_datasets(&store).unwrap().datasets.len(), 4);
    }

    #[test]
    fn quota_full_says_so() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        // A dataset already there, older than the file.
        put(
            &store,
            "old",
            "OLD",
            T0,
            vec![pub_field(Quantity::Wind, 30, 30, 1, T0)],
        );
        let before = store.names();
        // Room for the copy of the file (15 KB and 4 KiB) but not for more.
        store.quota.set(Some(store.used() + 22_000));
        let r = open(
            &store,
            &mut sink,
            &src("big.grb2", testdata("bosun_ecmwf0p25_jpeg_small.grb2")),
            &BTreeSet::new(),
            200.0,
        );
        assert_eq!(r.status, Status::Failed);
        let why = r.reason.clone().unwrap();
        assert!(why.contains("Storage full"), "{why}");
        assert_eq!(r.offer.as_ref().map(|o| o.dataset.as_str()), Some("old"));
        assert!(r.dataset.is_none());
        // The half-written dataset is gone; the old one is untouched.
        assert_eq!(store.names(), before);
        assert!(sink.fields.is_empty());
    }

    #[test]
    fn a_full_field_store_gives_a_reason_and_the_oldest_as_the_offer() {
        let store = MemStore::default();
        put(
            &store,
            "older",
            "OLD",
            T0,
            vec![pub_field(Quantity::Wind, 30, 30, 1, T0)],
        );
        let mut sink = FakeSink::with_budget(1);
        let r = open(
            &store,
            &mut sink,
            &src("n.grb2", testdata("nomads_gfs_f024_10x10.grb2")),
            &BTreeSet::new(),
            200.0,
        );
        // Kept, but nothing fits on the chart.
        assert_eq!(r.status, Status::Opened);
        assert!(r.on_chart.is_empty());
        assert!(!r.not_on_chart.is_empty());
        assert!(
            r.reason.as_deref().unwrap().contains("not on chart"),
            "{:?}",
            r.reason
        );
        assert_eq!(r.offer.as_ref().unwrap().dataset, "older");
    }

    #[test]
    fn delete_dataset_removes_fields_and_files() {
        let store = MemStore::default();
        three(&store);
        let mut sink = FakeSink::default();
        let (m, g) = publish::request("middle", "B", T0, &pub_field(Quantity::Wind, 30, 30, 2, T0));
        sink.publish(m, g).unwrap();
        let r = delete_dataset(&store, &mut sink, "middle").unwrap();
        assert_eq!(r.dataset, "middle");
        assert_eq!(r.name.as_deref(), Some("B"));
        assert!(r.freed_mb > 0.0);
        assert!(sink.fields.is_empty());
        assert!(sink.calls.contains(&"remove-dataset middle".to_string()));
        assert!(
            !store
                .names()
                .iter()
                .any(|n| n.starts_with("datasets/middle/"))
        );
        assert_eq!(list_datasets(&store).unwrap().datasets.len(), 2);
        // A bad id touches nothing.
        assert!(delete_dataset(&store, &mut sink, "../x").is_err());
        assert!(delete_dataset(&store, &mut sink, "nope").is_err());
        assert_eq!(list_datasets(&store).unwrap().datasets.len(), 2);
    }

    #[test]
    fn the_result_is_json_text_the_panel_can_read() {
        let store = MemStore::default();
        let mut sink = FakeSink::default();
        let r = open(
            &store,
            &mut sink,
            &src("n.grb2", testdata("nomads_gfs_f024_10x10.grb2")),
            &BTreeSet::new(),
            200.0,
        );
        let Value::Text(t) = r.to_value() else {
            panic!("text")
        };
        let v: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(v["status"], "opened");
        assert!(v["dataset"].as_str().unwrap().starts_with("file-"));
        assert!(v["on_chart"].is_array() && v["on_chart"][0]["label"].is_string());
        for key in [
            "not_on_chart",
            "not_shown",
            "bad",
            "reason",
            "offer",
            "over_keep_limit",
        ] {
            assert!(v.get(key).is_some(), "{key}");
        }
    }
    #[test]
    fn an_index_from_0_1_1_still_loads() {
        // What 0.1.1 wrote: no `request`.
        let text = r#"{"version":1,"id":"gfs-2026122100-aaaaaaaa","name":"GFS 0.25° (NOAA)",
            "source":"GFS","model":"gfs","run_ms":1,"area":null,"size_bytes":2,"hash":"",
            "saved_ms":3,"skipped":[],"not_shown":[],"fields":[]}"#;
        let i: DatasetIndex = serde_json::from_str(text).unwrap();
        assert_eq!(i.request, None);
    }
    // ------------------------------------------------ replacing an older run

    /// Saves a downloaded GFS forecast whose wind covers `south..north` for
    /// `steps` hours.
    fn downloaded(
        store: &crate::testing::MemStore,
        id: &str,
        run_ms: i64,
        box_deg: (f64, f64),
        steps: usize,
        quantities: &[Quantity],
    ) -> DatasetIndex {
        let fields: Vec<PubField> = quantities
            .iter()
            .map(|q| {
                let mut f = crate::testing::pub_field(*q, 3, 2, steps, run_ms);
                (f.south, f.north) = box_deg;
                f
            })
            .collect();
        let mut index = crate::testing::put(store, id, "GFS", run_ms, fields);
        index.model = Some("gfs".to_string());
        index.hash = String::new();
        let text = serde_json::to_vec(&index).unwrap();
        crate::store::write_new(store, &index_path(id), &text).unwrap();
        index
    }

    #[test]
    fn only_a_forecast_with_all_the_old_one_has_replaces_it() {
        const H: i64 = 3_600_000;
        const WIND: &[Quantity] = &[Quantity::Wind];
        const BOTH: &[Quantity] = &[Quantity::Wind, Quantity::PressureMsl];
        let old = (10 * H, (40.0, 50.0), 24, BOTH);
        for (what, new, replaced) in [
            ("the same again", (16 * H, (40.0, 50.0), 24, BOTH), true),
            ("a bigger one", (16 * H, (30.0, 60.0), 48, BOTH), true),
            ("part of the area", (16 * H, (42.0, 48.0), 24, BOTH), false),
            ("less in it", (16 * H, (40.0, 50.0), 24, WIND), false),
            ("fewer days", (16 * H, (40.0, 50.0), 12, BOTH), false),
            ("an older run", (4 * H, (40.0, 50.0), 48, BOTH), false),
        ] {
            let store = crate::testing::MemStore::default();
            let mut sink = crate::testing::FakeSink::default();
            downloaded(&store, "gfs-old", old.0, old.1, old.2, old.3);
            let n = downloaded(&store, "gfs-new", new.0, new.1, new.2, new.3);
            let gone = replace_older(&store, &mut sink, &n);
            assert_eq!(!gone.is_empty(), replaced, "{what}");
            assert_eq!(
                list_datasets(&store).unwrap().datasets.len(),
                if replaced { 1 } else { 2 },
                "{what}"
            );
        }
    }

    #[test]
    fn a_file_the_person_opened_is_never_replaced() {
        let store = crate::testing::MemStore::default();
        let mut sink = crate::testing::FakeSink::default();
        let mut opened = downloaded(&store, "file-old", 1, (40.0, 50.0), 2, &[Quantity::Wind]);
        opened.hash = "0123456789abcdef".to_string();
        let text = serde_json::to_vec(&opened).unwrap();
        crate::store::write_new(&store, &index_path("file-old"), &text).unwrap();
        let new = downloaded(&store, "gfs-new", 2, (40.0, 50.0), 24, &[Quantity::Wind]);
        assert!(replace_older(&store, &mut sink, &new).is_empty());
    }
}
