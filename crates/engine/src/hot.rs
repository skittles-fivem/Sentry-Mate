//! The SMO samples of the days a car's logs are being worked on, kept in memory between a log's samples being
//! written and its window being rebuilt.
//!
//! A log's samples are merged into the day's (a read of the day), written, and then the window the log changes is
//! rebuilt from the samples of that window (another read of the day, and a day with a journal is opened, unpacked
//! and replayed whole for every read). The days read last are kept here as a read gave them, with a key of what
//! their files were ([`db::Db::days_stamp`]); what this engine then writes into them is put into the kept days too
//! (as a read would give it back), and the key taken again. A read inside the kept days is answered from them while
//! the key is still the files': anything else that wrote the days (a window cleared, a restore) changes it, and the
//! days are read from the db again. In a debug build every answer from memory is compared with the db's.
//!
//! Each car has its own kept days behind a lock of its own ([`CarHot`]): the map of cars is locked only to find a
//! car's, never across a read or write of the db, so the cars' lanes read and write their samples side by side. The
//! days are kept only while work on the car keeps them ([`Keep`], counted per car: a read of another car, or of a
//! car no work keeps, goes to the db as before), and let go when the last of it is done; the cars' days together
//! stay under [`ALL_BYTES`], the car used least recently let go first.

use crate::{Engine, Result, lock};
use db::DAY_MS;
use model::{CarId, Sample, Stream};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, MutexGuard};

/// Whole days kept at most: a window's first ones.
const MAX_DAYS: u64 = 3;
/// Bytes of samples kept of one car at most: a whole day of a sample a second (a car awake around the clock, about
/// 110 MB since a sample carries the Vehicle view's readings, the power state and the pack's bricks) with room to
/// spare; a window's days beyond that are read from the db as before.
const CAR_BYTES: usize = 128 << 20;
/// Bytes of samples kept of all cars together at most: beyond it the days of the cars used least recently are let
/// go (those in use are not).
const ALL_BYTES: usize = 640 << 20;

/// One car's SMO samples of `[from_ms, to_ms)` (whole UTC days), as the db gave them when its files were `stamp`.
pub(crate) struct HotDays {
    from_ms: u64,
    to_ms: u64,
    stamp: u64,
    samples: Vec<Sample>,
}

impl HotDays {
    fn bytes(&self) -> usize {
        self.samples.len().saturating_mul(std::mem::size_of::<Sample>())
    }
}

/// One car's kept days, and how many pieces of work on the car keep them ([`Keep`]).
#[derive(Default)]
pub(crate) struct CarHot {
    /// Held across the reads and writes of the car's samples that go through the kept days (one car's only).
    days: Mutex<Option<HotDays>>,
    keeping: AtomicUsize,
    /// The last [`Keep`] let go while the days were in use: whoever holds them lets them go ([`DaysLock`]).
    let_go: AtomicBool,
    /// The bytes the days hold (read without their lock, to keep all cars' under [`ALL_BYTES`]).
    bytes: AtomicUsize,
    /// When the days were last used ([`Hot::tick`]).
    used: AtomicU64,
    /// Reads that kept work on the car could not answer from the days (tests).
    misses: AtomicU64,
}

/// The engine's kept days by car, and a full rebuild's or a GPS layout change's SMO writes held. Its lock is held
/// only to find a car's or change what is held, never across a read or write of the db.
#[derive(Default)]
pub(crate) struct Hot {
    cars: HashMap<CarId, Arc<CarHot>>,
    tick: u64,
    /// A full rebuild's day of logs: the SMO writes of each car held, in order, written once at the day's end
    /// ([`Engine::smo_hold`]); `None` while nothing is held. (Shared, so a read lays them over what it reads of the
    /// db without this lock held.)
    held: Option<BTreeMap<CarId, Arc<Vec<Held>>>>,
}

/// One SMO write held: every point of `[from_ms, to_ms)` replaced with `points` (as a read gives them back).
#[derive(Clone)]
struct Held {
    from_ms: u64,
    to_ms: u64,
    points: Vec<Sample>,
}

/// `points` (of `[from_ms, to_ms)`, in time order) with the writes held laid over them in order, each replacing its
/// window's points. (Laid twice, they give the same: a read that finds them both held and written gives the same.)
fn lay(mut points: Vec<Sample>, from_ms: u64, to_ms: u64, held: &[Held]) -> Vec<Sample> {
    for h in held {
        let (a, b) = (h.from_ms.max(from_ms), h.to_ms.min(to_ms));
        if a >= b {
            continue;
        }
        let i = points.partition_point(|p| p.t_ms < a);
        let j = points.partition_point(|p| p.t_ms < b);
        let mine = slice(&h.points, a, b).to_vec();
        points.splice(i..j.max(i), mine);
    }
    points
}

/// Held while a log, or a car's logs, are worked on: the car's days are kept only meanwhile, and let go with the last
/// one of the car dropped, so they cost memory only while the car's logs are worked on. Without one (a window rebuilt
/// for the Tesla API's data, say, or another car's work) samples are read from the db as they always were.
pub(crate) struct Keep {
    slot: Arc<CarHot>,
}

impl Keep {
    pub(crate) fn new(e: &Engine, car: CarId) -> Keep {
        let slot = e.hot_slot(car);
        // (a count of its own, never the days' lock: that is held across reads of the db, which can wait for the
        // car's data a while)
        slot.keeping.fetch_add(1, SeqCst);
        Keep { slot }
    }
}

impl Drop for Keep {
    fn drop(&mut self) {
        let slot = &self.slot;
        if slot.keeping.fetch_sub(1, SeqCst) == 1 {
            // The last one lets the days go. Never waiting for them: a read holds them across reads of the db, which
            // can wait for the car's data a while (its copy beside its history), and this one's work is done. When
            // they are in use, whoever holds them lets them go as it lets them be ([`DaysLock`]): the note is made
            // before the look, so a holder that lets them be after the look finds it.
            slot.let_go.store(true, SeqCst);
            if let Ok(days) = slot.days.try_lock() {
                DaysLock::let_go(slot, days);
            }
        }
    }
}

/// A car's kept days' lock ([`CarHot::days`]): as it is let be, the days are let go if the car's last [`Keep`] asked
/// for that while they were in use (and still no one keeps them), and the bytes they hold are noted.
struct DaysLock<'s> {
    slot: &'s CarHot,
    days: Option<MutexGuard<'s, Option<HotDays>>>,
}

impl<'s> DaysLock<'s> {
    fn new(slot: &'s CarHot) -> DaysLock<'s> {
        DaysLock { slot, days: Some(lock(&slot.days)) }
    }

    /// The days let go, if asked for and no one keeps them, with the lock held (`days`): the ask taken off.
    fn let_go(slot: &CarHot, mut days: MutexGuard<'_, Option<HotDays>>) {
        if slot.keeping.load(SeqCst) == 0 && slot.let_go.swap(false, SeqCst) {
            *days = None;
            slot.bytes.store(0, SeqCst);
        }
    }
}

impl std::ops::Deref for DaysLock<'_> {
    type Target = Option<HotDays>;
    fn deref(&self) -> &Option<HotDays> {
        self.days.as_deref().unwrap_or_else(|| unreachable!("the kept days' lock is held until it is let be"))
    }
}

impl std::ops::DerefMut for DaysLock<'_> {
    fn deref_mut(&mut self) -> &mut Option<HotDays> {
        self.days.as_deref_mut().unwrap_or_else(|| unreachable!("the kept days' lock is held until it is let be"))
    }
}

impl Drop for DaysLock<'_> {
    fn drop(&mut self) {
        if let Some(days) = self.days.as_deref() {
            self.slot.bytes.store(days.as_ref().map_or(0, HotDays::bytes), SeqCst);
        }
        // (let be first, then a look at the ask: one made while this held the lock is seen here; if another has the
        // lock by then, it looks as it lets it be)
        drop(self.days.take());
        if self.slot.let_go.load(SeqCst)
            && let Ok(days) = self.slot.days.try_lock()
        {
            DaysLock::let_go(self.slot, days);
        }
    }
}

fn fits(samples: &[Sample]) -> bool {
    samples.len().saturating_mul(std::mem::size_of::<Sample>()) <= CAR_BYTES
}

fn slice(samples: &[Sample], from_ms: u64, to_ms: u64) -> &[Sample] {
    let a = samples.partition_point(|p| p.t_ms < from_ms);
    let b = samples.partition_point(|p| p.t_ms < to_ms);
    &samples[a..b.max(a)]
}

impl Engine {
    /// The kept days' map, its lock held (briefly: never across a read or write of the db).
    fn hot_map(&self) -> MutexGuard<'_, Hot> {
        lock(&self.inner.hot)
    }

    /// The car's kept days, made empty if it has none yet (a car's stays: it is small).
    fn hot_slot(&self, car: CarId) -> Arc<CarHot> {
        self.hot_map().cars.entry(car).or_default().clone()
    }

    /// The car's kept days to use now, when work on the car keeps them; noted as used now.
    fn hot_kept(&self, car: CarId) -> Option<Arc<CarHot>> {
        let mut hot = self.hot_map();
        hot.tick += 1;
        let tick = hot.tick;
        let slot = hot.cars.get(&car).filter(|s| s.keeping.load(SeqCst) > 0)?.clone();
        slot.used.store(tick, SeqCst);
        Some(slot)
    }

    /// The car's kept days, if it has any (a write goes through them, kept or not, as the db's writes do).
    fn hot_any(&self, car: CarId) -> Option<Arc<CarHot>> {
        self.hot_map().cars.get(&car).cloned()
    }

    /// The cars' kept days put under [`ALL_BYTES`]: the days of the cars used least recently let go first, except
    /// `car`'s and those in use now.
    fn hot_trim(&self, car: CarId) {
        let hot = self.hot_map();
        let mut all: usize = hot.cars.values().map(|s| s.bytes.load(SeqCst)).sum();
        if all <= ALL_BYTES {
            return;
        }
        let mut others: Vec<&Arc<CarHot>> = hot.cars.iter().filter(|(c, _)| **c != car).map(|(_, s)| s).collect();
        others.sort_by_key(|s| s.used.load(SeqCst));
        for s in others {
            if all <= ALL_BYTES {
                break;
            }
            // (never waiting for a car's days under the map's lock: those in use stay)
            let Ok(mut days) = s.days.try_lock() else { continue };
            if days.take().is_some() {
                all = all.saturating_sub(s.bytes.swap(0, SeqCst));
            }
        }
    }

    /// The writes held for the car, if any ([`Engine::smo_hold`]).
    fn smo_held_of(&self, car: CarId) -> Option<Arc<Vec<Held>>> {
        self.hot_map().held.as_ref().and_then(|h| h.get(&car)).filter(|h| !h.is_empty()).cloned()
    }

    /// The car's SMO samples in `[from_ms, to_ms)`: [`db::Db::read_points`], through the kept days. A window that
    /// starts in them and ends after them (a rebuild's, which reaches to the car's newest data) is answered from
    /// them up to their end, and from the db after it.
    pub(crate) fn smo_points(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<Vec<Sample>> {
        let db = &self.inner.db;
        if from_ms >= to_ms {
            return Ok(db.read_points::<Sample>(car, Stream::Smo, from_ms, to_ms)?);
        }
        // writes held ([`Engine::smo_hold`]): what is stored, with them laid over it
        if let Some(held) = self.smo_held_of(car) {
            let stored = db.read_points::<Sample>(car, Stream::Smo, from_ms, to_ms)?;
            return Ok(lay(stored, from_ms, to_ms, &held));
        }
        let Some(slot) = self.hot_kept(car) else {
            return Ok(db.read_points::<Sample>(car, Stream::Smo, from_ms, to_ms)?);
        };
        let mut days = DaysLock::new(&slot);
        if let Some(h) = days.as_ref()
            && from_ms >= h.from_ms
            && from_ms < h.to_ms
            && db.days_stamp::<Sample>(car, Stream::Smo, h.from_ms, h.to_ms)? == h.stamp
        {
            let mut out = slice(&h.samples, from_ms, to_ms.min(h.to_ms)).to_vec();
            if to_ms > h.to_ms {
                out.extend(db.read_points::<Sample>(car, Stream::Smo, h.to_ms, to_ms)?);
            }
            #[cfg(debug_assertions)]
            assert_eq!(out, db.read_points::<Sample>(car, Stream::Smo, from_ms, to_ms)?, "the kept days are the db's");
            return Ok(out);
        }
        slot.misses.fetch_add(1, SeqCst);
        // the window's first whole days (the db opens each whole anyway): kept when nothing wrote them while they
        // were read
        let lo = from_ms / DAY_MS * DAY_MS;
        let hi = ((to_ms - 1) / DAY_MS).saturating_add(1).saturating_mul(DAY_MS).min(lo + MAX_DAYS * DAY_MS);
        let before = db.days_stamp::<Sample>(car, Stream::Smo, lo, hi)?;
        let all = db.read_points::<Sample>(car, Stream::Smo, lo, hi)?;
        let after = db.days_stamp::<Sample>(car, Stream::Smo, lo, hi)?;
        let mut out = slice(&all, from_ms, to_ms.min(hi)).to_vec();
        if to_ms > hi {
            out.extend(db.read_points::<Sample>(car, Stream::Smo, hi, to_ms)?);
        }
        *days =
            (before == after && fits(&all)).then_some(HotDays { from_ms: lo, to_ms: hi, stamp: after, samples: all });
        drop(days);
        self.hot_trim(car);
        Ok(out)
    }

    /// Replaces the car's SMO samples in `[from_ms, to_ms)`: [`db::Db::write_points`], and the kept days with it.
    pub(crate) fn write_smo_points(&self, car: CarId, from_ms: u64, to_ms: u64, points: &[Sample]) -> Result<()> {
        if self.holds_for(car) && self.hot_map().held.is_some() {
            // (as a read gives them back: what is not kept of a sample is not kept here either; made before the
            // map's lock is taken)
            let kept =
                if from_ms < to_ms { Some(db::segment::decode::<Sample>(&db::segment::encode(points))?) } else { None };
            let mut hot = self.hot_map();
            if let Some(held) = hot.held.as_mut() {
                if let Some(points) = kept {
                    Arc::make_mut(held.entry(car).or_default()).push(Held { from_ms, to_ms, points });
                }
                return Ok(());
            }
        }
        self.write_smo_points_through(car, from_ms, to_ms, points)
    }

    /// Holds the cars' SMO writes in memory (`on`) until [`Engine::smo_write_held`] writes them, reads seeing them
    /// laid over what is stored; `false`: no longer, and what was not written is not (as a kill would leave it).
    pub(crate) fn smo_hold(&self, on: bool) {
        self.hot_map().held = on.then(BTreeMap::new);
    }

    /// Writes the SMO writes held ([`Engine::smo_hold`]): per car one write over the span they cover, of what they
    /// leave there laid over what is stored (the points the writes one after the other leave), and holds on. A car's
    /// writes stay held until they are written (a read meanwhile lays them over what it reads, written or not).
    pub(crate) fn smo_write_held(&self) -> Result<()> {
        let db = &self.inner.db;
        let Some(held) = self.hot_map().held.clone() else { return Ok(()) };
        for (car, writes) in held {
            let r = (|| -> Result<()> {
                let (Some(from_ms), Some(to_ms)) =
                    (writes.iter().map(|w| w.from_ms).min(), writes.iter().map(|w| w.to_ms).max())
                else {
                    return Ok(());
                };
                let stored = db.read_points::<Sample>(car, Stream::Smo, from_ms, to_ms)?;
                let points = lay(stored, from_ms, to_ms, &writes);
                self.write_smo_points_through(car, from_ms, to_ms, &points)
            })();
            let mut hot = self.hot_map();
            let Some(h) = hot.held.as_mut() else { return r };
            if r.is_err() {
                // (what was not written is dropped, as before: the caller stops holding)
                h.clear();
                return r;
            }
            // (written: off the writes held, unless more came meanwhile, which are written with them next time)
            if h.get(&car).is_some_and(|w| Arc::ptr_eq(w, &writes)) {
                h.remove(&car);
            }
        }
        Ok(())
    }

    /// [`db::Db::write_points`] of the car's SMO samples, the car's kept days following when they were the db's.
    fn write_smo_points_through(&self, car: CarId, from_ms: u64, to_ms: u64, points: &[Sample]) -> Result<()> {
        let db = &self.inner.db;
        let Some(slot) = self.hot_any(car) else {
            return Ok(db.write_points(car, Stream::Smo, from_ms, to_ms, points)?);
        };
        let mut days = DaysLock::new(&slot);
        // the kept days follow only when they were the db's before the write, and the window is inside them
        let follows = match days.as_ref() {
            Some(h) if from_ms >= h.from_ms && to_ms <= h.to_ms && from_ms < to_ms => {
                db.days_stamp::<Sample>(car, Stream::Smo, h.from_ms, h.to_ms)? == h.stamp
            }
            _ => false,
        };
        if !follows {
            *days = None;
        }
        if let Err(err) = db.write_points(car, Stream::Smo, from_ms, to_ms, points) {
            *days = None;
            return Err(err.into());
        }
        if !follows {
            return Ok(());
        }
        // as a read gives them back (what is not kept of a sample is not kept here either)
        let kept = db::segment::decode::<Sample>(&db::segment::encode(points));
        let Some(h) = days.as_mut() else { return Ok(()) };
        match (kept, db.days_stamp::<Sample>(car, Stream::Smo, h.from_ms, h.to_ms)) {
            (Ok(kept), Ok(stamp)) => {
                let a = h.samples.partition_point(|p| p.t_ms < from_ms);
                let b = h.samples.partition_point(|p| p.t_ms < to_ms);
                h.samples.splice(a..b.max(a), kept);
                h.stamp = stamp;
                if !fits(&h.samples) {
                    *days = None;
                }
            }
            _ => *days = None,
        }
        drop(days);
        self.hot_trim(car);
        Ok(())
    }

    /// Whether the car's days are kept now, and how many reads under work that keeps them missed them (tests).
    #[cfg(test)]
    fn hot_of(&self, car: CarId) -> (bool, u64) {
        self.hot_any(car).map_or((false, 0), |s| (lock(&s.days).is_some(), s.misses.load(SeqCst)))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    fn engine(dir: &std::path::Path) -> Engine {
        let (data, keys) = (dir.join("data"), dir.join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let store = ingest::Store::new(data.join("can"), v.clone());
        let db = db::Db::open(&data, v, db::Options::default()).unwrap();
        Engine::new(db, store, crate::Options::default())
    }

    fn car(e: &Engine) -> CarId {
        e.db()
            .create_car(model::Car {
                id: 0,
                name: "Made-up Car".into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 0,
                inputs: Default::default(),
            })
            .unwrap()
            .id
    }

    /// The last keeper lets the kept days go though a read holds them as it goes (it never waits for them): the read
    /// lets them go as it ends, and no one keeping them, they cost no memory from then on.
    #[test]
    fn the_days_go_with_the_last_keeper_though_a_read_holds_them_then() {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let car = car(&e);
        // an hour of made-up samples, a point a minute
        let day0 = 20_000 * DAY_MS;
        let pts: Vec<Sample> =
            (0..60u64).map(|i| Sample { t_ms: day0 + i * 60_000, soc: Some(50.0), ..Sample::default() }).collect();
        e.db().write_points(car, Stream::Smo, day0, day0 + DAY_MS, &pts).unwrap();
        let keep = Keep::new(&e, car);
        assert_eq!(e.smo_points(car, day0, day0 + DAY_MS).unwrap().len(), pts.len());
        assert!(e.hot_of(car).0, "the day read was not kept");
        // a read holds the days as the last keeper goes
        let slot = e.hot_any(car).unwrap();
        let read = DaysLock::new(&slot);
        drop(keep);
        assert!(read.is_some(), "let go under a read");
        drop(read);
        assert!(!e.hot_of(car).0, "the days stayed, no one keeping them");
        assert_eq!(slot.bytes.load(SeqCst), 0);
        // the next keeper's days go with it as before
        let keep = Keep::new(&e, car);
        e.smo_points(car, day0, day0 + DAY_MS).unwrap();
        assert!(e.hot_of(car).0);
        drop(keep);
        assert!(!e.hot_of(car).0);
    }

    /// Two cars worked on side by side, their reads and writes taking turns: each keeps its own days (no read of
    /// either misses them after its first), a read of a car no work keeps goes to the db and keeps nothing, and a
    /// whole day of a sample a second fits in a car's days.
    #[test]
    fn two_cars_taking_turns_both_stay_kept() {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let (a, b, c) = (car(&e), car(&e), car(&e));
        let day0 = 20_000 * DAY_MS;
        let pts = |n: u64, soc: f64| -> Vec<Sample> {
            (0..n).map(|i| Sample { t_ms: day0 + i * 60_000, soc: Some(soc), ..Sample::default() }).collect()
        };
        for x in [a, b, c] {
            e.db().write_points(x, Stream::Smo, day0, day0 + DAY_MS, &pts(60, 50.0)).unwrap();
        }
        let (ka, kb) = (Keep::new(&e, a), Keep::new(&e, b));
        // first reads fill each car's days
        e.smo_points(a, day0, day0 + DAY_MS).unwrap();
        e.smo_points(b, day0, day0 + DAY_MS).unwrap();
        assert_eq!((e.hot_of(a), e.hot_of(b)), ((true, 1), (true, 1)));
        for round in 0..10u64 {
            for (x, soc) in [(a, 60.0), (b, 70.0)] {
                // a log's minute: its samples merged into the day's and written, then its window read back
                let at = day0 + (60 + round) * 60_000;
                let mut day = e.smo_points(x, at, at + 60_000).unwrap();
                day.push(Sample { t_ms: at, soc: Some(soc), ..Sample::default() });
                e.write_smo_points(x, at, at + 60_000, &day).unwrap();
                let back = e.smo_points(x, day0, day0 + DAY_MS).unwrap();
                assert_eq!(back.len() as u64, 61 + round);
                assert_eq!(back.last().and_then(|s| s.soc), Some(soc));
            }
        }
        assert_eq!((e.hot_of(a), e.hot_of(b)), ((true, 1), (true, 1)), "a car's days were missed taking turns");
        // a car no work keeps: read from the db, nothing kept, the others untouched
        assert_eq!(e.smo_points(c, day0, day0 + DAY_MS).unwrap().len(), 60);
        assert!(!e.hot_of(c).0);
        assert_eq!((e.hot_of(a), e.hot_of(b)), ((true, 1), (true, 1)));
        drop((ka, kb));
        assert!(!e.hot_of(a).0 && !e.hot_of(b).0);
        // a whole day of a sample a second
        let full: Vec<Sample> =
            (0..86_400u64).map(|i| Sample { t_ms: day0 + i * 1_000, ..Sample::default() }).collect();
        assert!(
            fits(&full),
            "a day of a sample a second ({} MB) is not kept",
            (full.len() * size_of::<Sample>()) >> 20
        );
        const { assert!(CAR_BYTES <= ALL_BYTES) };
    }
}
