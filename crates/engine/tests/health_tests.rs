#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The battery health tests through the engine: samples written straight into the database (made-up values: a car
//! on a charger, the load of a test, its charge), the tests found from them, and what `/battery`, the Now, the
//! capacity readings and the timeline say of them, and the Service mode's percentage kept apart.

use engine::query::{self, Paging, Period};
use engine::{Engine, Options};
use model::{CarId, Charge, ChargeKind, Gear, Sample, SampleExtra, Source, Stream};
use serde_json::Value;
use std::sync::Arc;

/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
const STEP: u64 = 10_000;
const H: u64 = 3_600_000;
const NFP: f64 = 78.0;

struct Kit {
    engine: Engine,
    db: db::Db,
    car: CarId,
    _dir: tempfile::TempDir,
    _rt: tokio::runtime::Runtime,
}

fn kit() -> Kit {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(model::Car {
            id: 0,
            name: "Made-up".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: T0,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    let engine = {
        let _in = rt.enter();
        let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
        let engine = Engine::new(db.clone(), store, Options { workers: 2, ..Options::default() });
        engine.start().unwrap();
        engine
    };
    Kit { engine, db, car, _dir: dir, _rt: rt }
}

/// A car on a charger, second by second (ten at a time).
struct Scene {
    t: u64,
    energy: f64,
    nfp: f64,
    out: Vec<Sample>,
}

impl Scene {
    fn new(t: u64, soc: f64) -> Scene {
        Scene { t, energy: soc * 0.75, nfp: NFP, out: Vec::new() }
    }

    fn soc(&self) -> f64 {
        (self.energy / 0.75).clamp(0.0, 100.0)
    }

    /// One step with the pack giving `kw` (negative: taking).
    fn push(&mut self, kw: f64, charging: bool) {
        self.energy -= kw * STEP as f64 / 3_600_000.0;
        self.out.push(Sample {
            t_ms: self.t,
            soc: Some(self.soc()),
            soc_bms: Some(self.soc()),
            energy_remaining_kwh: Some(self.energy),
            battery_power_kw: Some(kw),
            charging: Some(charging),
            charge_kind: charging.then_some(ChargeKind::Ac),
            gear: Some(Gear::P),
            speed_kmh: Some(0.0),
            odometer_km: Some(12_000.0),
            extra: SampleExtra {
                plugged_in: Some(true),
                full_pack_kwh: Some(self.nfp),
                bms_charge_status: Some(if charging { 3 } else { 4 }),
                battery_heating_active: Some(kw > 3.0),
                charge_limit_pct: Some(90.0),
                ..SampleExtra::default()
            },
            ..Sample::default()
        });
        self.t += STEP;
    }

    fn minutes(&mut self, m: u64, kw: f64, charging: bool) {
        for _ in 0..m * 6 {
            self.push(kw, charging);
        }
    }

    fn drain_to(&mut self, soc: f64, kw: f64) {
        while self.soc() > soc {
            self.push(kw, false);
        }
    }

    fn charge_to(&mut self, soc: f64, kw: f64) {
        while self.soc() < soc {
            self.push(-kw, true);
        }
    }
}

fn put(k: &Kit, s: &Scene) -> (u64, u64) {
    let (from, to) = (s.out[0].t_ms, s.t);
    k.db.write_points::<Sample>(k.car, Stream::Smo, from, to, &s.out).unwrap();
    (from, to)
}

fn json<T: serde::Serialize>(v: T) -> Value {
    serde_json::to_value(v).unwrap()
}

/// 30 minutes plugged in and done, the drain from 60 % to the floor, the charge to full, an hour more.
fn a_test_that_ran_through(k: &Kit) -> (u64, u64) {
    let mut s = Scene::new(T0, 60.0);
    s.minutes(30, 0.05, false);
    s.drain_to(5.0, 6.0);
    s.minutes(10, 0.0, false);
    let charge_start = s.t;
    s.charge_to(99.5, 10.0);
    let charge_end = s.t;
    s.nfp = NFP - 1.2; // the pack's full energy as the car reads it after the test
    s.minutes(60, 0.1, false);
    let span = put(k, &s);
    k.db.upsert(
        k.car,
        &[db::StateRow {
            id: span.0,
            span: model::StateSpan {
                car: k.car,
                state: model::State::Online,
                start_ms: span.0,
                end_ms: span.1,
                buses: vec!["can0".into()],
                source: Source::Live,
                inputs: model::Inputs::SMO,
            },
        }],
    )
    .unwrap();
    k.db.upsert(
        k.car,
        &[Charge {
            id: timeline::charge_id(k.car, charge_start),
            car: k.car,
            start_ms: charge_start,
            end_ms: charge_end,
            position: None,
            place: None,
            address: None,
            kind: Some(ChargeKind::Ac),
            energy_added_kwh: Some(70.0),
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: Some(5.0),
            end_soc: Some(99.5),
            start_range_km: None,
            end_range_km: None,
            power_max_kw: Some(10.0),
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: Source::Live,
            inputs: model::Inputs::SMO,
            charger_phases_max: None,
            charger_voltage_max_v: None,
            rules_version: timeline::RULES_VERSION,
        }],
    )
    .unwrap();
    span
}

#[test]
fn a_test_that_ran_through_is_found_and_shown() {
    let k = kit();
    let (from, to) = a_test_that_ran_through(&k);
    k.engine.refresh_health_tests(k.car, from, to).unwrap();

    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    let tests = b["health_tests"].as_array().unwrap();
    assert_eq!(tests.len(), 1, "{b}");
    let t = &tests[0];
    assert_eq!((t["outcome"].as_str(), t["phase"].as_str()), (Some("done"), Some("done")), "{t}");
    assert_eq!(t["detected_by"], "pattern");
    assert_eq!(t["start_ms"], T0 + 30 * 60_000);
    assert!(t["id"].is_string());
    assert_eq!(t["nfp_before_kwh"], NFP);
    assert_eq!(t["nfp_after_kwh"], NFP - 1.2);
    assert_eq!(t["nfp_change_kwh"], -1.2);
    assert!(t["soc_floor_pct"].as_f64().unwrap() <= 5.0 && t["soc_end_pct"].as_f64().unwrap() >= 99.0, "{t}");
    assert!(t["discharged_kwh"].as_f64().unwrap() > 40.0 && t["charged_kwh"].as_f64().unwrap() > 69.0, "{t}");
    assert_eq!(t["service_health_pct"], Value::Null);
    assert_eq!(b["current_test"], Value::Null, "it is over");

    // what the owner reads in the Service mode is kept with the test, and can be taken off
    let id: u64 = t["id"].as_str().unwrap().parse().unwrap();
    let set = query::health_test::set_service(&k.engine, k.car, id, Some(91.26)).unwrap();
    assert_eq!(set["service_health_pct"], 91.3, "to a tenth");
    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    assert_eq!(b["health_tests"][0]["service_health_pct"], 91.3);
    assert!(query::health_test::set_service(&k.engine, k.car, id, Some(101.0)).is_err());
    assert!(query::health_test::set_service(&k.engine, k.car, id + 1, Some(90.0)).is_err(), "no such test");
    // looked for again (a rebuild does it), the tests are the same and what was entered stays
    k.engine.refresh_health_tests(k.car, from, to).unwrap();
    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    assert_eq!(b["health_tests"].as_array().unwrap().len(), 1);
    assert_eq!(b["health_tests"][0]["service_health_pct"], 91.3);
    query::health_test::set_service(&k.engine, k.car, id, None).unwrap();
    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    assert_eq!(b["health_tests"][0]["service_health_pct"], Value::Null);

    // the pack's full energy after it is a capacity reading
    let c = query::battery::capacity(&k.engine, k.car, &Period::default(), Some("charge"), None, &Paging::default())
        .unwrap();
    let c = json(c);
    let items = c["items"].as_array().unwrap();
    let r = items.iter().find(|x| x["method"] == "health_test").unwrap_or_else(|| panic!("{c}"));
    assert_eq!((r["usable_basis"].as_str(), r["full_pack_kwh"].as_f64()), (Some("health_test"), Some(NFP - 1.2)));
    assert_eq!(r["t_ms"], t["end_ms"]);

    // on the timeline: one event for the test, the charge in it still a charge and saying it is the test's
    let q = query::timeline::TimelineQuery { period: Period::new(Some(T0), Some(to + H)), ..Default::default() };
    let rows = json(query::timeline::timeline(&k.engine, k.car, &q, &Paging::default()).unwrap());
    let rows = rows["items"].as_array().unwrap();
    let ev = rows.iter().find(|r| r["kind"] == "health_test").unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(ev["start_ms"], t["start_ms"]);
    assert_eq!(ev["end_ms"], t["end_ms"]);
    assert_eq!(ev["detected_by"], "pattern");
    let segs = ev["flags"]["segments"].as_array().unwrap();
    assert_eq!(segs.iter().map(|s| s["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["discharge", "charge"]);
    let charge = rows.iter().find(|r| r["kind"] == "charge").unwrap();
    assert_eq!(charge["flags"]["health_test"], t["id"], "{charge}");
    // no parked time inside the test: it is the test's
    let (t_start, t_end) = (t["start_ms"].as_u64().unwrap(), t["end_ms"].as_u64().unwrap());
    for p in rows.iter().filter(|r| r["kind"] == "parked") {
        let (a, b) = (p["start_ms"].as_u64().unwrap(), p["end_ms"].as_u64().unwrap_or(u64::MAX));
        assert!(b <= t_start || a >= t_end, "{p}");
    }
    // asked for by its kind, and only that
    let q = query::timeline::TimelineQuery {
        period: Period::new(Some(T0), Some(to + H)),
        kinds: Some("health_test".into()),
        ..Default::default()
    };
    let only = json(query::timeline::timeline(&k.engine, k.car, &q, &Paging::default()).unwrap());
    assert_eq!(only["items"].as_array().unwrap().len(), 1);
}

#[test]
fn a_test_going_on_is_the_current_one_and_a_flag_of_the_now() {
    let k = kit();
    // three hours of the load, ending now
    let now =
        u64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap();
    let mut s = Scene::new(now - 3 * H, 60.0);
    s.minutes(180, 6.0, false);
    let (from, to) = put(&k, &s);
    k.engine.refresh_health_tests(k.car, from, to).unwrap();

    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    let cur = &b["current_test"];
    assert_eq!((cur["outcome"].as_str(), cur["phase"].as_str()), (Some("ongoing"), Some("discharge")), "{b}");
    assert_eq!(cur["end_ms"], Value::Null);
    assert_eq!(b["health_tests"].as_array().unwrap().len(), 1);

    let n = json(query::now::now_view(&k.engine, k.car, engine::query::vehicle::BuildRead::Kept).unwrap());
    let f = &n["flags"]["battery_health_test"];
    assert_eq!(f["value"]["phase"], "discharge", "{n}");
    assert_eq!(f["value"]["start_ms"], cur["start_ms"]);
    assert_eq!(f["value"]["since_ms"], cur["start_ms"]);
    assert!(f["value"]["soc_pct"].as_f64().unwrap() < 40.0);
    assert_eq!(f["at_ms"], cur["last_ms"]);
    assert!(f["value"].get("load_kw").is_some());
    assert_eq!(f["value"]["can_silent_since_ms"], Value::Null, "CAN is current");
    assert!(n["flags"].get("keep_warm").is_some());
    // a timeline event with no end yet
    let q =
        query::timeline::TimelineQuery { period: Period::new(Some(now - 4 * H), Some(now + H)), ..Default::default() };
    k.db.upsert(
        k.car,
        &[db::StateRow {
            id: now - 4 * H,
            span: model::StateSpan {
                car: k.car,
                state: model::State::Online,
                start_ms: now - 4 * H,
                end_ms: now,
                buses: vec!["can0".into()],
                source: Source::Live,
                inputs: model::Inputs::SMO,
            },
        }],
    )
    .unwrap();
    let rows = json(query::timeline::timeline(&k.engine, k.car, &q, &Paging::default()).unwrap());
    let ev = rows["items"].as_array().unwrap().iter().find(|r| r["kind"] == "health_test").unwrap();
    assert_eq!((ev["end_ms"].clone(), ev["flags"]["in_progress"].clone()), (Value::Null, Value::Bool(true)));
}

#[test]
fn an_ordinary_parked_drain_leaves_no_test() {
    let k = kit();
    let mut s = Scene::new(T0, 80.0);
    s.minutes(180, 2.6, false); // climate on, three hours; then unplugged
    for _ in 0..12 {
        s.push(0.0, false);
        let x = s.out.last_mut().unwrap();
        x.extra.plugged_in = Some(false);
    }
    let (from, to) = put(&k, &s);
    k.engine.refresh_health_tests(k.car, from, to).unwrap();
    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    assert_eq!(b["health_tests"], serde_json::json!([]));
    assert_eq!(b["current_test"], Value::Null);
}

#[test]
fn a_test_aborted_by_unplugging_is_kept_with_its_reason() {
    let k = kit();
    let mut s = Scene::new(T0, 40.0);
    s.drain_to(10.0, 6.0);
    for _ in 0..12 {
        s.push(0.0, false);
        s.out.last_mut().unwrap().extra.plugged_in = Some(false);
    }
    let (from, to) = put(&k, &s);
    k.engine.refresh_health_tests(k.car, from, to).unwrap();
    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    let t = &b["health_tests"][0];
    assert_eq!((t["outcome"].as_str(), t["abort_reason"].as_str()), (Some("aborted"), Some("unplugged")), "{b}");
}

#[test]
fn windows_worked_one_after_the_other_find_the_test_a_whole_pass_finds() {
    let k = kit();
    let (from, to) = a_test_that_ran_through(&k);
    k.engine.refresh_health_tests(k.car, from, to).unwrap();
    let whole = json(query::battery::battery(&k.engine, k.car).unwrap())["health_tests"].clone();
    assert_eq!(whole.as_array().unwrap().len(), 1);
    // again from nothing, in windows cut in the discharge and in the charge, oldest first
    let k = kit();
    let (from, to) = a_test_that_ran_through(&k);
    let cuts = [from, from + 5 * H, from + 13 * H, from + 17 * H, to];
    for w in cuts.windows(2) {
        k.engine.refresh_health_tests(k.car, w[0], w[1]).unwrap();
    }
    let parts = json(query::battery::battery(&k.engine, k.car).unwrap())["health_tests"].clone();
    assert_eq!(parts.as_array().unwrap().len(), 1, "{parts}");
    assert_eq!(parts[0]["start_ms"], whole[0]["start_ms"]);
    assert_eq!(parts[0]["outcome"], "done");
    assert_eq!(parts[0]["id"], whole[0]["id"], "the same test keeps its id");
    assert_eq!(parts[0]["nfp_after_kwh"], whole[0]["nfp_after_kwh"]);
}

/// A blip (the charge status CHARGING for a few seconds), two quiet minutes, then the load of a test.
fn blip_then_load(with_blip: bool) -> (Scene, u64) {
    let mut s = Scene::new(T0, 60.0);
    s.minutes(20, 0.05, false);
    let blip = s.t;
    for _ in 0..3 {
        match with_blip {
            true => s.push(-9.0, true),
            false => s.push(0.05, false),
        }
    }
    s.minutes(2, 0.05, false);
    s.drain_to(40.0, 6.0);
    s.minutes(10, 6.0, false);
    (s, blip)
}

#[test]
fn a_window_cut_between_the_blip_and_the_pattern_gives_the_id_of_a_whole_pass() {
    let k = kit();
    let (s, blip) = blip_then_load(true);
    let (from, to) = put(&k, &s);
    k.engine.refresh_health_tests(k.car, from, to).unwrap();
    let whole = json(query::battery::battery(&k.engine, k.car).unwrap())["health_tests"].clone();
    assert_eq!(whole[0]["start_ms"], blip, "{whole}");
    let k = kit();
    let (s, _) = blip_then_load(true);
    let (from, to) = put(&k, &s);
    let cut = blip + 90_000; // after the blip, before the load
    k.engine.refresh_health_tests(k.car, from, cut).unwrap();
    k.engine.refresh_health_tests(k.car, cut, to).unwrap();
    let parts = json(query::battery::battery(&k.engine, k.car).unwrap())["health_tests"].clone();
    assert_eq!(parts.as_array().unwrap().len(), 1, "{parts}");
    assert_eq!(parts[0]["start_ms"], whole[0]["start_ms"]);
    assert_eq!(parts[0]["id"], whole[0]["id"]);
}

#[test]
fn a_drain_that_began_at_the_charge_limit_is_no_test_across_a_window_boundary() {
    let k = kit();
    let mut s = Scene::new(T0, 90.0);
    s.minutes(20, 0.05, false);
    s.drain_to(60.0, 6.0);
    s.minutes(10, 6.0, false);
    let (from, to) = put(&k, &s);
    let cut = s.out.iter().find(|x| x.soc.is_some_and(|v| v <= 75.0)).unwrap().t_ms;
    assert!(cut > from && cut < to);
    k.engine.refresh_health_tests(k.car, from, cut).unwrap();
    k.engine.refresh_health_tests(k.car, cut, to).unwrap();
    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    assert!(b["health_tests"].as_array().unwrap().is_empty(), "{b}");
}

#[test]
fn a_test_is_dropped_when_the_data_it_rests_on_is_replaced_by_data_without_it() {
    let k = kit();
    let (from, to) = a_test_that_ran_through(&k);
    k.engine.refresh_health_tests(k.car, from, to).unwrap();
    assert_eq!(json(query::battery::battery(&k.engine, k.car).unwrap())["health_tests"].as_array().unwrap().len(), 1);
    // the same stretch, now with the car plugged in and at rest
    let mut quiet = Scene::new(from, 60.0);
    quiet.minutes((to - from) / 60_000, 0.05, false);
    quiet.out.retain(|x| x.t_ms < to);
    k.db.write_points::<Sample>(k.car, Stream::Smo, from, to, &quiet.out).unwrap();
    k.engine.refresh_health_tests(k.car, from, to).unwrap();
    assert!(json(query::battery::battery(&k.engine, k.car).unwrap())["health_tests"].as_array().unwrap().is_empty());
}

#[test]
fn the_tesla_api_carries_a_test_on_while_the_can_is_silent() {
    let k = kit();
    // CAN to 30 %, then the API alone (every minute) while the bridge is without power, charging from 12 %, and
    // the CAN again a few minutes into the charge
    let mut can = Scene::new(T0, 60.0);
    can.minutes(2, 0.1, false);
    can.drain_to(30.0, 6.3);
    let silent_from = can.t;
    let mut energy = can.energy;
    let mut api = Vec::new();
    let mut t = silent_from;
    while energy / 0.75 > 12.0 {
        energy -= 6.3 / 60.0;
        api.push(Sample { t_ms: t, soc: Some((energy / 0.75).round()), charging: Some(false), ..Sample::default() });
        t += 60_000;
    }
    for _ in 0..4 {
        energy += 10.0 / 60.0;
        api.push(Sample {
            t_ms: t,
            soc: Some((energy / 0.75).round()),
            charging: Some(true),
            charge_power_kw: Some(10.0),
            ..Sample::default()
        });
        t += 60_000;
    }
    let mut back = Scene::new(t, energy / 0.75);
    back.charge_to(99.5, 10.0);
    back.nfp = NFP - 0.7;
    back.minutes(30, 0.1, false);
    let (from, to) = (can.out[0].t_ms, back.t);
    let mut smo = can.out.clone();
    smo.extend(back.out.clone());
    k.db.write_points::<Sample>(k.car, Stream::Smo, from, to, &smo).unwrap();
    k.db.write_points::<Sample>(k.car, Stream::TeslaApi, silent_from, t, &api).unwrap();
    k.engine.refresh_health_tests(k.car, from, to).unwrap();
    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    let t = &b["health_tests"][0];
    assert_eq!(b["health_tests"].as_array().unwrap().len(), 1, "{b}");
    assert_eq!((t["outcome"].as_str(), t["phase"].as_str()), (Some("done"), Some("done")), "{t}");
    assert!(t["charge_start_ms"].as_u64().unwrap() < t["end_ms"].as_u64().unwrap());
    assert_eq!(t["nfp_after_kwh"], NFP - 0.7);
}

#[test]
fn the_service_percentage_stays_with_a_test_whose_start_is_worked_out_again() {
    let k = kit();
    // first the log without the plug-in blip: the test starts with its load
    let (s, blip) = blip_then_load(false);
    let (from, to) = put(&k, &s);
    k.engine.refresh_health_tests(k.car, from, to).unwrap();
    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    let before = &b["health_tests"][0];
    assert!(before["start_ms"].as_u64().unwrap() > blip);
    let id: u64 = before["id"].as_str().unwrap().parse().unwrap();
    query::health_test::set_service(&k.engine, k.car, id, Some(91.0)).unwrap();
    // the same stretch again, now with the blip in it (a late log): the test starts earlier, with another id
    let (s, _) = blip_then_load(true);
    put(&k, &s);
    k.engine.refresh_health_tests(k.car, from, to).unwrap();
    let b = json(query::battery::battery(&k.engine, k.car).unwrap());
    assert_eq!(b["health_tests"].as_array().unwrap().len(), 1, "{b}");
    let after = &b["health_tests"][0];
    assert_eq!(after["start_ms"], blip, "{b}");
    assert_ne!(after["id"], before["id"]);
    assert_eq!(after["service_health_pct"], 91.0, "{b}");
}
