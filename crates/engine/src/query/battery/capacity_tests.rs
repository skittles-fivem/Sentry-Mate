//! The capacity figures of one made-up car shaped like an owner's report (a 2022 Model Y with a made-up VIN prefix,
//! the open sea): logged late by SMO, with a TeslaMate history from new before it. The pack's own reading (BMS: a
//! 67.5 kWh full pack less a 3.1 kWh buffer, 64.4 usable), the value when new worked out from the earliest imported
//! charges, and the per-charge readings (imported and CAN) must agree within a few %.
//!
//! The made-up physics: the car's rated range is the energy above the buffer at 0.145 kWh per km; the pack held
//! 66.0 kWh usable when new, wearing to 64.6 by the end of the import and 64.4 now. TeslaMate records each charge's
//! `battery_level` (the screen %, whole numbers), its rated range and `charge_energy_added`, which is the energy
//! that went into the pack: 8 to 14 % more than it stored (losses in the cells, the car running while it charges).
//! SMO's charges have the CAN counter's energy into the pack: 4 % more than stored. Read as energy added over the %
//! added, the earliest imported charges said ~73 kWh when new (health ~88 %), the CAN ones ~67.

use super::*;
use model::{Position, Source, VinInfo};
use std::sync::Arc;

const DAY0: u64 = 1_780_000_000_000 / DAY * DAY;
const K: f64 = 0.145;
const BUF: f64 = 3.1;
const FULL: f64 = 67.5;
const NEW: f64 = 66.0;

fn round(v: f64, d: i32) -> f64 {
    let m = 10f64.powi(d);
    (v * m).round() / m
}

fn at(t_ms: u64, odo: f64) -> Position {
    Position {
        t_ms,
        lat: -30.0,
        lon: -140.0,
        elevation_m: None,
        speed_kmh: None,
        power_kw: None,
        soc: None,
        odometer_km: Some(odo),
        range_km: None,
        outside_temp_c: None,
        inside_temp_c: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn charge(
    car: CarId,
    id: u64,
    source: Source,
    inputs: model::Inputs,
    t: u64,
    odo: f64,
    (s0, s1): (f64, f64),
    usable: f64,
    over: f64,
) -> Charge {
    let range = |s: f64| round(s / 100.0 * usable / K, 1);
    let stored = (s1 - s0) / 100.0 * usable;
    Charge {
        id,
        car,
        start_ms: t,
        end_ms: t + 3 * HOUR,
        position: Some(at(t, odo)),
        place: None,
        address: None,
        kind: Some(ChargeKind::Ac),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(round(stored * over, 2)),
        energy_used_kwh: Some(round(stored * over / 0.906, 2)),
        energy_spans: None,
        start_soc: Some(s0),
        end_soc: Some(s1),
        start_range_km: Some(range(s0)),
        end_range_km: Some(range(s1)),
        power_max_kw: None,
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source,
        inputs,
        rules_version: 0,
    }
}

struct Kit {
    engine: Engine,
    car: CarId,
    _rt: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

/// A 2022 Model Y prefix whose position 8 no pack row of the build table has: the build names no pack when new.
const NO_PACK_ROW: &str = "7SAYGDEZ0NF";
/// A 2022 Model Y Long Range / Performance (Fremont) prefix: the build table's pack when new.
const LONG_RANGE: &str = "7SAYGDEF0NF";

fn kit() -> Kit {
    kit_vin(NO_PACK_ROW)
}

/// A car with no history yet.
fn bare(vin_prefix: &str) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(Car {
            id: 0,
            name: "Late".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: Some(VinInfo {
                vin_prefix: vin_prefix.into(),
                model: Some('Y'),
                year: Some(2022),
                plant: Some('F'),
                via: 0,
            }),
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: DAY0 - 900 * DAY,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db.clone(), store, crate::Options::default());
    // a runtime for the queries, without the engine's own work (nothing here is to be decoded or rebuilt)
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    *crate::lock(&engine.inner.handle) = Some(rt.handle().clone());
    Kit { engine, car, _rt: rt, _dir: dir }
}

fn kit_vin(vin_prefix: &str) -> Kit {
    let kit = bare(vin_prefix);
    let (engine, car) = (&kit.engine, kit.car);
    let db = engine.db().clone();
    let c = car_of(engine, car).unwrap();

    // TeslaMate, from new: the first drive at 1,000 km, then a charge every 20 days for two years
    let t0 = DAY0 - 800 * DAY;
    let tm = Source::Teslamate;
    let first = Drive {
        id: crate::importer::imported_id_of(tm, car, 1),
        car,
        start_ms: t0,
        end_ms: t0 + 20 * 60_000,
        start: Some(at(t0, 1000.0)),
        end: Some(at(t0 + 20 * 60_000, 1012.0)),
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(1000.0),
        end_odometer_km: Some(1012.0),
        distance_km: Some(12.0),
        speed_max_kmh: None,
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: Some(2.0),
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source: tm,
        inputs: model::Inputs::NONE,
        rules_version: 0,
    };
    db.upsert(car, &[first]).unwrap();
    let mut charges = Vec::new();
    for i in 0..36u64 {
        let usable = NEW - 1.4 * i as f64 / 35.0;
        let s0 = 15.0 + 5.0 * (i % 4) as f64;
        let s1 = 80.0 + 5.0 * (i % 3) as f64;
        let over = [1.08, 1.10, 1.12, 1.14][(i % 4) as usize];
        let id = crate::importer::imported_id_of(tm, car, 100 + i as i64);
        let t = t0 + DAY + i * 20 * DAY;
        charges.push(charge(car, id, tm, model::Inputs::NONE, t, 1000.0 + 40.0 * i as f64, (s0, s1), usable, over));
    }

    // SMO, the last 20 days: the pack's own readings each day (kept as a decoded log's), samples with its energy and
    // rated range, and five charges with the CAN counter's energy
    let profile = c.profile().dbc_name();
    let mut meta = records::meta(engine.db(), car).unwrap();
    for k in 0..20u64 {
        let day = DAY0 - 20 * DAY + k * DAY;
        let d = records::day_of(day);
        let full = FULL + ((k % 3) as f64 - 1.0) * 0.05;
        let stamp = chrono::DateTime::from_timestamp_millis((day + 8 * HOUR) as i64).unwrap();
        let name = format!("made-up_{}_1.log.xz", stamp.format("%Y%m%dT%H%M%SZ"));
        let facts = timeline::LogFacts::new(day + 8 * HOUR, day + 20 * HOUR, timeline::Closed::Quiet);
        let entry = records::LogEntry {
            key: "made-up".into(),
            outcome: Outcome::Decoded { facts, samples_from_ms: None, samples_to_ms: None, samples: 0 },
            profile: profile.into(),
            rules: 0,
            usable: true,
            status: "verified".into(),
            reason: None,
            done_ms: 1,
            internal_gps: None,
        };
        let rec = records::DayRec { logs: [(name.clone(), entry)].into_iter().collect(), cuts: Vec::new() };
        records::put_day(engine.db(), car, d, &rec).unwrap();
        meta.days.insert(d);
        let reading = PackReading {
            t_ms: day + 20 * HOUR,
            full_pack_kwh: Some(full),
            buffer_kwh: Some(BUF),
            energy_kwh: Some(BUF + 0.6 * (full - BUF)),
            odometer_km: Some(30_000.0 + 40.0 * k as f64),
            readings: 25,
            ..PackReading::default()
        };
        super::super::pack_logs::keep(engine, car, d, &name, 1, profile, day + 20 * HOUR, reading).unwrap();
        let samples: Vec<Sample> = (8..20u64)
            .map(|h| {
                let soc = 30.0 + 4.0 * (h - 8) as f64;
                Sample {
                    t_ms: day + h * HOUR,
                    soc: Some(soc),
                    energy_remaining_kwh: Some(BUF + soc / 100.0 * (full - BUF)),
                    range_km: Some(soc / 100.0 * (full - BUF) / K),
                    ..Sample::default()
                }
            })
            .collect();
        engine.db().write_points(car, Source::Live, day, day + DAY, &samples).unwrap();
        if k % 4 == 1 {
            let t = day + 21 * HOUR;
            let id = timeline::charge_id(car, t);
            let odo = 30_000.0 + 40.0 * k as f64;
            charges.push(charge(car, id, Source::Live, model::Inputs::SMO, t, odo, (25.0, 85.0), full - BUF, 1.04));
        }
    }
    records::put_meta(engine.db(), car, &meta).unwrap();
    db.upsert(car, &charges).unwrap();
    kit
}

/// A car known from an import alone, with these charges, ten days apart: each `(% from, % to)` of a pack of `usable`
/// kWh, with the energy it added or, where that is given, another one.
fn imported_only(charges: &[((f64, f64), f64, Option<f64>)]) -> Kit {
    let k = bare(LONG_RANGE);
    let tm = Source::Teslamate;
    let rows: Vec<Charge> = (0u64..)
        .zip(charges)
        .map(|(i, &(soc, usable, other))| {
            let id = crate::importer::imported_id_of(tm, k.car, 500 + i as i64);
            let (t, odo) = (DAY0 - 300 * DAY + i * 10 * DAY, 52_000.0 + 300.0 * i as f64);
            let ch = charge(k.car, id, tm, model::Inputs::NONE, t, odo, soc, usable, 1.05);
            Charge { energy_added_kwh: other.or(ch.energy_added_kwh), ..ch }
        })
        .collect();
    k.engine.db().upsert(k.car, &rows).unwrap();
    k
}

fn shown(k: &Kit) -> (Battery, Vec<Reading>) {
    let paging = Paging { limit: Some(500), after: None };
    let rows = capacity(&k.engine, k.car, &Period::new(None, None), None, None, &paging).unwrap().body.items;
    (battery(&k.engine, k.car).unwrap().body, rows)
}

fn near(v: f64, want: f64, pct: f64) -> bool {
    (v - want).abs() <= want * pct / 100.0
}

#[test]
fn the_bms_the_value_when_new_and_every_charges_reading_agree() {
    let k = kit();
    let b = battery(&k.engine, k.car).unwrap().body;
    let cap = &b.capacity;
    let f = |key: &str| cap[key].as_f64().unwrap_or_else(|| panic!("{key}: {cap}"));
    // the ring: the BMS's own full pack less its buffer
    assert_eq!(cap["basis"], json!("pack"), "{cap}");
    assert_eq!(cap["usable_basis"], json!("buffer"), "{cap}");
    assert!(near(f("usable_kwh"), FULL - BUF, 0.2), "{cap}");
    assert!(near(f("full_pack_kwh"), FULL, 0.2) && near(f("buffer_kwh"), BUF, 0.1), "{cap}");
    assert_eq!(cap["readings"], json!(500), "{cap}");
    // when new: the earliest imported charges, by the energy they stored (66.0 less what the first ten wore)
    assert_eq!(cap["new_source"], json!("imported_charges"), "{cap}");
    assert!(near(f("new_kwh"), NEW - 0.2, 1.0), "{cap}");
    assert!((96.0..99.5).contains(&f("health_pct")), "{cap}");

    let all = Period::new(None, None);
    let paging = Paging { limit: Some(500), after: None };
    let items = capacity(&k.engine, k.car, &all, Some("charge"), None, &paging).unwrap().body.items;
    let (can, imported): (Vec<&Reading>, Vec<&Reading>) = items.iter().partition(|rd| rd.from.source == "can");
    assert_eq!((can.len(), imported.len()), (5, 36), "{items:?}");
    for rd in &items {
        let u = rd.usable_kwh.unwrap();
        assert_eq!(rd.usable_basis, "rated_range", "{rd:?}");
        // the buffer once, for the full pack
        assert!((rd.full_pack_kwh.unwrap() - u - BUF).abs() < 0.02, "{rd:?}");
        // pack side: what went in is more than what was stored
        assert!(rd.stored_kwh.unwrap() < rd.energy_added_kwh.unwrap(), "{rd:?}");
        // never above when new, beyond the noise of whole-number %
        assert!(u <= f("new_kwh") * 1.02, "{rd:?} above {cap}");
    }
    // the CAN charges agree with the BMS, the imported ones with the pack then
    for rd in &can {
        assert!(near(rd.usable_kwh.unwrap(), f("usable_kwh"), 2.0), "{rd:?} against {cap}");
    }
    for rd in &imported {
        let i = (rd.t_ms - (DAY0 - 800 * DAY) - DAY - 3 * HOUR) / (20 * DAY);
        let then = NEW - 1.4 * i as f64 / 35.0;
        assert!(near(rd.usable_kwh.unwrap(), then, 2.0), "{rd:?}: {then}");
    }
}

/// An import's one long charge whose energy is far too little for the % and range it gained is not a pack that lost
/// more than half: no reading, no health, and the page says there is too little to tell by.
#[test]
fn a_charge_whose_energy_cannot_be_what_its_range_took_gives_no_capacity_or_health() {
    let k = imported_only(&[((9.0, 74.0), 72.0, Some(22.5)), ((60.0, 66.0), 72.0, None)]);
    let (b, rows) = shown(&k);
    assert!(rows.is_empty(), "{rows:?}");
    for key in ["usable_kwh", "health_pct", "degradation_pct", "difference_kwh", "basis"] {
        assert!(b.capacity[key].is_null(), "{key}: {}", b.capacity);
    }
    assert!(b.notes.contains(&"too_few_readings"), "{:?}", b.notes);
    // the pack when new is still the build's
    assert_eq!(b.capacity["new_source"], json!("vehicle_info"), "{}", b.capacity);
}

/// One or two believable charges give their readings, but no loss; the third one does, and a wrong one among them
/// changes nothing.
#[test]
fn health_waits_for_enough_believable_charges() {
    let good = [((20.0, 80.0), 70.0, None), ((15.0, 85.0), 70.0, None), ((30.0, 90.0), 70.0, None)];
    let (b, rows) = shown(&imported_only(&good[..2]));
    assert_eq!(rows.len(), 2);
    assert!(b.capacity["usable_kwh"].is_number() && b.capacity["health_pct"].is_null(), "{}", b.capacity);
    assert!(b.notes.contains(&"too_few_readings"), "{:?}", b.notes);

    let (all, rows) = shown(&imported_only(&good));
    assert_eq!(rows.len(), 3);
    assert!(all.capacity["health_pct"].is_number(), "{}", all.capacity);
    assert!(!all.notes.contains(&"too_few_readings"), "{:?}", all.notes);

    let mut mixed = good.to_vec();
    mixed.push(((10.0, 75.0), 70.0, Some(24.0)));
    let (b, rows) = shown(&imported_only(&mixed));
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(b.capacity["health_pct"], all.capacity["health_pct"]);
}

/// A pack that is truly worn keeps its figure: its range has shrunk with its energy.
#[test]
fn a_truly_worn_pack_keeps_its_health() {
    let worn = [((20.0, 80.0), 48.0, None), ((15.0, 85.0), 48.0, None), ((30.0, 90.0), 48.0, None)];
    let (b, rows) = shown(&imported_only(&worn));
    assert_eq!(rows.len(), 3, "{rows:?}");
    let f = |key: &str| b.capacity[key].as_f64().unwrap_or_else(|| panic!("{key}: {}", b.capacity));
    assert!(near(f("usable_kwh"), 48.0 * 1.05, 0.5), "{}", b.capacity);
    assert!(f("health_pct") < 75.0, "{}", b.capacity);
    assert!(!b.notes.contains(&"too_few_readings"), "{:?}", b.notes);
}

/// What tells nothing against an energy leaves the reading alone: no range, a range that does not go with the %, or
/// no energy at all.
#[test]
fn an_energy_is_only_judged_by_a_range_that_can_be() {
    let ch = |added: Option<f64>, range: Option<(f64, f64)>| {
        let made = charge(1, 1, Source::Teslamate, model::Inputs::NONE, DAY0, 100.0, (20.0, 70.0), 70.0, 1.05);
        let (start_range_km, end_range_km) = (range.map(|x| x.0), range.map(|x| x.1));
        Charge { energy_added_kwh: added, start_range_km, end_range_km, ..made }
    };
    let gained = Some((95.0, 335.0));
    // 240 km of range: 36.75 kWh went in, 12 cannot have, nor 150
    assert!(energy_fits(&ch(Some(36.75), gained), 50.0, Some(145.0)));
    assert!(!energy_fits(&ch(Some(12.0), gained), 50.0, Some(145.0)));
    assert!(!energy_fits(&ch(Some(12.0), gained), 50.0, None));
    assert!(!energy_fits(&ch(Some(150.0), gained), 50.0, None));
    // a slow charge on a cold day takes more than it stores
    assert!(energy_fits(&ch(Some(55.0), gained), 50.0, Some(145.0)));
    // nothing to judge by
    assert!(energy_fits(&ch(Some(12.0), None), 50.0, Some(145.0)));
    assert!(energy_fits(&ch(Some(12.0), Some((95.0, 100.0))), 50.0, Some(145.0)), "a range that stood still");
    assert!(energy_fits(&ch(Some(12.0), Some((95.0, 900.0))), 50.0, Some(145.0)), "a range no car has");
    assert!(energy_fits(&ch(None, gained), 50.0, Some(145.0)));
}

/// The rated consumption the drives lists weigh a drive against never waits for a log to be decoded while an older day
/// has the pack's buffer: a day whose log just changed is passed over.
#[test]
fn the_rated_figure_of_the_drives_decodes_no_log_of_the_newest_day() {
    let k = kit();
    let c = car_of(&k.engine, k.car).unwrap();
    let rated = || super::super::pack_logs::light(|| rated_for_drives(&k.engine, &c));
    let (before, _) = rated();
    let (w, source) = before.unwrap();
    assert!(source == Some("measured") && near(w.unwrap(), K * 1000.0, 0.5), "{w:?} {source:?}");
    // the newest day's log worked on again: its kept reading is of the log before
    let d = records::day_of(DAY0 - DAY);
    let mut rec = records::day(k.engine.db(), k.car, d).unwrap();
    for entry in rec.logs.values_mut() {
        entry.done_ms = 2;
    }
    records::put_day(k.engine.db(), k.car, d, &rec).unwrap();
    let (after, needed) = rated();
    assert!(!needed, "the newest day's log would have been decoded");
    assert_eq!(after.unwrap(), (w, source));
}

/// The pack when new of the car's build goes ahead of the earliest imported charges: a history that begins years into
/// the car's life (as an imported one often does) would take an aged pack for a new one, and health would read high.
#[test]
fn the_builds_pack_when_new_goes_ahead_of_the_earliest_imported_charges() {
    let k = kit_vin(LONG_RANGE);
    let build = crate::query::fleet::vehicle_defaults(&k.engine, k.car).unwrap().usable_new_kwh().unwrap();
    let cap = battery(&k.engine, k.car).unwrap().body.capacity;
    assert_eq!(cap["new_source"], json!("vehicle_info"), "{cap}");
    assert_eq!(cap["new_kwh"].as_f64(), Some(build), "{cap}");
    // health: usable now over usable when new, the same basis
    let health = cap["health_pct"].as_f64().unwrap();
    assert!((health - (FULL - BUF) / build * 100.0).abs() < 0.2, "{cap}");
    // the earliest imported charges said far more (66 kWh): a car whose build names no pack still takes them
    let k = kit_vin(NO_PACK_ROW);
    let cap = battery(&k.engine, k.car).unwrap().body.capacity;
    assert_eq!(cap["new_source"], json!("imported_charges"), "{cap}");
}

/// After a pack replacement (its date typed, the new pack's size not), the build's pack when new is the pack taken
/// out: the new pack's own charges since tell of the new one.
#[test]
fn after_a_replacement_the_builds_pack_is_not_the_new_ones() {
    let k = kit_vin(LONG_RANGE);
    let version = crate::query::fleet::car_settings(&k.engine, k.car).unwrap().body.version;
    let swapped = chrono::DateTime::from_timestamp_millis((DAY0 - 500 * DAY) as i64).unwrap().format("%Y-%m-%d");
    let body = json!({ "version": version, "pack_replaced_date": swapped.to_string() });
    let done = crate::query::fleet::patch_settings(&k.engine, k.car, body.as_object().unwrap()).unwrap();
    assert!(matches!(done, crate::query::fleet::Patched::Done(_)));
    let cap = battery(&k.engine, k.car).unwrap().body.capacity;
    assert_eq!(cap["new_source"], json!("imported_charges"), "{cap}");
}

/// A build whose table row has only its full pack (2021-2024 Model Y Long Range / Performance, Shanghai): the usable
/// readings are compared with that full pack less the buffer, and the warranty line is where the health figure (full
/// pack over full pack) reaches the threshold.
#[test]
fn a_build_with_only_a_full_pack_is_compared_on_the_basis_of_the_readings() {
    let k = kit_vin("LRWYGCEK0PC");
    let new = 76.8;
    let cap = battery(&k.engine, k.car).unwrap().body.capacity;
    assert_eq!((&cap["new_kwh"], &cap["new_source"]), (&json!(new), &json!("vehicle_info")), "{cap}");
    assert_eq!((&cap["new_basis"], &cap["new_usable_kwh"]), (&json!("full_pack"), &json!(73.7)), "{cap}");
    let health = cap["health_pct"].as_f64().unwrap();
    assert!((health - FULL / new * 100.0).abs() < 0.2, "{cap}");

    let paging = Paging { limit: Some(500), after: None };
    let got = capacity(&k.engine, k.car, &Period::new(None, None), Some("charge"), None, &paging).unwrap().body;
    let p = &got.trend["projection"];
    // 70 % of the full pack, and that less the buffer on the chart of usable readings
    assert_eq!(p["full_pack_kwh_at_warranty"], json!(53.76), "{p}");
    assert_eq!(p["usable_kwh_at_warranty"], json!(50.66), "{p}");
    // the line through the readings is there at the odometer named
    let pts: Vec<(f64, f64)> =
        got.items.iter().filter_map(|rd| Some((rd.odometer_km?, rd.usable_kwh? + BUF))).collect();
    assert_eq!(pts.len(), 41);
    let n = pts.len() as f64;
    let (mx, my) = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
    let slope = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>()
        / pts.iter().map(|p| (p.0 - mx) * (p.0 - mx)).sum::<f64>();
    let full_there = my + slope * (p["odometer_km"].as_f64().unwrap() - mx);
    assert!((full_there / new * 100.0 - 70.0).abs() < 0.05, "{full_there}: {p}");

    // a build that names its usable kWh has one basis all through
    let k = kit_vin(LONG_RANGE);
    let cap = battery(&k.engine, k.car).unwrap().body.capacity;
    assert_eq!((&cap["new_basis"], &cap["new_usable_kwh"]), (&json!("usable"), &cap["new_kwh"]), "{cap}");
    let got = capacity(&k.engine, k.car, &Period::new(None, None), Some("charge"), None, &paging).unwrap().body;
    let p = &got.trend["projection"];
    assert!(p["usable_kwh_at_warranty"].is_number(), "{p}");
    assert_eq!(p["full_pack_kwh_at_warranty"], p["usable_kwh_at_warranty"], "{p}");
}
