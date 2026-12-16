//! The thermal readings as `/cars/{car}/thermal` gives them ([`super::thermal::thermal_view`]): the stored ones, the
//! live stream's over them, and when neither is the car's current one. Made-up frames.

#![allow(clippy::unwrap_used)]

use super::thermal::{ThermalView, ThermalWord, thermal_view};
use crate::live_can::tests::kit;
use crate::{Engine, now_ms};
use model::{CarId, Input, Sample, Thermal};
use serde_json::{Value, json};

/// A log's last sample at `t_ms` with these readings `(name, value, sent at)`.
fn sample(t_ms: u64, readings: &[(&str, Option<f64>, u64)]) -> Sample {
    let mut th = Thermal::default();
    for (name, v, t) in readings {
        th.set(name, *v, *t);
    }
    let mut s = Sample { t_ms, outside_temp_c: Some(5.0), ..Sample::default() };
    s.extra.thermal = Some(Box::new(th));
    s
}

fn store(e: &Engine, car: CarId, t_ms: u64, readings: &[(&str, Option<f64>, u64)]) {
    e.note_now_live(car, &[sample(t_ms, readings)], Input::Smo).unwrap();
}

fn runtime(e: &Engine) -> tokio::runtime::Runtime {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    *crate::lock(&e.inner.handle) = Some(rt.handle().clone());
    rt
}

fn json(v: &ThermalView) -> Value {
    serde_json::to_value(v).unwrap()
}

fn frame(t_ms: u64, id: u32, bytes: [u8; 8]) -> logfmt::Frame {
    let mut data = [0u8; 64];
    data[..8].copy_from_slice(&bytes);
    logfmt::Frame { time_us: t_ms * 1000, bus: 0, id, extended: false, len: 8, data }
}

/// The compressor asked for `raw` (0x2A1), and the octovalve at `deg` (0x2C1 page 2).
fn compressor(t_ms: u64, raw: u16) -> logfmt::Frame {
    let [a, b] = raw.to_le_bytes();
    frame(t_ms, 0x2A1, [a, b, 0, 0, 0, 0, 0, 0])
}

fn octovalve(t_ms: u64, deg: u8) -> logfmt::Frame {
    frame(t_ms, 0x2C1, [2, 0, deg, 0, 0, 0, 0, 0])
}

#[test]
fn a_car_that_sent_nothing_has_every_reading_null() {
    let (_dir, e, car) = kit();
    let v = thermal_view(&e, car).unwrap();
    assert_eq!(v.at_ms, None);
    assert_eq!(json(&v)["live"], json!({ "state": "stopped", "age_ms": null }));
    assert_eq!(v.values.len(), timeline::thermal::THERMAL_NAMES.len());
    assert!(v.values.values().all(Option::is_none));
    assert!(json(&v)["values"]["fan_rpm"].is_null() && json(&v)["values"].get("autopilot_c").is_some());
    assert!(matches!(thermal_view(&e, car + 1), Err(super::QueryError::NoSuchCar)));
}

#[test]
fn a_logs_readings_are_kept_and_an_older_log_or_reading_never_takes_their_place() {
    let (_dir, e, car) = kit();
    let _rt = runtime(&e);
    let t = now_ms() - 600_000;
    store(
        &e,
        car,
        t,
        &[
            ("suction_kpa", Some(412.5), t - 700),
            ("liquid_c", Some(48.375), t - 400),
            ("compressor_on", Some(280.0), t - 100),
            ("compressor_rpm", Some(3080.0), t - 100),
            ("heat_pump_mode", Some(10.0), t - 200),
            ("lcc_solenoid", Some(2.0), t - 200),
        ],
    );
    let v = json(&thermal_view(&e, car).unwrap());
    assert_eq!(v["at_ms"], json!(t));
    assert_eq!(v["values"]["suction_kpa"], json!({ "value": 412.5, "at_ms": t - 700 }));
    assert_eq!(v["values"]["liquid_c"], json!({ "value": 48.4, "at_ms": t - 400 }), "to the tenth, as the Now's");
    assert_eq!(v["values"]["compressor_on"], json!({ "value": true, "at_ms": t - 100 }));
    assert_eq!(v["values"]["compressor_rpm"]["value"], json!(3080.0));
    assert_eq!(v["values"]["heat_pump_mode"]["value"], json!("cabin_heat_from_coolant"));
    assert_eq!(v["values"]["lcc_solenoid"]["value"], json!(false), "closed");
    assert!(v["values"]["discharge_c"].is_null());
    // an older log's readings change nothing; nor add any (such a log is left out of the Now whole)
    store(&e, car, t - 60_000, &[("suction_kpa", Some(300.0), t - 60_000), ("dcdc_c", Some(18.0), t - 60_500)]);
    let v = json(&thermal_view(&e, car).unwrap());
    assert_eq!((&v["values"]["suction_kpa"]["value"], &v["at_ms"]), (&json!(412.5), &json!(t)));
    assert!(v["values"]["dcdc_c"].is_null());
    // the car says it has none: null, and the older reading does not come back
    store(&e, car, t + 1_000, &[("suction_kpa", None, t + 900)]);
    store(&e, car, t + 2_000, &[("suction_kpa", Some(400.0), t + 100)]);
    assert!(json(&thermal_view(&e, car).unwrap())["values"]["suction_kpa"].is_null());
}

#[test]
fn a_reading_five_minutes_behind_the_cars_newest_data_is_null() {
    let (_dir, e, car) = kit();
    let _rt = runtime(&e);
    let t = now_ms() - 900_000;
    store(&e, car, t, &[("rear_inverter_c", Some(21.0), t), ("dcdc_c", Some(18.0), t)]);
    store(&e, car, t + 300_000, &[("dcdc_c", Some(19.0), t + 300_000)]);
    let v = json(&thermal_view(&e, car).unwrap());
    assert_eq!(v["values"]["rear_inverter_c"], json!({ "value": 21.0, "at_ms": t }), "just within");
    // (newer data of the car with no thermal reading in it counts too)
    e.note_now_live(car, &[Sample { t_ms: t + 300_001, speed_kmh: Some(0.0), ..Sample::default() }], Input::Smo)
        .unwrap();
    let v = json(&thermal_view(&e, car).unwrap());
    assert!(v["values"]["rear_inverter_c"].is_null(), "{v}");
    assert_eq!(v["values"]["dcdc_c"]["value"], json!(19.0));
}

#[test]
fn the_live_stream_is_over_the_stored_readings_while_it_is_live_and_shown() {
    let (_dir, e, car) = kit();
    let _rt = runtime(&e);
    let t = now_ms();
    store(&e, car, t - 30_000, &[("octovalve_deg", Some(5.0), t - 30_000), ("suction_kpa", Some(400.0), t - 30_000)]);
    assert!(e.live_can_open(car).unwrap().contains(&(0x2C1, true)), "the bridge is asked for them");
    assert!(e.live_can_frames(car, &[octovalve(t, 125), compressor(t, 280)]));
    // the switch off: hidden, and none of the stream's values
    let v = thermal_view(&e, car).unwrap();
    assert_eq!((v.live.state, v.live.age_ms.is_some(), v.at_ms), ("hidden", true, Some(t - 30_000)));
    assert_eq!(v.values["octovalve_deg"].as_ref().unwrap().value, ThermalWord::Number(5.0));
    assert!(v.values["compressor_on"].is_none());
    // on: the newer of the two wins
    e.set_live_now_cars([car]);
    let v = thermal_view(&e, car).unwrap();
    assert_eq!((v.live.state, v.at_ms), ("live", Some(t)));
    let octo = v.values["octovalve_deg"].as_ref().unwrap();
    assert_eq!((&octo.value, octo.at_ms), (&ThermalWord::Number(125.0), t));
    assert_eq!(v.values["compressor_rpm"].as_ref().unwrap().value, ThermalWord::Number(3080.0));
    assert_eq!(v.values["suction_kpa"].as_ref().unwrap().at_ms, t - 30_000, "what the stream never sent is stored");
    // a log newer than the stream's frame
    store(&e, car, t + 500, &[("octovalve_deg", Some(65.0), t + 500)]);
    assert_eq!(thermal_view(&e, car).unwrap().values["octovalve_deg"].as_ref().unwrap().at_ms, t + 500);
    // nothing of the stream is stored
    let kept = e.db().entry(car).unwrap().and_then(|x| x.summary.now).unwrap().sample.extra.thermal.unwrap();
    assert_eq!(kept.get("compressor_on"), None);
    // turned off: let go at once
    e.live_can_close(car);
    let v = thermal_view(&e, car).unwrap();
    assert_eq!((v.live.state, v.live.age_ms), ("stopped", None));
    assert!(v.values["compressor_on"].is_none());
}

#[test]
fn a_live_reading_not_repeated_is_gone_though_a_log_still_has_it() {
    let (_dir, e, car) = kit();
    let _rt = runtime(&e);
    let t = now_ms() - 8_000;
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    assert!(e.live_can_frames(car, &[octovalve(t, 125), compressor(t, 100)]));
    store(&e, car, t + 900, &[("octovalve_deg", Some(125.0), t + 900)]);
    for s in 1..=5 {
        assert!(e.live_can_frames(car, &[compressor(t + s * 1_000, 100)]));
    }
    let at = |e: &Engine| thermal_view(e, car).unwrap().values["octovalve_deg"].as_ref().map(|v| v.at_ms);
    assert_eq!(at(&e), Some(t + 900), "still within its hold");
    assert!(e.live_can_frames(car, &[compressor(t + 5_500, 100)]));
    assert_eq!(at(&e), None, "the car no longer sends it");
    assert!(thermal_view(&e, car).unwrap().values["compressor_on"].is_some());
    assert!(e.live_can_frames(car, &[octovalve(t + 6_000, 95)]));
    assert_eq!(at(&e), Some(t + 6_000), "and sends it again");
}

/// The chassis bus's reading through the live stream, held longer: the car sends it more seldom.
#[test]
fn the_autopilot_computers_live_temperature_is_held_over_its_longer_gaps() {
    let (_dir, e, car) = kit();
    let t = now_ms() - 30_000;
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).unwrap().contains(&(0x3FC, false)));
    let mut f = frame(t, 0x3FC, [128 + 41, 0, 0, 0, 0, 0, 0, 0]);
    f.bus = 1;
    assert!(e.live_can_frames(car, &[f]));
    let has = |e: &Engine| thermal_view(e, car).unwrap().values["autopilot_c"].as_ref().map(|v| v.value.clone());
    for s in 1..=12 {
        assert!(e.live_can_frames(car, &[compressor(t + s * 1_000, 100)]));
        assert_eq!(has(&e), Some(ThermalWord::Number(41.0)), "{s} s");
    }
    assert!(e.live_can_frames(car, &[compressor(t + 12_500, 100)]));
    assert_eq!(has(&e), None);
}

#[test]
fn a_short_pause_of_the_stream_keeps_the_readings_until_they_come_again_and_a_long_one_forgets_them() {
    let (_dir, e, car) = kit();
    let t = now_ms() - 60_000;
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    assert!(e.live_can_frames(car, &[octovalve(t, 125), compressor(t, 100)]));
    let has = |e: &Engine| thermal_view(e, car).unwrap().values["octovalve_deg"].is_some();
    // eight seconds without a frame: the first message after it does not say the others stopped
    assert!(e.live_can_frames(car, &[compressor(t + 8_000, 100)]));
    assert!(has(&e));
    assert!(e.live_can_frames(car, &[compressor(t + 10_900, 100)]));
    assert!(has(&e));
    assert!(e.live_can_frames(car, &[compressor(t + 13_100, 100)]));
    assert!(!has(&e), "not sent again within its hold after the pause");
    assert!(e.live_can_frames(car, &[octovalve(t + 13_200, 125)]));
    assert!(has(&e));
    // past the Overview's fresh window nothing is held
    assert!(e.live_can_frames(car, &[compressor(t + 40_000, 100)]));
    assert!(!has(&e));
}

#[test]
fn a_stream_with_no_frame_in_the_fresh_window_is_stopped_and_its_values_are_not_shown() {
    let (_dir, e, car) =
        crate::live_can::tests::kit_with(crate::Options { live_now_fresh_ms: 50, ..crate::Options::default() });
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    assert!(e.live_can_frames(car, &[compressor(now_ms(), 100)]));
    std::thread::sleep(std::time::Duration::from_millis(120));
    let v = thermal_view(&e, car).unwrap();
    assert_eq!(v.live.state, "stopped");
    assert!(v.live.age_ms.unwrap() > 50 && v.values["compressor_on"].is_none());
}

#[test]
fn a_legacy_car_has_every_reading_null() {
    let (_dir, e, car) = kit();
    let _rt = runtime(&e);
    let t = now_ms();
    // (a reading stored before the car was set to the legacy set)
    store(&e, car, t, &[("dcdc_c", Some(18.0), t)]);
    assert!(thermal_view(&e, car).unwrap().values["dcdc_c"].is_some());
    let mut c = e.db().car(car).unwrap().unwrap();
    c.profile_setting = Some(model::CarProfile::TeslaSxLegacy);
    e.db().update_car(c).unwrap();
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    e.live_can_frames(car, &[compressor(now_ms(), 100)]);
    let v = thermal_view(&e, car).unwrap();
    assert!(v.values.values().all(Option::is_none), "{v:?}");
}

/// The readings are in a table apart from the DBC sets and in no stored history: a server with them does not make
/// any car's history stale. This digest of the DBC sets changes only with an edit of theirs, which rebuilds every
/// car's history; when one is meant, put the new one here.
#[test]
fn the_thermal_readings_leave_the_histories_version_as_it_was() {
    let v = crate::full::derived_version();
    assert_eq!(v.rsplit_once(".dbc-").map(|(_, d)| d), Some("fdbaad34"), "{v}");
}
