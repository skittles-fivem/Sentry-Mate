#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Logs whose data was not in the car's history although the server has them: one whose file (or sidecar) was gone
//! while the car was rebuilt and that came back, and one whose frame times step back over a second. Synthetic logs
//! (frames made with the DBC's own signal layouts, a made-up VIN and key).

use dbc::{Mux, Profile, Signal};
use engine::query::{self, Paging, Period};
use engine::records::{DayRec, Outcome};
use engine::{Engine, Options, Scope};
use ingest::{Judge, Store};
use model::{Sample, Stream};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::sync::Arc;

const KEY: &str = "feedc0ffee42";
/// 2026-01-01T00:00:00Z, and its record day.
const T0_MS: u64 = 1_767_225_600_000;
const D0: u64 = T0_MS / 86_400_000;
/// A made-up VIN (maker `XP7`, no real car's).
const VIN: &[u8; 17] = b"XP7YGCEK0RB000042";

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
    let iface = if msg.bus == "VehicleBus" { "can0" } else { "can1" };
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("({}.{:06}) {iface} {:03X}#{hex}\n", t_ms / 1000, (t_ms % 1000) * 1000, msg.id)
}

/// A log as the bridge sends it: its name, its bytes and its sidecar's.
struct Log {
    name: String,
    xz: Vec<u8>,
    side: Vec<u8>,
}

impl Log {
    fn side_name(&self) -> String {
        format!("{}.json", self.name)
    }
}

/// The log of minute `i` with this candump text.
fn log_of(i: u64, text: &str, closed: &str) -> Log {
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut text.as_bytes(), &mut xz).unwrap();
    let start = T0_MS + i * 60_000;
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + 60_000,
        "closed_because": closed,
    });
    Log { name: format!("{KEY}_20260101T00{i:02}00Z_{}.log.xz", i + 1), xz, side: serde_json::to_vec(&side).unwrap() }
}

/// Minute 0: 50 s in D at 36 km/h, then P (with the VIN). Minute 1: parked. Minute 2: parked, then asleep.
fn minute(i: u64) -> Log {
    let start = T0_MS + i * 60_000;
    let mut text = String::from("# canbridge v1 app=test\n");
    if i == 0 {
        let mut pages = [[0u8; 8]; 3];
        pages[0][0] = 0x10;
        pages[0][5..8].copy_from_slice(&VIN[0..3]);
        pages[1][0] = 0x11;
        pages[1][1..8].copy_from_slice(&VIN[3..10]);
        pages[2][0] = 0x12;
        pages[2][1..8].copy_from_slice(&VIN[10..17]);
        for (k, p) in pages.iter().enumerate() {
            let hex: String = p.iter().map(|b| format!("{b:02X}")).collect();
            writeln!(text, "({}.{:06}) can0 405#{hex}", start / 1000, 5000 + k * 1000).unwrap();
        }
    }
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        let moving = i == 0 && k < 500;
        let driven_s = if i == 0 { (k as f64 / 10.0).min(50.0) } else { 50.0 };
        text += &frame(t, &[("DI_gear", if moving { 4.0 } else { 1.0 })]);
        text += &frame(t + 1, &[("DI_vehicleSpeed", if moving { 36.0 } else { 0.0 })]);
        let amps = if moving { 25.0 } else { 0.5 };
        text += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", amps)]);
        text += &frame(t + 3, &[("BMS_uiChargeStatus", 0.0)]);
        if k % 10 == 0 {
            text += &frame(t + 4, &[("UI_odometer", 12_345.0 + 36.0 * driven_s / 3600.0)]);
            text += &frame(t + 5, &[("SOCUI292", 70.0)]);
        }
    }
    log_of(i, &text, if i == 2 { "quiet" } else { "rotate" })
}

struct Kit {
    dir: tempfile::TempDir,
    store: Store,
    judge: Judge,
    engine: Engine,
    db: db::Db,
}

/// A server with the three minutes' logs in its one car's history.
async fn kit() -> (Kit, u32, [Log; 3]) {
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
    let k = Kit { dir, store, judge, engine, db };
    let logs = [minute(0), minute(1), minute(2)];
    for l in &logs {
        k.upload(l).await;
    }
    k.engine.idle().await;
    let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
    assert_eq!(drives(&k.engine, car).len(), 1);
    (k, car, logs)
}

/// Stores a file as an upload does, judged by `judge`.
async fn store_file(store: &Store, judge: &Judge, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete);
    judge.arrived(name).await.unwrap();
}

impl Kit {
    async fn upload(&self, l: &Log) {
        store_file(&self.store, &self.judge, &l.name, &l.xz).await;
        store_file(&self.store, &self.judge, &l.side_name(), &l.side).await;
    }

    /// The stored file `name` is lost, and the car is rebuilt while it is gone.
    async fn lose_and_rebuild(&self, car: u32, name: &str) {
        std::fs::remove_file(self.dir.path().join("data/can").join(KEY).join(name)).unwrap();
        self.engine.rebuild(Scope::car(car)).unwrap();
        self.engine.idle().await;
    }

    /// The server started again (on the same data).
    async fn restarted(&self) -> Engine {
        let e = Engine::new(self.db.clone(), self.store.clone(), Options { workers: 2, ..Options::default() });
        e.start().unwrap();
        e.idle().await;
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        e
    }

    fn day_key(car: u32) -> String {
        format!("car/{car}/day/{D0}")
    }

    fn day(&self, car: u32) -> DayRec {
        serde_json::from_slice(&self.db.kv().get("engine", &Self::day_key(car)).unwrap().unwrap()).unwrap()
    }

    /// Why the log `name` was closed, as its entry says it (`None`: it was left out).
    fn closed(&self, car: u32, name: &str) -> Option<timeline::Closed> {
        match &self.day(car).logs[name].outcome {
            Outcome::Decoded { facts, .. } => Some(facts.closed),
            Outcome::Hole { .. } => None,
        }
    }

    /// The seconds of minute `i` that have a sample.
    fn seconds(&self, car: u32, i: u64) -> Vec<u64> {
        let start = T0_MS + i * 60_000;
        let points = self.db.read_points::<Sample>(car, Stream::Smo, start, start + 60_000).unwrap();
        points.iter().map(|p| (p.t_ms - start) / 1000).collect()
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

/// The car's drives: start, end, distance.
fn drives(e: &Engine, car: u32) -> Vec<(u64, Option<u64>, Option<f64>)> {
    let all = query::drives::drives(e, car, &Default::default(), &Paging::default()).unwrap().body.items;
    all.into_iter().map(|d| (d.start_ms, d.end_ms, d.distance_km)).collect()
}

/// How the log `name` reads in the car's list of logs.
fn decoded(e: &Engine, car: u32, name: &str) -> &'static str {
    let logs = tokio::task::block_in_place(|| query::system::logs(e, car, &Period::all(), &Paging::first(100)));
    logs.unwrap().body.items.iter().find(|l| l.name == name).unwrap().decoded
}

/// The car sends a lost log again, the same bytes: its data is back, though a rebuild had noted it as not stored.
#[test]
fn a_lost_log_sent_again_is_decoded_though_the_car_was_rebuilt_without_it() {
    rt().block_on(async {
        let (k, car, logs) = kit().await;
        let before = drives(&k.engine, car);
        let lost = &logs[0];
        k.lose_and_rebuild(car, &lost.name).await;
        assert_eq!(decoded(&k.engine, car, &lost.name), "left_out");
        assert!(drives(&k.engine, car).is_empty());

        store_file(&k.store, &k.judge, &lost.name, &lost.xz).await;
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        assert_eq!(decoded(&k.engine, car, &lost.name), "decoded");
        assert_eq!(drives(&k.engine, car), before);
    });
}

/// The same with no one told (a version before passed it over, or the server stopped in between): the next start's
/// look finds it. A log still gone is not worked on again, nor is any at the start after.
#[test]
fn a_lost_log_that_came_back_is_decoded_at_the_next_start() {
    rt().block_on(async {
        let (k, car, logs) = kit().await;
        let before = drives(&k.engine, car);
        let lost = &logs[0];
        k.lose_and_rebuild(car, &lost.name).await;
        let e = k.restarted().await;
        assert_eq!((e.stats().logs_decoded, e.stats().logs_left_out), (0, 0), "still gone: left as it is");

        store_file(&k.store, &Judge::new(k.store.clone()), &lost.name, &lost.xz).await;
        let e = k.restarted().await;
        assert_eq!(e.stats().logs_decoded, 1, "only the log that came back");
        assert_eq!(drives(&e, car), before);
        assert_eq!(k.restarted().await.stats().logs_decoded, 0);
    });
}

/// A log decoded while its sidecar was lost reads as it did once the sidecar is back: here, that the car slept.
#[test]
fn a_log_is_decoded_again_when_its_lost_sidecar_comes_back() {
    rt().block_on(async {
        let (k, car, logs) = kit().await;
        let quiet = &logs[2];
        assert_eq!(k.closed(car, &quiet.name), Some(timeline::Closed::Quiet));
        k.lose_and_rebuild(car, &quiet.side_name()).await;
        assert_eq!(k.closed(car, &quiet.name), Some(timeline::Closed::Unknown));

        store_file(&k.store, &k.judge, &quiet.side_name(), &quiet.side).await;
        k.engine.idle().await;
        assert_eq!(k.closed(car, &quiet.name), Some(timeline::Closed::Quiet));
        assert_eq!(k.restarted().await.stats().logs_decoded, 0, "and not again at each start");
    });
}

/// The candump text of minute `i` with a frame at each of these times (ms from its start), in this order.
fn at_times(i: u64, times: impl IntoIterator<Item = u64>) -> String {
    let start = T0_MS + i * 60_000;
    times.into_iter().map(|t| frame(start + t, &[("DI_vehicleSpeed", 0.0)])).collect()
}

/// Logs whose frame times step back over a second are kept like any other: a little at every second (the store
/// refused such a log whole), and by more than the log's length (it was noted as decoded, its samples never written;
/// one noted so by a version before is made again at the next start).
#[test]
fn a_log_whose_frame_times_step_back_keeps_its_samples() {
    rt().block_on(async {
        let (k, car, _) = kit().await;
        let little = log_of(10, &at_times(10, (1..=30).flat_map(|s| [s * 1000, s * 1000 - 1])), "rotate");
        let far = log_of(20, &at_times(20, (40..=45).chain(1..=3).map(|s| s * 1000)), "rotate");
        k.upload(&little).await;
        k.upload(&far).await;
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        assert_eq!(k.seconds(car, 10), (0..=30).collect::<Vec<u64>>());
        let seconds: [u64; 8] = [1, 2, 3, 41, 42, 43, 44, 45];
        assert_eq!(k.seconds(car, 20), seconds);

        // as a version before left it: the span the wrong way round, no samples
        let start = T0_MS + 20 * 60_000;
        let mut day = k.day(car);
        match &mut day.logs.get_mut(&far.name).unwrap().outcome {
            Outcome::Decoded { samples_from_ms, samples_to_ms, .. } => {
                (*samples_from_ms, *samples_to_ms) = (Some(start + 41_000), Some(start + 4_000));
            }
            o => panic!("{o:?}"),
        }
        k.db.kv().put("engine", &Kit::day_key(car), &serde_json::to_vec(&day).unwrap()).unwrap();
        k.db.write_points::<Sample>(car, Stream::Smo, start, start + 60_000, &[]).unwrap();
        assert!(k.seconds(car, 20).is_empty());
        assert_eq!(k.restarted().await.stats().logs_decoded, 1);
        assert_eq!(k.seconds(car, 20), seconds);
    });
}
