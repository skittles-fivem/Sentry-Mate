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
