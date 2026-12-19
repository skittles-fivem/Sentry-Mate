#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A period of more drives than a logbook lists: its CSV is refused, never cut short silently, with a filter or
//! without; the JSON says it is cut. The limit is lowered for the whole process, so this test has a binary of its own.
//! Made-up drives, no real place.

use engine::Engine;
use model::{Car, CarId, Source};
use std::sync::Arc;
use web::testkit::TestServer;

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

const H: u64 = 3_600_000;
/// Monday, January 12, 2026, midnight UTC.
const D0: u64 = 1_768_176_000_000;

fn drive(car: CarId, n: i64, start_ms: u64, odo: f64) -> model::Drive {
    model::Drive {
        id: engine::importer::imported_id_of(Source::Teslamate, car, n),
        car,
        start_ms,
        end_ms: start_ms + H / 2,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(odo),
        end_odometer_km: Some(odo + 20.0),
        distance_km: Some(20.0),
        speed_max_kmh: None,
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: Some(3.0),
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source: Source::Teslamate,
        inputs: model::Inputs::NONE,
        rules_version: 0,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_logbook_csv_past_the_limit_is_refused_and_never_cut_short() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(Car {
            id: 0,
            name: "Made-up Y".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: D0,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    let drives =
        [drive(car, 1, D0 + 9 * H, 1_000.0), drive(car, 2, D0 + 12 * H, 1_020.0), drive(car, 3, D0 + 15 * H, 1_040.0)];
    db.upsert(car, &drives).unwrap();
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db.clone(), store, engine::Options::default());
    engine.start().unwrap();
    let (e2, d2) = (engine.clone(), db.clone());
    let s = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2))).await;
    let mut admin = s.admin().await;
    let book = format!("/api/v1/cars/c{car}/logbook");
    let all = format!("{book}?from_ms={D0}&to_ms={}", D0 + 24 * H);

    // exactly as many as a logbook lists: whole
    engine::query::logbook::max_rows_for_tests(3);
    for path in [format!("{all}&format=csv"), format!("{all}&format=csv&dir=desc")] {
        let r = admin.get(&path).await;
        assert_eq!(r.status, 200, "{path}: {}", r.text());
        assert_eq!(r.text().lines().count(), 4, "{path}: {}", r.text());
    }

    // one more: refused, also when the filter leaves few rows or none (the missing drives may be ones it shows)
    engine::query::logbook::max_rows_for_tests(2);
    for filter in ["", "&purpose=none", "&q=x"] {
        let path = format!("{all}&format=csv{filter}");
        let r = admin.get(&path).await;
        assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{path}: {}", r.text());
        assert!(r.json()["error"]["fields"]["to_ms"].is_string(), "{path}: {}", r.text());
    }
    // the pages say it is cut
    let r = admin.get(&all).await.json();
    assert_eq!((r["rows"].as_array().unwrap().len(), r["truncated"].as_bool()), (2, Some(true)), "{r}");
    assert_eq!(r["totals_by_purpose"]["none"]["drives"], 3, "{r}");
    let r = admin.get(&format!("{all}&limit=1")).await.json();
    assert_eq!((r["count"].as_u64(), r["truncated"].as_bool()), (Some(2), Some(true)), "{r}");
    // a shorter period has its CSV
    let r = admin.get(&format!("{book}?from_ms={D0}&to_ms={}&format=csv", D0 + 13 * H)).await;
    assert_eq!((r.status, r.text().lines().count()), (200, 3), "{}", r.text());
}
