#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A full rebuild's stops (made-up data only): a pause then "Start now" while it decodes, and a kill after a
//! switch's shadow is gone and before the run moves on.

use dbc::{Mux, Profile, Signal};
use engine::query::{self, Paging, Period};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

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

#[derive(Clone, Copy)]
enum Minute {
    Drive,
    Parked,
    Charging,
    /// Parked, no GPS fix in it.
    Blind,
}

fn minute(i: u64, what: Minute) -> (String, Vec<u8>, Vec<u8>) {
    minute_at(T0_MS + i * 60_000, i, what)
}

/// A minute's log that starts at `start` (`i`: its number in the key's logs, the first carrying the VIN).
fn minute_at(start: u64, i: u64, what: Minute) -> (String, Vec<u8>, Vec<u8>) {
    minute_where(start, i, what, (LAT, LON))
}

/// [`minute_at`], its GPS fixes at `at` (latitude, longitude).
fn minute_where(start: u64, i: u64, what: Minute, at: (f64, f64)) -> (String, Vec<u8>, Vec<u8>) {
    minute_of(KEY, VIN, start, i, what, at)
}

/// [`minute_where`] of the CAN key `key` on the car `vin`.
fn minute_of(
    key: &str,
    vin: &[u8; 17],
    start: u64,
    i: u64,
    what: Minute,
    at: (f64, f64),
) -> (String, Vec<u8>, Vec<u8>) {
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
        let moving = matches!(what, Minute::Drive) && k < 500;
        let gear = if moving { 4.0 } else { 1.0 };
        log += &frame(t, &[("DI_gear", gear)]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", if moving { 36.0 } else { 0.0 })]);
        let amps = match what {
            Minute::Drive if moving => 25.0,
            Minute::Charging => -25.0,
            _ => 0.5,
        };
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", amps)]);
        let charging = matches!(what, Minute::Charging);
        log += &frame(t + 3, &[("BMS_uiChargeStatus", if charging { 3.0 } else { 0.0 })]);
        if k % 10 == 0 {
            // a drive moves at 36 km/h (0.01 km a second) for its first fifty seconds, half a kilometre in all: its
            // odometer from the minute's own to the next minute's, its fixes from half a kilometre west of `at` to
            // `at` (a degree of longitude is about 110 km here), so the minutes after it read as they do after a
            // parked one, and the timeline keeps it as a drive
            let driven_km = if matches!(what, Minute::Drive) { 0.01 * k.min(500) as f64 * 0.1 } else { 0.5 };
            let odo = 12_345.0 + i as f64 * 0.5 + if matches!(what, Minute::Drive) { driven_km } else { 0.0 };
            let lon = at.1 - (0.5 - driven_km) / 110.0;
            log += &frame(t + 4, &[("UI_odometer", odo)]);
            log += &frame(t + 5, &[("SOCUI292", 70.0)]);
            log += &frame(t + 5, &[("UI_Range", 200.0)]);
            if !matches!(what, Minute::Blind) {
                log += &frame(t + 6, &[("GPSLatitude04F", at.0), ("GPSLongitude04F", lon), ("GPSAccuracy04F", 5.0)]);
            }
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
    kit_with(Options { workers: 2, ..Options::default() })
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

async fn upload(k: &Kit, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = k.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete);
    k.judge.arrived(name).await.unwrap();
}

const N: u64 = 40;

async fn send_all(k: &Kit) {
    for i in 0..N {
        let what = match i {
            0 => Minute::Drive,
            2 | 3 => Minute::Charging,
            _ => Minute::Parked,
        };
        let (name, log, side) = minute(i, what);
        upload(k, &name, &log).await;
        upload(k, &format!("{name}.json"), &side).await;
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

/// Whether this is a car's lane's thread (a hook called for one of the lane's own pieces).
fn on_the_lane() -> bool {
    std::thread::current().name() == Some("engine-lane")
}

fn the_car(k: &Kit) -> u32 {
    k.db.car_for_key(KEY).unwrap().expect("a car for the key")
}

fn decoded(e: &Engine, car: u32) -> usize {
    query::system::logs(e, car, &Period::all(), &Paging::first(200))
        .unwrap()
        .body
        .items
        .iter()
        .filter(|l| l.decoded == "decoded")
        .count()
}

async fn full_done(e: &Engine) -> engine::full::FullRecord {
    for _ in 0..6000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if !r.running() {
            e.idle().await;
            return r;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the full rebuild did not end");
}

/// "Pause" then "Start now" while the car's logs are being decoded: the pause cancels the decoding's job and the "Start
/// now" clears the hold before the worker looks at the record again. The decoding cut short is carried on, never
/// switched in as the car's history.
#[test]
fn a_pause_and_start_now_while_decoding_never_switches_a_history_cut_short() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        // what the worker leaves behind as it goes (the switch done, before the Reconcile it asked for gets far)
        let at_exit = Arc::new(AtomicU64::new(u64::MAX));
        let (e2, a2) = (e.clone(), at_exit.clone());
        e.full_rebuild_exit_hook(Some(Arc::new(move || {
            a2.store(decoded(&e2, car) as u64, Ordering::SeqCst);
        })));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        // wait until a few logs are decoded, then pause and start it again at once (a double action in the UI)
        let mut met = false;
        for _ in 0..20_000 {
            let r = e.full_rebuild_status().unwrap().unwrap();
            if r.phase == engine::full::Phase::Decoding && r.logs_done >= 2 && r.logs_done + 5 < r.logs_total {
                e.full_rebuild_when(engine::full::When::Pause).unwrap();
                e.full_rebuild_when(engine::full::When::Now).unwrap();
                met = true;
                break;
            }
            if !r.running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        assert!(met, "never caught the decoding mid-way");
        let r = full_done(&e).await;
        let left = at_exit.load(Ordering::SeqCst);
        eprintln!(
            "status {:?}, logs {}/{} in the record, decoded logs in the history in use at the worker's exit: {left}/{N}",
            r.status, r.logs_done, r.logs_total
        );
        // after it all settles, the Reconcile the switch asked for decodes the rest in place
        let healed = tokio::task::block_in_place(|| decoded(&e, car));
        eprintln!("decoded logs once idle: {healed}/{N}");
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert!(
            r.logs_done == r.logs_total && left == N,
            "the run was switched with a cut-short decoding: logs {}/{}, decoded at exit {left}/{N}",
            r.logs_done,
            r.logs_total
        );
    });
}

/// A server stopped after a switch removed the shadow and before the run moved on to the next car (the record says
/// running, phase Switching, that car; no shadow; put back after a finished run, then a restart): the car is done,
/// not copied and decoded again.
#[test]
fn a_stop_after_the_shadow_went_is_a_car_switched_not_decoded_again() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, engine::full::FullStatus::Done);
        let mut rec: serde_json::Value =
            serde_json::from_slice(&k.db.kv().get("engine", "full-rebuild").unwrap().unwrap()).unwrap();
        rec["status"] = serde_json::json!("running");
        rec["phase"] = serde_json::json!("switching");
        rec["index"] = serde_json::json!(0);
        rec["switch_step"] = serde_json::json!("records");
        rec["finished_ms"] = serde_json::Value::Null;
        k.db.kv().put("engine", "full-rebuild", &serde_json::to_vec(&rec).unwrap()).unwrap();
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        let r2 = full_done(&again).await;
        eprintln!(
            "after restart: status {:?}, bytes copied {}, logs {}/{}, windows rebuilt {}",
            r2.status,
            r2.bytes_copied,
            r2.logs_done,
            r2.logs_total,
            again.full_rebuild_windows()
        );
        assert!(again.full_rebuild_windows() == 0, "the car switched already was copied and decoded again");
    });
}

/// The same stop with the car's keys or source order changed during the run (the switch owes a whole rebuild): the
/// whole rebuild is still asked after the restart, not lost with the shadow.
#[test]
fn a_stop_after_the_shadow_went_still_owes_the_whole_rebuild_a_key_change_asked() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, engine::full::FullStatus::Done);
        k.engine.idle().await;
        let mut rec: serde_json::Value =
            serde_json::from_slice(&k.db.kv().get("engine", "full-rebuild").unwrap().unwrap()).unwrap();
        rec["status"] = serde_json::json!("running");
        rec["phase"] = serde_json::json!("switching");
        rec["index"] = serde_json::json!(0);
        rec["switch_step"] = serde_json::json!("records");
        rec["finished_ms"] = serde_json::Value::Null;
        rec["switch_redo"] = serde_json::json!(true);
        k.db.kv().put("engine", "full-rebuild", &serde_json::to_vec(&rec).unwrap()).unwrap();
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        let before: Vec<u64> = again.jobs().iter().map(|j| j.id).collect();
        again.start().unwrap();
        let r2 = full_done(&again).await;
        assert_eq!(r2.status, engine::full::FullStatus::Done);
        let whole = again.jobs().into_iter().find(|j| {
            !before.contains(&j.id)
                && j.car == Some(car)
                && j.kind == "car"
                && j.causes.iter().any(|c| c.code == "full_rebuild")
        });
        assert!(whole.is_some(), "no whole rebuild asked after the restart: {:#?}", again.jobs());
        again.idle().await;
    });
}

/// A Pause pressed while the car is copied beside its history (no decoding job yet to stop): the decoding that follows
/// stops before its logs, not after all of them.
#[test]
fn a_pause_pressed_while_the_car_is_copied_stops_it_before_its_decoding() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let at_exit = Arc::new(AtomicU64::new(u64::MAX));
        let (e2, a2) = (e.clone(), at_exit.clone());
        e.full_rebuild_exit_hook(Some(Arc::new(move || {
            let r = e2.full_rebuild_status().unwrap().unwrap();
            a2.store(r.logs_done, Ordering::SeqCst);
        })));
        e.full_rebuild_hold_at(Some(engine::full::Phase::Copying));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let mut met = false;
        for _ in 0..20_000 {
            let r = e.full_rebuild_status().unwrap().unwrap();
            if r.phase == engine::full::Phase::Copying {
                met = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        assert!(met, "never at Copying");
        e.full_rebuild_when(engine::full::When::Pause).unwrap();
        e.full_rebuild_hold_at(None);
        for _ in 0..60_000 {
            if at_exit.load(Ordering::SeqCst) != u64::MAX {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let done = at_exit.load(Ordering::SeqCst);
        e.cancel_full_rebuild().unwrap();
        let _ = full_done(&e).await;
        assert!(done != u64::MAX, "the worker never exited");
        assert!(done < N, "the pause pressed while copying did not stop the decoding: {done}/{N} logs decoded");
    });
}

use engine::full::{FullStatus, Phase, SwitchStep, SwitchTest, When};

/// Waits for the run to end, doing what the web side's watch does every 2 s meanwhile (a worker gone, or a switch
/// to try again: started again).
async fn full_done_ticking(e: &Engine) -> engine::full::FullRecord {
    for _ in 0..6000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if !r.running() {
            e.idle().await;
            return r;
        }
        e.full_rebuild_tick();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the full rebuild did not end: {:#?}", e.full_rebuild_status().unwrap());
}

/// Waits until the status says the switch is at `step`.
fn at_step(e: &Engine, step: SwitchStep) -> engine::full::FullRecord {
    for _ in 0..60_000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if r.running() && r.phase == Phase::Switching && r.switch_step == Some(step) {
            return r;
        }
        assert!(r.running(), "ended before {step:?}: {r:#?}");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("never at {step:?}");
}

/// Whether the car's history is the one the run made (every log decoded, made with this server's decoding).
fn switched(k: &Kit, e: &Engine, car: u32) -> bool {
    tokio::task::block_in_place(|| decoded(e, car)) == N as usize
        && engine::full::car_version(&k.db, car).unwrap() == Some(engine::full::derived_version())
}

/// A panic of the worker in the switch, before and after the car's folder was swapped: the run is not stuck (no
/// worker noted while none is there), says where it panicked, and the next look tries the switch again and finishes.
#[test]
fn a_worker_panic_mid_switch_is_tried_again_and_finishes() {
    for step in [SwitchStep::KeepingIds, SwitchStep::Records, SwitchStep::AfterSwitch] {
        let rt = rt();
        rt.block_on(async {
            let k = kit();
            send_all(&k).await;
            k.engine.idle().await;
            let car = the_car(&k);
            let e = k.engine.clone();
            e.full_rebuild_retry_base_ms(200);
            e.full_rebuild_switch_test(Some((step, SwitchTest::Panic(1))));
            e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            // the worker panics, goes, and leaves the switch to be tried again (no tick yet)
            let mut gone = None;
            for _ in 0..60_000 {
                let r = e.full_rebuild_status().unwrap().unwrap();
                if r.retry_at_ms.is_some() && e.full_worker_alive().unwrap() == Some(false) {
                    gone = Some(r);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let r = gone.unwrap_or_else(|| panic!("{step:?}: the worker's panic was not noted"));
            assert!(r.running() && r.phase == Phase::Switching && r.switch_attempts == 1, "{r:#?}");
            assert!(
                r.errors.iter().any(|x| x.message.contains("panicked at") && x.message.contains("a test's panic")),
                "the panic's place and message are not in the errors: {:#?}",
                r.errors
            );
            assert!(
                !r.stalled(
                    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
                ),
                "a switch waiting to be tried again is not a stall"
            );
            let r = full_done_ticking(&e).await;
            assert_eq!(r.status, FullStatus::Done, "{step:?}: {r:#?}");
            assert!(switched(&k, &e, car), "{step:?}: the car is not on its new history");
            assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
            assert_eq!(e.queued(), 0, "the worker's work is still counted as outstanding");
        });
    }
}

/// A panic every time: the run fails after its tries, and once the car's folder was swapped it never says the old
/// history was kept.
#[test]
fn a_switch_that_panics_every_time_fails_after_its_tries() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_retry_base_ms(1);
        e.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::Panic(100))));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done_ticking(&e).await;
        e.full_rebuild_switch_test(None);
        assert_eq!(r.status, FullStatus::Failed, "{r:#?}");
        assert_eq!(r.switch_attempts, engine::full::SWITCH_ATTEMPTS);
        assert!(r.switch_unfinished, "the car was swapped: the old history was not kept");
        // started again, it makes the car whole
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done_ticking(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(switched(&k, &e, car));
    });
}

/// A stop of the server at each point of the switch (before the swap, after it, between its renames), then a start
/// over the same data: the switch is finished and the car is on its new history.
#[test]
fn a_restart_mid_switch_finishes_it() {
    for at in ["before the swap", "after the swap", "between the renames"] {
        let rt = rt();
        rt.block_on(async {
            let k = kit();
            send_all(&k).await;
            k.engine.idle().await;
            let car = the_car(&k);
            let e = k.engine.clone();
            match at {
                "before the swap" => e.full_rebuild_switch_test(Some((SwitchStep::CarryingImports, SwitchTest::Crash))),
                "after the swap" => e.full_rebuild_switch_test(Some((SwitchStep::Swapping, SwitchTest::Crash))),
                _ => {
                    e.full_rebuild_switch_test(Some((SwitchStep::CopyingSeries, SwitchTest::Hold)));
                }
            }
            e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            if at == "between the renames" {
                at_step(&e, SwitchStep::CopyingSeries);
                k.db.crash_at(Some(db::Crash::BetweenSwapRenames));
                e.full_rebuild_switch_test(None);
            }
            for _ in 0..60_000 {
                if e.full_worker_alive().unwrap() == Some(false) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let r = e.full_rebuild_status().unwrap().unwrap();
            assert!(r.running() && r.phase == Phase::Switching, "{at}: {r:#?}");
            if at == "between the renames" {
                assert!(k.db.adopt_pending().unwrap(), "the renames were not cut off");
            }
            let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
            again.start().unwrap();
            let r = full_done(&again).await;
            assert_eq!(r.status, FullStatus::Done, "{at}: {r:#?}");
            assert!(!k.db.adopt_pending().unwrap());
            assert!(switched(&k, &again, car), "{at}: the car is not on its new history");
            assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
        });
    }
}

/// Cancel and Pause pressed while the car is switched: the switch is finished first (no car half switched), then
/// the run ends cancelled, or (paused at its last car: no car left to wait) done.
#[test]
fn cancel_or_pause_during_the_switch_finishes_it_first() {
    for what in ["cancel", "pause", "cancel with the worker gone"] {
        let rt = rt();
        rt.block_on(async {
            let k = kit();
            send_all(&k).await;
            k.engine.idle().await;
            let car = the_car(&k);
            let e = k.engine.clone();
            if what == "cancel with the worker gone" {
                // its switch waits a long time to be tried again
                e.full_rebuild_retry_base_ms(3_600_000);
                e.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::Panic(1))));
            } else {
                e.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::Hold)));
            }
            e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            if what == "cancel with the worker gone" {
                for _ in 0..60_000 {
                    if e.full_rebuild_status().unwrap().unwrap().retry_at_ms.is_some()
                        && e.full_worker_alive().unwrap() == Some(false)
                    {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            } else {
                at_step(&e, SwitchStep::Records);
            }
            match what {
                "pause" => {
                    e.full_rebuild_when(When::Pause).unwrap();
                }
                _ => {
                    assert!(e.cancel_full_rebuild().unwrap());
                }
            }
            e.full_rebuild_switch_test(None);
            if what == "pause" {
                // (the pause is of the cars still to do: the car switched was the last, so none is left to wait)
                let r = full_done(&e).await;
                assert_eq!((r.status, r.index), (FullStatus::Done, 1), "{r:#?}");
                assert!(switched(&k, &e, car), "pause: the car was left half switched");
            } else {
                let r = full_done(&e).await;
                assert_eq!(r.status, FullStatus::Cancelled, "{what}: {r:#?}");
                assert!(switched(&k, &e, car), "{what}: the car was left half switched");
            }
            assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
        });
    }
}

/// An admin's ask for another car while the switch of the car under way waits to be tried again starts no worker:
/// the switch is not tried before its wait ends (its attempts and its time to try again are as they were), so its
/// admins never see that wait end early for an ask they cannot see.
#[test]
fn another_cars_ask_starts_no_worker_while_the_switch_waits_to_be_tried_again() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_retry_base_ms(3_600_000);
        e.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::Panic(1))));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let before = switch_to_try_again(&e);
        // (the next attempt would be let through: one made early would end the wait at once)
        e.full_rebuild_switch_test(None);
        let other = car + 1;
        let causes = vec![engine::versions::Cause::owner(Some("someone"))];
        e.full_rebuild_for(vec![(other, causes)], false, engine::full::Reason::Owner, Some("someone".into()), None)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let r = e.full_rebuild_status().unwrap().unwrap();
        let alive = e.full_worker_alive().unwrap();
        assert_eq!(
            (r.retry_at_ms, r.switch_attempts, r.phase, alive),
            (before.retry_at_ms, before.switch_attempts, engine::full::Phase::Switching, Some(false)),
            "{r:#?}"
        );
        assert!(r.cars.contains(&other), "{r:#?}");
        // (cancelled: the switch is finished first, then the run ends)
        assert!(e.cancel_full_rebuild().unwrap());
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Cancelled, "{r:#?}");
        assert!(switched(&k, &e, car));
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
    });
}

/// The status names each step of the switch as it starts.
#[test]
fn the_status_names_each_step_of_the_switch() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let steps = [
            SwitchStep::WaitingForLock,
            SwitchStep::CarryingImports,
            SwitchStep::KeepingIds,
            SwitchStep::CopyingSeries,
            SwitchStep::Swapping,
            SwitchStep::Records,
            SwitchStep::AfterSwitch,
        ];
        e.full_rebuild_switch_test(Some((steps[0], SwitchTest::Hold)));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        for (i, step) in steps.iter().enumerate() {
            let r = at_step(&e, *step);
            assert!(!r.stalled(r.last_progress_ms + 1), "{step:?}");
            e.full_rebuild_switch_test(steps.get(i + 1).map(|s| (*s, SwitchTest::Hold)));
        }
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(switched(&k, &e, car));
    });
}

/// A job's steps holding the car's lock one after the other (as a rebuild's days do): the switch waiting for the
/// lock is let in between them, and its wait says what holds the car (the name the test's hold gives itself).
#[test]
fn a_job_holding_the_cars_lock_lets_the_switch_in() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // a "job" on the car's lock: 1.5 s steps, back to back (the lock is not fair), letting live work in between
        let (e2, stop2) = (e.clone(), stop.clone());
        let job = std::thread::spawn(move || {
            while !stop2.load(Ordering::SeqCst) {
                e2.hold_car_lock_for_tests(car, std::time::Duration::from_millis(1500));
            }
        });
        // (the job at work before the run is asked for, however slow the machine)
        while !e.car_lock_held_for_tests(car) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let asked = std::time::Instant::now();
        let turns_before = e.lane_turns_for_tests(car);
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let mut waited_for = None;
        for _ in 0..600_000 {
            let r = e.full_rebuild_status().unwrap().unwrap();
            // (the copy and the switch both wait for the car; whichever waited past a moment noted what held it: the
            // switch, let in between the job's steps, may get the car before its wait is noted)
            if waited_for.is_none() {
                waited_for = r.switch_waiting_for.clone();
            }
            if !r.running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        // (the run's own time: its copy and switch let in between the job's steps. What the switch sends after it
        // (its API data built in, the look at the car's logs) takes the car as a job does, not as live work: it
        // waits for the test's job to end, never let in, so the job stops before that is waited for)
        let done_in = asked.elapsed();
        stop.store(true, Ordering::SeqCst);
        job.join().unwrap();
        let r = full_done(&e).await;
        // (what the run cost: its time, the car's lane's turns, the waits for the car's lock as live work)
        eprintln!(
            "the full rebuild done {:?} after it was asked for (before it, {turns_before} lane turns): {} lane turns, \
             {:?}",
            done_in,
            e.lane_turns_for_tests(car),
            e.car_lock_waits_for_tests(car)
        );
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(switched(&k, &e, car));
        assert!(
            waited_for.as_deref().is_some_and(|w| w.contains("a test's hold")),
            "the wait did not say what held the car: {waited_for:?}"
        );
    });
}

/// A rebuild of the car's positions noted (a GPS layout change not done yet) while a full rebuild of the car runs:
/// the look at the car (each start sends one) leaves it to the full rebuild, never decoding every log once more in
/// place under the car's lock (hours on a long history, the full rebuild waiting behind it); and the switch, its
/// logs all decoded with the layout of now, owes no such rebuild after.
#[test]
fn a_noted_positions_redo_waits_for_the_full_rebuild_and_is_not_owed_after() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.note_positions_redo_for_tests(car).unwrap();
        e.full_rebuild_hold_at(Some(Phase::Decoding));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        for _ in 0..60_000 {
            if e.full_rebuild_status().unwrap().unwrap().phase == Phase::Decoding {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let before = e.stats().logs_decoded;
        e.reconcile(Some(car));
        // (the full rebuild's worker is outstanding too: the look is done once only it is)
        for _ in 0..60_000 {
            if e.queued() <= 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert_eq!(e.stats().logs_decoded, before, "the positions were redone in place while the full rebuild ran");
        assert!(e.positions_redo_noted(car).unwrap(), "the note stays on the history in use until the switch");
        e.full_rebuild_hold_at(None);
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(!e.positions_redo_noted(car).unwrap(), "a switch with the same layout owes no positions rebuild");
        assert!(switched(&k, &e, car));
    });
}

/// The same note with the full rebuild cancelled: the history in use keeps it, and the look at the car does it then.
#[test]
fn a_noted_positions_redo_is_done_once_the_full_rebuild_is_cancelled() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.note_positions_redo_for_tests(car).unwrap();
        e.full_rebuild_hold_at(Some(Phase::Decoding));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        e.cancel_full_rebuild().unwrap();
        e.full_rebuild_hold_at(None);
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Cancelled);
        e.idle().await;
        assert!(!e.positions_redo_noted(car).unwrap(), "the noted rebuild was not done after the cancel");
    });
}

/// A switch paused before it touched the car (stopped at the start of its phase, then paused): no worker is started
/// for it again and again, and none is said to be gone.
#[test]
fn a_paused_switch_that_never_touched_the_car_waits_quietly() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_crash_at(Some(Phase::Switching));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        for _ in 0..60_000 {
            let r = e.full_rebuild_status().unwrap().unwrap();
            if r.phase == Phase::Switching && !e.full_rebuild_worker() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        e.full_rebuild_when(When::Pause).unwrap();
        for _ in 0..20 {
            e.full_rebuild_tick();
            std::thread::sleep(std::time::Duration::from_millis(10));
            assert!(!e.full_rebuild_worker(), "a worker was started for a paused switch that never touched the car");
        }
        assert_eq!(e.full_worker_alive().unwrap(), None);
        e.full_rebuild_when(When::Now).unwrap();
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(switched(&k, &e, car));
    });
}

/// A switch stopped after the car's folder was swapped, with a positions rebuild noted on the history it replaces:
/// the look at the car meanwhile leaves the note to the switch (never redoing every log in place on a car half
/// switched), and a stop half way through its records carries the history in use's part of them once it goes on.
#[test]
fn a_half_switched_car_is_left_to_its_switch_and_its_records_are_carried_across_a_stop() {
    for (at, pause) in [(SwitchTest::Crash, false), (SwitchTest::CrashMidway, false), (SwitchTest::Crash, true)] {
        let rt = rt();
        rt.block_on(async {
            let k = kit();
            send_all(&k).await;
            k.engine.idle().await;
            let car = the_car(&k);
            let e = k.engine.clone();
            e.note_positions_redo_for_tests(car).unwrap();
            e.full_rebuild_switch_test(Some((SwitchStep::Records, at)));
            e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            for _ in 0..60_000 {
                let r = e.full_rebuild_status().unwrap().unwrap();
                if r.switch_step == Some(SwitchStep::Records) && !e.full_rebuild_worker() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let carry = format!("car/{car}/full_carry");
            assert_eq!(k.db.kv().get("engine", &carry).unwrap().is_some(), at == SwitchTest::CrashMidway, "{at:?}");
            if pause {
                // (a pause of a switch that touched the car: the car stays the switch's)
                e.full_rebuild_when(When::Pause).unwrap();
            }
            let before = e.stats().logs_decoded;
            e.reconcile(Some(car));
            for _ in 0..60_000 {
                if e.queued() == 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            assert_eq!(
                e.stats().logs_decoded,
                before,
                "{at:?}: the positions were redone in place on a half-switched car"
            );
            if pause {
                e.full_rebuild_when(When::Now).unwrap();
            }
            let r = full_done_ticking(&e).await;
            assert_eq!(r.status, FullStatus::Done, "{at:?}: {r:#?}");
            assert!(switched(&k, &e, car), "{at:?}");
            assert!(!e.positions_redo_noted(car).unwrap(), "{at:?}");
            assert!(k.db.kv().get("engine", &carry).unwrap().is_none(), "{at:?}: the carried part was left behind");
        });
    }
}

/// The owner's case: a long build of the car's stored API data begun before its full rebuild came to it (many
/// spans noted, each taking a while with the car held). Once the run comes to the car, the build stops at its next
/// span and the run gets the car: it ends well before the build would have.
#[test]
fn a_long_build_of_api_data_lets_the_switch_through_between_its_spans() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // twelve spans of made-up API data to build, far enough apart not to be joined, each taking 700 ms
        const SPANS: u64 = 12;
        let spans: Vec<(u64, u64)> =
            (0..SPANS).map(|i| (T0_MS + (i + 1) * 3 * 3_600_000, T0_MS + (i + 1) * 3 * 3_600_000 + 60_000)).collect();
        k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &serde_json::to_vec(&spans).unwrap()).unwrap();
        e.noted_spans_pause_for_tests(700);
        // the build begun first (as at a start, before the run), then the run asked for
        let before = e.noted_spans_for_tests();
        e.api_build_for_tests(car);
        for _ in 0..60_000 {
            if e.noted_spans_for_tests() > before {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(e.noted_spans_for_tests() > before, "the build never began");
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        // (counted as the run ends: what follows the switch builds the rest of the note into the new history)
        let mut built = u64::MAX;
        for _ in 0..60_000 {
            if !e.full_rebuild_status().unwrap().unwrap().running() {
                built = e.noted_spans_for_tests() - before;
                e.noted_spans_pause_for_tests(0);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(switched(&k, &e, car));
        assert!(built < SPANS, "the switch waited for the whole build ({built} of {SPANS} spans)");
    });
}

/// The API samples of `minutes` minutes from `t`, a minute apart (made-up values), stored at once.
fn store_api(e: &Engine, car: u32, t: u64, minutes: u64) {
    let samples = (0..minutes)
        .map(|i| model::Sample { t_ms: t + i * 60_000, soc: Some(70.0), ..model::Sample::default() })
        .collect();
    e.api_store_for_tests(model::Input::TeslaApi, car, samples, Vec::new()).unwrap();
}

/// The API data the history in use has noted to build, as the switch left it (the car's record in the db).
fn api_noted(k: &Kit, car: u32) -> Vec<(u64, u64)> {
    k.db.kv()
        .get("engine", &format!("car/{car}/api_dirty"))
        .unwrap()
        .map(|v| serde_json::from_slice(&v).unwrap())
        .unwrap_or_default()
}

/// Calls `f` once, from the run's worker, the instant the car is copied beside its history (its last pass done, the
/// car not held).
fn once_copied(e: &Engine, f: impl Fn() + Send + Sync + 'static) -> Arc<std::sync::atomic::AtomicBool> {
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d = done.clone();
    e.full_rebuild_seed_hook(Some(Arc::new(move || {
        if !d.swap(true, Ordering::SeqCst) {
            f();
        }
    })));
    done
}

/// API data stored while the car is copied, after the copy's last pass (so not in the copy), is built into the new
/// history at the switch: the switch notes its span, though the history in use had noted it and its input's newest
/// data had moved before the copy was done.
#[test]
fn api_data_stored_just_after_the_copys_last_pass_is_built_in_at_the_switch() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let t = T0_MS + 3 * 3_600_000;
        let e2 = e.clone();
        let stored = once_copied(&e, move || store_api(&e2, car, t, 5));
        e.full_rebuild_switch_test(Some((SwitchStep::AfterSwitch, SwitchTest::Hold)));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_step(&e, SwitchStep::AfterSwitch);
        e.full_rebuild_seed_hook(None);
        assert!(stored.load(Ordering::SeqCst), "the hook was never called");
        let noted = api_noted(&k, car);
        e.full_rebuild_switch_test(None);
        assert!(
            noted.iter().any(|&(a, b)| a <= t && b > t + 4 * 60_000),
            "the API data stored after the copy's last pass is not built in: {noted:?}"
        );
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
    });
}

/// API data stored during the run inside a span the history in use had noted at the seed, and older than its input's
/// newest (a backfill, a batch sent again: neither the note nor the newest data moves), is built into the new history
/// at the switch.
#[test]
fn api_data_stored_during_the_run_inside_a_span_noted_before_is_built_in_at_the_switch() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // the input's newest data a day on, and a long span noted before the run, not built yet
        store_api(&e, car, T0_MS + 86_400_000, 1);
        let (a, b) = (T0_MS + 3_600_000, T0_MS + 20 * 3_600_000);
        k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &serde_json::to_vec(&[(a, b)]).unwrap()).unwrap();
        let t = T0_MS + 5 * 3_600_000;
        let e2 = e.clone();
        let stored = once_copied(&e, move || store_api(&e2, car, t, 5));
        e.full_rebuild_switch_test(Some((SwitchStep::AfterSwitch, SwitchTest::Hold)));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_step(&e, SwitchStep::AfterSwitch);
        e.full_rebuild_seed_hook(None);
        assert!(stored.load(Ordering::SeqCst), "the hook was never called");
        let noted = api_noted(&k, car);
        e.full_rebuild_switch_test(None);
        assert!(
            noted.iter().any(|&(x, y)| x <= t && y > t + 4 * 60_000),
            "the API data stored inside a span noted before is not built in: {noted:?}"
        );
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(
            k.db.kv().get("engine", &format!("car/{car}/api_since_seed")).unwrap().is_none(),
            "the run's note of the API data stored was left behind"
        );
    });
}

/// The switch deletes the car's note of the API data stored since its seed under the car's lock: an input's store,
/// which adds its span to the note by a read and a write under that lock, cannot write it back in between.
#[test]
fn the_switch_deletes_the_note_of_the_api_data_stored_under_the_car_s_lock() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let (called, held) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (c, h, e2) = (called.clone(), held.clone(), e.clone());
        e.full_rebuild_since_seed_end_hook(Some(Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
            if e2.car_lock_held_for_tests(car) {
                h.fetch_add(1, Ordering::SeqCst);
            }
        })));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&e).await;
        e.full_rebuild_since_seed_end_hook(None);
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!(called.load(Ordering::SeqCst), 1, "the switch never deleted the note");
        assert_eq!(held.load(Ordering::SeqCst), 1, "the note was deleted without the car's lock");
        assert!(k.db.kv().get("engine", &format!("car/{car}/api_since_seed")).unwrap().is_none());
    });
}

/// A job of the car waiting for its lock while the switch holds it, then holding it step after step (the lock is not
/// fair: it takes it back at once after each): the switch, which takes the car's lock again after the shadow goes to
/// delete its note of the API data stored since the seed, is let in between the job's steps and ends promptly, not
/// at the job's end.
#[test]
fn a_job_holding_the_cars_lock_after_the_switchs_records_lets_the_switch_end() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let called = Arc::new(AtomicU64::new(0));
        let (c, e2) = (called.clone(), e.clone());
        e.full_rebuild_since_seed_end_hook(Some(Arc::new(move || {
            if e2.car_lock_held_for_tests(car) {
                c.fetch_add(1, Ordering::SeqCst);
            }
        })));
        e.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::Hold)));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_step(&e, SwitchStep::Records);
        // the "job": its first step waits for the lock the switch holds now, then 1.5 s steps back to back
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (e3, stop2) = (e.clone(), stop.clone());
        let job = std::thread::spawn(move || {
            while !stop2.load(Ordering::SeqCst) {
                e3.hold_car_lock_for_tests(car, std::time::Duration::from_millis(1500));
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        let released = std::time::Instant::now();
        e.full_rebuild_switch_test(None);
        let mut r = e.full_rebuild_status().unwrap().unwrap();
        while r.running() && released.elapsed() < std::time::Duration::from_secs(20) {
            std::thread::sleep(std::time::Duration::from_millis(5));
            r = e.full_rebuild_status().unwrap().unwrap();
        }
        let took = released.elapsed();
        let still_running = r.running();
        stop.store(true, Ordering::SeqCst);
        job.join().unwrap();
        let r = full_done(&e).await;
        e.full_rebuild_since_seed_end_hook(None);
        assert!(!still_running, "the switch was kept waiting for the car by the job ({took:?})");
        assert!(took < std::time::Duration::from_secs(12), "the switch waited {took:?} for the car");
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(switched(&k, &e, car));
        assert_eq!(called.load(Ordering::SeqCst), 1, "the note was not deleted under the car's lock");
        assert!(k.db.kv().get("engine", &format!("car/{car}/api_since_seed")).unwrap().is_none());
    });
}

/// The API data noted on the history in use, set to `spans` (made up: nothing built yet).
fn set_api_noted(k: &Kit, car: u32, spans: &[(u64, u64)]) {
    k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &serde_json::to_vec(spans).unwrap()).unwrap();
}

/// Waits until the switch stopped once, its worker gone, waiting to be tried again (no tick yet).
fn switch_to_try_again(e: &Engine) -> engine::full::FullRecord {
    for _ in 0..60_000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if r.retry_at_ms.is_some() && e.full_worker_alive().unwrap() == Some(false) {
            return r;
        }
        assert!(r.running(), "ended before the switch was to be tried again: {r:#?}");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("the switch never stopped to be tried again");
}

/// API data stored after the seed exactly over a span the history in use had noted then (a batch sent again: the note
/// does not change) is built into the new history when the switch stops just after its records and is tried again:
/// what was stored since the seed is noted until the shadow goes, not only until the records are switched.
#[test]
fn api_data_stored_again_after_the_seed_is_built_in_by_a_switch_tried_again_after_its_records() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // the input's newest data a day on (what is stored below never moves it), then five minutes noted before the
        // run, not built yet: the span their store notes, alone
        store_api(&e, car, T0_MS + 86_400_000, 1);
        set_api_noted(&k, car, &[]);
        let t = T0_MS + 3 * 3_600_000;
        store_api(&e, car, t, 5);
        let then = api_noted(&k, car);
        assert_eq!(then.len(), 1, "{then:?}");
        let (a, b) = then[0];
        assert!(a <= t && b > t + 4 * 60_000, "{then:?}");
        // the same five minutes sent again just after the copy
        let e2 = e.clone();
        let stored = once_copied(&e, move || store_api(&e2, car, t, 5));
        e.full_rebuild_retry_base_ms(1);
        e.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::FailAfter)));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = switch_to_try_again(&e);
        e.full_rebuild_seed_hook(None);
        assert!(stored.load(Ordering::SeqCst), "the hook was never called");
        assert_eq!(r.switch_step, Some(SwitchStep::Records), "{r:#?}");
        e.full_rebuild_switch_test(Some((SwitchStep::AfterSwitch, SwitchTest::Hold)));
        // tried again, held once it is done
        let mut held = None;
        for _ in 0..60_000 {
            let r = e.full_rebuild_status().unwrap().unwrap();
            if r.running() && r.phase == Phase::Switching && r.switch_step == Some(SwitchStep::AfterSwitch) {
                held = Some(r);
                break;
            }
            assert!(r.running(), "ended before the switch was tried again: {r:#?}");
            e.full_rebuild_tick();
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let r = held.unwrap_or_else(|| panic!("the switch was never tried again"));
        assert_eq!(r.switch_attempts, 1, "{r:#?}");
        let noted = api_noted(&k, car);
        e.full_rebuild_switch_test(None);
        assert!(
            noted.iter().any(|&(x, y)| x <= a && y >= b),
            "the API data stored again after the seed is not built in by the switch tried again: {noted:?}"
        );
        let r = full_done_ticking(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(switched(&k, &e, car));
    });
}

/// A run that failed and whose end could not be written goes on (its record still says it runs): the cars' notes of
/// the API data stored since their seed stay for its switch, and go once the run's end is written.
#[test]
fn a_failed_run_whose_end_was_not_written_keeps_its_note_of_the_api_data_stored() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let since = format!("car/{car}/api_since_seed");
        e.full_rebuild_switch_test(Some((SwitchStep::CarryingImports, SwitchTest::Fail)));
        e.full_rebuild_fail_end_put();
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        for _ in 0..60_000 {
            if !e.full_rebuild_end_put_fail_pending() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!e.full_rebuild_end_put_fail_pending(), "the run's end was never written");
        let r = e.full_rebuild_status().unwrap().unwrap();
        assert!(r.running(), "{r:#?}");
        assert!(
            k.db.kv().get("engine", &since).unwrap().is_some(),
            "the note of the API data stored since the seed went with an end that was not written"
        );
        // it goes on (as the next look after a while does) once its worker is gone, and ends: the note goes then
        for _ in 0..60_000 {
            if e.full_worker_alive().unwrap() == Some(false) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(e.full_worker_alive().unwrap(), Some(false));
        e.full_rebuild_when(When::Now).unwrap();
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(switched(&k, &e, car));
        assert!(k.db.kv().get("engine", &since).unwrap().is_none(), "the run's note was left behind");
    });
}

/// A run seeded before the switch was told what was stored since the seed (no such note: the API data the history in
/// use noted at the seed is what it goes by) still builds in API data stored after the copy's last pass: the note it
/// goes by is taken before the copy, not after.
#[test]
fn api_data_stored_after_the_copy_is_built_in_by_a_run_with_no_note_of_it() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // the input's newest data a day on (what is stored below never moves it), nothing noted before the run
        store_api(&e, car, T0_MS + 86_400_000, 1);
        set_api_noted(&k, car, &[]);
        let t = T0_MS + 3 * 3_600_000;
        let (e2, k2) = (e.clone(), k.db.clone());
        let stored = once_copied(&e, move || {
            store_api(&e2, car, t, 5);
            // (as a run seeded before the note was kept)
            k2.kv().delete("engine", &format!("car/{car}/api_since_seed")).unwrap();
        });
        e.full_rebuild_switch_test(Some((SwitchStep::AfterSwitch, SwitchTest::Hold)));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_step(&e, SwitchStep::AfterSwitch);
        e.full_rebuild_seed_hook(None);
        assert!(stored.load(Ordering::SeqCst), "the hook was never called");
        let noted = api_noted(&k, car);
        e.full_rebuild_switch_test(None);
        assert!(
            noted.iter().any(|&(a, b)| a <= t && b > t + 4 * 60_000),
            "the API data stored after the copy's last pass is not built in: {noted:?}"
        );
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
    });
}

/// A run that failed half way through a car's records (its worker panicking there every time) leaves the car to the
/// next run, never redone in place; and the next run carries the history in use's part of the records (its inputs'
/// days and times), kept by the failed one, with what came since.
#[test]
fn a_run_failed_half_way_through_the_records_is_finished_by_the_next_with_the_inputs_kept() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // made-up inputs' days in the car's record, as an API input leaves them
        let key = format!("car/{car}");
        let mut meta: serde_json::Value =
            serde_json::from_slice(&k.db.kv().get("engine", &key).unwrap().unwrap()).unwrap();
        meta["api_days"] = serde_json::json!([20454]);
        meta["api_last_ms"] = serde_json::json!(1_767_225_600_000u64);
        k.db.kv().put("engine", &key, &serde_json::to_vec(&meta).unwrap()).unwrap();
        e.note_positions_redo_for_tests(car).unwrap();
        e.full_rebuild_retry_base_ms(1);
        e.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::PanicMidway(100))));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let before_end = e.stats().logs_decoded;
        let r = full_done_ticking(&e).await;
        e.full_rebuild_switch_test(None);
        assert_eq!(r.status, FullStatus::Failed, "{r:#?}");
        assert!(r.switch_unfinished);
        assert_eq!(e.stats().logs_decoded, before_end, "the half-switched car was redone in place after the failure");
        assert!(k.db.kv().get("engine", &format!("car/{car}/full_carry")).unwrap().is_some());
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(switched(&k, &e, car));
        let meta: serde_json::Value = serde_json::from_slice(&k.db.kv().get("engine", &key).unwrap().unwrap()).unwrap();
        assert_eq!(meta["api_days"], serde_json::json!([20454]), "the inputs' days were lost: {meta}");
        assert_eq!(meta["api_last_ms"], serde_json::json!(1_767_225_600_000u64));
        assert!(k.db.kv().get("engine", &format!("car/{car}/full_carry")).unwrap().is_none());
    });
}

/// Live data keeps reaching the history in use while a full rebuild of the car decodes: a log uploaded meanwhile is
/// recorded within seconds, not once the run ends.
#[test]
fn a_log_that_arrives_while_the_full_rebuild_decodes_is_recorded_at_once() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // every log of the shadow a little slow, so the run decodes for a while
        e.full_rebuild_log_pause_for_tests(300);
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        for _ in 0..60_000 {
            let r = e.full_rebuild_status().unwrap().unwrap();
            if r.phase == Phase::Decoding && r.logs_done >= 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let (name, log, side) = minute(N, Minute::Parked);
        let t = std::time::Instant::now();
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        let mut took = None;
        for _ in 0..60_000 {
            if tokio::task::block_in_place(|| decoded(&e, car)) == N as usize + 1 {
                took = Some(t.elapsed());
                break;
            }
            if !e.full_rebuild_status().unwrap().unwrap().running() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let running = e.full_rebuild_status().unwrap().unwrap().running();
        e.full_rebuild_log_pause_for_tests(0);
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        let took = took.unwrap_or_else(|| panic!("the live log was not recorded while the full rebuild ran"));
        assert!(running, "the live log was recorded only once the run ended");
        assert!(took < std::time::Duration::from_secs(10), "the live log took {took:?}");
    });
}

/// Live data keeps reaching the history in use while the car is copied beside it (a slow disk: every file the copy
/// takes waits): a log uploaded meanwhile is recorded within seconds, not once the copy is done.
#[test]
fn a_log_that_arrives_while_the_car_is_copied_is_recorded_at_once() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        k.db.pause_copies(std::time::Duration::from_millis(150));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        for _ in 0..60_000 {
            if e.full_rebuild_status().unwrap().unwrap().phase == Phase::Copying {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let (name, log, side) = minute(N, Minute::Parked);
        let t = std::time::Instant::now();
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        let mut took = None;
        let mut copying = false;
        for _ in 0..60_000 {
            if tokio::task::block_in_place(|| decoded(&e, car)) == N as usize + 1 {
                took = Some(t.elapsed());
                copying = e.full_rebuild_status().unwrap().unwrap().phase == Phase::Copying;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        k.db.pause_copies(std::time::Duration::ZERO);
        let r = full_done(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        let took = took.unwrap_or_else(|| panic!("the live log was never recorded"));
        eprintln!("live log recorded after {took:?}, the car still being copied: {copying}");
        assert!(took < std::time::Duration::from_secs(5), "the live log took {took:?}");
        assert!(switched(&k, &e, car) || tokio::task::block_in_place(|| decoded(&e, car)) == N as usize + 1);
    });
}

/// A long window of noted data (four days of the car's history noted at once, as a rebuild of the car notes its API
/// data) is built in slices of about a day, each ending at a settled point, the car let go between them: a log
/// uploaded meanwhile is recorded between two slices, within seconds, not once the whole window is built.
#[test]
fn a_long_noted_window_is_built_in_slices_and_a_live_log_gets_in_between() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        // a parked minute every four hours for four days after the first 40 minutes (the hours between them unknown
        // and long: settled points)
        const EVERY: u64 = 4 * 3_600_000;
        const MORE: u64 = 24;
        for j in 1..=MORE {
            let (name, log, side) = minute_at(T0_MS + j * EVERY, N - 1 + j, Minute::Parked);
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let total = (N + MORE) as usize;
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), total);
        let end = T0_MS + MORE * EVERY + 60_000;
        let dirty = format!("car/{car}/api_dirty");
        k.db.kv().put("engine", &dirty, &serde_json::to_vec(&[(T0_MS, end)]).unwrap()).unwrap();
        // each slice taking 700 ms, the car held
        e.noted_spans_pause_for_tests(700);
        let before = e.noted_spans_for_tests();
        e.api_build_for_tests(car);
        for _ in 0..60_000 {
            if e.noted_spans_for_tests() > before {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(e.noted_spans_for_tests() > before, "the build never began");
        let (name, log, side) = minute_at(end + 3_600_000, N + MORE, Minute::Parked);
        let t = std::time::Instant::now();
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        let mut seen = None;
        for _ in 0..3_000 {
            if tokio::task::block_in_place(|| decoded(&e, car)) == total + 1 {
                seen = Some((t.elapsed(), e.noted_spans_for_tests() - before));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        e.idle().await;
        e.noted_spans_pause_for_tests(0);
        let built = e.noted_spans_for_tests() - before;
        let (took, at) = seen.unwrap_or_else(|| panic!("the live log was never recorded"));
        eprintln!("live log recorded after {took:?}, {at} of {built} slices built");
        assert!(built >= 3, "four days were built in {built} pieces, not in slices");
        assert!(at < built, "the live log was recorded only once every slice was built ({at} of {built})");
        assert!(took < std::time::Duration::from_secs(5), "the live log took {took:?}");
        let left: Vec<(u64, u64)> =
            k.db.kv().get("engine", &dirty).unwrap().map_or_else(Vec::new, |v| serde_json::from_slice(&v).unwrap());
        assert!(left.is_empty(), "the note was left: {left:?}");
        assert_eq!(e.stats().failures, 0);
    });
}

/// A long noted window built in slices keeps the GPS fixes the window built whole keeps: the car's fixes far off on
/// its first day (a stale fix, or one decoded wrong) and right on the three days after are the run left out over the
/// whole window, and so in its slices too, though the first slice alone holds more of the far ones than of the right
/// ones (fused on its own, it kept the far run and left out the right one).
#[test]
fn a_long_noted_window_built_in_slices_keeps_the_fixes_the_window_built_whole_keeps() {
    // the first day's six far off
    slices_keep_the_fixes_kept_whole(|j| j < 6);
}

/// As [`a_long_noted_window_built_in_slices_keeps_the_fixes_the_window_built_whole_keeps`], the far fixes on the
/// last day: the window's last piece, no longer than a slice once the slices before it are built, is built with the
/// window's plan as they were. Fused on its own (all of it far off) it kept the far run, which the window built whole
/// leaves out.
#[test]
fn the_last_piece_of_a_long_noted_window_keeps_the_fixes_the_window_built_whole_keeps() {
    // the last eight (the last 28 hours) far off
    slices_keep_the_fixes_kept_whole(|j| j >= 17);
}

/// A parked minute every four hours for four days, those `far` far off (made-up places at sea), the four days noted
/// at once and built whole and in slices of a day: the slices leave out the very fixes the window built whole does.
fn slices_keep_the_fixes_kept_whole(far: impl Fn(u64) -> bool) {
    let rt = rt();
    rt.block_on(async {
        const EVERY: u64 = 4 * 3_600_000;
        const LOGS: u64 = 25;
        const FAR: (f64, f64) = (-40.0, 150.0);
        let mut seen = Vec::new();
        for slice_ms in [0, Options::default().noted_slice_ms] {
            let k = kit_with(Options { workers: 2, noted_slice_ms: slice_ms, ..Options::default() });
            for j in 0..LOGS {
                let at = if far(j) { FAR } else { (LAT, LON) };
                let (name, log, side) = minute_where(T0_MS + j * EVERY, j, Minute::Parked, at);
                upload(&k, &name, &log).await;
                upload(&k, &format!("{name}.json"), &side).await;
            }
            k.engine.idle().await;
            let car = the_car(&k);
            let e = k.engine.clone();
            assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), LOGS as usize);
            // the four days noted at once, as a rebuild of the car notes its API data
            let end = T0_MS + (LOGS - 1) * EVERY + 60_000;
            let dirty = format!("car/{car}/api_dirty");
            k.db.kv().put("engine", &dirty, &serde_json::to_vec(&[(T0_MS, end)]).unwrap()).unwrap();
            let (fixes, pieces) = (e.stats().gps_fixes_dropped, e.noted_spans_for_tests());
            e.api_build_for_tests(car);
            e.idle().await;
            seen.push((e.stats().gps_fixes_dropped - fixes, e.noted_spans_for_tests() - pieces));
            assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        }
        let (whole, sliced) = (seen[0], seen[1]);
        assert!(sliced.1 > whole.1, "the window was not sliced (fixes left out, pieces): {seen:?}");
        assert!(whole.0 > 0, "the window built whole left the far fixes out: {seen:?}");
        assert_eq!(
            sliced.0, whole.0,
            "the slices left out other fixes than the window built whole (fixes, pieces): {seen:?}"
        );
    });
}

/// A long noted window built in slices never reads (under the car's lock, and so into memory) all of the window's
/// samples at once: which fixes are kept over all of it is worked out a stretch at a time, and each slice reads its
/// own. Four days noted at once, as a rebuild of the car notes its API data: no fusing reads half of their samples.
#[test]
fn a_long_noted_window_built_in_slices_never_reads_all_of_its_samples_at_once() {
    use model::{Sample, Stream};
    let rt = rt();
    rt.block_on(async {
        const EVERY: u64 = 4 * 3_600_000;
        const LOGS: u64 = 25;
        let k = kit();
        for j in 0..LOGS {
            let (name, log, side) = minute_at(T0_MS + j * EVERY, j, Minute::Parked);
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), LOGS as usize);
        let end = T0_MS + (LOGS - 1) * EVERY + 60_000;
        let total = e.db().read_points::<Sample>(car, Stream::Smo, T0_MS, end).unwrap().len() as u64;
        let dirty = format!("car/{car}/api_dirty");
        k.db.kv().put("engine", &dirty, &serde_json::to_vec(&[(T0_MS, end)]).unwrap()).unwrap();
        let pieces = e.noted_spans_for_tests();
        e.fuse_read_most_for_tests();
        e.api_build_for_tests(car);
        e.idle().await;
        let most = e.fuse_read_most_for_tests();
        assert!(e.noted_spans_for_tests() - pieces >= 3, "the window was not sliced");
        assert!(most > 0 && most * 2 < total, "a fusing read {most} of the window's {total} samples at once");
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// A parked minute every four hours for four days, those `far` far off (made-up places at sea), all decoded, the four
/// days then noted at once as a rebuild of the car notes its API data. Returns the car.
async fn four_days_noted(k: &Kit, far: impl Fn(u64) -> bool) -> u32 {
    four_days_noted_as(k, far, |_| false).await
}

/// [`four_days_noted`], the minutes `drive` drives (half a kilometre) rather than parked.
async fn four_days_noted_as(k: &Kit, far: impl Fn(u64) -> bool, drive: impl Fn(u64) -> bool) -> u32 {
    four_days_noted_of(k, far, |j| if drive(j) { Minute::Drive } else { Minute::Parked }).await
}

/// [`four_days_noted`], each minute `what` it is.
async fn four_days_noted_of(k: &Kit, far: impl Fn(u64) -> bool, what: impl Fn(u64) -> Minute) -> u32 {
    const EVERY: u64 = 4 * 3_600_000;
    const LOGS: u64 = 25;
    const FAR: (f64, f64) = (-40.0, 150.0);
    for j in 0..LOGS {
        let at = if far(j) { FAR } else { (LAT, LON) };
        let (name, log, side) = minute_where(T0_MS + j * EVERY, j, what(j), at);
        upload(k, &name, &log).await;
        upload(k, &format!("{name}.json"), &side).await;
    }
    k.engine.idle().await;
    let car = the_car(k);
    assert_eq!(tokio::task::block_in_place(|| decoded(&k.engine, car)), LOGS as usize);
    let end = T0_MS + (LOGS - 1) * EVERY + 60_000;
    set_api_noted(k, car, &[(T0_MS, end)]);
    car
}

/// The windows of a car's API note built in slices and not yet to their end (`api_dirty_going`).
fn api_going(k: &Kit, car: u32) -> Vec<Vec<u64>> {
    k.db.kv()
        .get("engine", &format!("car/{car}/api_dirty_going"))
        .unwrap()
        .map_or_else(Vec::new, |v| serde_json::from_slice(&v).unwrap())
}

/// Something written to the car after each slice of a long noted window (here a setting, as a live log, an API poll
/// or a place changed would): the rest of the window is still the window's, its GPS fixes planned again over all of
/// it from its start, never over the rest alone; and only a few times in all, never once a slice (each reading the
/// whole rest of the window again).
#[test]
fn the_rest_of_a_long_noted_window_is_planned_over_all_of_it_and_a_few_times_at_most() {
    let rt = rt();
    rt.block_on(async {
        // (slices of eight hours: a dozen or so over the four days)
        let k = kit_with(Options { workers: 2, noted_slice_ms: 8 * 3_600_000, ..Options::default() });
        let car = four_days_noted(&k, |j| j < 6).await;
        let e = k.engine.clone();
        let bumps = Arc::new(AtomicU64::new(0));
        let (e2, b2) = (e.clone(), bumps.clone());
        e.noted_piece_hook_for_tests(Some(Arc::new(move |_| {
            let n = b2.fetch_add(1, Ordering::SeqCst);
            e2.db().set_setting("tests.bump", serde_json::json!(n)).unwrap();
        })));
        e.window_plans_for_tests(car);
        let pieces = e.noted_spans_for_tests();
        e.api_build_for_tests(car);
        e.idle().await;
        e.noted_piece_hook_for_tests(None);
        let built = e.noted_spans_for_tests() - pieces;
        let plans = e.window_plans_for_tests(car);
        assert!(built >= 5, "the window was built in {built} pieces");
        assert!(bumps.load(Ordering::SeqCst) >= 5);
        let start = plans.first().expect("the window was planned").0;
        assert!(start < T0_MS + 3_600_000, "the window starts at {start}");
        assert!(plans.iter().all(|p| p.0 == start), "the rest of the window was planned on its own: {plans:?}");
        assert!(plans.len() <= 3, "planned {} times over {built} pieces: {plans:?}", plans.len());
        assert!(api_noted(&k, car).is_empty(), "the note was left");
        assert!(api_going(&k, car).is_empty(), "the window was left noted as going");
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// A long window of the car's logs noted to rebuild, built by the car's lane (as during a full rebuild of the car),
/// nothing else writing the car, its planning taking longer than a turn's budget (here a wait before each stretch, the
/// car let go): each turn plans the window again, but the turn's budget is counted from once it is planned, so a turn
/// builds several slices with its plan, the window planned far fewer times than it has slices (each plan reading all of
/// the window again), never once a slice. The turn's budget is a second here, the planning (a dozen stretches of
/// 150 ms) taking longer than it, so losing the restart of the budget after the plan ends each turn after one slice;
/// the budget is long enough that a loaded machine does not end turns after a slice or two by itself. The test counts
/// plans against turns: one plan a turn, each turn building at least two slices with it.
#[test]
fn a_long_noted_window_the_lane_builds_is_planned_far_fewer_times_than_it_has_slices() {
    let rt = rt();
    rt.block_on(async {
        // (slices of eight hours: a dozen or so over the four days)
        let k = kit_with(Options { workers: 2, noted_slice_ms: 8 * 3_600_000, ..Options::default() });
        let car = four_days_noted(&k, |_| false).await;
        let e = k.engine.clone();
        // (the same four days noted as the car's logs' windows, not as its API data)
        let api = k.db.kv().get("engine", &format!("car/{car}/api_dirty")).unwrap().unwrap();
        set_api_noted(&k, car, &[]);
        k.db.kv().put("engine", &format!("car/{car}/dirty"), &api).unwrap();
        e.window_plans_for_tests(car);
        let pieces = e.noted_spans_for_tests();
        // (a dozen stretches of 150 ms: each plan longer than a turn's budget; each slice a fraction of it)
        e.plan_stretch_hook_for_tests(Some(Arc::new(|_| std::thread::sleep(std::time::Duration::from_millis(150)))));
        e.noted_spans_pause_for_tests(20);
        // (a turn's budget of a second, under a plan's 1.8 s: the turns, and so the plans, are the lane's alone)
        e.lane_budget_for_tests(1_000);
        e.lane_turns_for_tests(car);
        e.lane_dirty_for_tests(car);
        e.idle().await;
        e.lane_budget_for_tests(0);
        e.noted_spans_pause_for_tests(0);
        e.plan_stretch_hook_for_tests(None);
        let built = e.noted_spans_for_tests() - pieces;
        let plans = e.window_plans_for_tests(car);
        let turns = e.lane_turns_for_tests(car);
        assert!(built >= 5, "the window was built in {built} pieces");
        assert!(!plans.is_empty(), "the window was never planned");
        assert_eq!(plans.len() as u64, turns, "planned {} times in {turns} turns: {plans:?}", plans.len());
        assert!(built >= 2 * turns, "{built} slices built in {turns} turns");
        let dirty = k.db.kv().get("engine", &format!("car/{car}/dirty")).unwrap();
        let dirty: Vec<(u64, u64)> = dirty.map_or_else(Vec::new, |v| serde_json::from_slice(&v).unwrap());
        assert!(dirty.is_empty(), "the note was left: {dirty:?}");
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// [`four_days_noted`], the four days noted as the car's logs' windows (the car's lane builds them), not as its API
/// data. Returns the car.
async fn four_days_lane_noted(k: &Kit, far: impl Fn(u64) -> bool) -> u32 {
    let car = four_days_noted(k, far).await;
    let api = k.db.kv().get("engine", &format!("car/{car}/api_dirty")).unwrap().unwrap();
    set_api_noted(k, car, &[]);
    k.db.kv().put("engine", &format!("car/{car}/dirty"), &api).unwrap();
    car
}

/// The car's logs' windows noted, built by its lane, each slice taking longer than a turn's budget (a slice a turn).
/// Returns the fixes left out, the pieces built, and the windows planned.
async fn lane_builds(k: &Kit, car: u32) -> (u64, u64, Vec<(u64, u64)>) {
    let e = k.engine.clone();
    e.window_plans_for_tests(car);
    let (fixes, pieces) = (e.stats().gps_fixes_dropped, e.noted_spans_for_tests());
    e.noted_spans_pause_for_tests(300);
    e.lane_dirty_for_tests(car);
    e.idle().await;
    e.noted_spans_pause_for_tests(0);
    let dirty = k.db.kv().get("engine", &format!("car/{car}/dirty")).unwrap();
    let dirty: Vec<(u64, u64)> = dirty.map_or_else(Vec::new, |v| serde_json::from_slice(&v).unwrap());
    assert!(dirty.is_empty(), "the note was left: {dirty:?}");
    assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    (e.stats().gps_fixes_dropped - fixes, e.noted_spans_for_tests() - pieces, e.window_plans_for_tests(car))
}

/// Something written to the car by something else between two turns of its lane building a long window (here a
/// setting, as a place or setting changed, or another's work on the car, would): each turn of the lane plans the
/// window again over all of it from its start, also once it was planned a few times (KEEP_AFTER) already, never fused
/// with a plan made over the car's data as it was. The history is the window's built whole: the same fixes left out.
#[test]
fn the_lane_plans_its_window_again_after_each_write_by_something_else() {
    let rt = rt();
    rt.block_on(async {
        let far = |j: u64| j < 6;
        let whole = {
            let k = kit_with(Options { workers: 2, noted_slice_ms: 0, ..Options::default() });
            let car = four_days_lane_noted(&k, far).await;
            lane_builds(&k, car).await.0
        };
        assert!(whole > 0, "the window built whole left the far fixes out");
        let k = kit_with(Options { workers: 2, noted_slice_ms: 8 * 3_600_000, ..Options::default() });
        let car = four_days_lane_noted(&k, far).await;
        let e = k.engine.clone();
        let bumps = Arc::new(AtomicU64::new(0));
        let (e2, b2) = (e.clone(), bumps.clone());
        e.noted_piece_hook_for_tests(Some(Arc::new(move |_| {
            let n = b2.fetch_add(1, Ordering::SeqCst);
            e2.db().set_setting("tests.bump", serde_json::json!(n)).unwrap();
        })));
        let (fixes, built, plans) = lane_builds(&k, car).await;
        e.noted_piece_hook_for_tests(None);
        assert!(built >= 5, "the window was built in {built} pieces");
        let start = plans.first().expect("the window was planned").0;
        assert!(start < T0_MS + 3_600_000, "the window starts at {start}");
        assert!(plans.iter().all(|p| p.0 == start), "the rest of the window was planned on its own: {plans:?}");
        // (each turn after the first follows a write by something else: planned again each time, not three at most)
        assert_eq!(plans.len() as u64, built, "planned {} times over {built} slices: {plans:?}", plans.len());
        assert_eq!(fixes, whole, "the slices left out other fixes than the window built whole");
    });
}

/// The day records of `car` (`car/{car}/day/{d}`), each with its key, without when each log was judged (`done_ms`).
fn day_records(k: &Kit, car: u32) -> Vec<(String, Vec<u8>)> {
    fn strip(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                m.remove("done_ms");
                m.values_mut().for_each(strip);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let prefix = format!("car/{car}/day/");
    let mut keys: Vec<String> =
        k.db.kv().keys("engine").unwrap().into_iter().filter(|key| key.starts_with(&prefix)).collect();
    keys.sort();
    keys.into_iter()
        .filter_map(|key| {
            let mut v: serde_json::Value = serde_json::from_slice(&k.db.kv().get("engine", &key).unwrap()?).unwrap();
            strip(&mut v);
            Some((key, serde_json::to_vec_pretty(&v).unwrap()))
        })
        .collect()
}

/// Made-up fixes far off, at sea, other than [`four_days_noted`]'s.
const FAR_API: (f64, f64) = (-35.0, 140.0);

/// `n` Tesla API fixes of `car` at `at`, a minute apart from `t`, stored as an API poll stores them (the API data
/// noted to build).
fn store_api_fixes(e: &Engine, car: u32, t: u64, n: u64, at: (f64, f64)) {
    let samples = (0..n)
        .map(|i| model::Sample {
            t_ms: t + i * 60_000,
            lat: Some(at.0),
            lon: Some(at.1),
            gps_accuracy_m: Some(5.0),
            ..model::Sample::default()
        })
        .collect();
    e.api_store_for_tests(model::Input::TeslaApi, car, samples, Vec::new()).unwrap();
}

/// The Tesla API's fixes far off ([`FAR_API`]) during the car's own minutes `logs` of [`four_days_noted`], every ten
/// seconds, stored as an API poll stores them: SMO's fixes of those minutes, at home, disagree with them.
fn store_api_over_minutes(e: &Engine, car: u32, logs: std::ops::Range<u64>) {
    const EVERY: u64 = 4 * 3_600_000;
    let samples = logs
        .flat_map(|j| (0..6).map(move |i| T0_MS + j * EVERY + 10 + i * 10_000))
        .map(|t| model::Sample {
            t_ms: t,
            lat: Some(FAR_API.0),
            lon: Some(FAR_API.1),
            gps_accuracy_m: Some(5.0),
            ..model::Sample::default()
        })
        .collect();
    e.api_store_for_tests(model::Input::TeslaApi, car, samples, Vec::new()).unwrap();
}

/// Whether the car's history last noted SMO's GPS as trusted, from its windows' word on the inputs' fixes (`None`:
/// never noted).
fn smo_gps_trusted(k: &Kit, car: u32) -> Option<bool> {
    let v = k.db.kv().get("engine", &format!("car/{car}/smo_gps")).unwrap()?;
    serde_json::from_slice::<serde_json::Value>(&v).unwrap()["trusted"].as_bool()
}

/// The car's drives and timeline rows (the row still going left out: it ends at now, which moves), where they were
/// and which inputs gave them: what the GPS fixes kept make of the history.
fn drives_and_rows(e: &Engine, car: u32) -> serde_json::Value {
    tokio::task::block_in_place(|| {
        let drives = query::drives::drives(e, car, &Default::default(), &Paging::first(500)).unwrap().body;
        let mut rows = serde_json::to_value(
            query::timeline::timeline(e, car, &Default::default(), &Paging::first(500)).unwrap().body.items,
        )
        .unwrap();
        if let Some(a) = rows.as_array_mut() {
            a.retain(|r| r["end_ms"].is_u64());
        }
        serde_json::json!({ "drives": drives, "rows": rows })
    })
}

/// [`day_records`] of two histories compared, record by record.
fn same_days(got: &[(String, Vec<u8>)], want: &[(String, Vec<u8>)], what: &str) {
    let keys = |v: &[(String, Vec<u8>)]| v.iter().map(|d| d.0.clone()).collect::<Vec<_>>();
    assert_eq!(keys(got), keys(want), "{what} built other days than the window built whole");
    for ((key, g), (_, w)) in got.iter().zip(want) {
        assert!(
            g == w,
            "{key}: {what} built\n{}\nthe window built whole\n{}",
            String::from_utf8_lossy(g),
            String::from_utf8_lossy(w)
        );
    }
}

/// The lane's long window planned again a few times (KEEP_AFTER) as things were written to the car between its turns,
/// then something written to the car while the window is planned again, between two stretches of the plan, the car let
/// go: here the Tesla API's fixes far off during the car's own minutes of its last days (not built yet), where SMO's
/// are at home, so the two inputs' fixes disagree and SMO's are not used. The plan made over the car's data as it was
/// before that write is never used for the rest of the window; it is planned again. The history built is the window's
/// built whole over the same data: the same word on SMO's GPS noted and the same day records. (The lane counts the
/// window's fixes left out once, with its first plan, made before the write: the count is the window's built whole
/// over the data as it was then.)
#[test]
fn a_write_while_the_lane_plans_its_window_after_a_few_plans_gives_the_history_built_whole() {
    use std::sync::atomic::AtomicBool;
    let rt = rt();
    rt.block_on(async {
        let far = |j: u64| j < 6;
        let whole_before = {
            let k = kit_with(Options { workers: 2, noted_slice_ms: 0, ..Options::default() });
            let car = four_days_lane_noted(&k, far).await;
            lane_builds(&k, car).await.0
        };
        assert!(whole_before > 0, "the window built whole left the far fixes out");
        let (whole_days, whole_word) = {
            let k = kit_with(Options { workers: 2, noted_slice_ms: 0, ..Options::default() });
            let car = four_days_lane_noted(&k, far).await;
            store_api_over_minutes(&k.engine, car, 12..25);
            lane_builds(&k, car).await;
            (day_records(&k, car), smo_gps_trusted(&k, car))
        };
        assert!(!whole_days.is_empty(), "the window built whole wrote no day");
        assert_eq!(whole_word, Some(false), "the window built whole still used SMO's GPS");
        let k = kit_with(Options { workers: 2, noted_slice_ms: 8 * 3_600_000, ..Options::default() });
        let car = four_days_lane_noted(&k, far).await;
        let e = k.engine.clone();
        let (pieces, stretches, wrote) =
            (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (e2, p2) = (e.clone(), pieces.clone());
        e.noted_piece_hook_for_tests(Some(Arc::new(move |_| {
            let n = p2.fetch_add(1, Ordering::SeqCst);
            if n < 3 {
                // (the lane's first three turns each followed by a write: planned three times)
                e2.db().set_setting("tests.bump", serde_json::json!(n)).unwrap();
            }
        })));
        let (e3, p3, s3, w3) = (e.clone(), pieces.clone(), stretches.clone(), wrote.clone());
        e.plan_stretch_hook_for_tests(Some(Arc::new(move |c| {
            // (the plan after the third slice: a write between its first and second stretches)
            if p3.load(Ordering::SeqCst) >= 3 && s3.fetch_add(1, Ordering::SeqCst) == 1 {
                store_api_over_minutes(&e3, c, 12..25);
                w3.store(true, Ordering::SeqCst);
            }
        })));
        let (fixes, built, plans) = lane_builds(&k, car).await;
        e.noted_piece_hook_for_tests(None);
        e.plan_stretch_hook_for_tests(None);
        assert!(wrote.load(Ordering::SeqCst), "the window was built in {built} pieces, no write while planned");
        assert!(built >= 5, "the window was built in {built} pieces");
        let start = plans.first().expect("the window was planned").0;
        assert!(plans.iter().all(|p| p.0 == start), "the rest of the window was planned on its own: {plans:?}");
        // (a plan a turn, a slice a turn; and the plan the write landed in made again)
        assert!(plans.len() as u64 > built, "planned {} times over {built} slices: {plans:?}", plans.len());
        assert_eq!(fixes, whole_before, "the lane counted other fixes left out than its window's first plan");
        assert_eq!(smo_gps_trusted(&k, car), whole_word, "the slices noted another word on SMO's GPS than built whole");
        same_days(&day_records(&k, car), &whole_days, "the slices");
    });
}

/// The lane's window, planned a few times (KEEP_AFTER) as things were written to the car between its turns, built to
/// its end by something else between two turns (here a look at the car, which builds the windows noted as a job does)
/// and noted again from the same start (as a key taken out, a rezone or a full rebuild's switch notes it): the lane
/// plans the window again over the car's data as it is now, never fusing it with its plan of the window it built
/// before, which only starts where it does.
#[test]
fn a_window_noted_again_from_the_same_start_after_a_job_built_it_is_planned_again_by_the_lane() {
    use std::sync::atomic::AtomicBool;
    let rt = rt();
    rt.block_on(async {
        let k = kit_with(Options { workers: 2, noted_slice_ms: 8 * 3_600_000, ..Options::default() });
        let car = four_days_lane_noted(&k, |j| j < 6).await;
        let e = k.engine.clone();
        let dirty = format!("car/{car}/dirty");
        let note = k.db.kv().get("engine", &dirty).unwrap().unwrap();
        let (pieces, done) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (e2, p2, d2, db) = (e.clone(), pieces.clone(), done.clone(), k.db.clone());
        e.noted_piece_hook_for_tests(Some(Arc::new(move |c| {
            let n = p2.fetch_add(1, Ordering::SeqCst);
            if n < 3 {
                // (the lane's first three turns each followed by a write: planned three times)
                e2.db().set_setting("tests.bump", serde_json::json!(n)).unwrap();
            } else if n == 3 {
                // the rest built by a look at the car (its pieces call here too: nothing done for them)
                e2.reconcile_car_for_tests(c).unwrap();
                assert!(db.kv().get("engine", &dirty).unwrap().is_none_or(|v| v == b"[]"), "the look left the note");
                // the four days noted again, from the same start; the plans so far set aside
                db.kv().put("engine", &dirty, &note).unwrap();
                e2.window_plans_for_tests(c);
                d2.store(true, Ordering::SeqCst);
            }
        })));
        let (_, built, plans) = lane_builds(&k, car).await;
        e.noted_piece_hook_for_tests(None);
        assert!(done.load(Ordering::SeqCst), "the window was built in {built} pieces, the look never came");
        assert!(!plans.is_empty(), "the window noted again was fused with the lane's plan of the window before");
        assert!(
            plans.iter().all(|p| p.0 < T0_MS + 3_600_000),
            "the window noted again was planned on its own: {plans:?}"
        );
    });
}

/// A job building a long window of the car's API data, planned a few times (KEEP_AFTER) in the one call as the Tesla
/// API's fixes are stored while it plans (each a short run far off), and between two of its slices the window built to
/// its end by something else (here a look at the car, which builds the API data noted as a job does), then more of the
/// Tesla API's fixes stored (far off, during the car's own minutes of its last days, where SMO's are at home: the two
/// inputs' fixes now disagree, so SMO's are not used) and the four days noted again from the same start: the job builds
/// the window noted again over the car's data as it is now, its GPS fixes planned again, never fused with the last plan
/// of the window before, which only starts where it does (its word on SMO's GPS from before those fixes). The history
/// is the window built whole over the same data: the same word on SMO's GPS noted, and the same day records.
#[test]
fn a_window_built_to_its_end_and_noted_again_from_its_start_between_two_slices_of_a_job_gives_the_history_built_whole()
{
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    const H: u64 = 3_600_000;
    // (each two hours from the car's own minutes: no fix of theirs compared with these)
    let while_planned = |n: u64| T0_MS + (42 + 12 * n) * H;
    // (the car's minutes of its last two days and a half)
    let noted_again = 12..25;
    let rt = rt();
    rt.block_on(async {
        let far = |j: u64| j < 6;
        let (whole_days, whole_word) = {
            let k = kit_with(Options { workers: 2, noted_slice_ms: 0, ..Options::default() });
            let car = four_days_noted(&k, far).await;
            let note = k.db.kv().get("engine", &format!("car/{car}/api_dirty")).unwrap().unwrap();
            for n in 0..3 {
                store_api_fixes(&k.engine, car, while_planned(n), 5, FAR_API);
            }
            store_api_over_minutes(&k.engine, car, noted_again.clone());
            k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &note).unwrap();
            k.engine.api_build_for_tests(car);
            k.engine.idle().await;
            assert!(api_noted(&k, car).is_empty(), "the note was left");
            (day_records(&k, car), smo_gps_trusted(&k, car))
        };
        assert!(!whole_days.is_empty(), "the window built whole wrote no day");
        assert_eq!(whole_word, Some(false), "the window built whole still used SMO's GPS");
        let k = kit_with(Options { workers: 2, noted_slice_ms: 8 * 3_600_000, ..Options::default() });
        let car = four_days_noted(&k, far).await;
        let e = k.engine.clone();
        let dirty = format!("car/{car}/api_dirty");
        let note = k.db.kv().get("engine", &dirty).unwrap().unwrap();
        // (the windows planned, as they began; the stores while planned; the look done, and the plans before it)
        let plans = Arc::new(Mutex::new(Vec::new()));
        let (stored, done, before) =
            (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        e.window_plans_for_tests(car);
        let (e2, pl2, st2, d2) = (e.clone(), plans.clone(), stored.clone(), done.clone());
        e.plan_stretch_hook_for_tests(Some(Arc::new(move |c| {
            let new = e2.window_plans_for_tests(c);
            let began = !new.is_empty();
            pl2.lock().unwrap().extend(new);
            // the job's first three plans each with a run of fixes stored while planned (its first stretch): it
            // plans three times before its first slice, the last plan kept for the window (KEEP_AFTER)
            if began && !d2.load(Ordering::SeqCst) && st2.load(Ordering::SeqCst) < 3 {
                let n = st2.fetch_add(1, Ordering::SeqCst);
                store_api_fixes(&e2, c, while_planned(n), 5, FAR_API);
            }
        })));
        let (e3, pl3, d3, b3, db) = (e.clone(), plans.clone(), done.clone(), before.clone(), k.db.clone());
        let (dirty3, again) = (dirty.clone(), noted_again.clone());
        e.noted_piece_hook_for_tests(Some(Arc::new(move |c| {
            if d3.swap(true, Ordering::SeqCst) {
                // (the look's own pieces, and the job's after it)
                return;
            }
            // the rest built by a look at the car
            e3.reconcile_car_for_tests(c).unwrap();
            assert!(db.kv().get("engine", &dirty3).unwrap().is_none_or(|v| v == b"[]"), "the look left the note");
            // the Tesla API's fixes stored that disagree with SMO's, and the four days noted again from the same start
            store_api_over_minutes(&e3, c, again.clone());
            db.kv().put("engine", &dirty3, &note).unwrap();
            let mut p = pl3.lock().unwrap();
            p.extend(e3.window_plans_for_tests(c));
            b3.store(p.len() as u64, Ordering::SeqCst);
        })));
        let pieces = e.noted_spans_for_tests();
        e.api_build_for_tests(car);
        e.idle().await;
        e.noted_piece_hook_for_tests(None);
        e.plan_stretch_hook_for_tests(None);
        let built = e.noted_spans_for_tests() - pieces;
        let mut plans = plans.lock().unwrap().clone();
        plans.extend(e.window_plans_for_tests(car));
        assert!(done.load(Ordering::SeqCst), "the window was built in {built} pieces, the look never came");
        assert_eq!(stored.load(Ordering::SeqCst), 3, "planned {plans:?}: not three times before its first slice");
        assert!(api_noted(&k, car).is_empty(), "the note was left");
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        assert_eq!(smo_gps_trusted(&k, car), whole_word, "the job noted another word on SMO's GPS than built whole");
        same_days(&day_records(&k, car), &whole_days, "the job");
        let before = before.load(Ordering::SeqCst) as usize;
        assert!(
            plans.len() > before && plans[before..].iter().all(|p| p.0 < T0_MS + 3_600_000),
            "the window noted again was not planned from its start: {plans:?} ({before} before it was noted again)"
        );
    });
}

/// A job building a long window of the car's API data, planned a few times (KEEP_AFTER) in the one call as the Tesla
/// API's fixes are stored while it plans, and between two of its slices: the Tesla API's fixes stored that disagree
/// with SMO's (far off, during the car's own minutes of its last days), the four days noted again from the same
/// start, and a look at the car that plans the window afresh and builds its first slice, to where the job's first
/// slice ended, its rest noted as going from there as the job left it, then stops (as by a restart). The rest noted is
/// where the job left it, but it is the look's: the job plans the window again, never fusing its rest with its plan
/// from before those fixes. The history is the window built whole over the same data.
#[test]
fn a_window_built_again_from_its_start_to_the_same_point_between_two_slices_of_a_job_gives_the_history_built_whole() {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    const H: u64 = 3_600_000;
    let while_planned = |n: u64| T0_MS + (42 + 12 * n) * H;
    let noted_again = 12..25;
    let rt = rt();
    rt.block_on(async {
        let far = |j: u64| j < 6;
        // (the minutes of the last days drive: where they went, from the fixes kept, is in the history)
        let drive = |j: u64| j >= 12;
        let (whole_days, whole_word, whole_rows) = {
            let k = kit_with(Options { workers: 2, noted_slice_ms: 0, ..Options::default() });
            let car = four_days_noted_as(&k, far, drive).await;
            let note = k.db.kv().get("engine", &format!("car/{car}/api_dirty")).unwrap().unwrap();
            for n in 0..3 {
                store_api_fixes(&k.engine, car, while_planned(n), 5, FAR_API);
            }
            store_api_over_minutes(&k.engine, car, noted_again.clone());
            k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &note).unwrap();
            k.engine.api_build_for_tests(car);
            k.engine.idle().await;
            assert!(api_noted(&k, car).is_empty(), "the note was left");
            (day_records(&k, car), smo_gps_trusted(&k, car), drives_and_rows(&k.engine, car))
        };
        assert!(!whole_days.is_empty(), "the window built whole wrote no day");
        assert_eq!(whole_word, Some(false), "the window built whole still used SMO's GPS");
        let k = kit_with(Options { workers: 2, noted_slice_ms: 8 * 3_600_000, ..Options::default() });
        let car = four_days_noted_as(&k, far, drive).await;
        let e = k.engine.clone();
        let dirty = format!("car/{car}/api_dirty");
        let note = k.db.kv().get("engine", &dirty).unwrap().unwrap();
        // (the windows planned; the stores while planned; the look done; the plans before the job went on; the rest
        // noted as going as the job's first slice left it, and as the look's left it)
        let plans = Arc::new(Mutex::new(Vec::new()));
        let (stored, done, before) =
            (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let rests = Arc::new(Mutex::new(Vec::new()));
        e.window_plans_for_tests(car);
        let (e2, pl2, st2, d2) = (e.clone(), plans.clone(), stored.clone(), done.clone());
        e.plan_stretch_hook_for_tests(Some(Arc::new(move |c| {
            let new = e2.window_plans_for_tests(c);
            let began = !new.is_empty();
            pl2.lock().unwrap().extend(new);
            // (the job's first three plans each with a run of fixes stored while planned: the last plan kept)
            if began && !d2.load(Ordering::SeqCst) && st2.load(Ordering::SeqCst) < 3 {
                let n = st2.fetch_add(1, Ordering::SeqCst);
                store_api_fixes(&e2, c, while_planned(n), 5, FAR_API);
            }
        })));
        let (e3, pl3, d3, b3, r3, k3) =
            (e.clone(), plans.clone(), done.clone(), before.clone(), rests.clone(), k.db.clone());
        let (dirty3, again) = (dirty.clone(), noted_again.clone());
        let going = move |db: &db::Db, c: u32| -> Vec<Vec<u64>> {
            db.kv()
                .get("engine", &format!("car/{c}/api_dirty_going"))
                .unwrap()
                .map_or_else(Vec::new, |v| serde_json::from_slice(&v).unwrap())
        };
        e.noted_piece_hook_for_tests(Some(Arc::new(move |c| {
            if d3.swap(true, Ordering::SeqCst) {
                // (the look's own piece, and the job's after it)
                return;
            }
            r3.lock().unwrap().push(going(&k3, c));
            // the Tesla API's fixes that disagree with SMO's, the four days noted again from the same start, and a
            // look at the car that builds their first slice and stops
            store_api_over_minutes(&e3, c, again.clone());
            k3.kv().put("engine", &dirty3, &note).unwrap();
            e3.noted_stop_once_for_tests();
            e3.reconcile_car_for_tests(c).unwrap();
            r3.lock().unwrap().push(going(&k3, c));
            let mut p = pl3.lock().unwrap();
            p.extend(e3.window_plans_for_tests(c));
            b3.store(p.len() as u64, Ordering::SeqCst);
        })));
        e.api_build_for_tests(car);
        e.idle().await;
        e.noted_piece_hook_for_tests(None);
        e.plan_stretch_hook_for_tests(None);
        let mut plans = plans.lock().unwrap().clone();
        plans.extend(e.window_plans_for_tests(car));
        assert!(done.load(Ordering::SeqCst), "the job's first slice never came");
        assert_eq!(stored.load(Ordering::SeqCst), 3, "planned {plans:?}: not three times before its first slice");
        // (the look built the window's first slice to where the job's ended: the rest noted where it was)
        let rests = rests.lock().unwrap().clone();
        let at = |v: &Vec<Vec<u64>>| v.iter().map(|g| (g[0], g[2])).collect::<Vec<_>>();
        assert_eq!(rests.len(), 2);
        assert_eq!(rests[0].len(), 1, "the job's first slice left no rest noted: {rests:?}");
        assert_eq!(at(&rests[1]), at(&rests[0]), "the look's first slice ended elsewhere than the job's");
        assert!(api_noted(&k, car).is_empty(), "the note was left");
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        assert_eq!(smo_gps_trusted(&k, car), whole_word, "the job noted another word on SMO's GPS than built whole");
        same_days(&day_records(&k, car), &whole_days, "the job");
        assert_eq!(
            drives_and_rows(&e, car),
            whole_rows,
            "the job built other drives or rows than the window built whole"
        );
        let before = before.load(Ordering::SeqCst) as usize;
        assert!(
            plans.len() > before && plans[before..].iter().all(|p| p.0 < T0_MS + 3_600_000),
            "the job did not plan the window again from its start: {plans:?} ({before} before it went on)"
        );
    });
}

/// A job building a long window of the car's API data, planned a few times (KEEP_AFTER) in the one call as the Tesla
/// API's fixes are stored while it plans, and between two of its slices: the Tesla API's fixes stored over two of the
/// car's minutes in what its first slice built (far off: SMO's fixes there disagree with them, so SMO's GPS is not
/// used over the window), noted as a span of their own, and a look at the car that builds that span's window (from a
/// settled point after the job's window's start to one before where its slice ended) and stops. The job's rest noted
/// is where the job left it, but something built in its window meanwhile: the job plans the window again, never
/// fusing its rest with its plan from before those fixes. The car's other minutes there have no fix, so what the
/// job's first slice built of them is the same whatever the plan. The history is the window built whole.
#[test]
fn a_window_built_inside_what_a_job_built_between_two_slices_has_the_job_plan_again_and_gives_the_history_built_whole()
{
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    const H: u64 = 3_600_000;
    let while_planned = |n: u64| T0_MS + (42 + 12 * n) * H;
    // (the minutes of the last days drive: where they went, from the fixes kept, is in the history; of the others
    // only the two the fixes are stored over have a fix)
    let what = |j: u64| match j {
        12.. => Minute::Drive,
        2 | 3 => Minute::Parked,
        _ => Minute::Blind,
    };
    let rt = rt();
    rt.block_on(async {
        let (whole_days, whole_word, whole_rows) = {
            let k = kit_with(Options { workers: 2, noted_slice_ms: 0, ..Options::default() });
            let car = four_days_noted_of(&k, |_| false, what).await;
            let note = k.db.kv().get("engine", &format!("car/{car}/api_dirty")).unwrap().unwrap();
            for n in 0..3 {
                store_api_fixes(&k.engine, car, while_planned(n), 5, FAR_API);
            }
            store_api_over_minutes(&k.engine, car, 2..4);
            k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &note).unwrap();
            k.engine.api_build_for_tests(car);
            k.engine.idle().await;
            assert!(api_noted(&k, car).is_empty(), "the note was left");
            (day_records(&k, car), smo_gps_trusted(&k, car), drives_and_rows(&k.engine, car))
        };
        assert!(!whole_days.is_empty(), "the window built whole wrote no day");
        assert_eq!(whole_word, Some(false), "the window built whole still used SMO's GPS");
        let k = kit_with(Options { workers: 2, noted_slice_ms: 24 * H, ..Options::default() });
        let car = four_days_noted_of(&k, |_| false, what).await;
        let e = k.engine.clone();
        // (the windows planned; the stores while planned; the look done; the plans before the job went on; the rest
        // noted as going as the job's first slice left it, and as the look left it; the note the look built)
        let plans = Arc::new(Mutex::new(Vec::new()));
        let (stored, done, before) =
            (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let rests = Arc::new(Mutex::new(Vec::new()));
        let looked = Arc::new(Mutex::new(Vec::new()));
        e.window_plans_for_tests(car);
        let (e2, pl2, st2, d2) = (e.clone(), plans.clone(), stored.clone(), done.clone());
        e.plan_stretch_hook_for_tests(Some(Arc::new(move |c| {
            let new = e2.window_plans_for_tests(c);
            let began = !new.is_empty();
            pl2.lock().unwrap().extend(new);
            // (the job's first three plans each with a run of fixes stored while planned: the last plan kept)
            if began && !d2.load(Ordering::SeqCst) && st2.load(Ordering::SeqCst) < 3 {
                let n = st2.fetch_add(1, Ordering::SeqCst);
                store_api_fixes(&e2, c, while_planned(n), 5, FAR_API);
            }
        })));
        let (e3, pl3, d3, b3, r3, l3, k3) =
            (e.clone(), plans.clone(), done.clone(), before.clone(), rests.clone(), looked.clone(), k.db.clone());
        let going = move |db: &db::Db, c: u32| -> Vec<Vec<u64>> {
            db.kv()
                .get("engine", &format!("car/{c}/api_dirty_going"))
                .unwrap()
                .map_or_else(Vec::new, |v| serde_json::from_slice(&v).unwrap())
        };
        e.noted_piece_hook_for_tests(Some(Arc::new(move |c| {
            if d3.swap(true, Ordering::SeqCst) {
                // (the look's own piece, and the job's after it)
                return;
            }
            r3.lock().unwrap().push(going(&k3, c));
            // the Tesla API's fixes that disagree with SMO's over two minutes the job's slice built (noted as they are
            // stored), and a look at the car that builds their window and stops
            store_api_over_minutes(&e3, c, 2..4);
            let noted: Vec<(u64, u64)> = k3
                .kv()
                .get("engine", &format!("car/{c}/api_dirty"))
                .unwrap()
                .map(|v| serde_json::from_slice(&v).unwrap())
                .unwrap_or_default();
            l3.lock().unwrap().push(noted);
            e3.noted_stop_once_for_tests();
            e3.reconcile_car_for_tests(c).unwrap();
            r3.lock().unwrap().push(going(&k3, c));
            let mut p = pl3.lock().unwrap();
            p.extend(e3.window_plans_for_tests(c));
            b3.store(p.len() as u64, Ordering::SeqCst);
        })));
        e.api_build_for_tests(car);
        e.idle().await;
        e.noted_piece_hook_for_tests(None);
        e.plan_stretch_hook_for_tests(None);
        let mut plans = plans.lock().unwrap().clone();
        plans.extend(e.window_plans_for_tests(car));
        assert!(done.load(Ordering::SeqCst), "the job's first slice never came");
        assert_eq!(stored.load(Ordering::SeqCst), 3, "planned {plans:?}: not three times before its first slice");
        // (the fixes noted as a span of their own before the job's rest; the look built them, inside what the job's
        // first slice built, and left the job's rest noted where it was)
        let rests = rests.lock().unwrap().clone();
        let mut looked = looked.lock().unwrap().clone();
        looked.iter_mut().for_each(|n| n.sort_unstable());
        assert_eq!(rests.len(), 2);
        assert_eq!(rests[0].len(), 1, "the job's first slice left no rest noted: {rests:?}");
        let (start, rest) = (rests[0][0][0], rests[0][0][2]);
        assert!(start < T0_MS + H, "the job's window starts at {start}");
        assert!(rest > T0_MS + 13 * H, "the job's first slice ended at {rest}, before the fixes' minutes");
        assert!(
            looked.len() == 1 && looked[0].len() == 2 && looked[0][0].1 < rest && looked[0][1].0 == rest,
            "the fixes were not noted as a span of their own in what the job built: {looked:?}"
        );
        let at = |v: &Vec<Vec<u64>>| v.iter().map(|g| (g[0], g[2])).collect::<Vec<_>>();
        assert_eq!(at(&rests[1]), at(&rests[0]), "the look built past the job's rest");
        assert!(api_noted(&k, car).is_empty(), "the note was left");
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        assert_eq!(smo_gps_trusted(&k, car), whole_word, "the job noted another word on SMO's GPS than built whole");
        same_days(&day_records(&k, car), &whole_days, "the job");
        assert_eq!(
            drives_and_rows(&e, car),
            whole_rows,
            "the job built other drives or rows than the window built whole"
        );
        let before = before.load(Ordering::SeqCst) as usize;
        assert!(
            plans.len() > before && plans[before..].iter().all(|p| p.0 == start),
            "the job did not plan the window again from its start: {plans:?} ({before} before it went on)"
        );
        assert_ne!(rests[1][0][3], rests[0][0][3], "the look built in the job's window and left its rest's stamp");
    });
}

/// Saves the car's source order (as its settings page does): its inputs job is asked for.
fn set_order(e: &Engine, car: u32, order: &[&str]) {
    let now = serde_json::to_value(query::fleet::car_settings(e, car).unwrap()).unwrap();
    let mut body = serde_json::Map::new();
    body.insert("version".into(), now["version"].clone());
    body.insert("source_order".into(), serde_json::json!(order));
    query::fleet::patch_settings(e, car, &body).unwrap();
}

/// A job building a long window of the car's API data, planned a few times (KEEP_AFTER) in the one call as the Tesla
/// API's fixes are stored while it plans, and between two of its slices the car's source order saved: the job plans
/// the window again from its start under the new order, though it was planned KEEP_AFTER times already, never fusing
/// its rest with the plan made under the old order (whose rows would be written over what the order's inputs job
/// builds, for good). (The inputs job waits for the saves to settle, here until the job is done, so that no other
/// build of the car plans the window meanwhile.)
#[test]
fn a_source_order_saved_between_two_slices_of_a_job_has_its_window_planned_again_under_the_new_order() {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    const H: u64 = 3_600_000;
    const ORDER: [&str; 4] = ["teslafi_api", "tesla_api", "smo", "teslamate_local"];
    let while_planned = |n: u64| T0_MS + (42 + 12 * n) * H;
    let rt = rt();
    rt.block_on(async {
        let k =
            kit_with(Options { workers: 2, noted_slice_ms: 8 * H, rebuild_settle_ms: 10_000, ..Options::default() });
        let car = four_days_noted(&k, |j| j < 6).await;
        let e = k.engine.clone();
        let old = e.source_order(car);
        // (the windows planned; the stores while planned; the order saved; the plans before the job went on)
        let plans = Arc::new(Mutex::new(Vec::new()));
        let (stored, saved, before) =
            (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        e.window_plans_for_tests(car);
        let (e2, pl2, st2, s2) = (e.clone(), plans.clone(), stored.clone(), saved.clone());
        e.plan_stretch_hook_for_tests(Some(Arc::new(move |c| {
            let new = e2.window_plans_for_tests(c);
            let began = !new.is_empty();
            pl2.lock().unwrap().extend(new);
            // (the job's first three plans each with a run of fixes stored while planned: the last plan kept)
            if began && !s2.load(Ordering::SeqCst) && st2.load(Ordering::SeqCst) < 3 {
                let n = st2.fetch_add(1, Ordering::SeqCst);
                store_api_fixes(&e2, c, while_planned(n), 5, FAR_API);
            }
        })));
        let job = Arc::new(AtomicU64::new(u64::MAX));
        let (e3, pl3, s3, b3, j3) = (e.clone(), plans.clone(), saved.clone(), before.clone(), job.clone());
        e.noted_piece_hook_for_tests(Some(Arc::new(move |c| {
            if s3.swap(true, Ordering::SeqCst) {
                return;
            }
            // the source order saved after the job's first slice
            set_order(&e3, c, &ORDER);
            j3.store(e3.jobs()[0].id, Ordering::SeqCst);
            let mut p = pl3.lock().unwrap();
            p.extend(e3.window_plans_for_tests(c));
            b3.store(p.len() as u64, Ordering::SeqCst);
        })));
        let pieces = e.noted_spans_for_tests();
        e.api_build_for_tests(car);
        // (the job's plans: those made until its note is built to its end. The inputs job comes after it, and leaves
        // its long windows to the car's lane, which plans them in slices of its own)
        let began = std::time::Instant::now();
        while !(saved.load(Ordering::SeqCst) && api_noted(&k, car).is_empty() && api_going(&k, car).is_empty()) {
            assert!(began.elapsed() < std::time::Duration::from_secs(120), "the job never ended");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        e.plan_stretch_hook_for_tests(None);
        let mut plans = plans.lock().unwrap().clone();
        plans.extend(e.window_plans_for_tests(car));
        e.idle().await;
        e.noted_piece_hook_for_tests(None);
        let built = e.noted_spans_for_tests() - pieces;
        // (the inputs job, which built the car's windows again under the new order once the job was done)
        let id = job.load(Ordering::SeqCst);
        let began = std::time::Instant::now();
        while e.job(id).is_some_and(|j| j.status == engine::JobStatus::Running) {
            assert!(began.elapsed() < std::time::Duration::from_secs(120), "the inputs job never ended");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        e.idle().await;
        assert_eq!(e.job(id).map(|j| j.status), Some(engine::JobStatus::Done));
        assert!(saved.load(Ordering::SeqCst), "the job's first slice never came");
        assert_ne!(e.source_order(car), old, "the order was not saved");
        assert_eq!(stored.load(Ordering::SeqCst), 3, "planned {plans:?}: not three times before its first slice");
        assert!(built >= 3, "the window was built in {built} pieces");
        assert!(api_noted(&k, car).is_empty(), "the note was left");
        assert!(api_going(&k, car).is_empty(), "the window was left noted as going");
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        let start = plans.first().expect("the window was planned").0;
        assert!(start < T0_MS + H, "the window starts at {start}");
        let before = before.load(Ordering::SeqCst) as usize;
        assert!(
            plans.len() > before && plans[before..].iter().all(|p| p.0 == start),
            "the job kept its plan made under the old order: {plans:?} ({before} before the order was saved)"
        );
    });
}

/// A job building a long window of the car's API data, and after each of its slices a piece of the car's logs'
/// windows built inside the window by its lane (a span noted there, as live data steadily comes: the Tesla API's
/// builds, every half minute, do the same to a long window of the logs): each piece gives the window's rest another
/// stamp, but the window is planned again only a few times in all (KEEP_AFTER and a couple more), never once a slice
/// (each plan reading all of the window again).
#[test]
fn pieces_of_the_other_note_built_steadily_inside_a_long_window_have_it_planned_a_few_times_at_most() {
    use std::sync::atomic::AtomicBool;
    const H: u64 = 3_600_000;
    let rt = rt();
    rt.block_on(async {
        // (slices of eight hours: a dozen or so over the four days)
        let k = kit_with(Options { workers: 2, noted_slice_ms: 8 * H, ..Options::default() });
        let car = four_days_noted(&k, |j| j < 6).await;
        let e = k.engine.clone();
        // (the job's pieces; the lane's built after each; a hook under way, the lane's own pieces left alone)
        let (slices, lane, busy) =
            (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (e2, s2, l2, b2, db) = (e.clone(), slices.clone(), lane.clone(), busy.clone(), k.db.clone());
        e.noted_piece_hook_for_tests(Some(Arc::new(move |c| {
            // (the lane's own pieces left alone, also those whose hook comes after the job's let the lane go: the
            // lane's thread waiting here for its own window would never build it)
            if on_the_lane() || b2.swap(true, Ordering::SeqCst) {
                return;
            }
            s2.fetch_add(1, Ordering::SeqCst);
            // a minute of the car's third day noted as its logs' window to rebuild, which its lane builds now
            let dirty = format!("car/{c}/dirty");
            let span = [(T0_MS + 60 * H, T0_MS + 60 * H + 60_000)];
            db.kv().put("engine", &dirty, &serde_json::to_vec(&span).unwrap()).unwrap();
            let pieces = e2.noted_spans_for_tests();
            e2.lane_dirty_for_tests(c);
            let began = std::time::Instant::now();
            loop {
                let left: Vec<(u64, u64)> = db
                    .kv()
                    .get("engine", &dirty)
                    .unwrap()
                    .map_or_else(Vec::new, |v| serde_json::from_slice(&v).unwrap());
                if left.is_empty() && e2.noted_spans_for_tests() > pieces {
                    break;
                }
                assert!(began.elapsed() < std::time::Duration::from_secs(60), "the lane never built its window");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            l2.fetch_add(1, Ordering::SeqCst);
            b2.store(false, Ordering::SeqCst);
        })));
        e.window_plans_for_tests(car);
        e.api_build_for_tests(car);
        e.idle().await;
        e.noted_piece_hook_for_tests(None);
        let (slices, lane) = (slices.load(Ordering::SeqCst), lane.load(Ordering::SeqCst));
        let plans = e.window_plans_for_tests(car);
        assert!(slices >= 6, "the window was built in {slices} pieces");
        assert_eq!(lane, slices, "the lane did not build a piece after each slice");
        // (the window's plans, and its rest's were it planned on its own, end where it does; the lane's of its own
        // logs' window, long too, lie inside it)
        let (start, end) = *plans.first().expect("the window was planned");
        assert!(start < T0_MS + H, "the window starts at {start}");
        let (plans, lanes): (Vec<_>, Vec<_>) = plans.into_iter().partition(|p| p.1 == end);
        assert!(lanes.iter().all(|p| p.0 > start && p.1 < end), "a window planned outside the window: {lanes:?}");
        assert!(plans.iter().all(|p| p.0 == start), "the rest of the window was planned on its own: {plans:?}");
        // (KEEP_AFTER, and a couple more for builds inside the window)
        assert!(
            plans.len() <= 5 && (plans.len() as u64) < slices,
            "planned {} times over {slices} slices: {plans:?}",
            plans.len()
        );
        assert!(api_noted(&k, car).is_empty(), "the note was left");
        assert!(api_going(&k, car).is_empty(), "the window was left noted as going");
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// A job building a long window of the car's API data, the window planned as often as a window built inside of
/// is ([`KEEP_AFTER_BUILT_IN`] times, a piece of the car's logs' windows built inside it by its lane after each
/// slice), and then, between two of its slices, the Tesla API's fixes stored that disagree with SMO's, the four days
/// noted again from the same start, and a look at the car that builds their first slice and stops. However often the
/// window was planned, one built again from its start is planned again: the job never fuses its rest with its plan
/// from before those fixes. The history is the window built whole over the same data.
#[test]
fn a_window_planned_as_often_as_pieces_inside_it_give_is_planned_again_when_built_again_from_its_start() {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    const H: u64 = 3_600_000;
    let noted_again = 12..25;
    let rt = rt();
    rt.block_on(async {
        let far = |j: u64| j < 6;
        // (the minutes of the last days drive: where they went, from the fixes kept, is in the history)
        let drive = |j: u64| j >= 12;
        let (whole_days, whole_word, whole_rows) = {
            let k = kit_with(Options { workers: 2, noted_slice_ms: 0, ..Options::default() });
            let car = four_days_noted_as(&k, far, drive).await;
            let note = k.db.kv().get("engine", &format!("car/{car}/api_dirty")).unwrap().unwrap();
            store_api_over_minutes(&k.engine, car, noted_again.clone());
            k.db.kv().put("engine", &format!("car/{car}/api_dirty"), &note).unwrap();
            k.engine.api_build_for_tests(car);
            k.engine.idle().await;
            assert!(api_noted(&k, car).is_empty(), "the note was left");
            (day_records(&k, car), smo_gps_trusted(&k, car), drives_and_rows(&k.engine, car))
        };
        assert!(!whole_days.is_empty(), "the window built whole wrote no day");
        assert_eq!(whole_word, Some(false), "the window built whole still used SMO's GPS");
        let k = kit_with(Options { workers: 2, noted_slice_ms: 8 * H, ..Options::default() });
        let car = four_days_noted_as(&k, far, drive).await;
        let e = k.engine.clone();
        let dirty = format!("car/{car}/api_dirty");
        let note = k.db.kv().get("engine", &dirty).unwrap().unwrap();
        // (the windows planned; the plans there were when the look came; the lane's pieces; a hook under way; the
        // look done)
        let plans = Arc::new(Mutex::new(Vec::new()));
        let (before, lane, busy, done) = (
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        e.window_plans_for_tests(car);
        let (e2, pl2, b2, l2, y2, d2, db) =
            (e.clone(), plans.clone(), before.clone(), lane.clone(), busy.clone(), done.clone(), k.db.clone());
        let (again, dirty2) = (noted_again.clone(), dirty.clone());
        e.noted_piece_hook_for_tests(Some(Arc::new(move |c| {
            if on_the_lane() || y2.swap(true, Ordering::SeqCst) {
                // (the lane's own pieces, also those whose hook comes after the job's let the lane go, and the
                // look's, left alone)
                return;
            }
            let mut p = pl2.lock().unwrap();
            p.extend(e2.window_plans_for_tests(c));
            if d2.load(Ordering::SeqCst) {
                y2.store(false, Ordering::SeqCst);
                return;
            }
            if p.len() >= 5 {
                // the window planned as often as pieces inside it give: the Tesla API's fixes that disagree with
                // SMO's, the four days noted again from the same start, and a look at the car that builds their
                // first slice and stops
                d2.store(true, Ordering::SeqCst);
                store_api_over_minutes(&e2, c, again.clone());
                db.kv().put("engine", &dirty2, &note).unwrap();
                e2.noted_stop_once_for_tests();
                e2.reconcile_car_for_tests(c).unwrap();
                p.extend(e2.window_plans_for_tests(c));
                b2.store(p.len() as u64, Ordering::SeqCst);
            } else {
                // a minute of the car's third day noted as its logs' window to rebuild, which its lane builds now
                let (logs, span) = (format!("car/{c}/dirty"), [(T0_MS + 60 * H, T0_MS + 60 * H + 60_000)]);
                db.kv().put("engine", &logs, &serde_json::to_vec(&span).unwrap()).unwrap();
                let pieces = e2.noted_spans_for_tests();
                e2.lane_dirty_for_tests(c);
                let began = std::time::Instant::now();
                loop {
                    let left: Vec<(u64, u64)> = db
                        .kv()
                        .get("engine", &logs)
                        .unwrap()
                        .map_or_else(Vec::new, |v| serde_json::from_slice(&v).unwrap());
                    if left.is_empty() && e2.noted_spans_for_tests() > pieces {
                        break;
                    }
                    assert!(began.elapsed() < std::time::Duration::from_secs(60), "the lane never built its window");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                l2.fetch_add(1, Ordering::SeqCst);
            }
            y2.store(false, Ordering::SeqCst);
        })));
        e.api_build_for_tests(car);
        e.idle().await;
        e.noted_piece_hook_for_tests(None);
        let mut plans = plans.lock().unwrap().clone();
        plans.extend(e.window_plans_for_tests(car));
        assert!(
            done.load(Ordering::SeqCst),
            "the window was planned {plans:?}: never as often as to have the look come"
        );
        assert!(lane.load(Ordering::SeqCst) >= 1, "the lane built no piece inside the window");
        assert!(api_noted(&k, car).is_empty(), "the note was left");
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        assert_eq!(smo_gps_trusted(&k, car), whole_word, "the job noted another word on SMO's GPS than built whole");
        same_days(&day_records(&k, car), &whole_days, "the job");
        assert_eq!(
            drives_and_rows(&e, car),
            whole_rows,
            "the job built other drives or rows than the window built whole"
        );
        let before = before.load(Ordering::SeqCst) as usize;
        assert!(before >= 5, "the look came after {before} plans");
        assert!(
            plans.len() > before && plans[before..].iter().all(|p| p.0 < T0_MS + H),
            "the job did not plan the window again from its start: {plans:?} ({before} before it went on)"
        );
    });
}

/// The rest of a long noted window kept by an older version (its entry with no stamp, [`api_going`]) reads, and is
/// built as the window's, planned again over all of it from its start, as the window built whole.
#[test]
fn the_rest_of_a_long_noted_window_kept_with_no_stamp_is_planned_again_and_built_as_the_windows() {
    let rt = rt();
    rt.block_on(async {
        let far = |j: u64| j < 6;
        let whole = {
            let k = kit_with(Options { workers: 2, noted_slice_ms: 0, ..Options::default() });
            let car = four_days_noted(&k, far).await;
            let e = k.engine.clone();
            let fixes = e.stats().gps_fixes_dropped;
            e.api_build_for_tests(car);
            e.idle().await;
            assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
            e.stats().gps_fixes_dropped - fixes
        };
        assert!(whole > 0, "the window built whole left the far fixes out");
        let k = kit();
        let car = four_days_noted(&k, far).await;
        let e = k.engine.clone();
        e.window_plans_for_tests(car);
        e.noted_stop_once_for_tests();
        e.api_build_for_tests(car);
        e.idle().await;
        let start = e.window_plans_for_tests(car).first().expect("the window was planned").0;
        let going = api_going(&k, car);
        assert!(going.len() == 1 && going[0].len() == 5, "the window's rest is not noted with its stamps: {going:?}");
        // (as an older version kept it: start, end, where the rest starts)
        let old: Vec<Vec<u64>> = going.iter().map(|g| g[..3].to_vec()).collect();
        let key = format!("car/{car}/api_dirty_going");
        k.db.kv().put("engine", &key, &serde_json::to_vec(&old).unwrap()).unwrap();
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        again.idle().await;
        again.api_build_for_tests(car);
        again.idle().await;
        let plans = again.window_plans_for_tests(car);
        assert_eq!(again.stats().failures, 0, "{:?}", again.stats().last_error);
        assert!(api_noted(&k, car).is_empty(), "the note was left");
        assert!(api_going(&k, car).is_empty(), "the window was left noted as going");
        assert!(!plans.is_empty() && plans.iter().all(|p| p.0 == start), "the rest was planned on its own: {plans:?}");
        assert_eq!(again.stats().gps_fixes_dropped, whole, "the rest left out other fixes than the window built whole");
    });
}

/// A long noted window whose build stops after its first slice (a restart): the rest is built by the next start as
/// the window's, its GPS fixes planned over all of it from its start, so the far fixes of its first day are the run
/// left out as when the window is built whole (planned over the rest alone, they are not in it, and its word and
/// runs are the rest's).
#[test]
fn the_rest_of_a_long_noted_window_after_a_restart_keeps_the_fixes_the_window_built_whole_keeps() {
    let rt = rt();
    rt.block_on(async {
        let far = |j: u64| j < 6;
        // the window built whole: the fixes it leaves out
        let whole = {
            let k = kit_with(Options { workers: 2, noted_slice_ms: 0, ..Options::default() });
            let car = four_days_noted(&k, far).await;
            let e = k.engine.clone();
            let fixes = e.stats().gps_fixes_dropped;
            e.api_build_for_tests(car);
            e.idle().await;
            assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
            e.stats().gps_fixes_dropped - fixes
        };
        assert!(whole > 0, "the window built whole left the far fixes out");
        let k = kit();
        let car = four_days_noted(&k, far).await;
        let e = k.engine.clone();
        e.window_plans_for_tests(car);
        e.noted_stop_once_for_tests();
        e.api_build_for_tests(car);
        e.idle().await;
        let first = e.window_plans_for_tests(car);
        let start = first.first().expect("the window was planned").0;
        assert!(!api_noted(&k, car).is_empty(), "the build did not stop part way");
        assert_eq!(api_going(&k, car).len(), 1, "the window's rest is not noted as the window's");
        // the restart: another engine on the same data
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        again.idle().await;
        again.api_build_for_tests(car);
        again.idle().await;
        let plans = again.window_plans_for_tests(car);
        assert!(api_noted(&k, car).is_empty(), "the note was left");
        assert!(api_going(&k, car).is_empty(), "the window was left noted as going");
        assert!(!plans.is_empty() && plans.iter().all(|p| p.0 == start), "the rest was planned on its own: {plans:?}");
        // (the new engine's count: the window's plan worked out again over all of it, its fixes left out counted
        // once, the same as built whole; nothing else of the car was built)
        let after = again.stats().gps_fixes_dropped;
        assert_eq!(after, whole, "the rest's plan left out other fixes than the window built whole");
        assert_eq!(again.stats().failures, 0, "{:?}", again.stats().last_error);
    });
}

/// A rebuild of the car clears what it makes again a part at a time, the car let go between the parts: a look at the
/// car's logs that comes meanwhile (a key given to the car, a log's profile change, the look at every car) leaves the
/// clearing to the rebuild. It never clears the car a second time beside it, over what the rebuild makes again.
#[test]
fn a_look_at_the_car_while_its_rebuild_clears_in_parts_leaves_the_clearing_to_it() {
    use std::sync::atomic::AtomicBool;
    let rt = rt();
    rt.block_on(async {
        // (parts of ten minutes: the forty minutes of logs are cleared in four or more)
        let k = kit_with(Options { workers: 2, clear_part_ms: 10 * 60_000, ..Options::default() });
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        let (depth, parts, twice) =
            (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (e2, d2, p2, t2) = (e.clone(), depth.clone(), parts.clone(), twice.clone());
        k.engine.clear_part_hook_for_tests(Some(Arc::new(move |c| {
            // a part of a clearing done inside another's: the car cleared twice at once
            if d2.fetch_add(1, Ordering::SeqCst) > 0 {
                t2.store(true, Ordering::SeqCst);
            }
            // after the rebuild's first part: a look at the car, as a queued comparison runs it
            if p2.fetch_add(1, Ordering::SeqCst) == 0 {
                e2.reconcile_car_for_tests(c).unwrap();
            }
            d2.fetch_sub(1, Ordering::SeqCst);
        })));
        let job = e.rebuild(engine::Scope::car(car)).unwrap();
        e.idle().await;
        k.engine.clear_part_hook_for_tests(None);
        let job = e.job(job.id).unwrap();
        assert_eq!(job.status, engine::JobStatus::Done, "{job:#?}");
        assert!(parts.load(Ordering::SeqCst) >= 4, "cleared in {} parts", parts.load(Ordering::SeqCst));
        assert!(!twice.load(Ordering::SeqCst), "the look cleared the car again beside its rebuild");
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// A log worked on between two parts of a rebuild's clearing (uploaded late, or by a look at the car) that starts in
/// the part cleared and goes on into the next: the next part takes out its samples there, and its record with them,
/// so the rebuild works on it again. Its seconds past the parts' boundary are never lost.
#[test]
fn a_log_worked_on_between_two_parts_of_a_clearing_keeps_its_samples_past_their_boundary() {
    use model::{Sample, Stream};
    let rt = rt();
    rt.block_on(async {
        // (the first part's end ten and a half minutes after the first log: inside the eleventh, a parked minute)
        let k = kit_with(Options { workers: 2, clear_part_ms: 630_000, ..Options::default() });
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        let (eleventh, _, _) = minute(10, Minute::Parked);
        let (from, to) = (T0_MS + 631_000, T0_MS + 660_000);
        let seconds = |e: &Engine| e.db().read_points::<Sample>(car, Stream::Smo, from, to).unwrap().len();
        assert!(seconds(&e) > 0, "the eleventh minute's samples past the boundary");
        let parts = Arc::new(AtomicU64::new(0));
        let (e2, p2, name) = (e.clone(), parts.clone(), eleventh.clone());
        k.engine.clear_part_hook_for_tests(Some(Arc::new(move |_| {
            // after the first part: the eleventh log worked on, as a worker does
            if p2.fetch_add(1, Ordering::SeqCst) == 0 {
                e2.work_log_for_tests(KEY, &name).unwrap();
            }
        })));
        let job = e.rebuild(engine::Scope::car(car)).unwrap();
        e.idle().await;
        k.engine.clear_part_hook_for_tests(None);
        let job = e.job(job.id).unwrap();
        assert_eq!(job.status, engine::JobStatus::Done, "{job:#?}");
        assert!(parts.load(Ordering::SeqCst) >= 2);
        assert!(seconds(&e) > 0, "the samples of {eleventh} past the parts' boundary were lost");
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// A look at the car (of no job, as each start sends one) that comes while a rebuild of a period of the car clears it
/// leaves the car to the rebuild, owed; the rebuild's own look after the clearing is the job's, which leaves out what
/// only a look of no job does (a narrow rebuild noted and not done, here the car's positions), and a rebuild of a
/// period never does it itself. The look owed is asked for again, so the noted rebuild is done, not left to the next
/// start.
#[test]
fn a_look_owed_to_a_period_rebuild_still_does_the_narrow_rebuild_noted() {
    let rt = rt();
    rt.block_on(async {
        // (parts of five minutes: the period's twenty minutes are cleared in four or more)
        let k = kit_with(Options { workers: 2, clear_part_ms: 5 * 60_000, ..Options::default() });
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.note_positions_redo_for_tests(car).unwrap();
        let parts = Arc::new(AtomicU64::new(0));
        let (e2, p2) = (e.clone(), parts.clone());
        k.engine.clear_part_hook_for_tests(Some(Arc::new(move |c| {
            // after the rebuild's first part: a look at the car, as a queued comparison runs it
            if p2.fetch_add(1, Ordering::SeqCst) == 0 {
                e2.reconcile_car_for_tests(c).unwrap();
            }
        })));
        let scope = engine::Scope { car: Some(car), from_ms: Some(T0_MS), to_ms: Some(T0_MS + 20 * 60_000) };
        let job = e.rebuild(scope).unwrap();
        e.idle().await;
        k.engine.clear_part_hook_for_tests(None);
        let job = e.job(job.id).unwrap();
        assert_eq!(job.status, engine::JobStatus::Done, "{job:#?}");
        assert!(parts.load(Ordering::SeqCst) >= 2, "cleared in {} parts", parts.load(Ordering::SeqCst));
        assert!(!e.positions_redo_noted(car).unwrap(), "the narrow rebuild noted was left to the next start");
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// A second CAN key (another car's VIN, so a car of its own) and its five parked minutes three hours after the first
/// key's: `KEY2` with its car.
const KEY2: &str = "feedc0ffee43";
const KEY2_LOGS: u64 = 5;

async fn send_key2(k: &Kit) -> u32 {
    for j in 0..KEY2_LOGS {
        let (name, log, side) =
            minute_of(KEY2, b"XP7YGCEK0RC000043", T0_MS + 3 * 3_600_000 + j * 60_000, j, Minute::Parked, (LAT, LON));
        upload(k, &name, &log).await;
        upload(k, &format!("{name}.json"), &side).await;
    }
    k.engine.idle().await;
    k.db.car_for_key(KEY2).unwrap().expect("a car for the second key")
}

/// `KEY2`'s logs, its key given to `car`, all worked on into the car: its first log names its own car's VIN, another
/// than `car`'s, so it is left out (`other_vin`), as any log naming another car's VIN is; the other four decoded.
fn key2_worked_into(e: &Engine, car: u32, why: &str) {
    let logs = query::system::logs(e, car, &Period::all(), &Paging::first(200)).unwrap().body.items;
    let key2: Vec<_> = logs.iter().filter(|l| l.name.starts_with(KEY2)).collect();
    let words: Vec<_> = key2.iter().map(|l| (l.name.as_str(), l.decoded)).collect();
    assert_eq!(key2.len(), KEY2_LOGS as usize, "{why}: {words:?}");
    assert_eq!(
        logs.iter().filter(|l| l.decoded == "decoded").count(),
        (N + KEY2_LOGS - 1) as usize,
        "{why}: {words:?}"
    );
    assert_eq!(key2.iter().filter(|l| l.decoded == "left_out").count(), 1, "only the log naming KEY2's VIN: {words:?}");
}

/// The car's rebuild mark as a restart leaves a whole-history rebuild cut off before its clearing was done.
fn cut_off_rebuild(k: &Kit, car: u32) {
    let mark = serde_json::json!({ "from_ms": 0, "to_ms": u64::MAX, "started_ms": 1, "cleared": false });
    k.db.kv().put("engine", &format!("car/{car}/rebuild"), &serde_json::to_vec(&mark).unwrap()).unwrap();
}

/// Waits (at most ten seconds) until no work is queued or under way, from a hook that runs inside the engine.
fn wait_idle(e: &Engine) {
    for _ in 0..10_000 {
        if e.queued() == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("the work queued never ended");
}

/// A look at the car carrying on a rebuild a restart cut off clears the car a part at a time, the car let go between
/// the parts; a key given to the car meanwhile asks for a look, which leaves the car to the clearing one. That one
/// works the keys the car has once its clearing is done, so the key's logs are worked on into the car, never only
/// those of the keys it had before.
#[test]
fn a_key_given_to_the_car_while_a_look_clears_it_has_its_logs_worked_on_by_that_look() {
    let rt = rt();
    rt.block_on(async {
        // (parts of ten minutes: the forty minutes of logs are cleared in four or more)
        let k = kit_with(Options { workers: 2, clear_part_ms: 10 * 60_000, ..Options::default() });
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let other = send_key2(&k).await;
        assert_ne!(car, other);
        let e = k.engine.clone();
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        cut_off_rebuild(&k, car);
        let parts = Arc::new(AtomicU64::new(0));
        let (e2, p2) = (e.clone(), parts.clone());
        k.engine.clear_part_hook_for_tests(Some(Arc::new(move |c| {
            // after the first part: the second key given to the car, and the look that asks for done
            if p2.fetch_add(1, Ordering::SeqCst) == 0 {
                e2.assign_key(KEY2, c).unwrap();
                wait_idle(&e2);
            }
        })));
        tokio::task::block_in_place(|| e.reconcile_car_for_tests(car)).unwrap();
        e.idle().await;
        k.engine.clear_part_hook_for_tests(None);
        assert!(parts.load(Ordering::SeqCst) >= 2, "cleared in {} parts", parts.load(Ordering::SeqCst));
        tokio::task::block_in_place(|| {
            key2_worked_into(
                &e,
                car,
                "the logs of the key given to the car during the clearing were not worked on into it",
            )
        });
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// As above, but the look that clears the car ends part way (here a panic; an error the same) after the look the key
/// asked for left the car to it: that look is asked for again as the clearing's gate goes, so the clearing is done
/// and the key's logs are worked on into the car, never left until some later look.
#[test]
fn a_look_left_to_a_clearing_that_ends_part_way_is_asked_for_again() {
    let rt = rt();
    rt.block_on(async {
        let k = kit_with(Options { workers: 2, clear_part_ms: 10 * 60_000, ..Options::default() });
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        send_key2(&k).await;
        let e = k.engine.clone();
        cut_off_rebuild(&k, car);
        let parts = Arc::new(AtomicU64::new(0));
        let (e2, p2) = (e.clone(), parts.clone());
        k.engine.clear_part_hook_for_tests(Some(Arc::new(move |c| {
            // after the first part: the second key given to the car, its look left to this clearing, which then fails
            if p2.fetch_add(1, Ordering::SeqCst) == 0 {
                e2.assign_key(KEY2, c).unwrap();
                wait_idle(&e2);
                panic!("a made-up failure part way through the clearing");
            }
        })));
        let r = tokio::task::block_in_place(|| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| e.reconcile_car_for_tests(car)))
        });
        assert!(r.is_err(), "the made-up failure");
        e.idle().await;
        k.engine.clear_part_hook_for_tests(None);
        assert!(parts.load(Ordering::SeqCst) >= 2, "the clearing was never done again");
        tokio::task::block_in_place(|| {
            key2_worked_into(&e, car, "the look left to the clearing that failed was never made")
        });
    });
}

/// A CAN key taken from its car, and the server stopped (a crash, or an error) before the key's samples were taken
/// out of the car: what is left to do is kept, and the next look at the car takes them out. The car never keeps
/// another car's positions and speeds for good.
#[test]
fn a_key_taken_from_its_car_and_a_crash_before_its_samples_went_the_next_look_takes_them_out() {
    use model::{Sample, Stream};
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let (from, to) = (T0_MS, T0_MS + (N + 1) * 60_000);
        let samples = |e: &Engine| e.db().read_points::<Sample>(car, Stream::Smo, from, to).unwrap().len();
        assert!(samples(&e) > 0);
        e.drop_key_crash_for_tests();
        assert!(tokio::task::block_in_place(|| e.unassign_key(KEY)).is_err(), "the made-up crash");
        assert!(samples(&e) > 0, "the crash came before the key's samples were taken out");
        // the next start's look at the car
        tokio::task::block_in_place(|| e.reconcile_car_for_tests(car)).unwrap();
        assert_eq!(samples(&e), 0, "the samples of the key taken from the car stayed in it");
        e.idle().await;
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// A CAN key taken from its car, and the server stopped (a crash) once the key's day records were written: the next
/// look at the car finds no entry of the key left, and the key's logs' firmware fingerprints are gone all the same.
/// The car never keeps another car's software updates for good.
#[test]
fn a_key_taken_from_its_car_and_a_crash_once_its_days_were_written_leaves_no_firmware_of_it() {
    rt().block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // made-up fingerprints on three of the key's logs: an install between the first and the second
        let (a, b) = (0x06ac_6a37, 0x01b6_621d);
        for (i, v) in [(5, a), (20, b), (30, b)] {
            let name = minute(i, Minute::Parked).0;
            let t = T0_MS + i * 60_000;
            let vals = [("VCFRONT_infoAppCrc", v, t, t + 60_000), ("BMS_appCrc", 0x11, t, t + 60_000)];
            tokio::task::block_in_place(|| e.fw_note_values_for_tests(car, &name, &vals)).unwrap();
        }
        let updates = |e: &Engine| {
            tokio::task::block_in_place(|| query::software::updates(e, car, &Period::all(), &Paging::first(100)))
                .unwrap()
                .body
                .items
                .len()
        };
        assert!(updates(&e) > 0, "the key's fingerprints made no update");
        e.drop_key_crash_days_for_tests();
        assert!(tokio::task::block_in_place(|| e.unassign_key(KEY)).is_err(), "the made-up crash");
        // (the server stops, as a crash would: the look a failure asks for a little later is the next start's)
        e.stopping();
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        again.idle().await;
        tokio::task::block_in_place(|| again.reconcile_car_for_tests(car)).unwrap();
        again.idle().await;
        assert_eq!(decoded(&again, car), 0, "the taken key's logs are still the car's");
        assert_eq!(updates(&again), 0, "the taken key's firmware fingerprints are still the car's");
        e.idle().await;
    });
}

/// A rebuild of a period that no drive or charge crosses the end of, when it began: a drive that does is worked on
/// between two parts of its clearing (its log uploaded late). The part that ends at the period's end takes out the
/// drive and keeps its seconds after the end, so the rebuild's mark says so as that part is cleared (the drive's head
/// worked on a log at a time after the clearing, as when the drive was there from the start), never what it said
/// before the late log came.
#[test]
fn a_drive_across_the_periods_end_made_between_two_parts_of_its_clearing_is_on_the_rebuild_mark() {
    use std::sync::Mutex;
    let rt = rt();
    rt.block_on(async {
        // (parts of ten minutes: the forty minutes of logs are cleared in four, the period's end in a fifth)
        let k = Arc::new(kit_with(Options { workers: 2, clear_part_ms: 10 * 60_000, ..Options::default() }));
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        // the late drive: a minute an hour after the first log, moving for its first fifty seconds; the period ends
        // thirty seconds into it
        let late_at = T0_MS + 3_600_000;
        let to = late_at + 30_000;
        let (name, log, side) = minute_at(late_at, N, Minute::Drive);
        let key = format!("car/{car}/rebuild");
        let marks: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        let parts = Arc::new(AtomicU64::new(0));
        let (k2, p2, m2) = (k.clone(), parts.clone(), marks.clone());
        k.engine.clear_part_hook_for_tests(Some(Arc::new(move |_| {
            // after the first part: the late log uploaded and worked on, as a worker does
            if p2.fetch_add(1, Ordering::SeqCst) == 0 {
                let k3 = k2.clone();
                let (n, log, side) = (name.clone(), log.clone(), side.clone());
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                    rt.block_on(async {
                        upload(&k3, &n, &log).await;
                        upload(&k3, &format!("{n}.json"), &side).await;
                    });
                })
                .join()
                .unwrap();
                k2.engine.work_log_for_tests(KEY, &name).unwrap();
            }
            // the mark as each part left it
            let v = k2.db.kv().get("engine", &key).unwrap().map(|v| serde_json::from_slice(&v).unwrap());
            m2.lock().unwrap().push(v.unwrap_or(serde_json::Value::Null));
        })));
        let scope = engine::Scope { car: Some(car), from_ms: Some(T0_MS), to_ms: Some(to) };
        let job = e.rebuild(scope).unwrap();
        e.idle().await;
        k.engine.clear_part_hook_for_tests(None);
        let job = e.job(job.id).unwrap();
        assert_eq!(job.status, engine::JobStatus::Done, "{job:#?}");
        let marks = marks.lock().unwrap().clone();
        assert!(marks.len() >= 2, "cleared in {} parts", marks.len());
        let first = &marks[0];
        assert_eq!(first["end_clear"], serde_json::json!(true), "no drive across the end at first: {first}");
        let last = marks.last().unwrap();
        assert_eq!(last["end_clear"], serde_json::json!(false), "the late drive across the end: {last}");
        let cut = last["cut_from_ms"].as_u64().unwrap_or_else(|| panic!("no drive across the end on {last}"));
        assert!((late_at..to).contains(&cut), "the drive across the end from {cut}");
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize + 1);
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// A stop of the engine waits for the full rebuild's worker as for its other threads that write the data folder (the
/// run's shadow, its record, the switch): it says they ended only once the worker ended, its run left for the next
/// start, so nothing it writes comes after a restart, an import switch or a move went on.
#[test]
fn a_stop_waits_for_the_full_rebuilds_worker_to_end() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // the worker held in its decoding, and slow to end once stopped (as a step under way runs on after the stop)
        e.full_rebuild_hold_at(Some(Phase::Decoding));
        e.full_rebuild_exit_hook(Some(Arc::new(|| std::thread::sleep(std::time::Duration::from_millis(1500)))));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while e.full_rebuild_status().unwrap().unwrap().phase != Phase::Decoding {
            assert!(std::time::Instant::now() < until, "never at Decoding");
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert!(e.full_rebuild_worker());
        assert!(e.writers_running() >= 1, "the full rebuild's worker is not counted as writing the data folder");
        let t = std::time::Instant::now();
        let e2 = e.clone();
        let ended =
            tokio::task::spawn_blocking(move || e2.stop_writers(std::time::Duration::from_secs(20))).await.unwrap();
        assert!(ended, "the stop gave up on the engine's writers within its wait");
        assert!(!e.full_rebuild_worker(), "the stop said its writers ended while the full rebuild's worker still ran");
        assert!(t.elapsed() >= std::time::Duration::from_secs(1), "{:?}", t.elapsed());
        assert_eq!(e.writers_running(), 0);
        let r = e.full_rebuild_status().unwrap().unwrap();
        assert!(r.running() && r.phase == Phase::Decoding, "the run is not left for the next start: {r:#?}");
    });
}

// ---- a power cut and a kill in a full rebuild: what a start after them finds and makes of it

use vault::disk::{Op, Watch, watch};

/// Everything of the car a page reads, to tell one history from another: its points by input, its drives and charges,
/// its days' records and its record's version, inputs and logs (not when things were worked out).
fn history(db: &db::Db, car: u32) -> std::collections::BTreeMap<String, String> {
    let mut all = std::collections::BTreeMap::new();
    for s in [model::Stream::Smo, model::Stream::TeslaApi, model::Stream::Teslamate] {
        let p = db.read_points::<model::Sample>(car, s, 0, T0_MS + 100 * 86_400_000).unwrap();
        all.insert(format!("points {s:?}"), format!("{} {}", p.len(), hex::encode(Sha256::digest(format!("{p:?}")))));
    }
    let q = db::Query::default();
    for d in db.list::<model::Drive>(car, &q).unwrap().items {
        all.insert(format!("drive {}", d.id), format!("{:?} {} {}", d.source, d.start_ms, d.end_ms));
    }
    for c in db.list::<model::Charge>(car, &q).unwrap().items {
        all.insert(format!("charge {}", c.id), format!("{} {}", c.start_ms, c.end_ms));
    }
    for key in db.kv().keys("engine").unwrap() {
        if key.starts_with(&format!("car/{car}/day/")) || key.starts_with(&format!("car/{car}/fw/")) {
            all.insert(key, String::new());
        }
    }
    let m: serde_json::Value =
        serde_json::from_slice(&db.kv().get("engine", &format!("car/{car}")).unwrap().unwrap()).unwrap();
    for k in ["version", "decoded", "days", "api_days", "api_last_ms"] {
        all.insert(format!("record {k}"), m[k].to_string());
    }
    all
}

/// A car with logs, API data and an import's samples, made once by a full rebuild: its kit, and its history then.
async fn rebuilt() -> (Kit, u32, std::collections::BTreeMap<String, String>) {
    rebuilt_with(Options { workers: 2, ..Options::default() }).await
}

/// [`rebuilt`] by an engine with other options.
async fn rebuilt_with(opts: Options) -> (Kit, u32, std::collections::BTreeMap<String, String>) {
    let k = kit_with(opts);
    send_all(&k).await;
    k.engine.idle().await;
    let car = the_car(&k);
    store_api(&k.engine, car, T0_MS + 5 * 3_600_000, 30);
    let t = T0_MS - 3 * 86_400_000;
    let old: Vec<model::Sample> = (0..50u64)
        .map(|i| model::Sample { t_ms: t + i * 60_000, soc: Some(60.0), ..model::Sample::default() })
        .collect();
    k.db.write_points(car, model::Stream::Teslamate, t, t + 86_400_000, &old).unwrap();
    k.engine.idle().await;
    k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
    assert_eq!(full_done(&k.engine).await.status, FullStatus::Done);
    let h = history(&k.db, car);
    assert!(h["points TeslaApi"].starts_with("30 ") && h["points Teslamate"].starts_with("50 "), "{h:#?}");
    (k, car, h)
}

/// Waits until the run's worker is gone with the run left as it stands, and everything else of the engine is done.
async fn worker_killed(e: &Engine) {
    for _ in 0..60_000 {
        if e.full_worker_alive().unwrap() == Some(false) {
            e.stopping();
            let e = e.clone();
            tokio::task::spawn_blocking(move || e.stop_writers(std::time::Duration::from_secs(20))).await.unwrap();
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("the worker never stopped: {:#?}", e.full_rebuild_status().unwrap());
}

/// The server started again over the same data folder: everything opened anew.
fn started_again(k: Kit) -> Kit {
    started_with(k, Options { workers: 2, ..Options::default() })
}

/// [`started_again`] with other options.
fn started_with(k: Kit, opts: Options) -> Kit {
    let Kit { _dir: dir, store, judge, engine, db } = k;
    drop((store, judge, engine, db));
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    let v = Arc::new(vault::Vault::open(&data, &keys).unwrap());
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let engine = Engine::new(db.clone(), store.clone(), opts);
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    Kit { _dir: dir, store, judge, engine, db }
}

/// Stops every step on the disk from the `n`th (from 0) that `at` picks on, as a kill of the server there does.
fn killed_at(w: &Watch, n: u64, at: impl Fn(&Op) -> bool + Send + Sync + 'static) {
    let (met, dead) = (AtomicU64::new(0), std::sync::atomic::AtomicBool::new(false));
    w.stop_at(move |op| {
        if at(op) && met.fetch_add(1, Ordering::SeqCst) == n {
            dead.store(true, Ordering::SeqCst);
        }
        dead.load(Ordering::SeqCst).then(|| std::io::Error::other("stopped as by a crash, for a test"))
    });
}

/// The run's record as the db has it, changed by `f`.
fn edit_record(db: &db::Db, f: impl FnOnce(&mut serde_json::Value)) {
    let mut rec: serde_json::Value =
        serde_json::from_slice(&db.kv().get("engine", "full-rebuild").unwrap().unwrap()).unwrap();
    f(&mut rec);
    db.kv().put("engine", "full-rebuild", &serde_json::to_vec(&rec).unwrap()).unwrap();
}

/// The run's record as a server from before copies were synced and shadows removed whole wrote it.
fn as_an_older_server(db: &db::Db) {
    edit_record(db, |r| {
        r["seed"].as_object_mut().unwrap().remove("on_disk");
        r.as_object_mut().unwrap().remove("switch_records_done");
    });
}

/// The power goes (what was not synced is lost) at each point of a run, or the server is killed half way through
/// removing the shadow: the next start ends with the history a run never cut gives, nothing of the inputs' lost.
fn power_cut_in_a_full_rebuild(what: &str) {
    power_cut_in_a_run(what, false);
}

/// [`power_cut_in_a_full_rebuild`] (`late`: the copy's writes not waited for until it is switched to).
fn power_cut_in_a_run(what: &str, late: bool) {
    let rt = rt();
    rt.block_on(async {
        let opts = || if late { late_syncs() } else { Options { workers: 2, ..Options::default() } };
        let (k, car, whole) = rebuilt_with(opts()).await;
        // (so a run said to be done with the old history in place is told)
        k.engine.set_car_version(car, "of an older server").unwrap();
        let data = k._dir.path().join("data");
        let w = watch(&data);
        let d = data.join("db");
        match what {
            "in the seed's copy" => killed_at(&w, 5, |o| matches!(o, Op::Copy(_))),
            // (past the copy: the kept keys being copied in)
            "the seed copied, the phase not left" => killed_at(
                &w,
                3,
                |o| matches!(o, Op::Rename(_, to) if to.to_string_lossy().contains(".full-rebuild/db/kv")),
            ),
            "decoding" => k.engine.full_rebuild_crash_at(Some(Phase::Decoding)),
            "the copy on the disk, not noted" => {
                killed_at(&w, 0, move |o| matches!(o, Op::Rename(_, to) if *to == d.join("adopt")));
            }
            "between the renames" => k.db.crash_at(Some(db::Crash::BetweenSwapRenames)),
            "switched, the old folder going" => {
                let old = d.join(format!("trash/{car}-replaced"));
                killed_at(&w, 2, move |o| matches!(o, Op::Remove(p) if p.starts_with(&old)));
            }
            "half way through the records" => {
                k.engine.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::CrashMidway)));
            }
            // (wherever it is while it goes)
            _ => killed_at(&w, 9, |o| {
                matches!(o, Op::Remove(p) if p.to_string_lossy().contains(".full-rebuild")
                    && p.extension().is_some_and(|x| x == "kv"))
            }),
        }
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        worker_killed(&k.engine).await;
        if what.starts_with("half way through removing") {
            w.end();
        } else {
            w.power_cut();
        }
        let k = started_with(k, opts());
        assert!(!k.db.adopt_pending().unwrap(), "{what}");
        assert!(k.engine.full_rebuild_status().unwrap().unwrap().running(), "{what}");
        k.engine.start().unwrap();
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, FullStatus::Done, "{what}: {r:#?}");
        assert_eq!(history(&k.db, car), whole, "{what}");
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "{what}");
        let again = k.engine.full_rebuild_windows();
        match what {
            // (switched before the kill: what follows is all that is left)
            "half way through removing the shadow" | "half way through the records" => {
                assert_eq!(again, 0, "{what}: the car was decoded again");
            }
            _ => {}
        }
    });
}

macro_rules! cases {
    ($run:ident: $($name:ident = $what:literal,)*) => {
        $(#[test]
        fn $name() {
            $run($what);
        })*
    };
}

cases! { power_cut_in_a_full_rebuild:
    a_power_cut_in_the_seeds_copy = "in the seed's copy",
    a_power_cut_after_the_seeds_copy = "the seed copied, the phase not left",
    a_power_cut_as_the_decoding_starts = "decoding",
    a_power_cut_before_the_switchs_note = "the copy on the disk, not noted",
    a_power_cut_between_the_switchs_renames = "between the renames",
    a_power_cut_after_the_switch = "switched, the old folder going",
    a_power_cut_half_way_through_the_switchs_records = "half way through the records",
    a_kill_half_way_through_removing_the_shadow = "half way through removing the shadow",
}

/// What an older server left when it was killed while it removed the shadow, file by file, its record still saying
/// the car is switching: a switch that was done is never done again from what is left, and a shadow dropped by a
/// cancel is never switched to nor taken for a switch that was done.
fn an_older_servers_half_removed_shadow(what: &str) {
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole) = rebuilt().await;
        k.engine.set_car_version(car, "of an older server").unwrap();
        let shadow = k._dir.path().join("data").join(engine::full::SHADOW);
        let w = watch(&k._dir.path().join("data"));
        let s = shadow.clone();
        match what {
            "half way through the records" => {
                k.engine.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::CrashMidway)));
            }
            _ if what.starts_with("switched") => {
                killed_at(&w, 0, move |o| matches!(o, Op::Rename(from, _) if *from == s));
            }
            _ if what.starts_with("cancelled") => k.engine.full_rebuild_crash_at(Some(Phase::Switching)),
            _ => k.engine.full_rebuild_crash_at(Some(Phase::Days)),
        }
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        worker_killed(&k.engine).await;
        w.end();
        let k = started_again(k);
        as_an_older_server(&k.db);
        let half = |dir: std::path::PathBuf, ext: &str| {
            let mut files = Vec::new();
            let mut dirs = vec![dir];
            while let Some(d) = dirs.pop() {
                for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
                    if e.is_dir() {
                        dirs.push(e);
                    } else if e.extension().is_some_and(|x| x == ext) {
                        files.push(e);
                    }
                }
            }
            files.sort();
            assert!(files.len() > 1, "{what}: {files:?}");
            for f in files.iter().step_by(2) {
                std::fs::remove_file(f).unwrap();
            }
        };
        match what {
            _ if what.ends_with("half the records gone") => half(shadow.join("db/kv"), "kv"),
            "switched, its fleet gone" => {
                for f in ["fleet.snap", "fleet.log"] {
                    let _ = std::fs::remove_file(shadow.join("db").join(f));
                }
            }
            _ if what.ends_with("all gone") => std::fs::remove_dir_all(&shadow).unwrap(),
            "cancelled, the car's folder gone" => {
                std::fs::remove_dir_all(shadow.join(format!("db/cars/{car}"))).unwrap();
            }
            "cancelled, half the car's folder gone" => half(shadow.join(format!("db/cars/{car}")), "log"),
            _ => {}
        }
        k.engine.start().unwrap();
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, FullStatus::Done, "{what}: {r:#?}");
        assert_eq!(history(&k.db, car), whole, "{what}");
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "{what}");
        if what.starts_with("cancelled") {
            assert!(k.engine.full_rebuild_windows() > 0, "{what}: taken for a car switched, its old history kept");
        }
    });
}

cases! { an_older_servers_half_removed_shadow:
    an_older_servers_switched_shadow_without_half_its_records = "switched, half the records gone",
    an_older_servers_switched_shadow_without_its_fleet = "switched, its fleet gone",
    an_older_servers_switched_shadow_gone = "switched, all gone",
    an_older_servers_switch_half_way_through_its_records = "half way through the records",
    an_older_servers_cancelled_shadow_without_the_cars_folder = "cancelled, the car's folder gone",
    an_older_servers_cancelled_shadow_without_half_the_cars_folder = "cancelled, half the car's folder gone",
    an_older_servers_cancelled_shadow_gone = "cancelled, all gone",
    an_older_servers_decoding_shadow_without_half_its_records = "decoding, half the records gone",
}

/// A cancel of a run that stopped before its switch touched the car, the server killed while the shadow goes: the run
/// is cancelled, never taken for a switch that was done, and what is left of the shadow goes at the next start.
#[test]
fn a_kill_while_a_cancel_removes_the_shadow_leaves_the_run_cancelled() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, _) = rebuilt().await;
        k.engine.set_car_version(car, "of an older server").unwrap();
        let before = history(&k.db, car);
        k.engine.full_rebuild_crash_at(Some(Phase::Switching));
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        for _ in 0..60_000 {
            if k.engine.full_worker_alive().unwrap() == Some(false) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let w = watch(&k._dir.path().join("data"));
        killed_at(&w, 2, |o| matches!(o, Op::Remove(p) if p.to_string_lossy().contains(".full-rebuild")));
        let _ = k.engine.cancel_full_rebuild();
        w.end();
        let k = started_again(k);
        let r = k.engine.full_rebuild_status().unwrap().unwrap();
        assert_eq!(r.status, FullStatus::Cancelled, "{r:#?}");
        k.engine.start().unwrap();
        k.engine.idle().await;
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
        assert_eq!(history(&k.db, car), before);
    });
}

/// A disk that fails the sync of the switch's copy: the run fails, says why in plain words, and the car keeps the
/// history it has.
#[test]
fn a_copy_that_cannot_be_put_on_the_disk_fails_the_run_and_keeps_the_history() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, _) = rebuilt().await;
        k.engine.set_car_version(car, "of an older server").unwrap();
        let before = history(&k.db, car);
        let w = watch(&k._dir.path().join("data"));
        k.engine.full_rebuild_hold_at(Some(Phase::Switching));
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        while k.engine.full_rebuild_status().unwrap().unwrap().phase != Phase::Switching {
            assert!(k.engine.full_rebuild_status().unwrap().unwrap().running());
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        w.stop_at(|o| matches!(o, Op::Sync(_)).then(|| std::io::Error::other("no space left on device")));
        k.engine.full_rebuild_hold_at(None);
        let r = full_done(&k.engine).await;
        w.end();
        assert_eq!(r.status, FullStatus::Failed, "{r:#?}");
        let why = r.error.unwrap();
        assert!(why.contains("the car keeps the one it has") && why.contains("no space left on device"), "{why}");
        assert!(!r.switch_unfinished);
        assert_eq!(history(&k.db, car), before);
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
    });
}

/// Where an older server left a switch that can't be gone on from, and what is asked of the run by then or while the
/// car is made again: the car ends on a whole new history every time, never half switched, and only then is the run
/// cancelled or paused.
fn an_older_servers_switch_made_whole(left: &str, asked: &str) {
    let what = format!("{left}, {asked}");
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole) = rebuilt().await;
        k.engine.set_car_version(car, "of an older server").unwrap();
        let crash = match left {
            "its records half switched, tried again" | "its shadow's pack records gone" => SwitchTest::CrashMidway,
            _ => SwitchTest::Crash,
        };
        match left {
            "cancelled as it was to swap" => k.engine.full_rebuild_crash_at(Some(Phase::Switching)),
            _ => k.engine.full_rebuild_switch_test(Some((SwitchStep::Records, crash))),
        }
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        worker_killed(&k.engine).await;
        let k = started_again(k);
        as_an_older_server(&k.db);
        let shadow = k._dir.path().join("data").join(engine::full::SHADOW);
        let mut step = "waiting_for_lock";
        match left {
            "cancelled as it was to swap" => {
                std::fs::remove_dir_all(shadow.join(format!("db/cars/{car}"))).unwrap();
                step = "swapping";
            }
            // (every day's record there, something else of the car gone)
            "its shadow's pack records gone" => {
                let sdb = k.db.open_shadow(engine::full::SHADOW).unwrap().unwrap();
                let pack = sdb.kv().keys("battery").unwrap();
                assert!(!pack.is_empty());
                for key in pack {
                    sdb.kv().delete("battery", &key).unwrap();
                }
                step = "records";
            }
            _ => {}
        }
        edit_record(&k.db, |r| {
            r["switch_step"] = serde_json::json!(step);
            if asked == "an update that changes the decoding" {
                r["version"] = serde_json::json!("another");
            }
        });
        k.engine.set_full_rebuild_grace_ms(0);
        let ask = |what: &str| match what {
            "cancelled" => assert!(k.engine.cancel_full_rebuild().unwrap()),
            _ => drop(k.engine.full_rebuild_when(engine::full::When::Pause).unwrap()),
        };
        match asked {
            "cancelled" | "paused" => ask(asked),
            "cancelled meanwhile" | "paused meanwhile" => k.engine.full_rebuild_hold_at(Some(Phase::Decoding)),
            _ => {}
        }
        k.engine.start().unwrap();
        if let Some(asked) = asked.strip_suffix(" meanwhile") {
            for _ in 0..60_000 {
                if k.engine.full_rebuild_status().unwrap().unwrap().phase == Phase::Decoding {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!(k.engine.full_rebuild_status().unwrap().unwrap().phase, Phase::Decoding, "{what}");
            ask(asked);
            k.engine.full_rebuild_hold_at(None);
        }
        let r = full_done(&k.engine).await;
        let end = if asked.starts_with("cancelled") { FullStatus::Cancelled } else { FullStatus::Done };
        assert_eq!(r.status, end, "{what}: {r:#?}");
        assert!(!r.switch_unfinished, "{what}");
        assert_eq!(history(&k.db, car), whole, "{what}");
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "{what}");
        assert!(k.engine.version_stale().is_empty(), "{what}");
        assert!(k.engine.full_rebuild_windows() > 0, "{what}: gone on from a shadow not to be trusted");
    });
}

macro_rules! left_by_an_older_server {
    ($($name:ident = $left:literal, $asked:literal;)*) => {
        $(#[test]
        fn $name() {
            an_older_servers_switch_made_whole($left, $asked);
        })*
    };
}

left_by_an_older_server! {
    an_older_servers_switch_tried_again_goes_on = "its records half switched, tried again", "nothing";
    an_older_servers_switch_tried_again_then_cancelled = "its records half switched, tried again", "cancelled";
    an_older_servers_switch_tried_again_then_paused = "its records half switched, tried again", "paused";
    an_older_servers_switch_cancelled_while_made_again = "its records half switched, tried again", "cancelled meanwhile";
    an_older_servers_switch_paused_while_made_again = "its records half switched, tried again", "paused meanwhile";
    an_older_servers_switch_tried_again_then_updated =
        "its records half switched, tried again", "an update that changes the decoding";
    an_older_servers_swap_tried_again_then_cancelled = "swapped alone, tried again", "cancelled";
    an_older_servers_cancel_as_it_was_to_swap = "cancelled as it was to swap", "nothing";
    an_older_servers_shadow_without_its_pack_records = "its shadow's pack records gone", "nothing";
}

/// A kill while a car is made again for an older server's half switch: the next start still owes it whole, the cancel
/// asked before the kill or not.
#[test]
fn a_kill_while_a_half_switched_car_is_made_again_still_owes_it() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole) = rebuilt().await;
        k.engine.set_car_version(car, "of an older server").unwrap();
        k.engine.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::CrashMidway)));
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        worker_killed(&k.engine).await;
        let mut k = started_again(k);
        as_an_older_server(&k.db);
        edit_record(&k.db, |r| r["switch_step"] = serde_json::json!("waiting_for_lock"));
        assert!(k.engine.cancel_full_rebuild().unwrap());
        for at in [Phase::Copying, Phase::Decoding, Phase::Switching] {
            k.engine.full_rebuild_crash_at(Some(at));
            k.engine.start().unwrap();
            worker_killed(&k.engine).await;
            k = started_again(k);
            assert!(k.engine.full_rebuild_status().unwrap().unwrap().running(), "{at:?}");
        }
        k.engine.start().unwrap();
        assert_eq!(full_done(&k.engine).await.status, FullStatus::Cancelled);
        assert_eq!(history(&k.db, car), whole);
    });
}

/// A disk filled by a full rebuild's copy: nothing more is written on it, no folder made and nothing renamed, until
/// something goes.
fn full_until_something_goes(w: &Watch, from: impl Fn(&Op) -> bool + Send + Sync + 'static) {
    let full = std::sync::atomic::AtomicBool::new(false);
    w.stop_at(move |op| {
        if matches!(op, Op::Remove(_)) {
            full.store(false, Ordering::SeqCst);
        } else if from(op) {
            full.store(true, Ordering::SeqCst);
        }
        (full.load(Ordering::SeqCst) && !matches!(op, Op::SyncDir(_)))
            .then(|| std::io::Error::from(std::io::ErrorKind::StorageFull))
    });
}

#[test]
fn a_copy_that_fills_the_disk_goes_and_the_run_ends_failed() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, _) = rebuilt().await;
        k.engine.set_car_version(car, "of an older server").unwrap();
        let before = history(&k.db, car);
        let _ = std::fs::remove_dir_all(k._dir.path().join("data/db/trash"));
        let w = watch(&k._dir.path().join("data"));
        let n = AtomicU64::new(0);
        full_until_something_goes(&w, move |o| matches!(o, Op::Copy(_)) && n.fetch_add(1, Ordering::SeqCst) == 4);
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&k.engine).await;
        w.end();
        assert_eq!(r.status, FullStatus::Failed, "{r:#?}");
        assert!(!r.switch_unfinished);
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "the copy stays on the full disk");
        assert_eq!(history(&k.db, car), before);
        assert_eq!(k.engine.rebuild_history().unwrap()[0].state, "failed");
    });
}

/// A run stopped at any phase before its switch, the disk full since: a cancel takes its copy away and ends it.
#[test]
fn a_cancel_frees_a_full_disk() {
    for at in [Phase::Decoding, Phase::Switching] {
        let rt = rt();
        rt.block_on(async {
            let (k, car, _) = rebuilt().await;
            k.engine.set_car_version(car, "of an older server").unwrap();
            let before = history(&k.db, car);
            k.engine.full_rebuild_crash_at(Some(at));
            k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            for _ in 0..60_000 {
                if k.engine.full_worker_alive().unwrap() == Some(false) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(k.db.shadow_bytes(engine::full::SHADOW) > 0);
            let _ = std::fs::remove_dir_all(k._dir.path().join("data/db/trash"));
            let w = watch(&k._dir.path().join("data"));
            let n = AtomicU64::new(0);
            full_until_something_goes(&w, move |_| n.fetch_add(1, Ordering::SeqCst) == 0);
            assert!(k.engine.cancel_full_rebuild().unwrap(), "{at:?}");
            w.end();
            let r = k.engine.full_rebuild_status().unwrap().unwrap();
            assert_eq!(r.status, FullStatus::Cancelled, "{at:?}: {r:#?}");
            assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "{at:?}: the copy stays on the full disk");
            let k = started_again(k);
            k.engine.start().unwrap();
            k.engine.idle().await;
            assert_eq!(history(&k.db, car), before, "{at:?}");
        });
    }
}

/// An import that stores a file a day for hundreds of days while the switch waits for the car: copied and synced with
/// the car let go, at most a few files of it under the hold, and all of it in the new history.
#[test]
fn many_files_stored_while_the_switch_waits_are_not_copied_under_its_hold() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, _) = rebuilt().await;
        let w = watch(&k._dir.path().join("data"));
        k.engine.full_rebuild_switch_test(Some((SwitchStep::WaitingForLock, SwitchTest::Hold)));
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        at_step(&k.engine, SwitchStep::WaitingForLock);
        for d in 0..200u64 {
            let t = T0_MS - (d + 10) * 86_400_000;
            let one = [model::Sample { t_ms: t, soc: Some(50.0), ..model::Sample::default() }];
            k.db.write_points(car, model::Stream::Teslamate, t, t + 86_400_000, &one).unwrap();
        }
        let (held, free) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (h, f, e) = (held.clone(), free.clone(), k.engine.clone());
        w.stop_at(move |op| {
            if matches!(op, Op::Sync(p) if p.to_string_lossy().contains("teslamate")) {
                if e.car_lock_held_for_tests(car) { &h } else { &f }.fetch_add(1, Ordering::SeqCst);
            }
            None
        });
        k.engine.full_rebuild_switch_test(None);
        assert_eq!(full_done(&k.engine).await.status, FullStatus::Done);
        w.end();
        let (held, free) = (held.load(Ordering::SeqCst), free.load(Ordering::SeqCst));
        assert!(held <= db::SETTLED_COPY_FILES as u64, "{held} files synced with the car held, {free} without");
        assert!(free >= 100, "{free}");
        let n = k.db.read_points::<model::Sample>(car, model::Stream::Teslamate, 0, T0_MS).unwrap().len();
        assert_eq!(n, 250);
    });
}

/// A switch whose first rename fails, its note staying: what an input stores until the switch is tried again is in the
/// new history.
#[test]
fn api_data_stored_between_a_failed_swap_and_its_retry_is_kept() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole) = rebuilt().await;
        let e = k.engine.clone();
        e.full_rebuild_retry_base_ms(1);
        let w = watch(&k._dir.path().join("data"));
        w.stop_at(|o| match o {
            Op::Rename(_, to) if to.to_string_lossy().ends_with("-replaced") => Some(std::io::Error::other("refused")),
            Op::Remove(p) if p.ends_with("db/adopt") => Some(std::io::Error::other("refused")),
            _ => None,
        });
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        for _ in 0..60_000 {
            if e.full_worker_alive().unwrap() != Some(true) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(k.db.adopt_pending().unwrap());
        assert_eq!(e.full_rebuild_status().unwrap().unwrap().switch_attempts, 1);
        store_api(&e, car, T0_MS + 9 * 3_600_000, 20);
        w.end();
        let r = full_done_ticking(&e).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        let h = history(&k.db, car);
        assert!(h["points TeslaApi"].starts_with("50 "), "stored meanwhile and lost: {}", h["points TeslaApi"]);
        assert_eq!(h["points Smo"], whole["points Smo"]);
    });
}

/// A disk with no room for as long as more than a part of the shadow's copy is on it, from the `n`th file copied on:
/// nothing is written, no folder made, nothing renamed.
fn filled_by_the_copy(w: &Watch, data: &std::path::Path, n: u64, times: u64) {
    let cars = data.join(engine::full::SHADOW).join("db/cars");
    let (copied, filled) = (AtomicU64::new(0), AtomicU64::new(0));
    let full = std::sync::atomic::AtomicBool::new(n == 0);
    w.stop_at(move |op| {
        if matches!(op, Op::Copy(p) if p.starts_with(&cars)) && copied.fetch_add(1, Ordering::SeqCst) + 1 == n {
            copied.store(0, Ordering::SeqCst);
            full.store(filled.fetch_add(1, Ordering::SeqCst) < times, Ordering::SeqCst);
        }
        if !cars.exists() {
            full.store(false, Ordering::SeqCst);
        }
        (full.load(Ordering::SeqCst) && !matches!(op, Op::SyncDir(_) | Op::Remove(_)))
            .then(|| std::io::Error::from(std::io::ErrorKind::StorageFull))
    });
}

/// A car left half switched by an older server, its records half done: stopped, the run's record as that server had it.
async fn half_switched() -> (Kit, u32, std::collections::BTreeMap<String, String>) {
    let (k, car, whole) = rebuilt().await;
    k.engine.set_car_version(car, "of an older server").unwrap();
    k.engine.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::CrashMidway)));
    k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
    worker_killed(&k.engine).await;
    let k = started_again(k);
    as_an_older_server(&k.db);
    let _ = std::fs::remove_dir_all(k._dir.path().join("data/db/trash"));
    (k, car, whole)
}

/// A half switched car made again, its copy filling the disk twice: the copy goes each time, the attempt is counted,
/// and the car is whole once there is room.
#[test]
fn a_half_switched_cars_copy_that_fills_the_disk_gives_its_room_back() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole) = half_switched().await;
        let data = k._dir.path().join("data");
        let w = watch(&data);
        filled_by_the_copy(&w, &data, 3, 2);
        k.engine.full_rebuild_retry_base_ms(1);
        k.engine.start().unwrap();
        for _ in 0..60_000 {
            if k.engine.full_worker_alive().unwrap() != Some(true) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "the copy stays on the full disk");
        let r = k.engine.full_rebuild_status().unwrap().unwrap();
        assert!(r.running() && r.switch_attempts == 1, "{r:#?}");
        let r = full_done_ticking(&k.engine).await;
        w.end();
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!(r.switch_attempts, 0);
        assert!(r.errors.len() >= 2, "{r:#?}");
        assert_eq!(history(&k.db, car), whole);
    });
}

/// The same run stopped with its copy filling the disk and the record saying it copies, or decodes: a cancel, a pause
/// and the next start all free the disk and go on; the car is whole before the run ends.
#[test]
fn a_half_switched_car_on_a_disk_its_copy_filled_goes_on_whatever_is_asked() {
    for at in [Phase::Copying, Phase::Decoding] {
        for asked in ["nothing", "cancelled", "paused"] {
            let rt = rt();
            rt.block_on(async {
                let (mut k, car, whole) = half_switched().await;
                k.engine.full_rebuild_crash_at(Some(Phase::Decoding));
                k.engine.start().unwrap();
                worker_killed(&k.engine).await;
                k = started_again(k);
                edit_record(&k.db, |r| {
                    assert_eq!(r["switch_remake"], serde_json::json!(true));
                    r["phase"] = serde_json::to_value(at).unwrap();
                });
                let _ = std::fs::remove_dir_all(k._dir.path().join("data/db/trash"));
                assert!(k.db.shadow_bytes(engine::full::SHADOW) > 0);
                let data = k._dir.path().join("data");
                let w = watch(&data);
                filled_by_the_copy(&w, &data, 0, 0);
                match asked {
                    "cancelled" => assert!(k.engine.cancel_full_rebuild().unwrap()),
                    "paused" => drop(k.engine.full_rebuild_when(When::Pause).unwrap()),
                    _ => {}
                }
                k.engine.full_rebuild_retry_base_ms(1);
                k.engine.start().unwrap();
                let r = full_done_ticking(&k.engine).await;
                w.end();
                let end = if asked == "cancelled" { FullStatus::Cancelled } else { FullStatus::Done };
                assert_eq!(r.status, end, "{at:?}, {asked}: {r:#?}");
                assert_eq!(history(&k.db, car), whole, "{at:?}, {asked}");
            });
        }
    }
}

/// A power cut in an older server's switch, its copy never synced, this server the first to start after it: the car's
/// old folder is in use again, and the car is made again from it, never read as switched.
fn an_older_servers_switch_cut_by_the_power(left: &str, asked: &str) {
    let what = format!("{left}, {asked}");
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole) = rebuilt().await;
        k.engine.set_car_version(car, "of an older server").unwrap();
        let before = history(&k.db, car);
        let data = k._dir.path().join("data");
        let d = data.join("db");
        let (real, old) = (d.join(format!("cars/{car}")), d.join(format!("trash/{car}-replaced")));
        let new = data.join(engine::full::SHADOW).join(format!("db/cars/{car}"));
        let w = watch(&data);
        let o = old.clone();
        killed_at(&w, 0, move |op| matches!(op, Op::Rename(_, to) if *to == o));
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        worker_killed(&k.engine).await;
        w.end();
        assert!(k.db.adopt_pending().unwrap(), "{what}");
        as_an_older_server(&k.db);
        if left == "switching its records" {
            edit_record(&k.db, |r| r["switch_step"] = serde_json::json!("records"));
        }
        // the note as that server writes it, its copy's files emptied by the power cut
        let v = vault::Vault::open(&data, &k._dir.path().join("keys")).unwrap();
        let b = v.read_file(&d.join("adopt"), "db/adopt").unwrap().unwrap();
        let mark = b",\"synced\":true";
        let i = b.windows(mark.len()).position(|x| x == mark).unwrap();
        v.write_file(&d.join("adopt"), "db/adopt", &[&b[..i], &b[i + mark.len()..]].concat()).unwrap();
        let mut dirs = vec![new.join("seg")];
        while let Some(dir) = dirs.pop() {
            for e in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
                if e.is_dir() { dirs.push(e) } else { std::fs::write(e, b"").unwrap() }
            }
        }
        if left != "noted" {
            std::fs::create_dir_all(d.join("trash")).unwrap();
            std::fs::rename(&real, &old).unwrap();
        }
        if !["noted", "between its renames"].contains(&left) {
            std::fs::rename(&new, &real).unwrap();
        }
        let k = started_again(k);
        assert!(!k.db.adopt_pending().unwrap(), "{what}");
        // (its records are the old ones still: whole as it was)
        assert_eq!(history(&k.db, car), before, "{what}");
        match asked {
            "cancelled" => assert!(k.engine.cancel_full_rebuild().unwrap()),
            "paused" => drop(k.engine.full_rebuild_when(When::Pause).unwrap()),
            _ => {}
        }
        k.engine.start().unwrap();
        // (with the records' step begun it can't be told that they are the old ones: made whole first)
        let touched = left == "switching its records";
        if asked == "paused" && !touched {
            k.engine.idle().await;
            assert!(k.engine.full_rebuild_status().unwrap().unwrap().running(), "{what}");
            assert_eq!(history(&k.db, car), before, "{what}");
            k.engine.full_rebuild_when(When::Now).unwrap();
        }
        let r = full_done(&k.engine).await;
        if asked == "cancelled" {
            assert_eq!(r.status, FullStatus::Cancelled, "{what}: {r:#?}");
            assert_eq!(history(&k.db, car), if touched { whole } else { before }, "{what}");
        } else {
            assert_eq!(r.status, FullStatus::Done, "{what}: {r:#?}");
            assert!(k.engine.full_rebuild_windows() > 0, "{what}: read as switched");
            assert_eq!(history(&k.db, car), whole, "{what}");
        }
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "{what}");
    });
}

macro_rules! cut_by_the_power {
    ($($name:ident = $left:literal;)*) => {
        $(#[test]
        fn $name() {
            for asked in ["nothing", "cancelled", "paused"] {
                an_older_servers_switch_cut_by_the_power($left, asked);
            }
        })*
    };
}

cut_by_the_power! {
    an_older_servers_switch_cut_by_the_power_at_its_note = "noted";
    an_older_servers_switch_cut_by_the_power_between_its_renames = "between its renames";
    an_older_servers_switch_cut_by_the_power_after_its_renames = "both renames done";
    an_older_servers_switch_cut_by_the_power_its_records_begun = "switching its records";
}

/// The run after one that left its car half switched (its records half done, or not begun) can't leave it so: a cancel
/// takes effect once the car is whole, also when a run cancelled before it began came between them.
#[test]
fn a_cancel_of_the_run_that_finishes_a_half_switched_car_leaves_it_whole() {
    for (test, between) in
        [(SwitchTest::PanicMidway(100), false), (SwitchTest::Panic(100), false), (SwitchTest::Panic(100), true)]
    {
        let rt = rt();
        rt.block_on(async {
            let (k, car, whole) = rebuilt().await;
            let e = k.engine.clone();
            e.set_car_version(car, "of an older server").unwrap();
            e.full_rebuild_retry_base_ms(1);
            e.full_rebuild_switch_test(Some((SwitchStep::Records, test)));
            e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            let r = full_done_ticking(&e).await;
            e.full_rebuild_switch_test(None);
            assert!(r.status == FullStatus::Failed && r.switch_unfinished, "{r:#?}");
            if between {
                let hold = Some(engine::full::Hold { kind: engine::full::HoldKind::Paused, until_ms: None });
                e.full_rebuild_for(vec![(car, Vec::new())], false, engine::full::Reason::Owner, None, hold).unwrap();
                assert!(e.cancel_full_rebuild().unwrap());
                assert_eq!(full_done(&e).await.status, FullStatus::Cancelled);
            }
            e.full_rebuild_hold_at(Some(Phase::Decoding));
            e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            for _ in 0..60_000 {
                if e.full_rebuild_status().unwrap().unwrap().phase == Phase::Decoding {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(e.cancel_full_rebuild().unwrap());
            e.full_rebuild_hold_at(None);
            let r = full_done_ticking(&e).await;
            assert_eq!(r.status, FullStatus::Cancelled, "{r:#?}");
            assert_eq!(history(&k.db, car), whole, "{test:?}, {between}");
            let keys = k.db.kv().keys("engine").unwrap();
            assert!(!keys.iter().any(|x| x.ends_with("/full_carry") || x.ends_with("/full_half")), "{keys:?}");
            // (and the next run of the car is one as any other: a cancel ends it)
            e.full_rebuild_hold_at(Some(Phase::Decoding));
            e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            assert!(!e.full_rebuild_status().unwrap().unwrap().switch_unfinished);
            e.cancel_full_rebuild().unwrap();
            e.full_rebuild_hold_at(None);
            assert_eq!(full_done_ticking(&e).await.status, FullStatus::Cancelled);
        });
    }
}

/// A car left half switched by a run that failed (its records half done): stopped there, with what it was whole.
async fn failed_half_switched() -> (Kit, u32, std::collections::BTreeMap<String, String>) {
    let (k, car, whole) = rebuilt().await;
    let e = k.engine.clone();
    e.full_rebuild_retry_base_ms(1);
    e.full_rebuild_switch_test(Some((SwitchStep::Records, SwitchTest::PanicMidway(100))));
    e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
    let r = full_done_ticking(&e).await;
    e.full_rebuild_switch_test(None);
    assert!(r.status == FullStatus::Failed && r.switch_unfinished, "{r:#?}");
    (k, car, whole)
}

/// A half switched car is still owed its rebuild when another run ends without making it: one cancelled before its
/// turn, or one of another car. It is out of date until it is whole, also after a restart, and planned by itself
/// once, even with this version's plan made already.
#[test]
fn a_half_switched_car_stays_owed_whatever_other_run_ends() {
    for (between, older) in [("cancelled", false), ("another car's", false), ("none", true), ("none", false)] {
        let what = format!("{between}, an older server's: {older}");
        let rt = rt();
        rt.block_on(async {
            let (k, car, whole) = failed_half_switched().await;
            let e = k.engine.clone();
            assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "{what}: the copy nothing goes on from stays");
            assert_eq!(e.version_stale(), vec![car], "{what}");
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
                    created_ms: T0_MS,
                    inputs: Default::default(),
                })
                .unwrap()
                .id;
            let owner = engine::full::Reason::Owner;
            match between {
                "cancelled" => {
                    e.full_rebuild_hold_at(Some(Phase::Decoding));
                    let asks = vec![(other, Vec::new()), (car, Vec::new())];
                    e.full_rebuild_for(asks, false, owner, None, None).unwrap();
                    for _ in 0..60_000 {
                        if e.full_rebuild_status().unwrap().unwrap().phase == Phase::Decoding {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    assert!(e.cancel_full_rebuild().unwrap());
                    e.full_rebuild_hold_at(None);
                    assert_eq!(full_done(&e).await.status, FullStatus::Cancelled);
                }
                "another car's" => {
                    e.full_rebuild(Some(other), owner, None).unwrap();
                    assert_eq!(full_done(&e).await.status, FullStatus::Done);
                }
                _ => {}
            }
            assert_eq!(e.version_stale(), vec![car], "{what}");
            // (this version's plan is made already: a plain restart plans nothing for that)
            k.db.kv()
                .put("engine", "full-auto", &serde_json::to_vec(&engine::full::derived_version()).unwrap())
                .unwrap();
            if older {
                // (only the run's record and the records' carry say it, as a server from before the note leaves it)
                k.db.kv().delete("engine", &format!("car/{car}/full_half")).unwrap();
            }
            drop(e);
            let k = started_again(k);
            k.engine.start().unwrap();
            k.engine.idle().await;
            let e = k.engine.clone();
            assert_eq!(e.version_stale(), vec![car], "{what}");
            assert_eq!(e.stale_causes(&[car]), [engine::versions::Cause::switch_unfinished()], "{what}");
            let (r, planned) = e.full_rebuild_auto_plan(600_000).unwrap().expect("not planned");
            assert_eq!((r.cars, planned), (vec![car], vec![car]), "{what}");
            assert!(e.full_rebuild_auto_plan(600_000).unwrap().is_none(), "{what}: planned twice");
            // cancelled, it is not planned by itself again, and still offered
            assert!(e.cancel_full_rebuild().unwrap());
            assert!(e.full_rebuild_auto_plan(600_000).unwrap().is_none(), "{what}: planned again");
            assert_eq!(e.version_stale(), vec![car], "{what}");
            e.full_rebuild(Some(car), owner, None).unwrap();
            assert_eq!(full_done(&e).await.status, FullStatus::Done, "{what}");
            assert_eq!(history(&k.db, car), whole, "{what}");
            assert!(e.version_stale().is_empty() && !e.full_half_switched(car).unwrap(), "{what}");
        });
    }
}

/// A run that failed for good making a half switched car again keeps no copy (nothing goes on from it), and one an
/// older server kept goes at the start.
#[test]
fn a_half_switched_cars_remake_that_fails_keeps_no_copy() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole) = half_switched().await;
        edit_record(&k.db, |r| r["fail_at"] = serde_json::to_value(Phase::Decoding).unwrap());
        k.engine.full_rebuild_retry_base_ms(1);
        k.engine.start().unwrap();
        let r = full_done_ticking(&k.engine).await;
        assert!(r.status == FullStatus::Failed && r.switch_unfinished, "{r:#?}");
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
        drop(k.db.shadow(engine::full::SHADOW, car).unwrap());
        assert!(k.db.shadow_bytes(engine::full::SHADOW) > 0);
        let k = started_again(k);
        k.engine.start().unwrap();
        k.engine.idle().await;
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "kept over the start");
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        assert_eq!(full_done(&k.engine).await.status, FullStatus::Done);
        assert_eq!(history(&k.db, car), whole);
    });
}

/// A disk that refuses both renames back and in until the run has failed for good: once it takes them, the car is in
/// use again with no run asked for and no restart, also while a run planned meanwhile waits.
#[test]
fn a_car_not_in_its_place_is_put_there_after_its_run_failed() {
    for planned in [false, true] {
        let rt = rt();
        rt.block_on(async {
            let (k, car, whole) = rebuilt().await;
            let e = k.engine.clone();
            e.full_rebuild_retry_base_ms(1);
            let data = k._dir.path().join("data");
            let real = data.join(format!("db/cars/{car}"));
            let w = watch(&data);
            w.stop_at(move |o| matches!(o, Op::Rename(_, to) if *to == real).then(|| std::io::Error::other("refused")));
            e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            let r = full_done_ticking(&e).await;
            assert!(r.status == FullStatus::Failed && r.switch_unfinished, "{r:#?}");
            e.full_rebuild_tick();
            assert!(k.db.adopt_pending().unwrap() && !k.db.car_folder_exists(car));
            if planned {
                let (r, _) = e.full_rebuild_auto_plan(600_000).unwrap().expect("not planned");
                assert!(r.running());
            }
            w.end();
            std::thread::sleep(std::time::Duration::from_millis(20));
            e.full_rebuild_tick();
            assert!(!k.db.adopt_pending().unwrap() && k.db.car_folder_exists(car));
            store_api(&e, car, T0_MS + 9 * 3_600_000, 20);
            if planned {
                e.full_rebuild_when(When::Now).unwrap();
            } else {
                assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "the failed run's copy stays");
                e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            }
            assert_eq!(full_done(&e).await.status, FullStatus::Done);
            let h = history(&k.db, car);
            assert!(h["points TeslaApi"].starts_with("50 "), "{}", h["points TeslaApi"]);
            assert_eq!((&h["points Smo"], &h["points Teslamate"]), (&whole["points Smo"], &whole["points Teslamate"]));
        });
    }
}

// ---- a copy whose writes are not waited for (`engine::FullSync::Late`)

fn late_syncs() -> Options {
    Options { workers: 2, full_sync: engine::FullSync::Late, ..Options::default() }
}

fn power_cut_in_a_late_run(what: &str) {
    power_cut_in_a_run(what, true);
}

cases! { power_cut_in_a_late_run:
    late_a_power_cut_in_the_seeds_copy = "in the seed's copy",
    late_a_power_cut_after_the_seeds_copy = "the seed copied, the phase not left",
    late_a_power_cut_as_the_decoding_starts = "decoding",
    late_a_power_cut_before_the_switchs_note = "the copy on the disk, not noted",
    late_a_power_cut_between_the_switchs_renames = "between the renames",
    late_a_power_cut_after_the_switch = "switched, the old folder going",
    late_a_power_cut_half_way_through_the_switchs_records = "half way through the records",
    late_a_kill_half_way_through_removing_the_shadow = "half way through removing the shadow",
}

/// What the record says of the copy under way: on the disk, worked on without waiting for the disk, and whether
/// the car's writes are waited for now.
fn seed_says(k: &Kit) -> (bool, bool, bool) {
    let rec: serde_json::Value =
        serde_json::from_slice(&k.db.kv().get("engine", "full-rebuild").unwrap().unwrap()).unwrap();
    let s = &rec["seed"];
    (s["on_disk"] == true, s["unsynced"] == true, rec["sync_each"] == true)
}

/// A run killed at `at`, its copy not on the disk (by this server's own crash, nothing settled): the kit, its car and
/// the history a whole run gives.
async fn killed_late(at: Phase) -> (Kit, u32, std::collections::BTreeMap<String, String>, Arc<Watch>) {
    let (k, car, whole) = rebuilt_with(late_syncs()).await;
    k.engine.set_car_version(car, "of an older server").unwrap();
    let w = watch(&k._dir.path().join("data"));
    k.engine.full_rebuild_crash_at(Some(at));
    k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
    worker_killed(&k.engine).await;
    (k, car, whole, w)
}

/// The power goes with the logs decoded and nothing of them on the disk: the car is made again from its copy, its
/// writes waited for this time, so a second cut as late in the run goes on from what was done.
#[test]
fn late_a_power_cut_before_the_copy_is_on_the_disk_makes_the_car_again_waiting_for_the_disk() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole, w) = killed_late(Phase::Days).await;
        assert_eq!(seed_says(&k), (false, true, false));
        assert!(w.power_cut() > 0, "everything was waited for");
        let k = started_with(k, late_syncs());
        let w = watch(&k._dir.path().join("data"));
        k.engine.full_rebuild_crash_at(Some(Phase::Days));
        k.engine.start().unwrap();
        worker_killed(&k.engine).await;
        assert!(k.engine.full_rebuild_windows() > 0, "the car was not decoded again");
        assert_eq!(seed_says(&k), (true, false, true));
        w.power_cut();
        let k = started_with(k, late_syncs());
        k.engine.start().unwrap();
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!(k.engine.full_rebuild_windows(), 0, "decoded a third time");
        assert_eq!(history(&k.db, car), whole);
        // (of that car alone)
        assert!(!seed_says(&k).2);
    });
}

/// The server killed, the machine not: nothing tells that from a disk that went and came back, so the car is made
/// again from its copy, and what is switched to is on the disk before its switch begins.
#[test]
fn late_a_kill_alone_makes_the_car_again_and_the_switch_begins_with_everything_on_the_disk() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole, w) = killed_late(Phase::Days).await;
        let k = started_with(k, late_syncs());
        k.engine.full_rebuild_crash_at(Some(Phase::Switching));
        k.engine.start().unwrap();
        worker_killed(&k.engine).await;
        assert!(k.engine.full_rebuild_windows() > 0, "gone on from a copy not on the disk");
        assert_eq!(seed_says(&k), (true, false, true));
        w.power_cut();
        let k = started_with(k, late_syncs());
        k.engine.start().unwrap();
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!(k.engine.full_rebuild_windows(), 0);
        assert_eq!(history(&k.db, car), whole);
    });
}

/// A run never stopped has all of its copy on the disk as its switch begins.
#[test]
fn late_everything_is_on_the_disk_before_the_switch() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole, w) = killed_late(Phase::Switching).await;
        assert_eq!(seed_says(&k), (true, false, false));
        let shadow = k._dir.path().join("data").join(engine::full::SHADOW);
        let (content, entry) = Watch::at_risk(&w.ops());
        // (a record removed since is at no risk)
        let lost: Vec<_> = content.iter().chain(&entry).filter(|p| p.starts_with(&shadow) && p.exists()).collect();
        assert!(lost.is_empty(), "{lost:#?}");
        w.power_cut();
        let k = started_with(k, late_syncs());
        k.engine.start().unwrap();
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert_eq!(k.engine.full_rebuild_windows(), 0);
        assert_eq!(history(&k.db, car), whole);
    });
}

/// A stop of the server, and a pause, put the copy on the disk: the machine may then be off, and the run goes on from
/// where it was, its writes not waited for again.
#[test]
fn late_a_stop_or_a_pause_puts_the_copy_on_the_disk() {
    let rt = rt();
    rt.block_on(async {
        for pause in [false, true] {
            let (k, car, whole) = rebuilt_with(late_syncs()).await;
            k.engine.set_car_version(car, "of an older server").unwrap();
            let w = watch(&k._dir.path().join("data"));
            k.engine.full_rebuild_hold_at(Some(Phase::Days));
            k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            while k.engine.full_rebuild_status().unwrap().unwrap().phase != Phase::Days {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!(seed_says(&k), (false, true, false));
            if pause {
                k.engine.full_rebuild_when(When::Pause).unwrap();
                k.engine.full_rebuild_hold_at(None);
            } else {
                k.engine.stopping();
            }
            while k.engine.full_rebuild_worker() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            k.engine.stopping();
            let e = k.engine.clone();
            tokio::task::spawn_blocking(move || e.stop_writers(std::time::Duration::from_secs(20))).await.unwrap();
            assert_eq!(seed_says(&k), (true, false, false), "pause: {pause}");
            w.power_cut();
            let k = started_with(k, late_syncs());
            k.engine.start().unwrap();
            if pause {
                k.engine.full_rebuild_when(When::Now).unwrap();
            }
            let r = full_done(&k.engine).await;
            assert_eq!(r.status, FullStatus::Done, "{r:#?}");
            assert_eq!(k.engine.full_rebuild_windows(), 0, "pause {pause}: decoded again");
            assert_eq!(history(&k.db, car), whole);
        }
    });
}

/// A disk that fails as the copy is put on it: the run fails and says so, the car keeps its history, and the copy,
/// which a second sync would call whole, is not gone on from.
#[test]
fn late_a_copy_that_cannot_be_put_on_the_disk_is_not_switched_to() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, _) = rebuilt_with(late_syncs()).await;
        k.engine.set_car_version(car, "of an older server").unwrap();
        let before = history(&k.db, car);
        let w = watch(&k._dir.path().join("data"));
        w.stop_at(|o| {
            matches!(o, Op::Sync(p) | Op::SyncAll(p) if p.to_string_lossy().contains(".full-rebuild"))
                .then(|| std::io::Error::other("the disk failed"))
        });
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&k.engine).await;
        w.end();
        assert_eq!(r.status, FullStatus::Failed, "{r:#?}");
        assert!(r.error.unwrap().contains("the disk failed"));
        assert_eq!(history(&k.db, car), before);
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
        // (the disk mended: made from a new copy)
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        assert_eq!(full_done(&k.engine).await.status, FullStatus::Done);
    });
}

/// A server from before copies were written so finds one not on the disk, its record read without the new fields: it
/// takes the copy for one not to be trusted and makes it again (here: this server given that record).
#[test]
fn late_an_older_server_makes_a_copy_not_on_the_disk_again() {
    let rt = rt();
    rt.block_on(async {
        let (k, car, whole, w) = killed_late(Phase::Days).await;
        w.end();
        let k = started_again(k);
        edit_record(&k.db, |r| {
            r["seed"].as_object_mut().unwrap().remove("unsynced");
            r.as_object_mut().unwrap().remove("sync_each");
        });
        k.engine.start().unwrap();
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, FullStatus::Done, "{r:#?}");
        assert!(k.engine.full_rebuild_windows() > 0, "gone on from a copy not on the disk");
        assert_eq!(history(&k.db, car), whole);
    });
}

/// The rebuild job `id` once it is over.
async fn job_over(e: &Engine, id: u64) -> engine::Job {
    for _ in 0..6_000 {
        let j = e.job(id).unwrap();
        if j.status != engine::JobStatus::Running {
            return j;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the rebuild job never ended: {:#?}", e.job(id));
}

/// Waits (a minute at most) until no rebuild of the car is left to do.
async fn nothing_owed(e: &Engine, car: u32) {
    for _ in 0..6_000 {
        if !e.rebuild_pending(car) && e.queued() == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the car's rebuild was never made: {:?}", e.stats().last_error);
}

/// A rebuild that stops on an error once it cleared part of its time (here a panic): the job ends as failed, never
/// said to run for good (which kept every later rebuild of the car waiting), and the time it cleared is made again a
/// little later by itself, not at the next restart.
#[test]
fn a_rebuild_that_fails_part_way_is_finished_a_little_later_and_the_next_one_runs() {
    let rt = rt();
    rt.block_on(async {
        let k = kit_with(Options { workers: 2, clear_part_ms: 10 * 60_000, ..Options::default() });
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let before = tokio::task::block_in_place(|| drives_and_rows(&e, car));
        let parts = Arc::new(AtomicU64::new(0));
        let p2 = parts.clone();
        e.clear_part_hook_for_tests(Some(Arc::new(move |_| {
            if p2.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("a made-up failure part way through the clearing");
            }
        })));
        let job = e.rebuild(engine::Scope::car(car)).unwrap();
        let job = job_over(&e, job.id).await;
        assert_eq!(job.status, engine::JobStatus::Failed, "{job:#?}");
        assert!(e.rebuild_pending(car), "the time it cleared is said to be whole");
        nothing_owed(&e, car).await;
        e.clear_part_hook_for_tests(None);
        assert_eq!(tokio::task::block_in_place(|| drives_and_rows(&e, car)), before);
        let next = e.rebuild(engine::Scope::car(car)).unwrap();
        assert_ne!(next.id, job.id);
        assert_eq!(job_over(&e, next.id).await.status, engine::JobStatus::Done);
    });
}

/// A narrow rebuild (a GPS layout's) that fails: its note, which says that the car's history is being made again, has
/// it tried again a little later, not only at the next restart.
#[test]
fn a_positions_rebuild_that_fails_is_tried_again_a_little_later() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let times = Arc::new(AtomicU64::new(0));
        let t2 = times.clone();
        e.job_clear_hook_set(Some(Arc::new(move || {
            if t2.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("a made-up failure at the end of the rebuild");
            }
        })));
        e.note_positions_redo_for_tests(car).unwrap();
        let cause = engine::versions::Cause::gps_layout();
        let what = engine::jobs::What::POSITIONS;
        let job = e.rebuild_because(engine::Scope::car(car), what, cause, false).unwrap();
        assert_eq!(job_over(&e, job.id).await.status, engine::JobStatus::Failed);
        assert!(e.positions_redo_noted(car).unwrap());
        nothing_owed(&e, car).await;
        e.job_clear_hook_set(None);
        assert!(times.load(Ordering::SeqCst) >= 2, "not tried again");
    });
}

/// A log the decoder panics on, read ahead on another thread or in place: the rebuild says which it is and works on
/// all the others (it waited for that log's reading for ever). The log is worked on by a later look.
#[test]
fn a_log_the_decoder_panics_on_never_stops_a_rebuild() {
    let rt = rt();
    rt.block_on(async {
        for read_ahead in [2, 0] {
            let k = kit_with(Options { workers: 2, read_ahead, ..Options::default() });
            send_all(&k).await;
            k.engine.idle().await;
            let car = the_car(&k);
            let e = k.engine.clone();
            let name = minute(7, Minute::Parked).0;
            e.decode_panic_on_for_tests(Some(name.clone()));
            let job = e.rebuild(engine::Scope::car(car)).unwrap();
            let job = job_over(&e, job.id).await;
            assert_eq!((job.status, job.done, job.failed), (engine::JobStatus::Failed, N, 1), "{job:#?}");
            let why = job.error.clone().unwrap_or_default();
            assert!(why.contains(&name) && why.contains("panicked"), "{why}");
            assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize - 1);
            e.decode_panic_on_for_tests(None);
            e.reconcile(Some(car));
            e.idle().await;
            assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        }
    });
}

/// The owner asks for a rebuild again while it runs (the page gave up waiting, say): the one under way answers when it
/// covers the time asked for; an ask for another reason is a job after it.
#[test]
fn a_rebuild_asked_for_again_by_the_owner_while_it_runs_is_the_same_one() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.rebuild_log_pause_for_tests(200);
        let one = e.rebuild(engine::Scope::car(car)).unwrap();
        for _ in 0..6_000 {
            if !e.job(one.id).unwrap().waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let hour = engine::Scope { car: Some(car), from_ms: Some(T0_MS), to_ms: Some(T0_MS + 3_600_000) };
        assert_eq!(e.rebuild(hour).unwrap().id, one.id);
        assert_eq!(e.rebuild(engine::Scope::car(car)).unwrap().id, one.id);
        let cause = engine::versions::Cause::preferred_key();
        let other = e.rebuild_because(engine::Scope::car(car), engine::jobs::What::WHOLE, cause, false).unwrap();
        assert_ne!(other.id, one.id, "a change stored since it began is not in what it made");
        e.rebuild_log_pause_for_tests(0);
        assert_eq!(job_over(&e, one.id).await.status, engine::JobStatus::Done);
        assert_eq!(job_over(&e, other.id).await.status, engine::JobStatus::Done);
        assert_eq!(e.jobs().len(), 2);
    });
}

/// The owner asks for a rebuild while one asked for by something else runs (the history gone from the pages, say): the
/// one under way makes it all, so it answers, and the car is never cleared a second time.
#[test]
fn a_rebuild_the_owner_asks_for_while_one_for_a_change_runs_is_that_one() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.rebuild_log_pause_for_tests(200);
        let cause = engine::versions::Cause::preferred_key();
        let one = e.rebuild_because(engine::Scope::car(car), engine::jobs::What::WHOLE, cause, false).unwrap();
        started(&e, one.id).await;
        assert_eq!(e.rebuild(engine::Scope::car(car)).unwrap().id, one.id);
        e.rebuild_log_pause_for_tests(0);
        assert_eq!(job_over(&e, one.id).await.status, engine::JobStatus::Done);
        assert_eq!(e.jobs().len(), 1);
        nothing_owed(&e, car).await;
    });
}

/// Waits (a minute at most) until the job no longer waits to start.
async fn started(e: &Engine, id: u64) {
    for _ in 0..6_000 {
        if !e.job(id).unwrap().waiting {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the rebuild job never started: {:#?}", e.job(id));
}

/// A look at the car carrying on a rebuild a restart cut off, its clearing done, held after the first window it built
/// until `go`; each window built after that takes 50 ms more.
async fn held_look(
    k: &Kit,
    car: u32,
) -> (tokio::task::JoinHandle<engine::Result<()>>, Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::AtomicBool;
    cut_off_rebuild(k, car);
    let (built, go) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
    let (b2, g2) = (built.clone(), go.clone());
    k.engine.noted_piece_hook_for_tests(Some(Arc::new(move |_| {
        if b2.fetch_add(1, Ordering::SeqCst) == 0 {
            for _ in 0..60_000 {
                if g2.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            panic!("the look was never let go on");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    })));
    let e = k.engine.clone();
    let look = tokio::task::spawn_blocking(move || e.reconcile_car_for_tests(car));
    for _ in 0..6_000 {
        if built.load(Ordering::SeqCst) > 0 {
            return (look, go);
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the look built no window");
}

/// The owner presses Rebuild while the start's look carries on a rebuild a restart cut off: the job goes on where that
/// is, the car never cleared again, and the history is whole at its end.
#[test]
fn a_rebuild_the_owner_asks_for_while_a_start_carries_one_on_goes_on_with_it() {
    let rt = rt();
    rt.block_on(async {
        let k = kit_with(Options { workers: 2, window_batch: 1, ..Options::default() });
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let before = drives_and_rows(&e, car)["drives"].clone();
        let (look, go) = held_look(&k, car).await;
        let parts = Arc::new(AtomicU64::new(0));
        let p2 = parts.clone();
        e.clear_part_hook_for_tests(Some(Arc::new(move |_| {
            p2.fetch_add(1, Ordering::SeqCst);
        })));
        let job = e.rebuild(engine::Scope::car(car)).unwrap();
        started(&e, job.id).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        go.store(true, Ordering::SeqCst);
        look.await.unwrap().unwrap();
        assert_eq!(job_over(&e, job.id).await.status, engine::JobStatus::Done);
        nothing_owed(&e, car).await;
        e.noted_piece_hook_for_tests(None);
        e.clear_part_hook_for_tests(None);
        assert_eq!(parts.load(Ordering::SeqCst), 0, "the car was cleared again over what was made since");
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        assert_eq!(drives_and_rows(&e, car)["drives"], before);
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// A rebuild for a change (a preferred key) while a look carries an older one on: it clears the car and makes all of
/// it again, and the look, done first, leaves the newer one's mark to its job: a restart then still carries it on, and
/// the ids noted at its clearing are given back only once its rows are made.
#[test]
fn a_look_that_carried_an_older_rebuild_on_leaves_the_mark_of_a_newer_one() {
    let rt = rt();
    rt.block_on(async {
        let k = kit_with(Options { workers: 2, window_batch: 1, ..Options::default() });
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let before = drives_and_rows(&e, car)["drives"].clone();
        let mark = || -> Option<serde_json::Value> {
            let bytes = k.db.kv().get("engine", &format!("car/{car}/rebuild")).unwrap()?;
            Some(serde_json::from_slice(&bytes).unwrap())
        };
        let (look, go) = held_look(&k, car).await;
        e.rebuild_log_pause_for_tests(1_000);
        let cause = engine::versions::Cause::preferred_key();
        let job = e.rebuild_because(engine::Scope::car(car), engine::jobs::What::WHOLE, cause, false).unwrap();
        for _ in 0..6_000 {
            if mark().is_some_and(|m| m["started_ms"] != 1 && m["cleared"] == true) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        go.store(true, Ordering::SeqCst);
        look.await.unwrap().unwrap();
        let left = mark();
        assert_eq!(e.job(job.id).unwrap().status, engine::JobStatus::Running, "over first: the test proves nothing");
        assert!(left.is_some_and(|m| m["started_ms"] != 1), "the look took the running rebuild's mark away");
        e.rebuild_log_pause_for_tests(0);
        e.noted_piece_hook_for_tests(None);
        assert_eq!(job_over(&e, job.id).await.status, engine::JobStatus::Done);
        nothing_owed(&e, car).await;
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        assert_eq!(drives_and_rows(&e, car)["drives"], before);
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    });
}

/// The car's stored rebuild mark (`None`: none).
fn mark_of(k: &Kit, car: u32) -> Option<serde_json::Value> {
    let bytes = k.db.kv().get("engine", &format!("car/{car}/rebuild")).unwrap()?;
    Some(serde_json::from_slice(&bytes).unwrap())
}

/// The first ten minutes of the car's logs, made again for a change (rows dated again, say).
fn ten_minutes_again(e: &Engine, car: u32) -> engine::Job {
    let part = engine::Scope { car: Some(car), from_ms: Some(T0_MS), to_ms: Some(T0_MS + 600_000) };
    let cause = engine::versions::Cause::import_rezoned();
    e.rebuild_because(part, engine::jobs::What::WHOLE, cause, false).unwrap()
}

/// A rebuild of ten minutes comes while the mark of a whole one a restart cut off before its clearing was done is
/// still there: the whole is cleared and made again with it, never forgotten with only the ten minutes made.
#[test]
fn a_rebuild_of_a_period_never_drops_a_whole_one_whose_clearing_was_cut_off() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let before = drives_and_rows(&e, car)["drives"].clone();
        cut_off_rebuild(&k, car);
        let job = job_over(&e, ten_minutes_again(&e, car).id).await;
        assert_eq!((job.status, job.done), (engine::JobStatus::Done, N), "{job:#?}");
        nothing_owed(&e, car).await;
        assert_eq!(drives_and_rows(&e, car)["drives"], before);
    });
}

/// The same where the whole one's clearing was done: only the ten minutes are cleared, what was made since stays, and
/// the mark is of the whole until all of it is done, so a restart still carries it on.
#[test]
fn a_rebuild_of_a_period_keeps_the_mark_of_a_whole_one_and_clears_its_period_alone() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send_all(&k).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let before = drives_and_rows(&e, car)["drives"].clone();
        let mark = serde_json::json!({ "from_ms": 0, "to_ms": u64::MAX, "started_ms": 1, "cleared": true });
        k.db.kv().put("engine", &format!("car/{car}/rebuild"), &serde_json::to_vec(&mark).unwrap()).unwrap();
        e.rebuild_log_pause_for_tests(300);
        let id = ten_minutes_again(&e, car).id;
        let mut seen = None;
        while e.job(id).unwrap().status == engine::JobStatus::Running && seen.is_none() {
            seen = mark_of(&k, car).filter(|m| m["started_ms"] != 1 && m["cleared"] == true);
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let seen = seen.expect("the job's mark was never seen");
        assert_eq!((seen["from_ms"].as_u64(), seen["to_ms"].as_u64()), (Some(0), Some(u64::MAX)), "{seen}");
        e.rebuild_log_pause_for_tests(0);
        let job = job_over(&e, id).await;
        assert_eq!(job.status, engine::JobStatus::Done, "{job:#?}");
        assert!(job.done > 0 && job.done < N, "more than its period was cleared: {job:#?}");
        nothing_owed(&e, car).await;
        assert_eq!(tokio::task::block_in_place(|| decoded(&e, car)), N as usize);
        assert_eq!(drives_and_rows(&e, car)["drives"], before);
    });
}
