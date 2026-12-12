//! Works out in the background what the pages' long periods read (each day's kept parts: [`crate::query::dayparts`]),
//! so a page's first call on a long history finds them done instead of making them: after the engine started (once
//! the logs waiting are decoded) for every car, most recently active first, and after an import for the cars it
//! brought rows to. It runs the answers themselves (a year of the series, the battery level, the projected range, the
//! temperatures, the statistics by month), so what it keeps is exactly what a request would keep; their per-day work
//! goes a few days at a time, after any page's ([`crate::query::workers`]).
//!
//! One pass at a time; a car asked for meanwhile waits for the next pass. A failure only means a page makes the part
//! itself.

use crate::query::{Period, battery, reports, series};
use crate::{Engine, lock, now_ms};
use model::CarId;
use std::collections::BTreeSet;

const DAY: u64 = 86_400_000;

/// What waits for the next pass.
#[derive(Default)]
pub(crate) struct Warm {
    running: bool,
    every_car: bool,
    cars: BTreeSet<CarId>,
    /// This car's working out panics (tests).
    #[cfg(test)]
    panic_car: Option<CarId>,
}

impl Engine {
    /// Works out a car's (`None`: every car's) long periods in the background (see [`crate::warm`]).
    pub fn warm(&self, car: Option<CarId>) {
        {
            let mut w = lock(&self.inner.warm);
            match car {
                Some(c) => {
                    w.cars.insert(c);
                }
                None => w.every_car = true,
            }
            if w.running {
                return;
            }
            w.running = true;
        }
        // (none starts once the engine is stopping: the data folder may change once it stopped)
        let (Ok(rt), Some(writer)) = (self.handle(), self.writer()) else {
            lock(&self.inner.warm).running = false;
            return;
        };
        let e = self.clone();
        // on a thread of its own, never one of the runtime's blocking threads: it waits while logs wait to be decoded,
        // and their decoding (and what it reads) must never wait for the threads it holds
        Engine::background(&rt, "warm", writer, move || {
            // the engine stopping ends the pass at its next step, and stops a decoding under way
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::query::decoding::with_cancel(e.inner.stopping.clone(), || passes(&e));
            }));
            if let Err(p) = r {
                // (outside a car's working out: none runs now, so the next ask starts a pass again)
                lock(&e.inner.warm).running = false;
                tracing::error!("long periods: {}", crate::query::pack_logs::panic_words(p.as_ref()));
            }
        });
    }
}

#[cfg(test)]
impl Engine {
    /// Whether a pass runs or waits to (tests).
    pub(crate) fn warm_asked(&self) -> bool {
        let w = lock(&self.inner.warm);
        w.running || w.every_car || !w.cars.is_empty()
    }
}

/// The passes, until none is asked for or the engine is stopping (then none runs: marked so as it ends).
fn passes(e: &Engine) {
    let stopped = || {
        lock(&e.inner.warm).running = false;
    };
    loop {
        // the logs waiting (a start's, an upload's) first: their decoding needs the cores more
        while e.queued() > 0 {
            if e.is_stopping() {
                return stopped();
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let (every, cars) = {
            let mut w = lock(&e.inner.warm);
            if e.is_stopping() || !w.every_car && w.cars.is_empty() {
                w.running = false;
                return;
            }
            (std::mem::take(&mut w.every_car), std::mem::take(&mut w.cars))
        };
        let cars = if every { every_car(e) } else { cars.into_iter().collect() };
        for car in cars {
            if e.is_stopping() {
                return stopped();
            }
            let t = std::time::Instant::now();
            // (a car whose working out panics is that car's failure alone: the pass goes on with the other cars, and
            // later passes still run)
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::query::workers::in_background(|| warm_car(e, car))
            })) {
                Ok(Ok(())) => tracing::debug!("car {car}: long periods worked out in {:?}", t.elapsed()),
                Ok(Err(err)) => tracing::debug!("car {car}: long periods not worked out ahead: {err}"),
                Err(p) => tracing::error!(
                    "car {car}: long periods not worked out ahead: {}",
                    crate::query::pack_logs::panic_words(p.as_ref())
                ),
            }
        }
    }
}

/// Every car, most recently active first.
fn every_car(e: &Engine) -> Vec<CarId> {
    let mut out = Vec::new();
    let mut q = db::FleetQuery { search: None, limit: 200, after: None };
    while let Ok(page) = e.db().fleet(&q) {
        out.extend(page.cars.iter().map(|c| c.car.id));
        match page.next {
            Some(n) => q.after = Some(n),
            None => break,
        }
    }
    out
}

/// The answers whose day parts the pages read most: over the last year (and the series over the whole history).
fn warm_car(e: &Engine, car: CarId) -> crate::query::QResult<()> {
    #[cfg(test)]
    if lock(&e.inner.warm).panic_car == Some(car) {
        panic!("a made-up failure working out car {car}'s long periods");
    }
    let now = now_ms();
    let year = Period::new(Some(now.saturating_sub(365 * DAY)), Some(now));
    let q = series::SeriesQuery {
        from_ms: year.from_ms,
        to_ms: year.to_ms,
        max_points: Some(1000),
        ..series::SeriesQuery::default()
    };
    // (each answer only once the engine is not stopping)
    let go = || !e.is_stopping();
    if go() {
        series::series(e, car, &q, now)?;
    }
    if go() {
        let level = battery::LevelQuery { period: year, bucket: Some("day".into()), ..Default::default() };
        battery::battery_level(e, car, &level, now)?;
    }
    if go() {
        let range = battery::RangeQuery { period: year, ..Default::default() };
        battery::projected_range(e, car, &range, now)?;
    }
    if go() {
        battery::temperatures(e, car, &year, now)?;
    }
    if go() {
        // the charges' import-filled values (kept per charge) and the parked spells' reads the statistics page needs
        reports::car_statistics(e, car, "month", &Period::default(), &crate::query::Paging::first(12))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use model::{Sample, Source};
    use std::time::{Duration, Instant};

    /// A runtime of the test's own, shut down without waiting on a pass that never ends (the test fails, not hangs).
    struct Rt(Option<tokio::runtime::Runtime>);

    impl Drop for Rt {
        fn drop(&mut self) {
            if let Some(rt) = self.0.take() {
                rt.shutdown_timeout(Duration::from_millis(100));
            }
        }
    }

    /// A stopping engine's queue never drains: a pass waiting for it ends once the engine is stopping, rather than
    /// wait on and hold the engine's stop.
    #[test]
    fn a_pass_waiting_for_the_queue_ends_once_the_engine_is_stopping() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = std::sync::Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let e = Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default());
        // never started (its queue drains only when told), a log waiting
        let rt = Rt(Some(tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap()));
        *lock(&e.inner.handle) = Some(rt.0.as_ref().unwrap().handle().clone());
        e.inner.outstanding_add();
        e.warm(None);
        std::thread::sleep(Duration::from_millis(200));
        assert!(lock(&e.inner.warm).running, "the pass waits for the queue");
        let t = Instant::now();
        e.stopping();
        // (the queue never drains: a pass that did not look at the stop would never end, however long it is given)
        while lock(&e.inner.warm).running {
            assert!(t.elapsed() < Duration::from_secs(20), "the pass did not end once the engine was stopping");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// An engine (not started) with `cars` made-up cars, each of `days` whole days of an import a month ago, a point
    /// every `every_min` minutes.
    fn engine_with_days(cars: usize, days: u64, every_min: u64) -> (tempfile::TempDir, Engine, Vec<CarId>) {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = std::sync::Arc::new(v);
        let store = ingest::Store::new(data.join("can"), v.clone());
        let db = db::Db::open(&data, v, db::Options::default()).unwrap();
        let e = Engine::new(db, store, crate::Options::default());
        let day0 = (now_ms() / DAY - 30) * DAY;
        let n = days * 1440 / every_min;
        let pts: Vec<Sample> = (0..n)
            .map(|i| Sample {
                t_ms: day0 + i * every_min * 60_000,
                soc: Some(50.0 + (i % 40) as f64),
                ..Sample::default()
            })
            .collect();
        let ids = (0..cars)
            .map(|i| {
                let car = e
                    .db()
                    .create_car(model::Car {
                        id: 0,
                        name: format!("Made-up Car {i}"),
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
                    .id;
                e.db().write_points(car, Source::Teslamate, day0, day0 + days * DAY, &pts).unwrap();
                car
            })
            .collect();
        (dir, e, ids)
    }

    /// The day parts kept of `car`'s series.
    fn series_kept(e: &Engine, car: CarId) -> usize {
        let keys = e.db().kv().keys(crate::query::dayparts::NS).unwrap();
        keys.iter().filter(|k| k.starts_with(&format!("car/{car}/series-day/"))).count()
    }

    /// Waits until no warm pass runs: whether that came within 60 s.
    async fn pass_ended(e: &Engine) -> bool {
        for _ in 0..1200 {
            if !lock(&e.inner.warm).running {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        false
    }

    /// Waits until none of the engine's threads that write the data folder runs (the warm thread gives its place back
    /// just after its pass is marked ended): whether that came within 10 s.
    async fn writers_gone(e: &Engine) -> bool {
        for _ in 0..200 {
            if e.writers_running() == 0 {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        false
    }

    /// A pass works in the process's places, behind any page that waits for one.
    #[test]
    fn a_pass_waits_for_a_place_in_the_background() {
        use crate::query::workers;
        let (_dir, e, cars) = engine_with_days(1, 3, 30);
        lock(&e.inner.warm).cars.insert(cars[0]);
        let p = workers::own_places(1);
        std::thread::scope(|s| {
            let taken = p.all_taken();
            let pass = s.spawn(|| workers::in_places(p, || passes(&e)));
            let t = Instant::now();
            while p.waiting() != (0, 1) {
                assert!(t.elapsed() < Duration::from_secs(20), "the pass waits as {:?}", p.waiting());
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(series_kept(&e, cars[0]), 0);
            drop(taken);
            pass.join().unwrap();
        });
        assert!(series_kept(&e, cars[0]) > 0);
    }

    /// A panic while a car's long periods are worked out: the pass goes on with the other cars, ends, and a later
    /// ask for that car starts a pass again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panic_working_out_a_cars_long_periods_fails_that_car_alone() {
        let (_dir, e, cars) = engine_with_days(2, 3, 30);
        let (a, b) = (cars[0], cars[1]);
        assert!(a < b);
        e.start().unwrap();
        {
            let mut w = lock(&e.inner.warm);
            w.panic_car = Some(a);
            // (both in one pass, the one that panics first)
            w.cars.insert(a);
            w.cars.insert(b);
        }
        e.warm(Some(a));
        assert!(pass_ended(&e).await, "the pass never ended");
        assert_eq!(series_kept(&e, a), 0);
        assert!(series_kept(&e, b) > 0, "the other car's long periods were not worked out");
        assert!(writers_gone(&e).await, "the warm thread never gave its place back");
        // the failure gone: asked again, the car is worked out
        lock(&e.inner.warm).panic_car = None;
        e.warm(Some(a));
        assert!(pass_ended(&e).await, "no later pass ran");
        assert!(series_kept(&e, a) > 0, "the car was never worked out again");
    }

    /// A stop while a pass works out a long period's days: the warm thread ends within the stop (its day parts look
    /// at the engine stopping, on every thread they run on), keeping no day part after the stop began, and none
    /// starts after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_ends_a_warm_pass_inside_a_long_period_and_nothing_is_kept_after_it() {
        let (_dir, e, cars) = engine_with_days(1, 20, 10);
        let car = cars[0];
        e.start().unwrap();
        assert!(e.db().kv().keys(crate::query::dayparts::NS).unwrap().is_empty());
        // the start's own work done first, each of its threads that write the data folder gone (the look at every
        // car's logs, the invoice prices, the re-dating's look, the pack's first round of fills, which begins once the
        // queue is empty, as the pass does): the warm thread is then the only one, whatever the machine's load
        let idle = tokio::time::timeout(std::time::Duration::from_secs(60), e.idle()).await;
        assert!(idle.is_ok(), "the start's work never ended");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while crate::query::pack_logs::passes_done(&e) == 0 {
            assert!(std::time::Instant::now() < until, "the pack's first round never came");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(writers_gone(&e).await, "the start's work never gave its places back");
        // every day's part held before it is made, the pass inside its first answer
        crate::query::dayparts::hold(&e, true);
        e.warm(Some(car));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while crate::query::dayparts::held_now(&e) == 0 {
            assert!(std::time::Instant::now() < until, "the pass never reached a day part");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(e.writers_running(), 1, "the warm thread alone holds a writer");
        let t = std::time::Instant::now();
        let e2 = e.clone();
        let ended =
            tokio::task::spawn_blocking(move || e2.stop_writers(std::time::Duration::from_secs(20))).await.unwrap();
        assert!(ended, "the warm thread did not end within the stop");
        assert!(t.elapsed() < std::time::Duration::from_secs(10), "{:?}", t.elapsed());
        assert!(!lock(&e.inner.warm).running);
        assert_eq!(e.writers_running(), 0);
        let kept = e.db().kv().keys(crate::query::dayparts::NS).unwrap();
        assert!(kept.is_empty(), "day parts kept after the stop began: {kept:?}");
        // let go and asked again: none starts
        crate::query::dayparts::hold(&e, false);
        e.warm(Some(car));
        assert!(!lock(&e.inner.warm).running);
        assert_eq!(e.writers_running(), 0);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(e.db().kv().keys(crate::query::dayparts::NS).unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_warm_pass_keeps_the_day_parts_a_long_period_reads() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = std::sync::Arc::new(v);
        let store = ingest::Store::new(data.join("can"), v.clone());
        let db = db::Db::open(&data, v, db::Options::default()).unwrap();
        let e = Engine::new(db, store, crate::Options::default());
        let car = e
            .db()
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
            .id;
        // three whole days of an import a month ago, a point a minute
        let day0 = (now_ms() / DAY - 30) * DAY;
        let pts: Vec<Sample> = (0..3 * 1440u64)
            .map(|i| Sample { t_ms: day0 + i * 60_000, soc: Some(50.0 + (i % 40) as f64), ..Sample::default() })
            .collect();
        e.db().write_points(car, Source::Teslamate, day0, day0 + 3 * DAY, &pts).unwrap();
        e.start().unwrap();
        assert!(e.db().kv().keys(crate::query::dayparts::NS).unwrap().is_empty());
        e.warm(Some(car));
        for _ in 0..600 {
            if !lock(&e.inner.warm).running {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!lock(&e.inner.warm).running, "the pass never ended");
        let kept = e.db().kv().keys(crate::query::dayparts::NS).unwrap();
        assert!(kept.iter().any(|k| k.starts_with(&format!("car/{car}/series-day/"))), "{kept:?}");
    }
}
