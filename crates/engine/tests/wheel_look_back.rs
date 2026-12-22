#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The wheel setting's look-back (the day its code began, among the car's older days) is the engine's background
//! work, never a page's: a made-up car (no VIN, no real car's values) sends wheel code 1 on its first record day and
//! code 16 on the five after it. A page asking for its build while the look-back has not run gets the build at once,
//! with no change date; once the look-back ran, the change shows the day code 16 began and the code before it.

use dbc::{Mux, Profile, Signal};
use engine::query;
use engine::{Engine, Options};
use ingest::{Judge, Store};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const KEY: &str = "feedc0ffee77";
/// 2026-01-01T00:00:00Z (record day 20454).
const T0_MS: u64 = 1_767_225_600_000;
const DAY_MS: u64 = 86_400_000;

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

/// One frame of the message carrying these series, as a candump line.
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

/// A parked minute at noon UTC of record day `d` (from T0), its gateway sending wheel code `wheel`: log and sidecar.
fn log_of(d: u64, wheel: f64) -> (String, Vec<u8>, Vec<u8>) {
    let start = T0_MS + d * DAY_MS + 12 * 3_600_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    log += &frame(start + 8, &[("GTW_drivetrainType", 1.0), ("GTW_rightHandDrive", 0.0)]);
    log += &frame(
        start + 9,
        &[("GTW_chassisType", 3.0), ("GTW_performancePackage", 0.0), ("GTW_packEnergy", 4.0), ("GTW_wheelType", wheel)],
    );
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        log += &frame(t, &[("DI_gear", 1.0)]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", 0.0)]);
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", 0.5)]);
        log += &frame(t + 3, &[("BMS_uiChargeStatus", 0.0)]);
    }
    let name = format!("{KEY}_202601{:02}T120000Z_{}.log.xz", d + 1, d + 1);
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

async fn upload(store: &Store, judge: &Judge, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete);
    judge.arrived(name).await.unwrap();
}

#[test]
fn a_build_page_never_waits_on_the_wheel_look_back_and_the_change_date_follows_it() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
        let db = db::Db::open(&data, v, db::Options::default()).unwrap();
        let engine = Engine::new(db.clone(), store.clone(), Options { workers: 2, ..Options::default() });
        let judge = Judge::new(store.clone()).on_judged(engine.listener());
        engine.start().unwrap();
        // (kept from starting until the page below has its answer)
        engine.wheel_look_back_hold_for_tests(true);

        for d in 0..6u64 {
            let (name, log, side) = log_of(d, if d == 0 { 1.0 } else { 16.0 });
            upload(&store, &judge, &name, &log).await;
            upload(&store, &judge, &format!("{name}.json"), &side).await;
        }
        engine.idle().await;
        assert_eq!(engine.stats().failures, 0, "{:?}", engine.stats().last_error);
        let car = db.car_for_key(KEY).unwrap().expect("a car for the key");
        let build = |e: &Engine| tokio::task::block_in_place(|| query::fleet::car(e, car)).unwrap().vehicle;

        // the page's answer: the newest three days read (all code 16), the older ones not looked at
        let first = build(&engine);
        assert!(first.wheel.value.is_some(), "{:?}", first.wheel);
        assert_eq!(first.wheel_changed, None, "the look-back is not the page's to do");

        // the look-back, on the engine's background thread, finds day 1 began code 16 and day 0 sent code 1
        engine.wheel_look_back_hold_for_tests(false);
        engine.idle().await;
        let after = build(&engine);
        let changed = after.wheel_changed.expect("the change once looked back");
        assert_eq!((changed.day, changed.from_code, changed.to_code), (20_455, 1, 16), "{changed:?}");
        assert_eq!(changed.at_ms, T0_MS + DAY_MS);
        // and stays so, with no look-back again
        engine.idle().await;
        assert_eq!(build(&engine).wheel_changed, Some(changed));
    });
}

/// A made-up car's engine and stores, in a folder of its own.
struct Kit {
    dir: tempfile::TempDir,
    store: Store,
    db: db::Db,
    judge: Judge,
    engine: Engine,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let engine = Engine::new(db.clone(), store.clone(), Options { workers: 2, ..Options::default() });
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    Kit { dir, store, db, judge, engine }
}

impl Kit {
    /// Uploads the logs of record days `days` (from T0), each sending wheel code `wheel(day)`, and waits for them.
    async fn days(&self, days: std::ops::Range<u64>, wheel: impl Fn(u64) -> f64) {
        for d in days {
            let (name, log, side) = log_of(d, wheel(d));
            upload(&self.store, &self.judge, &name, &log).await;
            upload(&self.store, &self.judge, &format!("{name}.json"), &side).await;
        }
        self.engine.idle().await;
        assert_eq!(self.engine.stats().failures, 0, "{:?}", self.engine.stats().last_error);
    }

    /// The build page's wheel change, as `e` answers it (its wheel setting's record brought up to date first).
    fn changed(&self, e: &Engine) -> Option<(u32, u32, u32)> {
        let car = self.db.car_for_key(KEY).unwrap().expect("a car for the key");
        let v = tokio::task::block_in_place(|| query::fleet::car(e, car)).unwrap().vehicle;
        assert!(v.wheel.value.is_some(), "{:?}", v.wheel);
        v.wheel_changed.map(|c| (c.day, c.from_code, c.to_code))
    }

    /// Whether the car's wheel setting's record, as stored, still has its look-back to do.
    fn look_back_to_do(&self) -> bool {
        let car = self.db.car_for_key(KEY).unwrap().expect("a car for the key");
        let b = self.db.kv().get("vehicle", &format!("car/{car}/wheel-code")).unwrap().expect("the record");
        let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
        assert!(v.get("code").is_some(), "{v}");
        v.get("look_back").is_some()
    }

    /// The stored file of a log, wherever the store keeps it.
    fn file_of(&self, name: &str) -> std::path::PathBuf {
        fn find(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
            for en in std::fs::read_dir(dir).ok()?.flatten() {
                let p = en.path();
                if p.file_name().is_some_and(|n| n == name) {
                    return Some(p);
                }
                if p.is_dir()
                    && let Some(f) = find(&p, name)
                {
                    return Some(f);
                }
            }
            None
        }
        find(self.dir.path(), name).expect("the log's file")
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

/// Code 1 on day 0, code 16 on the days after it (the change: record day 20455, from 1 to 16).
fn one_then_16(d: u64) -> f64 {
    if d == 0 { 1.0 } else { 16.0 }
}

#[test]
fn a_look_back_cut_short_by_a_stop_is_done_by_the_next_engine_with_the_right_day() {
    runtime().block_on(async {
        let k = kit();
        k.engine.wheel_look_back_hold_for_tests(true);
        k.days(0..6, one_then_16).await;
        assert_eq!(k.changed(&k.engine), None, "the look-back is held");
        // the server stops with the look-back not yet run: it runs as the stop begins and does nothing
        k.engine.stopping();
        k.engine.wheel_look_back_hold_for_tests(false);
        k.engine.idle().await;
        assert_eq!(k.changed(&k.engine), None);
        assert!(k.look_back_to_do());
        // the next start: its first build page starts the look-back left to do
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        again.idle().await;
        k.changed(&again);
        again.idle().await;
        assert!(!k.look_back_to_do());
        assert_eq!(k.changed(&again), Some((20_455, 1, 16)));
    });
}

/// The wheel setting's stored readings and record, key by key, as the data folder holds them.
fn vehicle_kv(db: &db::Db) -> Vec<(String, Option<Vec<u8>>)> {
    let kv = db.kv();
    kv.keys("vehicle").unwrap().into_iter().map(|key| (key.clone(), kv.get("vehicle", &key).unwrap())).collect()
}

/// A stop while a look-back works through the car's older days waits for it as for the engine's other threads that
/// write the data folder, and it ends before its next day: no day's reading and no record is written once the stop
/// said those threads ended (a restart, an import switch or a move may go on then). The record keeps its look-back
/// to do, and the next engine's build does it.
#[test]
fn a_stop_waits_for_a_look_back_under_way_and_nothing_is_written_after_it() {
    runtime().block_on(async {
        let k = kit();
        k.engine.wheel_look_back_hold_for_tests(true);
        // the days read (9-11) all send code 16: the look-back has days 8 to 0 to look at, each a while
        k.days(0..12, one_then_16).await;
        assert_eq!(k.changed(&k.engine), None, "the look-back is held");
        k.engine.wheel_look_back_day_pause_for_tests(300);
        k.engine.wheel_look_back_hold_for_tests(false);
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        assert!(k.engine.writers_running() >= 1, "the look-back under way is not counted as writing the data folder");
        let e = k.engine.clone();
        let t = std::time::Instant::now();
        let ended =
            tokio::task::spawn_blocking(move || e.stop_writers(std::time::Duration::from_secs(10))).await.unwrap();
        assert!(ended, "the stop gave up on the look-back");
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "not ended at its next day: {:?}", t.elapsed());
        assert_eq!(k.engine.writers_running(), 0);
        let stopped = vehicle_kv(&k.db);
        // (the days left would take the look-back about two seconds more)
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        assert_eq!(vehicle_kv(&k.db), stopped, "written after the stop said the engine's writers ended");
        assert!(k.look_back_to_do());
        // the next engine's build does it
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        again.idle().await;
        k.changed(&again);
        again.idle().await;
        assert!(!k.look_back_to_do());
        assert_eq!(k.changed(&again), Some((20_455, 1, 16)));
    });
}

#[test]
fn a_look_back_that_cannot_read_an_older_log_is_tried_again_once_the_log_is_another_file() {
    runtime().block_on(async {
        let k = kit();
        k.days(0..6, one_then_16).await;
        // day 0's log, read only by the look-back, is damaged on disk
        let (name, _, _) = log_of(0, 1.0);
        let file = k.file_of(&name);
        let good = std::fs::read(&file).unwrap();
        let mut bad = good.clone();
        let mid = bad.len() / 2;
        for b in &mut bad[mid..mid + 16] {
            *b ^= 0xA5;
        }
        std::fs::write(&file, &bad).unwrap();
        // (the car's lane kept day 0's readings as the log came, while it was among the newest days: gone, and
        // nothing of the log kept in memory, so the look-back must read the log)
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        k.db.kv().delete("vehicle", &format!("car/{car}/day/20454")).unwrap();
        k.engine.forget_stamped_for_tests();
        assert_eq!(k.changed(&k.engine), None);
        k.engine.idle().await;
        assert!(k.look_back_to_do());
        assert_eq!(k.changed(&k.engine), None, "nothing found while the log cannot be read");
        k.engine.idle().await;
        assert!(k.look_back_to_do());
        // the same damaged file: a build starts no look-back for it (one would take three days' pauses)
        k.engine.wheel_look_back_day_pause_for_tests(2_000);
        assert_eq!(k.changed(&k.engine), None);
        let rests = tokio::time::timeout(std::time::Duration::from_secs(3), k.engine.idle()).await;
        assert!(rests.is_ok(), "a build looks back again for a damaged log that is still the same file");
        assert!(k.look_back_to_do());
        k.engine.wheel_look_back_day_pause_for_tests(0);
        // the log is whole again: the next build's look-back finds the change
        std::fs::write(&file, &good).unwrap();
        k.changed(&k.engine);
        k.engine.idle().await;
        assert!(!k.look_back_to_do());
        assert_eq!(k.changed(&k.engine), Some((20_455, 1, 16)));
    });
}

/// A damaged log costs a look-back its own readings only: the days before it are looked at all the same, and what
/// they show is kept until the log is whole again.
#[test]
fn a_look_back_goes_on_past_a_damaged_log_and_is_put_right_once_the_log_is_whole() {
    runtime().block_on(async {
        let k = kit();
        // code 1 on day 0, 16 on day 1, 37 on day 2 alone, 16 on the days read (3-5)
        let wheel = |d: u64| match d {
            0 => 1.0,
            2 => 37.0,
            _ => 16.0,
        };
        k.days(0..6, wheel).await;
        let (name, _, _) = log_of(2, 37.0);
        let file = k.file_of(&name);
        let good = std::fs::read(&file).unwrap();
        let mut bad = good.clone();
        let mid = bad.len() / 2;
        for b in &mut bad[mid..mid + 16] {
            *b ^= 0xA5;
        }
        std::fs::write(&file, &bad).unwrap();
        // (nothing of day 2 kept from when its log came)
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        k.db.kv().delete("vehicle", &format!("car/{car}/day/20456")).unwrap();
        k.engine.forget_stamped_for_tests();
        k.changed(&k.engine);
        k.engine.idle().await;
        assert_eq!(k.changed(&k.engine), Some((20_455, 1, 16)), "the days before the damaged log's");
        k.engine.idle().await;
        assert!(k.look_back_to_do());
        // whole again: the change day 2 shows is the one found
        std::fs::write(&file, &good).unwrap();
        k.changed(&k.engine);
        k.engine.idle().await;
        assert!(!k.look_back_to_do());
        assert_eq!(k.changed(&k.engine), Some((20_457, 37, 16)));
    });
}

#[test]
fn a_look_back_that_panics_is_tried_again_at_the_next_build() {
    runtime().block_on(async {
        let k = kit();
        k.days(0..6, one_then_16).await;
        // the look-back panics: the car is not left marked as having one under way, and the next build (the page
        // builds twice: it may be the same page's) starts it again
        k.engine.wheel_look_back_panic_for_tests();
        assert_eq!(k.changed(&k.engine), None);
        k.engine.idle().await;
        k.changed(&k.engine);
        k.engine.idle().await;
        assert!(!k.look_back_to_do());
        assert_eq!(k.changed(&k.engine), Some((20_455, 1, 16)));
    });
}

#[test]
fn a_newer_record_kept_while_a_look_back_runs_gets_its_own_look_back() {
    runtime().block_on(async {
        let k = kit();
        k.engine.wheel_look_back_hold_for_tests(true);
        k.days(0..6, one_then_16).await;
        assert_eq!(k.changed(&k.engine), None, "the look-back for code 16 is held");
        // code 37 from day 6 (record day 20460), on the four days to day 9: the days read (7-9) all send it
        k.days(6..10, |_| 37.0).await;
        assert_eq!(k.changed(&k.engine), Some((20_461, 16, 37)), "from the days read, its look-back to come");
        // the look-back for code 16 ends with code 37 kept: code 37's own look-back follows it
        k.engine.wheel_look_back_hold_for_tests(false);
        k.engine.idle().await;
        assert!(!k.look_back_to_do());
        assert_eq!(k.changed(&k.engine), Some((20_460, 16, 37)));
    });
}
