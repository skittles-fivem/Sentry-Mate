//! Works out in the background what the pages' long periods read (each day's kept parts: [`crate::query::dayparts`]),
//! so a page's first call on a long history finds them done instead of making them: after the engine started (once
//! the logs waiting are decoded) for every car, most recently active first, and after an import for the cars it
//! brought rows to. It runs the answers themselves (a year of the series, the battery level, the projected range, the
//! temperatures, the statistics by month, the drives' statistics), so what it keeps is exactly what a request would
//! keep; their per-day work goes a few days at a time, after any page's ([`crate::query::workers`]).
//!
//! The statistics come first: the first opening of that page after a restart waits the longest. After a start they
//! are worked out for the cars most recently active before the logs waiting are decoded, without decoding a log for
//! them ([`statistics_first`]).
//!
//! After an update, the parts an earlier version kept that have to be made again are made again here, once
//! ([`make_again`]): a page is given those until then.
//!
//! One pass at a time; a car asked for meanwhile waits for the next pass. A failure only means a page makes the part
//! itself.

use crate::query::pack_logs::{light, panic_words};
use crate::query::{Period, QResult, battery, charges, dayparts, drives, reports, series};
use crate::{Engine, lock, now_ms};
use model::CarId;
use std::collections::BTreeSet;

const DAY: u64 = 86_400_000;
/// Cars whose statistics are worked out before the logs waiting are decoded.
const FIRST_CARS: usize = 4;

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
                tracing::error!("long periods: {}", panic_words(p.as_ref()));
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
        // (all but a few cars' statistics, once a pass over every car is asked for)
        let mut begun = false;
        loop {
            if !begun && lock(&e.inner.warm).every_car {
                begun = true;
                statistics_first(e);
            }
            if e.queued() == 0 {
                break;
            }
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
            alone(car, "long periods", || warm_car(e, car));
        }
    }
}

/// Runs `work`, a car's part of a pass, behind any page's work. A car whose working out panics is that car's failure
/// alone: the pass goes on with the other cars, and later passes still run.
fn alone(car: CarId, what: &str, work: impl FnOnce() -> QResult<()>) {
    let t = std::time::Instant::now();
    let done = std::panic::AssertUnwindSafe(|| crate::query::workers::in_background(work));
    match std::panic::catch_unwind(done) {
        Ok(Ok(())) => tracing::debug!("car {car}: {what} worked out in {:?}", t.elapsed()),
        Ok(Err(err)) => tracing::debug!("car {car}: {what} not worked out ahead: {err}"),
        Err(p) => tracing::error!("car {car}: {what} not worked out ahead: {}", panic_words(p.as_ref())),
    }
}

/// Fails as a test asked ([`Warm::panic_car`]).
#[cfg(test)]
fn made_up_failure(e: &Engine, car: CarId) {
    let asked = lock(&e.inner.warm).panic_car == Some(car);
    assert!(!asked, "a made-up failure working out car {car}'s long periods");
}

/// The statistics of the cars most recently active, while the logs waiting are still being decoded. No log is decoded
/// for them (it would take the cores from the very decoding the pass waits for): an answer that needs one ends there,
/// what it worked out before that stays kept, and the pass over every car makes the rest.
fn statistics_first(e: &Engine) {
    let q = db::FleetQuery { search: None, limit: FIRST_CARS, after: None };
    let Ok(page) = e.db().fleet(&q) else { return };
    for car in page.cars.iter().map(|c| c.car.id) {
        if e.is_stopping() {
            return;
        }
        alone(car, "statistics", || {
            #[cfg(test)]
            made_up_failure(e, car);
            let (totals, _) = light(|| reports::totals(e, car, None).map(drop));
            if e.is_stopping() {
                return totals;
            }
            // (the totals ending early leave the rows to do their part)
            let (rows, _) = light(|| statistics(e, car));
            totals.and(rows)
        });
    }
}

/// The Statistics page's answer: a year of months (with the charges' import-filled values, kept per charge, and the
/// parked spells' reads it needs).
fn statistics(e: &Engine, car: CarId) -> QResult<()> {
    reports::car_statistics(e, car, "month", &Period::default(), &crate::query::Paging::first(12)).map(drop)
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

/// Makes the parts an earlier version kept again where they have to be, however old their days ([`warm_car`]'s answers
/// go back a year): once a car, noted when all are done; cut off or failed, the next pass goes on with those left.
fn make_again(e: &Engine, car: CarId) -> QResult<()> {
    if dayparts::made_again(e, car) {
        return Ok(());
    }
    // (both, whichever fails)
    let (hours, fills) = (series::make_hours_again(e, car), charges::make_fills_again(e, car));
    let (hours, fills) = (hours?, fills?);
    if hours || fills {
        dayparts::note_made_again(e, car);
    }
    Ok(())
}

/// The answers whose day parts the pages read most: over the last year (and the series over the whole history).
fn warm_car(e: &Engine, car: CarId) -> QResult<()> {
    #[cfg(test)]
    made_up_failure(e, car);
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
    // (first; should it fail, the others are still worked out)
    let rows = if go() { statistics(e, car) } else { Ok(()) };
    let bands = if go() { drives::drive_stats(e, car, &year, None, now).map(drop) } else { Ok(()) };
    let again = if go() { make_again(e, car) } else { Ok(()) };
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
    rows.and(bands).and(again)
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

    /// What the statistics keep of `car`'s days for its rated consumption, and the days whose pack reading was worked
    /// out (from their logs).
    fn statistics_kept(e: &Engine, car: CarId) -> (usize, usize) {
        let keys = e.db().kv().keys(battery::PACK_NS).unwrap();
        let of = |what: &str| keys.iter().filter(|k| k.starts_with(&format!("car/{car}/{what}/"))).count();
        (of("factor"), of("day"))
    }

    /// An import's state over the days of [`engine_with_days`], so the statistics have a period to show.
    fn with_a_state(e: &Engine, car: CarId, days: u64) {
        let day0 = (now_ms() / DAY - 30) * DAY;
        let span = model::StateSpan {
            car,
            state: model::State::Asleep,
            start_ms: day0,
            end_ms: day0 + days * DAY,
            buses: Vec::new(),
            source: Source::Teslamate,
            inputs: Default::default(),
        };
        e.db().upsert(car, &[db::StateRow { id: 1, span }]).unwrap();
    }

    /// A decoded log in `car`'s records, whose pack reading nobody worked out.
    fn with_a_log(e: &Engine, car: CarId) {
        let at = (now_ms() / DAY - 29) * DAY + DAY / 2;
        let facts = timeline::LogFacts::new(at, at + 60_000, timeline::Closed::Quiet);
        let entry = crate::records::LogEntry {
            key: "made-up".into(),
            outcome: crate::records::Outcome::Decoded { facts, samples_from_ms: None, samples_to_ms: None, samples: 0 },
            profile: "tesla-3y".into(),
            rules: 0,
            usable: true,
            status: "verified".into(),
            reason: None,
            done_ms: 1,
            internal_gps: None,
        };
        let stamp = chrono::DateTime::from_timestamp_millis(at as i64).unwrap().format("%Y%m%dT%H%M%SZ");
        let logs = [(format!("made-up_{stamp}_1.log.xz"), entry)].into_iter().collect();
        let day = crate::records::day_of(at);
        crate::records::put_day(e.db(), car, day, &crate::records::DayRec { logs, cuts: Vec::new() }).unwrap();
        let mut meta = crate::records::meta(e.db(), car).unwrap();
        meta.days.insert(day);
        crate::records::put_meta(e.db(), car, &meta).unwrap();
    }

    /// With a log still waiting, a pass over every car works the statistics out (and no long period yet), and ends
    /// once the engine is stopping.
    #[test]
    fn the_statistics_are_worked_out_before_the_logs_waiting_are_decoded() {
        let (_dir, e, cars) = engine_with_days(1, 3, 30);
        with_a_state(&e, cars[0], 3);
        // never started: its queue never drains
        let rt = Rt(Some(tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap()));
        *lock(&e.inner.handle) = Some(rt.0.as_ref().unwrap().handle().clone());
        e.inner.outstanding_add();
        e.warm(None);
        let t = Instant::now();
        while statistics_kept(&e, cars[0]).0 < 3 {
            assert!(t.elapsed() < Duration::from_secs(30), "the statistics waited for the queue");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(e.warm_asked(), "the pass over every car is still to come");
        assert_eq!(series_kept(&e, cars[0]), 0, "the long periods wait for the queue");
        let t = Instant::now();
        e.stopping();
        while lock(&e.inner.warm).running {
            assert!(t.elapsed() < Duration::from_secs(20), "the pass did not end once the engine was stopping");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The statistics worked out before the logs waiting decode none: a car whose answer needs one is left to the pass
    /// over every car, the others are worked out.
    #[test]
    fn the_first_statistics_decode_no_log() {
        let (_dir, e, cars) = engine_with_days(2, 3, 30);
        for &car in &cars {
            with_a_state(&e, car, 3);
        }
        with_a_log(&e, cars[1]);
        statistics_first(&e);
        assert_eq!(statistics_kept(&e, cars[0]), (3, 0));
        assert_eq!(statistics_kept(&e, cars[1]), (0, 0), "a log was looked at");
        // (as the pass over every car does, once the logs waiting are decoded)
        statistics(&e, cars[1]).unwrap();
        assert_eq!(statistics_kept(&e, cars[1]), (3, 1), "the later pass reads it");
    }

    /// A panic while a car's first statistics are worked out is that car's alone.
    #[test]
    fn a_panic_in_a_cars_first_statistics_leaves_the_others() {
        let (_dir, e, cars) = engine_with_days(2, 3, 30);
        for &car in &cars {
            with_a_state(&e, car, 3);
        }
        lock(&e.inner.warm).panic_car = Some(cars[0]);
        statistics_first(&e);
        assert_eq!(statistics_kept(&e, cars[0]).0, 0);
        assert_eq!(statistics_kept(&e, cars[1]).0, 3);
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

    /// A pass keeps the drives' speed bands of the finished days, and a later one makes none of them again.
    #[test]
    fn a_pass_keeps_the_speed_bands_of_finished_days() {
        let (_dir, e, cars) = engine_with_days(1, 8, 30);
        let car = cars[0];
        let day0 = (now_ms() / DAY - 30) * DAY;
        // (the import's samples end on its eighth day: the first day is finished, the last is not)
        let drives: Vec<model::Drive> = [day0 + DAY / 2, day0 + 7 * DAY + DAY / 2]
            .iter()
            .map(|&start_ms| {
                serde_json::from_value(serde_json::json!({
                    "id": timeline::drive_id(car, start_ms),
                    "car": car,
                    "start_ms": start_ms,
                    "end_ms": start_ms + 1_800_000,
                    "source": "teslamate",
                    "rules_version": 0,
                }))
                .unwrap()
            })
            .collect();
        e.db().upsert(car, &drives).unwrap();
        let _ = warm_car(&e, car);
        let kept: Vec<String> = e.db().kv().keys(dayparts::NS).unwrap();
        let kept: Vec<&String> = kept.iter().filter(|k| k.contains("/drive-bands-day/")).collect();
        assert_eq!(kept, [&format!("car/{car}/drive-bands-day/{day0}")]);
        // (as after a restart)
        e.forget_stamped();
        let year = Period::new(Some(day0 - DAY), Some(now_ms()));
        let made = dayparts::made(&e);
        drives::drive_stats(&e, car, &year, None, now_ms()).unwrap();
        assert_eq!(dayparts::made(&e), made);
    }

    /// A pass over a car with parts kept makes those of an earlier version again, and notes it.
    #[test]
    fn a_pass_notes_that_the_parts_of_an_earlier_version_were_made_again() {
        let (_dir, e, cars) = engine_with_days(1, 3, 30);
        let _ = warm_car(&e, cars[0]);
        assert!(!dayparts::made_again(&e, cars[0]), "none was kept before it");
        assert!(series_kept(&e, cars[0]) > 0);
        let _ = warm_car(&e, cars[0]);
        assert!(dayparts::made_again(&e, cars[0]));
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
