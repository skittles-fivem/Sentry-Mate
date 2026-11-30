#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Now's charge block while a car charges (made-up values, no network): the energy added, the energy still to add,
//! the time to full and where each comes from, from the CAN bus alone and from the Tesla API alone.

use dbc::{Mux, Profile, Signal};
use engine::query::{self, now::NowView};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use model::{Input, Sample};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const KEY: &str = "c0ffeec0ffee";
/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;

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

/// What the car says in a charge of 11 kW into the pack at 25 % towards a limit of 90 %: a pack of 78 kWh with a
/// buffer of 3, so 75 usable and 48.75 kWh to go. `to_go` is the figure of 0x352 (65535: not available), `hours` the
/// car's own time to full (0 as a car in a battery health test's charge says).
struct Charge {
    to_go: f64,
    minutes_left: f64,
}

/// SMO's log of minute `i` of the charge.
fn minute(i: u64, c: &Charge) -> (String, Vec<u8>, Vec<u8>) {
    let start = T0 + i * 60_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..60u64 {
        let t = start + 10 + k * 1000;
        log += &frame(t, &[("BMS_uiChargeStatus", 3.0)]);
        // 11 kW into the pack
        // (0x132 is one frame: the pack's volts and amps and the car's own time to full)
        let pack =
            [("BattVoltage132", 400.0), ("SmoothBattCurrent132", -27.5), ("ChargeHoursRemaining132", c.minutes_left)];
        log += &frame(t + 1, &pack);
        log += &frame(t + 2, &[("ChargeLineVoltage264", 238.0), ("ChargeLineCurrent264", 16.0)]);
        log += &frame(t + 3, &[("SOCUI292", 25.0)]);
        log += &frame(t + 4, &[("UI_chargeTerminationPct", 90.0)]);
        log += &frame(t + 6, &[("BMS_nominalFullPackEnergy", 78.0)]);
        log += &frame(t + 7, &[("BMS_energyBuffer", 3.0), ("BMS_energyToChargeComplete", c.to_go)]);
    }
    let name = format!("{KEY}_20260101T00{i:02}00Z_{}.log.xz", i + 1);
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

fn json<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap()
}

async fn can_charge(c: Charge) -> (Kit, NowView) {
    let k = kit();
    for i in 0..6 {
        let (name, log, side) = minute(i, &c);
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
    }
    k.engine.idle().await;
    assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
    let now = tokio::task::block_in_place(|| query::now::now_view(&k.engine, car)).unwrap();
    (k, now)
}

#[test]
fn a_charge_on_the_can_bus_alone_has_its_energy_and_its_time() {
    rt().block_on(async {
        let (_k, now) = can_charge(Charge { to_go: 48.7, minutes_left: 0.0 }).await;
        let wall = wall_ms();
        assert_eq!(now.state, "charging");
        let c = json(&now.charge);
        // 11 kW for 6 minutes added by integrating the pack's power (a little less: the first seconds)
        let added = c["added_kwh"]["value"].as_f64().unwrap();
        assert!((0.9..=1.2).contains(&added), "{c}");
        // the car's own figure to its limit of 90 %, agreeing with 65 % of 75 kWh
        assert_eq!(c["to_full_kwh"]["value"], 48.7, "{c}");
        assert_eq!(c["to_full_kwh_basis"], "can");
        assert_eq!(c["target_pct"], 90.0);
        // the car says 0 min, which is no time to full at 25 %: the power now holds it to the end, 4 h 25 min
        let min = c["to_full_min"]["value"].as_f64().unwrap();
        assert!((260.0..=275.0).contains(&min), "{c}");
        assert_eq!(c["to_full_basis"], "power");
        let done = c["finish_ms"].as_u64().unwrap();
        assert!(done.abs_diff(wall + (min * 60_000.0) as u64) < 60_000, "{c}");
        // (the usable % of the car reads nothing here: no line under the gauge)
        assert!(json(&now.usable_soc_pct).is_null());
    });
}

#[test]
fn the_cars_own_time_to_full_is_used_when_it_says_one_and_the_energy_by_the_percent_when_it_says_none() {
    rt().block_on(async {
        // 0x352 not available, the car says 250 min
        let (_k, now) = can_charge(Charge { to_go: 1310.7, minutes_left: 250.0 }).await;
        let c = json(&now.charge);
        assert_eq!(c["to_full_kwh"]["value"], 48.75, "{c}");
        assert_eq!(c["to_full_kwh_basis"], "limit");
        assert_eq!(c["to_full_min"]["value"], 250.0, "{c}");
        assert_eq!(c["to_full_basis"], "car");
    });
}

#[test]
fn a_charge_the_tesla_api_alone_tells_has_its_added_energy_and_the_cars_time() {
    use tesla::Sink as _;
    rt().block_on(async {
        let k = kit();
        let new = tesla::NewCar {
            vin_prefix: Some("XP7YGCEK0RB".into()),
            model: Some('Y'),
            year: Some(2024),
            display_name: Some("Blue".into()),
        };
        let car = k.engine.api_new_car(&new).unwrap();
        let wall = wall_ms();
        let samples: Vec<Sample> = (0..10u64)
            .map(|i| Sample {
                t_ms: wall - 600_000 + i * 60_000,
                soc: Some(25.0),
                charging: Some(true),
                charge_kind: Some(model::ChargeKind::Ac),
                charge_power_kw: Some(11.0),
                charger_voltage_v: Some(238.0),
                charger_current_a: Some(16.0),
                ..Sample::default()
            })
            .collect();
        let online = timeline::ApiSpan {
            start_ms: wall - 600_000,
            end_ms: wall - 30_000,
            state: timeline::ApiState::Online,
            data: false,
            inputs: model::Inputs::NONE,
        };
        k.engine.api_points(car, samples, vec![online]);
        let fixture = serde_json::json!({
            "charge_state": {"charge_limit_soc": 90, "charge_energy_added": 3.25, "minutes_to_full_charge": 250,
                             "charging_state": "Charging", "battery_level": 25},
        });
        engine::TeslaSink::new(k.engine.clone())
            .meta(car, &tesla::convert::reading(&fixture, wall - 40_000).meta)
            .unwrap();
        k.engine.idle().await;
        let now = tokio::task::block_in_place(|| query::now::now_view(&k.engine, car)).unwrap();
        let c = json(&now.charge);
        assert_eq!(c["added_kwh"]["value"], 3.25, "{c}");
        assert_eq!(c["limit_pct"]["value"], 90.0, "{c}");
        assert_eq!(c["to_full_min"]["value"], 250.0, "{c}");
        assert_eq!(c["to_full_basis"], "car");
        // no pack energy is known (no CAN, no charges): the energy to go is not guessed
        assert!(c["to_full_kwh"].is_null(), "{c}");
        assert!(c["finish_ms"].as_u64().unwrap() > wall);
        let _ = Input::TeslaApi;
    });
}
