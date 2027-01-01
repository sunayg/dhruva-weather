// SPDX-License-Identifier: GPL-3.0-or-later
//! Fakes for the native tests: an in-memory folder, a field store with a
//! byte budget, and a clock that only moves when told.

use crate::datasets::{self, DatasetIndex, NewDataset};
use crate::grids::{PubField, Quantity};
use crate::publish::{Clock, FieldSink, SinkError};
use crate::store::{PART, Store, StoreError};
use dhruva_plugin_sdk::dhruva::plugin::fields::{FieldMeta, Grid};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// The engine counts 4 KiB for each file against the quota.
const FILE_OVERHEAD: u64 = 4096;

#[derive(Default)]
pub struct MemStore {
    pub files: RefCell<BTreeMap<String, Vec<u8>>>,
    pub quota: Cell<Option<u64>>,
    /// Reads of `file.grib` files, to show nothing decodes them at start.
    pub grib_reads: Cell<u32>,
    /// Bytes read from `grids.bin` files.
    pub grids_read_bytes: Cell<u64>,
    /// `size` of files ending with this fails with this error.
    pub fail_size: RefCell<Option<(String, StoreError)>>,
}

impl MemStore {
    pub fn used(&self) -> u64 {
        self.files
            .borrow()
            .values()
            .map(|f| f.len() as u64 + FILE_OVERHEAD)
            .sum()
    }

    pub fn names(&self) -> Vec<String> {
        self.files.borrow().keys().cloned().collect()
    }
}

impl Store for MemStore {
    fn read(&self, name: &str, offset: u64, len: u32) -> Result<Vec<u8>, StoreError> {
        assert!(len as usize <= PART, "a read over one part");
        if name.ends_with("file.grib") {
            self.grib_reads.set(self.grib_reads.get() + 1);
        }
        if name.ends_with("grids.bin") {
            self.grids_read_bytes
                .set(self.grids_read_bytes.get() + u64::from(len));
        }
        let files = self.files.borrow();
        let f = files
            .get(name)
            .ok_or_else(|| StoreError::Missing(name.to_string()))?;
        let from = (offset as usize).min(f.len());
        let to = (from + len as usize).min(f.len());
        Ok(f[from..to].to_vec())
    }

    fn write(&self, name: &str, offset: u64, data: &[u8]) -> Result<(), StoreError> {
        assert!(data.len() <= PART, "a write over one part");
        let add = data.len() as u64
            + if self.files.borrow().contains_key(name) {
                0
            } else {
                FILE_OVERHEAD
            };
        if let Some(q) = self.quota.get()
            && self.used() + add > q
        {
            return Err(StoreError::NoRoom);
        }
        let mut files = self.files.borrow_mut();
        let f = files.entry(name.to_string()).or_default();
        if offset as usize > f.len() {
            return Err(StoreError::Other("a write past the end".into()));
        }
        let end = offset as usize + data.len();
        if f.len() < end {
            f.resize(end, 0);
        }
        f[offset as usize..end].copy_from_slice(data);
        Ok(())
    }

    fn size(&self, name: &str) -> Result<Option<u64>, StoreError> {
        if let Some((suffix, e)) = self.fail_size.borrow().as_ref()
            && name.ends_with(suffix.as_str())
        {
            return Err(e.clone());
        }
        Ok(self.files.borrow().get(name).map(|f| f.len() as u64))
    }

    fn list(&self) -> Result<Vec<(String, u64)>, StoreError> {
        Ok(self
            .files
            .borrow()
            .iter()
            .map(|(n, f)| (n.clone(), f.len() as u64))
            .collect())
    }

    fn remove(&self, name: &str) -> Result<(), StoreError> {
        self.files.borrow_mut().remove(name);
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), StoreError> {
        let mut files = self.files.borrow_mut();
        let f = files
            .remove(from)
            .ok_or_else(|| StoreError::Missing(from.to_string()))?;
        files.insert(to.to_string(), f);
        Ok(())
    }

    fn set_size(&self, name: &str, size: u64) -> Result<(), StoreError> {
        let mut files = self.files.borrow_mut();
        let f = files
            .get_mut(name)
            .ok_or_else(|| StoreError::Missing(name.to_string()))?;
        f.resize(size as usize, 0);
        Ok(())
    }
}

#[derive(Default)]
pub struct FakeClock(Cell<u64>);

impl FakeClock {
    pub fn advance(&self, ms: u64) {
        self.0.set(self.0.get() + ms);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

/// What the engine's field store does, with a byte budget and a field cap.
pub struct FakeSink {
    /// id, meta, bytes of grid data.
    pub fields: Vec<(String, FieldMeta, u64)>,
    pub budget_bytes: Option<u64>,
    pub max_fields: usize,
    /// Every call, as text, in order.
    pub calls: Vec<String>,
    /// Each publish or replace takes this long on `clock`.
    pub clock: Option<Rc<FakeClock>>,
    pub cost_ms: u64,
    /// Answer `busy` to this many publish calls.
    pub busy: u32,
    pub fail_list: bool,
    pub next: u32,
    /// Publish this many fields, then answer `busy` once.
    pub busy_after: Option<u32>,
    /// And then to this many more.
    pub busy_then: u32,
    /// Make room as the engine does: drop the dataset used least recently
    /// (not the one being published, not a pinned one) until the field fits.
    pub evict: bool,
    pub pinned: BTreeSet<String>,
    /// Ids of fields the store dropped to make room, to be told to the plugin.
    pub notices: Vec<String>,
    /// Unused room (capacity beyond length) in the grids handed over, in values.
    pub slack: usize,
    /// When each dataset was last published or replaced.
    pub used_at: BTreeMap<String, u64>,
    pub tick_no: u64,
    /// The grids of each field, by id.
    pub grid_values: Vec<(String, Vec<Vec<f32>>)>,
}

impl Default for FakeSink {
    fn default() -> Self {
        FakeSink {
            fields: Vec::new(),
            budget_bytes: None,
            max_fields: 64,
            calls: Vec::new(),
            clock: None,
            cost_ms: 0,
            busy: 0,
            fail_list: false,
            next: 0,
            busy_after: None,
            busy_then: 0,
            evict: false,
            pinned: BTreeSet::new(),
            notices: Vec::new(),
            slack: 0,
            used_at: BTreeMap::new(),
            tick_no: 0,
            grid_values: Vec::new(),
        }
    }
}

fn key(m: &FieldMeta) -> String {
    format!("{}|{:?}|{:?}|{}", m.dataset, m.quantity, m.level, m.part)
}

impl FakeSink {
    pub fn with_budget(bytes: u64) -> FakeSink {
        FakeSink {
            budget_bytes: Some(bytes),
            ..FakeSink::default()
        }
    }

    pub fn used(&self) -> u64 {
        self.fields.iter().map(|f| f.2).sum()
    }

    pub fn datasets(&self) -> Vec<String> {
        let mut d: Vec<String> = self.fields.iter().map(|f| f.1.dataset.clone()).collect();
        d.sort();
        d.dedup();
        d
    }

    /// The values of each grid published for a dataset, in order.
    pub fn values_of(&self, dataset: &str) -> Vec<Vec<f32>> {
        self.grid_values
            .iter()
            .filter(|(id, _)| {
                self.fields
                    .iter()
                    .any(|f| &f.0 == id && f.1.dataset == dataset)
            })
            .flat_map(|(_, g)| g.clone())
            .collect()
    }

    pub fn of_dataset(&self, dataset: &str) -> Vec<&FieldMeta> {
        self.fields
            .iter()
            .filter(|f| f.1.dataset == dataset)
            .map(|f| &f.1)
            .collect()
    }

    fn tick(&self) {
        if let Some(c) = &self.clock {
            c.advance(self.cost_ms);
        }
    }

    fn touch(&mut self, dataset: &str) {
        self.tick_no += 1;
        self.used_at.insert(dataset.to_string(), self.tick_no);
    }

    fn over(&self, extra_fields: usize, bytes: u64) -> bool {
        self.fields.len() + extra_fields > self.max_fields
            || self.budget_bytes.is_some_and(|b| self.used() + bytes > b)
    }

    /// Drops the least recently used dataset other than `keep`; false if
    /// there is none that may go.
    fn evict_one(&mut self, keep: &str) -> bool {
        let victim = self
            .fields
            .iter()
            .map(|f| f.1.dataset.clone())
            .filter(|d| d != keep && !self.pinned.contains(d))
            .min_by_key(|d| self.used_at.get(d).copied().unwrap_or(0));
        let Some(v) = victim else { return false };
        let gone: Vec<String> = self
            .fields
            .iter()
            .filter(|f| f.1.dataset == v)
            .map(|f| f.0.clone())
            .collect();
        self.fields.retain(|f| f.1.dataset != v);
        self.notices.extend(gone);
        true
    }
}

fn bytes_of(g: &[Grid]) -> u64 {
    g.iter().map(|g| g.values.len() as u64 * 4).sum()
}

impl FieldSink for FakeSink {
    fn list(&mut self) -> Result<Vec<(String, FieldMeta)>, SinkError> {
        self.calls.push("list".into());
        if self.fail_list {
            return Err(SinkError::Other("list failed".into()));
        }
        Ok(self
            .fields
            .iter()
            .map(|f| (f.0.clone(), f.1.clone()))
            .collect())
    }

    fn publish(&mut self, meta: FieldMeta, grids: Vec<Grid>) -> Result<String, SinkError> {
        self.calls.push(format!(
            "publish {} {:?} {}",
            meta.dataset, meta.quantity, meta.part
        ));
        if self.busy > 0 {
            self.busy -= 1;
            return Err(SinkError::Busy);
        }
        match self.busy_after {
            Some(0) => {
                self.busy_after = None;
                self.busy = self.busy_then;
                return Err(SinkError::Busy);
            }
            Some(n) => self.busy_after = Some(n - 1),
            None => {}
        }
        if self.fields.iter().any(|f| key(&f.1) == key(&meta)) {
            return Err(SinkError::Invalid("this field exists: use replace".into()));
        }
        let bytes = bytes_of(&grids);
        self.slack += grids
            .iter()
            .map(|g| g.values.capacity() - g.values.len())
            .sum::<usize>();
        while self.over(1, bytes) {
            if !(self.evict && self.evict_one(&meta.dataset)) {
                return Err(SinkError::TooLarge);
            }
        }
        self.tick();
        self.touch(&meta.dataset);
        self.next += 1;
        let id = format!("field-{}", self.next);
        self.grid_values
            .push((id.clone(), grids.iter().map(|g| g.values.clone()).collect()));
        self.fields.push((id.clone(), meta, bytes));
        Ok(id)
    }

    fn replace(&mut self, id: &str, meta: FieldMeta, grids: Vec<Grid>) -> Result<(), SinkError> {
        self.calls.push(format!("replace {id}"));
        let bytes = bytes_of(&grids);
        let used = self.used();
        let budget = self.budget_bytes;
        let Some(f) = self.fields.iter_mut().find(|f| f.0 == id) else {
            return Err(SinkError::Invalid("no such field of yours".into()));
        };
        if budget.is_some_and(|b| used - f.2 + bytes > b) {
            return Err(SinkError::TooLarge);
        }
        let dataset = meta.dataset.clone();
        f.1 = meta;
        f.2 = bytes;
        self.tick();
        self.touch(&dataset);
        Ok(())
    }

    fn remove(&mut self, id: &str) -> Result<(), SinkError> {
        self.calls.push(format!("remove {id}"));
        self.fields.retain(|f| f.0 != id);
        Ok(())
    }

    fn remove_dataset(&mut self, dataset: &str) -> Result<(), SinkError> {
        self.calls.push(format!("remove-dataset {dataset}"));
        self.fields.retain(|f| f.1.dataset != dataset);
        Ok(())
    }
}

/// A field of a given size over the Bay of Biscay, `steps` hours apart from
/// `t0_ms`. Values are filled with a pattern.
pub fn pub_field(q: Quantity, columns: u32, rows: u32, steps: usize, t0_ms: i64) -> PubField {
    let comps = if q.is_vector() { 2 } else { 1 };
    let n = steps * comps * (columns * rows) as usize;
    PubField {
        quantity: q,
        height_m: matches!(q, Quantity::Wind | Quantity::Gust).then_some(10.0),
        part: 0,
        south: 40.0,
        north: 50.0,
        west: -10.0,
        east: 0.0,
        columns,
        rows,
        valid_ms: (0..steps as i64).map(|i| t0_ms + i * 3_600_000).collect(),
        values: (0..n).map(|i| (i % 97) as f32).collect(),
    }
}

/// Saves a dataset of fields, as opening a file would.
pub fn put(
    store: &MemStore,
    id: &str,
    source: &str,
    run_ms: i64,
    fields: Vec<PubField>,
) -> DatasetIndex {
    datasets::save_dataset(
        store,
        NewDataset {
            request: None,
            id: id.to_string(),
            name: source.to_string(),
            source: source.to_string(),
            model: None,
            run_ms,
            saved_ms: run_ms + 1,
            skipped: Vec::new(),
            not_shown: Vec::new(),
            hash: format!("{:016x}", id.len()),
        },
        b"GRIB....7777",
        &fields,
    )
    .expect("the dataset is saved")
}
