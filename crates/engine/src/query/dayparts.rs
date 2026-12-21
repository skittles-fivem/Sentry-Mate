//! Parts of answers worked out a UTC day at a time (a series' sums per hour, a day's temperatures...) and kept with a
//! stamp of the files they were read from ([`db::Db::day_stamps`] of every stream, and a key of what else they rest
//! on): in memory ([`Engine::stamped`]) and in the sealed key/value store ([`NS`]), so a long period reads only the
//! days written since (today, mostly), also after a restart. Days not kept are worked out a few at a time for the
//! whole process ([`super::workers`]), each by one answer while any other that needs it waits for it ([`Making`]). A
//! kept part is only ever a cache: it is made again whenever it is missing, unreadable or stale.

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
            v.push((s, e.db().day_stamps::<Sample>(car, s)?.into_iter().collect()));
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
    /// `None` when the files can't all be looked at (a damaged pack of days no drive asked for is in, say): nothing is
    /// kept then, and each drive is read, or fails, as its own days do.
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

    /// Whether the car's inputs are still joined in the order they were when the stamps were taken: a part made
    /// while that changed is not kept.
    pub(crate) fn holds(&self, e: &Engine, car: CarId) -> bool {
        e.source_order(car) == self.order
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

/// The parts being made now, each by one thread ([`Making::claim`]): whoever else needs one meanwhile waits for it and
/// takes it, rather than read the same day a second time. A part is known by its car, name, key and stamp, so one made
/// from files that changed meanwhile never stands in for one of the files as they are now.
#[derive(Default)]
pub(crate) struct Making(Mutex<HashMap<PartKey, Arc<Flight>>>);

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

/// The part of each of `want` (`(key, stamp)`, a key being a day's start, or that and more): kept in memory, else in
/// the key/value store, else made by `make(state, key)` (in the process's few places, [`super::workers`]; each thread
/// with its own `state` from `init`) and kept. A part another answer is making is waited for, and made here if that
/// one gives it up. In the order of `want`.
pub(crate) fn parts<T, S>(
    e: &Engine,
    car: CarId,
    name: &'static str,
    want: &[(u64, u64)],
    init: impl Fn() -> QResult<S> + Sync,
    make: impl Fn(&mut S, u64) -> QResult<T> + Sync,
) -> QResult<Vec<Arc<T>>>
where
    T: Serialize + DeserializeOwned + Send + Sync + 'static,
{
    let kv_key = |k: u64| format!("car/{car}/{name}/{k}");
    let mut out: Vec<Option<Arc<T>>> = want.iter().map(|&(k, st)| e.stamped::<T>(car, name, k, st)).collect();
    // (the parts kept in the store are small and quick to read: here, so an answer whose days are all kept never waits
    // for a place)
    for (part, &(k, st)) in out.iter_mut().zip(want).filter(|(p, _)| p.is_none()) {
        super::decoding::go_on()?;
        if let Some(p) = read_kept::<T>(e, &kv_key(k), st) {
            let p = Arc::new(p);
            e.keep_stamped(car, name, k, st, p.clone());
            *part = Some(p);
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
        let done = e.stamped::<T>(car, name, k, st);
        if let Some(p) = done.or_else(|| read_kept::<T>(e, &kv_key(k), st).map(Arc::new)) {
            e.keep_stamped(car, name, k, st, p.clone());
            maker.made(p.clone());
            return Ok(Got::Part(p));
        }
        held(e);
        super::decoding::go_on()?;
        let s = match state {
            Some(s) => s,
            None => state.insert(init()?),
        };
        let part = make(s, k)?;
        super::decoding::go_on()?;
        write_kept(e, &kv_key(k), st, &part);
        let part = Arc::new(part);
        e.keep_stamped(car, name, k, st, part.clone());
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
            parts(e, CAR, "test-part", &[(DAY, stamp)], || Ok(()), |(), _| make()).map(|v| *v[0])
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

    /// The days a series works out itself without keeping them (one source's, the ends of a period, short buckets)
    /// each wait for one of the process's places, and a query already cancelled reads none, free or not.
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

    /// The long periods' answers, and every part kept of them, byte for byte what one thread makes: asked by several
    /// at once, in the background too.
    #[test]
    fn several_threads_give_and_keep_what_one_gives() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        let days = 9;
        let points = |every_s: u64, phase: f64, some: fn(u64) -> bool| -> Vec<Sample> {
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
                        ..Sample::default()
                    }
                })
                .collect()
        };
        let smo = points(60, 0.0, |h| h % 5 != 0);
        e.db().write_points(car, model::Source::Live, day0, day0 + days * DAY, &smo).unwrap();
        let api = points(97, 1.0, |h| h % 3 == 0);
        e.db().write_points(car, Stream::from(model::Input::TeslaApi), day0, day0 + days * DAY, &api).unwrap();
        let tm = points(120, 2.0, |h| h % 7 < 5);
        e.db().write_points(car, model::Source::Teslamate, day0, day0 + days * DAY, &tm).unwrap();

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
}
