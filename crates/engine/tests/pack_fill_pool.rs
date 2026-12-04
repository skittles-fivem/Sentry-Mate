#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The battery pack's day readings worked out ahead (`pack_logs`) for every car at once, on an engine runtime with
//! only a couple of blocking threads, as a server with few cores has: the fills never hold those threads, so a car's
//! Data health answers, its new logs are decoded and every fill ends. And a read of a stored log that fails while a
//! day's reading is worked out keeps nothing for the day (a reading of "none" would stay until the day's logs change).
//! A stop of the engine ends the fill thread, a day being worked out too, and nothing is kept after it; a panic or an
//! unreadable log fails only its day. The judge's records read on a thread of their own, as a lane reads them, and
//! the engine's answers that read them, answer while every blocking thread of the runtime is held. Made-up cars only
//! (`synth`).

use engine::query::{self, Period, battery, pack_logs};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const CARS: u32 = 3;

struct Kit {
    _dir: tempfile::TempDir,
    can: std::path::PathBuf,
    store: Store,
    judge: Judge,
    engine: Engine,
}

/// An engine of two workers started on `rt` (entered).
fn kit(rt: &tokio::runtime::Handle) -> Kit {
    kit_of(rt, 2)
}

/// An engine of `workers` workers started on `rt` (entered); one worker: a fill works a car's days out on one thread,
/// newest day first.
fn kit_of(rt: &tokio::runtime::Handle, workers: usize) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let can = data.join("can");
    let store = Store::with_limits(can.clone(), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let engine =
        Engine::new(db, store.clone(), Options { workers, new_keys: engine::NewKeys::NewCar, ..Options::default() });
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    {
        let _in = rt.enter();
        engine.start().unwrap();
    }
    Kit { _dir: dir, can, store, judge, engine }
}

async fn upload(k: &Kit, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = k.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete, "{name}");
    k.judge.arrived(name).await.unwrap();
}

/// Car `n`'s first few minutes of logs (a car of its own: its key, its VIN).
fn logs_of(n: u32, count: usize) -> Vec<synth::LogFile> {
    synth::Scenario::new(41).car(n).days(1).battery(66.0).rates(synth::Rates::Light).logs().take(count).collect()
}

const DAY_MS: u64 = 86_400_000;
/// A minute and a half before a UTC midnight: a car's first logs from here fall on two record days.
const BEFORE_MIDNIGHT_MS: u64 = 19_700 * DAY_MS - 90_000;

/// Car `n`'s first logs from [`BEFORE_MIDNIGHT_MS`], on two record days: the logs, and the days (newest first) with
/// the logs of each.
fn two_days_of(n: u32) -> (Vec<synth::LogFile>, Vec<(u32, Vec<synth::LogFile>)>) {
    let mut s =
        synth::Scenario::new(41).car(n).start(BEFORE_MIDNIGHT_MS).days(1).battery(66.0).rates(synth::Rates::Light);
    // (awake from the start, as in Sentry Mode: a log a minute across the midnight)
    s.stays_awake = true;
    let logs: Vec<synth::LogFile> = s.logs().take(8).collect();
    let mut days: std::collections::BTreeMap<u32, Vec<synth::LogFile>> = std::collections::BTreeMap::new();
    for l in &logs {
        days.entry(u32::try_from(l.start_ms / DAY_MS).unwrap()).or_default().push(l.clone());
    }
    assert_eq!(days.len(), 2, "the logs are not on two days");
    (logs, days.into_iter().rev().collect())
}

/// The key of `car`'s record day `d` in the pack's kept readings.
fn day_key(car: u32, d: u32) -> String {
    format!("car/{car}/day/{d}")
}

async fn send(k: &Kit, logs: &[synth::LogFile]) {
    for l in logs {
        upload(k, &l.name, &l.bytes).await;
        upload(k, &l.sidecar_name(), &l.sidecar_bytes()).await;
    }
}

fn decoded(e: &Engine, car: u32) -> usize {
    query::system::logs(e, car, &Period::all(), &query::Paging::first(200))
        .unwrap()
        .body
        .items
        .iter()
        .filter(|l| l.decoded == "decoded")
        .count()
}

/// The pack's kept day readings of `car` (their keys), of both namespaces.
fn kept(e: &Engine, car: u32) -> (Vec<String>, Vec<String>) {
    let of = |ns: &str| {
        let mut v: Vec<String> =
            e.db().kv().keys(ns).unwrap().into_iter().filter(|k| k.starts_with(&format!("car/{car}/day/"))).collect();
        v.sort();
        v
    };
    (of(battery::PACK_NS), of(pack_logs::NS))
}

/// Forgets every pack reading kept, so the next fill decodes every day again.
fn forget_packs(e: &Engine) {
    let kv = e.db().kv();
    for ns in [battery::PACK_NS, pack_logs::NS] {
        for key in kv.keys(ns).unwrap() {
            kv.delete(ns, &key).unwrap();
        }
    }
}

/// Waits until the engine's own round of fills after its start has asked for every car's (its next is many minutes
/// away) and each of them has ended: no fill the test did not ask for runs after.
fn settled(e: &Engine) {
    let until = Instant::now() + Duration::from_secs(60);
    while pack_logs::passes_done(e) == 0 {
        assert!(Instant::now() < until, "the start's round of fills never came");
        std::thread::sleep(Duration::from_millis(10));
    }
    for car in query::all_cars(e).unwrap() {
        assert!(pack_logs::wait(e, car, Duration::from_secs(60)), "car {car}: its fill never ended");
    }
}

/// `f` on a thread of its own, its answer within `wait` (`None` past it: the thread is left to itself).
fn within<T: Send + 'static>(wait: Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(wait).ok()
}

/// Runs `body` with the handle of `rt`; a body that has not ended in `wait` fails the test rather than hang it (the
/// runtime is shut down without waiting for its blocking threads).
fn bounded(rt: tokio::runtime::Runtime, wait: Duration, body: impl FnOnce(tokio::runtime::Handle) + Send + 'static) {
    let (tx, rx) = mpsc::channel::<()>();
    let h = rt.handle().clone();
    let t = std::thread::spawn(move || {
        body(h);
        let _ = tx.send(());
    });
    let r = rx.recv_timeout(wait);
    rt.shutdown_background();
    match r {
        Ok(()) => t.join().unwrap(),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            if let Err(p) = t.join() {
                std::panic::resume_unwind(p);
            }
        }
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("stuck: not done in {wait:?}"),
    }
}

/// Every car's fill started at once on a runtime of two blocking threads: the fills hold none of them (a task there
/// still starts at once), each car's Data health answers within 2 s while they run, a new log of a car is decoded,
/// and every fill ends having worked its days out.
#[test]
fn every_cars_pack_fill_on_a_small_blocking_pool_leaves_health_and_new_logs_answering() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .unwrap();
    bounded(rt, Duration::from_secs(240), |h| {
        let k = kit(&h);
        let e = k.engine.clone();
        let logs: Vec<Vec<synth::LogFile>> = (0..CARS).map(|n| logs_of(n, 4)).collect();
        h.block_on(async {
            for l in &logs {
                send(&k, &l[..3]).await;
            }
            e.idle().await;
        });
        let cars = query::all_cars(&e).unwrap();
        assert_eq!(cars.len(), CARS as usize, "{cars:?}");
        // (fills the start asked for, done: then none of their readings is kept, so every day is decoded again; the
        // start's round of them asked for first, so none of them starts after the readings are forgotten)
        settled(&e);
        forget_packs(&e);
        for &car in &cars {
            assert_eq!(kept(&e, car), (Vec::new(), Vec::new()));
        }
        // (the first car's: its new log comes later)
        let first = e.db().car_for_key(&synth::Scenario::new(41).car(0).vehicle_key()).unwrap().unwrap();
        let before = decoded(&e, first);
        assert!(before > 0, "the first car's logs are decoded");

        for &car in &cars {
            pack_logs::start(&e, car);
        }
        // the engine runtime's blocking threads are free while the fills run
        assert!(e.pool_answers(), "a task waited for the engine's blocking threads");
        for &car in &cars {
            let e2 = e.clone();
            let t = Instant::now();
            let health = within(Duration::from_secs(2), move || query::system::health(&e2, car, &Period::all()));
            assert!(health.is_some_and(|r| r.is_ok()), "car {car}: no Data health within 2 s");
            assert!(t.elapsed() < Duration::from_secs(2));
        }
        // a new log of the first car is decoded meanwhile
        h.block_on(send(&k, &logs[0][3..]));
        let until = Instant::now() + Duration::from_secs(60);
        while decoded(&e, first) <= before {
            assert!(Instant::now() < until, "the new log was never decoded");
            std::thread::sleep(Duration::from_millis(20));
        }
        // and every fill ends, its days worked out and kept
        for &car in &cars {
            assert!(pack_logs::wait(&e, car, Duration::from_secs(60)), "car {car}: its fill never ended");
            let (days, _) = kept(&e, car);
            assert!(!days.is_empty(), "car {car}: no day worked out");
        }
        assert!(e.pool_answers());
    });
}

/// The judge's records of a key read on a thread of its own, as a lane reads them, while every blocking thread of the
/// runtime is held: they answer at once, the same as read through the runtime before; and the engine's own answers
/// that read them and the stored logs (a car's Data health, its logs, their totals: each waited on the runtime for
/// those threads before) answer too, within a few seconds.
#[test]
fn the_judges_records_read_on_a_lane_like_thread_answer_while_the_runtimes_blocking_threads_are_held() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .unwrap();
    bounded(rt, Duration::from_secs(120), |h| {
        let k = kit(&h);
        let e = k.engine.clone();
        let logs = logs_of(5, 3);
        h.block_on(async {
            send(&k, &logs).await;
            e.idle().await;
        });
        settled(&e);
        let key = synth::Scenario::new(41).car(5).vehicle_key();
        let name = logs[0].name.clone();
        let (record, since) =
            h.block_on(async { (k.judge.record(&key, &name).await, k.judge.judged_since(&key, 0).await) });
        let (record, since) = (format!("{record:?}"), format!("{since:?}"));
        assert!(record.starts_with("Some("), "{record}");
        assert!(since.contains(&name), "{since}");

        // every blocking thread of the runtime held
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let go_rx = Arc::new(std::sync::Mutex::new(go_rx));
        let (held_tx, held_rx) = mpsc::channel::<()>();
        for _ in 0..2 {
            let (go_rx, held_tx) = (go_rx.clone(), held_tx.clone());
            drop(h.spawn_blocking(move || {
                let _ = held_tx.send(());
                let _ = go_rx.lock().unwrap().recv_timeout(Duration::from_secs(60));
            }));
        }
        for _ in 0..2 {
            held_rx.recv_timeout(Duration::from_secs(10)).expect("a blocking thread never started");
        }

        // (another judge of the same CAN folder: they share what they keep of its keys)
        let judge = Judge::new(k.store.clone());
        let (key2, name2) = (key.clone(), name.clone());
        let here = within(Duration::from_secs(5), move || {
            (
                format!("{:?}", judge.record_here(&key2, &name2)),
                format!("{:?}", judge.judged_since_here(&key2, 0)),
                format!("{:?}", judge.judged_since_within_here(&key2, 0, Duration::from_secs(1))),
            )
        });
        // the engine's answers that read the judge's records and the stored logs, through the engine
        let car = e.db().car_for_key(&key).unwrap().unwrap();
        let e2 = e.clone();
        let answers = within(Duration::from_secs(5), move || {
            let health = query::system::health(&e2, car, &Period::all()).map(|_| ());
            let logs = query::system::logs(&e2, car, &Period::all(), &query::Paging::first(200))
                .map(|l| l.body.items.iter().filter(|l| l.decoded == "decoded").count());
            let totals =
                query::system::log_totals(&e2, car, &Period::all(), &query::system::LogFilter::default()).map(|_| ());
            (format!("{health:?}"), logs.map_err(|x| format!("{x:?}")), format!("{totals:?}"))
        });
        let _ = go_tx.send(());
        let _ = go_tx.send(());
        let (health, logs, totals) =
            answers.expect("the engine's answers waited for the runtime's blocking threads, every one held");
        assert_eq!(health, "Ok(())");
        assert_eq!(logs, Ok(3));
        assert_eq!(totals, "Ok(())");
        let (r, s, sw) = here.expect("the judge's records did not answer on a thread of their own");
        assert_eq!(r, record);
        assert_eq!(s, since);
        assert_eq!(sw, format!("Some({since})"));
    });
}

/// The pack's readings, of both namespaces, every car's, as kept (keys and values).
fn all_kept(e: &Engine) -> Vec<(String, String, Vec<u8>)> {
    let kv = e.db().kv();
    let mut out = Vec::new();
    for ns in [battery::PACK_NS, pack_logs::NS] {
        for key in kv.keys(ns).unwrap() {
            let v = kv.get(ns, &key).unwrap().unwrap_or_default();
            out.push((ns.to_string(), key, v));
        }
    }
    out.sort();
    out
}

/// Every car's fill asked for, the engine stopped while they wait: the fill thread ends within the stop, lets every
/// car go, and nothing writes a pack reading after the stop returned (the data folder may change then: an import
/// switched to, a move, a restart), nor does a fill asked for after it start. (This engine's own threads are counted,
/// not the process's: the tests of a file may share one process.)
#[test]
fn a_stop_ends_the_pack_fill_and_nothing_is_kept_after_it() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    bounded(rt, Duration::from_secs(240), |h| {
        let k = kit(&h);
        let e = k.engine.clone();
        let n = 6;
        h.block_on(async {
            for c in 0..n {
                send(&k, &logs_of(c, 3)).await;
            }
            e.idle().await;
        });
        let cars = query::all_cars(&e).unwrap();
        assert_eq!(cars.len(), n as usize, "{cars:?}");
        // the fill thread held before its next car, every car waiting; then nothing kept
        pack_logs::hold(&e, true);
        for &car in &cars {
            pack_logs::start(&e, car);
        }
        let until = Instant::now() + Duration::from_secs(60);
        while pack_logs::filling(&e) != (true, true) {
            assert!(Instant::now() < until, "the fill thread was never held");
            std::thread::sleep(Duration::from_millis(10));
        }
        forget_packs(&e);
        assert!(all_kept(&e).is_empty());

        assert!(e.stop_writers(Duration::from_secs(10)), "the fill thread did not end within the stop");
        assert!(!pack_logs::filling(&e).0);
        assert_eq!(e.writers_running(), 0, "the engine's fill thread still runs");
        for &car in &cars {
            assert!(pack_logs::wait(&e, car, Duration::ZERO), "car {car}: still waiting after the stop");
        }
        // let go, and asked for again: nothing starts, nothing is kept
        pack_logs::hold(&e, false);
        for &car in &cars {
            pack_logs::start(&e, car);
        }
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(pack_logs::filling(&e), (false, false));
        assert_eq!(e.writers_running(), 0);
        assert!(all_kept(&e).is_empty(), "a pack reading was kept after the stop");
    });
}

/// A stop while a day's pack reading is being worked out (its log decoded): the decoding stops, nothing is kept for
/// the day, no further day is begun, and the fill thread ends within the stop.
#[test]
fn a_stop_while_a_days_pack_reading_is_worked_out_ends_it_and_keeps_nothing() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    bounded(rt, Duration::from_secs(240), |h| {
        // (one worker: the car's days on one thread, one after the other)
        let k = kit_of(&h, 1);
        let e = k.engine.clone();
        let (logs, days) = two_days_of(8);
        h.block_on(async {
            send(&k, &logs).await;
            e.idle().await;
        });
        let car = e.db().car_for_key(&synth::Scenario::new(41).car(8).vehicle_key()).unwrap().unwrap();
        settled(&e);
        pack_logs::start(&e, car);
        assert!(pack_logs::wait(&e, car, Duration::from_secs(60)));
        let want: Vec<String> = days.iter().rev().map(|(d, _)| day_key(car, *d)).collect();
        assert_eq!(kept(&e, car).0, want, "a reading of each of the two days");
        forget_packs(&e);

        // the first day's working out begun and held there, then the stop
        pack_logs::hold_day(&e, true);
        let begun = pack_logs::days_begun(&e);
        pack_logs::start(&e, car);
        let until = Instant::now() + Duration::from_secs(60);
        while pack_logs::days_begun(&e) == begun {
            assert!(Instant::now() < until, "no day's working out began");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(e.stop_writers(Duration::from_secs(20)), "the fill thread did not end within the stop");
        assert_eq!(e.writers_running(), 0);
        assert!(pack_logs::wait(&e, car, Duration::ZERO));
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(pack_logs::days_begun(&e), begun + 1, "a day's working out began after the stop");
        assert!(all_kept(&e).is_empty(), "a pack reading was kept for the day being worked out at the stop");
    });
}

/// A panic while a day's pack reading is worked out (a malformed log, say) is that day's failure alone: the car's
/// other day is kept, the other cars' fills run and end, and once the failure is gone the day is kept too.
#[test]
fn a_panic_working_out_a_days_pack_reading_fails_that_day_alone_and_the_fill_goes_on() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    bounded(rt, Duration::from_secs(240), |h| {
        // (one worker: the car's days on one thread, the newest first)
        let k = kit_of(&h, 1);
        let e = k.engine.clone();
        let fleet: Vec<_> = (10..13).map(two_days_of).collect();
        h.block_on(async {
            for (logs, _) in &fleet {
                send(&k, logs).await;
            }
            e.idle().await;
        });
        let cars: Vec<u32> = (10..13)
            .map(|n| e.db().car_for_key(&synth::Scenario::new(41).car(n).vehicle_key()).unwrap().unwrap())
            .collect();
        let want = |i: usize| -> Vec<String> { fleet[i].1.iter().rev().map(|(d, _)| day_key(cars[i], *d)).collect() };
        settled(&e);
        forget_packs(&e);

        // the first car's newest day panics; that car's fill asked for first
        let (first, newest) = (cars[0], fleet[0].1[0].0);
        pack_logs::panic_at(&e, Some((first, newest)));
        for &car in &cars {
            pack_logs::start(&e, car);
        }
        for &car in &cars {
            assert!(pack_logs::wait(&e, car, Duration::from_secs(60)), "car {car}: its fill never ended");
        }
        assert_eq!(kept(&e, first).0, vec![day_key(first, fleet[0].1[1].0)], "the car's other day was not kept");
        for (i, &car) in cars.iter().enumerate().skip(1) {
            assert_eq!(kept(&e, car).0, want(i), "car {car}: its days were not kept");
        }
        // the failure gone: the next fill keeps the day
        pack_logs::panic_at(&e, None);
        pack_logs::start(&e, first);
        assert!(pack_logs::wait(&e, first, Duration::from_secs(60)));
        assert_eq!(kept(&e, first).0, want(0));
    });
}

/// A stored log that cannot be read (an I/O error, not a log gone or damaged) while a day's pack reading is worked
/// out: nothing is kept for that day, neither the day's reading nor the log's, the fill goes on with the car's other
/// day and keeps it, and a battery answer leaves the day out rather than fail; once it reads again, the next fill
/// keeps it.
#[test]
fn a_failed_read_while_a_days_pack_reading_is_worked_out_keeps_nothing_for_the_day() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    bounded(rt, Duration::from_secs(120), |h| {
        // (one worker: the car's days on one thread, the newest, unreadable, first)
        let k = kit_of(&h, 1);
        let e = k.engine.clone();
        let (logs, days) = two_days_of(7);
        h.block_on(async {
            send(&k, &logs).await;
            e.idle().await;
        });
        let key = synth::Scenario::new(41).car(7).vehicle_key();
        let car = e.db().car_for_key(&key).unwrap().unwrap();
        assert!(decoded(&e, car) > 0);
        settled(&e);
        pack_logs::start(&e, car);
        assert!(pack_logs::wait(&e, car, Duration::from_secs(60)));
        let all: Vec<String> = days.iter().rev().map(|(d, _)| day_key(car, *d)).collect();
        assert_eq!(kept(&e, car).0, all, "a reading of each of the two days");
        // (the car's build readings, which the answer reads from the same logs, kept meanwhile: only the pack's
        // readings are worked out again below)
        query::battery::battery(&e, car).unwrap();

        // every log of the newest day unreadable: a folder where its file was (reading it fails, it is not gone)
        forget_packs(&e);
        let (newest, broken) = (&days[0].0, &days[0].1);
        let older = day_key(car, days[1].0);
        let file = |n: &str| k.can.join(&key).join(n);
        for l in broken {
            std::fs::rename(file(&l.name), file(&format!("{}.aside", l.name))).unwrap();
            std::fs::create_dir(file(&l.name)).unwrap();
        }
        pack_logs::start(&e, car);
        assert!(pack_logs::wait(&e, car, Duration::from_secs(60)));
        let (packs, of_logs) = kept(&e, car);
        assert_eq!(packs, vec![older.clone()], "the other day kept, nothing for the day whose log did not read");
        assert!(!of_logs.contains(&day_key(car, *newest)), "a log's reading kept for the day that did not read");
        // an answer that needs the day answers without it (no reading of the day in this answer), never failing every
        // answer of the car while the log does not read, and keeps nothing for the day either
        let b = within(Duration::from_secs(30), {
            let e = e.clone();
            move || query::battery::battery(&e, car).map(|_| ())
        });
        assert!(b.as_ref().is_some_and(Result::is_ok), "the battery answer failed: {b:?}");
        assert_eq!(kept(&e, car).0, vec![older]);

        // the logs read again: the next fill keeps the day as before
        for l in broken {
            std::fs::remove_dir(file(&l.name)).unwrap();
            std::fs::rename(file(&format!("{}.aside", l.name)), file(&l.name)).unwrap();
        }
        pack_logs::start(&e, car);
        assert!(pack_logs::wait(&e, car, Duration::from_secs(60)));
        assert_eq!(kept(&e, car).0, all);
    });
}
