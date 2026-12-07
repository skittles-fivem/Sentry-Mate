#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Now's charge block while a car charges (made-up values, no network): the energy added, the energy still to add,
//! the time to full and where each comes from, from the CAN bus alone and from the Tesla API alone.

use dbc::{Mux, Profile, Signal};
use engine::query::{self, Paging, Period, now::NowView};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use model::{Input, Sample};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const KEY: &str = "c0ffeec0ffee";
/// 2026-01-01T00:00:00Z: a charge long before the wall clock, as in a Now that stopped.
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
/// car's own time to full (0 as a car in a battery health test's charge says); `status` the car's charge status (3:
/// charging, 4: complete) and `amps` the current into the pack; the log starts at `t0`.
struct Charge {
    to_go: f64,
    minutes_left: f64,
    status: f64,
    amps: f64,
    soc: f64,
    limit: f64,
    t0: u64,
    quiet: bool,
    upto: u64,
    /// The minute from which the cable is out (CP_chargeCableState sent, NOT_CONNECTED from then, CONNECTED before):
    /// the car stops charging and its charger, kept awake, sends a 2 V offset on the line.
    unplug_from: Option<u64>,
}

impl Charge {
    fn new(to_go: f64, minutes_left: f64, t0: u64) -> Charge {
        Charge {
            to_go,
            minutes_left,
            status: 3.0,
            amps: -27.5,
            soc: 25.0,
            limit: 90.0,
            t0,
            quiet: false,
            upto: 60,
            unplug_from: None,
        }
    }
}

/// SMO's log of minute `i` of the charge.
fn minute(i: u64, c: &Charge) -> (String, Vec<u8>, Vec<u8>) {
    let start = c.t0 + i * 60_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..60u64 {
        let t = start + 10 + k * 1000;
        if k >= c.upto {
            if k == 50 {
                log += &frame(t + 3, &[("SOCUI292", c.soc)]);
            }
            continue;
        }
        let out = c.unplug_from.is_some_and(|m| i >= m);
        if c.unplug_from.is_some() {
            log += &frame(t, &[("CP_chargeCableState", if out { 1.0 } else { 2.0 })]);
        }
        // (unplugged: disconnected, nothing into the pack, the kept-awake charger's 2 V offset on the line)
        let (status, amps, line_v, line_a) = if out { (0.0, 0.0, 2.0, 0.0) } else { (c.status, c.amps, 238.0, 16.0) };
        log += &frame(t, &[("BMS_uiChargeStatus", status)]);
        // 11 kW into the pack
        // (0x132 is one frame: the pack's volts and amps and the car's own time to full)
        let pack =
            [("BattVoltage132", 400.0), ("SmoothBattCurrent132", amps), ("ChargeHoursRemaining132", c.minutes_left)];
        log += &frame(t + 1, &pack);
        log += &frame(t + 2, &[("ChargeLineVoltage264", line_v), ("ChargeLineCurrent264", line_a)]);
        log += &frame(t + 3, &[("SOCUI292", c.soc)]);
        log += &frame(t + 4, &[("UI_chargeTerminationPct", c.limit)]);
        log += &frame(t + 6, &[("BMS_nominalFullPackEnergy", 78.0)]);
        log += &frame(t + 7, &[("BMS_energyBuffer", 3.0), ("BMS_energyToChargeComplete", c.to_go)]);
        // the coolant at the battery's inlet (0x321, vehicle bus)
        log += &frame(t + 8, &[("VCFRONT_tempCoolantBatInlet", 24.5), ("VCFRONT_tempCoolantPTInlet", 30.0)]);
        // the 12 V system: the DC-DC converter's output, the 12 V battery all but resting (0.15 A: under the 0.2 A its
        // state turns on, which a tenth would round over)
        log += &frame(t + 9, &[("PCS_dcdcLvBusVolt", 13.75), ("PCS_dcdcLvOutputCurrent", 21.5)]);
        log += &frame(t + 9, &[("v12vBattCurrent261", 0.15)]);
    }
    let stamp = chrono::DateTime::from_timestamp_millis(start as i64).unwrap().format("%Y%m%dT%H%M%SZ");
    let name = format!("{KEY}_{stamp}_{}.log.xz", i + 1);
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut log.as_bytes(), &mut xz).unwrap();
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + 60_000,
        "closed_because": if c.quiet { "quiet" } else { "rotate" },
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
    let now =
        tokio::task::block_in_place(|| query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept))
            .unwrap();
    (k, now)
}

/// A log that ends about now by the wall clock.
fn lately() -> u64 {
    wall_ms() - 6 * 60_000 - 5_000
}

#[test]
fn a_charge_on_the_can_bus_alone_has_its_energy_and_its_time() {
    rt().block_on(async {
        let (_k, now) = can_charge(Charge::new(48.7, 0.0, lately())).await;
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
        // the end is the newest sample's time plus the time to full
        let done = c["finish_ms"].as_u64().unwrap();
        assert!(done.abs_diff(wall + (min * 60_000.0) as u64) < 90_000, "{c}");
        let at = now.at_ms.unwrap();
        assert!(done.abs_diff(at + 266 * 60_000) < 5 * 60_000, "{c}");
        assert_eq!(c["to_full_min"]["at_ms"], at, "{c}");
        // (the usable % of the car reads nothing here: no line under the gauge)
        assert!(json(&now.usable_soc_pct).is_null());
        // the battery's coolant inlet, CAN's alone, at its own time
        let inlet = json(&now.battery_inlet_c);
        assert_eq!(inlet["value"], 24.5, "{inlet}");
        assert!(inlet["at_ms"].as_u64().unwrap().abs_diff(at) < 5_000, "{inlet}");
        let got = |v: &Option<query::now::V<f64>>| v.as_ref().map(|v| v.value);
        assert_eq!(got(&now.powertrain_inlet_c), Some(30.0));
        assert_eq!(
            (got(&now.lv_dcdc_v), got(&now.lv_dcdc_a), got(&now.lv_battery_a)),
            (Some(13.75), Some(21.5), Some(0.15))
        );
        // a parked car's drive units and speeds: never sent here, so none
        assert_eq!((got(&now.rear_motor_kw), got(&now.set_speed_kph), got(&now.speed_limit_kph)), (None, None, None));
    });
}

#[test]
fn a_car_charging_past_its_limit_is_charging_to_full() {
    rt().block_on(async {
        // 92 % with a limit of 90 % and still charging (as in Service mode's battery test before it is found); the
        // car's figures not available
        let c = Charge { soc: 92.0, ..Charge::new(65535.0, 0.0, lately()) };
        let (_k, now) = can_charge(c).await;
        let c = json(&now.charge);
        assert_eq!(c["target_pct"], 100.0, "{c}");
        // 8 % of 75 kWh usable
        assert_eq!(c["to_full_kwh"]["value"], 6.0, "{c}");
        assert_eq!(c["to_full_kwh_basis"], "limit");
        assert!(c["to_full_min"]["value"].as_f64().unwrap() > 0.0, "{c}");
        // at its limit (within 1 %) it is not
        let (_k, now) = can_charge(Charge { soc: 90.5, ..Charge::new(65535.0, 0.0, lately()) }).await;
        assert_eq!(json(&now.charge)["target_pct"], 90.0);
    });
}

#[test]
fn the_energy_added_is_the_charge_rows_even_when_the_tesla_api_counts_more() {
    use tesla::Sink as _;
    rt().block_on(async {
        let (k, now) = can_charge(Charge::new(48.7, 0.0, lately())).await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let row = json(&now.charge)["added_kwh"]["value"].as_f64().unwrap();
        // the API's count of its session (its own measure, from when the car began) says more
        let fixture = serde_json::json!({"charge_state": {"charge_limit_soc": 90, "charge_energy_added": 60.4,
                                                          "charging_state": "Charging", "battery_level": 25}});
        engine::TeslaSink::new(k.engine.clone())
            .meta(car, &tesla::convert::reading(&fixture, wall_ms() - 20_000).meta)
            .unwrap();
        k.engine.idle().await;
        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        let c = json(&now.charge);
        assert_eq!(c["added_kwh"]["value"].as_f64().unwrap(), row, "the card says what the timeline's row says: {c}");
        assert!((0.9..=1.2).contains(&row), "{c}");
    });
}

#[test]
fn the_cars_own_time_to_full_is_used_when_it_says_one_and_the_energy_by_the_percent_when_it_says_none() {
    rt().block_on(async {
        // 0x352 not available, the car says 250 min
        let (_k, now) = can_charge(Charge::new(1310.7, 250.0, lately())).await;
        let c = json(&now.charge);
        assert_eq!(c["to_full_kwh"]["value"], 48.75, "{c}");
        assert_eq!(c["to_full_kwh_basis"], "limit");
        // the car's 250 min from when it sent them, a few seconds ago
        let min = c["to_full_min"]["value"].as_f64().unwrap();
        assert!((249.0..=250.0).contains(&min), "{c}");
        assert_eq!(c["to_full_basis"], "car");
        let sent = c["to_full_min"]["at_ms"].as_u64().unwrap();
        assert_eq!(c["finish_ms"].as_u64().unwrap(), sent + 250 * 60_000, "{c}");
    });
}

#[test]
fn a_now_that_stopped_long_ago_has_no_time_to_full_and_no_end_that_slides_later() {
    rt().block_on(async {
        // the newest log is from January: the car's 250 min are stale by the wall clock, and the time by the power
        // now, counted from that log, ended long ago while the battery is still at 25 %
        let (_k, now) = can_charge(Charge::new(1310.7, 250.0, T0)).await;
        let c = json(&now.charge);
        assert_eq!(c["status"]["value"], "charging", "{c}");
        assert_eq!(c["to_full_kwh"]["value"], 48.75, "{c}");
        assert_eq!(c["to_full_basis"], "power", "the car's own figure is too old: {c}");
        assert!(c["to_full_min"].is_null(), "{c}");
        assert!(c["finish_ms"].is_null(), "{c}");
    });
}

#[test]
fn a_car_that_does_not_charge_has_no_charge_figures_though_it_still_sends_a_time() {
    rt().block_on(async {
        let (_k, now) = can_charge(Charge { status: 4.0, amps: 0.0, ..Charge::new(10.0, 30.0, lately()) }).await;
        let c = json(&now.charge);
        assert_eq!(c["status"]["value"], "complete", "{c}");
        for k in ["added_kwh", "to_full_kwh", "to_full_min", "finish_ms", "target_pct", "to_full_basis"] {
            assert!(c[k].is_null(), "{k}: {c}");
        }
    });
}

#[test]
fn mqtts_charger_voltage_and_current_drop_to_0_once_the_cable_is_pulled() {
    rt().block_on(async {
        // three minutes charging at 238 V and 16 A, then three with the cable out and the charger's 2 V offset
        let (k, now) = can_charge(Charge { unplug_from: Some(3), ..Charge::new(10.0, 30.0, lately()) }).await;
        assert_eq!(json(&now.charge)["plugged"]["value"], false, "{}", json(&now.charge));
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        let n = tokio::task::block_in_place(|| query::now::published_now(&k.engine, car)).unwrap().expect("a Now");
        let layout = mqtt::Layout::new(&mqtt::Settings::default()).unwrap();
        let payload = |f| mqtt::render::field_payload(&layout, f, &n, None);
        // not the last plugged-in 238 V and 16 A kept as current
        assert_eq!(payload(mqtt::Field::ChargerVoltage).as_deref(), Some("0"));
        assert_eq!(payload(mqtt::Field::ChargerCurrent).as_deref(), Some("0"));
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
        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        let c = json(&now.charge);
        assert_eq!(now.state, "charging", "{:?}", now.at_ms);
        // the charge row made from the API's samples (11 kW added up over 9 minutes): the card says what the row
        // says, though the API's own count of its session (3.25) is more
        assert_eq!(c["added_kwh"]["value"], 1.65, "{c}");
        assert_eq!(c["limit_pct"]["value"], 90.0, "{c}");
        // the car's 250 min of 40 s ago: 249 min left, and done 250 min after the reading
        assert_eq!(c["to_full_min"]["value"], 249.0, "{c}");
        assert_eq!(c["to_full_basis"], "car");
        assert_eq!(c["finish_ms"].as_u64().unwrap(), c["to_full_min"]["at_ms"].as_u64().unwrap() + 250 * 60_000);
        // no pack energy is known (no CAN, no charges): the energy to go is not guessed
        assert!(c["to_full_kwh"].is_null(), "{c}");
        assert!(c["finish_ms"].as_u64().unwrap() > wall);
        let _ = Input::TeslaApi;
    });
}

#[test]
fn a_charge_whose_buses_go_quiet_goes_on_for_the_cars_time_to_full_and_slack_and_then_the_car_sleeps() {
    rt().block_on(async {
        // six minutes of an AC charge with 61 min to go, the last log closed quiet; the car wakes 5 h later, done
        let k = kit();
        for i in 0..6 {
            let c = Charge { quiet: i == 5, ..Charge::new(7.1, 61.0, T0) };
            let (name, log, side) = minute(i, &c);
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        let wake = T0 + 5 * 3_600_000;
        let c = Charge { status: 0.0, amps: 0.5, ..Charge::new(0.0, 0.0, wake - 6 * 60_000) };
        let (name, log, side) = minute(6, &c);
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        let states = query::timeline::states(&k.engine, car, &Period::all(), &Paging::first(50)).unwrap().body.items;
        let shape: Vec<(&str, u64, Option<u64>, usize)> =
            states.iter().map(|s| (s.state, s.start_ms, s.end_ms, s.buses.len())).collect();
        // the last charging second, the log's last
        let last = T0 + 5 * 60_000 + 59_000;
        let held = states.iter().find(|s| s.state == "online" && s.buses.is_empty()).expect("the charge held");
        assert!(held.start_ms.abs_diff(last) < 1_000, "{shape:?}");
        // the car's 61 min and 15 min of slack, not the 2 h at most
        assert_eq!(held.end_ms, Some(last + 76 * 60_000), "{shape:?}");
        let asleep = states.iter().find(|s| s.state == "asleep").expect("then asleep");
        assert_eq!((asleep.start_ms, asleep.end_ms), (last + 76 * 60_000, Some(wake + 10)), "{shape:?}");
    });
}

/// Six minutes of an AC charge with 61 min to go, the car's charge frames stopping 20 s into the last log (closed
/// quiet) and its buses' last frame at 50 s; the Tesla API's samples made by `api` in between, at 30 to 45 s (each
/// second its own: SMO sent nothing then); the car wakes 5 h later, done. The states, and the second of the buses'
/// last frame.
async fn quiet_after(api: impl Fn(u64) -> Sample) -> (Vec<query::timeline::StateItem>, u64) {
    let k = kit();
    for i in 0..6 {
        let c = Charge { quiet: i == 5, upto: if i == 5 { 20 } else { 60 }, ..Charge::new(7.1, 61.0, T0) };
        let (name, log, side) = minute(i, &c);
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
    }
    let wake = T0 + 5 * 3_600_000;
    let c = Charge { status: 0.0, amps: 0.5, ..Charge::new(0.0, 0.0, wake - 6 * 60_000) };
    let (name, log, side) = minute(6, &c);
    upload(&k, &name, &log).await;
    upload(&k, &format!("{name}.json"), &side).await;
    k.engine.idle().await;
    let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
    let last = T0 + 5 * 60_000 + 50_000;
    k.engine.api_points(car, (30..=45).step_by(5).map(|s| api(last - 50_000 + s * 1000)).collect(), Vec::new());
    k.engine.idle().await;
    assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    (query::timeline::states(&k.engine, car, &Period::all(), &Paging::first(50)).unwrap().body.items, last)
}

#[test]
fn a_charge_status_of_charging_alone_holds_a_charge_across_a_quiet_gap_once_stored() {
    rt().block_on(async {
        // the API says only its status word and its time to full: no charging flag, no power
        let (states, last) = quiet_after(|t| Sample {
            t_ms: t,
            extra: model::SampleExtra {
                charge_status: Some("charging".into()),
                time_to_full_min: Some(45.0),
                ..Default::default()
            },
            ..Sample::default()
        })
        .await;
        let shape: Vec<(&str, u64, Option<u64>, usize)> =
            states.iter().map(|s| (s.state, s.start_ms, s.end_ms, s.buses.len())).collect();
        let held = states.iter().find(|s| s.state == "online" && s.buses.is_empty()).expect("the charge held");
        assert!(held.start_ms.abs_diff(last) < 1_000, "{shape:?}");
        // the last word, at 45 s: its 45 min and 15 min of slack (not the car's 61 min from 20 s)
        assert_eq!(held.end_ms, Some(last - 5_000 + 60 * 60_000), "{shape:?}");
    });
}

#[test]
fn a_charge_status_of_complete_just_before_the_quiet_ends_the_charge_there_once_stored() {
    rt().block_on(async {
        let (states, last) = quiet_after(|t| Sample {
            t_ms: t,
            extra: model::SampleExtra { charge_status: Some("complete".into()), ..Default::default() },
            ..Sample::default()
        })
        .await;
        let shape: Vec<(&str, u64, Option<u64>, usize)> =
            states.iter().map(|s| (s.state, s.start_ms, s.end_ms, s.buses.len())).collect();
        // no charge goes on past the buses' last frame: the car sleeps from there until it wakes
        assert!(!states.iter().any(|s| s.state == "online" && s.buses.is_empty()), "{shape:?}");
        let asleep = states.iter().find(|s| s.state == "asleep").expect("asleep");
        assert!(asleep.start_ms.abs_diff(last) < 1_000, "{shape:?}");
        assert_eq!(asleep.end_ms, Some(T0 + 5 * 3_600_000 + 10), "{shape:?}");
    });
}

/// Six minutes of an AC charge with 61 min to go from `t0`, the last log closed quiet and nothing after it: the Now.
async fn quiet_charge(t0: u64) -> NowView {
    let k = kit();
    for i in 0..6 {
        let c = Charge { quiet: i == 5, ..Charge::new(7.1, 61.0, t0) };
        let (name, log, side) = minute(i, &c);
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
    }
    k.engine.idle().await;
    assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
    tokio::task::block_in_place(|| query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept))
        .unwrap()
}

#[test]
fn a_quiet_charge_whose_last_sign_ran_out_has_no_charge_figures_once_its_word_is_asleep() {
    rt().block_on(async {
        // the buses went quiet charging in January: the car's 61 min and the slack ran out long ago, so the card says
        // asleep, and none of the charge's figures stands (the newest sample still says it charges)
        let now = quiet_charge(T0).await;
        assert_eq!(now.state, "asleep");
        let c = json(&now.charge);
        for k in ["added_kwh", "to_full_kwh", "to_full_min", "finish_ms", "target_pct", "to_full_basis"] {
            assert!(c[k].is_null(), "{k}: {c}");
        }
        // within the car's time to full and slack: charging, with its figures
        let now = quiet_charge(lately()).await;
        assert_eq!(now.state, "charging");
        let c = json(&now.charge);
        for k in ["added_kwh", "to_full_kwh", "to_full_min", "finish_ms"] {
            assert!(!c[k].is_null(), "{k}: {c}");
        }
    });
}

#[test]
fn a_newer_charge_limit_from_the_tesla_api_beats_an_older_one_on_can_when_judging_past_the_limit() {
    use tesla::Sink as _;
    rt().block_on(async {
        // the car's screen says 92 % and its CAN limit of 90 % is from minutes ago; the Tesla API says since that the
        // limit is 95 %: the car charges to its limit, not to full
        let c = Charge { soc: 92.0, ..Charge::new(65535.0, 0.0, lately()) };
        let (k, now) = can_charge(c).await;
        assert_eq!(json(&now.charge)["target_pct"], 100.0, "the CAN limit alone: past it");
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let fixture = serde_json::json!({"charge_state": {"charge_limit_soc": 95, "charging_state": "Charging"}});
        engine::TeslaSink::new(k.engine.clone()).meta(car, &tesla::convert::reading(&fixture, wall_ms()).meta).unwrap();
        k.engine.idle().await;
        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        let c = json(&now.charge);
        assert_ne!(c["target_pct"], 100.0, "{c}");
        // an API limit older than the CAN one does not beat it
        let (k, _) = can_charge(Charge { soc: 92.0, ..Charge::new(65535.0, 0.0, lately()) }).await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        engine::TeslaSink::new(k.engine.clone())
            .meta(car, &tesla::convert::reading(&fixture, lately() - 60_000).meta)
            .unwrap();
        k.engine.idle().await;
        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        assert_eq!(json(&now.charge)["target_pct"], 100.0, "{}", json(&now.charge));
    });
}

/// A charge on the CAN bus (no speed, no gear there), and then the local TeslaMate's newest values: `api`.
async fn charging_then(api: Sample) -> serde_json::Value {
    let (k, _) = can_charge(Charge::new(10.0, 30.0, lately())).await;
    let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
    k.engine.feed_points(Input::TeslamateLocal, car, vec![Sample { t_ms: wall_ms() / 1000 * 1000, ..api }], Vec::new());
    k.engine.idle().await;
    json(
        &tokio::task::block_in_place(|| query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept))
            .unwrap(),
    )
}

/// TeslaMate's values of a car plugged in and charging at 48 A, with the last speed it sent (a km/h or two, from
/// creeping into the spot) carried with a new time.
fn plugged_in(gear: Option<model::Gear>, speed_kmh: f64) -> Sample {
    Sample {
        gear,
        speed_kmh: Some(speed_kmh),
        charging: Some(true),
        charger_voltage_v: Some(240.0),
        charger_current_a: Some(48.0),
        charge_power_kw: Some(11.5),
        battery_power_kw: Some(-11.0),
        ..Sample::default()
    }
}

#[test]
fn a_car_in_park_plugged_in_and_charging_is_charging_not_driving_whatever_small_speed_an_input_carries() {
    rt().block_on(async {
        let now = charging_then(plugged_in(Some(model::Gear::P), 2.0)).await;
        assert_eq!(now["state"], "charging", "{now}");
        assert_eq!(now["driving"], false, "{now}");
        assert!(now["drive"].is_null(), "{now}");
        // the charge's power stays (it went with a car taken to be driving)
        assert_eq!(now["charge"]["power_kw"]["value"], 11.5, "{now}");
        // and the state's start is no later than the Now (a negative time in it shown as "this drive -18 s")
        assert!(now["since_ms"].as_u64().unwrap() <= now["at_ms"].as_u64().unwrap(), "{now}");
    });
}

#[test]
fn a_charging_car_with_no_gear_known_is_charging_though_an_input_says_one_mph() {
    rt().block_on(async {
        // (TeslaFi's whole mph: 1 mph is 1.6 km/h)
        let now = charging_then(plugged_in(None, 1.609_344)).await;
        assert_eq!(now["state"], "charging", "{now}");
        assert_eq!(now["driving"], false, "{now}");
    });
}

#[test]
fn a_car_in_drive_is_driving_though_an_old_charge_says_charging() {
    rt().block_on(async {
        let now =
            charging_then(Sample { gear: Some(model::Gear::D), speed_kmh: Some(40.0), ..Sample::default() }).await;
        assert_eq!(now["state"], "driving", "{now}");
    });
}
