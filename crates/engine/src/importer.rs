//! Imported history (TeslaMate's backup, TeslaFi's data download), stored beside the CAN-derived history and marked
//! by source: [`DbSink`] is the [`import::Sink`] that puts an import's rows into the db as [`model::Source::Teslamate`]
//! or [`model::Source::Teslafi`] (its points in that site's own stream). A CAN rebuild only ever replaces CAN rows
//! ([`db::Db::replace_window`]), so imported rows stay whatever is rebuilt.
//!
//! Imported rows get ids of their own (the top bit set, the next one for TeslaFi's, then the car, then the import's
//! id: TeslaMate's, or a TeslaFi row's start in seconds), so they never meet a CAN row's id nor each other's, and
//! importing the same file again replaces them in place. Each car's [`import::ImportState`] is kept so a newer backup
//! or month adds only what is new.

use crate::pipeline::merge_points;
use crate::placing::PlaceExtra;
use crate::query::imports::{TeslafiFiles, TeslafiSettings};
use crate::query::places::Price;
use crate::records::{self, NS};
use crate::{Engine, Event, Result, lock, now_ms};
use db::{StateRow, UpdateRow};
use import::{AddressRow, Batch, CarReport, ImportState, PlaceRow, SinkError, Target, TmCar};
use model::{Car, CarId, ChargePoint, Sample, Source};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const TM_BIT: u64 = 1 << 63;

/// Set (with [`TM_BIT`]) on TeslaFi rows' ids. TeslaMate rows' ids hold the car in the bits below it (a car id past
/// 2^22 would reach it; ids are given from 1 up).
const TF_BIT: u64 = 1 << 62;

/// The id an imported TeslaMate row gets.
pub fn imported_id(car: CarId, tm_id: i64) -> u64 {
    TM_BIT | ((u64::from(car) & 0x7F_FFFF) << 40) | (u64::try_from(tm_id).unwrap_or(0) & 0xFF_FFFF_FFFF)
}

/// The id a row imported from `source` gets.
pub fn imported_id_of(source: Source, car: CarId, id: i64) -> u64 {
    match source {
        Source::Teslafi => {
            TM_BIT | TF_BIT | ((u64::from(car) & 0x3F_FFFF) << 40) | (u64::try_from(id).unwrap_or(0) & 0xFF_FFFF_FFFF)
        }
        _ => imported_id(car, id),
    }
}

/// Whether an id is an imported TeslaFi row's.
pub fn is_teslafi_id(id: u64) -> bool {
    id & TM_BIT != 0 && id & TF_BIT != 0
}

/// Whether an id is an imported row's.
pub fn is_imported(id: u64) -> bool {
    id & TM_BIT != 0
}

/// Whether an id is a TeslaFi row's.
pub(crate) fn is_teslafi(id: u64) -> bool {
    id & (TM_BIT | TF_BIT) == TM_BIT | TF_BIT
}

fn again_key(car: CarId) -> String {
    format!("car/{car}/teslafi-read-again")
}

/// Whether a TeslaFi import took away rows of a car to read their stretch again and has not stored them all yet (one
/// cut part way is run again, also after a restart): what is kept for those rows waits for them.
pub(crate) fn reading_again(db: &db::Db, car: CarId) -> Result<bool> {
    Ok(records::get::<bool>(db, NS, &again_key(car))?.unwrap_or(false))
}

/// Where a car of the backup goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    Car(CarId),
    /// A new car, made from the backup's record.
    New,
    LeaveOut,
    /// Held until an admin chooses its car ([`crate::rehome`]): rows of the files the import can't put on a car for
    /// sure.
    Hold,
}

/// Stand-in car ids of the lots an import holds (far above any real car's).
const HOLD_BASE: CarId = 0xFE00_0000;

/// Told of each car an import makes (the car of the file it is for, by its id in the file; the car made) before any row
/// goes on it, so the import's job can keep it: a run cut part way and started again goes on with that car rather than
/// make another beside it. An error ends the import before any row goes on the car.
#[derive(Clone)]
pub struct MadeHook(pub Arc<dyn Fn(i64, CarId) -> std::result::Result<(), String> + Send + Sync>);

impl std::fmt::Debug for MadeHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MadeHook")
    }
}

/// Stores an import's rows in the engine's db.
pub struct DbSink<'a> {
    engine: &'a Engine,
    /// TeslaMate car id → where it goes. A car not named here goes to the one car with the same VIN prefix (when no
    /// other car of the backup has had it), a new car when no car has it, and is refused as unmatched when that is not
    /// clear (two cars of the same model, year, plant and make share a prefix: only the serial tells them apart, and
    /// a car keeps only the prefix). Name every car here to be sure.
    pub matches: HashMap<i64, Match>,
    /// VIN prefixes matched by the prefix alone in this import, and the TeslaMate car each went with.
    by_prefix: HashMap<String, i64>,
    /// The currency imported charge costs are in (TeslaMate keeps none).
    pub currency: Option<String>,
    pub reports: Vec<CarReport>,
    /// Cars the import made, and the cars that got rows.
    pub made: Vec<CarId>,
    touched: BTreeSet<CarId>,
    spans: HashMap<CarId, (u64, u64)>,
    pub places_added: usize,
    pub addresses_seen: usize,
    /// The source the rows are stored as: [`Source::Teslamate`] (the default) or [`Source::Teslafi`].
    pub source: Source,
    /// Cars of the file that go with another of the file (TeslaMate car id → the one it goes with): their rows are
    /// that car's.
    pub joins: HashMap<i64, i64>,
    /// The `/imports` id the rows held for a car are kept under ([`Match::Hold`]); without one they are left out.
    pub hold_import: Option<String>,
    /// Where each car of the file went (after [`DbSink::joins`]).
    targets: HashMap<i64, Option<CarId>>,
    /// Stand-in id → the lot it fills.
    lots: HashMap<CarId, String>,
    /// The lots this import filled, by the car of the file each is for.
    pub held: Vec<(i64, String)>,
    /// Rows of earlier imports taken away (a TeslaFi drive over a month's end joined into one).
    pub removed: usize,
    /// Once set, the import ends before its next batch of rows (what it stored stays: a run again replaces it, as
    /// every row keeps its id).
    pub stop: Option<Arc<AtomicBool>>,
    /// Told of each car made, before any row goes on it.
    pub on_made: Option<MadeHook>,
}

impl<'a> DbSink<'a> {
    pub fn new(engine: &'a Engine) -> DbSink<'a> {
        DbSink {
            engine,
            matches: HashMap::new(),
            by_prefix: HashMap::new(),
            currency: None,
            reports: Vec::new(),
            made: Vec::new(),
            touched: BTreeSet::new(),
            spans: HashMap::new(),
            places_added: 0,
            addresses_seen: 0,
            source: Source::Teslamate,
            removed: 0,
            joins: HashMap::new(),
            hold_import: None,
            targets: HashMap::new(),
            lots: HashMap::new(),
            held: Vec::new(),
            stop: None,
            on_made: None,
        }
    }

    /// A sink storing rows imported from TeslaFi.
    pub fn teslafi(engine: &'a Engine) -> DbSink<'a> {
        DbSink { source: Source::Teslafi, ..DbSink::new(engine) }
    }

    fn id(&self, car: CarId, id: i64) -> u64 {
        imported_id_of(self.source, car, id)
    }

    fn is_stopped(&self) -> bool {
        self.stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed))
    }

    /// Before each write: an error once the import was stopped (a server stopping, a discard, a move), so a run that
    /// has read its whole file still ends between two batches rather than write on for minutes.
    fn go_on(&self) -> std::result::Result<(), SinkError> {
        let pause = self.engine.inner.import_batch_pause_ms.load(Ordering::SeqCst);
        if pause > 0 {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(pause);
            while !self.is_stopped() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        if self.is_stopped() {
            return Err(err("the import was stopped"));
        }
        Ok(())
    }

    fn widen(&mut self, car: CarId, a: u64, b: u64) {
        let s = self.spans.entry(car).or_insert((a, b));
        s.0 = s.0.min(a);
        s.1 = s.1.max(b);
        self.touched.insert(car);
    }

    /// Tells the pages what changed (call once the import is done).
    pub fn finish(&self) {
        // a run stopped (most often by the server stopping) starts no pass working out days ahead: it would wait on a
        // stopping engine's queue, which never drains, and hold the engine past its stop (the next start works out
        // every car's; a page makes what it needs meanwhile)
        let warm = !self.is_stopped() && !self.engine.is_stopping();
        for &car in &self.touched {
            // the days the import brought, worked out ahead for the pages' long periods
            if warm {
                self.engine.warm(Some(car));
            }
            let (a, b) = self.spans.get(&car).copied().unwrap_or((0, u64::MAX));
            self.engine.emit(Event::Rows {
                car,
                kinds: vec!["drives", "charges", "updates", "visits", "states"],
                from_ms: a,
                to_ms: b.saturating_add(1),
            });
            // the charges it brought without a cost
            self.engine.place_costs_in(car, a, b.saturating_add(1));
        }
        if self.places_added > 0 {
            self.engine.place_costs_soon();
        }
    }
}

fn err(e: impl std::fmt::Display) -> SinkError {
    e.to_string().into()
}

/// An import's own cost of a charge.
fn own_cost(source: Source, amount: f64, currency: &str) -> records::CostEntry {
    records::CostEntry {
        amount,
        currency: currency.to_string(),
        source: source.site().map_or("teslamate", model::ImportSite::word).into(),
        mode: None,
        entered: None,
        energy_basis: None,
        place: None,
        parts: Vec::new(),
        session_fee: None,
        gap_ms: 0,
        at_ms: now_ms(),
        cycle: None,
        of: None,
        billed: None,
        stood: None,
    }
}

/// A car's zone for an import whose times are local wall time: the owner's or its position's, `None` when it would
/// only be the server's default (UTC unless set: the import then reads the times where the rows were, before that).
pub(crate) fn car_zone_of(engine: &Engine, car: CarId) -> Option<String> {
    let c = engine.inner.db.car(car).ok().flatten()?;
    let (z, from) = engine.inner.car_zone(&c);
    (from != crate::tz::ZoneSource::Default).then_some(z)
}

/// The import state kept for a car.
pub fn import_state(db: &db::Db, car: CarId) -> Result<Option<ImportState>> {
    records::get(db, NS, &format!("car/{car}/import"))
}

/// Held while a car's import state is read and written back.
static STATE_WRITE: Mutex<()> = Mutex::new(());

/// Puts `source`'s own part of `new` (TeslaFi's stretches, else TeslaMate's marks) into the import state stored for
/// the car now. The other source's part stays as stored: an import holds the state it read at its start, and one of
/// the other source (a local TeslaMate catch-up beside a TeslaFi file) may have ended meanwhile.
pub(crate) fn put_import_state(db: &db::Db, car: CarId, source: Source, new: &ImportState) -> Result<()> {
    let _one = lock(&STATE_WRITE);
    let mut s = import_state(db, car)?.unwrap_or_default();
    match source {
        Source::Teslafi => {
            s.teslafi.clone_from(&new.teslafi);
        }
        _ => {
            s.version = new.version;
            s.tables.clone_from(&new.tables);
        }
    }
    records::put(db, NS, &format!("car/{car}/import"), &s)
}

impl DbSink<'_> {
    /// The car of the file `tm` goes with (itself, or the one [`DbSink::joins`] names, followed to its end).
    fn root(&self, tm: i64) -> i64 {
        let mut t = tm;
        for _ in 0..64 {
            match self.joins.get(&t) {
                Some(&j) if j != t => t = j,
                _ => break,
            }
        }
        t
    }

    /// A lot for the car of the file `root` (its stand-in id).
    fn lot(&mut self, root: i64, tm: &TmCar) -> Result<Option<CarId>, SinkError> {
        let Some(import) = self.hold_import.clone() else { return Ok(None) };
        let how = crate::rehome::HoldAs {
            import: Some(import),
            tm_car: Some(root),
            name: tm.name.clone().filter(|n| !n.trim().is_empty()),
            why: "no_vin".into(),
            ..Default::default()
        };
        let id = crate::rehome::open_lot(&self.engine.inner.db, self.source, &how, true).map_err(err)?;
        let stand_in = HOLD_BASE + self.lots.len() as CarId;
        self.lots.insert(stand_in, id.clone());
        self.held.push((root, id));
        Ok(Some(stand_in))
    }

    /// Where the car of the file `root` goes (asked with `tm`, a car of the file that goes with it): as matched, else
    /// the car here with its whole VIN, else the one car with its VIN prefix whose whole VIN is not known to be
    /// another, else a new car. Rows without a VIN the file ties to no car are held when not matched.
    fn resolve(&mut self, root: i64, tm: &TmCar) -> Result<Option<Target>, SinkError> {
        // a stopped run makes no car and writes nothing more for one: rows read before the stop (a reader's buffer)
        // are still parsed, and the first of a car not met yet would otherwise make it after the stop
        if self.is_stopped() {
            return Err(err("the import was stopped"));
        }
        let db = &self.engine.inner.db;
        let tag = tm.full_vin.as_ref().map(|v| crate::rehome::vin_tag(db, v));
        let m = match self.matches.get(&root) {
            Some(m) => *m,
            None if tm.needs_match => Match::Hold,
            None => {
                let prefix = tm.vin.as_ref().map(|v| v.vin_prefix.clone()).filter(|p| !p.is_empty());
                match prefix {
                    None => Match::New,
                    Some(p) => {
                        let unmatched = || {
                            err(format!(
                                "cars_unmatched: TeslaMate car {} shares its VIN prefix with another car; choose which \
                                 car it is",
                                tm.tm_id
                            ))
                        };
                        let key = format!("{p}/{}", tag.as_deref().unwrap_or(""));
                        if self.by_prefix.get(&key).is_some_and(|&other| other != root) {
                            return Err(unmatched());
                        }
                        let same = crate::rehome::cars_for_vin(db, &p, tag.as_deref()).map_err(err)?;
                        match same.as_slice() {
                            [] => Match::New,
                            [one] => {
                                self.by_prefix.insert(key, root);
                                Match::Car(*one)
                            }
                            _ => return Err(unmatched()),
                        }
                    }
                }
            }
        };
        let car = match m {
            Match::LeaveOut => return Ok(None),
            Match::Hold => return Ok(self.lot(root, tm)?.map(|car| Target { car, state: Default::default() })),
            Match::Car(c) => {
                if db.car(c).map_err(err)?.is_none() {
                    return Err(err(format!("no car {c}")));
                }
                // (TeslaMate's consumption factor, as a car made here gets it)
                fill_factor(self.engine, c, tm.efficiency_wh_km).map_err(err)?;
                c
            }
            Match::New => {
                let name = tm
                    .name
                    .clone()
                    .filter(|n| !n.trim().is_empty())
                    .or_else(|| tm.vin.as_ref().map(crate::pipeline::name_from_vin))
                    .unwrap_or_else(|| "Imported car".into());
                let c = db
                    .create_car(Car {
                        id: 0,
                        name: name.clone(),
                        vehicle_keys: Vec::new(),
                        preferred_key: None,
                        vin: tm.vin.clone(),
                        profile_setting: None,
                        time_zone: self.engine.inner.default_zone(),
                        time_zone_typed: Some(false),
                        efficiency_wh_km: tm.efficiency_wh_km,
                        created_ms: now_ms(),
                        inputs: Default::default(),
                    })
                    .map_err(err)?;
                self.made.push(c.id);
                if let Some(p) = tm.vin.as_ref().map(|v| v.vin_prefix.clone()).filter(|p| !p.is_empty()) {
                    self.by_prefix.entry(format!("{p}/{}", tag.as_deref().unwrap_or(""))).or_insert(root);
                }
                self.engine.emit(Event::Fleet { car: c.id, change: "added", name: Some(name) });
                // kept by the job before any row goes on the car: a run cut part way goes on with it when started again
                if let Some(h) = &self.on_made {
                    (h.0)(root, c.id).map_err(err)?;
                }
                c.id
            }
        };
        // what TeslaMate said of the car's build, for its `vehicle` facts (labelled `teslamate`)
        let build = model::vehicle::TextBuild {
            car_type: tm.model.clone(),
            trim_badging: tm.trim_badging.clone(),
            exterior_color: tm.exterior_color.clone(),
            wheel_type: tm.wheel_type.clone(),
            lfp_battery: tm.lfp_battery,
            ..Default::default()
        };
        if build != model::vehicle::TextBuild::default() {
            crate::query::vehicle::put_imported(db, car, &build).map_err(err)?;
        }
        // the car's whole VIN, as a keyed hash: a later import tells it from another car of its prefix
        if let Some(t) = &tag {
            crate::rehome::add_vin_tag(db, car, t).map_err(err)?;
        }
        let state = import_state(db, car).map_err(err)?.unwrap_or_default();
        Ok(Some(Target { car, state }))
    }

    /// A batch for a lot: its rows kept as they would be stored, to go on a car once one is chosen.
    fn hold_batch(&mut self, lot: &str, batch: Batch) -> Result<(), SinkError> {
        let db = &self.engine.inner.db;
        let src = self.source;
        let id = |tm: i64| imported_id_of(src, 0, tm);
        let mut b = crate::rehome::Bundle::new(src);
        match batch {
            Batch::Drives(rows) => {
                for r in rows {
                    let mut d = r.drive;
                    d.id = id(r.tm_id);
                    d.source = src;
                    b.spans.push((d.start_ms, d.end_ms));
                    b.drives.push(d);
                }
            }
            Batch::Charges(rows) => {
                for r in rows {
                    let mut c = r.charge;
                    c.id = id(r.tm_id);
                    c.source = src;
                    b.spans.push((c.start_ms, c.end_ms));
                    if let (Some(amount), Some(cur)) = (c.cost, &self.currency) {
                        b.costs.push((c.id, c.start_ms, own_cost(src, amount, cur)));
                    }
                    b.charges.push(c);
                }
            }
            Batch::ChargePoints(rows) => b.points = rows.into_iter().map(|r| r.point).collect(),
            Batch::Positions(rows) => b.samples = rows.into_iter().map(|r| r.sample).collect(),
            Batch::States(rows) => {
                for r in rows {
                    let mut sp = r.span;
                    sp.source = src;
                    b.spans.push((sp.start_ms, sp.end_ms));
                    b.states.push(StateRow { id: id(r.tm_id), span: sp });
                }
            }
            Batch::Updates(rows) => {
                for r in rows {
                    let mut u = r.update;
                    u.source = src;
                    b.spans.push((u.start_ms, u.end_ms.unwrap_or(u.start_ms)));
                    b.updates.push(UpdateRow { id: id(r.tm_id), update: u });
                }
            }
            // a joined row's halves, a stretch read again: what a lot holds is replaced whole when the import runs
            // again
            Batch::Removed(_) | Batch::Cleared(_) => return Ok(()),
        }
        let times = b.samples.iter().map(|p| p.t_ms).chain(b.points.iter().map(|p| p.t_ms));
        if let (Some(a), Some(z)) = (times.clone().min(), times.max()) {
            b.spans.push((a, z));
        }
        crate::rehome::hold(db, lot, b).map_err(err)
    }
}

impl import::Sink for DbSink<'_> {
    fn car(&mut self, tm: &TmCar) -> Result<Option<Target>, SinkError> {
        let root = self.root(tm.tm_id);
        if let Some(t) = self.targets.get(&root).copied() {
            let Some(car) = t else { return Ok(None) };
            let state = if self.lots.contains_key(&car) {
                Default::default()
            } else {
                import_state(&self.engine.inner.db, car).map_err(err)?.unwrap_or_default()
            };
            return Ok(Some(Target { car, state }));
        }
        let t = self.resolve(root, tm)?;
        self.targets.insert(root, t.as_ref().map(|t| t.car));
        Ok(t)
    }

    fn batch(&mut self, car: CarId, batch: Batch) -> Result<(), SinkError> {
        self.go_on()?;
        if let Some(lot) = self.lots.get(&car).cloned() {
            return self.hold_batch(&lot, batch);
        }
        let db = &self.engine.inner.db;
        match batch {
            Batch::Drives(rows) => {
                let v: Vec<model::Drive> = rows
                    .into_iter()
                    .map(|r| {
                        let mut d = r.drive;
                        d.id = self.id(car, r.tm_id);
                        d.car = car;
                        d.source = self.source;
                        d
                    })
                    .collect();
                if let (Some(a), Some(b)) = (v.iter().map(|d| d.start_ms).min(), v.iter().map(|d| d.end_ms).max()) {
                    self.widen(car, a, b);
                }
                db.upsert(car, &v).map_err(err)?;
            }
            Batch::Charges(rows) => {
                let mut v = Vec::with_capacity(rows.len());
                for r in rows {
                    let mut c = r.charge;
                    c.id = self.id(car, r.tm_id);
                    c.car = car;
                    c.source = self.source;
                    if let (Some(amount), Some(cur)) = (c.cost, &self.currency) {
                        let entry = own_cost(self.source, amount, cur);
                        crate::costs::put_imported(self.engine, car, &c, entry).map_err(err)?;
                    }
                    self.widen(car, c.start_ms, c.end_ms);
                    v.push(c);
                }
                db.upsert(car, &v).map_err(err)?;
            }
            Batch::ChargePoints(rows) => {
                let mut pts: Vec<ChargePoint> = rows.into_iter().map(|r| r.point).collect();
                write_merged(db, car, self.source, &mut pts).map_err(err)?;
            }
            Batch::Positions(rows) => {
                let mut pts: Vec<Sample> = rows.into_iter().map(|r| r.sample).collect();
                if let (Some(a), Some(b)) = (pts.iter().map(|p| p.t_ms).min(), pts.iter().map(|p| p.t_ms).max()) {
                    self.widen(car, a, b);
                }
                write_merged(db, car, self.source, &mut pts).map_err(err)?;
            }
            Batch::States(rows) => {
                let v: Vec<StateRow> = rows
                    .into_iter()
                    .map(|r| {
                        let mut span = r.span;
                        span.car = car;
                        span.source = self.source;
                        StateRow { id: self.id(car, r.tm_id), span }
                    })
                    .collect();
                db.upsert(car, &v).map_err(err)?;
            }
            Batch::Updates(rows) => {
                let v: Vec<UpdateRow> = rows
                    .into_iter()
                    .map(|r| {
                        let mut update = r.update;
                        update.car = car;
                        update.source = self.source;
                        UpdateRow { id: self.id(car, r.tm_id), update }
                    })
                    .collect();
                db.upsert(car, &v).map_err(err)?;
            }
            Batch::Removed(rows) => {
                let ids = |t: import::Table| -> Vec<u64> {
                    rows.iter().filter(|(x, _)| *x == t).map(|(_, id)| self.id(car, *id)).collect()
                };
                let mut n = 0;
                let charges = ids(import::Table::ChargingProcesses);
                let mut gone = Vec::new();
                for &id in &charges {
                    gone.extend(db.get::<model::Charge>(car, id).map_err(err)?);
                }
                n += db.delete::<model::Drive>(car, &ids(import::Table::Drives)).map_err(err)?;
                n += db.delete::<model::Charge>(car, &charges).map_err(err)?;
                n += db.delete::<StateRow>(car, &ids(import::Table::States)).map_err(err)?;
                n += db.delete::<UpdateRow>(car, &ids(import::Table::Updates)).map_err(err)?;
                self.removed += n;
                self.touched.insert(car);
                for c in gone {
                    // (told of with the rest: the cost its place gave it goes)
                    self.widen(car, c.start_ms, c.end_ms);
                }
            }
            Batch::Cleared(spans) => {
                // (marked before the first row goes, until the car's import is done)
                if self.source == Source::Teslafi {
                    records::put(db, NS, &again_key(car), &true).map_err(err)?;
                }
                for (a, b) in spans {
                    let d = db.delete_imported_window(car, self.source, a, b.saturating_add(1)).map_err(err)?;
                    self.removed += d.drives + d.charges + d.states + d.updates;
                    self.widen(car, a, b);
                }
            }
        }
        Ok(())
    }

    /// The updates a car's TeslaFi rows said waited, kept with the car's history of them ([`crate::offers`]).
    fn updates_offered(&mut self, car: CarId, offers: Vec<import::UpdateOffered>) -> Result<(), SinkError> {
        self.go_on()?;
        let db = &self.engine.inner.db;
        let offers = crate::offers::from_rows(offers);
        if let Some(lot) = self.lots.get(&car) {
            let mut b = crate::rehome::Bundle::new(self.source);
            b.update_offers = offers;
            return crate::rehome::hold(db, lot, b).map_err(err);
        }
        let new = crate::offers::add_imported(db, car, &offers).map_err(err)?;
        if let (true, Some(first), Some(last)) = (new, offers.first(), offers.last()) {
            self.widen(car, first.first_ms, last.last_ms);
        }
        Ok(())
    }

    /// The costs of charges an earlier import stored, in the currency this one was told (without one they stay as they
    /// are): a charge that has no cost of its import's own yet gets it, over its place's price.
    fn charge_costs(&mut self, rows: Vec<import::SeenCost>) -> Result<(), SinkError> {
        let Some(currency) = self.currency.clone() else { return Ok(()) };
        self.go_on()?;
        for r in rows {
            if self.lots.contains_key(&r.car) {
                continue;
            }
            let id = self.id(r.car, r.tm_id);
            let ch = self.engine.inner.db.get::<model::Charge>(r.car, id).map_err(err)?;
            // (another start: a row of another TeslaMate database with the same number)
            let Some(ch) = ch.filter(|c| c.start_ms == r.start_ms) else { continue };
            if crate::costs::has_imports_own(self.engine, r.car, &ch).map_err(err)? {
                continue;
            }
            let entry = own_cost(self.source, r.cost, &currency);
            crate::costs::put_imported(self.engine, r.car, &ch, entry).map_err(err)?;
            self.widen(r.car, ch.start_ms, ch.end_ms);
        }
        Ok(())
    }

    fn time_zone(&mut self, car: CarId) -> Option<String> {
        if self.lots.contains_key(&car) {
            return None;
        }
        car_zone_of(self.engine, car)
    }

    fn places(&mut self, rows: Vec<PlaceRow>) -> Result<(), SinkError> {
        self.go_on()?;
        let db = &self.engine.inner.db;
        let have = db.places().map_err(err)?;
        let mut finished = false;
        for r in rows {
            // (a price per minute is kept as one typed here is: a plan of no price per kWh, the minutes beside it)
            let minutes = self.currency.as_deref().and_then(|cur| minutes_price(&r, cur));
            if let Some(h) = have.iter().find(|h| same_place(h, &r.place)) {
                if let Some(price) = minutes {
                    finished |= finish_place(self.engine, h, price).map_err(err)?;
                }
                if let Some(cur) = self.currency.as_deref() {
                    finished |= price_place(self.engine, h, &r, cur).map_err(err)?;
                }
                continue;
            }
            let mut p = r.place;
            p.radius_m = places::clamp_radius(p.radius_m);
            // TeslaMate keeps no currency: its prices are in the one the import was started with, and without one a
            // price could not be told apart from another currency's, so the place comes without it
            p.price = match (p.price.take(), &self.currency) {
                (Some(mut plan), Some(cur)) => {
                    if plan.currency.is_empty() {
                        plan.currency = cur.clone();
                    }
                    Some(plan)
                }
                (Some(plan), None) if !plan.currency.is_empty() => Some(plan),
                _ => None,
            };
            // (added without its price per minute, its plan stored last: cut off between, it has no price rather than a
            // price of 0, and the next start finishes it, or the next import of it where nothing is beside it yet,
            // [`finish_place`])
            let added = db.add_place(p).map_err(err)?;
            // every imported place says when it came, as one made here does
            let extra = PlaceExtra {
                per_minute: minutes.as_ref().and_then(|m| m.per_minute),
                price: minutes.clone(),
                created_ms: Some(now_ms()),
                ..Default::default()
            };
            crate::placing::set_extra(db, added.id, Some(&extra)).map_err(err)?;
            if let Some(m) = minutes {
                let plan = crate::query::places::plan_of(&m);
                db.update_place(model::Place { price: Some(plan), ..added }).map_err(err)?;
            }
            self.places_added += 1;
        }
        self.engine.places_changed();
        if finished {
            self.engine.place_costs_soon();
        }
        Ok(())
    }

    fn addresses(&mut self, rows: Vec<AddressRow>) -> Result<(), SinkError> {
        self.addresses_seen += rows.len();
        Ok(())
    }

    fn car_done(&mut self, report: CarReport, state: Option<ImportState>) -> Result<(), SinkError> {
        if let (Some(car), Some(state)) = (report.car.filter(|c| !self.lots.contains_key(c)), state) {
            let db = &self.engine.inner.db;
            let teslafi = self.source == Source::Teslafi;
            let again = teslafi && reading_again(db, car).map_err(err)?;
            // (the car's first TeslaFi import told of the updates its rows did: no start reads its files for them)
            if teslafi && !again {
                let had = import_state(db, car).map_err(err)?.and_then(|s| s.teslafi);
                if had.is_none_or(|t| t.pieces.is_empty()) {
                    crate::offers::note_looked(db, car).map_err(err)?;
                }
            }
            put_import_state(db, car, self.source, &state).map_err(err)?;
            if again {
                db.kv().delete(NS, &again_key(car)).map_err(err)?;
            }
        }
        self.reports.push(report);
        Ok(())
    }
}

/// Whether a place here is the one `p` of an import's file: its name, and one's centre in the other's circle.
fn same_place(here: &model::Place, p: &model::Place) -> bool {
    here.name == p.name
        && places::distance_m(here.lat, here.lon, p.lat, p.lon) < here.radius_m.max(places::clamp_radius(p.radius_m))
}

/// The price of a place that TeslaMate bills by the minute (its row has no price of its own then).
fn minutes_price(r: &PlaceRow, currency: &str) -> Option<Price> {
    let per_minute = r.per_minute_price.filter(|_| r.place.price.is_none())?;
    Some(Price {
        currency: currency.to_string(),
        per_kwh: None,
        per_minute: Some(per_minute),
        rates: Vec::new(),
        session_fee: r.session_fee,
        tiers: None,
    })
}

/// Whether the import that brought a place may have been cut off before all of its price was stored. A server before
/// stored a plan of 0 per kWh first and what is beside it (the price per minute, when it came) after: nothing beside it
/// then. This one stores the plan last. A place saved or changed on its page has a version, and is never one.
fn cut_off(p: &model::Place, extra: Option<&PlaceExtra>) -> bool {
    match extra {
        None => p.price.as_ref().is_none_or(|x| x.per_kwh == 0.0 && x.rates.is_empty()),
        Some(x) => x.version == 0 && x.prices.is_empty() && x.price.is_some() && p.price.is_none(),
    }
}

/// Gives a place whose import was cut off ([`cut_off`]) its price per minute, and takes off the costs its charges were
/// given at 0 meanwhile (the caller asks for them to be priced: [`Engine::place_costs_soon`]). Answers whether it was
/// one. The costs go first, and what is beside its plan is stored after them, so a stop in between leaves it to be
/// finished again.
fn finish_place(e: &Engine, here: &model::Place, price: Price) -> crate::Result<bool> {
    let db = &e.inner.db;
    let extra = crate::placing::extra(db, here.id)?;
    if !cut_off(here, extra.as_ref()) {
        return Ok(false);
    }
    for car in crate::rehome::car_ids(e)? {
        // (those put aside behind a typed cost first: none comes back once its charge was looked at)
        crate::costs::drop_behind_at(e, car, here.id)?;
        for ch in crate::pipeline::all_rows::<model::Charge>(db, car, 0, u64::MAX, None)? {
            records::change_costs(db, car, ch.start_ms, |all| {
                let its = all.get(&ch.id).is_some_and(|k| k.source == "tariff" && k.place == Some(here.id));
                its && all.remove(&ch.id).is_some()
            })?;
        }
    }
    let plan = crate::query::places::plan_of(&price);
    let extra = extra.unwrap_or_default();
    let extra = PlaceExtra {
        per_minute: price.per_minute,
        created_ms: extra.created_ms.or(Some(now_ms())),
        price: Some(price),
        ..extra
    };
    crate::placing::set_extra(db, here.id, Some(&extra))?;
    if here.price.is_none() {
        db.update_place(model::Place { price: Some(plan), ..here.clone() })?;
    }
    e.places_changed();
    tracing::info!("place {}: its import was cut off before its price per minute was stored; finished now", here.id);
    Ok(true)
}

/// Gives a place an import told no currency brought without its price the one TeslaMate has for it (`r`), in
/// `currency`. Never one that has a price, nor one saved or changed on its page. Answers whether it was one (the
/// caller asks for its charges to be priced: [`Engine::place_costs_soon`]).
fn price_place(e: &Engine, here: &model::Place, r: &PlaceRow, currency: &str) -> crate::Result<bool> {
    let db = &e.inner.db;
    let extra = crate::placing::extra(db, here.id)?.unwrap_or_default();
    let untouched = extra.version == 0 && extra.prices.is_empty() && extra.price.is_none();
    if here.price.is_some() || !untouched {
        return Ok(false);
    }
    let minutes = minutes_price(r, currency);
    let plan = match (&minutes, &r.place.price) {
        (Some(m), _) => crate::query::places::plan_of(m),
        (None, Some(p)) => model::PricePlan { currency: currency.to_string(), ..p.clone() },
        (None, None) => return Ok(false),
    };
    // (its plan is stored last, as when the import brings it: cut off between, the next start finishes it)
    if let Some(m) = minutes {
        let extra = PlaceExtra { per_minute: m.per_minute, price: Some(m), ..extra };
        crate::placing::set_extra(db, here.id, Some(&extra))?;
    }
    db.update_place(model::Place { price: Some(plan), ..here.clone() })?;
    e.places_changed();
    Ok(true)
}

/// What of a car's TeslaMate charges waits for a currency (TeslaMate keeps none).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NoCurrency {
    /// Charges that came with a cost and have none of their import's own.
    pub charges: u64,
    /// The currency of a charge that has its import's own.
    pub known: Option<String>,
}

/// The TeslaMate charges of `car` that came with a cost their import was told no currency for.
pub fn without_currency(e: &Engine, car: CarId) -> Result<NoCurrency> {
    let db = &e.inner.db;
    let mut out = NoCurrency::default();
    for ch in crate::pipeline::all_rows::<model::Charge>(db, car, 0, u64::MAX, Some(Source::Teslamate))? {
        if ch.cost.is_none() {
            continue;
        }
        if !crate::costs::has_imports_own(e, car, &ch)? {
            out.charges += 1;
        } else if out.known.is_none() {
            let kept = records::cost(db, car, ch.id, ch.start_ms)?;
            out.known = kept.filter(|k| crate::costs::imports_own(&ch, k)).map(|k| k.currency);
        }
    }
    Ok(out)
}

/// Gives the TeslaMate charges of `car` that came with a cost their import was told no currency for ([`NoCurrency`])
/// that cost, in `currency`: over their place's price, never over a typed cost. How many. Done again it does the rest.
pub fn price_teslamate_charges(e: &Engine, car: CarId, currency: &str) -> Result<u64> {
    let db = &e.inner.db;
    let (mut n, mut from_ms, mut to_ms) = (0, u64::MAX, 0);
    for ch in crate::pipeline::all_rows::<model::Charge>(db, car, 0, u64::MAX, Some(Source::Teslamate))? {
        let Some(amount) = ch.cost else { continue };
        e.stop_point()?;
        if crate::costs::has_imports_own(e, car, &ch)? {
            continue;
        }
        crate::costs::put_imported(e, car, &ch, own_cost(Source::Teslamate, amount, currency))?;
        n += 1;
        from_ms = from_ms.min(ch.start_ms);
        to_ms = to_ms.max(ch.end_ms);
    }
    if n > 0 {
        e.warm(Some(car));
        e.emit(Event::Rows { car, kinds: vec!["charges"], from_ms, to_ms: to_ms.saturating_add(1) });
    }
    Ok(n)
}

/// Reads a TeslaMate backup again for the prices of the places it brought without one ([`price_place`]), in
/// `currency`. How many got theirs. Nothing else is stored.
pub fn price_teslamate_places<R: std::io::Read>(
    e: &Engine,
    open: impl FnMut() -> std::io::Result<R>,
    currency: &str,
) -> std::result::Result<u64, import::Error> {
    let mut sink = PriceSink { engine: e, currency, priced: 0 };
    let read = import::import(open, &mut sink, &import::Options::default());
    let priced = sink.priced;
    if priced > 0 {
        e.place_costs_soon();
    }
    read.map(|_| priced)
}

struct PriceSink<'a> {
    engine: &'a Engine,
    currency: &'a str,
    priced: u64,
}

impl import::Sink for PriceSink<'_> {
    fn car(&mut self, _: &TmCar) -> Result<Option<Target>, SinkError> {
        Ok(None)
    }

    fn batch(&mut self, _: CarId, _: Batch) -> Result<(), SinkError> {
        Ok(())
    }

    fn places(&mut self, rows: Vec<PlaceRow>) -> Result<(), SinkError> {
        let have = self.engine.inner.db.places().map_err(err)?;
        for r in rows {
            if let Some(h) = have.iter().find(|h| same_place(h, &r.place))
                && price_place(self.engine, h, &r, self.currency).map_err(err)?
            {
                self.priced += 1;
            }
        }
        Ok(())
    }

    fn addresses(&mut self, _: Vec<AddressRow>) -> Result<(), SinkError> {
        Ok(())
    }

    fn car_done(&mut self, _: CarReport, _: Option<ImportState>) -> Result<(), SinkError> {
        Ok(())
    }
}

/// The places looked up in the kept uploads already ([`finish_cut_places`]), under this key of `engine`.
const CUT_LOOKED: &str = "places-cut-looked";

/// Finishes the places whose import was cut off before their price per minute was stored ([`cut_off`]). One with the
/// price beside it has all it needs; one a server before left at 0 per kWh is looked up in the imports' kept uploads
/// ([`ReplaySink`] meets it there), once. Nothing is read or written where there is none.
pub(crate) fn finish_cut_places(e: &Engine) -> crate::Result<()> {
    let db = &e.inner.db;
    let looked: Vec<model::PlaceId> = records::get(db, NS, CUT_LOOKED)?.unwrap_or_default();
    let left = || -> crate::Result<Vec<model::PlaceId>> {
        let mut out = Vec::new();
        for p in db.places()? {
            let at_0 = p.price.is_some() && !looked.contains(&p.id);
            if at_0 && cut_off(&p, crate::placing::extra(db, p.id)?.as_ref()) {
                out.push(p.id);
            }
        }
        Ok(out)
    };
    for p in db.places()?.into_iter().filter(|p| p.price.is_none()) {
        if let Some(price) = crate::placing::extra(db, p.id)?.and_then(|x| x.price) {
            finish_place(e, &p, price)?;
        }
    }
    if left()?.is_empty() {
        return Ok(());
    }
    // (no web side that keeps uploads: nothing to look in)
    let Ok(Some(uploads)) = e.import_replay() else { return Ok(()) };
    for car in crate::rehome::car_ids(e)? {
        e.stop_point()?;
        if left()?.is_empty() {
            return Ok(());
        }
        if let Err(x) = uploads.drives(e, car) {
            // (the next start looks again)
            tracing::warn!("a place's price can't be looked up in the imports' kept uploads: {x:?}");
            return Ok(());
        }
    }
    let mut looked = looked.clone();
    looked.extend(left()?);
    records::put(db, NS, CUT_LOOKED, &looked)
}

/// Which cars of an import's file go to one car, for reading the file again ([`ReplaySink`]).
#[derive(Debug, Clone, Default)]
pub struct ReplayPlan {
    /// The car the rows are wanted for.
    pub car: CarId,
    /// The cars of the file (by their id in it) that were matched to it.
    pub mine: Vec<i64>,
    /// Cars of the file that go with another of the file (as [`DbSink::joins`]).
    pub joins: HashMap<i64, i64>,
}

impl ReplayPlan {
    /// The car of the file `tm` goes with (as [`DbSink::root`]).
    fn root(&self, tm: i64) -> i64 {
        let mut t = tm;
        for _ in 0..64 {
            match self.joins.get(&t) {
                Some(&j) if j != t => t = j,
                _ => break,
            }
        }
        t
    }
}

/// The sink of an import's file read again to get back the drives of one car: nothing is stored, no car made and
/// no state kept (a fresh state reads every row), the drives are only collected, with the ids the import gave them.
/// Only a place whose import was cut off gets the rest of its price ([`finish_place`]).
pub struct ReplaySink<'a> {
    engine: &'a Engine,
    plan: ReplayPlan,
    source: Source,
    drives: std::collections::BTreeMap<u64, model::Drive>,
    /// The updates the rows said waited.
    offers: Vec<import::UpdateOffered>,
}

impl<'a> ReplaySink<'a> {
    pub fn new(engine: &'a Engine, plan: ReplayPlan, source: Source) -> ReplaySink<'a> {
        ReplaySink { engine, plan, source, drives: Default::default(), offers: Vec::new() }
    }

    /// The updates the rows said waited (TeslaFi's).
    pub fn take_offers(&mut self) -> Vec<import::UpdateOffered> {
        std::mem::take(&mut self.offers)
    }

    /// The drives read, by start.
    pub fn into_drives(self) -> Vec<model::Drive> {
        let mut v: Vec<model::Drive> = self.drives.into_values().collect();
        v.sort_by_key(|d| (d.start_ms, d.id));
        v
    }
}

impl import::Sink for ReplaySink<'_> {
    fn car(&mut self, tm: &TmCar) -> Result<Option<Target>, SinkError> {
        let mine = self.plan.mine.contains(&self.plan.root(tm.tm_id));
        Ok(mine.then(|| Target { car: self.plan.car, state: Default::default() }))
    }

    fn batch(&mut self, car: CarId, batch: Batch) -> Result<(), SinkError> {
        // (a stop: years of TeslaFi rows are not read to their end; who asked writes nothing then)
        if self.source == Source::Teslafi && self.engine.is_stopping() {
            return Err(err("the server is stopping"));
        }
        match batch {
            Batch::Drives(rows) => {
                for r in rows {
                    let mut d = r.drive;
                    d.id = imported_id_of(self.source, car, r.tm_id);
                    d.car = car;
                    d.source = self.source;
                    self.drives.insert(d.id, d);
                }
            }
            Batch::Removed(rows) => {
                for (t, id) in rows {
                    if t == import::Table::Drives {
                        self.drives.remove(&imported_id_of(self.source, car, id));
                    }
                }
            }
            Batch::Cleared(spans) => {
                for (a, b) in spans {
                    self.drives.retain(|_, d| d.start_ms < a || d.start_ms > b);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn updates_offered(&mut self, _: CarId, offers: Vec<import::UpdateOffered>) -> Result<(), SinkError> {
        self.offers.extend(offers);
        Ok(())
    }

    fn time_zone(&mut self, car: CarId) -> Option<String> {
        car_zone_of(self.engine, car)
    }

    fn places(&mut self, rows: Vec<PlaceRow>) -> Result<(), SinkError> {
        let have = self.engine.inner.db.places().map_err(err)?;
        let mut finished = false;
        for r in rows {
            // (the currency the import was started with is the one the place was stored with)
            let here = have.iter().find(|h| same_place(h, &r.place));
            let Some((h, cur)) = here.and_then(|h| Some((h, &h.price.as_ref()?.currency))) else { continue };
            if let Some(price) = minutes_price(&r, cur) {
                finished |= finish_place(self.engine, h, price).map_err(err)?;
            }
        }
        if finished {
            self.engine.place_costs_soon();
        }
        Ok(())
    }

    fn addresses(&mut self, _: Vec<AddressRow>) -> Result<(), SinkError> {
        Ok(())
    }

    fn car_done(&mut self, _: CarReport, _: Option<ImportState>) -> Result<(), SinkError> {
        Ok(())
    }
}

/// The pass that gives cars the consumption factor of TeslaMate imports an older server left out, marked done for the
/// server ([`crate::rehome::done_once`]).
pub const TESLAMATE_FACTORS: &str = "teslamate-factors-v1";

/// Stores the consumption factor TeslaMate worked out for a car (Wh per km of rated range) with the car, when it has
/// none (never over the owner's or an earlier import's) and a car can have it. Whether it did. Behind an owner's own
/// figure it is kept, for when the owner takes that one away.
pub fn fill_factor(e: &Engine, car: CarId, factor: Option<f64>) -> Result<bool> {
    let Some(v) = factor.filter(|v| crate::query::battery::FACTOR_WH_PER_KM.contains(v)) else { return Ok(false) };
    let record = lock(&e.inner.car_record);
    let Some(mut c) = e.inner.db.car(car)? else { return Ok(false) };
    if c.efficiency_wh_km.is_none() {
        c.efficiency_wh_km = Some(v);
        e.inner.db.update_car(c)?;
        return Ok(true);
    }
    drop(record);
    crate::query::fleet::note_imported_factor(e, car, v)?;
    Ok(false)
}

/// The consumption factors a TeslaMate backup has for `cars` (their ids in it), Wh per km: it is read up to the last
/// of them only, and nothing is stored.
pub fn teslamate_factors<R: std::io::Read>(
    open: impl FnMut() -> std::io::Result<R>,
    cars: &[i64],
) -> std::result::Result<HashMap<i64, f64>, import::Error> {
    if cars.is_empty() {
        return Ok(HashMap::new());
    }
    let mut sink = FactorSink { wanted: cars.iter().copied().collect(), found: HashMap::new() };
    match import::import(open, &mut sink, &import::Options::default()) {
        Err(import::Error::Sink(_)) if sink.wanted.is_empty() => Ok(sink.found),
        Err(x) => Err(x),
        Ok(_) => Ok(sink.found),
    }
}

struct FactorSink {
    wanted: BTreeSet<i64>,
    found: HashMap<i64, f64>,
}

impl import::Sink for FactorSink {
    fn car(&mut self, tm: &TmCar) -> Result<Option<Target>, SinkError> {
        if self.wanted.remove(&tm.tm_id)
            && let Some(v) = tm.efficiency_wh_km
        {
            self.found.insert(tm.tm_id, v);
        }
        // (the rest of the backup is not read)
        if self.wanted.is_empty() { Err(err("every car asked for was read")) } else { Ok(None) }
    }

    fn batch(&mut self, _: CarId, _: Batch) -> Result<(), SinkError> {
        Ok(())
    }

    fn places(&mut self, _: Vec<PlaceRow>) -> Result<(), SinkError> {
        Ok(())
    }

    fn addresses(&mut self, _: Vec<AddressRow>) -> Result<(), SinkError> {
        Ok(())
    }

    fn car_done(&mut self, _: CarReport, _: Option<ImportState>) -> Result<(), SinkError> {
        Ok(())
    }
}

/// The pass that remembers lost TeslaFi stretches again, marked done for the server ([`crate::rehome::done_once`]).
/// (v2: months whose rows waited for a car and were given one since are looked for too.)
pub const TESLAFI_STRETCHES: &str = "teslafi-stretches-v2";

/// The pass over lost TeslaFi stretches has something to look at again: rows that waited for a car were given one.
pub fn teslafi_look_again(db: &db::Db) -> Result<()> {
    db.kv().delete(NS, &format!("rehome/{TESLAFI_STRETCHES}"))?;
    Ok(())
}

/// What [`teslafi_remember`] found in an import's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remembered {
    /// Every stretch of the car in them is remembered already.
    Nothing,
    /// So many stretches are remembered again.
    Back(usize),
    /// The rows the car holds are not the ones the files give read so (in another zone, or some were moved or taken
    /// away since): nothing was written.
    Otherwise,
}

/// Every TeslaFi row of `T` on `car` that overlaps `[a, b]`.
fn teslafi_rows<T: db::Item>(db: &db::Db, car: CarId, a: u64, b: u64) -> Result<Vec<T>> {
    let mut out = Vec::new();
    let mut q = db::Query::between(a, b.saturating_add(1)).oldest_first().limit(db::MAX_PAGE);
    q.source = Some(Source::Teslafi);
    loop {
        let page = db.list::<T>(car, &q)?;
        out.extend(page.items.into_iter().filter(|r| r.source() == Source::Teslafi));
        match page.next {
            Some(n) => q.after = Some(n),
            None => return Ok(out),
        }
    }
}

/// [`teslafi_rows`] as their id, start and end, by start.
fn teslafi_spans<T: db::Item>(db: &db::Db, car: CarId, a: u64, b: u64) -> Result<Vec<(u64, u64, u64)>> {
    let mut v: Vec<_> = teslafi_rows::<T>(db, car, a, b)?.iter().map(|r| (r.id(), r.start_ms(), r.end_ms())).collect();
    v.sort_unstable_by_key(|r| (r.1, r.2));
    Ok(v)
}

/// Whether `car` holds TeslaFi rows starting in `[from_ms, to_ms]` in no stretch its import state remembers: an older
/// server's TeslaMate import that ran beside the TeslaFi one put back the state it had read before. A car at the most
/// stretches kept forgets its oldest on purpose: `false`.
pub fn teslafi_unremembered(e: &Engine, car: CarId, from_ms: u64, to_ms: u64) -> Result<bool> {
    let db = &e.inner.db;
    let pieces = import_state(db, car)?.and_then(|s| s.teslafi).unwrap_or_default().pieces;
    if pieces.len() >= import::teslafi::Options::default().max_pieces {
        return Ok(false);
    }
    let mut known: Vec<(u64, u64)> = pieces.iter().map(|p| (p.first_ms, p.last_ms)).collect();
    known.sort_unstable();
    let outside = |rows: Vec<(u64, u64, u64)>| {
        rows.iter().map(|r| r.1).filter(|t| (from_ms..=to_ms).contains(t)).any(|t| {
            let k = known.partition_point(|p| p.1 < t);
            known.get(k).is_none_or(|p| p.0 > t)
        })
    };
    Ok(outside(teslafi_spans::<model::Drive>(db, car, from_ms, to_ms)?)
        || outside(teslafi_spans::<model::Charge>(db, car, from_ms, to_ms)?)
        || outside(teslafi_spans::<StateRow>(db, car, from_ms, to_ms)?))
}

/// How the car holds a row an import's files give ([`held_as`]).
#[derive(Debug, Clone, Copy)]
struct HeldAs {
    /// Under the same id.
    same: bool,
    /// All of it: the row, or a longer one it is a part of.
    whole: bool,
    /// All or a part of it.
    part: bool,
}

/// How `have` (by start) holds the row `id` from `a` to `b`.
fn held_as(have: &[(u64, u64, u64)], id: u64, a: u64, b: u64) -> HeldAs {
    let k = have.partition_point(|h| h.1 <= a);
    let (before, next) = (k.checked_sub(1).and_then(|k| have.get(k)), have.get(k));
    let same = [before, next].into_iter().flatten().any(|h| h.0 == id);
    let whole = before.is_some_and(|h| h.2 >= b);
    HeldAs { same, whole, part: same || whole || next.is_some_and(|h| h.1 < b && h.2 <= b) }
}

/// The rows of a file to write over what the car holds: those it holds only a part of (joined with a neighbour's now).
/// The parts they replace that are stored under ids of their own go to `removed`.
fn joined<T>(
    rows: Vec<T>,
    how: &[HeldAs],
    have: &[(u64, u64, u64)],
    span: impl Fn(&T) -> (i64, u64, u64),
    table: import::Table,
    removed: &mut BTreeSet<(import::Table, i64)>,
) -> Vec<T> {
    let mut out = Vec::new();
    for (r, h) in rows.into_iter().zip(how) {
        if h.whole || !h.part {
            continue;
        }
        let (own, a, b) = span(&r);
        let first = have.partition_point(|h| h.1 <= a);
        for x in have[first..].iter().take_while(|x| x.1 < b).filter(|x| x.2 <= b) {
            // (the import's own id, in the low bits: [`imported_id_of`])
            let id = i64::try_from(x.0 & 0xFF_FFFF_FFFF).unwrap_or(0);
            if id != own {
                removed.insert((table, id));
            }
        }
        out.push(r);
    }
    out
}

/// The car's TeslaFi states (`held`) once a lost stretch is remembered again, as the rows to write and the ids to take
/// away. One that runs over other states (the month after the lost one was joined to the month before it: a car asleep
/// at a month's end was asleep until it was seen again) ends where the first of them begins; what it held after the
/// last of them goes on from there, or from the first poll of the known stretch it is in (`firsts`, by time). A state
/// of the files (`file`) the car holds in parts is one row, never over a state of another kind.
fn states_right(
    held: Vec<import::StateRow>,
    file: Vec<import::StateRow>,
    firsts: &[u64],
) -> (Vec<import::StateRow>, Vec<i64>) {
    let mut rows = held.clone();
    rows.sort_by_key(|r| (r.span.start_ms, r.span.end_ms));
    let mut k = 0;
    while k < rows.len() {
        let (state, end) = (rows[k].span.state, rows[k].span.end_ms);
        let over = k + 1 + rows[k + 1..].iter().take_while(|r| r.span.start_ms < end).count();
        if let Some(other) = (k + 1..over).find(|&i| rows[i].span.state != state) {
            rows[k].span.end_ms = rows[other].span.start_ms;
            let last = over - 1;
            let until = rows[last].span.end_ms;
            if until < end && rows[last].span.state == state {
                rows[last].span.end_ms = end;
            } else if let Some(&first) = firsts.iter().find(|f| (until..end).contains(*f)) {
                let mut rest = rows[k].clone();
                rest.tm_id = i64::try_from(first / 1000).unwrap_or(0);
                (rest.span.start_ms, rest.span.end_ms) = (first, end);
                rows.insert(over, rest);
            }
        }
        k += 1;
    }
    for s in file {
        let k = rows.partition_point(|r| r.span.start_ms <= s.span.start_ms);
        let at = match k.checked_sub(1) {
            Some(i) if rows[i].span.end_ms >= s.span.end_ms => continue,
            Some(i) if rows[i].tm_id == s.tm_id => i,
            // (a row of the car begins before it and ends in it: not a part of it)
            Some(i) if rows[i].span.end_ms > s.span.start_ms => continue,
            _ => {
                let half = |r: &import::StateRow| r.span.start_ms < s.span.end_ms && r.span.end_ms <= s.span.end_ms;
                if !rows.get(k).is_some_and(half) {
                    continue;
                }
                let mut whole = s.clone();
                whole.span.end_ms = whole.span.start_ms;
                rows.insert(k, whole);
                k
            }
        };
        if rows[at].span.state != s.span.state {
            continue;
        }
        let mut end = s.span.end_ms;
        let mut next = at + 1;
        while next < rows.len() && rows[next].span.start_ms < end {
            if rows[next].span.state != s.span.state {
                end = rows[next].span.start_ms;
                break;
            }
            end = end.max(rows[next].span.end_ms);
            next += 1;
        }
        rows[at].span.end_ms = end;
        rows.drain(at + 1..next);
    }
    let now: BTreeSet<i64> = rows.iter().map(|r| r.tm_id).collect();
    let gone = held.iter().map(|r| r.tm_id).filter(|id| !now.contains(id)).collect();
    let was: HashMap<i64, &import::StateRow> = held.iter().map(|r| (r.tm_id, r)).collect();
    rows.retain(|r| was.get(&r.tm_id).is_none_or(|w| w.span != r.span));
    (rows, gone)
}

/// Hands rows to the sink a batch at a time.
fn put_rows<T>(
    to: &mut DbSink<'_>,
    car: CarId,
    rows: Vec<T>,
    batch: fn(Vec<T>) -> Batch,
) -> std::result::Result<(), import::Error> {
    let mut rows = rows.into_iter().peekable();
    while rows.peek().is_some() {
        let some: Vec<T> = rows.by_ref().take(2048).collect();
        import::Sink::batch(to, car, batch(some)).map_err(import::Error::Sink)?;
    }
    Ok(())
}

/// Reads an import's kept files again for one car and puts the stretches its import state lost
/// ([`teslafi_unremembered`]) back into it, with what that import then missed: a drive, charge or state over a month's
/// edge joined into one row, the update between two months listed. Nothing is written unless every drive and charge
/// the files give there is held by the car as the import stored it, so read in the zone they were (`s.time_zone`,
/// which must be said; `zone_from`: where it came from, kept with the stretches). Rows held already are left as they
/// are, and the state is written last: cut off, it is done again whole. The caller holds other TeslaFi imports off.
pub fn teslafi_remember<R: std::io::Read, I: IntoIterator<Item = std::io::Result<(String, R)>>>(
    e: &Engine,
    files: TeslafiFiles<R, I>,
    s: &TeslafiSettings,
    zone_from: Option<&str>,
    plan: ReplayPlan,
) -> std::result::Result<Remembered, import::Error> {
    let sink_err = |x: crate::Error| import::Error::Sink(err(x));
    let (db, car) = (&e.inner.db, plan.car);
    if reading_again(db, car).map_err(sink_err)? {
        return Err(import::Error::Sink(err("an import of the car that replaces rows was cut off: it goes first")));
    }
    let o = import::teslafi::Options {
        distance: s.distance_unit,
        temperature: s.temperature_unit,
        time_zone: s.time_zone.clone(),
        ..import::teslafi::Options::default()
    };
    let mut sink = StretchSink::new(e, plan);
    match files {
        TeslafiFiles::One(r) => import::teslafi::import(r, &mut sink, &o)?,
        TeslafiFiles::Several(f) => import::teslafi::import_files(f, &mut sink, &o)?,
    };
    let StretchSink { had, drives, charges, states, mut updates, removed, otherwise, done, .. } = sink;
    if otherwise {
        return Ok(Remembered::Otherwise);
    }
    let Some((report, mut state)) = done else { return Ok(Remembered::Nothing) };
    let Some(tf) = state.teslafi.as_mut() else { return Ok(Remembered::Nothing) };
    let mut back = 0;
    for p in &mut tf.pieces {
        if !had.pieces.iter().any(|h| (h.first_ms, h.last_ms) == (p.first_ms, p.last_ms)) {
            p.zone_from = zone_from.map(String::from);
            back += 1;
        }
    }
    if back == 0 {
        return Ok(Remembered::Nothing);
    }
    // (over the most stretches kept: the oldest would be forgotten again)
    if tf.pieces.len() != had.pieces.len() + back {
        return Ok(Remembered::Otherwise);
    }
    let held = e.teslafi_utc_hold_off(car).map_err(sink_err)?;
    let now = import_state(db, car).map_err(sink_err)?.and_then(|s| s.teslafi).unwrap_or_default();
    if now != had {
        return Err(import::Error::Sink(err("the car's import state changed meanwhile")));
    }
    let id = |tm: i64| imported_id_of(Source::Teslafi, car, tm);
    let drive = |r: &import::DriveRow| (r.tm_id, r.drive.start_ms, r.drive.end_ms);
    let charge = |r: &import::ChargeRow| (r.tm_id, r.charge.start_ms, r.charge.end_ms);
    let span = |r: &import::StateRow| (r.tm_id, r.span.start_ms, r.span.end_ms);
    let times = || drives.iter().map(drive).chain(charges.iter().map(charge)).chain(states.iter().map(span));
    let a = times().map(|r| r.1).min().unwrap_or(0);
    let b = times().map(|r| r.2).max().unwrap_or(0);
    let have_drives = teslafi_spans::<model::Drive>(db, car, a, b).map_err(sink_err)?;
    let have_charges = teslafi_spans::<model::Charge>(db, car, a, b).map_err(sink_err)?;
    let have_states = teslafi_spans::<StateRow>(db, car, a, b).map_err(sink_err)?;
    let how = |have: &[(u64, u64, u64)], r: (i64, u64, u64)| held_as(have, id(r.0), r.1, r.2);
    let d: Vec<HeldAs> = drives.iter().map(|r| how(&have_drives, drive(r))).collect();
    let c: Vec<HeldAs> = charges.iter().map(|r| how(&have_charges, charge(r))).collect();
    let st: Vec<HeldAs> = states.iter().map(|r| how(&have_states, span(r))).collect();
    // (a car that only stood there: its states tell)
    let all_held =
        if d.is_empty() && c.is_empty() { st.iter().all(|h| h.part) } else { d.iter().chain(&c).all(|h| h.part) };
    if !all_held || !d.iter().chain(&c).chain(&st).any(|h| h.same) {
        return Ok(Remembered::Otherwise);
    }
    // an update stored already, or between two stretches with one of the same version stored in between, is no new one
    let have_updates = teslafi_rows::<UpdateRow>(db, car, 0, u64::MAX).map_err(sink_err)?;
    updates.retain(|u| {
        let (a, b) = (u.update.start_ms, u.update.end_ms.unwrap_or(u.update.start_ms));
        !have_updates.iter().any(|h| {
            let (x, y) = (h.update.start_ms, h.update.end_ms.unwrap_or(h.update.start_ms));
            // (the same one whose start moved, with a stretch now in between, is written over)
            if h.id == id(u.tm_id) { x == a } else { h.update.version == u.update.version && x >= a && y <= b }
        })
    });
    // (the states apart, ends and halves: those the car holds tell what the files alone can't)
    let far = have_states.iter().map(|r| r.2).max().unwrap_or(b).max(b);
    let near = have_states.iter().map(|r| r.1).min().unwrap_or(a).min(a);
    let held_states = teslafi_rows::<StateRow>(db, car, near, far).map_err(sink_err)?;
    let own = |r: StateRow| {
        let tm_id = i64::try_from(r.id & 0xFF_FFFF_FFFF).ok().filter(|tm| id(*tm) == r.id)?;
        Some(import::StateRow { tm_id, offline: r.span.state == model::State::Unknown, span: r.span })
    };
    let firsts: Vec<u64> = had.pieces.iter().map(|p| p.first_ms).collect();
    let (states, gone_states) = states_right(held_states.into_iter().filter_map(own).collect(), states, &firsts);
    let mut gone: BTreeSet<(import::Table, i64)> =
        removed.into_iter().filter(|r| r.0 != import::Table::States).collect();
    gone.extend(gone_states.into_iter().map(|id| (import::Table::States, id)));
    let drives = joined(drives, &d, &have_drives, drive, import::Table::Drives, &mut gone);
    let charges = joined(charges, &c, &have_charges, charge, import::Table::ChargingProcesses, &mut gone);
    let mut to = DbSink::teslafi(e);
    put_rows(&mut to, car, drives, Batch::Drives)?;
    put_rows(&mut to, car, charges, Batch::Charges)?;
    put_rows(&mut to, car, states, Batch::States)?;
    put_rows(&mut to, car, updates, Batch::Updates)?;
    // (after the joined rows that hold them: cut off between, nothing is missing)
    put_rows(&mut to, car, gone.into_iter().collect(), Batch::Removed)?;
    import::Sink::car_done(&mut to, report, Some(state)).map_err(import::Error::Sink)?;
    drop(held);
    to.finish();
    Ok(Remembered::Back(back))
}

/// The pass that puts back the TeslaFi updates an older server lost, marked done for the server
/// ([`crate::rehome::done_once`]).
pub const TESLAFI_UPDATES: &str = "teslafi-updates-v1";

/// The updates between a car's TeslaFi stretches ([`import::teslafi::updates_between`]) that it does not hold as they
/// are: an older server took one away with a stretch read again in other units or another zone and never stored it
/// again, and kept the old start of one a later month narrowed. Only between two stretches whose rows the car still
/// holds at both ends (they may have been moved to another car), and not where one of the same version is stored in
/// between.
pub fn teslafi_updates_lost(e: &Engine, car: CarId) -> Result<Vec<import::UpdateRow>> {
    const DAY_MS: u64 = 86_400_000;
    let db = &e.inner.db;
    let pieces = import_state(db, car)?.and_then(|s| s.teslafi).unwrap_or_default().pieces;
    let want = import::teslafi::updates_between(&pieces);
    if want.is_empty() {
        return Ok(Vec::new());
    }
    let have = teslafi_rows::<UpdateRow>(db, car, 0, u64::MAX)?;
    let holds = |a: u64, b: u64| -> Result<bool> {
        Ok(!teslafi_spans::<StateRow>(db, car, a, b)?.is_empty()
            || !teslafi_spans::<model::Drive>(db, car, a, b)?.is_empty()
            || !teslafi_spans::<model::Charge>(db, car, a, b)?.is_empty())
    };
    // (the part of the stretch a poll is in that is within a day of it)
    let near = |t: u64| {
        let p = pieces.iter().find(|p| (p.first_ms..=p.last_ms).contains(&t));
        p.map(|p| (p.first_ms.max(t.saturating_sub(DAY_MS)), p.last_ms.min(t.saturating_add(DAY_MS))))
    };
    let mut out = Vec::new();
    for u in want.into_values() {
        let (a, b) = (u.update.start_ms, u.update.end_ms.unwrap_or(u.update.start_ms));
        let id = imported_id_of(Source::Teslafi, car, u.tm_id);
        let there = have.iter().any(|h| {
            let (x, y) = (h.update.start_ms, h.update.end_ms.unwrap_or(h.update.start_ms));
            let same = h.update.version == u.update.version;
            if h.id == id { same && (x, y) == (a, b) } else { same && x >= a && y <= b }
        });
        if there {
            continue;
        }
        let (Some(from), Some(to)) = (near(a), near(b)) else { continue };
        if holds(from.0, from.1)? && holds(to.0, to.1)? {
            out.push(u);
        }
    }
    Ok(out)
}

/// Puts the updates a car lost ([`teslafi_updates_lost`]) back. The caller holds other TeslaFi imports off. How many.
pub fn teslafi_updates_back(e: &Engine, car: CarId) -> Result<usize> {
    if reading_again(&e.inner.db, car)? {
        return Err(crate::Error::Other("an import of the car that replaces rows was cut off: it goes first".into()));
    }
    let held = e.teslafi_utc_hold_off(car)?;
    let rows = teslafi_updates_lost(e, car)?;
    let n = rows.len();
    if n == 0 {
        return Ok(0);
    }
    let mut to = DbSink::teslafi(e);
    for u in &rows {
        to.widen(car, u.update.start_ms, u.update.end_ms.unwrap_or(u.update.start_ms));
    }
    put_rows(&mut to, car, rows, Batch::Updates).map_err(|x| crate::Error::Other(x.to_string()))?;
    drop(held);
    to.finish();
    Ok(n)
}

/// Tests: the car's TeslaFi part of the import state put back to `old` (as an older server's TeslaMate import beside a
/// TeslaFi one did), and the pass that repairs it not marked done.
#[doc(hidden)]
pub fn teslafi_state_lost_for_tests(e: &Engine, car: CarId, old: Option<import::teslafi::State>) -> Result<()> {
    let db = &e.inner.db;
    put_import_state(db, car, Source::Teslafi, &ImportState { teslafi: old, ..ImportState::default() })?;
    teslafi_look_again(db)
}

/// The sink of an import's files read again for what its car's import state lost ([`teslafi_remember`]): it starts
/// from the state as it is and stores nothing; the rows it gets are the ones outside the stretches remembered.
struct StretchSink<'a> {
    engine: &'a Engine,
    plan: ReplayPlan,
    /// The TeslaFi part of the car's state the files are read beside.
    had: import::teslafi::State,
    drives: Vec<import::DriveRow>,
    charges: Vec<import::ChargeRow>,
    states: Vec<import::StateRow>,
    updates: Vec<import::UpdateRow>,
    removed: Vec<(import::Table, i64)>,
    /// The files would replace a stretch remembered (read in another zone or other units).
    otherwise: bool,
    done: Option<(CarReport, ImportState)>,
}

impl<'a> StretchSink<'a> {
    fn new(engine: &'a Engine, plan: ReplayPlan) -> StretchSink<'a> {
        StretchSink {
            engine,
            plan,
            had: Default::default(),
            drives: Vec::new(),
            charges: Vec::new(),
            states: Vec::new(),
            updates: Vec::new(),
            removed: Vec::new(),
            otherwise: false,
            done: None,
        }
    }
}

impl import::Sink for StretchSink<'_> {
    fn car(&mut self, tm: &TmCar) -> Result<Option<Target>, SinkError> {
        if !self.plan.mine.contains(&self.plan.root(tm.tm_id)) {
            return Ok(None);
        }
        let state = import_state(&self.engine.inner.db, self.plan.car).map_err(err)?.unwrap_or_default();
        self.had = state.teslafi.clone().unwrap_or_default();
        Ok(Some(Target { car: self.plan.car, state }))
    }

    fn batch(&mut self, _: CarId, batch: Batch) -> Result<(), SinkError> {
        if self.engine.is_stopping() {
            return Err(err("the server is stopping"));
        }
        match batch {
            Batch::Drives(rows) => self.drives.extend(rows),
            Batch::Charges(rows) => self.charges.extend(rows),
            Batch::States(rows) => self.states.extend(rows),
            Batch::Updates(rows) => self.updates.extend(rows),
            Batch::Removed(rows) => self.removed.extend(rows),
            Batch::Cleared(_) => self.otherwise = true,
            // (stored by the import whose stretch this is)
            Batch::Positions(_) | Batch::ChargePoints(_) => {}
        }
        Ok(())
    }

    fn places(&mut self, _: Vec<PlaceRow>) -> Result<(), SinkError> {
        Ok(())
    }

    fn addresses(&mut self, _: Vec<AddressRow>) -> Result<(), SinkError> {
        Ok(())
    }

    fn car_done(&mut self, report: CarReport, state: Option<ImportState>) -> Result<(), SinkError> {
        if let (Some(_), Some(state)) = (report.car, state) {
            self.done = Some((report, state));
        }
        Ok(())
    }
}

/// Writes imported points over the points already there (by time, in the source's own stream), sorted.
pub(crate) fn write_merged<P: db::Point>(db: &db::Db, car: CarId, source: Source, pts: &mut [P]) -> db::Result<()> {
    pts.sort_by_key(|p| p.t_ms());
    let (Some(a), Some(b)) = (pts.first().map(|p| p.t_ms()), pts.last().map(|p| p.t_ms() + 1)) else { return Ok(()) };
    let had = db.read_points::<P>(car, source, a, b)?;
    let merged = merge_points(had, pts);
    db.write_points(car, source, a, b, &merged)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// An engine never started, on a data folder of its own.
    fn engine() -> (Engine, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        (Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default()), dir)
    }

    fn new_car() -> TmCar {
        TmCar { tm_id: 1, name: Some("Made-up Car".into()), ..TmCar::default() }
    }

    /// A stopped run makes no car, even for a car of the file matched `new` it meets only now (its first row read
    /// before the stop); running, it makes it.
    #[test]
    fn a_stopped_import_makes_no_new_car() {
        let (e, _dir) = engine();
        let stop = Arc::new(AtomicBool::new(true));
        let mut sink = DbSink::teslafi(&e);
        sink.matches.insert(1, Match::New);
        sink.stop = Some(stop.clone());
        assert!(sink.resolve(1, &new_car()).is_err());
        assert!(sink.made.is_empty());
        assert!(crate::query::all_cars(&e).unwrap().is_empty(), "a car was made after the stop");
        stop.store(false, Ordering::Relaxed);
        let t = sink.resolve(1, &new_car()).unwrap().unwrap();
        assert_eq!(crate::query::all_cars(&e).unwrap(), vec![t.car]);
    }

    /// A run that was stopped, or whose engine is stopping, asks for no pass working out its cars' days ahead (it
    /// would wait on a stopping engine's queue); one that ended asks for it.
    #[test]
    fn a_stopped_import_asks_for_no_warm_pass() {
        let (e, _dir) = engine();
        let mut sink = DbSink::new(&e);
        sink.touched.insert(7);
        sink.stop = Some(Arc::new(AtomicBool::new(true)));
        sink.finish();
        assert!(!e.warm_asked(), "a stopped run asked for a pass");
        let (e, _dir) = engine();
        let mut sink = DbSink::new(&e);
        sink.touched.insert(7);
        e.stopping();
        sink.finish();
        assert!(!e.warm_asked(), "a run of a stopping engine asked for a pass");
        let (e, _dir) = engine();
        let mut sink = DbSink::new(&e);
        sink.touched.insert(7);
        sink.finish();
        assert!(e.warm_asked());
    }
}
