//! A viewer with a time zone of their own (Pacific/Auckland, America/Los_Angeles) groups a car's answers into their
//! own days, but money stays in the car's zone (America/Chicago), and every cursor over such days names the zone.
//! Made-up car, rows seeded straight into the database, the open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::{Engine, Options, query};
use model::{CarId, Charge, ChargeKind, Source};
use std::sync::Arc;

const H: u64 = 3_600_000;
const DAY: u64 = 24 * H;
/// Monday, January 12, 2026, midnight UTC.
const D0: u64 = 1_768_176_000_000;
const AUCKLAND: &str = "Pacific/Auckland";
const LOS_ANGELES: &str = "America/Los_Angeles";
const CHICAGO: &str = "America/Chicago";

struct Kit {
    engine: Engine,
    db: db::Db,
    car: CarId,
    _dir: tempfile::TempDir,
    _rt: tokio::runtime::Runtime,
}

/// An engine with one car in America/Chicago and a priced place far from where it charges.
fn kit() -> Kit {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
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
            time_zone: CHICAGO.into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: D0 - 30 * DAY,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    let engine = {
        let _in = rt.enter();
        let store = ingest::Store::new(data.join("can"), v);
        let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
        engine.start().unwrap();
        engine
    };
    let price = query::places::Price {
        currency: "EUR".into(),
        per_kwh: Some(0.30),
        per_minute: None,
        rates: Vec::new(),
        session_fee: None,
        tiers: None,
    };
    let home = query::places::Draft {
        name: "Home".into(),
        kind: "home".into(),
        lat: -30.0,
        lon: -140.0,
        radius_m: 100.0,
        time_zone: Some("UTC".into()),
        prices: Vec::new(),
        price_at: None,
    }
    .with_price(Some(price));
    query::places::create(&engine, &query::places::Asker::admin(vec![car]), home).unwrap();
    Kit { engine, db, car, _dir: dir, _rt: rt }
}

/// A live DC charge of an hour from `start`, somewhere no place is.
fn dc_charge(car: CarId, start: u64) -> Charge {
    Charge {
        id: timeline::charge_id(car, start),
        car,
        start_ms: start,
        end_ms: start + H,
        position: None,
        place: None,
        address: None,
        kind: Some(ChargeKind::Dc),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(30.0),
        energy_used_kwh: None,
        energy_spans: None,
        start_soc: Some(20.0),
        end_soc: Some(60.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: None,
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source: Source::Live,
        inputs: Default::default(),
        rules_version: timeline::RULES_VERSION,
    }
}

#[test]
fn the_visits_summary_prices_charges_in_the_cars_zone_whoever_looks() {
    let k = kit();
    // free Supercharging up to the 12th, the car's days
    let settings = query::fleet::car_settings(&k.engine, k.car).unwrap().body;
    let body = serde_json::json!({
        "version": settings.version,
        "free_supercharging": [{ "from_date": "2026-01-01", "to_date": "2026-01-12" }],
    });
    query::fleet::patch_settings(&k.engine, k.car, body.as_object().unwrap()).unwrap();
    // 03:00 UTC on the 13th: 9 PM on the 12th in Chicago (free), 4 PM on the 13th in Auckland
    let ch = dc_charge(k.car, D0 + 27 * H);
    k.db.upsert(k.car, std::slice::from_ref(&ch)).unwrap();
    let q = query::travel::VisitsQuery {
        period: query::Period { from_ms: Some(D0 - DAY), to_ms: Some(D0 + 3 * DAY) },
        ..Default::default()
    };
    let money = |zone: Option<&str>| {
        let s = query::travel::visits_summary(&k.engine.for_viewer(zone), &[k.car], &q).unwrap();
        (s.cost_by_currency, s.charges_without_cost)
    };
    let free = (vec![query::Money { currency: "EUR".into(), amount: 0.0 }], 0);
    assert_eq!(money(None), free, "the car's own zone: free");
    assert_eq!(money(Some(AUCKLAND)), free, "an Auckland viewer: still the car's day, still free");
    assert_eq!(money(Some(LOS_ANGELES)), free);
}

#[test]
fn a_storage_cursor_made_in_one_viewers_zone_is_refused_in_anothers() {
    let k = kit();
    // charge curve points on two UTC days (the 12th and the 13th, an hour before midnight in Auckland on each)
    for start in [D0 + 10 * H, D0 + DAY + 10 * H] {
        let pts: Vec<model::ChargePoint> = (0..10)
            .map(|i| model::ChargePoint { t_ms: start + i * 60_000, power_kw: Some(50.0), ..Default::default() })
            .collect();
        k.db.write_points(k.car, Source::Live, start, start + H, &pts).unwrap();
    }
    let period = query::Period { from_ms: Some(D0 - DAY), to_ms: Some(D0 + 3 * DAY) };
    let page = |zone: Option<&str>, after: Option<String>| {
        let paging = query::Paging { limit: Some(1), after };
        query::system::storage(&k.engine.for_viewer(zone), k.car, Some("curves"), &period, &paging)
    };
    let first = page(Some(AUCKLAND), None).unwrap().body;
    let next = first.next.expect("a second page");
    assert!(page(Some(AUCKLAND), Some(next.clone())).is_ok(), "the same zone takes it");
    for other in [Some(LOS_ANGELES), None] {
        let r = page(other, Some(next.clone()));
        let Err(query::QueryError::BadInput { fields }) = r else { panic!("{other:?}: {r:?}") };
        assert!(fields.contains_key("after"), "{fields:?}");
    }
}

#[test]
fn a_cars_statistics_say_the_viewers_zone_at_the_top_as_on_each_row() {
    let k = kit();
    // 11:30 PM UTC on the 12th: 12:30 PM on the 13th in Auckland, 3:30 PM on the 12th in Los Angeles
    k.db.upsert(k.car, &[dc_charge(k.car, D0 + 47 * H / 2)]).unwrap();
    let period = query::Period { from_ms: Some(D0 - DAY), to_ms: Some(D0 + 3 * DAY) };
    for (zone, want) in [(Some(AUCKLAND), AUCKLAND), (Some(LOS_ANGELES), LOS_ANGELES), (None, CHICAGO)] {
        let e = k.engine.for_viewer(zone);
        let s = query::reports::car_statistics(&e, k.car, "day", &period, &query::Paging::default()).unwrap();
        assert_eq!(s.time_zone, want, "the answer's zone");
        assert!(!s.body.items.is_empty());
        assert!(s.body.items.iter().all(|r| r.time_zone == want), "each row's zone: {:?}", s.body.items);
    }
}
