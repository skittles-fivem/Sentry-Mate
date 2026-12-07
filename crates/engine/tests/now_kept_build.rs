#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The car's Now sent on the live stream (and `/now`) reads the car's build as kept: no send decodes a log or writes the
//! build's day readings (the live stream's own counters, `LiveStats::send`), also when the day's logs changed since the build was last read. The car's lane brings the
//! build up to date after a run that changed a day, so a new car's tyre placard shows after its first lane run, and
//! the stream and `/now` agree on it. A made-up car (no VIN; its model and model year typed, no real car's values)
//! sends wheel code 0 (an 18-inch wheel), no tyre pressure and no recommended pressure of its own.

use dbc::{Mux, Profile, Signal};
use engine::query;
use engine::{Engine, Event, Options};
use ingest::{Judge, Store};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const KEY: &str = "cafe5eed0077";
/// 2026-01-01T00:00:00Z (record day 20454).
const T0_MS: u64 = 1_767_225_600_000;
const DAY_MS: u64 = 86_400_000;
/// The key/value namespace the build readings are kept in.
const VEHICLE_NS: &str = "vehicle";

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

/// A parked minute at `hour` UTC of record day `d` (from T0), its gateway sending wheel code 0 (18 in): log and
/// sidecar.
fn log_of(d: u64, hour: u64) -> (String, Vec<u8>, Vec<u8>) {
    let start = T0_MS + d * DAY_MS + hour * 3_600_000;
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
    let name = format!("{KEY}_202601{:02}T{hour:02}0000Z_{}.log.xz", d + 1, d * 24 + hour + 1);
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

async fn upload_log(store: &Store, judge: &Judge, d: u64, hour: u64) {
    let (name, log, side) = log_of(d, hour);
    upload(store, judge, &name, &log).await;
    upload(store, judge, &format!("{name}.json"), &side).await;
}

/// The stamp a day's kept build readings carry (what logs they were read from).
fn stamp_of(db: &db::Db, car: u32, d: u32) -> Option<String> {
    let b = db.kv().get(VEHICLE_NS, &format!("car/{car}/day/{d}")).unwrap()?;
    let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
    v["stamp"].as_str().map(str::to_string)
}

/// The newest Now of `car` the stream carried so far (`None`: none).
fn newest_sent(rx: &mut tokio::sync::broadcast::Receiver<Event>, car: u32) -> Option<Arc<query::now::NowView>> {
    let mut newest = None;
    loop {
        match rx.try_recv() {
            Ok(Event::Now { car: c, now, .. }) if c == car => newest = Some(now),
            Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => return newest,
        }
    }
}

/// The front placard pressure a Now shows, and where it is from.
fn placard(n: &query::now::NowView) -> (Option<f64>, Option<&'static str>) {
    (n.tyre_recommended_kpa.as_ref().map(|r| r.value), n.tyre_recommended_source)
}

#[test]
fn a_send_never_decodes_or_writes_the_build_and_the_lane_brings_a_new_car_s_placard() {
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
        // (someone listens: the fast path sends each log's Now)
        let mut rx = engine.subscribe();
        engine.start().unwrap();

        // a new car's first log: its lane brings the build up to date (no page has read it)
        upload_log(&store, &judge, 0, 12).await;
        engine.idle().await;
        assert_eq!(engine.stats().failures, 0, "{:?}", engine.stats().last_error);
        let car = db.car_for_key(KEY).unwrap().expect("a car for the key");
        let day0 = 20_454;
        let first = stamp_of(&db, car, day0).expect("the lane kept the day's build readings");

        // an admin types the model and model year; the door placard's for a Model 3 of 2022 on 18-inch wheels is
        // 290 kPa: the Now (`/now`, reading the build as kept) has it at once
        let version = tokio::task::block_in_place(|| query::fleet::car(&engine, car)).unwrap().version;
        assert_eq!(stamp_of(&db, car, day0).as_deref(), Some(first.as_str()), "the car's page read a build not kept");
        let body = serde_json::json!({ "version": version, "config": { "model": "Model 3", "model_year": 2022 } });
        let patched =
            tokio::task::block_in_place(|| query::fleet::patch_car(&engine, car, body.as_object().unwrap()).unwrap());
        let query::fleet::Patched::Done(_) = patched else { panic!("a stale version") };
        let shown = tokio::task::block_in_place(|| query::now::shown_view_live(&engine, car)).unwrap();
        assert_eq!(placard(&shown), (Some(290.0), Some("placard")), "{:?}", shown.tyre_recommended_kpa);
        assert!(shown.tyres_kpa.iter().all(Option::is_none), "the car sends no tyre pressure");

        // the day's kept readings no longer match its logs, nothing of the logs kept in memory (as after a start),
        // and a new log arrives: its send reads the build as kept, never decoding or writing it
        let key = format!("car/{car}/day/{day0}");
        let kept = db.kv().get(VEHICLE_NS, &key).unwrap().expect("the day's readings");
        let mut stale: serde_json::Value = serde_json::from_slice(&kept).unwrap();
        stale["stamp"] = serde_json::json!("made-up-stale");
        db.kv().put(VEHICLE_NS, &key, &serde_json::to_vec(&stale).unwrap()).unwrap();
        engine.forget_stamped_for_tests();
        let sent_before = engine.live_stats().send.view.n;
        upload_log(&store, &judge, 0, 13).await;
        engine.idle().await;
        assert_eq!(engine.stats().failures, 0, "{:?}", engine.stats().last_error);

        // (the live stream's own health counters: the logs a send decoded for the build, the day records it wrote;
        // the live send runs beside the engine's work, so looked at until it is counted, not a time waited)
        let waited = std::time::Instant::now();
        let w = loop {
            let w = engine.live_stats().send;
            if w.view.n > sent_before || waited.elapsed() > std::time::Duration::from_secs(10) {
                break w;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        assert!(w.view.n > sent_before, "no live send was made: {w:?}");
        assert_eq!((w.build_decoded, w.build_written), (0, 0), "a live send decoded or wrote: {w:?}");
        // the lane brought the changed day up to date after its run
        let now_stamp = stamp_of(&db, car, day0).expect("the day's readings");
        assert!(now_stamp != "made-up-stale" && now_stamp != first, "the lane left the day as it was: {now_stamp}");

        // the stream and `/now` agree on the placard
        let sent = newest_sent(&mut rx, car).expect("the stream carried the car's Now");
        let shown = tokio::task::block_in_place(|| query::now::shown_view_live(&engine, car)).unwrap();
        assert_eq!(placard(&sent), placard(&shown));
        assert_eq!(placard(&shown), (Some(290.0), Some("placard")));

        // a car whose days' readings were never kept (one from before the Now read them as kept, or logs a stop left
        // and the start's look worked on): a look at the car (every car's at the start) brings them, no page read
        db.kv().delete(VEHICLE_NS, &key).unwrap();
        assert_eq!(stamp_of(&db, car, day0), None);
        engine.reconcile(Some(car));
        engine.idle().await;
        assert_eq!(engine.stats().failures, 0, "{:?}", engine.stats().last_error);
        assert!(stamp_of(&db, car, day0).is_some(), "the look at the car left its day's readings unkept");
        let shown = tokio::task::block_in_place(|| query::now::shown_view_live(&engine, car)).unwrap();
        assert_eq!(placard(&shown), (Some(290.0), Some("placard")));
        let sent = newest_sent(&mut rx, car).expect("the stream carried the car's Now");
        assert_eq!(placard(&sent), placard(&shown));

        // the stream's last Now has no placard (sent while the day's readings were not kept) and the car's own page,
        // which reads the build fresh, keeps them before the thread that brings the build up to date comes to the
        // car: that thread finds nothing to change, and sends the car's Now all the same, so the stream and `/now`
        // agree again
        db.kv().delete(VEHICLE_NS, &key).unwrap();
        let bare = tokio::task::block_in_place(|| query::now::shown_view_live(&engine, car)).unwrap();
        assert_eq!(placard(&bare), (None, None), "{:?}", bare.tyre_recommended_kpa);
        engine.emit_for_tests(Event::Now { car, now: Arc::new(bare), shown_only: false, again: false, seq: 0 });
        assert_eq!(newest_sent(&mut rx, car).map(|n| placard(&n)), Some((None, None)));
        let built = engine.build_fresh_sent_for_tests();
        tokio::task::block_in_place(|| query::fleet::car(&engine, car)).unwrap();
        assert!(stamp_of(&db, car, day0).is_some(), "the car's page left its day's readings unkept");
        engine.idle().await;
        assert_eq!(engine.stats().failures, 0, "{:?}", engine.stats().last_error);
        assert!(engine.build_fresh_sent_for_tests() > built, "no Now sent for the build the page changed");
        let sent = newest_sent(&mut rx, car).expect("the stream carried the car's Now");
        assert_eq!(placard(&sent), (Some(290.0), Some("placard")));

        // what brings them up to date writes them (here, on this thread) and, on an engine whose data moved away,
        // writes nothing
        db.kv().delete(VEHICLE_NS, &key).unwrap();
        let written = tokio::task::block_in_place(|| engine.build_fresh_for_tests(car));
        assert!(written > 0 && stamp_of(&db, car, day0).is_some(), "nothing kept: {written} day records written");
        db.kv().delete(VEHICLE_NS, &key).unwrap();
        engine.set_moved_away();
        let written = tokio::task::block_in_place(|| engine.build_fresh_for_tests(car));
        assert_eq!(written, 0, "a moved-away engine wrote");
        assert_eq!(stamp_of(&db, car, day0), None, "a moved-away engine kept the day's readings");
    });
}
