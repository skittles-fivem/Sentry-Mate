#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Live TeslaFi data read as UTC until its account's zone was set right, found by the odometer of the car's other data
//! and dated again by itself, once. The case it is for: SMO logs the car parked in the morning and driving at noon,
//! while TeslaFi's polls of that same drive are stored six hours early, a drive of its own at a time the car stood.
//! And the cases it must leave alone: data that is right, right data before the early part, too little to go by, a
//! car settled before. A failure part way (or a kill) is carried on, nothing moved twice. Made-up data only.

use dbc::{Mux, Profile, Signal};
use engine::live_shift::LiveShift;
use engine::query::{self, Paging};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use model::{Gear, Input, Inputs, Sample, Stream};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use timeline::{ApiSpan, ApiState};

const KEY: &str = "c0ffee00d00d";
/// 2025-02-10T00:00:00Z: Chicago is six hours behind.
const T0: u64 = 1_739_145_600_000;
const H: u64 = 3_600_000;
const MIN: u64 = 60_000;
const ZONE: &str = "America/Chicago";
/// The made-up car drives at noon and at nine in the evening (UTC), 12 min at 120 km/h (24 km) each.
const DRIVES: [u64; 2] = [T0 + 12 * H, T0 + 21 * H];
const LONG: u64 = 12 * MIN;

fn km(t: u64) -> f64 {
    DRIVES.iter().map(|d| (t.clamp(*d, d + LONG) - d) as f64 / 30_000.0).sum()
}

fn moving(t: u64) -> bool {
    DRIVES.iter().any(|d| (*d..d + LONG).contains(&t))
}

fn odometer(t: u64) -> f64 {
    4_200.0 + km(t)
}

fn lon(t: u64) -> f64 {
    -30.0 + km(t) / 110.0
}

fn signal(series: &str) -> &'static Signal {
    Profile::Tesla3Y.dbc().messages.values().flat_map(|m| m.signals.iter()).find(|s| s.series == series).unwrap()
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
    let iface = if msg.bus == "VehicleBus" { "can0" } else { "can1" };
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("({}.{:06}) {iface} {:03X}#{hex}\n", t_ms / 1000, (t_ms % 1000) * 1000, msg.id)
}

/// SMO's log of the minute from `start`, as the car was then.
fn smo_minute(start: u64) -> (String, Vec<u8>, Vec<u8>) {
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        let on = moving(t);
        log += &frame(t, &[("DI_gear", if on { 4.0 } else { 1.0 })]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", if on { 120.0 } else { 0.0 })]);
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", if on { 25.0 } else { 0.5 })]);
        log += &frame(t + 3, &[("BMS_uiChargeStatus", 0.0)]);
        if k % 10 == 0 {
            log += &frame(t + 4, &[("UI_odometer", odometer(t))]);
            log += &frame(t + 5, &[("SOCUI292", 70.0)]);
            log += &frame(t + 5, &[("UI_Range", 200.0)]);
            let gps = [("GPSLatitude04F", 10.0), ("GPSLongitude04F", lon(t)), ("GPSAccuracy04F", 5.0)];
            log += &frame(t + 6, &gps);
        }
    }
    let at = chrono::DateTime::from_timestamp_millis(start as i64).unwrap();
    let name = format!("{KEY}_{}Z_{}.log.xz", at.format("%Y%m%dT%H%M%S"), (start - T0) / MIN + 1);
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut log.as_bytes(), &mut xz).unwrap();
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + MIN,
        "closed_because": "rotate",
    });
    (name, xz, serde_json::to_vec(&side).unwrap())
}

struct Kit {
    dir: tempfile::TempDir,
    store: Store,
    judge: Judge,
    engine: Engine,
    db: db::Db,
}

fn open(dir: tempfile::TempDir, create: bool) -> Kit {
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    let v = if create {
        std::fs::create_dir_all(&data).unwrap();
        vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap().0
    } else {
        vault::Vault::open(&data, &keys).unwrap()
    };
    let v = Arc::new(v);
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let opts = Options { workers: 2, api_rebuild_ms: 0, rebuild_settle_ms: 50, ..Options::default() };
    let engine = Engine::new(db.clone(), store.clone(), opts);
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    Kit { dir, store, judge, engine, db }
}

fn kit() -> Kit {
    open(tempfile::tempdir().unwrap(), true)
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

async fn upload(k: &Kit, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = k.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete);
    k.judge.arrived(name).await.unwrap();
}

fn new_car(k: &Kit) -> u32 {
    let new = tesla::NewCar {
        vin_prefix: Some("5YJ3E1EA0PF".into()),
        model: Some('3'),
        year: Some(2023),
        display_name: Some("Made-up car".into()),
    };
    k.engine.api_new_car_for(&new, Input::TeslafiApi).unwrap()
}

/// A poll a minute over `[a, b)` of the car as it was, each stored `early` ms before its time.
fn polls(a: u64, b: u64, early: u64) -> Vec<Sample> {
    (a..b)
        .step_by(MIN as usize)
        .map(|t| Sample {
            t_ms: t - early,
            lat: Some(10.0),
            lon: Some(lon(t)),
            speed_kmh: Some(if moving(t) { 120.0 } else { 0.0 }),
            gear: Some(if moving(t) { Gear::D } else { Gear::P }),
            odometer_km: Some(odometer(t)),
            soc: Some(70.0),
            ..Sample::default()
        })
        .collect()
}

fn feed(k: &Kit, input: Input, car: u32, samples: Vec<Sample>) {
    let (a, b) = (samples[0].t_ms, samples[samples.len() - 1].t_ms);
    let online = ApiSpan { start_ms: a, end_ms: b, state: ApiState::Online, data: false, inputs: Inputs::NONE };
    k.engine.feed_points(input, car, samples, vec![online]);
}

/// TeslaFi's data: read as UTC until the zone was set right in the afternoon (stored six hours early), right after.
fn early_then_right(k: &Kit, car: u32) {
    feed(k, Input::TeslafiApi, car, polls(T0 + 11 * H + 50 * MIN, T0 + 14 * H, 6 * H));
    feed(k, Input::TeslafiApi, car, polls(T0 + 19 * H, T0 + 19 * H + 40 * MIN, 0));
}

/// The car as another input with the right times has it, a reading every two minutes all day.
fn witness(k: &Kit, input: Input, car: u32) {
    let all: Vec<Sample> = polls(T0, T0 + 24 * H, 0).into_iter().step_by(2).collect();
    feed(k, input, car, all);
}

fn stored(k: &Kit, car: u32) -> Vec<u64> {
    let all = k.db.read_points::<Sample>(car, Stream::TeslafiApi, T0 - 24 * H, T0 + 72 * H).unwrap();
    all.iter().map(|s| s.t_ms).collect()
}

/// Where that data belongs.
fn belongs() -> Vec<u64> {
    let (a, b) = (polls(T0 + 11 * H + 50 * MIN, T0 + 14 * H, 0), polls(T0 + 19 * H, T0 + 19 * H + 40 * MIN, 0));
    a.iter().chain(&b).map(|s| s.t_ms).collect()
}

fn look(k: &Kit, car: u32) -> engine::Result<LiveShift> {
    tokio::task::block_in_place(|| k.engine.teslafi_live_shift(car, ZONE))
}

fn drives(k: &Kit, car: u32) -> Vec<query::drives::DriveView> {
    query::drives::drives(&k.engine, car, &Default::default(), &Paging::default()).unwrap().body.items
}

/// The drives that touch `[a, b)`.
fn driven(k: &Kit, car: u32, a: u64, b: u64) -> usize {
    drives(k, car).iter().filter(|d| d.start_ms < b && d.end_ms.is_none_or(|e| e > a)).count()
}

/// How far the odometer falls at most from one reading of the car to the next, SMO's and TeslaFi's together.
fn falls(k: &Kit, car: u32) -> f64 {
    let mut all: Vec<(u64, f64)> = Vec::new();
    for s in [Stream::Smo, Stream::TeslafiApi] {
        let pts = k.db.read_points::<Sample>(car, s, T0, T0 + 48 * H).unwrap();
        all.extend(pts.iter().filter_map(|p| Some((p.t_ms, p.odometer_km?))));
    }
    all.sort_by_key(|p| p.0);
    all.windows(2).map(|w| w[0].1 - w[1].1).fold(0.0, f64::max)
}

#[test]
fn a_drive_smo_logged_at_noon_and_teslafi_stored_in_the_morning_is_one_drive_again() {
    rt().block_on(async {
        let k = kit();
        // SMO: parked early and again before noon's drive, the drive, parked after it; the evening's drive seen only
        // by where it left the car
        let mut minutes = vec![5 * 60 + 40, 5 * 60 + 41, 7 * 60 + 30];
        minutes.extend(11 * 60 + 57..12 * 60 + 16);
        minutes.extend([13 * 60 + 30, 19 * 60 + 50, 22 * 60]);
        for m in minutes {
            let (name, log, side) = smo_minute(T0 + m * MIN);
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        early_then_right(&k, car);
        k.engine.idle().await;
        let (noon, ghost) = ((T0 + 12 * H, T0 + 12 * H + LONG), (T0 + 6 * H, T0 + 6 * H + LONG));
        assert_eq!(driven(&k, car, ghost.0, ghost.1), 1, "TeslaFi's, six hours early: {:?}", drives(&k, car));
        assert_eq!(driven(&k, car, noon.0, noon.1), 1);
        assert!(falls(&k, car) > 20.0, "the odometer runs back after it");

        let r = look(&k, car).unwrap();
        let LiveShift::Moved(r) = r else { panic!("{r:?}") };
        assert_eq!(r.samples, 130, "{r:?}");
        k.engine.idle().await;
        assert_eq!(stored(&k, car), belongs(), "what was early moved, what was right stayed");
        assert_eq!(driven(&k, car, ghost.0, ghost.1), 0, "gone: {:?}", drives(&k, car));
        assert_eq!(driven(&k, car, noon.0, noon.1), 1, "one drive, SMO's and TeslaFi's: {:?}", drives(&k, car));
        assert!(falls(&k, car) < 0.2, "the odometer never runs back: {}", falls(&k, car));
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        // what follows it is owed once, and a later look does nothing
        assert_eq!(k.engine.rezone_owed(Input::TeslafiApi, car).unwrap().len(), 1);
        assert_eq!(look(&k, car).unwrap(), LiveShift::Settled);
        assert_eq!(stored(&k, car), belongs());
    });
}

#[test]
fn a_teslamate_shows_it_too_live_or_imported() {
    rt().block_on(async {
        let k = kit();
        let (live, imported) = (new_car(&k), new_car(&k));
        witness(&k, Input::TeslamateLocal, live);
        let all = polls(T0, T0 + 24 * H, 0);
        k.db.write_points(imported, Stream::Teslamate, T0, T0 + 24 * H, &all).unwrap();
        for car in [live, imported] {
            early_then_right(&k, car);
        }
        k.engine.idle().await;
        for car in [live, imported] {
            let r = look(&k, car).unwrap();
            assert!(matches!(r, LiveShift::Moved(_)), "{r:?}");
            k.engine.idle().await;
            assert_eq!(stored(&k, car), belongs());
        }
    });
}

#[test]
fn data_stored_right_stays_and_is_settled() {
    rt().block_on(async {
        let k = kit();
        let car = new_car(&k);
        witness(&k, Input::TeslamateLocal, car);
        feed(&k, Input::TeslafiApi, car, polls(T0 + 11 * H + 50 * MIN, T0 + 14 * H, 0));
        k.engine.idle().await;
        let before = stored(&k, car);
        assert_eq!(look(&k, car).unwrap(), LiveShift::Right);
        assert_eq!(look(&k, car).unwrap(), LiveShift::Settled);
        k.engine.idle().await;
        assert_eq!(stored(&k, car), before);
        assert!(k.engine.rezone_owed(Input::TeslafiApi, car).unwrap().is_empty());
    });
}

/// Right data first, then a stretch read as UTC, then right again: a re-dating has no lower bound and would move the
/// right data too, so nothing moves.
#[test]
fn right_data_before_the_early_part_leaves_all_of_it() {
    rt().block_on(async {
        let k = kit();
        let car = new_car(&k);
        witness(&k, Input::TeslamateLocal, car);
        feed(&k, Input::TeslafiApi, car, polls(T0 + 2 * H, T0 + 8 * H, 0));
        // (the noon drive is stored among the morning's right polls, half a minute beside them; then right ones again)
        let half = 30_000;
        feed(&k, Input::TeslafiApi, car, polls(T0 + 11 * H + 50 * MIN + half, T0 + 15 * H + half, 6 * H));
        feed(&k, Input::TeslafiApi, car, polls(T0 + 16 * H, T0 + 23 * H, 0));
        k.engine.idle().await;
        let before = stored(&k, car);
        let r = look(&k, car).unwrap();
        assert!(!matches!(r, LiveShift::Moved(_)), "{r:?}");
        k.engine.idle().await;
        assert_eq!(stored(&k, car), before);
        assert!(!k.engine.rezone_pending(car));
    });
}

#[test]
fn too_little_to_go_by_changes_nothing_and_is_looked_at_again() {
    rt().block_on(async {
        let k = kit();
        // nothing beside TeslaFi's data; a zone reading as UTC; one ahead of it; no TeslaFi data at all
        let (alone, none) = (new_car(&k), new_car(&k));
        early_then_right(&k, alone);
        witness(&k, Input::TeslamateLocal, none);
        k.engine.idle().await;
        let before = stored(&k, alone);
        let unsettled = |car: u32, zone: &str| {
            let r = tokio::task::block_in_place(|| k.engine.teslafi_live_shift(car, zone)).unwrap();
            assert!(matches!(r, LiveShift::Unsettled(_)), "{zone}: {r:?}");
        };
        unsettled(alone, ZONE);
        unsettled(none, ZONE);
        assert_eq!(stored(&k, alone), before);
        // the other data comes later (an import): now it tells, but not of a zone it was not read in
        witness(&k, Input::TeslamateLocal, alone);
        k.engine.idle().await;
        for zone in ["UTC", "Etc/UTC", "Europe/Berlin", "America/New_York", "Mars/Base"] {
            unsettled(alone, zone);
        }
        assert_eq!(stored(&k, alone), before);
        assert!(matches!(look(&k, alone).unwrap(), LiveShift::Moved(_)));
        k.engine.idle().await;
        assert_eq!(stored(&k, alone), belongs());
    });
}

#[test]
fn a_car_an_admin_dated_again_is_left_as_it_is() {
    rt().block_on(async {
        let k = kit();
        let car = new_car(&k);
        witness(&k, Input::TeslamateLocal, car);
        early_then_right(&k, car);
        k.engine.idle().await;
        // (dated again for a part of it only: what the admin did stands)
        let at = T0 + 12 * H;
        tokio::task::block_in_place(|| k.engine.api_rezone(Input::TeslafiApi, car, "UTC", ZONE, at)).unwrap();
        k.engine.idle().await;
        let before = stored(&k, car);
        assert_eq!(look(&k, car).unwrap(), LiveShift::Settled);
        assert_eq!(stored(&k, car), before);
    });
}

#[test]
fn a_full_rebuild_of_the_car_goes_first() {
    rt().block_on(async {
        let k = kit();
        let car = new_car(&k);
        witness(&k, Input::TeslamateLocal, car);
        early_then_right(&k, car);
        k.engine.idle().await;
        let before = stored(&k, car);
        k.engine.full_rebuild_hold_at(Some(engine::full::Phase::Copying));
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        assert_eq!(look(&k, car).unwrap(), LiveShift::Waits);
        assert_eq!(stored(&k, car), before);
        k.engine.full_rebuild_hold_at(None);
    });
}

/// A rebuild in place has the car's logged samples away, which TeslaFi's times are held against: it goes first too.
#[test]
fn a_rebuild_in_place_of_the_car_goes_first() {
    rt().block_on(async {
        let k = kit();
        let car = new_car(&k);
        witness(&k, Input::TeslamateLocal, car);
        early_then_right(&k, car);
        k.engine.idle().await;
        let before = stored(&k, car);
        let mark = format!("car/{car}/rebuild");
        let m = serde_json::json!({ "from_ms": 0, "to_ms": u64::MAX, "started_ms": 1, "cleared": true });
        k.db.kv().put("engine", &mark, m.to_string().as_bytes()).unwrap();
        assert_eq!(look(&k, car).unwrap(), LiveShift::Waits);
        assert_eq!(stored(&k, car), before);
        k.db.kv().delete("engine", &mark).unwrap();
        let r = look(&k, car).unwrap();
        assert!(matches!(r, LiveShift::Moved(_)), "{r:?}");
        k.engine.idle().await;
        assert_eq!(stored(&k, car), belongs());
    });
}

#[test]
fn a_failure_part_way_is_carried_on_and_nothing_moves_twice() {
    rt().block_on(async {
        for writes in [0, 1, 2, 4, 7] {
            let k = kit();
            let car = new_car(&k);
            witness(&k, Input::TeslamateLocal, car);
            early_then_right(&k, car);
            k.engine.idle().await;
            k.engine.rezone_fail_after(Some(writes));
            assert!(look(&k, car).is_err(), "after {writes} writes");
            k.engine.rezone_fail_after(None);
            assert_eq!(look(&k, car).unwrap(), LiveShift::Settled, "carried on after {writes} writes");
            k.engine.idle().await;
            assert_eq!(stored(&k, car), belongs(), "after {writes} writes");
            assert_eq!(k.engine.rezone_owed(Input::TeslafiApi, car).unwrap().len(), 1);
        }
    });
}

#[test]
fn a_restart_carries_on_what_a_kill_cut_off() {
    rt().block_on(async {
        let k = kit();
        let car = new_car(&k);
        witness(&k, Input::TeslamateLocal, car);
        early_then_right(&k, car);
        k.engine.idle().await;
        k.engine.rezone_fail_after(Some(3));
        assert!(look(&k, car).is_err());
        let Kit { dir, store, judge, engine, db } = k;
        drop((store, judge, engine, db));
        // (carried on in the background at the start; the look waits for it, or does it)
        let k = open(dir, false);
        assert_eq!(look(&k, car).unwrap(), LiveShift::Settled);
        k.engine.idle().await;
        assert_eq!(stored(&k, car), belongs());
        assert!(k.dir.path().exists());
    });
}
