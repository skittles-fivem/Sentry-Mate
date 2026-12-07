#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The list of cars and the attention list never decode a log nor write anything: a car's build there is the one
//! kept (its newest days' build readings as kept, whatever logs they were read from), never brought up to date as the
//! car's own pages do it. A made-up car (no VIN; its model and model year typed, no real car's values) sends wheel code
//! 0 (an 18-inch wheel) on its days, and one tyre of its Now is low: the lists judge it against the door placard's
//! pressure for that wheel, read from the readings kept, while the disk is slow and those readings no longer match the
//! day's logs. A backlog of logs arriving does just that to every car (each log changes its day's logs), and a list
//! that brought each car's build up to date decoded each car's newest log and waited on the key/value store's writes.

use dbc::{Mux, Profile, Signal};
use engine::query::{self, Paging};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const KEY: &str = "cafe5eed0042";
/// 2026-01-01T00:00:00Z (record day 20454).
const T0_MS: u64 = 1_767_225_600_000;
const DAY_MS: u64 = 86_400_000;
/// The key/value namespace the build readings are kept in.
const VEHICLE_NS: &str = "vehicle";
/// What a list keeps in memory of a log's build readings when it decodes one.
const BUILD_LOG_MEMO: &str = "vehicle-build-log";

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

/// A parked minute at noon UTC of record day `d` (from T0), its gateway sending wheel code 0 (18 in): log and sidecar.
fn log_of(d: u64) -> (String, Vec<u8>, Vec<u8>) {
    let start = T0_MS + d * DAY_MS + 12 * 3_600_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    log += &frame(start + 8, &[("GTW_drivetrainType", 1.0), ("GTW_rightHandDrive", 0.0)]);
    log += &frame(
        start + 9,
        &[("GTW_chassisType", 3.0), ("GTW_performancePackage", 0.0), ("GTW_packEnergy", 4.0), ("GTW_wheelType", 0.0)],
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

/// Every record of the build readings' namespace, as stored.
fn vehicle_records(db: &db::Db) -> BTreeMap<String, Vec<u8>> {
    let kv = db.kv();
    kv.keys(VEHICLE_NS).unwrap().into_iter().map(|k| (k.clone(), kv.get(VEHICLE_NS, &k).unwrap().unwrap())).collect()
}

/// The stamp a day's kept build readings carry (what logs they were read from).
fn stamp_of(db: &db::Db, car: u32, d: u32) -> Option<String> {
    let b = db.kv().get(VEHICLE_NS, &format!("car/{car}/day/{d}")).unwrap()?;
    let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
    v["stamp"].as_str().map(str::to_string)
}

/// The list's item of the car and the attention list's items, each with the time it took.
fn lists(e: &Engine, car: u32) -> ((query::fleet::CarItem, Duration), (Vec<query::fleet::Attention>, Duration)) {
    let t = Instant::now();
    let mut list = query::fleet::cars(e, &[car], &Default::default(), &Paging::default()).unwrap();
    let list_took = t.elapsed();
    let t = Instant::now();
    let attention = query::fleet::attention(e, &[car], &Paging::default()).unwrap().items;
    ((list.items.remove(0), list_took), (attention, t.elapsed()))
}

#[test]
fn the_lists_read_the_kept_build_and_never_decode_or_write_on_a_slow_disk() {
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
        for d in 0..3u64 {
            let (name, log, side) = log_of(d);
            upload(&store, &judge, &name, &log).await;
            upload(&store, &judge, &format!("{name}.json"), &side).await;
        }
        engine.idle().await;
        assert_eq!(engine.stats().failures, 0, "{:?}", engine.stats().last_error);
        let car = db.car_for_key(KEY).unwrap().expect("a car for the key");
        let days: Vec<u32> = (0..3).map(|d| 20_454 + d).collect();

        // an admin types the model and model year (the car's own page brings its build up to date: each day's
        // readings decoded and kept); the door placard's for a Model 3 of 2022 on 18-inch wheels is 290 kPa
        let version = tokio::task::block_in_place(|| query::fleet::car(&engine, car)).unwrap().version;
        let body = serde_json::json!({ "version": version, "config": { "model": "Model 3", "model_year": 2022 } });
        let patched =
            tokio::task::block_in_place(|| query::fleet::patch_car(&engine, car, body.as_object().unwrap()).unwrap());
        let query::fleet::Patched::Done(detail) = patched else { panic!("a stale version") };
        assert_eq!(detail.vehicle.wheel_in.value, Some(18), "{:?}", detail.vehicle.wheel_in);
        assert!(days.iter().all(|&d| stamp_of(&db, car, d).is_some()), "the days' readings were not kept");

        // a tyre of the Now (the rear left) at 200 kPa, more than 10 % under 290
        let mut n = db.entry(car).unwrap().unwrap().summary.now.expect("the car's Now");
        n.sample.tpms_bar = [Some(2.9), Some(2.9), Some(2.0), Some(2.9)];
        db.set_now(n.clone()).unwrap();

        // the kept readings no longer match their days' logs (as when more logs came), nothing of the logs is kept
        // in memory (as after a start), and the disk is slow: a list that brought the build up to date would decode
        // each day's logs again and wait 10 s on each write
        for &d in &days {
            let key = format!("car/{car}/day/{d}");
            let kept = db.kv().get(VEHICLE_NS, &key).unwrap().expect("the day's readings");
            let mut v: serde_json::Value = serde_json::from_slice(&kept).unwrap();
            v["stamp"] = serde_json::json!("made-up-stale");
            db.kv().put(VEHICLE_NS, &key, &serde_json::to_vec(&v).unwrap()).unwrap();
        }
        engine.forget_stamped_for_tests();
        let before = vehicle_records(&db);
        db.pause_writes(Duration::from_secs(10));
        let ((item, list_took), (attention, attention_took)) = tokio::task::block_in_place(|| lists(&engine, car));
        db.pause_writes(Duration::ZERO);

        // the low tyre, judged against the placard's for the build kept
        assert!(item.attention.contains(&"tyre_low"), "{:?}", item.attention);
        let low = attention.iter().find(|a| a.code == "tyre_low").expect("the low tyre in the attention list");
        let d = &low.detail;
        assert_eq!((d["pressure_kpa"].as_f64(), d["recommended_kpa"].as_f64()), (Some(200.0), Some(290.0)), "{d}");
        assert_eq!((d["source"].as_str(), d["tyre"].clone()), (Some("placard"), serde_json::Value::Null), "{d}");
        // nothing decoded, nothing written, so no wait on the slow disk (a write would take 10 s; the bound is loose
        // for a busy machine)
        assert_eq!(engine.stamped_kept_for_tests(car, BUILD_LOG_MEMO), 0, "a list decoded a log");
        assert_eq!(vehicle_records(&db), before, "a list wrote a build record");
        assert!(list_took < Duration::from_secs(5), "the list of cars took {list_took:?}");
        assert!(attention_took < Duration::from_secs(5), "the attention list took {attention_took:?}");

        // no tyre read: no low tyre (and no build read for it)
        let mut unread = n.clone();
        unread.sample.tpms_bar = [None; 4];
        db.set_now(unread).unwrap();
        let ((item, _), (attention, _)) = tokio::task::block_in_place(|| lists(&engine, car));
        assert!(!item.attention.contains(&"tyre_low"), "{:?}", item.attention);
        assert!(attention.iter().all(|a| a.code != "tyre_low"));

        // no readings kept: no wheel size, no placard, no low tyre; and nothing made for the lists
        db.set_now(n).unwrap();
        for &d in &days {
            db.kv().delete(VEHICLE_NS, &format!("car/{car}/day/{d}")).unwrap();
        }
        let before = vehicle_records(&db);
        let ((item, _), (attention, _)) = tokio::task::block_in_place(|| lists(&engine, car));
        assert!(!item.attention.contains(&"tyre_low"), "{:?}", item.attention);
        assert!(attention.iter().all(|a| a.code != "tyre_low"));
        assert_eq!(vehicle_records(&db), before, "a list wrote a build record");
        assert_eq!(engine.stamped_kept_for_tests(car, BUILD_LOG_MEMO), 0, "a list decoded a log");

        // the car's own page brings the build up to date (the logs decoded, their readings kept again), so the
        // lists' low tyre comes back
        let detail = tokio::task::block_in_place(|| query::fleet::car(&engine, car)).unwrap();
        assert_eq!(detail.vehicle.wheel_in.value, Some(18));
        assert!(engine.stamped_kept_for_tests(car, BUILD_LOG_MEMO) > 0, "the car's page decoded nothing");
        assert!(days.iter().all(|&d| stamp_of(&db, car, d).is_some_and(|s| s != "made-up-stale")));
        let ((item, _), _) = tokio::task::block_in_place(|| lists(&engine, car));
        assert!(item.attention.contains(&"tyre_low"), "{:?}", item.attention);
    });
}
