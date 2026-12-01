#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The days a car's answers are grouped into follow the viewer's own time zone (`/me/preferences` `time_zone`), read
//! from their account on each request: two accounts, one in Pacific/Auckland and one in America/Los_Angeles, look at
//! the same made-up car (its own zone America/Chicago) and each sees its own day boundaries: the statistics' days,
//! the charging hours of day, the visit days' cursor. An answer worked out for one zone is never handed to the
//! other (each asks again and again, in turn), a cursor made in one zone is refused in the other, and Automatic
//! (no zone of one's own) is the car's own days again. Made-up drives and charges, no real place.

use engine::Engine;
use model::{Car, CarId, Source};
use serde_json::{Value, json};
use std::sync::Arc;
use web::testkit::{Client, TestServer};

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

const H: u64 = 3_600_000;
const DAY: u64 = 24 * H;
/// Monday, January 12, 2026, midnight UTC: 1 PM in Auckland (NZDT, UTC+13), 4 PM the day before in Los Angeles
/// (PST, UTC-8), 6 PM the day before in Chicago (CST, UTC-6).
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

fn charge(car: CarId, n: i64, start_ms: u64) -> model::Charge {
    model::Charge {
        id: engine::importer::imported_id_of(Source::Teslamate, car, n),
        car,
        start_ms,
        end_ms: start_ms + H,
        position: None,
        place: None,
        address: None,
        kind: Some(model::ChargeKind::Ac),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(10.0),
        energy_used_kwh: Some(11.0),
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        power_max_kw: None,
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        energy_spans: None,
        source: Source::Teslamate,
        inputs: model::Inputs::NONE,
        rules_version: 0,
    }
}

async fn ok(c: &mut Client, path: &str) -> Value {
    let r = c.get(path).await;
    assert_eq!(r.status, 200, "{path}: {}", r.text());
    r.json()
}

async fn set_zone(c: &mut Client, zone: Value) {
    let r = c.patch("/api/v1/me/preferences", json!({ "time_zone": zone })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["time_zone"], zone);
}

/// The statistics' days that had drives: `(date, drives)`, and the zone the answer says its days are in.
async fn drive_days(c: &mut Client, car: &str) -> (Vec<(String, u64)>, Value) {
    let st =
        ok(c, &format!("/api/v1/cars/{car}/statistics?period=day&from_ms={}&to_ms={}", D0 - DAY, D0 + 3 * DAY)).await;
    let rows = st["items"].as_array().unwrap();
    // (newest first in the answer)
    let mut days: Vec<(String, u64)> = rows
        .iter()
        .filter(|x| x["drives"].as_u64().unwrap_or(0) > 0)
        .map(|x| (x["label"].as_str().unwrap().to_string(), x["drives"].as_u64().unwrap()))
        .collect();
    days.sort();
    let zones: std::collections::BTreeSet<String> = rows.iter().map(|x| x["time_zone"].to_string()).collect();
    assert_eq!(zones.len(), 1, "every row in one zone: {zones:?}");
    assert_eq!(st["time_zone"], rows[0]["time_zone"], "the answer's zone is its rows'");
    (days, rows[0]["time_zone"].clone())
}

/// The charging start's hour of day and weekday (0 Monday) in the answer's heat map.
async fn charge_hour(c: &mut Client, car: &str) -> (usize, usize, Value) {
    let s = ok(c, &format!("/api/v1/cars/{car}/charging-stats?from_ms={}&to_ms={}", D0 - DAY, D0 + 3 * DAY)).await;
    let heat = s["heatmap"]["start"].as_array().unwrap();
    let mut at = Vec::new();
    for (w, row) in heat.iter().enumerate() {
        for (h, n) in row.as_array().unwrap().iter().enumerate() {
            if n.as_u64().unwrap_or(0) > 0 {
                at.push((h, w));
            }
        }
    }
    assert_eq!(at.len(), 1, "one charge: {s}");
    (at[0].0, at[0].1, s["time_zone"].clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_viewer_sees_the_cars_days_in_their_own_time_zone() {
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
            time_zone: "America/Chicago".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: D0 - 30 * DAY,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    // three drives (UTC): 09:00 and 11:30 on the 12th, 07:00 on the 13th
    //   Auckland: 10 PM on the 12th; 12:30 AM and 8 PM on the 13th          -> the 12th 1, the 13th 2
    //   Los Angeles: 1 AM, 3:30 AM and 11 PM, all on the 12th              -> the 12th 3
    //   Chicago (the car's own): 3 AM and 5:30 AM on the 12th, 1 AM the 13th -> the 12th 2, the 13th 1
    let drives = [
        drive(car, 1, D0 + 9 * H, 1_000.0),
        drive(car, 2, D0 + 23 * H / 2, 1_020.0),
        drive(car, 3, D0 + 31 * H, 1_040.0),
    ];
    db.upsert(car, &drives).unwrap();
    // one charge at 11:30 UTC on the 12th: Tuesday 0 h in Auckland, Monday 3 h in Los Angeles, Monday 5 h in Chicago
    db.upsert(car, &[charge(car, 1, D0 + 23 * H / 2)]).unwrap();
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db.clone(), store, engine::Options::default());
    engine.start().unwrap();
    let (e2, d2) = (engine.clone(), db.clone());
    let s = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2))).await;
    let c = format!("c{car}");
    let mut nz = s.admin().await;
    let mut la = s.watch(&mut nz, &[car]).await;

    // Automatic, both: the car's own days
    let chicago = (vec![("2026-01-12".to_string(), 2), ("2026-01-13".to_string(), 1)], json!("America/Chicago"));
    assert_eq!(drive_days(&mut nz, &c).await, chicago);
    assert_eq!(drive_days(&mut la, &c).await, chicago);

    set_zone(&mut nz, json!("Pacific/Auckland")).await;
    set_zone(&mut la, json!("America/Los_Angeles")).await;
    let auckland = (vec![("2026-01-12".to_string(), 1), ("2026-01-13".to_string(), 2)], json!("Pacific/Auckland"));
    let los_angeles = (vec![("2026-01-12".to_string(), 3)], json!("America/Los_Angeles"));
    // asked in turn, again and again: each always gets its own days, never the other's answer
    for _ in 0..3 {
        assert_eq!(drive_days(&mut nz, &c).await, auckland);
        assert_eq!(drive_days(&mut la, &c).await, los_angeles);
    }
    assert_eq!(charge_hour(&mut nz, &c).await, (0, 1, json!("Pacific/Auckland")));
    assert_eq!(charge_hour(&mut la, &c).await, (3, 0, json!("America/Los_Angeles")));

    // a zone sent with the request changes nothing: the account's is read
    let st = ok(
        &mut la,
        &format!(
            "/api/v1/cars/{c}/statistics?period=day&from_ms={}&to_ms={}&tz=Pacific/Auckland",
            D0 - DAY,
            D0 + 3 * DAY
        ),
    )
    .await;
    assert!(st["items"].as_array().unwrap().iter().all(|x| x["time_zone"] == "America/Los_Angeles"), "{st}");

    // a page's cursor made in Auckland is not one of Los Angeles' list (its days are others)
    let first = ok(
        &mut nz,
        &format!("/api/v1/cars/{c}/statistics?period=day&from_ms={}&to_ms={}&limit=1", D0 - DAY, D0 + 3 * DAY),
    )
    .await;
    let next = first["next"].as_str().expect("a next page").to_string();
    let path = format!(
        "/api/v1/cars/{c}/statistics?period=day&from_ms={}&to_ms={}&limit=1&after={next}",
        D0 - DAY,
        D0 + 3 * DAY
    );
    assert_eq!(nz.get(&path).await.status, 200);
    let r = la.get(&path).await;
    assert_eq!((r.status, r.json()["error"]["fields"]["after"].is_string()), (400, true), "{}", r.text());

    // the logbook: the same drives and purposes for both (a purpose is the car's), each in its own zone
    let (a, b) = (
        ok(&mut nz, &format!("/api/v1/cars/{c}/logbook?from_ms={}&to_ms={}", D0 - DAY, D0 + 3 * DAY)).await,
        ok(&mut la, &format!("/api/v1/cars/{c}/logbook?from_ms={}&to_ms={}", D0 - DAY, D0 + 3 * DAY)).await,
    );
    assert_eq!(
        (a["time_zone"].clone(), b["time_zone"].clone()),
        (json!("Pacific/Auckland"), json!("America/Los_Angeles"))
    );
    assert_eq!(a["rows"], b["rows"]);

    // the Connections overview's Today counts from the viewer's own midnight, and says so
    let ov = ok(&mut nz, "/api/v1/integrations/overview").await;
    assert!(!ov["connections"].as_array().unwrap().is_empty(), "{ov}");
    for x in ov["connections"].as_array().unwrap() {
        if x["today"]["cap"].is_null() {
            assert_eq!(x["today"]["time_zone"], "Pacific/Auckland", "{x}");
        } else {
            assert_eq!(x["today"]["time_zone"], "UTC", "a cap is per UTC day: {x}");
        }
    }

    // back to Automatic: the car's own days again
    set_zone(&mut nz, Value::Null).await;
    assert_eq!(drive_days(&mut nz, &c).await, chicago);
    assert_eq!(drive_days(&mut la, &c).await, los_angeles);
    assert_eq!(charge_hour(&mut nz, &c).await, (5, 0, json!("America/Chicago")));
}
