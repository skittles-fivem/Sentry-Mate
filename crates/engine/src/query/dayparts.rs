//! Parts of answers worked out a UTC day at a time (a series' sums per hour, a day's temperatures...) and kept with a
//! stamp of the files they were read from ([`db::Db::day_stamps`] of every stream, and a key of what else they rest
//! on): in memory ([`Engine::stamped`]) and in the sealed key/value store ([`NS`]), so a long period reads only the
//! days written since (today, mostly), also after a restart. Days not kept are worked out a few at a time for the
//! whole process ([`super::workers`]), each by one answer while any other that needs it waits for it ([`Making`]). A
//! kept part is only ever a cache: it is made again whenever it is missing, unreadable or stale. Parts of which there
//! may be many of a day (a series' in short buckets, by the fields asked for) are kept in memory alone ([`Keep`]).

use super::QResult;
use super::workers::Ended;
use crate::{Engine, lock};
use model::{CarId, Drive, Sample, SourceOrder, Stream};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Condvar, Mutex};

/// The key/value namespace the parts are kept in (`car/<id>/<name>/<key>`).
pub const NS: &str = "day-parts";

pub(crate) const DAY: u64 = 86_400_000;

/// Each stream's day stamps of a car's samples, read once per answer, and the seconds of the Tesla API's that are
/// left out of every reading ([`crate::stream_out`]: its files stay as they are when some are found).
pub(crate) struct Stamps(Vec<(Stream, BTreeMap<u64, u64>)>, Arc<crate::stream_out::Out>);

impl Stamps {
    pub(crate) fn of(e: &Engine, car: CarId) -> QResult<Stamps> {
        let mut v = Vec::with_capacity(Stream::ALL.len());
        for s in Stream::ALL {
            // (the days only a damaged month's pack has are as days without samples, whose stamps are other ones)
            v.push((s, e.db().day_stamps_past_damage::<Sample>(car, s)?.into_iter().collect()));
        }
        Ok(Stamps(v, e.stream_out(car, Stream::TeslaApi)?))
    }

    /// The UTC days (their starts) `streams` have samples on that meet `[a, b)`.
    pub(crate) fn days(&self, streams: &[Stream], a: u64, b: u64) -> BTreeSet<u64> {
        let mut out = BTreeSet::new();
        for (s, m) in &self.0 {
            if streams.contains(s) {
                out.extend(m.keys().copied().filter(|&d| d.saturating_add(DAY) > a && d < b));
            }
        }
        out
    }

    /// A stamp of every stream's files of the days starting `from` to `to` (both included), and of `ctx`.
    pub(crate) fn of_days(&self, from: u64, to: u64, ctx: u64) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        ctx.hash(&mut h);
        for (s, m) in &self.0 {
            s.dir_name().hash(&mut h);
            for (d, st) in m.range(from..=to) {
                d.hash(&mut h);
                st.hash(&mut h);
            }
            if s.is_imported() && m.range(from..=to).next().is_some() {
                crate::guarding::IMPORTS_JUDGED.hash(&mut h);
            }
        }
        // (nothing with none there: the parts kept stay)
        for run in self.1.within(from, to.saturating_add(DAY)) {
            run.hash(&mut h);
        }
        h.finish()
    }
}

/// Stamps of what a car's drives are read from (the seconds of a drive as [`Engine::live_fused`] makes them, or an
/// import's own, and what an import fills in them), taken once per answer before any drive is read.
pub(crate) struct DriveStamps {
    stamps: Stamps,
    order: SourceOrder,
    /// How far around a drive samples are read.
    near: u64,
    ctx: u64,
}

impl DriveStamps {
    /// `None` when the files can't be looked at: nothing is kept then, and each drive is read, or fails, as its own
    /// days do.
    pub(crate) fn of(e: &Engine, car: CarId) -> Option<DriveStamps> {
        let order = e.source_order(car);
        let fuse = &e.inner.opts.fuse;
        let margin = fuse.lower_margin_ms().max(fuse.margin_ms());
        Some(DriveStamps {
            stamps: Stamps::of(e, car).ok()?,
            order,
            near: margin.saturating_add(crate::tesla_in::TESLAMATE_LOOK_BACK_MS),
            ctx: key_of(&[&order, fuse]),
        })
    }

    /// The stamp of what is read of `d`: every stream's files of its days and those around them, its bounds and
    /// inputs, how the inputs are joined, and `also` (a key of what else the part made of it rests on).
    pub(crate) fn stamp(&self, d: &Drive, also: u64) -> u64 {
        let (a, b) = (d.start_ms, d.end_ms.max(d.start_ms));
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.ctx, d.source, d.inputs, a, b, also).hash(&mut h);
        self.stamps.of_days(a.saturating_sub(self.near) / DAY * DAY, b.saturating_add(self.near), h.finish())
    }

    /// Whether what is read of a drive that ended by `end_ms` lies before the newest day with samples: as the car goes
    /// on, its files are written no more.
    pub(crate) fn finished(&self, end_ms: u64) -> bool {
        let newest = self.stamps.0.iter().filter_map(|(_, days)| days.keys().next_back()).max();
        newest.is_some_and(|&day| end_ms.saturating_add(self.near) < day)
    }

    /// Whether the car's inputs are still joined in the order they were when the stamps were taken, and the same
    /// seconds of the Tesla API's left out: a part made while that changed is not kept.
    pub(crate) fn holds(&self, e: &Engine, car: CarId) -> bool {
        e.source_order(car) == self.order && e.stream_out(car, Stream::TeslaApi).is_ok_and(|out| out == self.stamps.1)
    }
}

/// A key of anything printable (what else a part rests on).
pub(crate) fn key_of(parts: &[&dyn std::fmt::Debug]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in parts {
        format!("{p:?}").hash(&mut h);
    }
    h.finish()
}

/// An `f64` kept as its bits (`#[serde(with = "exact")]`): a part read back is the same to the last bit (JSON's
/// decimal form is not read back exactly by every parser).
pub(crate) mod exact {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(v.to_bits())
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        u64::deserialize(d).map(f64::from_bits)
    }
}

/// [`exact`] of an `Option<f64>`.
pub(crate) mod exact_opt {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(v: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(v) => s.serialize_some(&v.to_bits()),
            None => s.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
        Option::<u64>::deserialize(d).map(|b| b.map(f64::from_bits))
    }
}

#[derive(Serialize, Deserialize)]
struct Stored<T> {
    stamp: u64,
    part: T,
}

pub(crate) fn read_kept<T: DeserializeOwned>(e: &Engine, key: &str, stamp: u64) -> Option<T> {
    let b = e.db().kv().get(NS, key).ok()??;
    let plain = db::decompress(&b).ok()?;
    let s: Stored<T> = serde_json::from_slice(&plain).ok()?;
    (s.stamp == stamp).then_some(s.part)
}

pub(crate) fn write_kept<T: Serialize>(e: &Engine, key: &str, stamp: u64, part: &T) {
    // (a part not kept is only made again next time)
    if let Ok(json) = serde_json::to_vec(&Stored { stamp, part })
        && let Ok(b) = db::compress(&json, db::Level::HOT)
    {
        let _ = e.db().kv().put(NS, key, &b);
    }
}

/// Whether a part is kept under `key`, whatever its stamp (one that cannot be read too: it is made again).
pub(crate) fn is_kept(e: &Engine, key: &str) -> bool {
    !matches!(e.db().kv().get(NS, key), Ok(None))
}

/// Which parts kept by earlier versions are made again: a number of its own each time some have to be (and what tells
/// them, such as [`Keep::StoredWhile`]'s `old`, then names the ones before).
///
/// 1: a series' hours were kept without the order of the car's inputs and the days the local TeslaMate's battery % is
/// judged by, and they and the charges' fills under a setting that changed while they were made.
/// 2: a series' hours took in the pack voltage read with its contactors open, and they and the charges' fills values
/// that can't be right.
const AGAIN: u32 = 2;

fn again_key(car: CarId) -> String {
    format!("car/{car}/made-again")
}

/// Whether the car's parts of earlier versions were all made again ([`crate::warm`] does, in the background): until
/// then a page is given those, rather than wait for years of days; after it, none.
pub(crate) fn made_again(e: &Engine, car: CarId) -> bool {
    read_kept::<u32>(e, &again_key(car), 0).is_some_and(|n| n >= AGAIN)
}

/// Notes that they were ([`made_again`]).
pub(crate) fn note_made_again(e: &Engine, car: CarId) {
    write_kept(e, &again_key(car), 0, &AGAIN);
}

/// Holds a day's part (or a drive's track: [`super::travel::tracks`]) before it is made, while [`hold`] says so, the
/// engine is not stopping and the query not cancelled (tests).
pub(crate) fn held(e: &Engine) {
    use std::sync::atomic::Ordering;
    if !e.inner.parts_hold.load(Ordering::Relaxed) {
        return;
    }
    e.inner.parts_held.fetch_add(1, Ordering::SeqCst);
    while e.inner.parts_hold.load(Ordering::Relaxed) && !e.is_stopping() && !super::decoding::cancelled() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    e.inner.parts_held.fetch_sub(1, Ordering::SeqCst);
}

/// Holds every day's part before it is made, or lets them go on (tests: a stop while long periods are worked out).
pub(crate) fn hold(e: &Engine, held: bool) {
    e.inner.parts_hold.store(held, std::sync::atomic::Ordering::SeqCst);
}

/// How many days' parts are held now ([`hold`]).
pub(crate) fn held_now(e: &Engine) -> usize {
    e.inner.parts_held.load(std::sync::atomic::Ordering::SeqCst)
}

/// How many days' parts were made since the engine began (tests: one kept is not made again).
pub(crate) fn made(e: &Engine) -> u64 {
    e.inner.parts_making.1.load(std::sync::atomic::Ordering::SeqCst)
}

/// The parts being made now, each by one thread ([`Making::claim`]): whoever else needs one meanwhile waits for it and
/// takes it, rather than read the same day a second time. A part is known by its car, name, key and stamp, so one made
/// from files that changed meanwhile never stands in for one of the files as they are now. And how many were made
/// ([`made`]).
#[derive(Default)]
pub(crate) struct Making(Mutex<HashMap<PartKey, Arc<Flight>>>, AtomicU64);

type PartKey = (CarId, &'static str, u64, u64);

/// One part being made.
#[derive(Default)]
struct Flight {
    how: Mutex<How>,
    ended: Condvar,
}

#[derive(Default)]
enum How {
    #[default]
    UnderWay,
    Made(Arc<dyn Any + Send + Sync>),
    /// Its maker failed, was cancelled or panicked: whoever waits makes it.
    Left,
}

enum Claim<'a> {
    Mine(Maker<'a>),
    Theirs(Arc<Flight>),
}

/// The right to make one part, given up when dropped (however its making ended).
struct Maker<'a> {
    making: &'a Making,
    key: PartKey,
    flight: Arc<Flight>,
}

impl Making {
    /// Claimed only by a thread that has its place ([`super::workers`]) already: a part being made is always one its
    /// maker can go on with, so waiting for it ends.
    fn claim(&self, key: PartKey) -> Claim<'_> {
        match lock(&self.0).entry(key) {
            Entry::Occupied(f) => Claim::Theirs(f.get().clone()),
            Entry::Vacant(v) => {
                let flight = v.insert(Arc::default()).clone();
                Claim::Mine(Maker { making: self, key, flight })
            }
        }
    }
}

impl Maker<'_> {
    fn made<T: Send + Sync + 'static>(self, part: Arc<T>) {
        *lock(&self.flight.how) = How::Made(part);
    }
}

impl Drop for Maker<'_> {
    fn drop(&mut self) {
        // (no longer under way first, so that one who asks from now on looks for it where it is kept)
        lock(&self.making.0).remove(&self.key);
        let mut how = lock(&self.flight.how);
        if matches!(*how, How::UnderWay) {
            *how = How::Left;
        }
        self.flight.ended.notify_all();
    }
}

impl Flight {
    /// Waits for the part, holding no lock and no place of its own: `None` when its maker left it, `Err` once the
    /// query waiting is cancelled (the engine stopping cancels those under its flag; any other goes on, as a server
    /// whose data moved away still answers: each wait ends with its maker).
    fn wait<T: Send + Sync + 'static>(&self) -> QResult<Option<Arc<T>>> {
        let mut how = lock(&self.how);
        loop {
            match &*how {
                How::Made(p) => return Ok(p.clone().downcast::<T>().ok()),
                How::Left => return Ok(None),
                How::UnderWay => super::decoding::go_on()?,
            }
            // (a cancel wakes nobody: it is looked for)
            let look = std::time::Duration::from_millis(50);
            how = self.ended.wait_timeout(how, look).unwrap_or_else(std::sync::PoisonError::into_inner).0;
        }
    }
}

/// What a piece of [`parts`] came to.
enum Got<T> {
    Part(Arc<T>),
    /// Another thread is making it.
    Theirs(Arc<Flight>),
}

/// Where [`parts`] keeps what it makes.
pub(crate) enum Keep<'a, T> {
    /// In memory ([`Engine::stamped`]) and in the key/value store: there after a restart too. For parts that rest on
    /// their days' files alone, no setting.
    Stored,
    /// As `Stored`, for parts whose stamp stands for settings too: one made while one of them changed (it can change
    /// back, and the stamp with it) is kept nowhere.
    StoredWhile {
        /// Whether the stamp still holds.
        holds: &'a (dyn Fn() -> bool + Sync),
        /// The stamp an earlier version kept the part of a key with: a page is given that part, kept no further,
        /// until the background made it again ([`made_again`]). None for parts no earlier version kept.
        old: Option<&'a (dyn Fn(u64) -> u64 + Sync)>,
    },
    /// In memory alone, in the car's group of that name ([`Engine::grouped`]), each counted as the bytes the first
    /// says. One made while a setting its stamp stands for changed (it can change back, and the stamp with it) is not
    /// kept: the second says whether the stamp still holds.
    Memory(fn(&T) -> usize, &'a (dyn Fn() -> bool + Sync)),
}

/// The part of each of `want` (`(key, stamp)`, a key being a day's start, or that and more): kept in memory, else in
/// the key/value store (where `keep` says so), else made by `make(state, key)` (in the process's few places,
/// [`super::workers`]; each thread with its own `state` from `init`) and kept. A part another answer is making is
/// waited for, and made here if that one gives it up. A part made past a damaged file is given, and kept nowhere. In
/// the order of `want`.
pub(crate) fn parts<T, S>(
    e: &Engine,
    car: CarId,
    name: &'static str,
    keep: Keep<'_, T>,
    want: &[(u64, u64)],
    init: impl Fn() -> QResult<S> + Sync,
    make: impl Fn(&mut S, u64) -> QResult<T> + Sync,
) -> QResult<Vec<Arc<T>>>
where
    T: Serialize + DeserializeOwned + Send + Sync + 'static,
{
    let kv_key = |k: u64| format!("car/{car}/{name}/{k}");
    let in_memory = |k: u64, st: u64| match &keep {
        Keep::Stored | Keep::StoredWhile { .. } => e.stamped::<T>(car, name, k, st),
        Keep::Memory(..) => e.grouped::<T>(car, name, k, st),
    };
    let keep_in_memory = |k: u64, st: u64, p: &Arc<T>| match &keep {
        Keep::Stored | Keep::StoredWhile { .. } => e.keep_stamped(car, name, k, st, p.clone()),
        Keep::Memory(bytes, _) => e.keep_grouped(car, name, k, st, p.clone(), bytes(p)),
    };
    let in_store = |k: u64, st: u64| match &keep {
        Keep::Stored | Keep::StoredWhile { .. } => read_kept::<T>(e, &kv_key(k), st).map(Arc::new),
        Keep::Memory(..) => None,
    };
    let mut out: Vec<Option<Arc<T>>> = want.iter().map(|&(k, st)| in_memory(k, st)).collect();
    // (looked at only while a part is missing: the note is read from the store)
    let may = || out.iter().any(Option::is_none) && !super::workers::is_background() && !made_again(e, car);
    let old = match &keep {
        Keep::StoredWhile { old: Some(old), .. } if may() => Some(*old),
        _ => None,
    };
    // (the parts kept in the store are small and quick to read: here, so an answer whose days are all kept never waits
    // for a place)
    for (part, &(k, st)) in out.iter_mut().zip(want).filter(|(p, _)| p.is_none()) {
        super::decoding::go_on()?;
        if let Some(p) = in_store(k, st) {
            keep_in_memory(k, st, &p);
            *part = Some(p);
        } else if let Some(old) = old {
            *part = read_kept::<T>(e, &kv_key(k), old(k)).map(Arc::new);
        }
    }
    // (a query cancelled, or the engine stopping under its background work, ends at its next day, keeping nothing for
    // the day being made: its threads look at the query's flag too)
    let one = |state: &mut Option<S>, i: usize| -> QResult<Got<T>> {
        let (k, st) = want[i];
        let maker = match e.inner.parts_making.claim((car, name, k, st)) {
            Claim::Theirs(f) => return Ok(Got::Theirs(f)),
            Claim::Mine(m) => m,
        };
        // (another answer may have made it since this one looked)
        if let Some(p) = in_memory(k, st).or_else(|| in_store(k, st)) {
            keep_in_memory(k, st, &p);
            maker.made(p.clone());
            return Ok(Got::Part(p));
        }
        held(e);
        super::decoding::go_on()?;
        let met = e.db().damage_met(car);
        let s = match state {
            Some(s) => s,
            None => state.insert(init()?),
        };
        e.inner.parts_making.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let part = make(s, k)?;
        super::decoding::go_on()?;
        // (it may lack what is in a damaged file, whose stamp may be the same once it is mended: whoever waits for the
        // part makes it too, and so meets the damage)
        if e.db().damage_met(car) != met {
            return Ok(Got::Part(Arc::new(part)));
        }
        let holds = match &keep {
            Keep::Stored => true,
            Keep::StoredWhile { holds, .. } | Keep::Memory(_, holds) => holds(),
        };
        if holds && !matches!(keep, Keep::Memory(..)) {
            write_kept(e, &kv_key(k), st, &part);
        }
        let part = Arc::new(part);
        if holds {
            keep_in_memory(k, st, &part);
        }
        maker.made(part.clone());
        Ok(Got::Part(part))
    };
    let mut missing: Vec<usize> = (0..want.len()).filter(|&i| out[i].is_none()).collect();
    while !missing.is_empty() {
        let made = match super::workers::run(missing.len(), |state, j| one(state, missing[j])) {
            Ok(v) => v,
            Err(Ended::Cancelled) => return Err(super::decoding::stopped()),
            Err(Ended::Panicked(p)) => std::panic::resume_unwind(p),
        };
        let mut theirs = Vec::new();
        for (&i, got) in missing.iter().zip(made) {
            match got? {
                Got::Part(p) => out[i] = Some(p),
                Got::Theirs(f) => theirs.push((i, f)),
            }
        }
        // the others' are waited for once this answer's own are made and its places given back; those left unmade are
        // this one's next
        missing.clear();
        for (i, f) in theirs {
            match f.wait::<T>()? {
                Some(p) => out[i] = Some(p),
                None => missing.push(i),
            }
        }
    }
    Ok(out.into_iter().flatten().collect())
}

#[cfg(test)]
pub(super) mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::super::{Period, QueryError, battery, decoding, series, workers};
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    const CAR: CarId = 1;

    pub(in super::super) fn engine() -> (tempfile::TempDir, Engine) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        (dir, Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default()))
    }

    /// Waits until `what` (20 s at most).
    pub(in super::super) fn until(what: impl Fn() -> bool) {
        let t = Instant::now();
        while !what() {
            assert!(t.elapsed() < Duration::from_secs(20), "it never came");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Whether some answer waits for (or just took) a part another one is making.
    fn waited_for(e: &Engine) -> bool {
        // (the map's, its maker's, and a waiter's)
        lock(&e.inner.parts_making.0).values().any(|f| Arc::strong_count(f) > 2)
    }

    fn one_part(
        e: &Engine,
        places: &'static workers::Places,
        stamp: u64,
        make: impl Fn() -> QResult<u64> + Sync,
    ) -> QResult<u64> {
        workers::in_places(places, || {
            parts(e, CAR, "test-part", Keep::Stored, &[(DAY, stamp)], || Ok(()), |(), _| make()).map(|v| *v[0])
        })
    }

    pub(in super::super) fn a_car(e: &Engine) -> CarId {
        let car = model::Car {
            id: 0,
            name: "Made-up Car".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "Asia/Kolkata".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: 0,
            inputs: Default::default(),
        };
        e.db().create_car(car).unwrap().id
    }

    fn failed() -> QueryError {
        QueryError::Engine(crate::Error::Store("a made-up failure".into()))
    }

    /// Several answers over the same days (and parts worked out inside parts): each day made once, all get the same,
    /// and no more made at once than the process's places.
    #[test]
    fn several_answers_make_each_day_once_within_the_processs_places() {
        let (_dir, e) = engine();
        let places = workers::own_places(3);
        let want: Vec<(u64, u64)> = (0..40).map(|d| (d * DAY, d + 7)).collect();
        let made: Vec<AtomicUsize> = (0..40).map(|_| AtomicUsize::new(0)).collect();
        let inner = AtomicUsize::new(0);
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let ask = || {
            parts(
                &e,
                CAR,
                "test-outer",
                Keep::Stored,
                &want,
                || Ok(()),
                |(), k| {
                    let n = now.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(n, Ordering::SeqCst);
                    made[usize::try_from(k / DAY).unwrap()].fetch_add(1, Ordering::SeqCst);
                    // (a part made of two others, which neighbours share)
                    let two = [(k, 1), (k + DAY, 1)];
                    let v = parts(
                        &e,
                        CAR,
                        "test-inner",
                        Keep::Stored,
                        &two,
                        || Ok(()),
                        |(), k| {
                            inner.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(2));
                            Ok(k / DAY)
                        },
                    )?;
                    now.fetch_sub(1, Ordering::SeqCst);
                    Ok(*v[0] + *v[1])
                },
            )
            .unwrap()
            .iter()
            .map(|p| **p)
            .collect::<Vec<u64>>()
        };
        std::thread::scope(|s| {
            let asked: Vec<_> = (0..8)
                .map(|i| {
                    let ask = move || workers::in_places(places, ask);
                    s.spawn(move || if i % 2 == 0 { workers::in_background(ask) } else { ask() })
                })
                .collect();
            for a in asked {
                assert_eq!(a.join().unwrap(), (0..40).map(|d| 2 * d + 1).collect::<Vec<u64>>());
            }
        });
        assert!(made.iter().all(|n| n.load(Ordering::SeqCst) == 1), "a day was made twice: {made:?}");
        assert_eq!(inner.load(Ordering::SeqCst), 41);
        assert!(most.load(Ordering::SeqCst) <= 3, "{most:?}");
        assert!(lock(&e.inner.parts_making.0).is_empty());
        // kept: none made again, in memory or after a restart
        ask();
        e.forget_stamped();
        ask();
        assert!(made.iter().all(|n| n.load(Ordering::SeqCst) == 1));
    }

    /// A maker that fails, panics or is cancelled while another answer waits for its part: that one makes it itself.
    #[test]
    fn a_part_its_maker_left_is_made_by_the_one_waiting() {
        for how in ["failed", "panicked", "cancelled"] {
            let (_dir, e) = engine();
            // (its maker's, and the one who asks meanwhile)
            let p = workers::own_places(2);
            let flag = Arc::new(AtomicBool::new(false));
            let begun = AtomicBool::new(false);
            std::thread::scope(|s| {
                let first = s.spawn(|| {
                    decoding::with_cancel(flag.clone(), || {
                        one_part(&e, p, 1, || {
                            begun.store(true, Ordering::SeqCst);
                            until(|| waited_for(&e));
                            match how {
                                "failed" => Err(failed()),
                                "panicked" => panic!("a made-up failure"),
                                _ => {
                                    flag.store(true, Ordering::SeqCst);
                                    // (made to its end, but not kept: its query is gone)
                                    Ok(5)
                                }
                            }
                        })
                    })
                });
                until(|| begun.load(Ordering::SeqCst));
                assert_eq!(one_part(&e, p, 1, || Ok(6)).unwrap(), 6, "{how}");
                let r = first.join();
                assert_eq!(r.is_err(), how == "panicked", "{how}");
                assert!(r.is_err() || r.is_ok_and(|r| r.is_err()), "{how}");
            });
            assert!(lock(&e.inner.parts_making.0).is_empty(), "{how}");
            assert_eq!(one_part(&e, p, 1, || Err(failed())).unwrap(), 6, "{how}: the one kept");
        }
    }

    /// An answer waiting for another's part ends once its own query is cancelled, or the engine is stopping (under
    /// whose flag background work and a page's stoppable queries run), and its maker goes on.
    #[test]
    fn a_wait_for_anothers_part_ends_at_a_cancel_or_a_stop_and_the_maker_goes_on() {
        for stop in [false, true] {
            let (_dir, e) = engine();
            let p = workers::own_places(2);
            let flag = Arc::new(AtomicBool::new(false));
            let (begun, go) = (AtomicBool::new(false), AtomicBool::new(false));
            std::thread::scope(|s| {
                let maker = s.spawn(|| {
                    one_part(&e, p, 1, || {
                        begun.store(true, Ordering::SeqCst);
                        until(|| go.load(Ordering::SeqCst));
                        Ok(5)
                    })
                });
                until(|| begun.load(Ordering::SeqCst));
                let waits = s.spawn(|| {
                    decoding::with_cancel_or(flag.clone(), e.inner.stopping.clone(), || one_part(&e, p, 1, || Ok(6)))
                });
                until(|| waited_for(&e));
                if stop {
                    e.stopping();
                } else {
                    flag.store(true, Ordering::SeqCst);
                }
                assert!(waits.join().unwrap().is_err());
                assert!(!maker.is_finished());
                go.store(true, Ordering::SeqCst);
                assert_eq!(maker.join().unwrap().unwrap(), 5);
            });
        }
    }

    /// A day whose files changed while it is made: an answer over the files as they are now makes its own part.
    #[test]
    fn a_changed_stamp_never_takes_the_part_of_the_one_before() {
        let (_dir, e) = engine();
        let p = workers::own_places(2);
        let (begun, go) = (AtomicBool::new(false), AtomicBool::new(false));
        std::thread::scope(|s| {
            let old = s.spawn(|| {
                one_part(&e, p, 1, || {
                    begun.store(true, Ordering::SeqCst);
                    until(|| go.load(Ordering::SeqCst));
                    Ok(5)
                })
            });
            until(|| begun.load(Ordering::SeqCst));
            assert_eq!(one_part(&e, p, 2, || Ok(6)).unwrap(), 6);
            go.store(true, Ordering::SeqCst);
            assert_eq!(old.join().unwrap().unwrap(), 5);
        });
        // (the old one kept last is not taken for the new one)
        assert_eq!(one_part(&e, p, 2, || Ok(7)).unwrap(), 7);
    }

    /// The days a series works out itself without keeping them (one source's, the ends of a period) and those it keeps
    /// in memory alone (short buckets) each wait for one of the process's places, and a query already cancelled reads
    /// none, free or not.
    #[test]
    fn a_series_own_days_wait_for_a_place_and_stop_at_a_cancel() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        let pts: Vec<Sample> =
            (0..6 * 24).map(|h| Sample { t_ms: day0 + h * DAY / 24, soc: Some(50.0), ..Sample::default() }).collect();
        e.db().write_points(car, model::Source::Live, day0, day0 + 6 * DAY, &pts).unwrap();
        let ask = |source: Option<&str>, from_ms: u64, to_ms: u64| {
            let q = series::SeriesQuery {
                from_ms: Some(from_ms),
                to_ms: Some(to_ms),
                max_points: Some(100),
                source: source.map(String::from),
                ..Default::default()
            };
            series::series(&e, car, &q, day0 + 6 * DAY).map(|s| s.body.bucket_ms)
        };
        let end = day0 + 6 * DAY;
        // one source's days by the hours, then a day in short buckets
        for (source, from, hours) in [(Some("smo"), day0, true), (Some("can"), day0, true), (None, end - DAY, false)] {
            let p = workers::own_places(1);
            std::thread::scope(|s| {
                let taken = p.all_taken();
                let asked = s.spawn(move || workers::in_places(p, || ask(source, from, end)));
                until(|| p.waiting() == (1, 0));
                drop(taken);
                assert_eq!(asked.join().unwrap().unwrap().is_multiple_of(3_600_000), hours, "{source:?}");
            });
            let gone = Arc::new(AtomicBool::new(true));
            let r = workers::in_places(p, || decoding::with_cancel(gone, || ask(source, from, end)));
            assert!(r.is_err(), "{source:?}: a cancelled query read its days");
        }
        // and the first day of a period that begins inside it
        let gone = Arc::new(AtomicBool::new(true));
        assert!(decoding::with_cancel(gone, || ask(None, day0 + 1, day0 + DAY)).is_err());
    }

    /// A sample every `every_s` seconds of `days` from `day0`, in the hours `some` says (made up).
    fn points(day0: u64, days: u64, every_s: u64, phase: f64, some: fn(u64) -> bool) -> Vec<Sample> {
        (0..days * DAY / (every_s * 1000))
            .map(|i| (i, day0 + i * every_s * 1000))
            .filter(|(_, t)| some(t / 3_600_000))
            .map(|(i, t_ms)| {
                let x = i as f64 * 0.037 + phase;
                Sample {
                    t_ms,
                    soc: Some(50.0 + 30.0 * (x / 7.0).sin()),
                    range_km: Some(210.0 + 100.0 * (x / 7.0).sin()),
                    speed_kmh: i.is_multiple_of(3).then(|| 60.0 * x.cos().abs()),
                    outside_temp_c: Some(12.0 + 6.0 * (x / 3.8).sin()),
                    battery_temp_c: Some(25.0 + (x / 5.0).cos()),
                    lat: Some(-30.0 + 0.1 * (x / 9.0).sin()),
                    lon: Some(-140.0 + 0.1 * (x / 9.0).cos()),
                    odometer_km: Some(1000.0 + phase + (t_ms - day0) as f64 / 360_000.0),
                    ..Sample::default()
                }
            })
            .collect()
    }

    /// SMO's, the Tesla API's and a TeslaMate import's samples of the same days, each with its holes; the cabin's
    /// temperature is in the import alone.
    pub(in super::super) fn three_inputs(e: &Engine, car: CarId, day0: u64, days: u64) {
        let end = day0 + days * DAY;
        let smo = points(day0, days, 60, 0.0, |h| h % 5 != 0);
        e.db().write_points(car, model::Source::Live, day0, end, &smo).unwrap();
        let api = points(day0, days, 97, 1.0, |h| h % 3 == 0);
        e.db().write_points(car, Stream::from(model::Input::TeslaApi), day0, end, &api).unwrap();
        let mut tm = points(day0, days, 120, 2.0, |h| h % 7 < 5);
        for s in &mut tm {
            s.inside_temp_c = Some(20.0);
        }
        e.db().write_points(car, model::Source::Teslamate, day0, end, &tm).unwrap();
    }

    /// The long periods' answers, and every part kept of them, byte for byte what one thread makes: asked by several
    /// at once, in the background too.
    #[test]
    fn several_threads_give_and_keep_what_one_gives() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        let days = 9;
        three_inputs(&e, car, day0, days);

        let end = day0 + days * DAY;
        let per = Period::new(Some(day0 + 1_234), Some(end));
        let answers = || {
            let q = series::SeriesQuery {
                from_ms: per.from_ms,
                to_ms: per.to_ms,
                max_points: Some(120),
                fields: ["soc_pct", "range_km", "speed_kph", "outside_c"].map(String::from).to_vec(),
                ..Default::default()
            };
            let level = battery::LevelQuery { period: per, bucket: Some("day".into()), ..Default::default() };
            [
                serde_json::to_string(&series::series(&e, car, &q, end).unwrap()).unwrap(),
                serde_json::to_string(&battery::battery_level(&e, car, &level, end).unwrap()).unwrap(),
                serde_json::to_string(&battery::temperatures(&e, car, &per, end).unwrap()).unwrap(),
            ]
        };
        let kept = || -> Vec<(String, Vec<u8>)> {
            let mut keys = e.db().kv().keys(NS).unwrap();
            keys.sort();
            let get = |k: &String| db::decompress(&e.db().kv().get(NS, k).unwrap().unwrap()).unwrap();
            keys.iter().map(|k| (k.clone(), get(k))).collect()
        };
        let one = workers::on_one_thread(answers);
        let one_kept = kept();
        for name in ["series-day", "raw-slots", "temp-quantiles"] {
            assert!(one_kept.iter().filter(|(k, _)| k.contains(name)).count() >= 7, "{name}");
        }
        e.forget_stamped();
        for (k, _) in &one_kept {
            e.db().kv().delete(NS, k).unwrap();
        }
        let places = workers::own_places(4);
        let answers = &|| workers::in_places(places, answers);
        std::thread::scope(|s| {
            let asked: Vec<_> = (0..5)
                .map(|i| s.spawn(move || if i == 0 { workers::in_background(answers) } else { answers() }))
                .collect();
            for a in asked {
                assert_eq!(a.join().unwrap(), one);
            }
        });
        assert_eq!(kept(), one_kept);
    }

    /// A part kept in memory alone is made once, but not kept when what it rests on changed while it was made.
    #[test]
    fn a_part_made_while_a_setting_changed_is_not_kept() {
        let (_dir, e) = engine();
        let ask = |made: u64, holds: bool| {
            let still = || holds;
            let keep = Keep::Memory(|_: &u64| 8, &still);
            *parts(&e, CAR, "test-memory", keep, &[(DAY, 1)], || Ok(()), |(), _| Ok(made)).unwrap()[0]
        };
        assert_eq!(ask(1, false), 1);
        assert_eq!(e.grouped_kept_for_tests(CAR, "test-memory"), 0);
        assert_eq!(ask(2, true), 2, "made again");
        assert_eq!(ask(3, true), 2, "taken as kept");
        assert!(read_kept::<u64>(&e, &format!("car/{CAR}/test-memory/{DAY}"), 1).is_none());
    }

    /// One kept in the key/value store as well is written nowhere then: a restart would bring it back.
    #[test]
    fn a_stored_part_made_while_a_setting_changed_is_not_kept() {
        let (_dir, e) = engine();
        let ask = |made: u64, holds: bool| {
            let (still, old) = (|| holds, |_: u64| 0u64);
            let keep = Keep::StoredWhile { holds: &still, old: Some(&old) };
            *parts(&e, CAR, "test-stored", keep, &[(DAY, 1)], || Ok(()), |(), _| Ok(made)).unwrap()[0]
        };
        assert_eq!(ask(1, false), 1);
        assert_eq!(e.stamped_kept_for_tests(CAR, "test-stored"), 0);
        assert!(e.db().kv().keys(NS).unwrap().is_empty());
        assert_eq!(ask(2, true), 2, "made again");
        e.forget_stamped();
        assert_eq!(ask(3, true), 2, "taken as kept, after a restart too");
    }

    /// A part an earlier version kept is given to a page as it is until the background made it again; once all were,
    /// one found still (an older version ran in between) is made at once.
    #[test]
    fn a_part_of_an_earlier_version_is_made_again_in_the_background_not_for_a_page() {
        let (_dir, e) = engine();
        let key = format!("car/{CAR}/test-stored/{DAY}");
        let ask = |made: u64| {
            let (still, old) = (|| true, |_: u64| 7u64);
            let keep = Keep::StoredWhile { holds: &still, old: Some(&old) };
            *parts(&e, CAR, "test-stored", keep, &[(DAY, 1)], || Ok(()), |(), _| Ok(made)).unwrap()[0]
        };
        write_kept(&e, &key, 7, &5u64);
        assert_eq!(ask(6), 5);
        assert_eq!(e.stamped_kept_for_tests(CAR, "test-stored"), 0, "not kept as one of now");
        assert_eq!(workers::in_background(|| ask(6)), 6);
        assert_eq!(read_kept::<u64>(&e, &key, 1), Some(6));
        assert_eq!(ask(8), 6);
        // one of another stamp altogether is no one's
        e.forget_stamped();
        write_kept(&e, &key, 9, &5u64);
        assert_eq!(ask(10), 10);
        e.forget_stamped();
        note_made_again(&e, CAR);
        write_kept(&e, &key, 7, &5u64);
        assert_eq!(ask(11), 11);
    }

    /// The parts kept forgotten, on disk too.
    fn forget_all(e: &Engine) {
        e.forget_stamped();
        for k in e.db().kv().keys(NS).unwrap() {
            e.db().kv().delete(NS, &k).unwrap();
        }
    }

    /// A long period's kept hours follow the order the car's inputs win in.
    #[test]
    fn a_changed_order_of_the_inputs_changes_the_hours_kept() {
        use super::super::fleet;
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        three_inputs(&e, car, day0, 4);
        let end = day0 + 4 * DAY;
        let q = in_buckets(3_600_000, day0, end, &["soc_pct", "lat", "speed_kph"], &[]);
        let ask = || series::series(&e, car, &q, end).unwrap().body.values;
        let before = ask();
        assert_eq!(e.stamped_kept_for_tests(car, "series-day"), 4);
        let version = fleet::car_settings(&e, car).unwrap().body.version;
        let words = ["tesla_api", "smo", "teslafi_api", "teslamate_local"];
        let order = serde_json::json!({ "version": version, "source_order": words });
        fleet::patch_settings(&e, car, order.as_object().unwrap()).unwrap();
        let after = ask();
        assert_ne!(after, before, "the hours kept in the order before");
        forget_all(&e);
        assert_eq!(ask(), after);
    }

    /// The local TeslaMate's battery % is judged by the one stored up to two days before: that one written again, the
    /// hours of the day are made again.
    #[test]
    fn the_hours_kept_follow_the_battery_percent_of_two_days_before() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day = 1_780_000_000_000 / DAY * DAY;
        let tm = Stream::from(model::Input::TeslamateLocal);
        let put = |t_ms: u64, soc: f64| {
            let s = Sample { t_ms, soc: Some(soc), odometer_km: Some(100.0), ..Sample::default() };
            e.db().write_points(car, tm, t_ms, t_ms + 1_000, &[s]).unwrap();
        };
        put(day - 2 * DAY + DAY / 2, 70.0);
        put(day + DAY / 4, 80.0);
        let q = in_buckets(3_600_000, day, day + DAY, &["soc_pct"], &["last"]);
        let ask = || series::series(&e, car, &q, day + DAY).unwrap().body.values["soc_pct"][6];
        assert_eq!(ask(), Some(80.0));
        // (now the 80 % is the one from before, carried)
        put(day - 2 * DAY + DAY / 2, 80.0);
        assert_eq!(ask(), None);
        forget_all(&e);
        assert_eq!(ask(), None);
    }

    /// The gap filling turned off as a long period's days are made, and on again: what was made without it is not
    /// what the days show from then on.
    #[test]
    fn hours_made_while_the_gap_filling_changed_are_not_kept() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        three_inputs(&e, car, day0, 3);
        let end = day0 + 3 * DAY;
        let q = in_buckets(3_600_000, day0, end, &["soc_pct", "cabin_c"], &[]);
        let ask = || series::series(&e, car, &q, end).unwrap().body.values;
        let filled = ask();
        forget_all(&e);
        let p = workers::own_places(2);
        std::thread::scope(|s| {
            hold(&e, true);
            let asked = s.spawn(|| workers::in_places(p, ask));
            until(|| held_now(&e) > 0);
            e.set_import_gap_fill(false);
            hold(&e, false);
            assert_ne!(asked.join().unwrap(), filled, "the days were made before the change");
        });
        e.set_import_gap_fill(true);
        assert_eq!(ask(), filled);
        e.forget_stamped();
        assert_eq!(ask(), filled, "a day made without the filling was kept on disk");
    }

    /// A series over `[a, b)` in buckets of `w`.
    fn in_buckets(w: u64, a: u64, b: u64, fields: &[&str], agg: &[&str]) -> series::SeriesQuery {
        let max = (b - 1) / w - a / w + 1;
        assert_eq!(series::bucket_for(a, b, max), w);
        series::SeriesQuery {
            fields: fields.iter().map(|f| f.to_string()).collect(),
            from_ms: Some(a),
            to_ms: Some(b),
            max_points: Some(max),
            agg: agg.iter().map(|x| x.to_string()).collect(),
            source: None,
        }
    }

    /// A week in short buckets keeps its whole days in memory: made, and taken as kept, the answer is byte for byte
    /// the one every day is read for. Nothing of it goes to the key/value store.
    #[test]
    fn a_week_in_short_buckets_is_the_same_with_its_days_kept() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        three_inputs(&e, car, day0, 9);
        let end = day0 + 9 * DAY;
        let ask = |q: &series::SeriesQuery| serde_json::to_string(&series::series(&e, car, q, end).unwrap()).unwrap();
        let asked: [(&[&str], &[&str]); 4] = [
            (&["soc_pct", "range_km", "speed_kph", "outside_c"], &[]),
            (&["lat", "lon", "odometer_km", "cabin_c"], &[]),
            (&["battery_c"], &["min"]),
            (&["speed_kph", "odometer_km"], &["last", "max", "mean"]),
        ];
        // (from inside a day to inside another, and over whole days)
        let ends = [(day0 + DAY / 4 + 1_234, day0 + 8 * DAY + DAY / 2 + 77), (day0 + DAY, day0 + 8 * DAY)];
        let mut kept = 0;
        for w in [300_000, 600_000, 900_000, 1_800_000] {
            for (fields, agg) in asked {
                for (a, b) in ends {
                    let q = in_buckets(w, a, b, fields, agg);
                    let read = series::every_day_read(|| ask(&q));
                    assert_eq!(e.grouped_kept_for_tests(car, "series-fine"), kept, "a day was kept by the reading");
                    assert_eq!(ask(&q), read, "made: {w} {fields:?} {agg:?}");
                    // (the seven days between are the same ones for both periods)
                    kept = kept.max(e.grouped_kept_for_tests(car, "series-fine"));
                    assert_eq!(ask(&q), read, "kept: {w} {fields:?} {agg:?}");
                }
            }
        }
        assert_eq!(kept, 4 * 4 * 7);
        let stored = e.db().kv().keys(NS).unwrap();
        assert!(!stored.iter().any(|k| k.contains("series-fine")), "{stored:?}");
        // shorter buckets, many fields, quantiles and one source's keep nothing
        let many = ["soc_pct", "range_km", "speed_kph", "outside_c", "battery_c", "lat", "lon", "cabin_c", "lv_v"];
        let mut one_source = in_buckets(900_000, day0, end, &["soc_pct"], &[]);
        one_source.source = Some("smo".into());
        for q in [
            in_buckets(120_000, day0, end, &["soc_pct"], &[]),
            in_buckets(900_000, day0, end, &many, &[]),
            in_buckets(900_000, day0, end, &["soc_pct"], &["p85"]),
            one_source,
        ] {
            ask(&q);
            assert_eq!(e.grouped_kept_for_tests(car, "series-fine"), kept, "{q:?}");
        }
    }

    /// A sample written into a day: that day is made again, with the days it is read for (the one before it, whose
    /// last values it may fill, and the three after, whose battery % may have been carried from it); no other.
    #[test]
    fn a_sample_written_makes_only_the_days_around_it_again() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        three_inputs(&e, car, day0, 9);
        let end = day0 + 9 * DAY;
        let q = in_buckets(900_000, day0, end, &["soc_pct", "lat"], &[]);
        let ask = || serde_json::to_string(&series::series(&e, car, &q, end).unwrap()).unwrap();
        let p = workers::own_places(2);
        let made = || {
            let before = p.pieces_begun();
            let body = workers::in_places(p, ask);
            assert_eq!(body, series::every_day_read(ask));
            (p.pieces_begun() - before, body)
        };
        let (n, first) = made();
        assert_eq!(n, 9);
        assert_eq!(made(), (0, first.clone()));
        let mut last = first;
        // (into a finished day, then into the last one, as a car streaming now)
        for (day, again) in [(4, 5), (8, 2)] {
            let t = day0 + day * DAY + DAY / 2 + 1_000;
            let s = Sample { t_ms: t, soc: Some(3.0), lat: Some(-31.0), ..Sample::default() };
            e.db().write_points(car, model::Source::Live, t, t + 1_000, &[s]).unwrap();
            let (n, body) = made();
            assert_eq!(n, again, "day {day}");
            assert_ne!(body, last);
            assert_eq!(made(), (0, body.clone()));
            last = body;
        }
    }

    /// What a day's part rests on besides its files: the gap filling, the order of the inputs, a span flipped to the
    /// imported side and the import chosen where two cover the same time each change the answer at once.
    #[test]
    fn a_changed_choice_changes_a_week_in_short_buckets() {
        use super::super::{Paging, fleet, system};
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        three_inputs(&e, car, day0, 9);
        let end = day0 + 9 * DAY;
        let tf = points(day0, 9, 180, 4.0, |h| h % 7 < 5);
        e.db().write_points(car, model::Source::Teslafi, day0, end, &tf).unwrap();
        // both imports have a drive in the days both cover, and live logging was on for three of them
        let (tm, tf) = (model::Source::Teslamate, model::Source::Teslafi);
        let id = |source, n| crate::importer::imported_id_of(source, car, n);
        let drive = |source: model::Source, n: i64, start_ms: u64| -> Drive {
            serde_json::from_value(serde_json::json!({
                "id": id(source, n), "car": car, "start_ms": start_ms, "end_ms": start_ms + 3_600_000,
                "distance_km": 40.0, "source": source, "rules_version": timeline::RULES_VERSION,
            }))
            .unwrap()
        };
        let state = |id: u64, source: model::Source, from: u64, to: u64| db::StateRow {
            id,
            span: model::StateSpan {
                car,
                state: model::State::Online,
                start_ms: day0 + from * DAY,
                end_ms: day0 + to * DAY,
                buses: Vec::new(),
                source,
                inputs: model::Inputs::NONE,
            },
        };
        let noon = day0 + 4 * DAY + DAY / 2;
        e.db().upsert(car, &[drive(tm, 1, noon), drive(tf, 1, noon)]).unwrap();
        let live = state(timeline::drive_id(car, day0 + 3 * DAY), model::Source::Live, 3, 6);
        e.db().upsert(car, &[live, state(id(tm, 1), tm, 1, 8), state(id(tf, 1), tf, 1, 8)]).unwrap();

        let q = in_buckets(900_000, day0, end, &["soc_pct", "lat", "cabin_c"], &[]);
        let ask = || series::series(&e, car, &q, end).unwrap();
        let json = |x: &super::super::Scoped<series::Columns>| serde_json::to_string(x).unwrap();
        let mut last = ask();
        let mut changed = |what: &str| {
            let now = ask();
            assert_ne!(now.body.values, last.body.values, "{what} changed nothing");
            assert_eq!(json(&now), json(&series::every_day_read(ask)), "{what}");
            last = now;
        };
        e.set_import_gap_fill(false);
        changed("the gap filling off");
        e.set_import_gap_fill(true);
        changed("the gap filling on");
        let version = fleet::car_settings(&e, car).unwrap().body.version;
        let words = ["tesla_api", "smo", "teslafi_api", "teslamate_local"];
        let order = serde_json::json!({ "version": version, "source_order": words });
        fleet::patch_settings(&e, car, order.as_object().unwrap()).unwrap();
        changed("the order of the inputs");
        let overlaps = system::overlaps(&e, car, &Paging::default()).unwrap().body.items;
        for (kind, shown) in [("imports", "import:teslafi"), ("live", "import:teslamate")] {
            let o = overlaps.iter().find(|o| o.kind == kind).unwrap();
            assert_ne!(o.shown_source, shown, "already chosen");
            system::set_overlap(&e, car, &o.id, shown, None).unwrap();
            changed(kind);
        }
    }
}
