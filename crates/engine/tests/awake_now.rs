#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! What keeps a parked car awake, from the CAN bus alone (made-up values, no network): the Now's reasons reach the
//! awake span, the parked spell and the timeline row going on at the car's newest values, never an older span that
//! ended at a drive's start a few minutes before them, and none while the car drives.

use dbc::{Mux, Profile, Signal};
use engine::query::{self, Paging, Period};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use model::CarId;
use sha2::{Digest, Sha256};
use std::sync::Arc;

const KEY: &str = "c0ffeeawake1";
/// A made-up place, nowhere in particular.
const LAT: f64 = 10.0;
const LON: f64 = -30.0;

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

/// A minute of the car: parked (Sentry and the battery's keep-warm on or off), or driving 36 km/h for its first
/// `drive_s` seconds (someone in the car) and parked after. `tow`: the car's Tow mode on or off, with a trailer's
/// wiring plugged in or not (`None`: neither sent).
#[derive(Clone, Copy)]
struct Minute {
    drive_s: u64,
    sentry: bool,
    tow: Option<bool>,
}

const PARKED: Minute = Minute { drive_s: 0, sentry: false, tow: None };
const SENTRY: Minute = Minute { drive_s: 0, sentry: true, tow: None };
const TOWING: Minute = Minute { drive_s: 0, sentry: false, tow: Some(true) };
const UNHITCHED: Minute = Minute { drive_s: 0, sentry: false, tow: Some(false) };

fn drive(s: u64) -> Minute {
    Minute { drive_s: s, sentry: false, tow: None }
}

/// SMO's log of minute `i` (of `day`, from `t0`), its sidecar.
fn minute(t0: u64, day: &[Minute], i: usize) -> (String, Vec<u8>, Vec<u8>) {
    let start = t0 + i as u64 * 60_000;
    let m = day[i];
    // the distance driven before this minute's start
    let before: u64 = day[..i].iter().map(|m| m.drive_s).sum();
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..60u64 {
        let t = start + 10 + k * 1000;
        let moving = k < m.drive_s;
        let driven_s = (before + k.min(m.drive_s)) as f64;
        log += &frame(t, &[("DI_gear", if moving { 4.0 } else { 1.0 })]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", if moving { 36.0 } else { 0.0 })]);
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", if moving { 25.0 } else { 0.5 })]);
        // (0x212 is one frame: the charge status and the battery's keep-warm)
        let warm = if m.sentry { 1.0 } else { 0.0 };
        log += &frame(t + 3, &[("BMS_uiChargeStatus", 0.0), ("BMS_keepWarmRequest", warm)]);
        log += &frame(t + 4, &[("UIsentryMode284", if m.sentry { 1.0 } else { 0.0 })]);
        log += &frame(t + 4, &[("UI_userPresent", if moving { 1.0 } else { 0.0 })]);
        if let Some(tow) = m.tow {
            // 0x293 TRAILER_MODE_ON / _OFF; 0x3E2 TRAILER_LIGHT_DETECTION_DETECTED (2) / _NOT_DETECTED (3)
            log += &frame(t + 4, &[("UI_trailerMode", if tow { 1.0 } else { 0.0 })]);
            log += &frame(t + 4, &[("VCLEFT_trailerDetected", if tow { 2.0 } else { 3.0 })]);
        }
        if k % 10 == 0 {
            log += &frame(t + 5, &[("UI_odometer", 12_345.0 + 36.0 * driven_s / 3600.0)]);
            log += &frame(t + 6, &[("SOCUI292", 70.0)]);
            log += &frame(t + 6, &[("UI_Range", 200.0)]);
            let lon = LON + driven_s * 0.01 / 110.0;
            log += &frame(t + 7, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", lon), ("GPSAccuracy04F", 5.0)]);
        }
    }
    let stamp = chrono::DateTime::from_timestamp_millis(start as i64).unwrap().format("%Y%m%dT%H%M%SZ");
    let name = format!("{KEY}_{stamp}_{}.log.xz", i + 1);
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
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let opts = Options { workers: 2, api_rebuild_ms: 0, rebuild_settle_ms: 200, ..Options::default() };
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

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

fn wall_ms() -> u64 {
    u64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// What the pages read of a car's day: the Now's state and reasons; the awake spans, the parked spells and the
/// timeline rows (start, still going, reasons), newest first.
struct Read {
    state: String,
    now: Vec<String>,
    /// The Now's `flags`.
    flags: serde_json::Value,
    awake: Vec<(u64, Vec<String>)>,
    parked: Vec<(u64, bool, Vec<String>)>,
    rows: Vec<(String, bool, Vec<String>)>,
}

fn words(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// The car's day of `day`, ending about now by the wall clock (its newest values a few seconds old).
async fn read(day: &[Minute]) -> Read {
    let t0 = wall_ms() - day.len() as u64 * 60_000 - 5_000;
    let k = kit();
    for i in 0..day.len() {
        let (name, log, side) = minute(t0, day, i);
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
    }
    k.engine.idle().await;
    assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    let car: CarId = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
    let period = Period::new(Some(t0 - 3_600_000), Some(wall_ms() + 60_000));
    let (e, p) = (&k.engine, &Paging::default());
    tokio::task::block_in_place(|| {
        let n = query::now::now_view(e, car, engine::query::vehicle::BuildRead::Kept).unwrap();
        let n = serde_json::to_value(&n).unwrap();
        let awake = query::awake::awake_reasons(e, car, &period, p).unwrap().body.items;
        let parked = query::parked::parked(e, car, &period, None, p).unwrap().body.items;
        let tq = query::timeline::TimelineQuery { period, ..Default::default() };
        let rows = query::timeline::timeline(e, car, &tq, p).unwrap().body.items;
        Read {
            state: n["state"].as_str().unwrap_or_default().to_string(),
            now: n["awake_reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect(),
            flags: n["flags"].clone(),
            awake: awake.iter().map(|s| (s.start_ms, words(&s.reasons))).collect(),
            parked: parked.iter().map(|s| (s.start_ms, s.end_ms.is_none(), words(&s.awake_reasons))).collect(),
            rows: rows.iter().map(|r| (r.kind.to_string(), r.end_ms.is_none(), words(&r.awake_reasons))).collect(),
        }
    })
}

#[test]
fn a_car_parked_with_sentry_on_after_a_short_drive_gives_the_reasons_to_what_goes_on_now_alone() {
    rt().block_on(async {
        // parked at home with nothing on, a 50 s drive, then parked at a shop with Sentry and keep-warm on: the home
        // span ended at the drive's start, under 5 minutes before the newest values
        let r = read(&[PARKED, PARKED, PARKED, drive(50), SENTRY, SENTRY]).await;
        assert_eq!(r.state, "parked");
        assert!(r.now.contains(&"sentry".into()) && r.now.contains(&"keep_warm".into()), "{:?}", r.now);
        // the awake span going on (the newest) gets the Now's reasons; the home span, older, none
        assert!(r.awake.len() >= 2, "a span either side of the drive: {:?}", r.awake);
        assert_eq!(r.awake[0].1, r.now, "{:?}", r.awake);
        for (start, reasons) in &r.awake[1..] {
            assert!(reasons.is_empty(), "the span from {start} ended before the drive: {reasons:?}");
        }
        // the parked spell and the timeline row still going get them too, and nothing else does
        let going: Vec<_> = r.parked.iter().filter(|s| s.1).collect();
        assert_eq!(going.len(), 1, "{:?}", r.parked);
        assert_eq!(going[0].2, r.now, "{:?}", r.parked);
        assert!(r.parked.iter().filter(|s| !s.1).all(|s| s.2.is_empty()), "{:?}", r.parked);
        let open: Vec<_> = r.rows.iter().filter(|x| x.0 == "parked" && x.1).collect();
        assert_eq!(open.len(), 1, "{:?}", r.rows);
        assert_eq!(open[0].2, r.now, "{:?}", r.rows);
        assert!(r.rows.iter().filter(|x| !(x.0 == "parked" && x.1)).all(|x| x.2.is_empty()), "{:?}", r.rows);
    });
}

#[test]
fn a_car_driving_has_no_reasons_on_its_span_spell_or_row_though_it_parked_with_sentry_on_a_minute_before() {
    rt().block_on(async {
        // parked with Sentry and keep-warm on, then driving the whole of the last minute, someone in the car: the
        // parked span ended at the drive's start, a minute before the newest values
        let r = read(&[SENTRY, SENTRY, SENTRY, SENTRY, SENTRY, drive(60)]).await;
        assert_eq!(r.state, "driving");
        assert!(r.now.is_empty(), "{:?}", r.now);
        assert!(!r.awake.is_empty(), "{:?}", r.awake);
        assert!(r.awake.iter().all(|s| s.1.is_empty()), "no span is kept awake by the drive's values: {:?}", r.awake);
        assert!(r.parked.iter().all(|s| s.2.is_empty()), "{:?}", r.parked);
        assert!(r.rows.iter().all(|x| x.2.is_empty()), "{:?}", r.rows);
    });
}

#[test]
fn the_nows_tow_mode_and_trailer_come_from_0x293_and_0x3e2_and_are_null_when_never_sent() {
    rt().block_on(async {
        // parked, then a trailer plugged in: Tow mode on, its wiring connected (not a reason to be awake)
        let r = read(&[PARKED, UNHITCHED, TOWING]).await;
        assert_eq!(r.flags["tow_mode"]["value"], serde_json::json!(true), "{}", r.flags);
        assert!(r.flags["tow_mode"]["at_ms"].as_u64().is_some(), "{}", r.flags);
        assert_eq!(r.flags["trailer"]["value"], serde_json::json!("connected"), "{}", r.flags);
        assert!(!r.now.iter().any(|w| w.contains("tow")), "{:?}", r.now);
        // the trailer unplugged: off, not connected
        let r = read(&[PARKED, TOWING, UNHITCHED]).await;
        assert_eq!(r.flags["tow_mode"]["value"], serde_json::json!(false), "{}", r.flags);
        assert_eq!(r.flags["trailer"]["value"], serde_json::json!("not_connected"), "{}", r.flags);
        // a car that never sent either: null, not off
        let r = read(&[PARKED, PARKED, PARKED]).await;
        assert!(r.flags["tow_mode"].is_null(), "{}", r.flags);
        assert!(r.flags["trailer"].is_null(), "{}", r.flags);
    });
}
