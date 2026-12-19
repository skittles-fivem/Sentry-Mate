//! Cars open in memory: a bounded cache of recently used cars, each behind its own lock, so different cars are read
//! and written in parallel and nothing ever holds every car. A car's tables are read the first time they are used
//! and dropped when the car falls out of the cache (by count, or by the bytes its open tables hold).
//!
//! A car is never dropped while someone is using it, so there is only ever one lock per car: a second user waits
//! on the first instead of opening the car's files a second time.

use crate::error::{Error, Result};
use crate::file::{Ctx, Kind, check_header, header};
use crate::journal::Files;
use crate::logged::LoggedFile;
use crate::rows::{Item, Table};
use crate::table::TimeTable;
use model::CarId;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// A car's own small settings on disk (`db/cars/<id>/meta`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Meta {
    /// Every segment day before this is packed at the cold level with nothing in its journal.
    pub settled_before_ms: u64,
    /// Every segment day before this with a snapshot file of its own has it in the small form
    /// ([`crate::logged::LEVEL_SMALL`]), with nothing in its journal. (Not there in a folder older servers wrote: 0.)
    #[serde(default)]
    pub small_before_ms: u64,
}

#[derive(Default)]
pub(crate) struct CarData {
    tables: [Option<Box<dyn Any + Send>>; 4],
    weights: [u64; 4],
    meta: Option<Meta>,
    /// The car was removed while someone waited for it.
    pub removed: bool,
    /// The fleet was found to have the car (looked at once per opening of the car: a car leaves the fleet only as
    /// it is removed, which marks it `removed`).
    pub known: bool,
}

impl CarData {
    /// A table, read from disk the first time. `fresh` is true when it was just read.
    pub(crate) fn table<T: Item>(&mut self, ctx: &Ctx, dir: &Path) -> Result<(&mut LoggedFile<TimeTable<T>>, bool)> {
        let i = T::TABLE.index();
        let mut fresh = false;
        if self.tables[i].is_none() {
            let lf = LoggedFile::<TimeTable<T>>::load(ctx, Files::named(dir, T::TABLE.name()))?;
            self.weights[i] = lf.weight();
            self.tables[i] = Some(Box::new(lf));
            fresh = true;
        }
        let t = self.tables[i]
            .as_mut()
            .and_then(|b| b.downcast_mut::<LoggedFile<TimeTable<T>>>())
            .ok_or_else(|| Error::invalid("table of another type"))?;
        Ok((t, fresh))
    }

    pub(crate) fn set_weight(&mut self, table: Table, w: u64) {
        self.weights[table.index()] = w;
    }

    pub(crate) fn weight(&self) -> u64 {
        self.weights.iter().sum()
    }

    pub(crate) fn loaded(&self, table: Table) -> bool {
        self.tables[table.index()].is_some()
    }

    /// Forgets what is in memory (after a failed write, so the next use reads what is really on disk).
    pub(crate) fn unload(&mut self) {
        self.tables = Default::default();
        self.weights = [0; 4];
        self.meta = None;
    }

    pub(crate) fn meta(&mut self, ctx: &Ctx, dir: &Path) -> Result<&mut Meta> {
        if self.meta.is_none() {
            let file = dir.join("meta");
            let label = ctx.label(&file);
            let m = match ctx.read(&file)? {
                Some(b) => {
                    let body = check_header(&b, Kind::Meta, &label)?;
                    serde_json::from_slice(body).map_err(|e| Error::Damaged { file: label, why: e.to_string() })?
                }
                None => Meta::default(),
            };
            self.meta = Some(m);
        }
        self.meta.as_mut().ok_or_else(|| Error::invalid("meta"))
    }

    pub(crate) fn save_meta(&mut self, ctx: &Ctx, dir: &Path) -> Result<()> {
        let m = self.meta(ctx, dir)?.clone();
        let mut b = header(Kind::Meta);
        b.extend_from_slice(&serde_json::to_vec(&m).map_err(|e| Error::Corrupt(e.to_string()))?);
        ctx.write_atomic(&dir.join("meta"), &b)
    }
}

pub(crate) struct CarSlot {
    data: Mutex<CarData>,
    /// The bytes of the car's open tables, and whether they are counted in the open cars' running total (`total`):
    /// from its opening until it is dropped from the cache. Changed together under this lock, so a weight set while
    /// the car is dropped is never added to the total after its removal took it out.
    weight: Mutex<(u64, bool)>,
    total: Arc<AtomicU64>,
    /// Uses waiting for the car's lock now: long work that takes it turn after turn (compaction) lets them in
    /// between its turns ([`crate::Db::car_store_wanted`]), as the lock is not fair.
    waiting: AtomicUsize,
}

/// Counts a use as waiting for the car's lock while it lives.
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn new(n: &'a AtomicUsize) -> Waiting<'a> {
        n.fetch_add(1, Ordering::SeqCst);
        Waiting(n)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl CarSlot {
    /// The car's lock. A lock left by a thread that panicked is taken back with the car's memory forgotten.
    pub(crate) fn lock(&self) -> MutexGuard<'_, CarData> {
        let _waiting = Waiting::new(&self.waiting);
        match self.data.lock() {
            Ok(g) => g,
            Err(p) => {
                let mut g = p.into_inner();
                g.unload();
                g
            }
        }
    }

    /// [`CarSlot::lock`], `waiting` run once the use counts as waiting for the car (tests: what had happened by
    /// then, [`crate::Db::with_car_store_waited_for_tests`]).
    pub(crate) fn lock_noting(&self, waiting: impl FnOnce()) -> MutexGuard<'_, CarData> {
        let _waiting = Waiting::new(&self.waiting);
        waiting();
        self.data.lock().unwrap_or_else(|p| {
            let mut g = p.into_inner();
            g.unload();
            g
        })
    }

    /// [`CarSlot::lock`] tried until `until` at most: `None` while another use still holds the car then.
    pub(crate) fn lock_until(&self, until: std::time::Instant) -> Option<MutexGuard<'_, CarData>> {
        let _waiting = Waiting::new(&self.waiting);
        loop {
            match self.data.try_lock() {
                Ok(g) => return Some(g),
                Err(std::sync::TryLockError::Poisoned(p)) => {
                    let mut g = p.into_inner();
                    g.unload();
                    return Some(g);
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    if std::time::Instant::now() >= until {
                        return None;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        }
    }

    pub(crate) fn set_weight(&self, w: u64) {
        let mut g = self.weight.lock().unwrap_or_else(|p| p.into_inner());
        let old = std::mem::replace(&mut g.0, w);
        if g.1 && old != w {
            // (added before taken off: the total never goes below what is counted)
            self.total.fetch_add(w, Ordering::Relaxed);
            self.total.fetch_sub(old, Ordering::Relaxed);
        }
    }

    fn weight(&self) -> u64 {
        self.weight.lock().unwrap_or_else(|p| p.into_inner()).0
    }

    /// Takes the car's bytes out of the running total, once: it is no longer in the cache.
    fn uncount(&self) {
        let mut g = self.weight.lock().unwrap_or_else(|p| p.into_inner());
        if std::mem::replace(&mut g.1, false) {
            self.total.fetch_sub(g.0, Ordering::Relaxed);
        }
    }
}

struct Lru {
    map: HashMap<CarId, (Arc<CarSlot>, u64)>,
    tick: u64,
}

/// How many times something happened in the last minute (a health figure): counted by the second, in a ring of the
/// last 60 seconds.
pub(crate) struct PerMinute {
    start: std::time::Instant,
    /// Per slot: the second it counts (since `start`) and its count.
    secs: Mutex<[(u64, u64); 60]>,
}

impl PerMinute {
    pub(crate) fn new() -> PerMinute {
        PerMinute { start: std::time::Instant::now(), secs: Mutex::new([(0, 0); 60]) }
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_secs()
    }

    pub(crate) fn add(&self) {
        self.add_at(self.now());
    }

    fn add_at(&self, sec: u64) {
        let mut s = self.secs.lock().unwrap_or_else(|p| p.into_inner());
        let slot = &mut s[(sec % 60) as usize];
        if slot.0 != sec {
            *slot = (sec, 0);
        }
        slot.1 += 1;
    }

    /// How many in the last 60 seconds (this one counted so far).
    pub(crate) fn last_minute(&self) -> u64 {
        self.last_minute_at(self.now())
    }

    fn last_minute_at(&self, sec: u64) -> u64 {
        let s = self.secs.lock().unwrap_or_else(|p| p.into_inner());
        s.iter().filter(|(at, _)| *at <= sec && at + 60 > sec).map(|(_, n)| n).sum()
    }
}

pub(crate) struct OpenCars {
    lru: Mutex<Lru>,
    max_cars: usize,
    max_bytes: u64,
    /// The bytes of the open cars' tables, kept as they change ([`CarSlot::set_weight`]), so a use of a car checks the
    /// limit without adding up every open car under the cache's lock.
    total: Arc<AtomicU64>,
    opened: AtomicU64,
    opened_min: PerMinute,
}

impl OpenCars {
    pub(crate) fn new(max_cars: usize, max_bytes: u64) -> OpenCars {
        OpenCars {
            lru: Mutex::new(Lru { map: HashMap::new(), tick: 0 }),
            max_cars: max_cars.max(1),
            max_bytes,
            total: Arc::new(AtomicU64::new(0)),
            opened: AtomicU64::new(0),
            opened_min: PerMinute::new(),
        }
    }

    /// Cars kept open at most.
    pub(crate) fn max_cars(&self) -> usize {
        self.max_cars
    }

    fn lru(&self) -> MutexGuard<'_, Lru> {
        // the map holds no state a panic could leave half changed
        self.lru.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The car's slot, opening it (empty: tables are read when used) if it isn't open.
    pub(crate) fn get(&self, id: CarId) -> Arc<CarSlot> {
        let mut l = self.lru();
        l.tick += 1;
        let tick = l.tick;
        let slot = match l.map.get_mut(&id) {
            Some((s, t)) => {
                *t = tick;
                s.clone()
            }
            None => {
                let s = Arc::new(CarSlot {
                    data: Mutex::new(CarData::default()),
                    weight: Mutex::new((0, true)),
                    total: self.total.clone(),
                    waiting: AtomicUsize::new(0),
                });
                l.map.insert(id, (s.clone(), tick));
                self.opened.fetch_add(1, Ordering::Relaxed);
                self.opened_min.add();
                s
            }
        };
        self.evict(&mut l, id);
        slot
    }

    /// Drops the least recently used cars that nobody is using until within both limits.
    fn evict(&self, l: &mut Lru, keep: CarId) {
        loop {
            // (the running total, not a sum over the open cars: a use of a car within the limits costs no scan)
            if l.map.len() <= self.max_cars && self.total.load(Ordering::Relaxed) <= self.max_bytes {
                return;
            }
            // only the map holds an unused slot, and new users get one only under this lock
            let victim = l
                .map
                .iter()
                .filter(|(id, (s, _))| **id != keep && Arc::strong_count(s) == 1)
                .min_by_key(|(_, (_, t))| *t)
                .map(|(id, _)| *id);
            match victim {
                Some(id) => {
                    if let Some((s, _)) = l.map.remove(&id) {
                        // (its tables, and their open journals, go with its last user)
                        s.uncount();
                    }
                }
                None => return,
            }
        }
    }

    /// After a write: a car that grew may push others out.
    pub(crate) fn trim(&self) {
        let mut l = self.lru();
        self.evict(&mut l, CarId::MAX);
    }

    /// Whether a use waits for the car's lock now, or holds it (neither for a car not open: nobody uses it),
    /// without opening it.
    pub(crate) fn wanted(&self, id: CarId) -> bool {
        let Some(s) = self.lru().map.get(&id).map(|(s, _)| s.clone()) else { return false };
        // (a lock taken here is let go at once)
        s.waiting.load(Ordering::SeqCst) > 0 || matches!(s.data.try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }

    /// Whether a use waits for the car's lock now (not one that holds it; none for a car not open), without opening it.
    pub(crate) fn waiting(&self, id: CarId) -> bool {
        self.lru().map.get(&id).is_some_and(|(s, _)| s.waiting.load(Ordering::SeqCst) > 0)
    }

    /// Takes a car out of the cache whoever still uses it: only one marked [`CarData::removed`] under its lock, so the
    /// uses still waiting for it end there. A car that stays keeps its slot (unloaded, it reads its files again):
    /// else those waiting would go on under the old lock beside new uses under another.
    pub(crate) fn forget(&self, id: CarId) {
        if let Some((s, _)) = self.lru().map.remove(&id) {
            s.uncount();
        }
    }

    /// (cars open, bytes they hold, cars opened since start, cars opened in the last minute)
    pub(crate) fn stats(&self) -> (usize, u64, u64, u64) {
        // (the last minute's count read first: a car opened meanwhile is counted in the total too, never in it alone)
        let last_min = self.opened_min.last_minute();
        let (n, bytes) = {
            let l = self.lru();
            (l.map.len(), l.map.values().map(|(s, _)| s.weight()).sum())
        };
        (n, bytes, self.opened.load(Ordering::Relaxed), last_min)
    }
}

#[cfg(test)]
mod tests {
    use super::{OpenCars, PerMinute};
    use std::sync::atomic::Ordering;

    fn summed(c: &OpenCars) -> u64 {
        c.lru().map.values().map(|(s, _)| s.weight()).sum()
    }

    /// The open cars' running total of bytes is the sum of the cars in the cache as weights change, cars are dropped
    /// for the count or the bytes, forgotten, or given a weight after they were dropped while in use.
    #[test]
    fn the_running_total_is_the_open_cars_bytes() {
        let c = OpenCars::new(3, 1000);
        for id in 1..=3 {
            c.get(id).set_weight(100 * id as u64);
        }
        assert_eq!(c.total.load(Ordering::Relaxed), 600);
        assert_eq!(c.total.load(Ordering::Relaxed), summed(&c));
        // a fourth car pushes the least recently used out (by count)
        c.get(4).set_weight(50);
        assert_eq!(c.lru().map.len(), 3);
        assert_eq!(c.total.load(Ordering::Relaxed), summed(&c));
        // a car that grows past the bytes pushes others out
        let held = c.get(4);
        held.set_weight(900);
        c.trim();
        assert_eq!(c.lru().map.len(), 1, "only the car in use is left");
        assert_eq!(c.total.load(Ordering::Relaxed), 900);
        // forgotten while in use: a weight set after does not count
        c.forget(4);
        held.set_weight(5);
        assert_eq!(c.total.load(Ordering::Relaxed), 0);
        assert_eq!(c.total.load(Ordering::Relaxed), summed(&c));
        c.get(7).set_weight(10);
        assert_eq!(c.total.load(Ordering::Relaxed), 10);
    }

    /// Cars kept open at most: as many as wanted, unless the limit of open files leaves fewer than 8 files a car
    /// (never fewer than 16 cars).
    #[test]
    fn open_cars_fit_the_open_files_limit() {
        assert_eq!(crate::open_cars_for(1024, None), 1024);
        assert_eq!(crate::open_cars_for(1024, Some(1 << 20)), 1024);
        assert_eq!(crate::open_cars_for(1024, Some(1024)), 128);
        assert_eq!(crate::open_cars_for(1024, Some(20)), 16);
        assert_eq!(crate::open_cars_for(2, Some(1024)), 2);
    }

    /// The count of the last minute: each second's own, a slot reused a minute later starting again from none.
    #[test]
    fn per_minute_counts_the_last_sixty_seconds() {
        let m = PerMinute::new();
        assert_eq!(m.last_minute_at(0), 0);
        m.add_at(0);
        m.add_at(0);
        m.add_at(30);
        assert_eq!(m.last_minute_at(30), 3);
        assert_eq!(m.last_minute_at(59), 3);
        // second 0 is more than a minute ago
        assert_eq!(m.last_minute_at(60), 1);
        // its slot taken by second 60: counted from none
        m.add_at(60);
        assert_eq!(m.last_minute_at(60), 2);
        assert_eq!(m.last_minute_at(89), 2);
        assert_eq!(m.last_minute_at(90), 1);
        assert_eq!(m.last_minute_at(200), 0);
    }
}
