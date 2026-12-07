#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A new log shows within seconds whatever runs on its car (made-up data only): its Now at once, and its history (the
//! log recorded, the timeline over its minute never "no log") while a full rebuild is queued, copies, decodes, works
//! out its days or switches, while a build of stored API data, a re-dating, a positions rebuild or a rebuild job holds
//! the car between its pieces, while a key with a long history is taken from the car, while a CAN import's backlog
//! drains, and while another car's lock is held. Across a full rebuild's switch each log is in the new history once,
//! and the switch has the car between the lane's holds of a backlog and never waits for a key the judge holds.

use dbc::{Mux, Profile, Signal};
use engine::full::{FullStatus, Phase, SwitchStep, SwitchTest, When};
use engine::query::{self, Paging, Period};
use engine::{Engine, NewKeys, Options};
use ingest::{Judge, Store};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const KEY: &str = "feedc0ffee42";
const KEY_B: &str = "beadfacade77";
const T0_MS: u64 = 1_767_225_600_000;
const VIN: &[u8; 17] = b"XP7YGCEK0RB000042";
const VIN_B: &[u8; 17] = b"XP7YGCEK0RB000077";
const LAT: f64 = 10.0;
const LON: f64 = -30.0;
/// The logs every test starts with (one a minute from [`T0_MS`]).
const N: u64 = 20;
/// How soon a new log's Now must show, and its history.
const NOW_WITHIN: Duration = Duration::from_secs(2);
const HISTORY_WITHIN: Duration = Duration::from_secs(8);
/// How soon a new log's Now must be stored, sent and read while the test holds the car's store (and its lock) until it
/// has: a Now that waited for a hold would never come, so this only says how long "never" is, with room for a machine
/// loaded by other tests' builds (unloaded, a Now comes in tens of ms; the soak's stall waited half a minute).
const HELD_WITHIN: Duration = Duration::from_secs(5);

fn signal(series: &str) -> &'static Signal {
    Profile::Tesla3Y
        .dbc()
        .messages
        .values()
        .flat_map(|m| m.signals.iter())
        .find(|s| s.series == series || s.name == series)
        .unwrap()
}

fn put(bytes: &mut [u8], sig: &Signal, value: f64) {
    let mut raw = ((value - sig.offset) / sig.factor).round() as i64;
    if raw < 0 {
        raw += 1i64 << sig.length;
    }
    let mut set = |bit: u32, on: bool| {
        if on {
            bytes[(bit >> 3) as usize] |= 1 << (bit & 7);
        }
    };
    if sig.little {
        for i in 0..sig.length {
            set(sig.start + i, (raw >> i) & 1 == 1);
        }
    } else {
        let mut bit = sig.start;
        for i in (0..sig.length).rev() {
            set(bit, (raw >> i) & 1 == 1);
            bit = if bit & 7 == 0 { bit + 15 } else { bit - 1 };
        }
    }
}

fn frame(t_ms: u64, values: &[(&str, f64)]) -> String {
    let first = signal(values[0].0);
    let msg = &Profile::Tesla3Y.dbc().messages[&first.message_id];
    let mut bytes = vec![0u8; msg.size as usize];
    for &(series, v) in values {
        let sig = signal(series);
        if let (Mux::Value(m), Some(i)) = (sig.mux, msg.mux) {
            put(&mut bytes, &msg.signals[i], m as f64);
        }
        put(&mut bytes, sig, v);
    }
    let iface = match msg.bus.as_str() {
        "VehicleBus" => "can0",
        "ChassisBus" => "can1",
        other => panic!("{other}"),
    };
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("({}.{:06}) {iface} {:03X}#{hex}\n", t_ms / 1000, (t_ms % 1000) * 1000, msg.id)
}

#[derive(Clone, Copy, PartialEq)]
enum Minute {
    Drive,
    Parked,
    Charging,
}

/// The log of minute `i` (from [`T0_MS`]) of the logger `key` in the car `vin`: its name, packed log and sidecar.
fn minute_of(key: &str, vin: &[u8; 17], i: u64, what: Minute) -> (String, Vec<u8>, Vec<u8>) {
    minute_at(key, vin, T0_MS + i * 60_000, i, what)
}

/// [`minute_of`] begun at `start` (ms) rather than minute `i` from [`T0_MS`] (`i` still numbers it and moves its
/// odometer).
fn minute_at(key: &str, vin: &[u8; 17], start: u64, i: u64, what: Minute) -> (String, Vec<u8>, Vec<u8>) {
    let mut log = String::from("# canbridge v1 app=test\n");
    if i == 0 || what == Minute::Drive {
        let mut pages = [[0u8; 8]; 3];
        pages[0][0] = 0x10;
        pages[0][5..8].copy_from_slice(&vin[0..3]);
        pages[1][0] = 0x11;
        pages[1][1..8].copy_from_slice(&vin[3..10]);
        pages[2][0] = 0x12;
        pages[2][1..8].copy_from_slice(&vin[10..17]);
        for (k, p) in pages.iter().enumerate() {
            let hex: String = p.iter().map(|b| format!("{b:02X}")).collect();
            writeln!(log, "({}.{:06}) can0 405#{hex}", start / 1000, 5000 + k * 1000).unwrap();
        }
    }
    log += &frame(start + 8, &[("GTW_drivetrainType", 1.0), ("GTW_rightHandDrive", 0.0)]);
    log += &frame(
        start + 9,
        &[("GTW_chassisType", 3.0), ("GTW_performancePackage", 0.0), ("GTW_packEnergy", 4.0), ("GTW_wheelType", 1.0)],
    );
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        let moving = what == Minute::Drive && k < 500;
        log += &frame(t, &[("DI_gear", if moving { 4.0 } else { 1.0 })]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", if moving { 36.0 } else { 0.0 })]);
        let amps = match what {
            Minute::Drive if moving => 25.0,
            Minute::Charging => -25.0,
            _ => 0.5,
        };
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", amps)]);
        let charging = what == Minute::Charging;
        log += &frame(t + 3, &[("BMS_uiChargeStatus", if charging { 3.0 } else { 0.0 })]);
        if k % 10 == 0 {
            log += &frame(t + 4, &[("UI_odometer", 12_345.0 + i as f64 * 0.5)]);
            log += &frame(t + 5, &[("SOCUI292", 70.0)]);
            log += &frame(t + 5, &[("UI_Range", 200.0)]);
            log += &frame(t + 6, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", LON), ("GPSAccuracy04F", 5.0)]);
        }
    }
    let at = chrono::DateTime::from_timestamp_millis(start as i64).unwrap();
    let name = format!("{key}_{}Z_{}.log.xz", at.format("%Y%m%dT%H%M%S"), i + 1);
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut log.as_bytes(), &mut xz).unwrap();
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + 60_000,
        "closed_because": "rotate",
    });
    (name, xz, serde_json::to_vec(&side).unwrap())
}

fn minute(i: u64, what: Minute) -> (String, Vec<u8>, Vec<u8>) {
    minute_of(KEY, VIN, i, what)
}

/// What minute `i` of the starting logs is.
fn what_of(i: u64) -> Minute {
    match i {
        0 | 1 => Minute::Drive,
        4 | 5 => Minute::Charging,
        _ => Minute::Parked,
    }
}

struct Kit {
    _dir: tempfile::TempDir,
    store: Store,
    judge: Judge,
    engine: Engine,
    db: db::Db,
}

fn kit_with(opts: Options) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let engine = Engine::new(db.clone(), store.clone(), opts);
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    Kit { _dir: dir, store, judge, engine, db }
}

fn kit() -> Kit {
    kit_with(Options { workers: 2, ..Options::default() })
}

async fn upload_with(k: &Kit, judge: &Judge, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = k.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete);
    judge.arrived(name).await.unwrap();
}

/// Uploads a log and its sidecar as a CAN Bridge does; its name.
async fn send(k: &Kit, log: (String, Vec<u8>, Vec<u8>)) -> String {
    let (name, bytes, side) = log;
    upload_with(k, &k.judge, &name, &bytes).await;
    upload_with(k, &k.judge, &format!("{name}.json"), &side).await;
    name
}

/// The starting logs, worked on.
async fn send_all(k: &Kit) {
    for i in 0..N {
        send(k, minute(i, what_of(i))).await;
    }
    k.engine.idle().await;
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap()
}

fn the_car(k: &Kit) -> u32 {
    k.db.car_for_key(KEY).unwrap().expect("a car for the key")
}

/// The names of the logs the car's history in use has decoded.
fn decoded_names(e: &Engine, car: u32) -> Vec<String> {
    tokio::task::block_in_place(|| {
        query::system::logs(e, car, &Period::all(), &Paging::first(500))
            .unwrap()
            .body
            .items
            .into_iter()
            .filter(|l| l.decoded == "decoded")
            .map(|l| l.name)
            .collect()
    })
}

fn decoded(e: &Engine, car: u32) -> usize {
    decoded_names(e, car).len()
}

/// The car's Now's time.
fn now_at(k: &Kit, car: u32) -> Option<u64> {
    k.db.entry(car).unwrap().and_then(|x| x.summary.now).map(|n| n.at_ms)
}

/// The timeline row over the middle of minute `i`: its kind and its gap's word.
fn row_over(e: &Engine, car: u32, i: u64) -> Option<(&'static str, Option<&'static str>)> {
    row_at(e, car, T0_MS + i * 60_000 + 30_000)
}

/// The timeline row over the time `t` (ms): its kind and its gap's word.
fn row_at(e: &Engine, car: u32, t: u64) -> Option<(&'static str, Option<&'static str>)> {
    let rows = tokio::task::block_in_place(|| {
        query::timeline::timeline(e, car, &Default::default(), &Paging::first(500)).unwrap().body.items
    });
    rows.iter().find(|r| r.start_ms <= t && r.end_ms.is_none_or(|x| x > t)).map(|r| (r.kind, r.gap_reason))
}

/// Whether minute `i` shows in the history in use: its log decoded, and the timeline over it not "no log".
fn shows(e: &Engine, car: u32, name: &str, i: u64) -> bool {
    decoded_names(e, car).iter().any(|n| n == name) && row_over(e, car, i).is_some_and(|(_, why)| why != Some("no_log"))
}

/// Sends minute `i` and asserts its Now within [`NOW_WITHIN`] and its history within [`HISTORY_WITHIN`], `still()`
/// true all along (the phase the test holds the car in has not ended); how long the history took.
async fn sends_and_shows(k: &Kit, car: u32, i: u64, still: &dyn Fn() -> bool) -> Duration {
    sends_and_shows_within(k, car, i, still, NOW_WITHIN).await
}

/// [`sends_and_shows`], its Now asserted within `now_within` rather than [`NOW_WITHIN`] (a test whose pieces hold the
/// car a while each: the Now may wait for the one under way, never for all of them).
async fn sends_and_shows_within(k: &Kit, car: u32, i: u64, still: &dyn Fn() -> bool, now_within: Duration) -> Duration {
    let began = Instant::now();
    let name = send(k, minute(i, Minute::Parked)).await;
    let start = T0_MS + i * 60_000;
    let mut now_ok = false;
    loop {
        let took = began.elapsed();
        if !now_ok && now_at(k, car).is_some_and(|t| t >= start) {
            now_ok = true;
            assert!(took <= now_within, "the Now took {took:?} (within {now_within:?})");
        }
        if now_ok && shows(&k.engine, car, &name, i) {
            assert!(still(), "the phase held ended before the log showed");
            return took;
        }
        if took > HISTORY_WITHIN {
            // (which half is missing: the log's work, or a timeline row over its minute)
            let logged = decoded_names(&k.engine, car).contains(&name);
            let row = row_over(&k.engine, car, i);
            panic!(
                "minute {i} not in the history after {took:?} (Now shown: {now_ok}, decoded: {logged}, row: {row:?}, \
                 car held by: {:?})",
                k.engine.car_holder_for_tests(car)
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn full_done(e: &Engine) -> engine::full::FullRecord {
    for _ in 0..12_000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if !r.running() {
            e.idle().await;
            return r;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the full rebuild did not end");
}

/// Waits until no work is queued or under way but the full rebuild's worker, which the test holds at a phase or in a
/// hook: [`Engine::idle`] counts that worker as work under way too, so it would wait for the hold, which the test lets
/// go only after it, and never end.
async fn idle_but_held_worker(e: &Engine) {
    while e.queued() > u64::from(e.full_rebuild_worker()) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Waits until the run is at `phase` (and `step`, when given).
fn at_phase(e: &Engine, phase: Phase, step: Option<SwitchStep>) {
    for _ in 0..60_000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if r.running() && r.phase == phase && step.is_none_or(|s| r.switch_step == Some(s)) {
            return;
        }
        assert!(r.running(), "ended before {phase:?}: {r:#?}");
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("never at {phase:?} {step:?}");
}

fn at(e: &Engine, phase: Phase) -> bool {
    e.full_rebuild_status().unwrap().is_some_and(|r| r.running() && r.phase == phase)
}

/// The car's lock held by a thread of its own, as a job's step holds it, until [`CarHeld::release`] (or its drop): a
/// hold the test ends itself, never one of a set time that runs out while the test still sends its logs, however slow
/// the machine.
struct CarHeld {
    go: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CarHeld {
    /// Lets the car go, and waits until it is.
    fn release(mut self) {
        self.go.take();
        if let Some(t) = self.thread.take() {
            tokio::task::block_in_place(|| t.join().unwrap());
        }
    }
}

impl Drop for CarHeld {
    fn drop(&mut self) {
        // (the car let go; the thread ends by itself)
        self.go.take();
    }
}

/// Holds the car's lock until the hold returned is let go; returns once the lock is held.
fn hold_car(e: &Engine, car: u32) -> CarHeld {
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (held, is_held) = std::sync::mpsc::channel::<()>();
    let thread = {
        let e = e.clone();
        std::thread::spawn(move || {
            e.hold_car_lock_while_for_tests(car, move || {
                held.send(()).unwrap();
                // (until the test sends or drops `go`)
                let _ = wait.recv();
            });
        })
    };
    tokio::task::block_in_place(|| is_held.recv()).expect("the car's lock was never held");
    assert!(e.car_lock_held_for_tests(car));
    CarHeld { go: Some(go), thread: Some(thread) }
}

/// The SMO samples of the car's first `minutes` minutes: their count, and whether any second is there twice.
fn samples(k: &Kit, car: u32, minutes: u64) -> (usize, bool) {
    let pts = k.db.read_points::<model::Sample>(car, model::Stream::Smo, T0_MS, T0_MS + minutes * 60_000).unwrap();
    let mut t: Vec<u64> = pts.iter().map(|s| s.t_ms).collect();
    let n = t.len();
    t.dedup();
    (n, t.len() != n)
}

/// Whether any second of the car's first `minutes` minutes is there twice.
fn samples_twice(k: &Kit, car: u32, minutes: u64) -> bool {
    samples(k, car, minutes).1
}

#[test]
fn log_shows_while_full_queued() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // (held at its first step: the run waits its turn)
        e.full_rebuild_hold_at(Some(Phase::Copying));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Copying, None);
        sends_and_shows(&k, car, N, &|| at(&e, Phase::Copying)).await;
        e.full_rebuild_hold_at(None);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(decoded(&e, car), N as usize + 1);
    });
}

#[test]
fn log_shows_while_waiting_for_car_behind_api_build() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // stored API data to build, each span long (the car held 3 s per piece): ten of them, 30 s in all
        const SPANS: u64 = 10;
        let spans: Vec<(u64, u64)> =
            (0..SPANS).map(|i| (T0_MS + (i + 1) * 3 * 3_600_000, T0_MS + (i + 1) * 3 * 3_600_000 + 60_000)).collect();
        k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &serde_json::to_vec(&spans).unwrap()).unwrap();
        e.noted_spans_pause_for_tests(3_000);
        let before = e.noted_spans_for_tests();
        e.api_build_for_tests(car);
        while e.noted_spans_for_tests() == before && e.car_holder_for_tests(car).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let took = sends_and_shows(&k, car, N, &|| e.noted_spans_for_tests() - before < SPANS).await;
        eprintln!("the log showed {took:?} after it came, the API build going on");
        e.noted_spans_pause_for_tests(0);
        e.idle().await;
    });
}

#[test]
fn log_shows_during_copy() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let (in_hook, go) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (h, g) = (in_hook.clone(), go.clone());
        e.full_rebuild_seed_hook(Some(Arc::new(move || {
            h.store(true, Ordering::SeqCst);
            while !g.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
        })));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        while !in_hook.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        sends_and_shows(&k, car, N, &|| !go.load(Ordering::SeqCst)).await;
        go.store(true, Ordering::SeqCst);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(decoded(&e, car), N as usize + 1, "the log that came during the copy is in the new history");
    });
}

/// Runs its closure when dropped, also when the test panics: a hook the test froze is let go then, so a failing test
/// ends rather than hangs.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

#[test]
fn log_shows_during_decoding() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // (its first log's decoding lasting until the test lets it go: the phase never ends before the log shows,
        // however slow the machine)
        let _let_go = OnDrop({
            let e = e.clone();
            move || e.full_rebuild_log_pause_for_tests(0)
        });
        e.full_rebuild_log_pause_for_tests(600_000);
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Decoding, None);
        sends_and_shows(&k, car, N, &|| at(&e, Phase::Decoding)).await;
        e.full_rebuild_log_pause_for_tests(0);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(decoded(&e, car), N as usize + 1, "the log that came during the decoding is in the new history");
    });
}

#[test]
fn log_shows_during_days() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        sends_and_shows(&k, car, N, &|| at(&e, Phase::Days)).await;
        e.full_rebuild_hold_at(None);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(decoded(&e, car), N as usize + 1, "the log that came during the days is in the new history");
    });
}

/// Held once the switch's copy of the series made while the car is in use is done, before the switch takes the car.
#[test]
fn log_shows_while_switch_waits_for_car() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_switch_test(Some((SwitchStep::WaitingForLock, SwitchTest::Hold)));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Switching, Some(SwitchStep::WaitingForLock));
        sends_and_shows(&k, car, N, &|| at(&e, Phase::Switching)).await;
        e.full_rebuild_switch_test(None);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(
            decoded(&e, car),
            N as usize + 1,
            "the log that came before the switch's hold is in the new history"
        );
    });
}

/// Held inside the switch's copy of the series made while the car is in use (the car has an input's series, so there
/// is one to copy): a log shows, and more logs than the switch takes under its hold come meanwhile. They go into the
/// new history before the switch takes the car: none of them is decoded under its hold.
#[test]
fn log_shows_during_switch_copy() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // a reading an hour over the day before the logs: a series of TeslaFi's to copy
        let samples: Vec<model::Sample> = (0..24u64)
            .map(|j| model::Sample {
                t_ms: T0_MS - 86_400_000 + j * 3_600_000,
                outside_temp_c: Some(10.0),
                ..model::Sample::default()
            })
            .collect();
        tokio::task::block_in_place(|| e.api_store_for_tests(model::Input::TeslafiApi, car, samples, vec![])).unwrap();
        e.idle().await;
        let (in_hook, go) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (h, g) = (in_hook.clone(), go.clone());
        e.full_rebuild_prepare_hook(Some(Arc::new(move || {
            h.store(true, Ordering::SeqCst);
            while !g.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
        })));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        while !in_hook.load(Ordering::SeqCst) {
            assert!(e.full_rebuild_status().unwrap().unwrap().running(), "the run ended before the switch's copy");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(at(&e, Phase::Switching));
        assert!(!e.car_lock_held_for_tests(car), "the car is held during the switch's copy");
        sends_and_shows(&k, car, N, &|| !go.load(Ordering::SeqCst)).await;
        let more = engine::full::CATCH_UP_LAST as u64 + 3;
        for i in N + 1..N + 1 + more {
            send(&k, minute(i, Minute::Parked)).await;
        }
        idle_but_held_worker(&e).await;
        go.store(true, Ordering::SeqCst);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(decoded(&e, car), (N + 1 + more) as usize, "the logs that came during the copy, in the new history");
        assert!(!samples_twice(&k, car, N + 1 + more), "a second twice in the new history");
        let locked = e.full_rebuild_locked_logs();
        assert!(
            locked <= engine::full::CATCH_UP_LAST as u64,
            "{locked} logs decoded under the switch's hold, the car held for them"
        );
    });
}

/// A switch paused while it waits for the car (a long job holds it), logs coming while it is paused, then started
/// again: the logs that came are decoded into the new history before the switch takes the car, never under its hold.
#[test]
fn switch_carried_on_after_pause_catches_up_before_its_hold() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        let held = hold_car(&e, car);
        e.full_rebuild_hold_at(None);
        tokio::task::block_in_place(|| at_phase(&e, Phase::Switching, Some(SwitchStep::WaitingForLock)));
        e.full_rebuild_when(When::Pause).unwrap();
        // (the wait for the car gives up at its next look, within a few seconds)
        for _ in 0..20_000 {
            if !e.full_rebuild_worker() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(!e.full_rebuild_worker(), "the paused switch still waits for the car");
        let r = e.full_rebuild_status().unwrap().unwrap();
        assert!(r.running() && r.phase == Phase::Switching, "{r:#?}");
        held.release();
        let more = engine::full::CATCH_UP_LAST as u64 + 4;
        for i in N..N + more {
            send(&k, minute(i, Minute::Parked)).await;
        }
        e.idle().await;
        assert_eq!(decoded(&e, car), (N + more) as usize, "the history in use took them as they came");
        e.full_rebuild_when(When::Now).unwrap();
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(decoded(&e, car), (N + more) as usize);
        assert!(!samples_twice(&k, car, N + more), "a second twice in the new history");
        let locked = e.full_rebuild_locked_logs();
        assert!(
            locked <= engine::full::CATCH_UP_LAST as u64,
            "{locked} logs decoded under the switch's hold, the car held for them"
        );
    });
}

/// A log that came while the run went on is in the new history once: its samples are not there twice, and nothing of
/// it is missing.
#[test]
fn log_kept_across_switch_no_gap_no_duplicate() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        for i in N..N + 3 {
            send(&k, minute(i, Minute::Parked)).await;
        }
        let names: Vec<String> = (N..N + 3).map(|i| minute(i, Minute::Parked).0).collect();
        while !names.iter().all(|n| decoded_names(&e, car).contains(n)) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (before, twice) = samples(&k, car, N + 3);
        assert!(!twice, "a second twice before the switch");
        e.full_rebuild_hold_at(None);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        let (after, twice) = samples(&k, car, N + 3);
        assert!(!twice, "a second twice in the new history");
        assert_eq!(after, before, "the samples of the logs before and after the switch");
        assert_eq!(decoded(&e, car), N as usize + 3);
        for (n, i) in names.iter().zip(N..) {
            assert!(shows(&e, car, n, i), "minute {i} not in the new history");
        }
    });
}

/// More logs than the switch takes under its hold come while the days are worked out; the run is paused then, and
/// started again: the new history has them all, each once.
#[test]
fn paused_car_catches_up_on_resume() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        let more = engine::full::CATCH_UP_LAST as u64 + 3;
        for i in N..N + more {
            send(&k, minute(i, Minute::Parked)).await;
        }
        e.full_rebuild_when(When::Pause).unwrap();
        e.full_rebuild_hold_at(None);
        for _ in 0..20_000 {
            if e.full_worker_alive().unwrap() == Some(false) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let r = e.full_rebuild_status().unwrap().unwrap();
        assert!(r.running(), "{r:#?}");
        e.full_rebuild_when(When::Now).unwrap();
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(decoded(&e, car), (N + more) as usize);
        assert!(!samples(&k, car, N + more).1, "a second twice in the new history");
    });
}

/// A cancel while the catch-up is between its logs (held there by a hook, the third of twenty under way): the run ends
/// before the catch-up's next log.
#[test]
fn cancel_during_catch_up_ends_at_once() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        let more = 20;
        for i in N..N + more {
            send(&k, minute(i, Minute::Parked)).await;
        }
        idle_but_held_worker(&e).await;
        let (in_hook, go) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let most = Arc::new(AtomicU64::new(0));
        let (h, g, m) = (in_hook.clone(), go.clone(), most.clone());
        e.full_rebuild_catch_up_hook(Some(Arc::new(move |done| {
            m.fetch_max(done, Ordering::SeqCst);
            if done == 2 {
                h.store(true, Ordering::SeqCst);
                while !g.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            false
        })));
        e.full_rebuild_hold_at(None);
        while !in_hook.load(Ordering::SeqCst) {
            assert!(e.full_rebuild_status().unwrap().unwrap().running(), "the run ended before its catch-up");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(e.cancel_full_rebuild().unwrap());
        go.store(true, Ordering::SeqCst);
        let began = Instant::now();
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Cancelled, "{r:#?}");
        assert!(began.elapsed() < Duration::from_secs(10), "the cancel took {:?}", began.elapsed());
        assert_eq!(most.load(Ordering::SeqCst), 2, "the catch-up went on to another log after the cancel");
        // the history in use kept them all, as they came
        assert_eq!(decoded(&e, car), (N + more) as usize);
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
    });
}

/// A stop of the server in the middle of the catch-up (three of its logs decoded into the new history): a start over
/// the same data goes on with the rest and switches the car with every log once.
#[test]
fn restart_mid_catch_up_is_idempotent() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        let more = engine::full::CATCH_UP_LAST as u64 + 4;
        for i in N..N + more {
            send(&k, minute(i, Minute::Parked)).await;
        }
        idle_but_held_worker(&e).await;
        let crashed = Arc::new(AtomicBool::new(false));
        let c = crashed.clone();
        e.full_rebuild_catch_up_hook(Some(Arc::new(move |done| {
            if done == 3 {
                c.store(true, Ordering::SeqCst);
                return true;
            }
            false
        })));
        e.full_rebuild_hold_at(None);
        for _ in 0..60_000 {
            if crashed.load(Ordering::SeqCst) && e.full_worker_alive().unwrap() == Some(false) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(crashed.load(Ordering::SeqCst), "the catch-up never got to its fourth log");
        let r = e.full_rebuild_status().unwrap().unwrap();
        assert!(r.running() && r.phase == Phase::Days, "stopped before the switch: {r:#?}");
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        assert_eq!(full_done(&again).await.status, FullStatus::Done);
        assert_eq!(decoded(&again, car), (N + more) as usize);
        assert!(!samples(&k, car, N + more).1, "a second twice in the new history");
        assert_eq!(engine::full::car_version(&k.db, car).unwrap(), Some(engine::full::derived_version()));
    });
}

/// A span of stored API data to the end of time (as a full rebuild's switch notes one) built in slices of about a day,
/// each ending at a settled point of what it built, gives the history the whole span gives (the drive across midnight
/// that cutting at midnight split stays one drive).
#[test]
fn long_api_span_rebuilt_at_cut_points_same_history() {
    let history = |whole: bool| -> (u64, serde_json::Value, serde_json::Value) {
        rt().block_on(async {
            let k = kit();
            // three days of a few minutes each, parked between, a drive across the first midnight
            let mut mins: Vec<(u64, Minute)> = Vec::new();
            for day in 0..3u64 {
                for m in 0..12u64 {
                    mins.push((day * 1_440 + m, if m < 2 { Minute::Drive } else { Minute::Parked }));
                }
                mins.push((day * 1_440 + 1_438, Minute::Drive));
                mins.push((day * 1_440 + 1_439, Minute::Drive));
            }
            for (i, what) in mins {
                send(&k, minute(i, what)).await;
            }
            k.engine.idle().await;
            let car = the_car(&k);
            let e = k.engine.clone();
            e.noted_spans_whole_for_tests(whole);
            let span = vec![(T0_MS.saturating_sub(86_400_000), u64::MAX)];
            k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &serde_json::to_vec(&span).unwrap()).unwrap();
            let before = e.noted_spans_for_tests();
            e.noted_windows_keep_for_tests(true);
            e.api_build_for_tests(car);
            e.idle().await;
            let pieces = e.noted_spans_for_tests() - before;
            // each slice that ends before the window's end built past that end (its settled point is one of what it
            // built, never the history's before), never on to the newest data (the car is held for that slice, not for
            // the rest of the span), and the next piece starts there
            let windows = e.noted_windows_for_tests();
            e.noted_windows_keep_for_tests(false);
            assert_eq!(windows.len() as u64, pieces, "{windows:?}");
            if !whole {
                assert!(windows.iter().any(|((_, _, sliced), _)| *sliced), "the span was never sliced: {windows:?}");
                for (i, &((a, end, sliced), (_, to))) in windows.iter().enumerate() {
                    if sliced {
                        assert!(to > end, "slice {i} built no further than its end: {windows:?}");
                        assert!(to < u64::MAX, "slice {i} built on to the newest data: {windows:?}");
                    }
                    if let Some(&((_, prev_end, prev_sliced), _)) = i.checked_sub(1).map(|p| &windows[p])
                        && prev_sliced
                    {
                        assert_eq!(a, prev_end, "piece {i} did not start where the slice before it ended: {windows:?}");
                    }
                }
            }
            let drives = tokio::task::block_in_place(|| {
                serde_json::to_value(
                    query::drives::drives(&e, car, &Default::default(), &Paging::first(500)).unwrap().body,
                )
                .unwrap()
            });
            let rows = tokio::task::block_in_place(|| {
                let mut v = serde_json::to_value(
                    query::timeline::timeline(&e, car, &Default::default(), &Paging::first(500)).unwrap().body.items,
                )
                .unwrap();
                // (the row still going ends at now, which moves)
                if let Some(a) = v.as_array_mut() {
                    a.retain(|r| r["end_ms"].is_u64());
                }
                v
            });
            (pieces, drives, rows)
        })
    };
    let (pieces, drives_cut, rows_cut) = history(false);
    let (whole, drives_whole, rows_whole) = history(true);
    assert_eq!(whole, 1, "the whole span is one piece");
    assert!(pieces > 1, "the span was not cut at a cut point: {pieces} piece");
    assert_eq!(drives_cut, drives_whole, "the drives rebuilt in pieces differ from the whole span's");
    assert_eq!(rows_cut, rows_whole, "the timeline rebuilt in pieces differs from the whole span's");
}

/// The same for a car that never stays awake parked, so it has no cut points (it only charges, then nothing comes for
/// most of a day): built in slices where what it built has settled points clear of a slice's end, else in longer ones
/// up to the whole window, it still gives the history the whole span gives.
#[test]
fn long_api_span_of_car_without_cut_points_rebuilt_at_settled_spans() {
    let history = |whole: bool| -> (u64, serde_json::Value, serde_json::Value) {
        rt().block_on(async {
            let k = kit();
            // three days of a charge of twelve minutes each, nothing between
            for day in 0..3u64 {
                for m in 0..12u64 {
                    send(&k, minute(day * 1_440 + m, Minute::Charging)).await;
                }
            }
            k.engine.idle().await;
            let car = the_car(&k);
            let e = k.engine.clone();
            e.noted_spans_whole_for_tests(whole);
            let span = vec![(T0_MS.saturating_sub(86_400_000), u64::MAX)];
            k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &serde_json::to_vec(&span).unwrap()).unwrap();
            let before = e.noted_spans_for_tests();
            e.api_build_for_tests(car);
            e.idle().await;
            let pieces = e.noted_spans_for_tests() - before;
            let q = db::Query::between(0, u64::MAX).oldest_first().limit(500);
            let charges = serde_json::to_value(k.db.list::<model::Charge>(car, &q).unwrap().items).unwrap();
            let rows = tokio::task::block_in_place(|| {
                let mut v = serde_json::to_value(
                    query::timeline::timeline(&e, car, &Default::default(), &Paging::first(500)).unwrap().body.items,
                )
                .unwrap();
                // (the row still going ends at now, which moves)
                if let Some(a) = v.as_array_mut() {
                    a.retain(|r| r["end_ms"].is_u64());
                }
                v
            });
            (pieces, charges, rows)
        })
    };
    let (pieces, charges_cut, rows_cut) = history(false);
    let (whole, charges_whole, rows_whole) = history(true);
    assert_eq!(whole, 1, "the whole span is one piece");
    assert!(pieces >= 1, "the span was never built");
    assert!(charges_cut.as_array().is_some_and(|a| !a.is_empty()), "no charge: {charges_cut}");
    assert_eq!(charges_cut, charges_whole, "the charges rebuilt in pieces differ from the whole span's");
    assert_eq!(rows_cut, rows_whole, "the timeline rebuilt in pieces differs from the whole span's");
}

/// A full rebuild's own engine, as any, builds a long span of stored API data (eight days of a few minutes of logs and
/// API samples each, nothing between, noted from a day before them to the end of time as the rebuild notes it) in
/// slices of about a day, never whole as one window holding the whole span's data: more than one window, some one a
/// day, each about a day long; and the history the whole span gives.
#[test]
fn long_api_span_of_a_full_rebuilds_engine_is_built_in_windows_of_about_a_day() {
    const DAYS: u64 = 8;
    const DAY: u64 = 86_400_000;
    let history = |whole: bool| -> (Vec<engine::NotedWindow>, serde_json::Value, serde_json::Value) {
        rt().block_on(async {
            let k = kit();
            for day in 0..DAYS {
                for m in 0..6u64 {
                    send(&k, minute(day * 1_440 + m, if m < 2 { Minute::Drive } else { Minute::Parked })).await;
                }
            }
            k.engine.idle().await;
            let car = the_car(&k);
            let e = k.engine.clone();
            for day in 0..DAYS {
                let t = T0_MS + day * DAY + 10 * 60_000;
                let samples = (0..4u64)
                    .map(|i| model::Sample { t_ms: t + i * 60_000, soc: Some(70.0), ..model::Sample::default() })
                    .collect();
                tokio::task::block_in_place(|| {
                    e.api_store_for_tests(model::Input::TeslaApi, car, samples, Vec::new()).unwrap();
                });
            }
            e.idle().await;
            // (built in slices of about a day as any engine builds it, a full rebuild's own too)
            if whole {
                e.noted_spans_whole_for_tests(true);
            }
            let span = vec![(T0_MS.saturating_sub(DAY), u64::MAX)];
            k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &serde_json::to_vec(&span).unwrap()).unwrap();
            e.noted_windows_keep_for_tests(true);
            e.api_build_for_tests(car);
            e.idle().await;
            let windows = e.noted_windows_for_tests();
            e.noted_windows_keep_for_tests(false);
            let drives = tokio::task::block_in_place(|| {
                serde_json::to_value(
                    query::drives::drives(&e, car, &Default::default(), &Paging::first(500)).unwrap().body,
                )
                .unwrap()
            });
            let rows = tokio::task::block_in_place(|| {
                let mut v = serde_json::to_value(
                    query::timeline::timeline(&e, car, &Default::default(), &Paging::first(500)).unwrap().body.items,
                )
                .unwrap();
                // (the row still going ends at now, which moves)
                if let Some(a) = v.as_array_mut() {
                    a.retain(|r| r["end_ms"].is_u64());
                }
                v
            });
            (windows, drives, rows)
        })
    };
    let (windows, drives_cut, rows_cut) = history(false);
    let (whole, drives_whole, rows_whole) = history(true);
    assert_eq!(whole.len(), 1, "the whole span is one piece: {whole:?}");
    let ((_, _, _), (from, to)) = whole[0];
    assert!(to - from > (DAYS - 1) * DAY, "the whole span's window is not the whole span: {whole:?}");
    assert!(windows.len() > 1, "the full rebuild's engine built the span whole: {windows:?}");
    // (a slice ends at the last settled point well before its end: here the start of a day's few minutes, then a short
    // one to the settled point after them, so about two a day, never the some fifteen a day of pieces of an hour)
    assert!(windows.len() as u64 <= 2 * DAYS + 1, "more than about two windows a day: {windows:?}");
    // (a window starts at the settled span before its piece, and goes on to the bound after it; the last one's end is
    // the end of time, its data the last day's)
    for (i, &(_, (from, to))) in windows.iter().enumerate() {
        let to = to.min(T0_MS + DAYS * DAY);
        assert!(to - from <= 3 * DAY, "window {i} holds more than about a day: {windows:?}");
    }
    assert!(rows_cut.as_array().is_some_and(|a| a.len() > 1), "no history: {rows_cut}");
    assert_eq!(drives_cut, drives_whole, "the drives rebuilt in pieces differ from the whole span's");
    assert_eq!(rows_cut, rows_whole, "the timeline rebuilt in pieces differs from the whole span's");
}

/// A new key's logs, a backlog told at once while its car is made, with several workers: they reach the car's lane
/// in the order told (a later log never decoded before an earlier one).
#[test]
fn new_key_logs_reach_the_lane_in_the_order_told() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 4, new_keys: NewKeys::NewCar, ..Options::default() });
        let e = k.engine.clone();
        e.lane_order_keep_for_tests(true);
        let mut names = Vec::new();
        for i in 0..24 {
            names.push(send(&k, minute_of(KEY_B, VIN_B, i, Minute::Parked)).await);
        }
        e.idle().await;
        assert_eq!(e.lane_order_for_tests(), names, "the logs reached the lane out of the order told");
        let car = k.db.car_for_key(KEY_B).unwrap().expect("a car for the key");
        assert_eq!(decoded(&e, car), names.len());
    });
}

/// The lane panics on one log of a run of them: the others of the run are still worked on, and the one it panicked
/// on is taken by the look at the car's logs that follows.
#[test]
fn lane_panic_loses_no_other_log() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // (the car held while they come: they wait in its lane, one run)
        let held = hold_car(&e, car);
        let mut names = Vec::new();
        for i in N..N + 5 {
            names.push(send(&k, minute(i, Minute::Parked)).await);
        }
        e.lane_panic_on_for_tests(Some(names[1].clone()));
        held.release();
        e.idle().await;
        e.lane_panic_on_for_tests(None);
        let got = decoded_names(&e, car);
        for n in &names {
            assert!(got.contains(n), "{n} not decoded after the lane's panic");
        }
        assert_eq!(got.len(), N as usize + 5);
    });
}

/// The lane panics on a log while a full rebuild of the car works out its days: the look at the car's logs that
/// follows hands it to the lane again (the switch, held, would be the first to take it otherwise), and it shows.
#[test]
fn lane_panic_during_full_rebuild_still_shows() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        let log = minute(N, Minute::Parked);
        let name = log.0.clone();
        e.lane_panic_on_for_tests(Some(name.clone()));
        let began = Instant::now();
        send(&k, log).await;
        while !shows(&e, car, &name, N) {
            let took = began.elapsed();
            assert!(took <= HISTORY_WITHIN, "the log the lane panicked on not in the history after {took:?}");
            assert!(at(&e, Phase::Days), "the full rebuild went on");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        e.lane_panic_on_for_tests(None);
        e.full_rebuild_hold_at(None);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(decoded(&e, car), N as usize + 1);
    });
}

/// A stop of the server while a full rebuild of the car works out its days, with logs told and not worked on yet (the
/// lanes are in memory: a stop loses them): the start's look at every car's logs hands them to the car's lane, and
/// they show while the run is still held at its days, not after its switch.
#[test]
fn logs_a_restart_left_show_during_full_rebuild() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_crash_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        e.idle().await;
        let cut = e.full_rebuild_status().unwrap().unwrap();
        assert!(cut.running() && cut.phase == Phase::Days, "{cut:#?}");
        // (the stopped server's car held: its lane takes none of the logs that come now, as a stop leaves them)
        let held = hold_car(&e, car);
        let mut names = Vec::new();
        for i in N..N + 3 {
            names.push(send(&k, minute(i, Minute::Parked)).await);
        }
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.full_rebuild_hold_at(Some(Phase::Days));
        again.start().unwrap();
        let began = Instant::now();
        for (n, i) in names.iter().zip(N..) {
            while !shows(&again, car, n, i) {
                assert!(began.elapsed() <= HISTORY_WITHIN, "minute {i} not in the history after {:?}", began.elapsed());
                let r = again.full_rebuild_status().unwrap().unwrap();
                assert!(r.running() && r.phase != Phase::Switching, "the full rebuild went on: {r:#?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        assert!(e.car_lock_held_for_tests(car), "the stopped server's car let go: its lane may have taken them");
        drop(held);
    });
}

/// A car's new log uploaded and acked just before a stop, waiting in its lane and not worked on yet, shows within a
/// turn of its lane after the next start: before the look at every car comes to its car (held here), which takes
/// seconds a car. An older log the stop left too waits for that look; each is in the history once.
#[test]
fn new_log_a_stop_left_in_its_lane_shows_before_the_look_at_every_car() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // (the car held: its lane takes neither of the logs that come now, and the stop then takes them out of it)
        let held = hold_car(&e, car);
        let old = send(&k, minute(N, Minute::Parked)).await;
        let clock = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let start = clock / 60_000 * 60_000 - 60_000;
        let new = send(&k, minute_at(KEY, VIN, start, N + 1, Minute::Parked)).await;
        e.stop_writers_quietly(Duration::ZERO);
        drop(held);
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.look_pass_hold_for_tests(true);
        again.start().unwrap();
        let began = Instant::now();
        while !(decoded_names(&again, car).contains(&new)
            && row_at(&again, car, start + 30_000).is_some_and(|(_, why)| why != Some("no_log")))
        {
            assert!(
                began.elapsed() <= HISTORY_WITHIN,
                "the new log not in the history {:?} after the start (row: {:?})",
                began.elapsed(),
                row_at(&again, car, start + 30_000)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!decoded_names(&again, car).contains(&old), "the older log is the held look's");
        again.look_pass_hold_for_tests(false);
        again.idle().await;
        let names = decoded_names(&again, car);
        for n in [&new, &old] {
            assert_eq!(names.iter().filter(|x| *x == n).count(), 1, "{n} in the history once: {names:?}");
        }
    });
}

/// The new logs a stop left in a car's lane go back to it first of all the start's work: before its look at the
/// stored keys no car claims and its listing of the fleet (held here), which take seconds with many cars. Told by the
/// order of the work (the log shows while the start is held there), not by how fast the machine is: the time given
/// only bounds how long a failure takes to show.
#[test]
fn a_restart_hands_the_logs_in_flight_back_before_the_look_at_the_keys() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // (the car held: its lane takes none of the logs that come now, and the stop then takes them out of it)
        let held = hold_car(&e, car);
        let clock = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let start = clock / 60_000 * 60_000 - 60_000;
        let new = send(&k, minute_at(KEY, VIN, start, N, Minute::Parked)).await;
        e.stop_writers_quietly(Duration::ZERO);
        drop(held);
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.keys_pass_hold_for_tests(true);
        again.start().unwrap();
        let began = Instant::now();
        let failing_after = Duration::from_secs(60);
        while !decoded_names(&again, car).contains(&new) {
            assert!(
                began.elapsed() <= failing_after,
                "the log a stop left not handed back while the look at the keys was held ({:?})",
                began.elapsed()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        again.keys_pass_hold_for_tests(false);
        again.idle().await;
        let names = decoded_names(&again, car);
        assert_eq!(names.iter().filter(|x| **x == new).count(), 1, "{new} in the history once: {names:?}");
    });
}

/// A CAN key no car claimed, with a new log, that a car already there takes at the start (the only car left: a new
/// key goes to the only car) has that log handed back in the start's second quick pass, right after its look at the
/// stored keys, not when the look at every car (held here) comes to the car. Told by the order of the work, not by how
/// fast the machine is: the time given only bounds how long a failure takes to show.
#[test]
fn a_key_a_car_takes_at_the_start_has_its_new_logs_handed_back_before_the_look_at_every_car() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let other =
            k.db.create_car(model::Car {
                id: 0,
                name: "Other".into(),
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
        // a new key's log while there are two cars: it waits for a car
        let clock = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let start = clock / 60_000 * 60_000 - 60_000;
        let new = send(&k, minute_at(KEY_B, VIN_B, start, N, Minute::Parked)).await;
        k.engine.idle().await;
        assert_eq!(k.db.car_for_key(KEY_B).unwrap(), None, "the key waits while there are two cars");
        k.db.remove_car(other).unwrap();
        k.engine.stop_writers_quietly(Duration::ZERO);
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.look_pass_hold_for_tests(true);
        again.start().unwrap();
        let began = Instant::now();
        let failing_after = Duration::from_secs(60);
        while !decoded_names(&again, car).contains(&new) {
            assert!(
                began.elapsed() <= failing_after,
                "the log of the key the car took at the start not handed back while the look at every car was held \
                 ({:?}; the key's car: {:?})",
                began.elapsed(),
                k.db.car_for_key(KEY_B).unwrap()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(k.db.car_for_key(KEY_B).unwrap(), Some(car));
        again.look_pass_hold_for_tests(false);
        again.idle().await;
        let names = decoded_names(&again, car);
        assert_eq!(names.iter().filter(|x| **x == new).count(), 1, "{new} in the history once: {names:?}");
    });
}

/// The start sends each car's stored Now to the live stream once, before the look at every car comes to it (held
/// here): a Now a stop kept from going out reaches the pages open by then, not only with the car's next one.
#[test]
fn start_sends_each_cars_stored_now_once() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        k.engine.stop_writers_quietly(Duration::ZERO);
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.look_pass_hold_for_tests(true);
        let mut rx = again.subscribe();
        again.start().unwrap();
        let began = Instant::now();
        let mut sent = 0;
        while began.elapsed() < Duration::from_secs(2) {
            match rx.try_recv() {
                Ok(engine::Event::Now { car: c, shown_only: false, .. }) if c == car => sent += 1,
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
        assert_eq!(sent, 1, "the car's stored Now sent {sent} times after the start");
        again.look_pass_hold_for_tests(false);
        again.idle().await;
    });
}

/// A key an admin gives another car while a full rebuild of its car runs: its logs that come after go to the other
/// car, and the full rebuild's catch-up never decodes them into the first car's new history.
#[test]
fn key_moved_during_full_rebuild_keeps_its_logs_out_of_the_new_history() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, new_keys: NewKeys::NewCar, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        for i in 0..3 {
            send(&k, minute_of(KEY_B, VIN_B, i, Minute::Parked)).await;
        }
        k.engine.idle().await;
        let car_b = k.db.car_for_key(KEY_B).unwrap().expect("a car for the second key");
        assert_ne!(car, car_b);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        tokio::task::block_in_place(|| e.assign_key(KEY, car_b)).unwrap();
        idle_but_held_worker(&e).await;
        assert_eq!(k.db.car_for_key(KEY).unwrap(), Some(car_b));
        // (a parked minute: no VIN of its own to tell it from the first car's)
        let name = send(&k, minute(N, Minute::Parked)).await;
        idle_but_held_worker(&e).await;
        e.full_rebuild_hold_at(None);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(e.full_rebuild_locked_logs(), 0, "the moved key's new log was decoded into the first car's history");
        assert!(!decoded_names(&e, car).contains(&name), "the moved key's new log is in the first car's history");
    });
}

/// The car's drives and charges in the history in use.
fn drives_and_charges(k: &Kit, car: u32) -> (usize, usize) {
    let q = db::Query::between(0, u64::MAX).limit(500);
    (k.db.list::<model::Drive>(car, &q).unwrap().items.len(), k.db.list::<model::Charge>(car, &q).unwrap().items.len())
}

/// A key taken from its car (`to`: none, the key waits for an admin; else moved to that car) while a full rebuild of
/// the car is at `phase`: the drives and charges its logs gave the car are gone from the history in use within
/// seconds, not left there until the switch, and stay gone once the full rebuild is done.
fn key_taken_during_full_rebuild(phase: Phase, to_other: bool) {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, new_keys: NewKeys::NewCar, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        for i in 0..3 {
            send(&k, minute_of(KEY_B, VIN_B, i, Minute::Parked)).await;
        }
        k.engine.idle().await;
        let car_b = k.db.car_for_key(KEY_B).unwrap().expect("a car for the second key");
        assert_ne!(car, car_b);
        let (d, c) = drives_and_charges(&k, car);
        assert!(d > 0 && c > 0, "the key's logs gave the car drives and charges: {d} {c}");
        let e = k.engine.clone();
        let _let_go = OnDrop({
            let e = e.clone();
            move || {
                e.full_rebuild_log_pause_for_tests(0);
                e.full_rebuild_hold_at(None);
            }
        });
        if phase == Phase::Decoding {
            // (a decoding held until the test lets it go)
            e.full_rebuild_log_pause_for_tests(600_000);
        } else {
            e.full_rebuild_hold_at(Some(phase));
        }
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, phase, None);
        let began = Instant::now();
        tokio::task::block_in_place(|| if to_other { e.assign_key(KEY, car_b) } else { e.unassign_key(KEY) }).unwrap();
        loop {
            let (d, c) = drives_and_charges(&k, car);
            if d == 0 && c == 0 {
                break;
            }
            let took = began.elapsed();
            assert!(took <= HISTORY_WITHIN, "the taken key's {d} drives and {c} charges still shown after {took:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(at(&e, phase), "the full rebuild's {phase:?} ended before the key's drives went");
        e.full_rebuild_log_pause_for_tests(0);
        e.full_rebuild_hold_at(None);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(drives_and_charges(&k, car), (0, 0), "the new history has the taken key's drives or charges");
        if to_other {
            // (the other car's own key logs the same minutes: what its history makes of both is not asked here)
            let names = decoded_names(&e, car_b);
            assert!(names.iter().any(|n| n.starts_with(KEY)), "the moved key's logs are the other car's: {names:?}");
        }
    });
}

#[test]
fn key_taken_during_full_rebuild_days_gone_at_once() {
    key_taken_during_full_rebuild(Phase::Days, false);
}

#[test]
fn key_moved_during_full_rebuild_decoding_gone_at_once() {
    key_taken_during_full_rebuild(Phase::Decoding, true);
}

/// A key taken from its car while a full rebuild of the car works out its days: its logs are one span that nothing
/// cuts (twenty minutes on end, no cut point or settled span an hour in), so the car's lane rebuilds their windows as
/// one piece, here one that would take ten minutes (the car held). The full rebuild, let go meanwhile, never waits for
/// that piece at its switch: the piece is given up unwritten, its windows still noted, and the key's drives and charges
/// are gone within seconds all the same.
#[test]
fn key_taken_during_full_rebuild_its_long_piece_gives_way_to_the_switch() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let (d, c) = drives_and_charges(&k, car);
        assert!(d > 0 && c > 0, "the key's logs gave the car drives and charges: {d} {c}");
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        e.noted_piece_pause_for_tests(600_000);
        let taken = Instant::now();
        tokio::task::block_in_place(|| e.unassign_key(KEY)).unwrap();
        // (the lane's piece of the key's windows under way, the car held)
        let lane = |e: &Engine| e.car_holder_for_tests(car).is_some_and(|h| h.contains("windows its logs left"));
        while !lane(&e) {
            assert!(taken.elapsed() < Duration::from_secs(10), "the lane never took the key's windows");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (dirty, _, _) = noted_left(&k, car);
        assert_eq!(dirty.len(), 1, "the key's windows are one span: {dirty:?}");
        let given_up = e.noted_given_up_for_tests();
        e.full_rebuild_hold_at(None);
        let let_go = Instant::now();
        loop {
            let r = e.full_rebuild_status().unwrap().unwrap();
            let past_wait = matches!(
                r.switch_step,
                Some(
                    SwitchStep::CarryingImports
                        | SwitchStep::KeepingIds
                        | SwitchStep::CopyingSeries
                        | SwitchStep::Swapping
                        | SwitchStep::Records
                        | SwitchStep::AfterSwitch
                )
            );
            if !r.running() || (r.phase == Phase::Switching && past_wait) {
                break;
            }
            assert!(
                let_go.elapsed() < Duration::from_secs(10),
                "the switch waits for the lane's piece: {:?}",
                r.switch_waiting_for
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(e.noted_given_up_for_tests() > given_up, "the lane's piece was never given up for the switch");
        // (what follows the switch not held for the test)
        e.noted_piece_pause_for_tests(0);
        loop {
            let (d, c) = drives_and_charges(&k, car);
            if d == 0 && c == 0 {
                break;
            }
            let took = taken.elapsed();
            assert!(
                took <= Duration::from_secs(30),
                "the taken key's {d} drives and {c} charges still shown after {took:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(drives_and_charges(&k, car), (0, 0), "the new history has the taken key's drives or charges");
        let (dirty, dropped, keys) = noted_left(&k, car);
        assert!(dirty.is_empty() && !dropped && !keys, "left to do: {dirty:?}, samples {dropped}, keys {keys}");
    });
}

/// A car whose lock a long job holds, with work of its own waiting for a worker: another car's new log goes on.
#[test]
fn one_stuck_car_does_not_stall_other_cars() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 1, new_keys: NewKeys::NewCar, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        for i in 0..3 {
            send(&k, minute_of(KEY_B, VIN_B, i, Minute::Parked)).await;
        }
        k.engine.idle().await;
        let car_b = k.db.car_for_key(KEY_B).unwrap().expect("a car for the second key");
        assert_ne!(car, car_b);
        let e = k.engine.clone();
        // the first car held until the other car's log is in, its logs and a build of its API data (the only
        // worker's place) waiting
        let held = hold_car(&e, car);
        e.api_build_for_tests(car);
        send(&k, minute(N, Minute::Parked)).await;
        let began = Instant::now();
        let name = send(&k, minute_of(KEY_B, VIN_B, 3, Minute::Parked)).await;
        while !decoded_names(&e, car_b).contains(&name) {
            assert!(began.elapsed() < HISTORY_WITHIN, "the other car's log waited {:?}", began.elapsed());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(e.car_lock_held_for_tests(car), "the first car was let go before the other car's log went in");
        held.release();
        e.idle().await;
        assert_eq!(decoded(&e, car), N as usize + 1);
    });
}

/// A CAN import's logs of the car stored in bulk: a live log that comes after them is worked on before they are all
/// done.
#[test]
fn live_log_beats_bulk_import() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let bulk = Judge::new(k.store.clone()).on_judged(e.bulk_listener());
        // a backlog of 60 older logs from the day before, then a new log. The lane is let take none of the backlog
        // until the new log waits in it too, then all of it but its last log, which waits for the test: the new log
        // goes in before that last one or never, so whether it waited for the whole import is told by the order of
        // the work, never by how fast the machine makes, uploads and works on the logs
        let _let_go = OnDrop({
            let e = e.clone();
            move || {
                e.lane_bulk_permits_for_tests(None);
                e.lane_order_keep_for_tests(false);
            }
        });
        e.lane_order_keep_for_tests(true);
        e.lane_bulk_permits_for_tests(Some(0));
        let in_lane = |e: &Engine, names: &[String]| {
            let told = e.lane_order_for_tests();
            names.iter().all(|n| told.contains(n))
        };
        let old: Vec<String> = {
            let mut v = Vec::new();
            for i in 0..60u64 {
                let (name, bytes, side) = minute(i, Minute::Parked);
                let name = name.replace("20260101T", "20251231T");
                upload_with(&k, &bulk, &name, &bytes).await;
                upload_with(&k, &bulk, &format!("{name}.json"), &side).await;
                v.push(name);
            }
            v
        };
        // (each of them told to the car's lane, none taken)
        let told = Instant::now();
        while !in_lane(&e, &old) {
            assert!(told.elapsed() < Duration::from_secs(60), "the import's logs never reached the car's lane");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let name = send(&k, minute(N, Minute::Parked)).await;
        while !in_lane(&e, std::slice::from_ref(&name)) {
            assert!(told.elapsed() < Duration::from_secs(60), "the live log never reached the car's lane");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(decoded_names(&e, car).iter().filter(|n| old.contains(n)).count(), 0, "a log of the import let in");
        e.lane_bulk_permits_for_tests(Some(old.len() as u64 - 1));
        let began = Instant::now();
        while !decoded_names(&e, car).contains(&name) {
            assert!(
                began.elapsed() < HISTORY_WITHIN,
                "the live log waited for the whole import ({:?}, {} of {} imported logs done, the last held back)",
                began.elapsed(),
                decoded_names(&e, car).iter().filter(|n| old.contains(n)).count(),
                old.len()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let bulk_done = decoded_names(&e, car).iter().filter(|n| old.contains(n)).count();
        eprintln!("the live log went in with {bulk_done} of {} imported logs done", old.len());
        assert!(bulk_done < old.len(), "the live log waited for the whole import");
        e.lane_bulk_permits_for_tests(None);
        e.lane_order_keep_for_tests(false);
        e.idle().await;
        assert_eq!(decoded_names(&e, car).iter().filter(|n| old.contains(n)).count(), old.len());
    });
}

/// TeslaFi's data of many days dated again: a new log of the car waits a day's re-dating at most.
#[test]
fn log_during_rezone_waits_a_day_at_most() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // a reading every 10 minutes over the 30 days before the logs
        let samples: Vec<model::Sample> = (0..30 * 144u64)
            .map(|j| model::Sample {
                t_ms: T0_MS - 30 * 86_400_000 + j * 600_000,
                outside_temp_c: Some(10.0),
                ..model::Sample::default()
            })
            .collect();
        tokio::task::block_in_place(|| e.api_store_for_tests(model::Input::TeslafiApi, car, samples, vec![])).unwrap();
        e.idle().await;
        let done = Arc::new(AtomicBool::new(false));
        let rezone = {
            let (e, done) = (e.clone(), done.clone());
            std::thread::spawn(move || {
                let r = e.api_rezone(model::Input::TeslafiApi, car, "UTC", "America/Chicago", T0_MS);
                done.store(true, Ordering::SeqCst);
                r
            })
        };
        let took = sends_and_shows(&k, car, N, &|| true).await;
        eprintln!("the log showed {took:?} after it came (re-dating done by then: {})", done.load(Ordering::SeqCst));
        rezone.join().unwrap().unwrap();
        e.idle().await;
    });
}

/// A GPS layout change's rebuild of the car's positions: a new log goes in between its holds.
#[test]
fn log_during_positions_redo() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let layout: model::gps::GpsLayout = "lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.777216)".parse().unwrap();
        tokio::task::block_in_place(|| e.set_gps_layout(car, Some(layout))).unwrap();
        // (its settle, then the job)
        while !e.jobs().iter().any(|j| j.car == Some(car) && j.status == engine::JobStatus::Running) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        sends_and_shows(&k, car, N, &|| true).await;
        e.idle().await;
        assert_eq!(decoded(&e, car), N as usize + 1);
    });
}

/// A rebuild job of the car: a new log goes in between its logs.
#[test]
fn log_during_rebuild_job() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        tokio::task::block_in_place(|| e.rebuild(engine::Scope::car(car))).unwrap();
        while !e.jobs().iter().any(|j| j.car == Some(car) && j.status == engine::JobStatus::Running) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        sends_and_shows(&k, car, N, &|| true).await;
        e.idle().await;
        assert_eq!(decoded(&e, car), N as usize + 1);
    });
}

/// Logs that arrived while the car is held, not worked on yet: the timeline says they are arriving, not that no log
/// came.
#[test]
fn arrived_not_built_reads_arriving_not_no_log() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let held = hold_car(&e, car);
        // twelve minutes: more than a gap row's least
        for i in N..N + 12 {
            send(&k, minute(i, Minute::Parked)).await;
        }
        for i in [N, N + 6, N + 11] {
            let row = row_over(&e, car, i);
            assert_eq!(row, Some(("gap", Some("arriving"))), "minute {i}: {row:?}");
        }
        held.release();
        e.idle().await;
        for i in [N, N + 6, N + 11] {
            assert_ne!(row_over(&e, car, i).map(|r| r.0), Some("gap"), "minute {i} once worked on");
        }
    });
}

/// After a restart, the Overview's Now counts from when the newest log arrived: fresh, not old data.
#[test]
fn overview_fresh_after_restart() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let arrived = engine::now_ms();
        send(&k, minute(N, Minute::Parked)).await;
        k.engine.idle().await;
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        again.idle().await;
        let v =
            tokio::task::block_in_place(|| query::now::now_view(&again, car, engine::query::vehicle::BuildRead::Kept))
                .unwrap();
        assert!(v.received_ms.is_some_and(|t| t + 5_000 >= arrived), "received {:?}, arrived {arrived}", v.received_ms);
        assert!(!v.stale, "the Now reads as old data after a restart");
    });
}

/// The owner's evening: a build of the car's stored API data whose piece takes long (its window reaches back over a
/// long history; here a piece that would take ten minutes, the car held), and a full rebuild of the car asked for
/// meanwhile. The piece is given up, unwritten, at once: the full rebuild never waits for it ("Waiting for the car,
/// held by the stored API data built into the timeline"), a new log shows meanwhile, and the API data is built in
/// after the switch.
#[test]
fn full_rebuild_never_waits_for_a_piece_of_stored_api_data() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let span = vec![(T0_MS.saturating_sub(86_400_000), u64::MAX)];
        k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &serde_json::to_vec(&span).unwrap()).unwrap();
        e.noted_piece_pause_for_tests(600_000);
        e.api_build_for_tests(car);
        let api = |e: &Engine| e.car_holder_for_tests(car).is_some_and(|h| h.contains("stored API data"));
        let began = Instant::now();
        while !api(&e) {
            assert!(began.elapsed() < Duration::from_secs(10), "the API build never took the car");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(e.car_lock_held_for_tests(car));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let asked = Instant::now();
        while api(&e) || e.noted_given_up_for_tests() == 0 {
            assert!(
                asked.elapsed() < Duration::from_secs(5),
                "the full rebuild waits for the API build: {:?}",
                e.full_rebuild_status().unwrap().and_then(|r| r.switch_waiting_for)
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // (the build after the switch not held for the test)
        e.noted_piece_pause_for_tests(0);
        sends_and_shows(&k, car, N, &|| true).await;
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(asked.elapsed() < Duration::from_secs(120), "the full rebuild took {:?}", asked.elapsed());
        assert_eq!(decoded(&e, car), N as usize + 1);
        let left = k.db.kv().get("engine", &format!("car/{car}/api_dirty")).unwrap();
        let left: Vec<(u64, u64)> = left.map(|b| serde_json::from_slice(&b).unwrap()).unwrap_or_default();
        assert!(left.is_empty(), "the API data was not built in after the switch: {left:?}");
    });
}

/// A backlog of windows left to rebuild, which the car's lane rebuilds (as a look at its logs during a full rebuild
/// asks), each piece taking a second: a new log is decoded and shows between two pieces, not after the backlog.
#[test]
fn lane_backlog_of_windows_lets_a_new_log_first() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        const SPANS: u64 = 12;
        let spans: Vec<(u64, u64)> =
            (0..SPANS).map(|i| (T0_MS + (i + 1) * 3 * 3_600_000, T0_MS + (i + 1) * 3 * 3_600_000 + 60_000)).collect();
        let key = format!("car/{car}/dirty");
        k.db.kv().put("engine", &key, &serde_json::to_vec(&spans).unwrap()).unwrap();
        const PIECE: Duration = Duration::from_secs(1);
        e.noted_spans_pause_for_tests(PIECE.as_millis() as u64);
        e.lane_dirty_for_tests(car);
        let left = |k: &Kit| -> usize {
            k.db.kv()
                .get("engine", &key)
                .unwrap()
                .map(|b| serde_json::from_slice::<Vec<(u64, u64)>>(&b).unwrap().len())
                .unwrap_or(0)
        };
        while left(&k) == SPANS as usize {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // (the Now may wait for the piece under way, a second, never for the backlog's dozen: the backlog still
        // going once the log shows says so)
        let took = sends_and_shows_within(&k, car, N, &|| left(&k) > 0, PIECE + NOW_WITHIN).await;
        eprintln!("the log showed {took:?} after it came, the backlog going on");
        e.noted_spans_pause_for_tests(0);
        e.idle().await;
        assert_eq!(left(&k), 0, "the backlog was not finished");
        assert_eq!(decoded(&e, car), N as usize + 1);
    });
}

/// Finding a new key's car fails once (a db read failing for a moment) while its later logs wait behind the first:
/// only that first log is let go, as it always was; the others are sent again and decoded.
#[test]
fn new_key_logs_kept_when_finding_its_car_fails_once() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 4, new_keys: NewKeys::NewCar, ..Options::default() });
        let e = k.engine.clone();
        // (the first log's look for its car takes long enough for the others to wait behind it)
        e.key_car_fail_for_tests(Some(500));
        let mut names = Vec::new();
        for i in 0..8 {
            names.push(send(&k, minute_of(KEY_B, VIN_B, i, Minute::Parked)).await);
        }
        e.idle().await;
        let car = k.db.car_for_key(KEY_B).unwrap().expect("a car for the key");
        let got = decoded_names(&e, car);
        for n in &names[1..] {
            assert!(got.contains(n), "the log {n} that waited behind the failure was lost: {got:?}");
        }
    });
}

/// More logs than the switch decodes under its hold come while it waits for the car (a job holds it): they are decoded
/// into the new history the car let go again, not under the switch's hold, and each is there once.
#[test]
fn logs_that_came_while_switch_waited_are_not_decoded_under_its_hold() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        let held = hold_car(&e, car);
        e.full_rebuild_hold_at(None);
        tokio::task::block_in_place(|| at_phase(&e, Phase::Switching, Some(SwitchStep::WaitingForLock)));
        let more = engine::full::CATCH_UP_HELD_MAX as u64 + 5;
        for i in N..N + more {
            send(&k, minute(i, Minute::Parked)).await;
        }
        held.release();
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(decoded(&e, car), (N + more) as usize);
        assert!(!samples_twice(&k, car, N + more), "a second twice in the new history");
        let locked = e.full_rebuild_locked_logs();
        assert!(
            locked <= engine::full::CATCH_UP_LAST as u64,
            "{locked} logs decoded under the switch's hold, the car held for them"
        );
    });
}

/// A catch-up paused in the middle of its pass (some of its logs decoded into the new history, their windows not
/// rebuilt yet), then started again: the new history goes in with no window left to rebuild.
#[test]
fn catch_up_paused_mid_pass_switches_no_window_unbuilt() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        let more = engine::full::CATCH_UP_LAST as u64 + 4;
        for i in N..N + more {
            send(&k, minute(i, Minute::Parked)).await;
        }
        idle_but_held_worker(&e).await;
        let paused = Arc::new(AtomicBool::new(false));
        let (p, pe) = (paused.clone(), e.clone());
        e.full_rebuild_catch_up_hook(Some(Arc::new(move |done| {
            if done == more - 2 && !p.swap(true, Ordering::SeqCst) {
                pe.full_rebuild_when(When::Pause).unwrap();
            }
            false
        })));
        // (what the new history has noted left to rebuild as it goes in, the car held)
        type Spans = Option<Vec<(u64, u64)>>;
        let noted: Arc<std::sync::Mutex<Spans>> = Arc::default();
        let (n, db) = (noted.clone(), k.db.clone());
        e.full_rebuild_since_seed_end_hook(Some(Arc::new(move || {
            let v = db.kv().get("engine", &format!("car/{car}/dirty")).unwrap();
            *n.lock().unwrap() = Some(v.map(|b| serde_json::from_slice(&b).unwrap()).unwrap_or_default());
        })));
        e.full_rebuild_hold_at(None);
        // (a paused run has no worker owed: `full_worker_alive` says none, never a worker gone)
        for _ in 0..60_000 {
            if paused.load(Ordering::SeqCst) && !e.full_rebuild_worker() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(paused.load(Ordering::SeqCst), "the catch-up never got that far");
        assert!(!e.full_rebuild_worker(), "the paused catch-up's worker went on");
        e.full_rebuild_catch_up_hook(None);
        e.full_rebuild_when(When::Now).unwrap();
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        let at_switch = noted.lock().unwrap().clone().expect("the switch's hook was not called");
        assert!(at_switch.is_empty(), "windows left to rebuild in the new history as it went in: {at_switch:?}");
        assert_eq!(decoded(&e, car), (N + more) as usize);
    });
}

/// A full rebuild's catch-up in two passes (logs keep coming during the first), then its switch's look under its hold:
/// the looks after the first are answered from what the judge's writes kept since it, never by a read of each key's
/// records whole (which, for a key too big to keep in memory, holds the key from its new uploads, and at the switch
/// the car too).
#[test]
fn catch_up_passes_and_the_switch_look_read_the_keys_whole_once() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        let more = engine::full::CATCH_UP_LAST as u64 + 4;
        for i in N..N + more {
            send(&k, minute(i, Minute::Parked)).await;
        }
        idle_but_held_worker(&e).await;
        // (held at the first pass's first log, after its look: the whole reads counted then; more logs come
        // meanwhile, for a second pass)
        let (in_hook, go) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let after_first = Arc::new(AtomicU64::new(u64::MAX));
        let (h, g, a, je) = (in_hook.clone(), go.clone(), after_first.clone(), e.clone());
        e.full_rebuild_catch_up_hook(Some(Arc::new(move |_| {
            if !h.swap(true, Ordering::SeqCst) {
                a.store(je.judge().judged_since_reads(), Ordering::SeqCst);
                while !g.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            false
        })));
        // (the whole reads as the new history goes in: after the switch's look under its hold)
        let at_switch = Arc::new(AtomicU64::new(u64::MAX));
        let (s, se) = (at_switch.clone(), e.clone());
        e.full_rebuild_since_seed_end_hook(Some(Arc::new(move || {
            s.store(se.judge().judged_since_reads(), Ordering::SeqCst);
        })));
        e.full_rebuild_hold_at(None);
        while !in_hook.load(Ordering::SeqCst) {
            assert!(e.full_rebuild_status().unwrap().unwrap().running(), "the run ended before its catch-up");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        for i in N + more..N + 2 * more {
            send(&k, minute(i, Minute::Parked)).await;
        }
        go.store(true, Ordering::SeqCst);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        e.full_rebuild_catch_up_hook(None);
        e.full_rebuild_since_seed_end_hook(None);
        let (first, switch) = (after_first.load(Ordering::SeqCst), at_switch.load(Ordering::SeqCst));
        assert_ne!(switch, u64::MAX, "the switch's hook was not called");
        // (one at most beside the catch-up's: a look at the timeline's arriving logs, from further back, may come)
        assert!(
            switch.saturating_sub(first) <= 1,
            "{} whole reads of the keys after the first pass's look (second pass, the last look, the switch's)",
            switch.saturating_sub(first)
        );
        assert_eq!(decoded(&e, car), (N + 2 * more) as usize);
        assert!(!samples_twice(&k, car, N + 2 * more), "a second twice in the new history");
    });
}

/// The car's key is paired while a full rebuild of it works out its days (a signed log comes, and its unsigned logs
/// are judged again: they fail now): the new history goes in with them as the judge holds them now, left out, not as
/// they were decoded before it, although it has a record of each.
#[test]
fn logs_judged_again_during_a_full_rebuild_go_in_as_judged_now() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let first: Vec<String> = (0..N).map(|i| minute(i, what_of(i)).0).collect();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        let (name, log, side) = minute(N, Minute::Parked);
        let mut side: serde_json::Value = serde_json::from_slice(&side).unwrap();
        side["integrity"] = synth::Signer::from_seed(b"made-up rebuild signer").sign(KEY, &name, &log);
        upload_with(&k, &k.judge, &name, &log).await;
        upload_with(&k, &k.judge, &format!("{name}.json"), &serde_json::to_vec(&side).unwrap()).await;
        k.judge.rejudge_all(KEY).await.unwrap();
        let book = k.judge.book(KEY).await;
        assert!(first.iter().all(|n| book.logs.get(n).is_some_and(|r| !r.usable())), "the unsigned logs still pass");
        idle_but_held_worker(&e).await;
        // (the new history's decoded logs as it goes in, the car held: before the look at the car's logs after it)
        let at_switch: Arc<std::sync::Mutex<Option<Vec<String>>>> = Arc::default();
        let (s, se) = (at_switch.clone(), e.clone());
        e.full_rebuild_since_seed_end_hook(Some(Arc::new(move || {
            let logs = query::system::logs(&se, car, &Period::all(), &Paging::first(500)).unwrap().body.items;
            *s.lock().unwrap() = Some(logs.into_iter().filter(|l| l.decoded == "decoded").map(|l| l.name).collect());
        })));
        e.full_rebuild_hold_at(None);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        e.full_rebuild_since_seed_end_hook(None);
        let got = at_switch.lock().unwrap().clone().expect("the switch's hook was not called");
        let stale: Vec<&String> = first.iter().filter(|n| got.contains(n)).collect();
        assert!(stale.is_empty(), "logs that fail now went in decoded as before: {stale:?}");
        assert!(!decoded_names(&e, car).iter().any(|n| first.contains(n)), "and stay so after it");
    });
}

/// A new key's car is not found for a moment while its logs keep coming (some told just as the failure ends): every
/// log after the one let go reaches the car's lane in the order told, never a later one before an earlier one.
#[test]
fn new_key_logs_keep_their_order_when_finding_its_car_fails_once() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 4, new_keys: NewKeys::NewCar, ..Options::default() });
        let e = k.engine.clone();
        e.lane_order_keep_for_tests(true);
        e.key_car_fail_for_tests(Some(300));
        let began = Instant::now();
        let mut names = Vec::new();
        for i in 0..16 {
            names.push(send(&k, minute_of(KEY_B, VIN_B, i, Minute::Parked)).await);
            // (spread out around the failure's end)
            if began.elapsed() > Duration::from_millis(200) {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }
        e.idle().await;
        assert!(k.db.car_for_key(KEY_B).unwrap().is_some(), "no car for the key");
        assert_eq!(e.lane_order_for_tests(), names[1..].to_vec(), "the logs reached the lane out of the order told");
    });
}

/// The timeline's look for logs that arrived and are not worked on yet, while more keep arriving (each judged log a
/// new look): it never copies the car's keys' whole books, and it still says they are arriving.
#[test]
fn arriving_looks_never_copy_the_keys_whole_books() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let held = hold_car(&e, car);
        // twelve minutes: more than a gap row's least
        for i in N..N + 12 {
            send(&k, minute(i, Minute::Parked)).await;
        }
        // (the first look may read the keys' records judged since once)
        assert_eq!(row_over(&e, car, N + 6), Some(("gap", Some("arriving"))));
        let (books, reads) = (e.judge().book_reads(), e.judge().judged_since_reads());
        for i in N + 12..N + 17 {
            send(&k, minute(i, Minute::Parked)).await;
            let row = row_over(&e, car, i - 6);
            assert_eq!(row, Some(("gap", Some("arriving"))), "minute {}: {row:?}", i - 6);
        }
        assert_eq!(e.judge().book_reads(), books, "a look copied a key's whole book");
        assert_eq!(e.judge().judged_since_reads(), reads, "a look read a key's records whole again");
        held.release();
        e.idle().await;
        assert_eq!(decoded(&e, car), N as usize + 17);
    });
}

/// A second key's logs (minutes `mins` from [`T0_MS`], parked) in the car, as an admin gives the key to it.
async fn second_key(k: &Kit, car: u32, mins: &[u64]) {
    for &i in mins {
        send(k, minute_of(KEY_B, VIN, i, Minute::Parked)).await;
    }
    k.engine.idle().await;
    if k.db.car_for_key(KEY_B).unwrap() != Some(car) {
        tokio::task::block_in_place(|| k.engine.assign_key(KEY_B, car)).unwrap();
        k.engine.idle().await;
    }
    assert_eq!(k.db.car_for_key(KEY_B).unwrap(), Some(car), "the second key is not the car's");
}

/// A CAN import's logs from the day before, stored through a judge that tells them as bulk; their names.
async fn import_old(k: &Kit, n: u64) -> Vec<String> {
    let bulk = Judge::new(k.store.clone()).on_judged(k.engine.bulk_listener());
    // (made before the first is stored: they are stored one right after the other)
    let made: Vec<_> = (0..n).map(|i| minute(i, Minute::Parked)).collect();
    let mut v = Vec::new();
    for (name, bytes, side) in made {
        let name = name.replace("20260101T", "20251231T");
        upload_with(k, &bulk, &name, &bytes).await;
        upload_with(k, &bulk, &format!("{name}.json"), &side).await;
        v.push(name);
    }
    v
}

/// A CAN import's backlog of the car's logs, which its lane drains one hold after the other (each log taking a while,
/// the car held), while a full rebuild of the car comes to its switch: the switch has the car between two of the
/// lane's holds, not once the whole backlog is done.
#[test]
fn switch_has_the_car_between_holds_of_a_lane_backlog() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        // (whether the car's lane still had logs when the switch had the car)
        let busy_at_switch: Arc<std::sync::Mutex<Option<bool>>> = Arc::default();
        let (b, be) = (busy_at_switch.clone(), e.clone());
        e.full_rebuild_since_seed_end_hook(Some(Arc::new(move || {
            *b.lock().unwrap() = Some(be.lane_busy_for_tests(car));
        })));
        // a backlog of 40 logs, each taking 600 ms in the lane: 24 s of it, from when the car is let go (held while
        // they are stored, so the lane begins on them only once all of them wait, however slow the machine)
        e.lane_log_pause_for_tests(600);
        let held = hold_car(&e, car);
        import_old(&k, 40).await;
        assert!(e.lane_busy_for_tests(car), "the lane's backlog is not waiting");
        held.release();
        e.full_rebuild_hold_at(None);
        let began = Instant::now();
        while busy_at_switch.lock().unwrap().is_none() {
            assert!(e.full_rebuild_status().unwrap().unwrap().running(), "the run ended before its switch");
            assert!(began.elapsed() < Duration::from_secs(90), "the switch never had the car");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let busy = busy_at_switch.lock().unwrap().unwrap();
        eprintln!("the switch had the car {:?} after the run went on", began.elapsed());
        e.lane_log_pause_for_tests(0);
        e.full_rebuild_since_seed_end_hook(None);
        assert!(busy, "the switch had the car only once the lane's whole backlog was done");
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
    });
}

/// A CAN import's logs of the car, each taking a while in its lane (the car held): a live log that comes while the
/// lane works on a run of them goes in after the one under way, not after the whole run.
#[test]
fn live_log_goes_before_the_rest_of_a_bulk_run() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.lane_log_pause_for_tests(500);
        // (the car held while they are stored: the lane's runs are full ones once it has the car)
        let held = hold_car(&e, car);
        let old = import_old(&k, 40).await;
        held.release();
        // (the lane at work on a run of them: its first run's logs done, the next under way)
        let began = Instant::now();
        while decoded_names(&e, car).iter().filter(|n| old.contains(n)).count() < 2 {
            assert!(began.elapsed() < Duration::from_secs(30), "the lane never worked on the imported logs");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let log = minute(N, Minute::Parked);
        let began = Instant::now();
        let name = send(&k, log).await;
        while !decoded_names(&e, car).contains(&name) {
            // (a run of 16 at 500 ms each is 8 s: the live log waits for the one under way and its own)
            assert!(
                began.elapsed() < Duration::from_secs(4),
                "the live log waited {:?} behind a run of imported logs",
                began.elapsed()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let done = decoded_names(&e, car).iter().filter(|n| old.contains(n)).count();
        eprintln!("the live log went in after {:?}, {done} of {} imported logs done", began.elapsed(), old.len());
        e.lane_log_pause_for_tests(0);
        e.idle().await;
        assert!(decoded_names(&e, car).contains(&name));
    });
}

/// An admin takes from the car a key with a long history (here twelve logs five days apart, each its own window: logs
/// a few hours apart are one window, one piece): what the key gave the car is rebuilt a piece at a time, and a new log
/// of the car's other key shows meanwhile, not after the whole of it. The taking is held after its first piece, the
/// car let go and the rest of its windows still noted, until the log has shown (a test's hold, never one of a set time
/// that runs out on a loaded machine before the log shows): the log must show while it is under way.
#[test]
fn log_shows_while_a_key_is_taken_from_its_car() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        const LOGS: u64 = 12;
        let mins: Vec<u64> = (1..=LOGS).map(|j| j * 5 * 1_440).collect();
        second_key(&k, car, &mins).await;
        assert_eq!(decoded(&e, car), (N + LOGS) as usize);
        let pieces = e.noted_spans_for_tests();
        // (the taking's own thread held after its first piece, the car let go, until the test lets it go; any other
        // build of noted windows, the lane's, goes on)
        let taker: Arc<std::sync::Mutex<Option<std::thread::ThreadId>>> = Arc::default();
        let (at_piece, go) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        e.noted_piece_hook_for_tests(Some(Arc::new({
            let (taker, at_piece, go) = (taker.clone(), at_piece.clone(), go.clone());
            move |_| {
                let mine = *taker.lock().unwrap() == Some(std::thread::current().id());
                if !mine || at_piece.swap(true, Ordering::SeqCst) {
                    return;
                }
                let waited = Instant::now();
                while !go.load(Ordering::SeqCst) && waited.elapsed() < Duration::from_secs(120) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        })));
        let done = Arc::new(AtomicBool::new(false));
        let taken = {
            let (e, done, taker) = (e.clone(), done.clone(), taker.clone());
            std::thread::spawn(move || {
                *taker.lock().unwrap() = Some(std::thread::current().id());
                let r = e.unassign_key(KEY_B);
                done.store(true, Ordering::SeqCst);
                r
            })
        };
        let began = Instant::now();
        while !at_piece.load(Ordering::SeqCst) {
            assert!(!done.load(Ordering::SeqCst), "the key was taken without a piece of its windows rebuilt");
            assert!(began.elapsed() < Duration::from_secs(60), "the taken key's windows were never built");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!noted_left(&k, car).0.is_empty(), "the key's windows were all rebuilt before the new log came");
        let took = sends_and_shows(&k, car, N, &|| !done.load(Ordering::SeqCst)).await;
        eprintln!(
            "the log showed {took:?} after it came, the key's windows still being rebuilt ({} of their pieces built)",
            e.noted_spans_for_tests() - pieces
        );
        e.noted_piece_hook_for_tests(None);
        go.store(true, Ordering::SeqCst);
        tokio::task::block_in_place(|| taken.join().unwrap()).unwrap();
        e.idle().await;
        assert_eq!(k.db.car_for_key(KEY_B).unwrap(), None);
        assert_eq!(decoded(&e, car), N as usize + 1, "the key's logs are still the car's");
        let left = k.db.kv().get("engine", &format!("car/{car}/dirty")).unwrap();
        let left: Vec<(u64, u64)> = left.map(|b| serde_json::from_slice(&b).unwrap()).unwrap_or_default();
        assert!(left.is_empty(), "windows left to rebuild: {left:?}");
        for &i in &mins {
            let (a, b) = (T0_MS + i * 60_000, T0_MS + (i + 1) * 60_000);
            let pts = k.db.read_points::<model::Sample>(car, model::Stream::Smo, a, b).unwrap();
            assert!(pts.is_empty(), "the key's samples of minute {i} are still the car's");
        }
    });
}

/// The judge holds one of the car's keys for long (as a judging of every log of it again does; the key read from its
/// files, held, as one too big to keep in memory is) just as a full rebuild's switch takes the car: the switch lets the
/// car go rather than wait for the key under its hold, and a new log of the car's other key goes in meanwhile.
#[test]
fn switch_lets_the_car_go_while_the_judge_holds_one_of_its_keys() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        second_key(&k, car, &[100, 101]).await;
        e.full_rebuild_switch_test(Some((SwitchStep::WaitingForLock, SwitchTest::Hold)));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        tokio::task::block_in_place(|| at_phase(&e, Phase::Switching, Some(SwitchStep::WaitingForLock)));
        // (the first key read from its files from now on, held)
        Judge::new(k.store.clone()).mirror_size(0).forget_mirrors_for_tests();
        let held = k.judge.hold_for_tests(KEY).await.unwrap();
        e.full_rebuild_switch_test(None);
        let began = Instant::now();
        // (minute 102's samples: the log decoded; the car's logs are not listed meanwhile, which reads every key)
        send(&k, minute_of(KEY_B, VIN, 102, Minute::Parked)).await;
        let (a, b) = (T0_MS + 102 * 60_000, T0_MS + 103 * 60_000);
        while k.db.read_points::<model::Sample>(car, model::Stream::Smo, a, b).unwrap().is_empty() {
            assert!(
                began.elapsed() < HISTORY_WITHIN,
                "the log waited {:?}: the switch held the car for the judge's key",
                began.elapsed()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(at(&e, Phase::Switching), "the switch went on without reading the key");
        drop(held);
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!(decoded(&e, car), N as usize + 3);
    });
}

/// A third logger's key (made up).
const KEY_C: &str = "cafef00d0099";
const VIN_C: &[u8; 17] = b"XP7YGCEK0RB000099";

/// Whether the car's lock is held by the stored API data's build (tests below).
fn api_holds(e: &Engine, car: u32) -> bool {
    e.car_holder_for_tests(car).is_some_and(|h| h.contains("stored API data"))
}

/// The car's windows noted to rebuild, and whether keys taken from it leave samples or entries to take out.
fn noted_left(k: &Kit, car: u32) -> (Vec<(u64, u64)>, bool, bool) {
    let kv = k.db.kv();
    let dirty = kv.get("engine", &format!("car/{car}/dirty")).unwrap();
    let dirty: Vec<(u64, u64)> = dirty.map(|b| serde_json::from_slice(&b).unwrap()).unwrap_or_default();
    let dropped = kv.get("engine", &format!("car/{car}/key_samples")).unwrap().is_some();
    let keys = kv.get("engine", &format!("car/{car}/dropped_keys")).unwrap().is_some();
    (dirty, dropped, keys)
}

/// Drives of `key` (in the car `vin`) at minutes `mins`, given to `car`.
async fn key_drives(k: &Kit, car: u32, key: &str, vin: &[u8; 17], mins: &[u64]) {
    for &i in mins {
        send(k, minute_of(key, vin, i, Minute::Drive)).await;
    }
    k.engine.idle().await;
    if k.db.car_for_key(key).unwrap() != Some(car) {
        tokio::task::block_in_place(|| k.engine.assign_key(key, car)).unwrap();
        k.engine.idle().await;
    }
    assert_eq!(k.db.car_for_key(key).unwrap(), Some(car), "the key {key} is not the car's");
}

/// Asserts nothing of a key taken from the car is left at minutes `mins`: no samples, no drive.
fn nothing_left_at(e: &Engine, k: &Kit, car: u32, mins: &[u64]) {
    for &i in mins {
        let (a, b) = (T0_MS + i * 60_000, T0_MS + (i + 1) * 60_000);
        let pts = k.db.read_points::<model::Sample>(car, model::Stream::Smo, a, b).unwrap();
        assert!(pts.is_empty(), "the taken key's samples of minute {i} are still the car's");
        let row = row_over(e, car, i);
        assert_ne!(row.map(|r| r.0), Some("drive"), "minute {i}: the taken key's drive is still the car's: {row:?}");
    }
}

/// An admin moves a key to another car while its car is in a long job that lets the car go and takes it again at
/// once between its steps (the lock is not fair): the key is the other car's at once, its new log shows there within
/// seconds, and a new logger's first log gets a car meanwhile; none of it waits for the job's end, nor for the
/// taking out of what the key gave its old car (its logs worked on in the new car from the first, so the new log's
/// minute shows after their drives there).
#[test]
fn key_moved_off_a_busy_car_never_waits_for_its_job() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, new_keys: NewKeys::NewCar, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        for i in 0..3 {
            send(&k, minute_of(KEY_B, VIN_B, i, Minute::Parked)).await;
        }
        k.engine.idle().await;
        let car_b = k.db.car_for_key(KEY_B).unwrap().expect("a car for the second key");
        assert_ne!(car, car_b);
        let e = k.engine.clone();
        // (a job on the car until the test ends it)
        let stop_job = Arc::new(AtomicBool::new(false));
        let job = {
            let (e, stop) = (e.clone(), stop_job.clone());
            std::thread::spawn(move || {
                e.hold_car_steps_while_for_tests(car, Duration::from_millis(200), || !stop.load(Ordering::SeqCst))
            })
        };
        while !e.car_lock_held_for_tests(car) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // (taking the key's samples out of the car it leaves takes long: the car it goes to never waits for that)
        e.drop_samples_pause_for_tests(9_000);
        let began = Instant::now();
        let moved = {
            let e = e.clone();
            std::thread::spawn(move || e.assign_key(KEY, car_b))
        };
        while k.db.car_for_key(KEY).unwrap() != Some(car_b) {
            assert!(began.elapsed() < Duration::from_secs(2), "the key waited {:?} for its car's job", began.elapsed());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let took = sends_and_shows(&k, car_b, N, &|| !job.is_finished()).await;
        eprintln!("the moved key's log showed {took:?} after it came, its old car's job going on");
        let began = Instant::now();
        send(&k, minute_of(KEY_C, VIN_C, 0, Minute::Drive)).await;
        while k.db.car_for_key(KEY_C).unwrap().is_none() {
            assert!(began.elapsed() < HISTORY_WITHIN, "a new logger's log waited {:?}", began.elapsed());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!job.is_finished(), "the job ended before the test let it go");
        e.drop_samples_pause_for_tests(0);
        stop_job.store(true, Ordering::SeqCst);
        tokio::task::block_in_place(|| job.join().unwrap());
        tokio::task::block_in_place(|| moved.join().unwrap()).unwrap();
        e.idle().await;
        assert_eq!(decoded(&e, car), 0, "the moved key's logs are still its old car's");
        let (dirty, dropped, keys) = noted_left(&k, car);
        assert!(dirty.is_empty() && !dropped && !keys, "left to do: {dirty:?}, samples {dropped}, keys {keys}");
    });
}

/// Two keys taken from one car at once, each with drives in two stretches (the car let go between the spans of
/// samples written again): nothing of either is left, not a sample nor a drive. A rebuild of the car's noted windows
/// run by one of them never builds the other's windows from the samples it gave before they are written again.
#[test]
fn two_keys_taken_from_a_car_at_once_leave_nothing_of_theirs() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let (b_mins, c_mins) = ([200, 201, 300, 301], [400, 401, 500, 501]);
        key_drives(&k, car, KEY_B, VIN, &b_mins).await;
        key_drives(&k, car, KEY_C, VIN, &c_mins).await;
        for i in [200, 300, 400, 500] {
            assert_eq!(row_over(&e, car, i).map(|r| r.0), Some("drive"), "minute {i} is no drive to take out");
        }
        e.drop_samples_pause_for_tests(500);
        let take = |key: &'static str| {
            let e = e.clone();
            std::thread::spawn(move || e.unassign_key(key))
        };
        let (b, c) = (take(KEY_B), take(KEY_C));
        tokio::task::block_in_place(|| b.join().unwrap()).unwrap();
        tokio::task::block_in_place(|| c.join().unwrap()).unwrap();
        e.drop_samples_pause_for_tests(0);
        e.idle().await;
        assert_eq!(k.db.car_for_key(KEY_B).unwrap(), None);
        assert_eq!(k.db.car_for_key(KEY_C).unwrap(), None);
        assert_eq!(decoded(&e, car), N as usize, "the taken keys' logs are still the car's");
        nothing_left_at(&e, &k, car, &b_mins);
        nothing_left_at(&e, &k, car, &c_mins);
        let (dirty, dropped, keys) = noted_left(&k, car);
        assert!(dirty.is_empty() && !dropped && !keys, "left to do: {dirty:?}, samples {dropped}, keys {keys}");
    });
}

/// A key taken from its car, its samples' writing again stopped part way (as a crash would): the next start carries
/// it on, and nothing of the key is left.
#[test]
fn key_taken_from_its_car_carries_on_after_a_restart() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let mins = [200, 201, 300, 301];
        key_drives(&k, car, KEY_B, VIN, &mins).await;
        e.drop_samples_fail_for_tests();
        let r = tokio::task::block_in_place(|| e.unassign_key(KEY_B));
        assert!(r.is_err(), "the test's failure did not come");
        // (the server stops, as a crash would: the look a failure asks for a little later is the next start's)
        e.stopping();
        e.idle().await;
        let (_, dropped, _) = noted_left(&k, car);
        assert!(dropped, "nothing was left to do after the failure");
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        again.idle().await;
        assert_eq!(decoded(&again, car), N as usize, "the taken key's logs are still the car's");
        nothing_left_at(&again, &k, car, &mins);
        let (dirty, dropped, keys) = noted_left(&k, car);
        assert!(dirty.is_empty() && !dropped && !keys, "left to do: {dirty:?}, samples {dropped}, keys {keys}");
    });
}

/// The car's samples of the minutes [`send_all`] sent.
fn first_samples(k: &Kit, car: u32) -> usize {
    k.db.read_points::<model::Sample>(car, model::Stream::Smo, T0_MS, T0_MS + (N + 1) * 60_000).unwrap().len()
}

/// A key taken from its car while a full rebuild of the car works out its days, the taking out stopped part way (as by
/// a crash or an error) after its entries went, its samples and windows left: `look` (a restart's look at the car,
/// which leaves all else to the full rebuild's switch) or else the look the failure asks for a little later carries it
/// on now. The key's samples, drives and charges are gone within seconds, not at the switch, and nothing is left to do.
fn key_taken_during_full_rebuild_stopped_part_way(look: bool) {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        let (d, c) = drives_and_charges(&k, car);
        assert!(d > 0 && c > 0, "the key's logs gave the car drives and charges: {d} {c}");
        assert!(first_samples(&k, car) > 0);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        e.drop_key_crash_for_tests();
        let taken = Instant::now();
        assert!(tokio::task::block_in_place(|| e.unassign_key(KEY)).is_err(), "the made-up crash");
        assert!(first_samples(&k, car) > 0, "the crash came before the key's samples were taken out");
        let within = if look {
            tokio::task::block_in_place(|| e.reconcile_car_for_tests(car)).unwrap();
            // (the look itself took the samples out, the full rebuild still at its days)
            assert_eq!(first_samples(&k, car), 0, "the look left the taken key's samples in the car");
            HISTORY_WITHIN
        } else {
            // (the failure's look comes a few seconds later)
            HISTORY_WITHIN + Duration::from_secs(5)
        };
        loop {
            let (d, c) = drives_and_charges(&k, car);
            let s = first_samples(&k, car);
            let (dirty, dropped, keys) = noted_left(&k, car);
            if d == 0 && c == 0 && s == 0 && dirty.is_empty() && !dropped && !keys {
                break;
            }
            let took = taken.elapsed();
            assert!(
                took <= within,
                "after {took:?} the taken key's {d} drives, {c} charges and {s} samples are still shown; left to do: \
                 {dirty:?}, samples {dropped}, keys {keys}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(at(&e, Phase::Days), "the full rebuild's days ended before the key's history went");
        e.full_rebuild_hold_at(None);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        e.idle().await;
        assert_eq!(drives_and_charges(&k, car), (0, 0), "the new history has the taken key's drives or charges");
        assert_eq!(first_samples(&k, car), 0, "the new history has the taken key's samples");
    });
}

#[test]
fn key_taken_during_full_rebuild_and_a_restart_part_way_its_look_carries_it_on() {
    key_taken_during_full_rebuild_stopped_part_way(true);
}

#[test]
fn key_taken_during_full_rebuild_and_an_error_part_way_is_tried_again() {
    key_taken_during_full_rebuild_stopped_part_way(false);
}

/// Looks at a car while a full rebuild makes it, each failing to carry on the keys taken from it (a failure that
/// lasts, as a damaged record gives): each asks for a look a little later, but the car has one such look waiting at
/// most, however many fail (never a chain of looks every five seconds per failure, for hours); each next one waits
/// twice as long while the failure lasts, and a look that goes through starts the wait again from five seconds.
#[test]
fn looks_tried_again_after_a_lasting_failure_are_one_per_car_each_waiting_longer() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_hold_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_phase(&e, Phase::Days, None);
        e.look_fail_for_tests(true);
        let failures = e.stats().failures;
        let asked = Instant::now();
        for _ in 0..4 {
            tokio::task::block_in_place(|| e.reconcile_car_for_tests(car)).unwrap();
        }
        assert_eq!(e.stats().failures - failures, 4, "{:?}", e.stats().last_error);
        assert_eq!(e.look_retry_for_tests(car), Some((true, Duration::from_secs(10))), "more than one look waits");
        // one look five seconds later, failing again: one more waits, ten seconds
        tokio::time::sleep(Duration::from_millis(7_500).saturating_sub(asked.elapsed())).await;
        assert_eq!(e.stats().failures - failures, 5, "not one look tried again: {:?}", e.stats().last_error);
        assert_eq!(e.look_retry_for_tests(car), Some((true, Duration::from_secs(20))));
        // the failure over: a look that goes through, the one waiting still to come
        e.look_fail_for_tests(false);
        tokio::task::block_in_place(|| e.reconcile_car_for_tests(car)).unwrap();
        assert_eq!(e.stats().failures - failures, 5, "{:?}", e.stats().last_error);
        assert_eq!(e.look_retry_for_tests(car), Some((true, Duration::from_secs(5))));
        e.full_rebuild_hold_at(None);
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        // (the look waiting comes, goes through, and nothing is left)
        e.idle().await;
        assert_eq!(e.look_retry_for_tests(car), None);
        assert_eq!(e.stats().failures - failures, 5, "{:?}", e.stats().last_error);
    });
}

/// A look at a car with no full rebuild running fails to carry on the keys taken from it (a failure that lasts, as a
/// damaged record gives): it asks for a look a little later, and that look, failing again, asks for the next, each
/// waiting twice as long, never ending the chain after one try (the key's drives and positions would stay shown until
/// a restart); once the failure is over, the look waiting goes through and nothing is left waiting.
#[test]
fn a_look_tried_again_that_fails_with_no_full_rebuild_asks_for_the_next() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.look_fail_for_tests(true);
        let failures = e.stats().failures;
        let asked = Instant::now();
        assert!(tokio::task::block_in_place(|| e.reconcile_car_for_tests(car)).is_err(), "the test's failure");
        assert_eq!(e.look_retry_for_tests(car), Some((true, Duration::from_secs(10))), "no look asked for again");
        // the look five seconds later fails again: it asks for the next, ten seconds later
        tokio::time::sleep(Duration::from_millis(7_500).saturating_sub(asked.elapsed())).await;
        assert_eq!(e.stats().failures - failures, 1, "not one look tried again: {:?}", e.stats().last_error);
        assert_eq!(
            e.look_retry_for_tests(car),
            Some((true, Duration::from_secs(20))),
            "the look tried again failed and asked for none after it"
        );
        // and that one, failing again, the next, twenty seconds later
        tokio::time::sleep(Duration::from_millis(17_500).saturating_sub(asked.elapsed())).await;
        assert_eq!(e.stats().failures - failures, 2, "{:?}", e.stats().last_error);
        assert_eq!(e.look_retry_for_tests(car), Some((true, Duration::from_secs(40))));
        // the failure over: the look waiting goes through, and nothing is left waiting
        e.look_fail_for_tests(false);
        e.idle().await;
        assert_eq!(e.look_retry_for_tests(car), None);
        assert_eq!(e.stats().failures - failures, 2, "{:?}", e.stats().last_error);
    });
}

/// A look at a car with no full rebuild running whose rebuilding of the windows that noted fails (a failure that
/// lasts): it asks for a look a little later, and that look, failing again, asks for the next, each waiting twice as
/// long while the failure lasts; once the failure is over, the look waiting goes through, nothing is left waiting, and
/// the wait begins again at its first.
#[test]
fn a_look_whose_rebuilding_of_the_noted_windows_fails_asks_for_the_next_each_waiting_longer() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.rebuild_fail_for_tests(true);
        let failures = e.stats().failures;
        let asked = Instant::now();
        assert!(tokio::task::block_in_place(|| e.reconcile_car_for_tests(car)).is_err(), "the test's failure");
        assert_eq!(e.look_retry_for_tests(car), Some((true, Duration::from_secs(10))), "no look asked for again");
        tokio::time::sleep(Duration::from_millis(7_500).saturating_sub(asked.elapsed())).await;
        assert_eq!(e.stats().failures - failures, 1, "not one look tried again: {:?}", e.stats().last_error);
        assert_eq!(
            e.look_retry_for_tests(car),
            Some((true, Duration::from_secs(20))),
            "the look tried again failed and asked for none after it"
        );
        tokio::time::sleep(Duration::from_millis(17_500).saturating_sub(asked.elapsed())).await;
        assert_eq!(e.stats().failures - failures, 2, "{:?}", e.stats().last_error);
        assert_eq!(e.look_retry_for_tests(car), Some((true, Duration::from_secs(40))));
        // the failure over: the look waiting goes through, nothing is left waiting, and the wait begins anew
        e.rebuild_fail_for_tests(false);
        e.idle().await;
        assert_eq!(e.look_retry_for_tests(car), None);
        assert_eq!(e.stats().failures - failures, 2, "{:?}", e.stats().last_error);
        e.rebuild_fail_for_tests(true);
        assert!(tokio::task::block_in_place(|| e.reconcile_car_for_tests(car)).is_err(), "the test's failure");
        assert_eq!(
            e.look_retry_for_tests(car),
            Some((true, Duration::from_secs(10))),
            "the wait did not begin again after the failure was over"
        );
        e.rebuild_fail_for_tests(false);
        e.idle().await;
    });
}

/// A build of the car's stored API data whose piece takes long (here one that would take ten minutes, the car held)
/// and no full rebuild: a new log that comes meanwhile has the car, the piece given up unwritten and begun again
/// after it; the API data is built in all the same.
#[test]
fn noted_piece_gives_way_to_a_new_log() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let span = vec![(T0_MS.saturating_sub(86_400_000), u64::MAX)];
        k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &serde_json::to_vec(&span).unwrap()).unwrap();
        e.noted_piece_pause_for_tests(600_000);
        e.api_build_for_tests(car);
        let began = Instant::now();
        while !api_holds(&e, car) {
            assert!(began.elapsed() < Duration::from_secs(10), "the API build never took the car");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let took = sends_and_shows(&k, car, N, &|| true).await;
        eprintln!("the log showed {took:?} after it came, the API build's piece under way");
        assert!(e.noted_live_given_up_for_tests() > 0, "the piece was never given up for the new log");
        e.noted_piece_pause_for_tests(0);
        e.idle().await;
        assert_eq!(decoded(&e, car), N as usize + 1);
        let left = k.db.kv().get("engine", &format!("car/{car}/api_dirty")).unwrap();
        let left: Vec<(u64, u64)> = left.map(|b| serde_json::from_slice(&b).unwrap()).unwrap_or_default();
        assert!(left.is_empty(), "the API data was not built in: {left:?}");
    });
}

/// A whole rebuild of the car that gives each log its own window (as one beside an API's data does, the first window
/// running on to the newest of it), that window taking long (here ten minutes, the car held): a new log has the car
/// meanwhile, the window given up unwritten and rebuilt after it. The job rebuilds the car from its third minute on:
/// the timeline's stretches start at a drive or charge, so a job over the whole history, which clears them all and
/// is held here at its first log's window, would leave the car no timeline at all to show the new log in, whatever
/// the log's own work; the drive of the first two minutes is kept, and the new log's minute must show after it.
#[test]
fn log_shows_beside_a_long_window_of_a_rebuild_job() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, window_batch: 1, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.noted_piece_pause_for_tests(600_000);
        let scope = engine::Scope { from_ms: Some(T0_MS + 2 * 60_000), ..engine::Scope::car(car) };
        tokio::task::block_in_place(|| e.rebuild(scope)).unwrap();
        let window = |e: &Engine| e.car_holder_for_tests(car).is_some_and(|h| h.contains("windows its logs left"));
        let began = Instant::now();
        while !window(&e) {
            assert!(began.elapsed() < Duration::from_secs(10), "the job's window never took the car");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let took = sends_and_shows(&k, car, N, &|| true).await;
        eprintln!("the log showed {took:?} after it came, the job's window under way");
        assert!(e.noted_live_given_up_for_tests() > 0, "the window was never given up for the new log");
        e.noted_piece_pause_for_tests(0);
        e.idle().await;
        assert_eq!(decoded(&e, car), N as usize + 1);
        let (dirty, _, _) = noted_left(&k, car);
        assert!(dirty.is_empty(), "windows left to rebuild: {dirty:?}");
    });
}

/// A small parked log of minute `i` (from [`T0_MS`]) of the car's logger: a frame set every 5 s (quick to make and to
/// decode, for a backlog of hundreds).
fn small_minute(i: u64) -> (String, Vec<u8>, Vec<u8>) {
    let start = T0_MS + i * 60_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    log += &frame(start + 8, &[("GTW_drivetrainType", 1.0), ("GTW_rightHandDrive", 0.0)]);
    for k in 0..12u64 {
        let t = start + 10 + k * 5_000;
        log += &frame(t, &[("DI_gear", 1.0)]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", 0.0)]);
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", 0.5)]);
        log += &frame(t + 3, &[("SOCUI292", 70.0)]);
        log += &frame(t + 4, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", LON), ("GPSAccuracy04F", 5.0)]);
    }
    let at = chrono::DateTime::from_timestamp_millis(start as i64).unwrap();
    let name = format!("{KEY}_{}Z_{}.log.xz", at.format("%Y%m%dT%H%M%S"), i + 1);
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut log.as_bytes(), &mut xz).unwrap();
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + 60_000,
        "closed_because": "rotate",
    });
    (name, xz, serde_json::to_vec(&side).unwrap())
}

/// Whether the car's history in use has decoded the log `name` of minute `i` (looked for around its minute).
fn has_decoded(e: &Engine, car: u32, name: &str, i: u64) -> bool {
    let start = T0_MS + i * 60_000;
    let around = Period::new(Some(start - 60_000), Some(start + 120_000));
    tokio::task::block_in_place(|| {
        query::system::logs(e, car, &around, &Paging::first(50))
            .unwrap()
            .body
            .items
            .iter()
            .any(|l| l.name == name && l.decoded == "decoded")
    })
}

/// A backlog of 500 live logs (a logger's history uploaded at once): the lane takes it a run at a time, so the work
/// counted waiting drops while the backlog drains (not only at its end), and a new live log that comes meanwhile goes
/// in before the next run of the backlog, not behind all of it.
#[test]
fn live_backlog_is_counted_down_and_lets_a_new_log_in_between_runs() {
    const BACKLOG: u64 = 500;
    const LIVE_RUN: u64 = 64;
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let logs: Vec<_> = (0..BACKLOG).map(|i| small_minute(N + 10 + i)).collect();
        let new_at = N + 10 + BACKLOG + 30;
        let new_log = small_minute(new_at);
        // each log's work takes a while (the car held), so the backlog still drains when the new log comes
        e.lane_log_pause_for_tests(10);
        // the car held while the backlog is uploaded: it waits in the lane whole
        let _unpause = OnDrop(|| e.lane_log_pause_for_tests(0));
        let held = hold_car(&e, car);
        for log in logs {
            send(&k, log).await;
        }
        let before = e.queued();
        assert!(before >= BACKLOG - 1, "{before} counted waiting of a backlog of {BACKLOG}");
        held.release();
        // the count drops run by run while the lane still has most of the backlog (not only at its end)
        let base = e.stats().logs_decoded;
        let began = Instant::now();
        while e.queued() + LIVE_RUN > before {
            assert!(began.elapsed() < Duration::from_secs(60), "the count never dropped");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let done = e.stats().logs_decoded - base;
        assert!(done < BACKLOG / 2, "the count dropped by a run only after {done} of the backlog's logs");
        assert!(e.lane_busy_for_tests(car), "the lane drained the backlog before the count dropped");
        // a new live log mid-backlog: decoded within a run of the backlog
        let decoded_before = e.stats().logs_decoded;
        let name = send(&k, new_log).await;
        let began = Instant::now();
        while !has_decoded(&e, car, &name, new_at) {
            assert!(began.elapsed() < Duration::from_secs(60), "the new log was never decoded");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let meanwhile = e.stats().logs_decoded - decoded_before;
        eprintln!("the new log went in after {meanwhile} logs, {} still counted waiting", e.queued());
        assert!(meanwhile <= LIVE_RUN + 1, "the new log waited for {meanwhile} logs of the backlog");
        assert!(e.lane_busy_for_tests(car), "the new log waited for the whole backlog");
        e.lane_log_pause_for_tests(0);
        e.idle().await;
        assert_eq!(e.stats().failures, 0);
        assert_eq!(e.queued(), 0);
    });
}

/// A burst of the fast path's lands while the car's lane is in the middle of a run of its backlog, more lanes going
/// than the burst's places: the lane's hold ends after the log under way and it gives its place back, the logs it did
/// not begin back in its lane and still counted, and it waits its turn; once the burst is over it takes them up again,
/// and every log of the backlog is in the history with nothing left counted.
#[test]
fn a_lane_run_over_the_burst_s_places_gives_its_place_back_mid_run_and_loses_no_log() {
    const BACKLOG: u64 = 40;
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let logs: Vec<_> = (0..BACKLOG).map(|i| small_minute(N + 10 + i)).collect();
        let names: Vec<String> = logs.iter().map(|l| l.0.clone()).collect();
        // (the logs the lane works on, counted on its thread)
        let worked = Arc::new(AtomicU64::new(0));
        {
            let worked = worked.clone();
            e.lane_log_hook_for_tests(Some(Arc::new(move |_| {
                worked.fetch_add(1, Ordering::SeqCst);
            })));
        }
        // 8 places while the fast path is quiet, 2 in a burst, both held by other runs: the car's lane is a third
        e.lane_slots_for_tests(8);
        let places = e.lane_places_held_for_tests(2);
        e.lane_log_pause_for_tests(20);
        e.lane_hold_budget_for_tests(100);
        let held = hold_car(&e, car);
        for log in logs {
            send(&k, log).await;
        }
        held.release();
        // the lane in the middle of its run: a burst lands
        let began = Instant::now();
        while worked.load(Ordering::SeqCst) < 2 {
            assert!(began.elapsed() < Duration::from_secs(60), "the lane never began: {:?}", e.lane_stats());
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        e.live_burst_for_tests(Some(true));
        let began = Instant::now();
        loop {
            let st = e.lane_stats();
            if st.given_back >= 1 && st.waiting >= 1 {
                assert_eq!((st.running, st.burst), (2, true), "{st:?}");
                break;
            }
            assert!(began.elapsed() < Duration::from_secs(60), "the lane never gave its place back: {st:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // while the burst lasts the lane begins no further log, and those it did not begin are still counted
        let done = worked.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(worked.load(Ordering::SeqCst), done, "the lane went on in the burst");
        assert!(done < BACKLOG, "the lane did its whole run before the burst");
        assert!(e.queued() >= BACKLOG - done, "{} counted of {} logs left", e.queued(), BACKLOG - done);
        // the burst over: the lane takes them up again
        e.live_burst_for_tests(None);
        e.lane_log_pause_for_tests(0);
        e.lane_hold_budget_for_tests(0);
        e.idle().await;
        e.lane_log_hook_for_tests(None);
        assert_eq!(e.stats().failures, 0);
        assert_eq!(e.queued(), 0);
        for (i, name) in names.iter().enumerate() {
            assert!(has_decoded(&e, car, name, N + 10 + i as u64), "the backlog's log {name} is not in the history");
        }
        assert_eq!(e.lane_stats().running, 2);
        drop(places);
        assert_eq!(e.lane_stats().running, 0, "a place counted off twice or never");
    });
}

/// A backlog streaming in while the lane works (a logger's history uploaded log by log, faster than the lane takes
/// it), the car's new log sent in the middle of the stream: it is decoded within one run of the lane, not behind the
/// backlog that came before it (split into runs or not yet) nor the backlog that comes after it.
#[test]
fn a_new_log_amid_a_streaming_backlog_is_decoded_within_a_run() {
    const BEFORE: u64 = 300;
    const AFTER: u64 = 300;
    const LIVE_RUN: u64 = 64;
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let mut logs = (0..BEFORE + AFTER).map(|i| small_minute(N + 10 + i));
        let new_at = N + 10 + BEFORE + AFTER + 30;
        // each log's work takes a while (the car held), so the stream outruns the lane
        e.lane_log_pause_for_tests(30);
        for log in logs.by_ref().take(BEFORE as usize) {
            send(&k, log).await;
        }
        let piled = e.queued();
        assert!(piled > 2 * LIVE_RUN, "only {piled} waiting: the stream did not outrun the lane");
        assert!(e.lane_busy_for_tests(car), "the lane drained the stream as it came");
        let decoded_before = e.stats().logs_decoded;
        let name = send(&k, small_minute(new_at)).await;
        let began = Instant::now();
        // the stream goes on meanwhile
        let mut meanwhile = None;
        for log in logs {
            send(&k, log).await;
            if meanwhile.is_none() && has_decoded(&e, car, &name, new_at) {
                meanwhile = Some((e.stats().logs_decoded - decoded_before, e.lane_busy_for_tests(car)));
            }
        }
        let (meanwhile, busy) = match meanwhile {
            Some(m) => m,
            None => loop {
                if has_decoded(&e, car, &name, new_at) {
                    break (e.stats().logs_decoded - decoded_before, e.lane_busy_for_tests(car));
                }
                assert!(began.elapsed() < Duration::from_secs(60), "the new log was never decoded");
                tokio::time::sleep(Duration::from_millis(10)).await;
            },
        };
        eprintln!(
            "the new log went in after {meanwhile} logs ({piled} waiting when it came), {} still counted waiting",
            e.queued()
        );
        assert!(meanwhile <= LIVE_RUN + 1, "the new log waited for {meanwhile} logs of the backlog");
        assert!(busy, "the new log waited for the whole backlog");
        e.lane_log_pause_for_tests(0);
        e.idle().await;
        assert_eq!(e.stats().failures, 0);
        assert_eq!(e.queued(), 0);
        // the whole backlog and the new log are in the history, whatever the order they went in
        for i in (0..BEFORE + AFTER).step_by(37) {
            let (n, _, _) = small_minute(N + 10 + i);
            assert!(has_decoded(&e, car, &n, N + 10 + i), "the backlog's log {n} is not in the history");
        }
    });
}

/// Minute `i` of the logger [`KEY`] in another car (its frames name a VIN another than [`VIN`]'s, so it is left out
/// as `other_vin`), its sidecar claiming two and a half minutes.
fn other_car_minute(i: u64) -> (String, Vec<u8>, Vec<u8>) {
    let (name, log, side) = minute_of(KEY, b"XP7YGCEK0RC000043", i, Minute::Drive);
    let mut side: serde_json::Value = serde_json::from_slice(&side).unwrap();
    side["end_wall_ms"] = serde_json::json!(T0_MS + i * 60_000 + 150_000);
    (name, log, serde_json::to_vec(&side).unwrap())
}

/// Every stored record of the car's history that its logs make: its days' records (each log's entry but when it was
/// worked on, and the timeline's cut points), its counts and bounds, its logs as listed, its SMO samples, its
/// timeline, states, drives and charges.
fn stored(k: &Kit, car: u32) -> Vec<(String, serde_json::Value)> {
    let mut out = Vec::new();
    let mut keys: Vec<String> =
        k.db.kv().keys("engine").unwrap().into_iter().filter(|x| x.starts_with(&format!("car/{car}/day/"))).collect();
    keys.sort();
    for key in keys {
        let mut v: serde_json::Value =
            serde_json::from_slice(&k.db.kv().get("engine", &key).unwrap().unwrap()).unwrap();
        if let Some(logs) = v["logs"].as_object_mut() {
            for e in logs.values_mut() {
                e.as_object_mut().unwrap().remove("done_ms");
            }
        }
        out.push((key, v));
    }
    let meta: serde_json::Value =
        serde_json::from_slice(&k.db.kv().get("engine", &format!("car/{car}")).unwrap().unwrap()).unwrap();
    for f in ["days", "first_ms", "newest_ms", "decoded", "holes", "holes_by"] {
        out.push((format!("meta.{f}"), meta[f].clone()));
    }
    let e = &k.engine;
    tokio::task::block_in_place(|| {
        let logs = query::system::logs(e, car, &Period::all(), &Paging::first(500)).unwrap().body.items;
        let logs = logs
            .iter()
            .map(|l| serde_json::json!([l.name, l.decoded, l.samples, l.data_from_ms, l.data_to_ms]))
            .collect::<Vec<_>>();
        out.push(("logs".into(), serde_json::Value::Array(logs)));
        let pts = k.db.read_points::<model::Sample>(car, model::Stream::Smo, 0, u64::MAX / 2).unwrap();
        out.push(("smo".into(), serde_json::to_value(&pts).unwrap()));
        let mut rows = serde_json::to_value(
            query::timeline::timeline(e, car, &Default::default(), &Paging::first(500)).unwrap().body.items,
        )
        .unwrap();
        // (the row still going ends at now, which moves)
        if let Some(a) = rows.as_array_mut() {
            a.retain(|r| r["end_ms"].is_u64());
        }
        out.push(("timeline".into(), rows));
        let states = query::timeline::states(e, car, &Period::all(), &Paging::first(500)).unwrap().body.items;
        let states = states.iter().map(|s| serde_json::json!([s.state, s.start_ms, s.end_ms])).collect::<Vec<_>>();
        out.push(("states".into(), serde_json::Value::Array(states)));
        let drives = query::drives::drives(e, car, &Default::default(), &Paging::first(500)).unwrap().body;
        out.push(("drives".into(), serde_json::to_value(drives).unwrap()));
        let charges = query::charges::charges(e, &[car], &Default::default(), &Paging::first(500)).unwrap();
        out.push(("charges".into(), serde_json::to_value(charges).unwrap()));
    });
    out
}

/// A logger's backlog uploaded behind its new logs, new logs coming between the backlog's (the lane works on the new
/// ones first), some of both left out with a sidecar that claims more than their minute: the car's history is the one
/// a full rebuild of the same logs, which works on them oldest first, makes, record for record.
#[test]
fn a_backlog_worked_on_behind_new_logs_stores_what_a_full_rebuild_does() {
    rt().block_on(async {
        let k = kit();
        for i in 0..6 {
            send(&k, minute(i, what_of(i))).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // (each log's work takes a while, so logs pile up and the lane picks the new ones out of them)
        e.lane_log_pause_for_tests(10);
        send(&k, minute(40, Minute::Parked)).await;
        let fresh = [41u64, 42, 43, 44];
        for (n, i) in (10u64..=25).enumerate() {
            let log = if i == 12 || i == 19 { other_car_minute(i) } else { minute(i, Minute::Parked) };
            send(&k, log).await;
            if n % 4 == 3 {
                let f = fresh[n / 4];
                send(&k, if f == 43 { other_car_minute(f) } else { minute(f, Minute::Parked) }).await;
            }
        }
        e.lane_log_pause_for_tests(0);
        e.idle().await;
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        let live = stored(&k, car);
        let left_out = live.iter().find(|(x, _)| x == "meta.holes").map(|(_, v)| v.clone());
        assert_eq!(left_out, Some(serde_json::json!(3)), "the other car's logs are left out");

        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        assert_eq!(full_done(&e).await.status, FullStatus::Done);
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        let rebuilt = stored(&k, car);
        let keys = |s: &[(String, serde_json::Value)]| s.iter().map(|(x, _)| x.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&live), keys(&rebuilt));
        for ((key, a), (_, b)) in live.iter().zip(&rebuilt) {
            assert_eq!(a, b, "{key} differs from a full rebuild's");
        }
    });
}

/// The car's store held by a thread of its own, as one long write or read of a build holds it, until the hold
/// returned is let go ([`CarHeld::release`], or its drop); returns once the store is held.
fn hold_store(k: &Kit, car: u32) -> CarHeld {
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (held, is_held) = std::sync::mpsc::channel::<()>();
    let thread = {
        let db = k.db.clone();
        std::thread::spawn(move || {
            db.with_car_store_held_for_tests(car, move || {
                held.send(()).unwrap();
                let _ = wait.recv();
            });
        })
    };
    tokio::task::block_in_place(|| is_held.recv()).expect("the car's store was never held");
    CarHeld { go: Some(go), thread: Some(thread) }
}

/// The car's timeline rows (kind, start, end, gap word), as a page lists them.
fn rows(e: &Engine, car: u32) -> Vec<(&'static str, u64, Option<u64>, Option<&'static str>)> {
    tokio::task::block_in_place(|| {
        query::timeline::timeline(e, car, &Default::default(), &Paging::first(500))
            .unwrap()
            .body
            .items
            .into_iter()
            .map(|r| (r.kind, r.start_ms, r.end_ms, r.gap_reason))
            .collect()
    })
}

/// The soak's stall: a long job held the car's lock and its store (a long build of stored API data, writing and
/// reading the car's days), and the car's new logs' Now, on the live stream and on `/now`, waited behind it for half a
/// minute. Each new log's Now is stored, sent and read within a second however long both stay held, and once they
/// are let go its history is the one a run with no holds makes.
#[test]
fn log_now_within_a_second_while_long_work_holds_the_car_and_its_store() {
    const WITHIN: Duration = HELD_WITHIN;
    const MORE: u64 = 3;
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let mut rx = e.subscribe();
        // (a first Now sent and read, as the Overview has one before)
        let first = query::now::shown_view_live(&e, car).unwrap().at_ms;
        assert!(first.is_some());
        let car_held = hold_car(&e, car);
        let store_held = hold_store(&k, car);
        for i in N..N + MORE {
            let began = Instant::now();
            let name = send(&k, minute(i, Minute::Parked)).await;
            let start = T0_MS + i * 60_000;
            // stored
            while now_at(&k, car).is_none_or(|t| t < start) {
                assert!(began.elapsed() <= WITHIN, "minute {i}'s Now was not stored within {WITHIN:?}");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let stored_in = began.elapsed();
            // sent on the live stream
            loop {
                match rx.try_recv() {
                    Ok(engine::Event::Now { car: c, now, .. }) if c == car && now.at_ms.is_some_and(|t| t >= start) => {
                        break;
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(_) => {
                        assert!(began.elapsed() <= WITHIN, "minute {i}'s Now was not sent within {WITHIN:?}");
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }
            }
            let sent_in = began.elapsed();
            // and read as a page reads it
            let shown = tokio::task::block_in_place(|| query::now::shown_view_live(&e, car).unwrap());
            assert!(shown.at_ms.is_some_and(|t| t >= start), "minute {i}'s Now not on the page");
            let took = began.elapsed();
            assert!(took <= WITHIN, "minute {i}'s Now took {took:?} (within {WITHIN:?})");
            eprintln!(
                "minute {i} ({name}), car and store held: its Now stored {stored_in:?}, sent {sent_in:?}, read {took:?} \
                 after it came"
            );
        }
        assert!(e.live_stats().kept_reads > 0, "{:?}", e.live_stats());
        store_held.release();
        car_held.release();
        e.idle().await;
        for i in N..N + MORE {
            assert!(shows(&e, car, &minute(i, Minute::Parked).0, i), "minute {i} not in the history");
        }
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        assert_eq!(e.live_stats().failed, 0, "{:?}", e.live_stats());
        // the same history as a run with no holds
        let r = kit();
        send_all(&r).await;
        for i in N..N + MORE {
            send(&r, minute(i, Minute::Parked)).await;
        }
        r.engine.idle().await;
        let rcar = the_car(&r);
        assert_eq!(rows(&e, car), rows(&r.engine, rcar));
        assert_eq!(stored(&k, car), stored(&r, rcar));
        assert_eq!(decoded(&e, car), (N + MORE) as usize);
    });
}

/// MQTT publishes the cars one after the other, each stored Now as it comes. While long work holds a car's store, the
/// car's Now on the live stream is sent again every second with what reads of the store gave before: those are no
/// stored Nows (MQTT would publish the car again each time, its reads of the store waiting for the hold, every other
/// car's publishing behind it), and MQTT's read of the held car (then of another car, as it takes them in turn) never
/// waits for the hold. Once the store is let go the car's Now goes out as a stored one, read in full.
#[test]
fn mqtt_publishing_never_waits_for_a_car_whose_store_long_work_holds() {
    const WITHIN: Duration = HELD_WITHIN;
    /// The held car's Now is watched until it was sent again this many times (about once a second), the other car's
    /// new Now stored meanwhile, ...
    const AGAIN: u32 = 3;
    /// ... for this long at most.
    const WATCH_MOST: Duration = Duration::from_secs(30);
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, new_keys: NewKeys::NewCar, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        // another car, a logger of its own
        for i in 0..3 {
            send(&k, minute_of(KEY_B, VIN_B, i, Minute::Parked)).await;
        }
        k.engine.idle().await;
        let other = k.db.car_for_key(KEY_B).unwrap().expect("a car for the other logger");
        assert_ne!(other, car);
        let e = k.engine.clone();
        let mut rx = e.subscribe();
        // (MQTT's read of a car's stored Now: whether there is one, whether the store was held, how long it took)
        let publish = |c: u32| {
            let began = Instant::now();
            let (now, reads) = tokio::task::block_in_place(|| query::now::published_now_live(&e, c).unwrap());
            let kept = reads.kept;
            (now.is_some(), kept, began.elapsed())
        };
        let car_held = hold_car(&e, car);
        let store_held = hold_store(&k, car);
        send(&k, minute(N, Minute::Parked)).await;
        let start = T0_MS + N * 60_000;
        let watching = Instant::now();
        // (the held car's Nows with the new log's values: stored ones, and ones sent again)
        let (mut stored_new, mut again) = (0u32, 0u32);
        let mut slowest = Duration::ZERO;
        let mut other_sent = false;
        while again < AGAIN || stored_new == 0 || now_at(&k, other).is_none_or(|t| t < start) {
            assert!(
                watching.elapsed() < WATCH_MOST,
                "in {WATCH_MOST:?} the held car's new Now went out {stored_new} times as a stored one, sent again \
                 {again} times; the other car's new Now stored: {}",
                now_at(&k, other).is_some_and(|t| t >= start)
            );
            let ev = match rx.try_recv() {
                Ok(ev) => ev,
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    continue;
                }
            };
            let engine::Event::Now { car: c, ref now, again: sent_again, .. } = ev else { continue };
            if c == car && now.at_ms.is_some_and(|t| t >= start) {
                if sent_again {
                    again += 1;
                } else if ev.stored_now_of() == Some(car) {
                    stored_new += 1;
                }
                // the other car's new log meanwhile: its Now as at any time
                if !other_sent {
                    other_sent = true;
                    send(&k, minute_of(KEY_B, VIN_B, N, Minute::Parked)).await;
                }
            }
            // as MQTT takes a stored Now: that car published, then the next (the other car; its store may be busy a
            // moment with its own new log's write, so whether its reads counted it held is looked at once all is done)
            if let Some(c) = ev.stored_now_of() {
                for (c, held) in [(c, c == car), (other, false)] {
                    let (some, _, took) = publish(c);
                    assert!(some, "car {c}: no stored Now");
                    assert!(took <= WITHIN, "car {c}'s stored Now took {took:?} to read for MQTT (store held: {held})");
                    slowest = slowest.max(took);
                }
            }
        }
        eprintln!(
            "store held {:?}: the car's new Now went out {stored_new} times as a stored one, sent again {again} \
             times; the slowest read for MQTT {slowest:?}",
            watching.elapsed()
        );
        // (sent again about once a second: none of them a stored Now)
        assert!(stored_new <= 2, "the held car's Now went out as a stored one {stored_new} times, {again} sent again");
        let (_, kept, took) = publish(car);
        assert!(kept, "the held car's store never counted as held for MQTT's read");
        assert!(took <= WITHIN, "the held car's stored Now took {took:?} to read for MQTT");
        // let go: the car's Now goes out as a stored one, and MQTT's read of it is whole
        store_held.release();
        car_held.release();
        let let_go = Instant::now();
        loop {
            match rx.try_recv() {
                Ok(ev) if ev.stored_now_of() == Some(car) => break,
                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => {
                    assert!(let_go.elapsed() <= Duration::from_secs(10), "no stored Now of the car once let go");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
        e.idle().await;
        let (_, kept, _) = publish(car);
        assert!(!kept, "the car's store, let go, still counted as held for MQTT's read");
        let (_, kept, _) = publish(other);
        assert!(!kept, "the other car's store counted as held for MQTT's read");
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        assert_eq!(e.live_stats().failed, 0, "{:?}", e.live_stats());
    });
}

/// A car's new log whose window reaches back days: the car's days of local TeslaMate history stored and not built into
/// its timeline yet (its build waits its turn), nothing built after its last CAN log. The car's lane no longer builds
/// such a window whole under its hold, which nothing stops (a soak's lane held its car a minute so, the car's live data
/// waiting): it leaves the window noted, and its next turns build it in slices, live work let in between them. The
/// history is the one built whole; each new log's Now is stored within a second of its upload, and no hold of the car by
/// its lane lasts much past a turn's budget (a piece of work started before the budget ran out ends it). Each build of
/// a window takes as long as its days of data ([`Engine::window_day_pause_for_tests`]), as a long history's does:
/// built whole, the lane's hold of the car for that window lasts well past that bound, so the bound tells the two
/// apart.
#[test]
fn a_new_log_s_long_window_is_built_in_slices_with_the_history_built_whole() {
    /// The most data the windows built under one hold of the car may hold, whoever holds it: a turn of the lane over
    /// a noted window, its budget (`LOCK_BUDGET`, 250 ms) ended by the first slice of a day or more (its pause, below),
    /// that slice and what was under way with it (measured 3.4 days: the window's first slice, from a day before the
    /// car's first data, and the next one). Counted in data, not time, so a loaded machine cannot fail it nor a fast
    /// one pass a window built whole (the days of history and more: 9 days measured).
    const HOLD_DATA_MOST_MS: u64 = 4 * DAY_MS;
    /// What a build of a window takes per whole day of data in it, the car held: a slice of about a day ends its
    /// lane's turn, the new log's window built whole holds the car over 2 s.
    const DAY_PAUSE_MS: u64 = 250;
    /// The days of local TeslaMate history stored between the car's first CAN logs and the new ones.
    const API_DAYS: u64 = 8;
    type Run = (u64, serde_json::Value, serde_json::Value, Duration, (u64, String), (u64, String));
    let history = |whole: bool| -> Run {
        rt().block_on(async {
            // (the stored history's own build waits past the test: only the new logs' windows build it)
            let k = kit_with(Options { workers: 2, api_rebuild_ms: 3_600_000, ..Options::default() });
            k.engine.noted_spans_whole_for_tests(whole);
            k.engine.window_day_pause_for_tests(DAY_PAUSE_MS);
            k.engine.noted_windows_keep_for_tests(true);
            k.engine.window_data_keep_for_tests(true);
            let before = k.engine.noted_spans_for_tests();
            // (the first log makes the car)
            send(&k, minute(0, Minute::Charging)).await;
            k.engine.idle().await;
            let car = the_car(&k);
            let _ = k.engine.longest_hold_for_tests(car);
            let mut slowest_now = Duration::ZERO;
            let ran = Instant::now();
            for day in [0, API_DAYS + 1] {
                if day > 0 {
                    k.engine.idle().await;
                    for d in 1..=API_DAYS {
                        let (samples, facts) = tml_day(T0_MS + d * DAY_MS);
                        tokio::task::block_in_place(|| {
                            k.engine.api_store_for_tests(model::Input::TeslamateLocal, car, samples, facts).unwrap();
                        });
                    }
                    k.engine.idle().await;
                    assert!(noted_api(&k, car) > 0, "no stored history left to build");
                    // (the test's own holds of the car, storing the history, are not the lane's)
                    let _ = k.engine.longest_hold_for_tests(car);
                }
                for m in u64::from(day == 0)..12u64 {
                    let i = day * 1_440 + m;
                    let began = Instant::now();
                    send(&k, minute(i, Minute::Charging)).await;
                    let start = T0_MS + i * 60_000;
                    while now_at(&k, car).is_none_or(|t| t < start) {
                        assert!(began.elapsed() <= Duration::from_secs(10), "minute {i}'s Now never came");
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                    slowest_now = slowest_now.max(began.elapsed());
                }
            }
            k.engine.idle().await;
            let e = k.engine.clone();
            let pieces = e.noted_spans_for_tests() - before;
            let longest = e.longest_hold_for_tests(car).unwrap_or_default();
            // (the hold whose windows built held the most data)
            let most_data = e.window_data_held_for_tests(car).into_iter().map(|(what, ms)| (ms, what)).max().unwrap_or_default();
            eprintln!(
                "built whole: {whole}: slowest Now {slowest_now:?}, longest hold of the car {longest:?}, most data built \
                 under one hold {:.2} days by {}, run {:?}, pieces {:?}",
                most_data.0 as f64 / DAY_MS as f64,
                most_data.1,
                ran.elapsed(),
                e.noted_windows_for_tests()
            );
            assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
            let q = db::Query::between(0, u64::MAX).oldest_first().limit(500);
            let charges = serde_json::to_value(k.db.list::<model::Charge>(car, &q).unwrap().items).unwrap();
            let rows = tokio::task::block_in_place(|| {
                let mut v = serde_json::to_value(
                    query::timeline::timeline(&e, car, &Default::default(), &Paging::first(500)).unwrap().body.items,
                )
                .unwrap();
                // (the row still going ends at now, which moves)
                if let Some(a) = v.as_array_mut() {
                    a.retain(|r| r["end_ms"].is_u64());
                }
                v
            });
            (pieces, charges, rows, slowest_now, longest, most_data)
        })
    };
    let (pieces, charges_cut, rows_cut, slowest_now, longest, most_data) = history(false);
    let (whole, charges_whole, rows_whole, _, longest_whole, most_data_whole) = history(true);
    assert_eq!(whole, 0, "built whole, the lane builds each window under its hold");
    assert!(pieces > 0, "the lane built every long window under its hold");
    // (the car's store is held a slice at a time at most: the Now waits for none of it, and within the file's bound
    // for a new log's Now however loaded the machine)
    assert!(slowest_now <= NOW_WITHIN, "a new log's Now took {slowest_now:?}");
    assert!(
        most_data.0 <= HOLD_DATA_MOST_MS,
        "{} held the car while windows of {:.2} days of data were built (longest hold {longest:?}; built whole: \
         {most_data_whole:?}, longest hold {longest_whole:?})",
        most_data.1,
        most_data.0 as f64 / DAY_MS as f64
    );
    // (the bound tells: built whole, a hold builds the days of history and more)
    assert!(
        most_data_whole.0 > HOLD_DATA_MOST_MS.max(API_DAYS * DAY_MS),
        "built whole, a hold built only {most_data_whole:?}: the windows are too short to tell slices from whole"
    );
    assert!(charges_cut.as_array().is_some_and(|a| !a.is_empty()), "no charge: {charges_cut}");
    assert_eq!(charges_cut, charges_whole, "the charges built in slices differ from those built whole");
    assert_eq!(rows_cut, rows_whole, "the timeline built in slices differs from the one built whole");
}

/// A job of a car's history that works on its windows again ([`job_leaves_long_windows_to_the_lane_s_slices`]).
#[derive(Clone, Copy, Debug)]
enum WindowsJob {
    /// The rebuild of its windows in a new order of its inputs (its source order saved).
    Inputs,
    /// The rebuild of its positions after a GPS layout change, a log at a time, each log's window rebuilt right after
    /// it is worked on again (`rebuild` true: [`Options::positions_by_day`] off).
    Positions,
}

/// The inputs job of a car whose days of stored local TeslaMate history are not built yet, nothing after its first CAN
/// logs: its windows reach over those days. The job never builds such a window whole under its hold of the car.
#[test]
fn an_inputs_job_leaves_a_long_window_to_the_lane_s_slices() {
    job_leaves_long_windows_to_the_lane_s_slices(WindowsJob::Inputs);
}

/// The same for a log worked on again with its window rebuilt at once (the positions job, a log at a time).
#[test]
fn a_log_worked_on_again_leaves_its_long_window_to_the_lane_s_slices() {
    job_leaves_long_windows_to_the_lane_s_slices(WindowsJob::Positions);
}

/// [`minute`] with its GPS frames on the Screenmate's internal bus (can3), as its sidecar says: a GPS layout change
/// decodes it again.
fn minute_internal_gps(i: u64, what: Minute) -> (String, Vec<u8>, Vec<u8>) {
    let (name, xz, side) = minute(i, what);
    let mut text = Vec::new();
    lzma_rs::xz_decompress(&mut &xz[..], &mut text).unwrap();
    let text = String::from_utf8(text).unwrap().replace(" can1 04F#", " can3 04F#");
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut text.as_bytes(), &mut xz).unwrap();
    let mut side: serde_json::Value = serde_json::from_slice(&side).unwrap();
    side["bus"] = serde_json::json!({ "can0": "vehicle", "can1": "chassis", "can3": "screenmate-internal" });
    (name, xz, serde_json::to_vec(&side).unwrap())
}

/// Saves the car's source order (as its settings page does).
fn set_order(k: &Kit, car: u32, order: &[&str]) {
    let now = serde_json::to_value(tokio::task::block_in_place(|| query::fleet::car_settings(&k.engine, car)).unwrap())
        .unwrap();
    let mut body = serde_json::Map::new();
    body.insert("version".into(), now["version"].clone());
    body.insert("source_order".into(), serde_json::json!(order));
    tokio::task::block_in_place(|| query::fleet::patch_settings(&k.engine, car, &body)).unwrap();
}

/// A car's twelve minutes of CAN logs charging, then eight days of local TeslaMate history stored and not built
/// (its own build waits past the test), then `job`: the windows it works on again reach from the CAN logs over all
/// those days. Run with the noted windows built in slices, then whole (as before: the job builds them under its hold).
/// Told by the data the windows built under each hold of the car held, not by time: no hold of the job builds more
/// than a slice of a day and its guard, where built whole one holds the days of history and more. The job leaves the
/// long windows noted, the car's lane builds them in slices (its new logs and the car's live work let in between),
/// nothing is left noted, and the history is the one built whole.
fn job_leaves_long_windows_to_the_lane_s_slices(job: WindowsJob) {
    const API_DAYS: u64 = 8;
    /// The most data the windows built under one hold of the job may hold: a slice of a day and its guard.
    const HOLD_DATA_MOST_MS: u64 = 2 * DAY_MS;
    let holder = match job {
        WindowsJob::Inputs => "in a new order of its inputs",
        WindowsJob::Positions => "the rebuild of its positions (a GPS layout change)",
    };
    let history = |whole: bool| -> (Vec<(String, u64)>, u64, serde_json::Value, serde_json::Value) {
        rt().block_on(async {
            let k = kit_with(Options {
                workers: 2,
                api_rebuild_ms: 3_600_000,
                positions_by_day: false,
                ..Options::default()
            });
            k.engine.noted_spans_whole_for_tests(whole);
            for m in 0..12u64 {
                send(&k, minute_internal_gps(m, Minute::Charging)).await;
            }
            k.engine.idle().await;
            let car = the_car(&k);
            for d in 1..=API_DAYS {
                let (samples, facts) = tml_day(T0_MS + d * DAY_MS);
                tokio::task::block_in_place(|| {
                    k.engine.api_store_for_tests(model::Input::TeslamateLocal, car, samples, facts).unwrap();
                });
            }
            k.engine.idle().await;
            assert!(noted_api(&k, car) > 0, "no stored history left to build");
            let e = k.engine.clone();
            e.window_data_keep_for_tests(true);
            let before = e.noted_spans_for_tests();
            let id = match job {
                WindowsJob::Inputs => {
                    set_order(&k, car, &["teslamate_local", "smo", "tesla_api", "teslafi_api"]);
                    let j = e.jobs().into_iter().find(|j| j.car == Some(car)).expect("the inputs job");
                    assert_eq!(j.kind, "inputs");
                    j.id
                }
                WindowsJob::Positions => {
                    let layout: model::gps::GpsLayout =
                        "lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.777216)".parse().unwrap();
                    tokio::task::block_in_place(|| e.set_gps_layout(car, Some(layout))).unwrap().expect("a job").id
                }
            };
            let began = Instant::now();
            loop {
                e.idle().await;
                let j = e.job(id).expect("the job");
                if j.status != engine::JobStatus::Running {
                    assert_eq!(j.status, engine::JobStatus::Done, "{j:?}");
                    break;
                }
                assert!(began.elapsed() < Duration::from_secs(120), "the job never ended: {j:?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // (the lane's slices of what the job left noted)
            while e.rebuild_pending(car) {
                assert!(began.elapsed() < Duration::from_secs(120), "windows left noted");
                e.idle().await;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            e.idle().await;
            assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
            let pieces = e.noted_spans_for_tests() - before;
            let holds = e.window_data_held_for_tests(car);
            let q = db::Query::between(0, u64::MAX).oldest_first().limit(500);
            let charges = serde_json::to_value(k.db.list::<model::Charge>(car, &q).unwrap().items).unwrap();
            let rows = tokio::task::block_in_place(|| {
                let mut v = serde_json::to_value(
                    query::timeline::timeline(&e, car, &Default::default(), &Paging::first(500)).unwrap().body.items,
                )
                .unwrap();
                // (the row still going ends at now, which moves)
                if let Some(a) = v.as_array_mut() {
                    a.retain(|r| r["end_ms"].is_u64());
                }
                v
            });
            (holds, pieces, charges, rows)
        })
    };
    let most = |holds: &[(String, u64)]| holds.iter().filter(|(w, _)| w.contains(holder)).map(|h| h.1).max();
    let (holds, pieces, charges_cut, rows_cut) = history(false);
    let (holds_whole, _, charges_whole, rows_whole) = history(true);
    let days = |ms: Option<u64>| ms.map(|ms| format!("{:.2} days", ms as f64 / DAY_MS as f64));
    eprintln!(
        "{job:?}: most data built under one hold of the job {:?} in slices, {:?} whole; {pieces} noted pieces; the \
         holds that built windows, in slices: {holds:?}",
        days(most(&holds)),
        days(most(&holds_whole))
    );
    assert!(
        most(&holds).unwrap_or(0) <= HOLD_DATA_MOST_MS,
        "{job:?}: a hold of the job built windows of {:?} of data",
        days(most(&holds))
    );
    // (the bound tells: built whole, a hold of the job builds the days of history and more)
    assert!(
        most(&holds_whole).is_some_and(|ms| ms > API_DAYS * DAY_MS),
        "{job:?}: built whole, the job's holds built only {:?}: too short to tell slices from whole ({holds_whole:?})",
        days(most(&holds_whole))
    );
    assert!(pieces > 0, "{job:?}: the lane built no slice of what the job left noted");
    assert!(charges_cut.as_array().is_some_and(|a| !a.is_empty()), "no charge: {charges_cut}");
    assert_eq!(charges_cut, charges_whole, "{job:?}: the charges built in slices differ from those built whole");
    assert_eq!(rows_cut, rows_whole, "{job:?}: the timeline built in slices differs from the one built whole");
}

/// The spans of stored API data noted and not built into the car's timeline yet.
fn noted_api(k: &Kit, car: u32) -> usize {
    let noted = k.db.kv().get("engine", &format!("car/{car}/api_dirty")).unwrap();
    noted.map_or(0, |b| serde_json::from_slice::<Vec<(u64, u64)>>(&b).unwrap().len())
}

/// Days of local TeslaMate history stored before the CAN logs ([`first_log_after_a_restart_while_stored_history_is_built`]).
const TML_DAYS: u64 = 30;
const DAY_MS: u64 = 86_400_000;

/// The local TeslaMate's samples and what it saw on the day from `day0` (made-up: parked at the made-up place, but
/// for a 20-minute drive from 08:00), a sample a minute (every 10 s while it drives).
fn tml_day(day0: u64) -> (Vec<model::Sample>, Vec<timeline::ApiSpan>) {
    let drive = (day0 + 8 * 3_600_000, day0 + 8 * 3_600_000 + 20 * 60_000);
    let mut samples = Vec::new();
    let mut at = day0;
    while at < day0 + DAY_MS {
        let driving = at >= drive.0 && at < drive.1;
        samples.push(model::Sample {
            t_ms: at,
            lat: Some(LAT + if driving { (at - drive.0) as f64 * 1e-8 } else { 0.0 }),
            lon: Some(LON),
            soc: Some(70.0),
            speed_kmh: Some(if driving { 40.0 } else { 0.0 }),
            ..model::Sample::default()
        });
        at += if driving { 10_000 } else { 60_000 };
    }
    let span = |start_ms, end_ms, state, data| timeline::ApiSpan {
        start_ms,
        end_ms,
        state,
        data,
        inputs: model::Inputs::NONE,
    };
    let facts = vec![
        span(day0, drive.0, timeline::ApiState::Asleep, false),
        span(drive.0, drive.1, timeline::ApiState::Online, true),
        span(drive.1, day0 + DAY_MS, timeline::ApiState::Asleep, false),
    ];
    (samples, facts)
}

/// The soak's stall (its car c2): a car with a long local TeslaMate history stored before its CAN logs, and the
/// server restarted while that history's build into the timeline ran. The build starts again at once, and the car's
/// first CAN log after the restart (local TeslaMate's live data coming every second) waited behind it: its Now, whose
/// merge reads the API's newest fix from the store the build holds, with nothing kept yet, and its history. Its Now
/// is stored, sent and read within a second; its history shows, and the build ends with no failure.
#[test]
fn first_log_after_a_restart_while_stored_history_is_built() {
    const WITHIN: Duration = HELD_WITHIN;
    const HISTORY: Duration = Duration::from_secs(60);
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        for d in 0..TML_DAYS {
            let (samples, facts) = tml_day(T0_MS - (TML_DAYS - d) * DAY_MS);
            tokio::task::block_in_place(|| {
                k.engine.api_store_for_tests(model::Input::TeslamateLocal, car, samples, facts).unwrap();
            });
        }
        k.engine.idle().await;
        assert!(noted_api(&k, car) > 0, "no stored history left to build");
        // the restart: a new engine over the same data, its build of the stored history going at once
        // (TeslaMate's live data has its build once a second rather than a minute: the test ends sooner)
        let e = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, api_rebuild_ms: 1_000, ..Options::default() });
        let judge = Judge::new(k.store.clone()).on_judged(e.listener());
        e.start().unwrap();
        let mut rx = e.subscribe();
        let restarted = Instant::now();
        e.api_build_for_tests(car);
        while !e.car_holder_for_tests(car).is_some_and(|h| h.contains("stored API data")) {
            assert!(restarted.elapsed() <= Duration::from_secs(30), "the build never held the car");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        // local TeslaMate's live data, every second, as its MQTT input feeds it
        let feeding = Arc::new(AtomicBool::new(true));
        let feeder = {
            let (e, feeding) = (e.clone(), feeding.clone());
            tokio::spawn(async move {
                let mut i = 0u64;
                while feeding.load(Ordering::SeqCst) {
                    let at = T0_MS + N * 60_000 + i * 1_000;
                    let s = model::Sample { t_ms: at, soc: Some(71.0), speed_kmh: Some(0.0), ..model::Sample::default() };
                    let f = timeline::ApiSpan {
                        start_ms: T0_MS + N * 60_000,
                        end_ms: at + 1_000,
                        state: timeline::ApiState::Online,
                        data: false,
                        inputs: model::Inputs::NONE,
                    };
                    e.feed_points(model::Input::TeslamateLocal, car, vec![s], vec![f]);
                    i += 1;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            })
        };
        // the first CAN log after the restart, the build holding the car's store as it comes (a long read or write of
        // its days, a table's first load): little or nothing of the car's store read for its Now is kept yet (only what
        // the start's sending of its stored Now read, should the stream have been listened to by then)
        let store_held = hold_store(&k, car);
        let (name, bytes, side) = minute(N, Minute::Parked);
        let began = Instant::now();
        upload_with(&k, &judge, &name, &bytes).await;
        upload_with(&k, &judge, &format!("{name}.json"), &side).await;
        // (the log's own Now, its newest values past the minute's middle: TeslaMate's live data is dated from the
        // minute's start too, a second apart, so a Now at or past the start alone may be the feeder's, stored and sent
        // while the log's merge still waits for the held store, its skip of the API's fix not counted yet)
        let start = T0_MS + N * 60_000 + 30_000;
        // stored
        while now_at(&k, car).is_none_or(|t| t < start) {
            assert!(
                began.elapsed() <= WITHIN,
                "its Now was not stored within {WITHIN:?} (car held by {:?})",
                e.car_holder_for_tests(car)
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let stored_in = began.elapsed();
        // sent on the live stream
        loop {
            match rx.try_recv() {
                Ok(engine::Event::Now { car: c, now, .. }) if c == car && now.at_ms.is_some_and(|t| t >= start) => break,
                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => {
                    assert!(began.elapsed() <= WITHIN, "its Now was not sent within {WITHIN:?}");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
        let sent_in = began.elapsed();
        // and read as a page reads it
        let shown = tokio::task::block_in_place(|| query::now::shown_view_live(&e, car).unwrap());
        let read_in = began.elapsed();
        assert!(shown.at_ms.is_some_and(|t| t >= start), "its Now not on the page");
        assert!(read_in <= WITHIN, "its Now took {read_in:?} to read (within {WITHIN:?})");
        let build_on = e.car_holder_for_tests(car);
        // (its merge left SMO's position step out rather than wait for the API's newest fix, and its Nows' reads of
        // the store gave nothing, or what the start's sending of the car's Now kept once the stream was listened to,
        // rather than wait)
        let s = e.live_stats();
        assert!(s.fix_skipped > 0 && s.blank_reads + s.kept_reads > 0, "the store was never needed while held: {s:?}");
        store_held.release();
        // its history
        while !shows(&e, car, &name, N) {
            assert!(
                began.elapsed() <= HISTORY,
                "its history not there after {:?} (car held by {:?})",
                began.elapsed(),
                e.car_holder_for_tests(car)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let history_in = began.elapsed();
        feeding.store(false, Ordering::SeqCst);
        feeder.await.unwrap();
        e.idle().await;
        let built_in = restarted.elapsed();
        eprintln!(
            "{TML_DAYS} days of stored history, the build holding the car ({build_on:?} once the Now was read): the \
             first log's Now stored {stored_in:?}, sent {sent_in:?}, read {read_in:?}, its history {history_in:?} after \
             it came; the build done {built_in:?} after the restart; longest hold {:?}; {:?}",
            e.longest_hold_for_tests(car),
            e.live_stats()
        );
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        assert_eq!(e.live_stats().failed, 0, "{:?}", e.live_stats());
        assert!(shows(&e, car, &name, N));
        assert_eq!(noted_api(&k, car), 0, "the stored history was not all built");
    });
}

/// A burst of logs of many cars at once: the fast path decodes them taking turns, never more at once than its limit
/// (the machine's cores; here one, each decode held a tenth of a second), and every car's Now has its log all the same.
#[test]
fn a_burst_of_many_cars_logs_is_decoded_a_few_at_a_time() {
    const CARS: u64 = 4;
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, new_keys: NewKeys::NewCar, ..Options::default() });
        k.engine.live_decodes_for_tests(1, 0);
        // (made-up loggers and VINs, a car each)
        let loggers: Vec<(String, [u8; 17])> = (0..CARS)
            .map(|c| (format!("cafe0000{c:04}"), format!("XP7YGCEK0RB1000{c:02}").as_bytes().try_into().unwrap()))
            .collect();
        for (key, vin) in &loggers {
            for i in 0..3 {
                send(&k, minute_of(key, vin, i, Minute::Parked)).await;
            }
        }
        k.engine.idle().await;
        let cars: Vec<u32> = loggers.iter().map(|(key, _)| k.db.car_for_key(key).unwrap().expect("a car")).collect();
        // every car's next log at once: each car's decode waits while the one place is taken (here by the test)
        k.engine.live_decodes_for_tests(1, 100);
        let (waits, reused) = (k.engine.live_stats().decode_waits, k.engine.live_stats().logs_reused);
        let start = T0_MS + 3 * 60_000;
        let held = k.engine.live_decode_held_for_tests();
        for (key, vin) in &loggers {
            send(&k, minute_of(key, vin, 3, Minute::Parked)).await;
        }
        // (a car whose lane decoded its log before the car's thread looked merges what the lane read and waits for no
        // decode, as in the burst of 256 below)
        let began = Instant::now();
        let unwaited = loop {
            let s = k.engine.live_stats();
            if s.decodes_waiting + (s.logs_reused - reused) >= CARS {
                break s.logs_reused - reused;
            }
            assert!(began.elapsed() < Duration::from_secs(30), "the decodes did not wait: {s:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        // (if every car took its lane's read, nothing here tested the decodes taking turns)
        assert!(unwaited < CARS, "every car took its lane's read, no decode waited: {unwaited} of {CARS}");
        // let go: one at a time
        drop(held);
        let began = Instant::now();
        while !cars.iter().all(|&car| now_at(&k, car).is_some_and(|t| t >= start)) {
            assert!(
                began.elapsed() < Duration::from_secs(30),
                "the cars' Nows never came: {:?}",
                k.engine.live_stats()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // (every car's decode done)
        let began = Instant::now();
        while k.engine.live_stats().decode_waits + unwaited < waits + CARS {
            assert!(began.elapsed() < Duration::from_secs(30), "{:?}", k.engine.live_stats());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let s = k.engine.live_stats();
        assert_eq!((s.max_decoding, s.decodes_waiting), (1, 0), "{s:?}");
        assert_eq!(s.failed, 0, "{s:?}");
        k.engine.live_decodes_for_tests(0, 0);
        k.engine.idle().await;
    });
}

/// A line of this process's `/proc/self/status` (`VmHWM`: its peak memory, kB; `Threads`), `0` where there is none.
fn proc_status(key: &str) -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

/// Measured (run by hand, `--ignored`): a burst of 256 cars' logs at once, the fast path deciding its own decode limit
/// (the machine's cores). Prints the fast path's threads at most, the most of the cars' logs decoded at once, the
/// decodes that waited, and the process's threads and peak memory once every decode ended; every car's Now has its
/// log, the cars' decodes overlap (two at once at least) and are never more at once than the cores, the threads never
/// more than two a car (a merge's and a send's), and the burst adds no more than [`BURST_MEMORY_MOST_MB`] to the
/// process's peak memory. A car whose lane decoded its log before the car's thread looked merges what the lane read,
/// with no decode of its own to wait for.
#[test]
#[ignore]
fn a_burst_of_256_cars_logs_stays_within_its_threads_and_decodes() {
    const CARS: u64 = 256;
    /// What the burst may add to the process's peak memory, MB (a debug build measured about 200 MB before its decodes
    /// ended: a minute's frames and samples per car, a few MB each, with room for every car's at once).
    const BURST_MEMORY_MOST_MB: u64 = 1_024;
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, new_keys: NewKeys::NewCar, ..Options::default() });
        // (made-up loggers and VINs, a car each)
        let loggers: Vec<(String, [u8; 17])> = (0..CARS)
            .map(|c| (format!("cafe0000{c:04}"), format!("XP7YGCEK0RB10{c:04}").as_bytes().try_into().unwrap()))
            .collect();
        for (key, vin) in &loggers {
            for i in 0..3 {
                send(&k, minute_of(key, vin, i, Minute::Parked)).await;
            }
        }
        k.engine.idle().await;
        let cars: Vec<u32> = loggers.iter().map(|(key, _)| k.db.car_for_key(key).unwrap().expect("a car")).collect();
        // every car's next log at once, each decode held 50 ms (a long log's), every place among the decodes taken (by
        // the test) until all the cars' decodes wait: the worst burst, every car's threads up at once, then let go
        k.engine.live_decodes_for_tests(0, 50);
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
        let before = k.engine.live_stats();
        let (rss_before, os_threads_before) = (proc_status("VmHWM"), proc_status("Threads"));
        let start = T0_MS + 3 * 60_000;
        let began = Instant::now();
        // (sampled from the first send on, on a thread of its own)
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sampler = {
            let (e, done) = (k.engine.clone(), done.clone());
            std::thread::spawn(move || {
                let (mut threads, mut waiting, mut os_threads) = (0, 0, 0);
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    let s = e.live_stats();
                    threads = threads.max(s.threads);
                    waiting = waiting.max(s.decodes_waiting);
                    os_threads = os_threads.max(proc_status("Threads"));
                    std::thread::sleep(Duration::from_millis(2));
                }
                (threads, waiting, os_threads)
            })
        };
        let k = std::sync::Arc::new(k);
        let held: Vec<_> = (0..cores).map(|_| k.engine.live_decode_held_for_tests()).collect();
        let sends: Vec<_> = loggers
            .iter()
            .map(|(key, vin)| {
                let (k, log) = (k.clone(), minute_of(key, vin, 3, Minute::Parked));
                tokio::spawn(async move { send(&k, log).await })
            })
            .collect();
        for s in sends {
            s.await.unwrap();
        }
        let sent_ms = began.elapsed().as_millis();
        // (a car whose lane decoded its log before the car's thread looked merges what the lane read and waits for no
        // decode, `Engine::live_keep_lane_read`: the lanes take no place among these decodes, and in a release build
        // they may decode a car's log or two of the burst before its thread looks; the decodes waiting are those of
        // every other car)
        let unwaited = loop {
            let s = k.engine.live_stats();
            let reused = s.logs_reused - before.logs_reused;
            // (no car takes the lane's read without a wait past here: each car has the one log, and those that wait
            // look for the lane's read again only once they have a place)
            if s.decodes_waiting + reused >= CARS {
                break reused;
            }
            assert!(began.elapsed() < Duration::from_secs(120), "the decodes did not wait: {s:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        drop(held);
        // (from here the most decoded at once is the cars' own: the test's places, all let go, are not counted)
        k.engine.live_max_decoding_reset_for_tests();
        let released = Instant::now();
        while !cars.iter().all(|&car| now_at(&k, car).is_some_and(|t| t >= start)) {
            assert!(released.elapsed() < Duration::from_secs(60), "the cars' Nows never came: {:?}", k.engine.live_stats());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let all_ms = released.elapsed().as_millis();
        // (every car's decode done, but those that took the lane's read unwaited: a Now may come before its log's decode)
        while k.engine.live_stats().decode_waits + unwaited < before.decode_waits + CARS
            || k.engine.live_stats().decodes_waiting > 0
        {
            assert!(released.elapsed() < Duration::from_secs(60), "the decodes never ended: {:?}", k.engine.live_stats());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let decoded_ms = released.elapsed().as_millis();
        k.engine.idle().await;
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        let (threads, waiting, os_threads) = sampler.join().unwrap();
        let s = k.engine.live_stats();
        // (the peak once every decode ended)
        let rss_after = proc_status("VmHWM");
        eprintln!(
            "burst of {CARS} cars: sent in {sent_ms} ms, every Now {all_ms} ms and every decode {decoded_ms} ms after \
             the decodes were let go; \
             fast-path threads at most {threads} (started {} in the burst), most of the cars' decoded at once {} (cores              {cores}), \
             decode waits {}, decodes waiting at most \
             {waiting}, logs the lanes read first merged {} ({unwaited} with no wait); process threads {os_threads_before} before, at most {os_threads} during; peak memory {} MB before, \
             {} MB after",
            s.threads_started - before.threads_started,
            s.max_decoding,
            s.decode_waits - before.decode_waits,
            s.logs_reused - before.logs_reused,
            rss_before / 1024,
            rss_after / 1024,
        );
        assert!((2..=cores).contains(&s.max_decoding), "the cars' decodes at once: {s:?}");
        assert!(
            rss_after.saturating_sub(rss_before) / 1024 <= BURST_MEMORY_MOST_MB,
            "the burst added {} MB to the peak memory",
            rss_after.saturating_sub(rss_before) / 1024
        );
        assert!(threads <= 2 * CARS, "{s:?}");
        assert_eq!(s.failed, 0, "{s:?}");
        k.engine.live_decodes_for_tests(0, 0);
        k.engine.idle().await;
    });
}

/// A key taken from the car with days of logs (one drive a day for a week and more): their windows are noted and
/// built a piece at a time (each taking a while, the car held), and after the first piece the car's other key sends a
/// new log a couple of hours after the taken key's last (the backlog waiting there until the new log's hold is over,
/// whatever the machine's pace). The new log's window starts in the taken key's last day, still noted,
/// whose window starts in the day before's, and so on over the whole backlog: the lane's hold of the new log reaches
/// over noted windows only as far as a slice (a day and its guard) and builds that, never the backlog in one go, nor
/// a window grown over all of it left to the backlog's slices (the new log's history waiting for the whole backlog),
/// and the new log's Now comes at once. Told by the data the windows built under the lane's hold of the new log held,
/// not by time.
#[test]
fn a_new_log_beside_a_taken_key_s_backlog_of_days_builds_no_more_than_a_slice_under_its_hold() {
    /// The days of logs of the key taken.
    const KEY_DAYS: u64 = 8;
    /// The most data the windows built under the lane's hold of the new log may hold: a slice of a day and its guard.
    const HOLD_DATA_MOST_MS: u64 = 2 * DAY_MS;
    /// How long each noted piece of the backlog takes, the car held.
    const PIECE_MS: u64 = 300;
    rt().block_on(async {
        let k = kit();
        // (the taken key's days: a drive a day, then parked)
        for d in 1..=KEY_DAYS {
            for (m, what) in [(0, Minute::Drive), (1, Minute::Drive), (2, Minute::Parked)] {
                send(&k, minute(d * 1_440 + m, what)).await;
            }
        }
        k.engine.idle().await;
        let car = the_car(&k);
        // (the other key's first log, before all of them)
        second_key(&k, car, &[0]).await;
        let e = k.engine.clone();
        e.window_data_keep_for_tests(true);
        e.noted_spans_pause_for_tests(PIECE_MS);
        // (the backlog's first piece built, the car let go: the backlog waits there until the new log's hold is over,
        // so the hold meets it between two pieces whatever the machine's pace, its last days still noted)
        let (at_piece, go) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        e.noted_piece_hook_for_tests(Some(Arc::new({
            let (at_piece, go) = (at_piece.clone(), go.clone());
            move |_| {
                if !at_piece.swap(true, Ordering::SeqCst) {
                    let waited = Instant::now();
                    while !go.load(Ordering::SeqCst) && waited.elapsed() < Duration::from_secs(60) {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
            }
        })));
        let held = Arc::new(AtomicBool::new(false));
        e.lane_hold_hook_for_tests(Some(Arc::new({
            let held = held.clone();
            move |_| held.store(true, Ordering::SeqCst)
        })));
        let taking = tokio::task::spawn_blocking({
            let e = e.clone();
            move || e.unassign_key(KEY)
        });
        let began = Instant::now();
        while !at_piece.load(Ordering::SeqCst) {
            assert!(began.elapsed() < Duration::from_secs(60), "the taken key's windows were never built");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!noted_left(&k, car).0.is_empty(), "the backlog was built before the new log came");
        let i = KEY_DAYS * 1_440 + 120;
        let sent = Instant::now();
        let name = send(&k, minute_of(KEY_B, VIN, i, Minute::Parked)).await;
        let start = T0_MS + i * 60_000;
        while now_at(&k, car).is_none_or(|t| t < start) {
            assert!(sent.elapsed() <= Duration::from_secs(10), "the new log's Now never came");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let now_took = sent.elapsed();
        while !decoded_names(&e, car).contains(&name) || !held.load(Ordering::SeqCst) {
            assert!(sent.elapsed() < Duration::from_secs(60), "the new log was never worked on");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let backlog_left = !noted_left(&k, car).0.is_empty();
        e.lane_hold_hook_for_tests(None);
        e.noted_piece_hook_for_tests(None);
        go.store(true, Ordering::SeqCst);
        taking.await.unwrap().unwrap();
        e.noted_spans_pause_for_tests(0);
        e.idle().await;
        while e.rebuild_pending(car) {
            assert!(began.elapsed() < Duration::from_secs(120), "windows left noted");
            e.idle().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        let holds = e.window_data_held_for_tests(car);
        let new_log = holds.iter().filter(|(w, _)| w.contains("its new logs")).map(|h| h.1).max();
        eprintln!(
            "the new log's Now after {now_took:?}; backlog left when it was worked on: {backlog_left}; most data built \
             under the lane's hold of the new log: {:?} days; the holds that built windows: {holds:?}",
            new_log.map(|ms| ms as f64 / DAY_MS as f64)
        );
        assert!(backlog_left, "the backlog was done before the new log was worked on: nothing told");
        assert!(now_took <= NOW_WITHIN, "the new log's Now took {now_took:?}");
        let new_log = new_log.expect("the lane's hold of the new log built no window");
        assert!(
            new_log <= HOLD_DATA_MOST_MS,
            "the lane's hold of the new log built windows of {:.2} days of data",
            new_log as f64 / DAY_MS as f64
        );
        let (dirty, dropped, keys) = noted_left(&k, car);
        assert!(dirty.is_empty() && !dropped && !keys, "left to do: {dirty:?}, samples {dropped}, keys {keys}");
        assert_eq!(drives_and_charges(&k, car).0, 0, "the taken key's drives are still in the history");
    });
}

/// The car's charges (stored), in order.
fn stored_charges(k: &Kit, car: u32) -> Vec<model::Charge> {
    let q = db::Query::between(0, u64::MAX).limit(500);
    let mut ds = k.db.list::<model::Charge>(car, &q).unwrap().items;
    ds.sort_by_key(|d| d.start_ms);
    ds
}

/// Whether the car's windows noted to rebuild hold the time `t` (ms).
fn noted_at(k: &Kit, car: u32, t: u64) -> bool {
    noted_left(k, car).0.iter().any(|&(x, y)| x <= t && t <= y)
}

/// A charge made from its second and third minutes (01:30 of the ninth day after T0's, made up); then a key taken from
/// the car with a backlog of days (parked at noon each day, the last on the eighth), its windows noted and built a
/// piece at a time (each taking a while, the car held), and meanwhile the charge's first minute (01:29) comes late,
/// its hold's rebuild failing, so its window stays noted; then a log of 18:30 the eighth day, worked on in a hold of
/// its own. Its window runs from the end of the taken key's last day (noon) to the charge's stored start, and holds
/// the late log's data: built alone, it would cut the charge there, and the late log's window would join the pieces
/// under the new piece's id. The taken key's last day is noted ahead of the late log, its window reaching back a day
/// (too long for the hold): passed over, never keeping the late log out, the late log's window is built with it, and
/// the charge keeps the id it had.
#[test]
fn a_late_log_noted_behind_a_taken_key_s_backlog_leaves_a_charge_the_id_it_had() {
    /// A day, in minutes from [`T0_MS`].
    const DAY_MIN: u64 = 1_440;
    /// The days of the key taken, each a parked log at noon.
    const KEY_DAYS: u64 = 8;
    /// How long each noted piece of the backlog takes, the car held.
    const PIECE_MS: u64 = 1_500;
    rt().block_on(async {
        let k = kit();
        send(&k, minute(0, Minute::Parked)).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let days: Vec<u64> = (1..=KEY_DAYS).map(|d| d * DAY_MIN + 720).collect();
        second_key(&k, car, &days).await;
        // (the car's own key: parked at 18:29 and 19:04 the last day)
        for i in [KEY_DAYS * DAY_MIN + 1_109, KEY_DAYS * DAY_MIN + 1_144] {
            send(&k, minute(i, Minute::Parked)).await;
        }
        k.engine.idle().await;
        // (the charge's piece: its second and third minutes)
        let second = (KEY_DAYS + 1) * DAY_MIN + 90;
        for i in [second, second + 1] {
            send(&k, minute(i, Minute::Charging)).await;
            k.engine.idle().await;
        }
        let ds = stored_charges(&k, car);
        assert_eq!(ds.len(), 1, "the charge's piece: {ds:?}");
        let had = ds[0].id;

        let e = k.engine.clone();
        e.noted_spans_pause_for_tests(PIECE_MS);
        let before = e.noted_spans_for_tests();
        let taking = tokio::task::spawn_blocking({
            let e = e.clone();
            move || e.unassign_key(KEY_B)
        });
        let began = Instant::now();
        while e.noted_spans_for_tests() == before {
            assert!(began.elapsed() < Duration::from_secs(60), "the taken key's windows were never built");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let last_day = T0_MS + days[days.len() - 1] * 60_000 + 30_000;
        assert!(noted_at(&k, car, last_day), "the taken key's last day was built before the late log came");
        // (the charge's first minute, late: its hold's rebuild fails, its window left noted)
        let failures = e.stats().failures;
        e.lane_rebuild_fail_once_for_tests();
        send(&k, minute(second - 1, Minute::Charging)).await;
        while e.stats().failures == failures {
            assert!(began.elapsed() < Duration::from_secs(60), "the late log's hold never failed");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // (the hold of the log of 18:30: what is noted as it ends, its windows rebuilt)
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let hook: engine::CarHook = {
            let (seen, db) = (seen.clone(), k.db.clone());
            Arc::new(move |c: u32| {
                let kv = db.kv();
                let dirty = kv.get("engine", &format!("car/{c}/dirty")).unwrap();
                let dirty: Vec<(u64, u64)> = dirty.map(|b| serde_json::from_slice(&b).unwrap()).unwrap_or_default();
                seen.lock().unwrap().push(dirty.iter().any(|&(x, y)| x <= last_day && last_day <= y));
            })
        };
        e.lane_hold_hook_for_tests(Some(hook));
        let name = send(&k, minute(KEY_DAYS * DAY_MIN + 1_110, Minute::Parked)).await;
        while seen.lock().unwrap().is_empty() {
            assert!(began.elapsed() < Duration::from_secs(60), "the log of 18:30 was never worked on");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        e.lane_hold_hook_for_tests(None);
        assert!(decoded_names(&e, car).contains(&name), "the hold was the log of 18:30's");
        assert!(seen.lock().unwrap()[0], "the taken key's last day was built before the log of 18:30's hold");
        taking.await.unwrap().unwrap();
        e.noted_spans_pause_for_tests(0);
        e.idle().await;
        while e.rebuild_pending(car) {
            assert!(began.elapsed() < Duration::from_secs(120), "windows left noted");
            e.idle().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(e.stats().failures, failures + 1, "{:?}", e.stats().last_error);
        let (dirty, dropped, keys) = noted_left(&k, car);
        assert!(dirty.is_empty() && !dropped && !keys, "left to do: {dirty:?}, samples {dropped}, keys {keys}");
        let ds = stored_charges(&k, car);
        assert_eq!(ds.len(), 1, "one charge: {ds:?}");
        assert!(ds[0].start_ms < T0_MS + second * 60_000, "the late minute is in it: {ds:?}");
        assert_eq!(ds[0].id, had, "the id the charge had, its piece's, made first");
    });
}

/// A log the live fast path does not read (here it is off; at a busy server, its queue full) goes to the car's lane:
/// once the lane's merge stored the car's Now, the Now is on the live stream at once, not only after the log's window
/// is rebuilt (a rebuild of the car running holds that send back to one a second).
#[test]
fn a_now_the_lane_stored_is_sent_before_its_window_is_rebuilt() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, live_now: false, ..Options::default() });
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let mut rx = e.subscribe();
        // (each log's work in the lane ends 3 s after its merge, before its window's rebuild and that send)
        e.lane_log_pause_for_tests(3_000);
        let began = Instant::now();
        send(&k, minute(N, Minute::Parked)).await;
        let start = T0_MS + N * 60_000;
        loop {
            match rx.try_recv() {
                Ok(engine::Event::Now { car: c, now, .. }) if c == car && now.at_ms.is_some_and(|t| t >= start) => {
                    break;
                }
                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => {
                    assert!(
                        began.elapsed() < Duration::from_millis(2_500),
                        "the log's Now was not sent before its window's rebuild (stored: {})",
                        now_at(&k, car).is_some_and(|t| t >= start)
                    );
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
        eprintln!("the lane's Now sent {:?} after the log came", began.elapsed());
        assert!(e.live_stats().sent_by_log >= 1, "{:?}", e.live_stats());
        assert_eq!(e.live_stats().logs_read, 0, "the fast path read the log");
        e.lane_log_pause_for_tests(0);
        e.idle().await;
    });
}

/// The live fast path behind (its decodes slow), the car's lane decodes a new log first: the fast path merges what the
/// lane read rather than decode the log again, and the Now has the log.
#[test]
fn the_fast_path_behind_the_lane_merges_what_the_lane_read() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let read_before = e.live_stats().logs_read;
        // (each of the fast path's decodes waits 1.5 s for its turn's end first: the lane gets there before it)
        e.live_decodes_for_tests(0, 1_500);
        let began = Instant::now();
        let name = send(&k, minute(N, Minute::Parked)).await;
        while e.live_stats().logs_reused == 0 {
            assert!(
                began.elapsed() < Duration::from_secs(10),
                "the fast path did not use the lane's reading: {:?}",
                e.live_stats()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        e.live_decodes_for_tests(0, 0);
        e.idle().await;
        let s = e.live_stats();
        assert_eq!(s.logs_read, read_before, "the fast path decoded the log again: {s:?}");
        assert!(decoded_names(&e, car).contains(&name));
        assert!(now_at(&k, car).is_some_and(|t| t >= T0_MS + N * 60_000));
        assert_eq!(s.failed, 0, "{s:?}");
    });
}

/// A made-up car with no logs.
fn made_up_car(name: &str) -> model::Car {
    model::Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: None,
        profile_setting: None,
        time_zone: "UTC".into(),
        time_zone_typed: Some(true),
        efficiency_wh_km: None,
        created_ms: 1_790_000_000_000,
        inputs: Default::default(),
    }
}

/// A restart that hands back new logs a stop left: every car's stored Now is kept, and the reading of the stored Nows
/// complete, while the hand-back is still held after the car it gave a log to, that car's lane working on it slowly. A
/// stream that opens right after the start (it waits 8 s at most for every car's Now) gets every car's, never waiting
/// for the hand-back nor its lanes' work. Told by the order of the work (complete while the hand-back is held); the
/// time given is half the stream's wait, with room for a loaded machine (unloaded, a few cars' Nows take tens of ms).
#[test]
fn a_restart_with_logs_to_hand_back_has_every_cars_now_ready_before_the_hand_back_ends() {
    const READY_WITHIN: Duration = Duration::from_secs(4);
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        let car = the_car(&k);
        let others: Vec<u32> =
            (0..3).map(|i| k.db.create_car(made_up_car(&format!("Made-up {i}"))).unwrap().id).collect();
        let e = k.engine.clone();
        // (the car held: its lane takes none of the logs that come now, and the stop then takes them out of it)
        let held = hold_car(&e, car);
        let clock = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let start = clock / 60_000 * 60_000 - 60_000;
        let new = send(&k, minute_at(KEY, VIN, start, N, Minute::Parked)).await;
        e.stop_writers_quietly(Duration::ZERO);
        drop(held);
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        // (the hand-back held after the car it gave the log to, and that car's lane slow, the car held meanwhile)
        again.hold_hand_back_for_tests(true);
        again.lane_log_pause_for_tests(2_000);
        let began = Instant::now();
        // (as the server starts: the engine, then the reading of the stored Nows the forwarding starts)
        again.start().unwrap();
        let seed = again.seed_latest_nows().unwrap();
        while !again.latest_nows().1 {
            assert!(
                began.elapsed() <= READY_WITHIN,
                "not every car's Now ready while the hand-back runs ({:?}, {} kept)",
                began.elapsed(),
                again.latest_nows().0.len()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let ready = began.elapsed();
        // (the hand-back gave the car its log, and is still held there)
        while !again.hand_back_waiting_for_tests() {
            assert!(began.elapsed() <= Duration::from_secs(60), "the hand-back never gave the car its log");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut want = vec![car];
        want.extend(&others);
        want.sort_unstable();
        let kept: Vec<u32> = again.latest_nows().0.iter().map(|(c, _, _)| *c).collect();
        assert_eq!(kept, want, "every car's Now, once, ready after {ready:?}");
        again.hold_hand_back_for_tests(false);
        again.lane_log_pause_for_tests(0);
        again.idle().await;
        assert_eq!(tokio::task::block_in_place(|| seed.join().unwrap()), 0, "none left to read");
        let names = decoded_names(&again, car);
        assert_eq!(names.iter().filter(|x| **x == new).count(), 1, "{new} in the history once: {names:?}");
    });
}
