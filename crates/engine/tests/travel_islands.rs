#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A run of drives decoded with a wrong GPS layout (a longitude a whole bit off: some 1,400 km away at 40°) between
//! drives at home is left off the Travel map and out of its stops; the drives are still listed. Made-up rows: a
//! made-up town on the open sea.

use engine::query::{self, Paging, Period};
use engine::{Engine, Options};
use model::{Car, CarId, Position, Source};
use std::sync::Arc;

const DAY0: u64 = 1_780_000_000_000 / 86_400_000 * 86_400_000;
const DAY: u64 = 86_400_000;
const H: u64 = 3_600_000;
const HOME: (f64, f64) = (40.0, -20.0);
const BIT_DEG: f64 = 16.777_216;

fn at(t_ms: u64, (lat, lon): (f64, f64)) -> Position {
    Position {
        t_ms,
        lat,
        lon,
        elevation_m: None,
        speed_kmh: None,
        power_kw: None,
        soc: None,
        odometer_km: None,
        range_km: None,
        outside_temp_c: None,
        inside_temp_c: None,
    }
}

fn drive(car: CarId, day: u64, from: (f64, f64), to: (f64, f64)) -> model::Drive {
    let start_ms = DAY0 + day * DAY + 8 * H;
    let end_ms = start_ms + H / 3;
    model::Drive {
        id: timeline::drive_id(car, start_ms),
        car,
        start_ms,
        end_ms,
        start: Some(at(start_ms, from)),
        end: Some(at(end_ms, to)),
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: None,
        end_odometer_km: None,
        distance_km: Some(5.0),
        speed_max_kmh: None,
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: Some(1.0),
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source: Source::Live,
        inputs: model::Inputs::SMO,
        rules_version: timeline::RULES_VERSION,
    }
}

#[test]
fn drives_a_whole_bit_away_between_drives_at_home_are_left_off_the_map_and_its_stops() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async { check() });
}

fn check() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(Car {
            id: 0,
            name: "Island".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: DAY0 - 10 * DAY,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    let near = |k: f64| (HOME.0 + 0.01 * k, HOME.1 + 0.01 * k);
    let off = |p: (f64, f64)| (p.0, p.1 - BIT_DEG);
    let drives = vec![
        drive(car, 0, HOME, near(1.0)),
        drive(car, 1, near(1.0), HOME),
        // two days decoded with the wrong layout
        drive(car, 2, off(HOME), off(near(2.0))),
        drive(car, 3, off(near(2.0)), off(HOME)),
        drive(car, 4, HOME, near(1.0)),
        drive(car, 5, near(1.0), HOME),
    ];
    let island: Vec<String> = [&drives[2], &drives[3]].iter().map(|d| d.id.to_string()).collect();
    db.upsert(car, &drives).unwrap();
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db.clone(), store, Options::default());
    engine.start().unwrap();
    let e: &Engine = &engine;

    let all = Period::new(None, None);
    let t = query::travel::tracks(e, &[car], &all, None).unwrap();
    let drawn: Vec<&String> = t.drives.iter().map(|d| &d.drive).collect();
    assert_eq!(drawn.len(), 4, "{drawn:?}");
    assert!(island.iter().all(|id| !drawn.contains(&id)), "{drawn:?}");

    let q = query::travel::VisitsQuery { period: all, ..Default::default() };
    let paging = Paging { limit: Some(100), after: None };
    let stops = query::travel::visits(e, &[car], &q, &paging).unwrap();
    assert!(stops.items.iter().all(|v| v.lon > HOME.1 - 1.0), "a stop far away: {:?}", stops.items);
    assert_eq!(stops.items.len(), 4, "{:?}", stops.items);
    // the drives themselves are still listed
    let dq = query::drives::DrivesQuery { period: Period::new(None, None), ..Default::default() };
    let listed = query::drives::drives(e, car, &dq, &paging).unwrap();
    assert_eq!(listed.body.items.len(), 6);
}
