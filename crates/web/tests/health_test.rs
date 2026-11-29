#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The battery health test through the real router (web::testkit): `/battery`'s `health_tests` and `current_test`,
//! the Now's `flags.battery_health_test`, and the Service mode's percentage the owner enters
//! (`PUT /cars/{car}/battery/health-tests/{test}`). The car's samples are written straight into the database (made-up
//! values: a car on a charger, the load of a test), the tests found from them as a rebuild finds them.

use engine::Engine;
use model::{CarId, ChargeKind, Gear, Sample, SampleExtra, Stream};
use serde_json::{Value, json};
use std::sync::Arc;
use web::testkit::TestServer;

const STEP: u64 = 10_000;
const H: u64 = 3_600_000;

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

/// A car on a charger, ten seconds a step.
struct Scene {
    t: u64,
    energy: f64,
    out: Vec<Sample>,
}

impl Scene {
    fn push(&mut self, kw: f64, charging: bool) {
        self.energy -= kw * STEP as f64 / 3_600_000.0;
        self.out.push(Sample {
            t_ms: self.t,
            soc: Some((self.energy / 0.75).clamp(0.0, 100.0)),
            soc_bms: Some((self.energy / 0.75).clamp(0.0, 100.0)),
            energy_remaining_kwh: Some(self.energy),
            battery_power_kw: Some(kw),
            charging: Some(charging),
            charge_kind: charging.then_some(ChargeKind::Ac),
            gear: Some(Gear::P),
            speed_kmh: Some(0.0),
            extra: SampleExtra {
                plugged_in: Some(true),
                full_pack_kwh: Some(78.0),
                bms_charge_status: Some(4),
                battery_heating_active: Some(true),
                charge_limit_pct: Some(90.0),
                ..SampleExtra::default()
            },
            ..Sample::default()
        });
        self.t += STEP;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_tests_in_the_battery_the_now_and_the_service_percentage_put_to_a_test() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, engine::Options { workers: 2, ..engine::Options::default() });
    engine.start().unwrap();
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
            created_ms: 1_767_225_600_000,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    // three hours of the load of a test, ending now
    let now =
        u64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap();
    let mut s = Scene { t: now - 3 * H, energy: 45.0, out: Vec::new() };
    for _ in 0..(3 * H / STEP) {
        s.push(6.0, false);
    }
    let (from, to) = (s.out[0].t_ms, s.t);
    db.write_points::<Sample>(car, Stream::Smo, from, to, &s.out).unwrap();
    engine.refresh_health_tests(car, from, to).unwrap();

    let (e2, d2) = (engine.clone(), db.clone());
    let server = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2))).await;
    let mut admin = server.admin().await;
    let c = format!("c{car}");

    let r = admin.get(&format!("/api/v1/cars/{c}/battery")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let b = r.json();
    let cur = &b["current_test"];
    assert_eq!((cur["outcome"].as_str(), cur["phase"].as_str()), (Some("ongoing"), Some("discharge")), "{b}");
    assert_eq!(cur["detected_by"], "pattern");
    assert_eq!(b["health_tests"].as_array().unwrap().len(), 1);
    assert_eq!(b["health_tests"][0]["id"], cur["id"]);
    assert_eq!(cur["service_health_pct"], Value::Null);
    let id = cur["id"].as_str().unwrap().to_string();

    // the Now says so
    let r = admin.get(&format!("/api/v1/cars/{c}/now")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let f = r.json()["flags"]["battery_health_test"].clone();
    assert_eq!(f["value"]["phase"], "discharge", "{f}");
    assert_eq!(f["value"]["start_ms"], cur["start_ms"]);
    assert!(f["at_ms"].is_u64() && f["value"]["soc_pct"].is_number());

    // the owner enters what the Service mode showed
    let path = format!("/api/v1/cars/{c}/battery/health-tests/{id}");
    let r = admin.put(&path, json!({ "service_health_pct": 92.5 })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["service_health_pct"], 92.5);
    assert_eq!(r.json()["id"], json!(id));
    let b = admin.get(&format!("/api/v1/cars/{c}/battery")).await.json();
    assert_eq!(b["health_tests"][0]["service_health_pct"], 92.5);
    assert_eq!(b["current_test"]["service_health_pct"], 92.5);
    // taken off with null
    let r = admin.put(&path, json!({ "service_health_pct": null })).await;
    assert_eq!((r.status, r.json()["service_health_pct"].clone()), (200, Value::Null));
    // a value out of range, a missing field, a field that is not one, a test that is not there
    let r = admin.put(&path, json!({ "service_health_pct": 140 })).await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{}", r.text());
    let r = admin.put(&path, json!({ "service_health_pct": "high" })).await;
    assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")));
    let r = admin.put(&path, json!({})).await;
    assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")));
    let r = admin.put(&path, json!({ "service_health_pct": 90, "other": 1 })).await;
    assert_eq!(r.status, 400);
    let r =
        admin.put(&format!("/api/v1/cars/{c}/battery/health-tests/12345"), json!({ "service_health_pct": 90 })).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_health_test")));

    // the audit log says who entered it
    let log = admin.get("/api/v1/audit?limit=5").await;
    assert_eq!(log.status, 200, "{}", log.text());
    assert!(log.text().contains("battery health"), "{}", log.text());

    // a watch account may read but not change it
    let mut watch = server.watch(&mut admin, &[car]).await;
    let r = watch.get(&format!("/api/v1/cars/{c}/battery")).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["current_test"]["id"], json!(id));
    let r = watch.put(&path, json!({ "service_health_pct": 80 })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")));
}
