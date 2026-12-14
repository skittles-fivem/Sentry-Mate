#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A full rebuild's Days count (made-up data only: a made-up key and VIN, the open sea, days in 2026): each day is
//! counted as soon as every log of it is decoded, so the count climbs while the logs are decoded; it is never more
//! than the days whose logs are all decoded, through a restart, a pause, a cancel, a late log and a second car.

use dbc::{Mux, Profile, Signal};
use engine::full::{FullStatus, Phase};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::sync::Arc;

const KEY: &str = "feedc0ffee42";
const T0_MS: u64 = 1_767_225_600_000;
const VIN: &[u8; 17] = b"XP7YGCEK0RB000042";
const LAT: f64 = 10.0;
const LON: f64 = -30.0;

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

const KEY2: &str = "c0ffeec0ffee";
const VIN2: &[u8; 17] = b"XP73GCEK0RB000077";
const DAY_MS: u64 = 86_400_000;
/// Logs a day, at eight in the morning a minute apart: a drive, then parked.
const PER_DAY: u64 = 3;
const DAYS: u64 = 4;

/// The log of the car `vin` (CAN key `key`) that starts at `start` (`i`: its number in the key's logs, the first
/// carrying the VIN), a drive or parked.
fn log_of(key: &str, vin: &[u8; 17], start: u64, i: u64, drive: bool, lon0: f64) -> (String, Vec<u8>, Vec<u8>) {
    let mut log = String::from("# canbridge v1 app=test\n");
    if i == 0 {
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
        let moving = drive && k < 500;
        log += &frame(t, &[("DI_gear", if moving { 4.0 } else { 1.0 })]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", if moving { 36.0 } else { 0.0 })]);
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", if moving { 25.0 } else { 0.5 })]);
        log += &frame(t + 3, &[("BMS_uiChargeStatus", 0.0)]);
        if k % 10 == 0 {
            let driven_km = if drive { 0.01 * k.min(500) as f64 * 0.1 } else { 0.5 };
            let odo = 12_345.0 + i as f64 * 0.5 + if drive { driven_km } else { 0.0 };
            log += &frame(t + 4, &[("UI_odometer", odo)]);
            log += &frame(t + 5, &[("SOCUI292", 70.0)]);
            log += &frame(t + 5, &[("UI_Range", 200.0)]);
            let lon = lon0 - (0.5 - driven_km) / 110.0;
            log += &frame(t + 6, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", lon), ("GPSAccuracy04F", 5.0)]);
        }
    }
    let stamp = chrono::DateTime::from_timestamp_millis(start as i64).unwrap().format("%Y%m%dT%H%M%SZ");
    let name = format!("{key}_{stamp}_{}.log.xz", i + 1);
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

struct Kit {
    _dir: tempfile::TempDir,
    store: Store,
    judge: Judge,
    engine: Engine,
    db: db::Db,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let engine = Engine::new(db.clone(), store.clone(), Options { workers: 2, ..Options::default() });
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    Kit { _dir: dir, store, judge, engine, db }
}

async fn upload(k: &Kit, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = k.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete);
    k.judge.arrived(name).await.unwrap();
}

async fn send(k: &Kit, log: (String, Vec<u8>, Vec<u8>)) {
    let (name, log, side) = log;
    upload(k, &name, &log).await;
    upload(k, &format!("{name}.json"), &side).await;
}

/// `days` days of the car of `key`, [`PER_DAY`] logs each, from the first of January 2026.
async fn send_days(k: &Kit, key: &str, vin: &[u8; 17], days: u64, lon0: f64) {
    for d in 0..days {
        for j in 0..PER_DAY {
            let start = T0_MS + d * DAY_MS + 8 * 3_600_000 + j * 60_000;
            send(k, log_of(key, vin, start, d * PER_DAY + j, j == 0, lon0)).await;
        }
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

fn car_of(k: &Kit, key: &str) -> u32 {
    k.db.car_for_key(key).unwrap().expect("a car for the key")
}

/// What the status says, a look at a time.
#[derive(Debug, Clone, Copy)]
struct Look {
    phase: Phase,
    index: usize,
    logs_done: u64,
    logs_total: u64,
    days_done: u64,
    days_total: u64,
    car_base_days: u64,
    car_base_logs: u64,
}

fn look(e: &Engine) -> Option<Look> {
    let r = e.full_rebuild_status().unwrap()?;
    r.running().then_some(Look {
        phase: r.phase,
        index: r.index,
        logs_done: r.logs_done,
        logs_total: r.logs_total,
        days_done: r.days_done,
        days_total: r.days_total,
        car_base_days: r.car_base_days,
        car_base_logs: r.car_base_logs,
    })
}

/// Looks at the status every few milliseconds until `stop` says so of a look, or the run ends (`None`).
async fn watch(e: &Engine, stop: impl Fn(&Look) -> bool) -> (Vec<Look>, Option<Look>) {
    let mut seen = Vec::new();
    for _ in 0..12_000 {
        let Some(l) = look(e) else { return (seen, None) };
        seen.push(l);
        if stop(&l) {
            return (seen, Some(l));
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the full rebuild did not end: {:?}", seen.last());
}

async fn full_done(e: &Engine) -> engine::full::FullRecord {
    for _ in 0..12_000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if !r.running() {
            e.idle().await;
            return r;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the full rebuild did not end");
}

/// Never more days than those whose logs are all decoded (a car of [`PER_DAY`] logs a day): the count is truthful.
fn truthful(seen: &[Look]) {
    for l in seen {
        let (days, logs) = (l.days_done - l.car_base_days, l.logs_done - l.car_base_logs);
        assert!(days * PER_DAY <= logs, "{days} days counted with {logs} logs decoded: {l:?}");
        assert!(l.days_done <= l.days_total, "{l:?}");
    }
}

fn climbs(seen: &[Look]) {
    for w in seen.windows(2) {
        assert!(w[1].days_done >= w[0].days_done, "the count went back: {:?} then {:?}", w[0], w[1]);
    }
}

fn restarted(k: &Kit, pause_ms: u64) -> Engine {
    let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
    again.full_rebuild_log_pause_for_tests(pause_ms);
    again.start().unwrap();
    again
}

/// The days count up while the logs are decoded, each as soon as its logs are: before the logs are all decoded the
/// count has climbed, and once they are every day is counted, so the days step has none left to work out (stopped
/// at its start, as by a kill: every day already counted, and the next start finishes with every day).
#[test]
fn the_days_count_up_while_the_logs_are_decoded() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_days(&k, KEY, VIN, DAYS, LON).await;
        k.engine.idle().await;
        let car = car_of(&k, KEY);
        let e = k.engine.clone();
        e.full_rebuild_log_pause_for_tests(120);
        e.full_rebuild_crash_at(Some(Phase::Days));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let (seen, at) = watch(&e, |l| l.phase == Phase::Days).await;
        assert!(at.is_some(), "it reached the days step: {seen:?}");
        e.idle().await;
        let decoding: Vec<&Look> = seen.iter().filter(|l| l.phase == Phase::Decoding).collect();
        assert!(
            decoding.iter().any(|l| l.days_done > 0 && l.logs_done < l.logs_total),
            "the days climbed before the logs were all decoded: {decoding:?}"
        );
        assert!(decoding.iter().any(|l| l.days_done >= 2 && l.logs_done < l.logs_total), "{decoding:?}");
        truthful(&seen);
        climbs(&seen);
        let r = e.full_rebuild_status().unwrap().unwrap();
        assert_eq!(r.phase, Phase::Days, "{r:#?}");
        assert_eq!((r.days_done, r.days_total), (DAYS, DAYS), "every day counted by the decoding: {r:#?}");

        // (the days step finds every day worked out already: it never counts them again from none)
        let again = restarted(&k, 0);
        let (seen, _) = watch(&again, |_| false).await;
        assert!(seen.iter().filter(|l| l.phase == Phase::Days).all(|l| l.days_done == DAYS), "{seen:?}");
        let r = full_done(&again).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!((r.days_done, r.days_total), (DAYS, DAYS), "{r:#?}");
        assert_eq!((r.logs_done, r.logs_total), (DAYS * PER_DAY, DAYS * PER_DAY), "{r:#?}");
        assert!(r.errors.is_empty(), "{:?}", r.errors);
    });
}

/// A server killed while it decodes counts at once, on its next start, the days it decoded whole before; the days
/// after them as the decoding passes them.
#[test]
fn a_restart_counts_the_days_decoded_before_it_at_once() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_days(&k, KEY, VIN, DAYS, LON).await;
        k.engine.idle().await;
        let car = car_of(&k, KEY);
        // killed with the third day's first log decoded
        k.engine.full_rebuild_crash_after_logs(Some(2 * PER_DAY + 1));
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        k.engine.idle().await;
        let cut = k.engine.full_rebuild_status().unwrap().unwrap();
        assert!(cut.running() && cut.phase == Phase::Decoding, "{cut:#?}");

        let again = restarted(&k, 150);
        let (seen, _) = watch(&again, |_| false).await;
        assert!(
            seen.iter().any(|l| l.phase == Phase::Decoding && l.days_done == 2 && l.logs_done < 3 * PER_DAY),
            "the two days decoded before counted before the third is: {seen:?}"
        );
        truthful(&seen);
        let r = full_done(&again).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!((r.days_done, r.days_total), (DAYS, DAYS), "{r:#?}");
        assert_eq!((r.logs_done, r.logs_total), (DAYS * PER_DAY, DAYS * PER_DAY), "{r:#?}");
    });
}

/// A server killed while it decodes, its copy's last writes not on the disk: the car is made again from a new copy,
/// and its days count from none again with its logs, before its decoding starts too.
#[test]
fn a_car_copied_again_after_a_kill_counts_its_days_from_none() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_days(&k, KEY, VIN, DAYS, LON).await;
        k.engine.idle().await;
        let car = car_of(&k, KEY);
        let late = || Options { workers: 2, full_sync: engine::FullSync::Late, ..Options::default() };
        let e = Engine::new(k.db.clone(), k.store.clone(), late());
        e.start().unwrap();
        // killed with the third day's first log decoded, slowly enough that the record noted days counted (every 2 s)
        e.full_rebuild_log_pause_for_tests(900);
        e.full_rebuild_crash_after_logs(Some(2 * PER_DAY + 1));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        e.idle().await;
        let cut = e.full_rebuild_status().unwrap().unwrap();
        assert!(cut.running() && cut.phase == Phase::Decoding && cut.days_done >= 1, "{cut:#?}");

        // (looked at once its new copy is there and before its first log)
        let again = Engine::new(k.db.clone(), k.store.clone(), late());
        again.full_rebuild_hold_at(Some(Phase::Decoding));
        again.start().unwrap();
        let (seen, at) = watch(&again, |l| l.phase == Phase::Decoding && l.logs_done == 0).await;
        let at = at.unwrap_or_else(|| panic!("it was copied again: {seen:?}"));
        assert_eq!((at.days_done, at.logs_done), (0, 0), "{at:?}");
        again.full_rebuild_hold_at(None);
        let r = full_done(&again).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!((r.days_done, r.days_total), (DAYS, DAYS), "{r:#?}");
        assert_eq!((r.logs_done, r.logs_total), (DAYS * PER_DAY, DAYS * PER_DAY), "{r:#?}");
    });
}

/// "Pause" while it decodes keeps the days counted so far; "Start now" carries on and counts every day.
#[test]
fn a_pause_keeps_the_days_counted_and_start_now_counts_the_rest() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_days(&k, KEY, VIN, DAYS, LON).await;
        k.engine.idle().await;
        let car = car_of(&k, KEY);
        let e = k.engine.clone();
        // (held after the third day's second log until the pause is asked)
        e.full_rebuild_hold_after_logs(Some(2 * PER_DAY + 2));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let (seen, at) =
            watch(&e, |l| l.phase == Phase::Decoding && l.days_done >= 2 && l.logs_done < DAYS * PER_DAY - 1).await;
        assert!(at.is_some(), "caught it decoding: {seen:?}");
        e.full_rebuild_when(engine::full::When::Pause).unwrap();
        e.full_rebuild_hold_after_logs(None);
        e.idle().await;
        let paused = e.full_rebuild_status().unwrap().unwrap();
        assert!(paused.running() && paused.phase == Phase::Decoding, "{paused:#?}");
        assert!(paused.days_done >= 2 && paused.days_done < DAYS, "the days counted are kept: {paused:#?}");
        assert!(paused.days_done * PER_DAY <= paused.logs_done, "{paused:#?}");
        e.full_rebuild_when(engine::full::When::Now).unwrap();
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!((r.days_done, r.days_total), (DAYS, DAYS), "{r:#?}");
    });
}

/// A cancel while it decodes never counts the day under way: the run ends with the days whose logs were all
/// decoded.
#[test]
fn a_cancel_never_counts_the_day_under_way() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_days(&k, KEY, VIN, DAYS, LON).await;
        k.engine.idle().await;
        let car = car_of(&k, KEY);
        let e = k.engine.clone();
        // (held after the second day's first log until the cancel is asked)
        e.full_rebuild_hold_after_logs(Some(PER_DAY + 1));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let (seen, at) = watch(&e, |l| {
            l.phase == Phase::Decoding && l.days_done >= 1 && l.logs_done % PER_DAY == 1 && l.logs_done < 3 * PER_DAY
        })
        .await;
        assert!(at.is_some(), "caught it decoding: {seen:?}");
        assert!(e.cancel_full_rebuild().unwrap());
        e.full_rebuild_hold_after_logs(None);
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Cancelled, "{r:#?}");
        assert!(r.days_done < DAYS, "{r:#?}");
        assert!(r.days_done * PER_DAY <= r.logs_done, "only days whose logs are all decoded: {r:#?}");
        let end = r.parts[0].end.expect("the car's part ended");
        assert_eq!((end.days_done, end.logs_done), (r.days_done, r.logs_done), "{end:?}");
    });
}

/// A log of a day already counted that arrives after a kill (older than the logs left): the next start counts that
/// day only once its new log is decoded, then the days after it as the decoding passes them.
#[test]
fn a_late_log_takes_its_day_out_of_the_count_until_it_is_decoded() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_days(&k, KEY, VIN, DAYS, LON).await;
        k.engine.idle().await;
        let car = car_of(&k, KEY);
        // (every write waited for: a kill leaves a copy that the next start goes on with, whatever the disk)
        let each = || Options { workers: 2, full_sync: engine::FullSync::Each, ..Options::default() };
        let e = Engine::new(k.db.clone(), k.store.clone(), each());
        e.start().unwrap();
        e.full_rebuild_crash_after_logs(Some(2 * PER_DAY + 1));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        e.idle().await;
        let cut = e.full_rebuild_status().unwrap().unwrap();
        assert!(cut.running() && cut.phase == Phase::Decoding, "{cut:#?}");
        // the first day's evening, late
        send(&k, log_of(KEY, VIN, T0_MS + 20 * 3_600_000, 100, false, LON)).await;
        k.engine.idle().await;
        let all = DAYS * PER_DAY + 1;

        // held once the late log is decoded, the first of those left: no day is counted until the decoding passes on
        let again = Engine::new(k.db.clone(), k.store.clone(), each());
        again.full_rebuild_hold_after_logs(Some(1));
        again.start().unwrap();
        let late = 2 * PER_DAY + 1;
        let (seen, at) =
            watch(&again, |l| l.phase == Phase::Decoding && l.logs_total == all && l.logs_done == late).await;
        assert!(at.is_some(), "the late log decoded: {seen:?}");
        let none = |l: &Look| l.phase != Phase::Decoding || l.logs_total != all || l.days_done == 0;
        assert!(seen.iter().all(none), "the first day waits for its late log, and the second for the first: {seen:?}");
        // then held after the next, the third day's first
        again.full_rebuild_hold_after_logs(Some(2));
        let (more, at) = watch(&again, |l| l.logs_done == late + 1).await;
        assert!(at.is_some(), "{more:?}");
        let seen: Vec<Look> = seen.into_iter().chain(more).collect();
        again.full_rebuild_hold_after_logs(None);
        assert!(
            seen.iter().any(|l| l.phase == Phase::Decoding && l.days_done == 2 && l.logs_done < all - 3),
            "both counted again once the late log is decoded: {seen:?}"
        );
        for l in &seen {
            assert!(l.days_done <= l.days_total, "{l:?}");
        }
        let r = full_done(&again).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!((r.days_done, r.days_total), (DAYS, DAYS), "{r:#?}");
        assert_eq!((r.logs_done, r.logs_total), (all, all), "{r:#?}");
    });
}

/// A run of two cars: the second car's days count on top of the first's, as its logs are decoded, and each car's
/// part ends with its own days.
#[test]
fn a_second_cars_days_count_on_top_of_the_first_cars() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_days(&k, KEY, VIN, 2, LON).await;
        send_days(&k, KEY2, VIN2, 3, LON - 1.0).await;
        k.engine.idle().await;
        let (a, b) = (car_of(&k, KEY), car_of(&k, KEY2));
        assert_ne!(a, b);
        let e = k.engine.clone();
        e.full_rebuild_log_pause_for_tests(100);
        e.full_rebuild(None, engine::full::Reason::Owner, None).unwrap();
        let (seen, _) = watch(&e, |_| false).await;
        truthful(&seen);
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!((r.days_done, r.days_total), (5, 5), "{r:#?}");
        let days_of = |car| if car == a { 2 } else { 3 };
        for p in &r.parts {
            let end = p.end.expect("ended");
            assert_eq!((end.days_done, end.days_total), (days_of(p.car), days_of(p.car)), "{p:?}");
        }
        let first = days_of(r.cars[0]);
        let second: Vec<&Look> = seen.iter().filter(|l| l.index == 1 && l.phase == Phase::Decoding).collect();
        assert!(second.iter().all(|l| l.car_base_days == first), "{second:?}");
        assert!(
            second.iter().any(|l| l.days_done > first && l.logs_done < l.logs_total),
            "the second car's days climb while its logs are decoded: {second:?}"
        );
    });
}
