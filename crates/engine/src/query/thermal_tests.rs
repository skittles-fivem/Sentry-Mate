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
    assert_eq!(json(&v)["live"], json!({ "state": "stopped", "age_ms": null, "asleep": [] }));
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
    assert_eq!(v["values"]["suction_kpa"], json!({ "value": 412.5, "at_ms": t - 700, "live": false }));
    assert_eq!(
        v["values"]["liquid_c"],
        json!({ "value": 48.4, "at_ms": t - 400, "live": false }),
        "to the tenth, as the Now's"
    );
    assert_eq!(v["values"]["compressor_on"], json!({ "value": true, "at_ms": t - 100, "live": false }));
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
    assert_eq!(v["values"]["rear_inverter_c"], json!({ "value": 21.0, "at_ms": t, "live": false }), "just within");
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
    let t = now_ms() - 13_000;
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    assert!(e.live_can_frames(car, &[octovalve(t, 125), compressor(t, 100)]));
    store(&e, car, t + 900, &[("octovalve_deg", Some(125.0), t + 900)]);
    for s in 1..=10 {
        assert!(e.live_can_frames(car, &[compressor(t + s * 1_000, 100)]));
    }
    let at = |e: &Engine| thermal_view(e, car).unwrap().values["octovalve_deg"].as_ref().map(|v| v.at_ms);
    assert_eq!(at(&e), Some(t + 900), "still within its hold");
    assert!(e.live_can_frames(car, &[compressor(t + 10_500, 100)]));
    assert_eq!(at(&e), None, "the car no longer sends it");
    assert!(thermal_view(&e, car).unwrap().values["compressor_on"].is_some());
    assert!(e.live_can_frames(car, &[octovalve(t + 11_000, 95)]));
    assert_eq!(at(&e), Some(t + 11_000), "and sends it again");
}

/// Where the cabin's air blows, in the API's words: from the live stream, gone once its message stops, and nowhere
/// while the climate is off, whatever the car still says of before.
#[test]
fn the_cabins_air_is_live_and_nowhere_while_the_climate_is_off() {
    let (_dir, e, car) = kit();
    let t = now_ms() - 60_000;
    e.set_live_now_cars([car]);
    let asked = e.live_can_open(car).unwrap();
    assert!(asked.contains(&(0x243, true)) && asked.contains(&(0x2F3, false)));
    let air = |t: u64, way: u64, fan: u64, power: u64| {
        frame(t, 0x243, bytes(0, &[(16, 8_191), (41, way), (44, fan), (51, power)]))
    };
    let defog = |t: u64, asked: u64| {
        let mut f = frame(t, 0x2F3, bytes(13, &[(24, asked)]));
        f.len = 5;
        f
    };
    let says = |e: &Engine| {
        let v = json(&thermal_view(e, car).unwrap());
        ["climate_on", "cabin_air", "cabin_fan_level", "defrost"].map(|n| v["values"][n]["value"].clone())
    };
    assert!(e.live_can_frames(car, &[air(t, 6, 7, 1), defog(t, 2)]));
    assert_eq!(says(&e), [json!(true), json!("windshield_vents"), json!(7.0), json!("defrost")]);
    assert!(e.live_can_frames(car, &[air(t + 1_000, 1, 10, 0), defog(t + 1_000, 0)]));
    assert_eq!(says(&e), [json!(false), json!("none"), json!(0.0), json!("off")]);
    // a page that is not the first says nothing
    assert!(e.live_can_frames(car, &[frame(t + 2_000, 0x243, bytes(4, &[(41, 4), (44, 9), (51, 1)]))]));
    assert_eq!(says(&e)[1], json!("none"));
    assert!(e.live_can_frames(car, &[air(t + 3_000, 2, 11, 1), defog(t + 3_000, 3)]));
    assert_eq!(says(&e), [json!(true), json!("vents"), Value::Null, Value::Null]);
    for s in 4..=14 {
        assert!(e.live_can_frames(car, &[compressor(t + s * 1_000, 100)]));
        assert_eq!(says(&e)[1].is_null(), s > 13, "{s} s");
    }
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
    for s in 1..=15 {
        assert!(e.live_can_frames(car, &[compressor(t + s * 1_000, 100)]));
        assert_eq!(has(&e), Some(ThermalWord::Number(41.0)), "{s} s");
    }
    assert!(e.live_can_frames(car, &[compressor(t + 15_500, 100)]));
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
    // twelve seconds without a frame: the first message after it does not say the others stopped
    assert!(e.live_can_frames(car, &[compressor(t + 12_000, 100)]));
    assert!(has(&e));
    assert!(e.live_can_frames(car, &[compressor(t + 14_900, 100)]));
    assert!(has(&e));
    for ms in [17_800, 20_700, 22_100] {
        assert!(e.live_can_frames(car, &[compressor(t + ms, 100)]));
    }
    assert!(!has(&e), "not sent again within its hold after the pause");
    assert!(e.live_can_frames(car, &[octovalve(t + 22_200, 125)]));
    assert!(has(&e));
    // past the Overview's fresh window nothing is held
    assert!(e.live_can_frames(car, &[compressor(t + 45_000, 100)]));
    assert!(!has(&e));
}

/// A part that stopped sending before the stream paused: the pause does not bring its old reading back, only a new
/// frame does. One still held when the pause began is kept through it.
#[test]
fn a_reading_that_ran_out_before_a_short_pause_stays_none_after_it() {
    let (_dir, e, car) = kit();
    let t = now_ms() - 90_000;
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    let has = |e: &Engine, n: &str| thermal_view(e, car).unwrap().values[n].is_some();
    assert!(e.live_can_frames(car, &[octovalve(t, 125), compressor(t, 100)]));
    for s in 1..=11 {
        assert!(e.live_can_frames(car, &[compressor(t + s * 1_000, 100)]));
    }
    assert!(!has(&e, "octovalve_deg"), "its hold ran out");
    // the stream pauses for four seconds, twice; the compressor's reading was held when each pause began
    for s in [15, 19] {
        assert!(e.live_can_frames(car, &[frame(t + s * 1_000, 0x2A4, [0; 8])]));
        assert_eq!((has(&e, "octovalve_deg"), has(&e, "compressor_on")), (false, true), "{s} s");
    }
    assert!(e.live_can_frames(car, &[octovalve(t + 19_500, 125)]));
    assert!(has(&e, "octovalve_deg"), "sent again");
}

/// The same of the 12 V battery's cells.
#[test]
fn cells_that_ran_out_before_a_short_pause_stay_none_after_it() {
    let (_dir, e, car) = kit();
    let t = now_ms() - 90_000;
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    let frames: Vec<_> = (0..13).flat_map(|n| half_second(t + n * 500, n)).collect();
    assert!(e.live_can_frames(car, &frames));
    let cell = |e: &Engine| e.live_can_now(car).unwrap().lv.get("lv_cell1_v").map(|(v, _)| v);
    assert_eq!(cell(&e), Some(3.942));
    for s in 7..=37 {
        assert!(e.live_can_frames(car, &[compressor(t + s * 1_000, 100)]));
    }
    assert_eq!(cell(&e), None, "its hold ran out");
    assert!(e.live_can_frames(car, &[compressor(t + 41_000, 100)]));
    assert_eq!(cell(&e), None, "a pause of four seconds");
    let again: Vec<_> = (0..13).flat_map(|n| half_second(t + 42_000 + n * 500, n)).collect();
    assert!(e.live_can_frames(car, &again));
    assert_eq!(cell(&e), Some(3.942));
}

/// Its bus sleeps while the rest of the car sends: said only once the stream has been up for the reading's hold, and
/// only of a car that sent it before, on the stream or in a log.
#[test]
fn the_autopilot_computer_is_asleep_once_its_bus_is_quiet_on_a_live_stream() {
    let (_dir, e, car) = kit();
    let _rt = runtime(&e);
    let t = now_ms() - 200_000;
    let chip = |t: u64, raw: u8| {
        let mut f = frame(t, 0x3FC, [raw, 0, 0, 0, 0, 0, 0, 0]);
        f.bus = 1;
        f
    };
    let sends = |e: &Engine, from_s: u64, to_s: u64| {
        for s in from_s..=to_s {
            assert!(e.live_can_frames(car, &[compressor(t + s * 1_000, 100)]));
        }
    };
    let says = |e: &Engine| {
        let v = thermal_view(e, car).unwrap();
        (v.live.asleep, v.values["autopilot_c"].as_ref().map(|v| v.live))
    };
    let asleep = vec!["autopilot_c"];
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    sends(&e, 0, 20);
    assert_eq!(says(&e), (vec![], None), "never sent");
    // a log has one: its bus has been quiet for longer than the hold
    store(&e, car, t - 60_000, &[("autopilot_c", Some(35.0), t - 60_000)]);
    assert_eq!(says(&e), (asleep.clone(), Some(false)));
    // awake, then quiet again, and through a short pause of the stream
    assert!(e.live_can_frames(car, &[chip(t + 21_000, 128 + 41)]));
    assert_eq!(says(&e), (vec![], Some(true)));
    sends(&e, 22, 36);
    assert_eq!(says(&e), (vec![], Some(true)), "still held");
    sends(&e, 37, 37);
    assert_eq!(says(&e), (asleep.clone(), None));
    sends(&e, 41, 41);
    assert_eq!(says(&e), (asleep.clone(), None));
    // its frame without a temperature: none, but awake
    assert!(e.live_can_frames(car, &[chip(t + 42_000, 0)]));
    assert_eq!(says(&e), (vec![], None));
    // the stream comes again after a long pause: not known for the first 15 s
    sends(&e, 80, 95);
    assert_eq!(says(&e), (vec![], Some(false)), "the log's, meanwhile");
    sends(&e, 96, 96);
    assert_eq!(says(&e), (asleep, Some(false)));
    // switched off on the Overview: nothing of the stream is said
    e.set_live_now_cars([]);
    assert_eq!(says(&e).0, Vec::<&str>::new());
}

/// The stream stopped: its last word stays with its own time, no longer live, until a log has a newer one. An older
/// log never takes its place.
#[test]
fn a_stopped_streams_last_word_stays_until_a_log_has_a_newer_one() {
    let (_dir, e, car) =
        crate::live_can::tests::kit_with(crate::Options { live_now_fresh_ms: 50, ..crate::Options::default() });
    let _rt = runtime(&e);
    let t = now_ms();
    store(&e, car, t - 60_000, &[("compressor_on", Some(0.0), t - 60_000), ("dcdc_c", Some(18.0), t - 60_000)]);
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    assert!(e.live_can_frames(car, &[compressor(t, 100)]));
    std::thread::sleep(std::time::Duration::from_millis(120));
    let v = json(&thermal_view(&e, car).unwrap());
    assert_eq!((&v["live"]["state"], &v["at_ms"]), (&json!("stopped"), &json!(t)));
    assert!(v["live"]["age_ms"].as_u64().unwrap() > 50);
    assert_eq!(v["values"]["compressor_on"], json!({ "value": true, "at_ms": t, "live": false }));
    assert_eq!(v["values"]["dcdc_c"], json!({ "value": 18.0, "at_ms": t - 60_000, "live": false }));
    store(&e, car, t + 1_000, &[("compressor_on", Some(0.0), t + 900)]);
    let v = json(&thermal_view(&e, car).unwrap());
    assert_eq!(v["values"]["compressor_on"], json!({ "value": false, "at_ms": t + 900, "live": false }));
    // with the switch off nothing of the stream is here, stopped or not
    e.set_live_now_cars([]);
    let v = json(&thermal_view(&e, car).unwrap());
    assert_eq!(
        (&v["live"], &v["at_ms"]),
        (&json!({ "state": "stopped", "age_ms": null, "asleep": [] }), &json!(t + 1_000))
    );
}

fn bytes(page: u64, fields: &[(u32, u64)]) -> [u8; 8] {
    fields.iter().fold(page, |v, (start, raw)| v | raw << start).to_le_bytes()
}

/// What an awake car sends in the half second from `t_ms`, as its bridge streams it: the slow messages on their own
/// beat. `n`: the number of the half second.
fn half_second(t_ms: u64, n: u64) -> Vec<logfmt::Frame> {
    let f = |ms: u64, id: u32, b: [u8; 8]| frame(t_ms + ms, id, b);
    let mut v = vec![
        f(0, 0x2BF, bytes(2, &[(48, 100), (56, 27)])),
        f(10, 0x2BF, bytes(6, &[(8, 41), (24, 20), (32, 0), (40, 200), (48, 199)])),
        octovalve(t_ms + 20, 95),
        compressor(t_ms + 30, 280),
        f(40, 0x395, bytes(9, &[(16, 50), (24, 70)])),
        f(50, 0x396, bytes(1, &[(16, 20), (24, 52)])),
        f(60, 0x261, bytes(1, &[(32, 2_884)])),
        f(70, 0x261, bytes(2, &[(3, 1_580)])),
        f(80, 0x677, bytes(1, &[(8, 15_770), (24, 3_951), (40, 3)])),
        f(90, 0x677, bytes(4, &[(24, 3_944), (40, 3_938), (56, 2)])),
        f(100, 0x677, bytes(0, &[(41, 119)])),
    ];
    if n.is_multiple_of(2) {
        v.push(f(200, 0x321, bytes(0, &[(0, 400), (10, 500), (21, 1), (22, 2), (32, 1), (40, 95)])));
        let mut a = f(210, 0x3FC, bytes(128 + 41, &[]));
        a.bus = 1;
        v.push(a);
    }
    if n.is_multiple_of(6) {
        v.push(f(300, 0x73A, bytes(0, &[(8, 3_942), (24, 3_938), (37, 3_951), (50, 3_945)])));
    }
    v
}

/// The values a page shows, without their times; and that each is the live stream's.
fn shown(e: &Engine, car: CarId) -> Vec<(&'static str, ThermalWord)> {
    let v = thermal_view(e, car).unwrap();
    assert_eq!(v.live.state, "live");
    v.values
        .into_iter()
        .filter_map(|(n, v)| v.map(|v| (n, v)))
        .map(|(n, v)| {
            assert!(v.live, "{n}");
            (n, v.value)
        })
        .collect()
}

/// The bridge ends its stream every four minutes and opens the next: up to three seconds without a frame, and one more
/// of each message missed after it. No reading goes or changes, the cells stay, and no flag moves.
#[test]
fn the_bridges_change_over_with_a_missed_frame_blinks_nothing() {
    for lost_ms in [2_000, 2_900, 3_400] {
        let (_dir, e, car) = kit();
        let began = now_ms() - 60_000;
        e.set_live_now_cars([car]);
        assert!(e.live_can_open(car).is_some());
        for n in 0..26 {
            assert!(e.live_can_frames(car, &half_second(began + n * 500, n)));
        }
        let before = shown(&e, car);
        assert_eq!(before.len(), 24, "{before:?}");
        let lv = |e: &Engine| e.live_can_now(car).unwrap().lv.get("lv_cell1_v").map(|(v, _)| v);
        assert_eq!(lv(&e), Some(3.942));
        let again = began + 25 * 500 + 300 + lost_ms;
        // the first frames of the new stream are of the quick messages alone
        for n in 0..6 {
            let quick: Vec<_> = half_second(again + n * 250, 1).into_iter().filter(|f| f.id == 0x2A1).collect();
            assert!(e.live_can_frames(car, &quick));
            assert_eq!((shown(&e, car), lv(&e)), (before.clone(), Some(3.942)), "{lost_ms} ms lost, batch {n}");
        }
        for n in 0..40 {
            assert!(e.live_can_frames(car, &half_second(again + 1_500 + n * 500, n)));
            assert_eq!((shown(&e, car), lv(&e)), (before.clone(), Some(3.942)), "{lost_ms} ms lost, half second {n}");
        }
    }
}

/// A bridge that begins its next stream with the newest frame of each message and page again, with their own times, up
/// to 10 s old: nothing goes back, nothing counts twice.
#[test]
fn frames_a_new_stream_sends_again_change_nothing() {
    let (_dir, e, car) = kit();
    let t = now_ms() - 40_000;
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    let fluids = |t: u64, washer: u64| {
        frame(t, 0x321, bytes(0, &[(0, 400), (10, 500), (21, 1), (22, 2), (32, washer), (40, 95)]))
    };
    let zero = |t: u64| frame(t, 0x315, bytes(1, &[(16, 40)]));
    let mut sent = vec![
        fluids(t, 2),
        fluids(t + 1_000, 2),
        octovalve(t + 1_500, 95),
        // a washer flag that just began to say Low, and an inverter's first frame after a wake
        fluids(t + 2_000, 1),
        zero(t + 2_100),
        compressor(t + 2_200, 280),
    ];
    assert!(e.live_can_frames(car, &sent));
    let (before, now_before) = (thermal_view(&e, car).unwrap(), e.live_can_now(car).unwrap());
    assert_eq!(before.values["washer_fluid_ok"].as_ref().unwrap().value, ThermalWord::Flag(true));
    assert!(before.values["rear_inverter_c"].is_none());
    // sent again three times over, the older ones after the newer
    sent.reverse();
    for _ in 0..3 {
        assert!(e.live_can_frames(car, &sent));
        assert_eq!(thermal_view(&e, car).unwrap().values, before.values);
    }
    let now_after = e.live_can_now(car).unwrap();
    assert_eq!((now_after.sample, now_after.frames), (now_before.sample, now_before.frames));
    // a new view (the server restarted) takes them, each with its own time, and the hold counts from that
    e.live_can_close(car);
    assert!(e.live_can_open(car).is_some());
    assert!(e.live_can_frames(car, &[octovalve(t + 10_000, 125), compressor(t + 19_000, 280)]));
    let octo = |e: &Engine| thermal_view(e, car).unwrap().values["octovalve_deg"].as_ref().map(|v| v.at_ms);
    assert_eq!(octo(&e), Some(t + 10_000));
    assert!(e.live_can_frames(car, &[compressor(t + 20_100, 280)]));
    assert_eq!(octo(&e), None);
}

/// The fluids' frames come up to nine seconds apart: they outlast that, the rest does not wait so long.
#[test]
fn the_fluids_and_the_oil_are_held_as_long_as_their_frames_may_stay_away() {
    let (_dir, e, car) = kit();
    let t = now_ms() - 60_000;
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    let mut first = half_second(t, 0);
    first.extend(half_second(t + 1_000, 2));
    assert!(e.live_can_frames(car, &first));
    let has = |e: &Engine, n: &str| thermal_view(e, car).unwrap().values[n].is_some();
    for s in 2..=20 {
        assert!(e.live_can_frames(car, &[compressor(t + s * 1_000, 100)]));
        assert_eq!(has(&e, "rear_oil_c") && has(&e, "front_oil_flow_lpm"), s <= 11, "{s} s");
        assert_eq!(has(&e, "coolant_ok") && has(&e, "outside_c"), s <= 16, "{s} s");
    }
}

/// The 12 V battery's cells in the Now: from a log, from the stream over it, and none when the rules fail or the
/// car's newer data leaves them behind. The 12 V figure itself is as it was.
#[test]
fn the_now_has_the_low_voltage_cells_all_or_nothing() {
    use crate::query::now::shown_view;
    let (_dir, e, car) = kit();
    let _rt = runtime(&e);
    let t = now_ms() - 90_000;
    let cells = |e: &Engine| serde_json::to_value(shown_view(e, car).unwrap()).unwrap()["lv_cells"].clone();
    assert!(cells(&e).is_null(), "a car that never sent them");
    let log = |at: u64, v: Option<f64>| -> Vec<(&str, Option<f64>, u64)> {
        timeline::lv_cells::LV_NAMES
            .iter()
            .map(|n| (*n, v.map(|v| if n.ends_with("_c") { 7.5 } else { v }), at))
            .collect()
    };
    store(&e, car, t, &log(t - 2_000, Some(3.9)));
    let want = json!({ "at_ms": t - 2_000, "live": false, "v": [3.9, 3.9, 3.9, 3.9], "imbalance_v": 3.9, "temp_c": 7.5, "target_v": 3.9 });
    assert_eq!(cells(&e), want);
    // they are no readings of the Thermal page's
    assert!(thermal_view(&e, car).unwrap().values.keys().all(|n| !n.starts_with("lv_")));
    // the stream: nothing of it until three cell frames agreed, then its own, whole
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    for n in 0..12 {
        assert!(e.live_can_frames(car, &half_second(t + 10_000 + n * 500, n)));
        assert_eq!(cells(&e), want, "{n}");
    }
    assert!(e.live_can_frames(car, &half_second(t + 16_000, 12)));
    assert_eq!(
        cells(&e),
        json!({ "at_ms": t + 16_300, "live": true, "v": [3.942, 3.938, 3.951, 3.945], "imbalance_v": 0.013, "temp_c": 9.5, "target_v": 15.8 })
    );
    assert_eq!(shown_view(&e, car).unwrap().lv_v.unwrap().value, 15.7);
    // not sent again: held for half a minute
    for s in 1..=32 {
        assert!(e.live_can_frames(car, &[compressor(t + 16_000 + s * 1_000, 100)]));
        assert_eq!(cells(&e).is_null(), s > 30, "{s} s");
    }
    // back with the next three; a newer log that says they do not agree is none
    for n in 0..13 {
        assert!(e.live_can_frames(car, &half_second(t + 50_000 + n * 500, n)));
    }
    assert_eq!(cells(&e)["live"], json!(true));
    store(&e, car, t + 60_000, &log(t + 60_000, None));
    assert!(cells(&e).is_null());
    // the stream off, and the car's newer data five minutes on: a log's are no longer the car's
    e.live_can_close(car);
    store(&e, car, t + 70_000, &log(t + 70_000, Some(3.8)));
    assert!(cells(&e).is_object());
    store(&e, car, t + 70_000 + 300_001, &[("dcdc_c", Some(19.0), t + 70_000 + 300_001)]);
    assert!(cells(&e).is_null());
}

/// The stream stopped: the cells' last word stays, no longer live.
#[test]
fn a_stopped_streams_low_voltage_cells_stay_and_are_not_live() {
    let (_dir, e, car) =
        crate::live_can::tests::kit_with(crate::Options { live_now_fresh_ms: 400, ..crate::Options::default() });
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    let t = now_ms() - 10_000;
    let frames: Vec<_> = (0..13).flat_map(|n| half_second(t + n * 500, n)).collect();
    assert!(e.live_can_frames(car, &frames));
    std::thread::sleep(std::time::Duration::from_millis(500));
    let n = crate::query::now::shown_view(&e, car).unwrap();
    assert_eq!(n.live.unwrap().state, "stopped");
    let c = n.lv_cells.unwrap();
    assert_eq!((c.live, c.at_ms, c.v[0]), (false, t + 6_300, 3.942));
}

/// A car without the cell message (a lead-acid battery, or one not known): its 12 V figure and nothing more.
#[test]
fn a_car_without_the_cell_message_has_its_plain_12_v() {
    let (_dir, e, car) = kit();
    e.set_live_now_cars([car]);
    assert!(e.live_can_open(car).is_some());
    let t = now_ms() - 30_000;
    for n in 0..40 {
        let frames: Vec<_> = half_second(t + n * 500, n).into_iter().filter(|f| f.id != 0x73A).collect();
        assert!(e.live_can_frames(car, &frames));
    }
    let n = crate::query::now::shown_view(&e, car).unwrap();
    assert!(n.lv_v.is_some() && n.lv_cells.is_none());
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
/// any car's history stale. The messages only they read are in no set: one put there would rebuild every car's
/// history ([`crate::full::derived_version`] has a digest of the sets).
#[test]
fn the_thermal_readings_are_in_no_dbc_set() {
    for p in [dbc::Profile::Tesla3Y, dbc::Profile::TeslaSxLegacy] {
        for id in [0x3FC, 0x677, 0x73A] {
            assert!(!p.dbc().messages.contains_key(&id), "{id:x} in {}", p.name());
        }
    }
}

/// The demo server (ui/devserver) and the page are tested on the names and kinds of
/// ui/devserver/tests/thermal_shape.json: they are these.
#[test]
fn the_demo_servers_readings_have_these_names_and_kinds() {
    use timeline::thermal::{THERMAL_NAMES, ThermalKind, thermal_kind};
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/devserver/tests/thermal_shape.json");
    let shape: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let kind = |name: &str| match thermal_kind(name) {
        ThermalKind::Number => "number",
        ThermalKind::Flag | ThermalKind::Switch(..) => "switch",
        ThermalKind::Word(_) => "word",
    };
    let ours: serde_json::Map<String, Value> = THERMAL_NAMES.iter().map(|&n| (n.to_string(), json!(kind(n)))).collect();
    assert_eq!(Value::Object(ours), shape["values"]);
}
