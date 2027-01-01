// SPDX-License-Identifier: GPL-3.0-or-later
//! Putting saved fields on the chart: what goes first, how long a call may
//! take, and what to do when the field store says it is full.
//!
//! Nothing here decodes a GRIB file. A field is read from `grids.bin` as
//! stored (see `grib::grids`) and handed to the field store as it is.

use crate::datasets::{self, Bad, DatasetIndex, FieldEntry};
use crate::grids::{self, PubField, Quantity};
use crate::store::{self, Store};
use dhruva_plugin_sdk::dhruva::plugin::fields::{
    Bbox, FieldLevel, FieldMeta, FieldQuantity as Sdk, Grid,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

/// The time `init` may spend publishing, in ms. It gets 5 s (10 s after an
/// install); the rest is left for the engine.
pub const INIT_BUDGET_MS: u64 = 3_000;
/// The time each later call may spend on what is left, in ms.
pub const CALL_BUDGET_MS: u64 = 1_000;

/// A clock in ms that only goes forward. The plugin's is `Instant`; tests
/// move a fake one.
pub trait Clock {
    fn now_ms(&self) -> u64;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SinkError {
    /// The field store has no more room (bytes or number of fields).
    TooLarge,
    /// The engine is busy: try again on a later call.
    Busy,
    /// The store refused this field.
    Invalid(String),
    Other(String),
}

/// The engine's field store, as the plugin uses it.
pub trait FieldSink {
    /// Every field of this plugin: its id and meta.
    fn list(&mut self) -> Result<Vec<(String, FieldMeta)>, SinkError>;
    fn publish(&mut self, meta: FieldMeta, grids: Vec<Grid>) -> Result<String, SinkError>;
    fn replace(&mut self, id: &str, meta: FieldMeta, grids: Vec<Grid>) -> Result<(), SinkError>;
    fn remove(&mut self, id: &str) -> Result<(), SinkError>;
    fn remove_dataset(&mut self, dataset: &str) -> Result<(), SinkError>;
}

/// The plugin's name for one of the engine's quantities; `None` for one it
/// never publishes.
pub fn from_sdk(q: Sdk) -> Option<Quantity> {
    [
        Quantity::Wind,
        Quantity::PressureMsl,
        Quantity::Gust,
        Quantity::WaveHeight,
        Quantity::WaveDir,
        Quantity::WavePeriod,
        Quantity::Rain,
        Quantity::Current,
    ]
    .into_iter()
    .find(|p| sdk_quantity(*p) == q)
}

fn sdk_quantity(q: Quantity) -> Sdk {
    match q {
        Quantity::Wind => Sdk::WindMps,
        Quantity::Gust => Sdk::GustMps,
        Quantity::PressureMsl => Sdk::PressureMslPa,
        Quantity::WaveHeight => Sdk::WaveHeightM,
        Quantity::WaveDir => Sdk::WaveDirMeanFromDeg,
        Quantity::WavePeriod => Sdk::WavePeriodMeanS,
        Quantity::Rain => Sdk::RainRateKgM2S,
        Quantity::Current => Sdk::CurrentMps,
    }
}

/// What `fields.publish` takes for one stored field. Grids are cut from the
/// stored values; nothing else is changed.
pub fn request(dataset: &str, source: &str, run_ms: i64, f: &PubField) -> (FieldMeta, Vec<Grid>) {
    let meta = meta_for(
        dataset,
        source,
        run_ms,
        f.quantity,
        f.height_m,
        f.part,
        f.valid_ms.clone(),
    );
    let area = Bbox {
        south_deg: f.south,
        west_deg: f.west,
        north_deg: f.north,
        east_deg: f.east,
    };
    let grids = f
        .values
        .chunks(f.per_grid().max(1))
        .map(|c| Grid {
            area,
            columns: f.columns,
            rows: f.rows,
            values: c.to_vec(),
        })
        .collect();
    (meta, grids)
}

/// The meta of a stored field. A file that does not say when its run was
/// uses its first time.
fn meta_for(
    dataset: &str,
    source: &str,
    run_ms: i64,
    quantity: Quantity,
    height_m: Option<f32>,
    part: u8,
    valid_ms: Vec<i64>,
) -> FieldMeta {
    let run = if run_ms > 0 {
        run_ms
    } else {
        valid_ms.first().copied().unwrap_or(0)
    };
    FieldMeta {
        dataset: dataset.to_string(),
        quantity: sdk_quantity(quantity),
        level: match height_m {
            Some(h) => FieldLevel::HeightM(f64::from(h)),
            None => FieldLevel::Surface,
        },
        part,
        run_time_ms: run,
        valid_times_ms: valid_ms,
        source: source.to_string(),
    }
}

/// Why a stored field could not be read.
enum ReadError {
    /// The saved data is damaged.
    Bad(String),
    /// It is more than the plugin will hold.
    TooBig(String),
}

/// One stored field, as the grids the store takes. The head is read first;
/// then each step's values go straight from storage into a vector of
/// exactly their size, so the field is in memory once (and a part of a MiB
/// besides), never as bytes, as values and as grids together.
fn read_field<S: Store>(
    store: &S,
    path: &str,
    entry: &FieldEntry,
) -> Result<(grids::RecordHead, Vec<Grid>), ReadError> {
    let comps: u64 = if entry.quantity.is_vector() { 2 } else { 1 };
    let bytes =
        4 * comps * u64::from(entry.columns) * u64::from(entry.rows) * u64::from(entry.steps);
    if bytes > grids::MAX_FIELD_BYTES || entry.len > grids::MAX_FIELD_BYTES + grids::MAX_HEAD as u64
    {
        return Err(ReadError::TooBig(format!(
            "is too big to keep ({} MB; the most is {} MB)",
            bytes.max(entry.len) / 1_000_000,
            grids::MAX_FIELD_BYTES / 1_000_000
        )));
    }
    if entry.steps as usize > grids::MAX_STEPS {
        return Err(ReadError::Bad("the saved field has too many steps".into()));
    }
    let head_len = (grids::RECORD_FIXED as u64 + 8 * u64::from(entry.steps)).min(entry.len);
    let head_bytes = store::read_range(store, path, entry.offset, head_len)
        .map_err(|e| ReadError::Bad(e.to_string()))?;
    let head = grids::decode_head(&head_bytes, entry.len).map_err(|e| ReadError::Bad(e.0))?;
    if head.quantity != entry.quantity
        || head.part != entry.part
        || head.columns != entry.columns
        || head.rows != entry.rows
        || head.steps() as u32 != entry.steps
    {
        return Err(ReadError::Bad(
            "the saved fields do not match their index".to_string(),
        ));
    }
    let area = Bbox {
        south_deg: head.south,
        west_deg: head.west,
        north_deg: head.north,
        east_deg: head.east,
    };
    let per = head.per_grid();
    let mut grids = Vec::with_capacity(head.steps());
    for step in 0..head.steps() {
        let mut values: Vec<f32> = Vec::with_capacity(per);
        let from = entry.offset + head.values_at + 4 * (step * per) as u64;
        let mut got = 0u64;
        let total = 4 * per as u64;
        while got < total {
            let want = (total - got).min(store::PART as u64) as u32;
            let part = store
                .read(path, from + got, want)
                .map_err(|e| ReadError::Bad(e.to_string()))?;
            if part.is_empty() || part.len() > want as usize || part.len() % 4 != 0 {
                return Err(ReadError::Bad("the saved fields are cut short".into()));
            }
            values.extend(
                part.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes(*c)),
            );
            got += part.len() as u64;
        }
        grids.push(Grid {
            area,
            columns: head.columns,
            rows: head.rows,
            values,
        });
    }
    Ok((head, grids))
}

/// What a field is, in the store: dataset, quantity, level and part.
fn identity(m: &FieldMeta) -> String {
    format!("{}|{:?}|{:?}|{}", m.dataset, m.quantity, m.level, m.part)
}

/// All the parts of one field of one dataset: the unit that goes on the
/// chart (or stays off) as a whole.
#[derive(Debug, Clone, PartialEq)]
pub struct Unit {
    pub dataset: String,
    pub source: String,
    pub run_ms: i64,
    pub quantity: Quantity,
    pub height_m: Option<f32>,
    /// Part 0 first, then part 1 if there is one.
    pub entries: Vec<FieldEntry>,
    /// An older run (or another area of the same run), kept only for the
    /// times and the area the newer ones do not cover.
    pub fill_in: bool,
}

impl Unit {
    pub fn first_ms(&self) -> i64 {
        self.entries.iter().map(|e| e.first_ms).min().unwrap_or(0)
    }
    pub fn last_ms(&self) -> i64 {
        self.entries.iter().map(|e| e.last_ms).max().unwrap_or(0)
    }
    /// True when all of `other`'s area is in this one's. An area over 180°
    /// is two parts, and each part of `other` must be in one of them.
    fn covers_area_of(&self, other: &Unit) -> bool {
        // Two runs of one request can differ in the last digits.
        const EPS: f64 = 1e-3;
        other.entries.iter().all(|o| {
            self.entries.iter().any(|e| {
                e.south <= o.south + EPS
                    && e.north >= o.north - EPS
                    && e.west <= o.west + EPS
                    && e.east >= o.east - EPS
            })
        })
    }
    pub fn info(&self) -> UnitInfo {
        UnitInfo {
            dataset: self.dataset.clone(),
            name: self.source.clone(),
            quantity: self.quantity,
            label: self.quantity.label().to_string(),
            steps: self.entries.first().map_or(0, |e| e.steps),
            first_ms: self.first_ms(),
            last_ms: self.last_ms(),
        }
    }
}

/// A unit as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnitInfo {
    pub dataset: String,
    /// The model or file name.
    pub name: String,
    pub quantity: Quantity,
    pub label: String,
    pub steps: u32,
    pub first_ms: i64,
    pub last_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unplaced {
    pub unit: UnitInfo,
    pub reason: String,
}

/// What a call to [`Publisher::step`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub published: Vec<UnitInfo>,
    /// Saved, but not on the chart, each with the reason.
    pub not_on_chart: Vec<Unplaced>,
    /// Datasets that could not be read, by name.
    pub bad: Vec<Bad>,
    /// The field store said it was full.
    pub full: bool,
}

impl Report {
    fn merge(&mut self, other: &Report) {
        self.published.extend(other.published.iter().cloned());
        self.not_on_chart.extend(other.not_on_chart.iter().cloned());
        for b in &other.bad {
            if !self.bad.contains(b) {
                self.bad.push(b.clone());
            }
        }
        self.full |= other.full;
    }
}

/// The units of the saved datasets in the order they go on the chart:
/// first the newest run of each (source, quantity, level), newest first;
/// then older runs, but only those that cover times the newer ones do not,
/// or an area they do not.
pub fn plan_units(datasets: &[DatasetIndex]) -> Vec<Unit> {
    type Key = (String, Quantity, Option<u32>);
    let mut groups: BTreeMap<Key, Vec<Unit>> = BTreeMap::new();
    for d in datasets {
        let mut by: BTreeMap<(Quantity, Option<u32>), Vec<FieldEntry>> = BTreeMap::new();
        for e in &d.fields {
            by.entry((e.quantity, e.height_m.map(f32::to_bits)))
                .or_default()
                .push(e.clone());
        }
        for ((q, h), mut entries) in by {
            entries.sort_by_key(|e| e.part);
            groups
                .entry((d.source.clone(), q, h))
                .or_default()
                .push(Unit {
                    dataset: d.id.clone(),
                    source: d.source.clone(),
                    run_ms: d.run_ms,
                    quantity: q,
                    height_m: entries[0].height_m,
                    entries,
                    fill_in: false,
                });
        }
    }
    let mut first = Vec::new();
    let mut later = Vec::new();
    for (_, mut units) in groups {
        units.sort_by(|a, b| {
            b.run_ms
                .cmp(&a.run_ms)
                .then_with(|| b.dataset.cmp(&a.dataset))
        });
        let mut it = units.into_iter();
        let Some(newest) = it.next() else { continue };
        let mut kept = vec![newest];
        for u in it {
            // An older run goes on the chart only where it adds times or
            // area: the times are those of the newer runs over all of its
            // area, so a run of another area never hides it.
            let (lo, hi) = kept
                .iter()
                .filter(|k| k.covers_area_of(&u))
                .fold((i64::MAX, i64::MIN), |(lo, hi), k| {
                    (lo.min(k.first_ms()), hi.max(k.last_ms()))
                });
            if u.first_ms() < lo || u.last_ms() > hi {
                kept.push(Unit { fill_in: true, ..u });
            }
        }
        let mut kept = kept.into_iter();
        first.extend(kept.next());
        later.extend(kept);
    }
    let order = |a: &Unit, b: &Unit| {
        b.run_ms
            .cmp(&a.run_ms)
            .then(a.quantity.cmp(&b.quantity))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.dataset.cmp(&b.dataset))
    };
    first.sort_by(order);
    later.sort_by(order);
    first.extend(later);
    first
}

/// How one unit went.
enum Placed {
    Done,
    /// The saved data cannot be read.
    Bad(String),
    /// The store refused it (but could take others).
    Refused(String),
    /// The store has no more room.
    Full,
    Busy,
}

/// What is waiting to go on the chart, and what has been done so far.
#[derive(Default)]
pub struct Publisher {
    queue: VecDeque<Unit>,
    /// Identity of each field the store has -> its id. Read once, and again
    /// after [`Publisher::refresh`].
    existing: Option<HashMap<String, String>>,
    /// Every field of ours the store has, by id -> dataset (for the store
    /// telling us a field was dropped).
    ids: HashMap<String, String>,
    /// Datasets with a newest run on the chart.
    newest: BTreeSet<String>,
    bad_datasets: BTreeSet<String>,
    total: Report,
}

impl Publisher {
    pub fn new(units: Vec<Unit>) -> Publisher {
        Publisher {
            queue: units.into(),
            ..Publisher::default()
        }
    }

    /// Units still waiting.
    pub fn remaining(&self) -> usize {
        self.queue.len()
    }

    /// Puts units at the front of the queue (a file just opened goes first).
    pub fn prepend(&mut self, units: Vec<Unit>) {
        for u in units.into_iter().rev() {
            self.queue.push_front(u);
        }
    }

    /// Makes the next call read the store's list of fields again (another
    /// publisher worked on it).
    pub fn refresh(&mut self) {
        self.existing = None;
    }

    /// Takes over what another publisher still has to do and has done. Its
    /// waiting units go first, whole (both parts of a field stay together).
    pub fn absorb(&mut self, other: Publisher) {
        self.prepend(other.queue.into_iter().collect());
        self.total.merge(&other.total);
        self.ids.extend(other.ids);
        self.newest.extend(other.newest);
        self.refresh();
    }

    /// Takes the waiting units out.
    pub fn take_queue(&mut self) -> Vec<Unit> {
        self.queue.drain(..).collect()
    }

    /// The units waiting that belong to `dataset`.
    pub fn waiting_of(&self, dataset: &str) -> Vec<UnitInfo> {
        self.queue
            .iter()
            .filter(|u| u.dataset == dataset)
            .map(Unit::info)
            .collect()
    }

    /// Drops a dataset (it was deleted): its waiting units, and what is
    /// remembered of it being on the chart.
    pub fn forget(&mut self, dataset: &str) {
        self.queue.retain(|u| u.dataset != dataset);
        self.forget_published(dataset);
    }

    fn forget_published(&mut self, dataset: &str) {
        self.total.published.retain(|u| u.dataset != dataset);
        self.newest.remove(dataset);
        let gone: BTreeSet<String> = self
            .ids
            .iter()
            .filter(|(_, d)| d.as_str() == dataset)
            .map(|(id, _)| id.clone())
            .collect();
        self.ids.retain(|id, _| !gone.contains(id));
        if let Some(e) = self.existing.as_mut() {
            e.retain(|_, id| !gone.contains(id));
        }
    }

    /// The field store dropped one of our fields (it made room for another,
    /// or someone removed it). The store drops a dataset whole, so the
    /// dataset is no longer on the chart. If it was a newest run, the older
    /// runs still waiting are not put on: they would take more room from
    /// others. Returns the dataset, if the field was ours.
    pub fn dropped(&mut self, field_id: &str) -> Option<String> {
        let dataset = self.ids.get(field_id)?.clone();
        let was_newest = self.newest.contains(&dataset);
        self.forget_published(&dataset);
        if was_newest {
            self.queue.retain(|u| !u.fill_in);
        }
        Some(dataset)
    }

    /// Everything done so far.
    pub fn total(&self) -> &Report {
        &self.total
    }

    pub fn shown_datasets(&self) -> BTreeSet<String> {
        self.total
            .published
            .iter()
            .map(|u| u.dataset.clone())
            .collect()
    }

    /// Puts units on the chart until the queue is empty, the field store is
    /// full, or `budget_ms` has passed (checked after each unit, so one
    /// unit is always done). Fields the store already has are replaced.
    pub fn step<S: Store, F: FieldSink>(
        &mut self,
        store: &S,
        sink: &mut F,
        clock: &dyn Clock,
        budget_ms: u64,
    ) -> Report {
        let mut r = Report::default();
        if self.queue.is_empty() {
            return r;
        }
        if self.existing.is_none() {
            match sink.list() {
                Ok(v) => {
                    for (id, m) in &v {
                        self.ids.insert(id.clone(), m.dataset.clone());
                    }
                    self.existing = Some(v.into_iter().map(|(id, m)| (identity(&m), id)).collect());
                }
                Err(SinkError::Busy) => return r,
                // Cannot see what is there: publish, and name what is refused.
                Err(_) => self.existing = Some(HashMap::new()),
            }
        }
        let start = clock.now_ms();
        while let Some(unit) = self.queue.pop_front() {
            if self.bad_datasets.contains(&unit.dataset) {
                continue;
            }
            match self.place(store, sink, &unit) {
                Placed::Done => {
                    if !unit.fill_in {
                        self.newest.insert(unit.dataset.clone());
                    }
                    r.published.push(unit.info());
                }
                Placed::Bad(reason) => {
                    self.bad_datasets.insert(unit.dataset.clone());
                    r.bad.push(Bad {
                        name: unit.source.clone(),
                        reason,
                    });
                }
                Placed::Refused(reason) => r.not_on_chart.push(Unplaced {
                    unit: unit.info(),
                    reason,
                }),
                Placed::Full => {
                    r.full = true;
                    r.not_on_chart.push(Unplaced {
                        unit: unit.info(),
                        reason: "Chart full".to_string(),
                    });
                    // Nothing after it is tried: the rest stays saved.
                    for rest in self.queue.drain(..) {
                        r.not_on_chart.push(Unplaced {
                            unit: rest.info(),
                            reason: "Saved, not shown: chart full".to_string(),
                        });
                    }
                    break;
                }
                Placed::Busy => {
                    self.queue.push_front(unit);
                    break;
                }
            }
            if clock.now_ms().saturating_sub(start) >= budget_ms {
                break;
            }
        }
        self.total.merge(&r);
        r
    }

    fn place<S: Store, F: FieldSink>(&mut self, store: &S, sink: &mut F, unit: &Unit) -> Placed {
        let existing = self.existing.get_or_insert_with(HashMap::new);
        // Fields this call published, to take back if a later part fails.
        let mut made: Vec<(String, String)> = Vec::new();
        fn undo<F: FieldSink>(
            sink: &mut F,
            existing: &mut HashMap<String, String>,
            ids: &mut HashMap<String, String>,
            made: Vec<(String, String)>,
        ) {
            for (key, id) in made {
                let _ = sink.remove(&id);
                existing.remove(&key);
                ids.remove(&id);
            }
        }
        for entry in &unit.entries {
            let (head, grids) = match read_field(store, &datasets::grids_path(&unit.dataset), entry)
            {
                Ok(v) => v,
                Err(e) => {
                    undo(sink, existing, &mut self.ids, made);
                    return match e {
                        ReadError::Bad(m) => Placed::Bad(m),
                        ReadError::TooBig(m) => Placed::Refused(m),
                    };
                }
            };
            let meta = meta_for(
                &unit.dataset,
                &unit.source,
                unit.run_ms,
                head.quantity,
                head.height_m,
                head.part,
                head.valid_ms,
            );
            let key = identity(&meta);
            let result = match existing.get(&key).cloned() {
                Some(id) => sink.replace(&id, meta, grids).map(|()| None),
                None => sink.publish(meta, grids).map(Some),
            };
            match result {
                Ok(Some(id)) => {
                    existing.insert(key.clone(), id.clone());
                    self.ids.insert(id.clone(), unit.dataset.clone());
                    made.push((key, id));
                }
                Ok(None) => {}
                Err(e) => {
                    // A pair goes on the chart whole or not at all; what was
                    // put on is taken back, and a busy store is tried again.
                    undo(sink, existing, &mut self.ids, made);
                    return match e {
                        SinkError::Busy => Placed::Busy,
                        SinkError::TooLarge => Placed::Full,
                        SinkError::Invalid(m) | SinkError::Other(m) => Placed::Refused(m),
                    };
                }
            }
        }
        Placed::Done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;
    use std::rc::Rc;

    const H: i64 = 3_600_000;
    const T0: i64 = 1_797_811_200_000;

    fn names(r: &Report) -> Vec<String> {
        r.published
            .iter()
            .map(|u| format!("{}:{}", u.dataset, u.label))
            .collect()
    }

    fn units(store: &MemStore) -> Vec<Unit> {
        let l = datasets::list_datasets(store).unwrap();
        assert!(l.bad.is_empty(), "{:?}", l.bad);
        plan_units(
            &l.datasets
                .iter()
                .map(|d| d.index.clone())
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn request_has_the_meta_and_one_grid_for_each_step() {
        let mut f = pub_field(Quantity::Wind, 3, 2, 2, T0);
        f.part = 1;
        f.west = -180.0;
        f.east = -170.0;
        let (meta, grids) = request("d1", "GFS", T0 - H, &f);
        assert_eq!(meta.dataset, "d1");
        assert_eq!(meta.source, "GFS");
        assert_eq!(meta.part, 1);
        assert_eq!(meta.run_time_ms, T0 - H);
        assert_eq!(meta.valid_times_ms, f.valid_ms);
        assert!(matches!(meta.level, FieldLevel::HeightM(h) if h == 10.0));
        assert_eq!(grids.len(), 2);
        // A vector grid has u then v: 2 * 3 * 2 values.
        assert_eq!(grids[0].values.len(), 12);
        assert_eq!(grids[1].values, f.values[12..24]);
        assert_eq!((grids[0].columns, grids[0].rows), (3, 2));
        assert_eq!(grids[0].area.west_deg, -180.0);
        assert_eq!(grids[0].area.north_deg, 50.0);
    }

    #[test]
    fn an_unknown_run_time_uses_the_first_valid_time() {
        let f = pub_field(Quantity::Rain, 2, 2, 1, T0);
        let (meta, _) = request("d", "s", 0, &f);
        assert_eq!(meta.run_time_ms, T0);
        assert!(matches!(meta.level, FieldLevel::Surface));
    }

    #[test]
    fn newest_run_goes_first_and_an_older_one_only_where_it_adds_times() {
        let store = MemStore::default();
        // The old run covers T0..T0+3h; the new covers T0+3h..T0+6h, and
        // the middle one covers nothing the new one does not (but it is
        // older than the new, so it adds nothing).
        put(
            &store,
            "old",
            "GFS",
            T0,
            vec![pub_field(Quantity::Wind, 2, 2, 4, T0)],
        );
        put(
            &store,
            "same",
            "GFS",
            T0 + H,
            vec![pub_field(Quantity::Wind, 2, 2, 4, T0 + 3 * H)],
        );
        put(
            &store,
            "new",
            "GFS",
            T0 + 6 * H,
            vec![pub_field(Quantity::Wind, 2, 2, 4, T0 + 3 * H)],
        );
        let u = units(&store);
        let order: Vec<_> = u.iter().map(|u| u.dataset.as_str()).collect();
        // new first; old adds T0..T0+2h before it; same adds nothing.
        assert_eq!(order, ["new", "old"]);
    }

    /// Wind of one model over a box, 4 hourly steps from `from`.
    fn wind_over(south: f64, north: f64, west: f64, east: f64, from: i64) -> PubField {
        let mut f = pub_field(Quantity::Wind, 2, 2, 4, from);
        (f.south, f.north, f.west, f.east) = (south, north, west, east);
        f
    }

    #[test]
    fn two_areas_of_one_model_both_go_on_the_chart_at_start() {
        // The second download is of the same run, or of a newer one.
        for later in [0, 6 * H] {
            let store = MemStore::default();
            let north = wind_over(50.0, 60.0, -10.0, 0.0, T0);
            let south = wind_over(30.0, 40.0, -10.0, 0.0, T0);
            put(&store, "north", "GFS", T0, vec![north]);
            put(&store, "south", "GFS", T0 + later, vec![south]);
            let mut sink = FakeSink::with_budget(1 << 20);
            let r = Publisher::new(units(&store)).step(
                &store,
                &mut sink,
                &FakeClock::default(),
                u64::MAX,
            );
            assert!(!r.full);
            assert_eq!(sink.datasets(), ["north", "south"], "{later} ms later");
        }
    }

    #[test]
    fn an_older_run_inside_a_newer_and_wider_one_stays_off() {
        let store = MemStore::default();
        let wide = wind_over(30.0, 60.0, -20.0, 0.0, T0);
        let inside = wind_over(40.0, 50.0, -10.0, -5.0, T0);
        put(&store, "wide", "GFS", T0 + 6 * H, vec![wide]);
        put(&store, "inside", "GFS", T0, vec![inside]);
        let order: Vec<_> = units(&store).into_iter().map(|u| u.dataset).collect();
        assert_eq!(order, ["wide"]);
    }

    #[test]
    fn an_older_run_wider_than_the_newest_goes_on_after_it() {
        let store = MemStore::default();
        let wide = wind_over(30.0, 60.0, -20.0, 0.0, T0);
        let inside = wind_over(40.0, 50.0, -10.0, -5.0, T0);
        put(&store, "wide", "GFS", T0, vec![wide]);
        put(&store, "inside", "GFS", T0 + 6 * H, vec![inside]);
        let order: Vec<_> = units(&store).into_iter().map(|u| u.dataset).collect();
        assert_eq!(order, ["inside", "wide"]);
    }

    #[test]
    fn times_are_only_covered_by_a_run_over_the_same_area() {
        // The newest run, of another area, has times the old one does not
        // add to; the newer run of its own area covers them all.
        let store = MemStore::default();
        let far = wind_over(-40.0, -30.0, 10.0, 20.0, T0 - 48 * H);
        put(&store, "far", "GFS", T0 + 12 * H, vec![far]);
        for (id, run) in [("here-new", 6), ("here-old", 0)] {
            let here = wind_over(40.0, 50.0, -10.0, 0.0, T0);
            put(&store, id, "GFS", T0 + run * H, vec![here]);
        }
        let order: Vec<_> = units(&store).into_iter().map(|u| u.dataset).collect();
        assert_eq!(order, ["far", "here-new"]);
    }

    #[test]
    fn an_area_over_180_covers_only_what_is_in_one_of_its_parts() {
        let store = MemStore::default();
        // The newest crosses 180: 170 to 180 and -180 to -170.
        let west = wind_over(0.0, 10.0, 170.0, 180.0, T0);
        let mut east = wind_over(0.0, 10.0, -180.0, -170.0, T0);
        east.part = 1;
        put(&store, "over", "GFS", T0 + 6 * H, vec![west, east]);
        let inside = wind_over(2.0, 8.0, -178.0, -172.0, T0);
        put(&store, "inside", "GFS", T0, vec![inside]);
        let outside = wind_over(0.0, 10.0, -170.0, 170.0, T0);
        put(&store, "outside", "GFS", T0, vec![outside]);
        let order: Vec<_> = units(&store).into_iter().map(|u| u.dataset).collect();
        assert_eq!(order, ["over", "outside"]);
    }

    #[test]
    fn different_sources_and_quantities_each_have_their_newest() {
        let store = MemStore::default();
        put(
            &store,
            "a",
            "GFS",
            T0,
            vec![
                pub_field(Quantity::Current, 2, 2, 1, T0),
                pub_field(Quantity::Wind, 2, 2, 1, T0),
                pub_field(Quantity::PressureMsl, 2, 2, 1, T0),
            ],
        );
        put(
            &store,
            "b",
            "ECMWF",
            T0 - H,
            vec![pub_field(Quantity::Wind, 2, 2, 1, T0)],
        );
        let u = units(&store);
        let order: Vec<_> = u
            .iter()
            .map(|u| format!("{}:{:?}", u.dataset, u.quantity))
            .collect();
        // Newest run first, and by importance within one run.
        assert_eq!(order, ["a:Wind", "a:PressureMsl", "a:Current", "b:Wind"]);
    }

    #[test]
    fn publish_saved_stops_at_store_limit_newest_first() {
        let store = MemStore::default();
        // Newest run: wind 240 KB, pressure 180 KB, gusts 180 KB. The store
        // takes 450 KB: the gusts do not fit, and nothing older is tried
        // after them.
        put(
            &store,
            "new",
            "GFS",
            T0 + H,
            vec![
                pub_field(Quantity::Wind, 100, 100, 3, T0),
                pub_field(Quantity::PressureMsl, 150, 100, 3, T0),
                pub_field(Quantity::Gust, 150, 100, 3, T0),
            ],
        );
        put(
            &store,
            "old",
            "ECMWF",
            T0,
            vec![pub_field(Quantity::Rain, 2, 2, 1, T0)],
        );
        let mut sink = FakeSink::with_budget(450_000);
        let mut p = Publisher::new(units(&store));
        let clock = FakeClock::default();
        let r = p.step(&store, &mut sink, &clock, u64::MAX);
        assert_eq!(names(&r), ["new:Wind", "new:Pressure"]);
        assert!(r.full);
        assert_eq!(p.remaining(), 0);
        let off: Vec<_> = r
            .not_on_chart
            .iter()
            .map(|u| format!("{}:{}", u.unit.dataset, u.unit.label))
            .collect();
        assert_eq!(off, ["new:Gusts", "old:Rain"]);
        assert!(
            r.not_on_chart[0].reason.contains("full"),
            "{:?}",
            r.not_on_chart
        );
        assert!(
            r.not_on_chart[1].reason.contains("Saved"),
            "{:?}",
            r.not_on_chart
        );
        assert_eq!(sink.datasets(), ["new"]);
    }

    #[test]
    fn publish_at_android_budget_prefers_newest_run() {
        const ANDROID: u64 = 64 << 20;
        let store = MemStore::default();
        // Two runs of one model. Each wind field is 32 MiB (500 x 500 x 2 x 16
        // steps x 4 bytes); the newest also has 16 MiB of pressure. Together
        // that is 80 MiB: the newest run (48 MiB) fits, the older wind does not.
        put(
            &store,
            "run-old",
            "GFS",
            T0,
            vec![pub_field(Quantity::Wind, 500, 500, 16, T0 - 6 * H)],
        );
        put(
            &store,
            "run-new",
            "GFS",
            T0 + 6 * H,
            vec![
                pub_field(Quantity::Wind, 500, 500, 16, T0),
                pub_field(Quantity::PressureMsl, 500, 500, 16, T0),
            ],
        );
        let mut sink = FakeSink::with_budget(ANDROID);
        let mut p = Publisher::new(units(&store));
        let r = p.step(&store, &mut sink, &FakeClock::default(), u64::MAX);
        assert_eq!(names(&r), ["run-new:Wind", "run-new:Pressure"]);
        assert!(r.full);
        assert_eq!(r.not_on_chart.len(), 1);
        assert_eq!(r.not_on_chart[0].unit.dataset, "run-old");
        assert_eq!(sink.datasets(), ["run-new"]);
        assert!(sink.used() <= ANDROID);
    }

    #[test]
    fn init_publishes_without_decoding_within_budget() {
        let store = MemStore::default();
        for i in 0..6 {
            put(
                &store,
                &format!("d{i}"),
                &format!("M{i}"),
                T0 + i * H,
                vec![pub_field(Quantity::Wind, 4, 4, 2, T0)],
            );
        }
        // The GRIB files are not needed: take them away.
        for n in store.names() {
            if n.ends_with("file.grib") {
                store.remove(&n).unwrap();
            }
        }
        let clock = Rc::new(FakeClock::default());
        let mut sink = FakeSink {
            clock: Some(clock.clone()),
            cost_ms: 1_000,
            ..FakeSink::default()
        };
        let mut p = Publisher::new(units(&store));
        let r = p.step(&store, &mut sink, &*clock, INIT_BUDGET_MS);
        assert_eq!(r.published.len(), 3, "3 s budget, 1 s a field");
        assert_eq!(p.remaining(), 3);
        assert_eq!(store.grib_reads.get(), 0, "no GRIB file was read");
        assert!(r.bad.is_empty());
    }

    #[test]
    fn backlog_drained_by_later_calls() {
        let store = MemStore::default();
        for i in 0..6 {
            put(
                &store,
                &format!("d{i}"),
                &format!("M{i}"),
                T0 + i * H,
                vec![pub_field(Quantity::Wind, 4, 4, 2, T0)],
            );
        }
        let clock = Rc::new(FakeClock::default());
        let mut sink = FakeSink {
            clock: Some(clock.clone()),
            cost_ms: 1_000,
            ..FakeSink::default()
        };
        let mut p = Publisher::new(units(&store));
        p.step(&store, &mut sink, &*clock, INIT_BUDGET_MS);
        assert_eq!(p.remaining(), 3);
        // About 1 s each: one unit a call.
        for left in [2, 1, 0] {
            let r = p.step(&store, &mut sink, &*clock, CALL_BUDGET_MS);
            assert_eq!(r.published.len(), 1);
            assert_eq!(p.remaining(), left);
        }
        // Nothing left: a call does nothing.
        let calls = sink.calls.len();
        let r = p.step(&store, &mut sink, &*clock, CALL_BUDGET_MS);
        assert_eq!(r, Report::default());
        assert_eq!(sink.calls.len(), calls);
        assert_eq!(p.total().published.len(), 6);
        assert_eq!(sink.datasets().len(), 6);
        // Newest run first.
        assert_eq!(p.total().published[0].dataset, "d5");
    }

    #[test]
    fn fields_the_store_has_are_replaced_not_published_again() {
        let store = MemStore::default();
        put(
            &store,
            "d",
            "GFS",
            T0,
            vec![
                pub_field(Quantity::Wind, 3, 3, 2, T0),
                pub_field(Quantity::Rain, 3, 3, 2, T0),
            ],
        );
        let mut sink = FakeSink::default();
        let clock = FakeClock::default();
        Publisher::new(units(&store)).step(&store, &mut sink, &clock, u64::MAX);
        assert_eq!(sink.fields.len(), 2);
        // The same again (the plugin restarted, the store kept its fields).
        let mut p = Publisher::new(units(&store));
        let r = p.step(&store, &mut sink, &clock, u64::MAX);
        assert_eq!(r.published.len(), 2);
        assert_eq!(sink.fields.len(), 2, "no duplicates");
        let again: Vec<_> = sink.calls.iter().skip(3).cloned().collect();
        assert_eq!(again[0], "list");
        assert!(again[1].starts_with("replace "), "{again:?}");
        assert!(again[2].starts_with("replace "), "{again:?}");
    }

    #[test]
    fn a_damaged_dataset_is_named_and_the_others_still_publish() {
        let store = MemStore::default();
        put(
            &store,
            "bad",
            "Broken.grb",
            T0 + H,
            vec![pub_field(Quantity::Wind, 3, 3, 2, T0)],
        );
        put(
            &store,
            "good",
            "GFS",
            T0,
            vec![pub_field(Quantity::Wind, 3, 3, 2, T0)],
        );
        // Cut grids.bin of the first one short.
        let name = datasets::grids_path("bad");
        let len = store.size(&name).unwrap().unwrap();
        store.set_size(&name, len - 10).unwrap();
        let mut sink = FakeSink::default();
        let mut p = Publisher::new(units(&store));
        let r = p.step(&store, &mut sink, &FakeClock::default(), u64::MAX);
        assert_eq!(names(&r), ["good:Wind"]);
        assert_eq!(r.bad.len(), 1);
        assert_eq!(r.bad[0].name, "Broken.grb");
        assert!(!r.bad[0].reason.is_empty());
        assert!(!r.full);
    }

    #[test]
    fn the_second_part_not_fitting_takes_the_first_back() {
        let store = MemStore::default();
        let mut p0 = pub_field(Quantity::PressureMsl, 100, 100, 2, T0);
        p0.east = 180.0;
        p0.west = 170.0;
        let mut p1 = pub_field(Quantity::PressureMsl, 100, 100, 2, T0);
        p1.part = 1;
        p1.west = -180.0;
        p1.east = -170.0;
        put(&store, "x", "GFS", T0, vec![p0, p1]);
        // Room for one part (80 KB) but not two.
        let mut sink = FakeSink::with_budget(100_000);
        let mut p = Publisher::new(units(&store));
        let r = p.step(&store, &mut sink, &FakeClock::default(), u64::MAX);
        assert!(r.published.is_empty());
        assert!(r.full);
        assert!(
            sink.fields.is_empty(),
            "half a field is not left on the chart"
        );
    }

    #[test]
    fn a_busy_store_keeps_the_unit_for_the_next_call() {
        let store = MemStore::default();
        put(
            &store,
            "d",
            "GFS",
            T0,
            vec![pub_field(Quantity::Wind, 3, 3, 2, T0)],
        );
        let mut sink = FakeSink {
            busy: 1,
            ..FakeSink::default()
        };
        let mut p = Publisher::new(units(&store));
        let clock = FakeClock::default();
        let r = p.step(&store, &mut sink, &clock, u64::MAX);
        assert!(r.published.is_empty());
        assert_eq!(p.remaining(), 1);
        let r = p.step(&store, &mut sink, &clock, u64::MAX);
        assert_eq!(r.published.len(), 1);
        assert_eq!(p.remaining(), 0);
    }

    #[test]
    fn forgetting_a_dataset_drops_its_waiting_units() {
        let store = MemStore::default();
        put(
            &store,
            "a",
            "GFS",
            T0 + H,
            vec![pub_field(Quantity::Wind, 3, 3, 2, T0)],
        );
        put(
            &store,
            "b",
            "ECMWF",
            T0,
            vec![pub_field(Quantity::Wind, 3, 3, 2, T0)],
        );
        let mut p = Publisher::new(units(&store));
        assert_eq!(p.remaining(), 2);
        p.forget("a");
        assert_eq!(p.remaining(), 1);
        let mut sink = FakeSink::default();
        let r = p.step(&store, &mut sink, &FakeClock::default(), u64::MAX);
        assert_eq!(names(&r), ["b:Wind"]);
    }

    #[test]
    fn a_refused_field_is_named_and_the_next_still_goes() {
        let store = MemStore::default();
        put(
            &store,
            "a",
            "GFS",
            T0 + H,
            vec![pub_field(Quantity::Wind, 3, 3, 2, T0)],
        );
        put(
            &store,
            "b",
            "ECMWF",
            T0,
            vec![pub_field(Quantity::Wind, 3, 3, 2, T0)],
        );
        // Make the first publish an "exists" refusal.
        let mut sink = FakeSink::default();
        let (m, g) = request("a", "GFS", T0 + H, &pub_field(Quantity::Wind, 3, 3, 2, T0));
        sink.publish(m, g).unwrap();
        sink.fail_list = true; // the plugin cannot see it, so publish is refused
        let mut p = Publisher::new(units(&store));
        let r = p.step(&store, &mut sink, &FakeClock::default(), u64::MAX);
        assert_eq!(names(&r), ["b:Wind"]);
        assert_eq!(r.not_on_chart.len(), 1);
        assert_eq!(r.not_on_chart[0].unit.dataset, "a");
        assert!(r.not_on_chart[0].reason.contains("exists"));
        assert!(!r.full);
    }

    #[test]
    fn a_field_is_handed_over_whole_and_exact_without_extra_room() {
        let store = MemStore::default();
        let f = pub_field(Quantity::Wind, 30, 20, 5, T0);
        let want = f.values.clone();
        put(&store, "d", "GFS", T0, vec![f]);
        let mut sink = FakeSink::default();
        let mut p = Publisher::new(units(&store));
        p.step(&store, &mut sink, &FakeClock::default(), u64::MAX);
        assert_eq!(sink.fields.len(), 1);
        assert_eq!(sink.slack, 0, "no grid has room it does not use");
        assert_eq!(
            sink.values_of("d").concat(),
            want,
            "the values are as saved"
        );
    }

    #[test]
    fn a_saved_field_over_the_byte_cap_is_named_and_never_read() {
        let store = MemStore::default();
        let mut idx = put(
            &store,
            "big",
            "GFS",
            T0,
            vec![pub_field(Quantity::Wind, 4, 4, 2, T0)],
        );
        put(
            &store,
            "ok",
            "ECMWF",
            T0 - H,
            vec![pub_field(Quantity::PressureMsl, 4, 4, 2, T0)],
        );
        // The index of "big" says its field is 86 MB (as a file saved by an
        // older version could).
        let e = &mut idx.fields[0];
        e.columns = 1400;
        e.rows = 700;
        e.steps = 11;
        e.len = 56 + 8 * 11 + 4 * 2 * 1400 * 700 * 11;
        store::write_new(
            &store,
            "datasets/big/index.json",
            &serde_json::to_vec(&idx).unwrap(),
        )
        .unwrap();
        let mut sink = FakeSink::default();
        let mut p = Publisher::new(units(&store));
        store.grids_read_bytes.set(0);
        let r = p.step(&store, &mut sink, &FakeClock::default(), u64::MAX);
        assert_eq!(names(&r), ["ok:Pressure"], "the other one still goes");
        assert_eq!(r.not_on_chart.len(), 1);
        assert_eq!(r.not_on_chart[0].unit.dataset, "big");
        assert!(r.not_on_chart[0].reason.contains("too big"), "{r:?}");
        assert_eq!(
            store.grids_read_bytes.get(),
            4 * 4 * 2 * 4 + 56 + 16_u64,
            "only the other dataset's record was read"
        );
    }

    #[test]
    fn a_busy_store_between_parts_takes_the_first_part_back() {
        let store = MemStore::default();
        let mut a = pub_field(Quantity::Wind, 3, 2, 2, T0);
        a.west = 170.0;
        a.east = 180.0;
        let mut b = pub_field(Quantity::Wind, 3, 2, 2, T0);
        b.part = 1;
        b.west = -180.0;
        b.east = -170.0;
        put(&store, "d", "GFS", T0, vec![a, b]);
        let mut sink = FakeSink {
            busy_after: Some(1),
            ..FakeSink::default()
        };
        let mut p = Publisher::new(units(&store));
        let r = p.step(&store, &mut sink, &FakeClock::default(), u64::MAX);
        assert!(r.published.is_empty());
        assert!(
            sink.fields.is_empty(),
            "no lone part 0 is left on the chart"
        );
        assert_eq!(p.remaining(), 1, "the pair waits for the next call");
        let r = p.step(&store, &mut sink, &FakeClock::default(), u64::MAX);
        assert_eq!(names(&r), ["d:Wind"]);
        assert_eq!(sink.fields.len(), 2);
    }

    /// Three datasets of one size fit; the fourth makes the store drop the
    /// one used least recently.
    fn evicting_setup() -> (MemStore, FakeSink) {
        let store = MemStore::default();
        // GFS: the newest run covers +3h..+5h; older runs each add times.
        put(
            &store,
            "a-new",
            "GFS",
            T0 + 10 * H,
            vec![pub_field(Quantity::Wind, 2, 2, 3, T0 + 3 * H)],
        );
        put(
            &store,
            "b-new",
            "ECMWF",
            T0 + 9 * H,
            vec![pub_field(Quantity::Wind, 2, 2, 3, T0 + 3 * H)],
        );
        for (id, run, from) in [("a-old1", 5, 0), ("a-old2", 4, -3), ("a-old3", 3, 6)] {
            put(
                &store,
                id,
                "GFS",
                T0 + run * H,
                vec![pub_field(Quantity::Wind, 2, 2, 3, T0 + from * H)],
            );
        }
        // One field is 3 steps x 8 values x 4 bytes = 96 bytes.
        let sink = FakeSink {
            evict: true,
            ..FakeSink::with_budget(3 * 96)
        };
        (store, sink)
    }

    #[test]
    fn an_evicted_dataset_is_forgotten_and_the_older_fill_ins_stop() {
        let (store, mut sink) = evicting_setup();
        let clock = Rc::new(FakeClock::default());
        sink.clock = Some(clock.clone());
        sink.cost_ms = 400;
        let mut p = Publisher::new(units(&store));
        assert_eq!(p.remaining(), 5);
        // The newest runs and the first fill-in fit (3 units in 1 s).
        let r = p.step(&store, &mut sink, &*clock, 1_000);
        assert_eq!(names(&r), ["a-new:Wind", "b-new:Wind", "a-old1:Wind"]);
        // The next fill-in needs room: the store drops the dataset used
        // least recently, which is the newest GFS run.
        let r = p.step(&store, &mut sink, &*clock, 0);
        assert_eq!(names(&r), ["a-old2:Wind"]);
        assert_eq!(sink.datasets(), ["a-old1", "a-old2", "b-new"]);
        assert_eq!(sink.notices.len(), 1);
        for id in std::mem::take(&mut sink.notices) {
            assert_eq!(p.dropped(&id).as_deref(), Some("a-new"));
        }
        assert!(
            !p.shown_datasets().contains("a-new"),
            "it is not on the chart any more"
        );
        assert_eq!(p.remaining(), 0, "the fill-ins still waiting are dropped");
        // Opening it again publishes, it does not replace a field that is gone.
        let again = units(&store)
            .into_iter()
            .filter(|u| u.dataset == "a-new")
            .collect();
        p.prepend(again);
        let calls = sink.calls.len();
        let r = p.step(&store, &mut sink, &*clock, u64::MAX);
        assert_eq!(names(&r), ["a-new:Wind"], "{r:?}");
        assert!(
            sink.calls[calls..]
                .iter()
                .all(|c| !c.starts_with("replace")),
            "{:?}",
            &sink.calls[calls..]
        );
    }

    #[test]
    fn a_dropped_newest_run_ends_the_fill_ins_but_not_the_other_newest_runs() {
        let (store, mut sink) = evicting_setup();
        let mut p = Publisher::new(units(&store));
        // One unit goes: the newest GFS run.
        let r = p.step(&store, &mut sink, &FakeClock::default(), 0);
        assert_eq!(names(&r), ["a-new:Wind"]);
        assert_eq!(p.remaining(), 4);
        let id = sink.fields[0].0.clone();
        assert_eq!(p.dropped(&id).as_deref(), Some("a-new"));
        // The ECMWF run is a newest run too; only the three older GFS runs go.
        assert_eq!(p.remaining(), 1);
        // A field it never heard of changes nothing.
        assert_eq!(p.dropped("nope"), None);
        assert_eq!(p.remaining(), 1);
    }
}
