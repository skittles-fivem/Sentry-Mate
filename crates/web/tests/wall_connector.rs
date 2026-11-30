#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Wall Connector input's routes through the real router (web::testkit): admin only (reads too), the password
//! asked again to add, change, pause and remove (not to test), an audit entry for each, the test's read of
//! `/api/1/version`, the recent reads without a serial number, the connections overview's row, the `/network` row,
//! the notices, a charge's energy from the wall (efficiency and cost) and the car's live part of `/now`. The
//! connector is a tiny fake on this machine serving made-up JSON; every name and number is made up.

use engine::Engine;
use model::CarId;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use web::resources::wall_connector::WallConnectorService;
use web::testkit::{ADMIN_PASSWORD, TestServer};

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

struct World {
    s: TestServer,
    svc: Arc<WallConnectorService>,
    db: db::Db,
    car: CarId,
    fake: Fake,
    engine: Engine,
    _dir: tempfile::TempDir,
}

/// A fake connector: made-up JSON for the four reads; `charging` and `alert` change its vitals.
#[derive(Clone)]
struct Fake {
    port: u16,
    alert: Arc<Mutex<Option<String>>>,
}

async fn fake() -> Fake {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let alert: Arc<Mutex<Option<String>>> = Arc::default();
    let a2 = alert.clone();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = l.accept().await {
            let alert = a2.lock().unwrap().clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 2048];
                let mut n = 0;
                while !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut buf[n..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(k) => n += k,
                    }
                }
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = head.split(' ').nth(1).unwrap_or("").to_string();
                let alerts = serde_json::to_string(&alert.iter().collect::<Vec<_>>()).unwrap();
                let body = match path.as_str() {
                    "/api/1/version" => {
                        r#"{"firmware_version":"99.1.0-test","part_number":"TEST-PART-01","serial_number":"WC-TEST-0001"}"#
                            .to_string()
                    }
                    "/api/1/vitals" => format!(
                        r#"{{"contactor_closed":false,"vehicle_connected":false,"grid_v":240.0,"handle_temp_c":22.0,
                            "current_alerts":{alerts}}}"#
                    ),
                    "/api/1/lifetime" => r#"{"energy_wh":8123400,"charge_starts":912,"thermal_foldbacks":0}"#.into(),
                    "/api/1/wifi_status" => r#"{"wifi_signal_strength":72,"wifi_connected":true}"#.into(),
                    _ => String::new(),
                };
                let status = if body.is_empty() { "404 Not Found" } else { "200 OK" };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = c.write_all(resp.as_bytes()).await;
            });
        }
    });
    Fake { port, alert }
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, engine::Options { workers: 1, ..engine::Options::default() });
    engine.start().unwrap();
    let car = engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: None,
            model: Some('3'),
            year: Some(2023),
            display_name: Some("Made-up Car".into()),
        })
        .unwrap();
    let fake = fake().await;
    let opts = wallconnector::Options {
        http: wallconnector::Http::new(
            fake.port,
            wallconnector::Timeouts { connect: Duration::from_millis(500), request: Duration::from_millis(800) },
        ),
        pace: wallconnector::Pace {
            active: Duration::from_millis(50),
            idle: Duration::from_millis(80),
            backoff_min: Duration::from_millis(50),
            backoff_max: Duration::from_millis(200),
            ..wallconnector::Pace::default()
        },
    };
    let svc = Arc::new(web::resources::wall_connector::service_with(&data, v, opts));
    svc.start();
    let (e2, d2, s2) = (engine.clone(), db.clone(), svc.clone());
    let s = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2)).service(s2)).await;
    World { s, svc, db, car, fake, engine, _dir: dir }
}

const T: &str = "/api/v1/integrations/wall-connectors";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_test_change_pause_and_remove_admin_only_password_asked_audited() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let car = format!("c{}", w.car);
    assert_eq!(admin.get(T).await.json()["items"], json!([]));

    // a watch account sees none of it
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    assert_eq!(watch.get(T).await.status, 403);
    assert_eq!(
        watch.post("/api/v1/integrations/wall-connectors/test", json!({ "host": "127.0.0.1" })).await.status,
        403
    );

    // the test: one read of /api/1/version, no password asked
    let r = admin.post("/api/v1/integrations/wall-connectors/test", json!({ "host": "127.0.0.1" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let t = r.json();
    assert_eq!((t["ok"].clone(), t["firmware_version"].clone()), (json!(true), json!("99.1.0-test")));
    assert_eq!(t["serial_number"], "WC-TEST-0001", "the admin page shows it");
    // an address on the internet (here a documentation one) is never asked
    let r = admin.post("/api/v1/integrations/wall-connectors/test", json!({ "host": "192.0.2.10" })).await.json();
    assert_eq!((r["ok"].clone(), r["error"]["code"].clone()), (json!(false), json!("not_local")));
    let r = admin.post("/api/v1/integrations/wall-connectors/test", json!({ "host": "http://192.0.2.10/" })).await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{}", r.text());

    // adding asks for the password again
    let add = json!({ "name": "Garage", "host": "127.0.0.1", "cars": [car], "place": null });
    let r = admin.post(T, add.clone()).await;
    assert!(r.status == 400 || r.status == 401 || r.status == 403, "{} {}", r.status, r.text());
    assert!(admin.get(T).await.json()["items"].as_array().unwrap().is_empty());
    let mut with_pw = add.clone();
    with_pw["confirm_password"] = json!(ADMIN_PASSWORD);
    let r = admin.post(T, with_pw.clone()).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let c = r.json();
    assert_eq!(
        (c["id"].clone(), c["cars"].clone(), c["host"].clone()),
        (json!("wc1"), json!([car]), json!("127.0.0.1"))
    );
    // the same address twice
    let r = admin.post(T, with_pw).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("host_taken")));
    // a car that is not there
    let r = admin.post(T, json!({ "host": "127.0.0.2", "cars": ["c99"], "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 422, "{}", r.text());

    // it is read: status, firmware, Wi-Fi, lifetime totals
    let one = format!("{T}/wc1");
    let mut got = Value::Null;
    for _ in 0..100 {
        got = admin.get(&one).await.json();
        if got["lifetime"].is_object() && got["wifi"].is_object() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got["status"]["state"], "ok", "{got}");
    assert_eq!(got["firmware_version"], "99.1.0-test");
    assert_eq!(got["lifetime"]["charge_starts"], 912);
    assert_eq!(got["lifetime"]["energy_kwh"], 8123.4);
    assert_eq!(got["wifi"]["signal_strength_pct"], 72.0);
    assert!(got["status"]["last_contact_ms"].is_u64());

    // the recent reads: never a serial number
    let rd = admin.get(&format!("{one}/readings")).await;
    assert_eq!(rd.status, 200);
    assert!(!rd.json()["items"].as_array().unwrap().is_empty());
    assert!(!rd.text().contains("WC-TEST-0001"), "{}", rd.text());
    assert_eq!(admin.get(&format!("{one}/sessions")).await.json()["items"], json!([]));
    assert_eq!(admin.get(&format!("{T}/wc9")).await.status, 404);

    // the overview's row and the /network row
    let ov = admin.get("/api/v1/integrations/overview").await.json();
    let rows = ov["items"].as_array().or(ov["connections"].as_array()).cloned().unwrap_or_default();
    let row = rows.iter().find(|r| r["id"] == "wall_connector:wc1").unwrap_or_else(|| panic!("{ov}"));
    assert_eq!((row["kind"].clone(), row["status"].clone()), (json!("wall_connector"), json!("live")));
    let net = admin.get("/api/v1/network").await.json();
    assert!(
        net["outbound"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["purpose"] == "wall_connector" && r["host"] == "127.0.0.1")
    );

    // a change and a pause ask for the password again, each audited
    let r = admin.patch(&one, json!({ "version": 1, "name": "Carport" })).await;
    assert!(r.status == 400 || r.status == 401 || r.status == 403, "{}", r.text());
    let r = admin.patch(&one, json!({ "version": 1, "name": "Carport", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.json()["name"].clone()), (200, json!("Carport")), "{}", r.text());
    let r = admin.patch(&one, json!({ "version": 1, "paused": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 409, "stale: {}", r.text());
    let r = admin.patch(&one, json!({ "version": 2, "paused": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.json()["paused"].clone()), (200, json!(true)), "{}", r.text());
    // removing too
    let r = admin.delete(&one, json!({ "version": 3 })).await;
    assert!(r.status == 400 || r.status == 401 || r.status == 403, "{}", r.text());
    let r = admin.delete(&one, json!({ "version": 3, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.get(&one).await.status, 404);

    let audit = admin.get("/api/v1/audit?limit=500").await.json();
    let rows = audit["items"].as_array().unwrap().clone();
    let actions: Vec<&str> = rows.iter().filter_map(|e| e["action"].as_str()).collect();
    for a in [
        "wall-connector-tested",
        "wall-connector-added",
        "wall-connector-changed",
        "wall-connector-paused",
        "wall-connector-removed",
    ] {
        assert!(actions.contains(&a), "{a}: {actions:?}");
    }
    for r in rows.iter().filter(|r| r["action"].as_str().unwrap().starts_with("wall-connector-")) {
        if r["action"] != "wall-connector-tested" {
            assert_eq!(r["target"], "wall-connector:wc1", "{r}");
        }
        assert_eq!(r["group"], "integrations", "{r}");
    }
    assert!(!audit.to_string().contains("WC-TEST-0001"), "no serial in the audit log");
    w.svc.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alerts_are_notices_for_admins_only() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    *w.fake.alert.lock().unwrap() = Some("made_up_alert".into());
    let r = admin.post(T, json!({ "name": "Garage", "host": "127.0.0.1", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let mut found = Value::Null;
    for _ in 0..100 {
        let n = admin.get("/api/v1/notices").await.json();
        if let Some(x) = n["items"].as_array().unwrap().iter().find(|n| n["code"] == "wall_connector_alert") {
            found = x.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(found["fix_link"], "/settings/integrations#wall-connector", "{found}");
    assert!(found["message"].as_str().unwrap().contains("made_up_alert"));
    assert_eq!(admin.get(&format!("{T}/wc1")).await.json()["alerts"], json!(["made_up_alert"]));
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    let n = watch.get("/api/v1/notices").await.json();
    assert!(!n["items"].as_array().unwrap().iter().any(|n| n["code"].as_str().unwrap().starts_with("wall_connector")));
    w.svc.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_gets_its_energy_from_the_wall_and_the_efficiency() {
    let w = world().await;
    let home =
        w.db.add_place(model::Place {
            id: 0,
            name: "Made-up home".into(),
            kind: model::PlaceKind::Home,
            lat: 10.0,
            lon: -30.0,
            radius_m: 200.0,
            price: Some(model::PricePlan { currency: "USD".into(), per_kwh: 0.25, rates: vec![], session_fee: None }),
        })
        .unwrap();
    w.engine.places_changed();
    let start = 1_780_000_000_000u64;
    let ch = model::Charge {
        id: start,
        car: w.car,
        start_ms: start,
        end_ms: start + 3 * 3_600_000,
        position: Some(model::Position { lat: 10.0, lon: -30.0, ..model::Position::default() }),
        place: Some(home.id),
        address: None,
        kind: Some(model::ChargeKind::Ac),
        energy_added_kwh: Some(18.4),
        energy_used_kwh: None,
        energy_spans: None,
        start_soc: Some(40.0),
        end_soc: Some(64.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: Some(7.7),
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source: model::Source::Live,
        inputs: Default::default(),
        rules_version: 0,
    };
    w.db.upsert(w.car, &[ch]).unwrap();
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![w.car],
            place: Some(home.id),
        })
        .unwrap();
    // the connector's session of that charge (written as its poller would)
    let mut s = wallconnector::Session::start(&c.id, start - 60_000);
    let v = wallconnector::Vitals {
        contactor_closed: Some(true),
        vehicle_connected: Some(true),
        vehicle_current_a: Some(32.0),
        grid_v: Some(240.0),
        session_energy_wh: Some(20_000.0),
        handle_temp_c: Some(33.0),
        ..Default::default()
    };
    s.add(start, &v);
    s.add(start + 3 * 3_600_000 - 60_000, &v);
    s.end(start + 3 * 3_600_000);
    w.svc.store().put_session(&s).unwrap();

    let mut admin = w.s.admin().await;
    let r = admin.get(&format!("/api/v1/cars/c{}/charges/{start}", w.car)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let wc = r.json()["wall_connector"].clone();
    assert_eq!(wc["energy_kwh"], 20.0, "{wc}");
    assert_eq!(wc["name"], "Garage");
    assert_eq!(wc["source"], "Data from the Wall Connector");
    assert_eq!(wc["efficiency"], 0.92, "{wc}");
    assert_eq!(wc["losses_kwh"], 1.6);
    assert_eq!((wc["cost"].clone(), wc["currency"].clone()), (json!(5.0), json!("USD")), "{wc}");
    assert_eq!(wc["handle_temp_max_c"], 33.0);

    // the connector's log, and the session with its curve
    let log = admin.get("/api/v1/integrations/wall-connectors/wc1/sessions").await.json();
    assert_eq!((log["total"].clone(), log["items"][0]["energy_kwh"].clone()), (json!(1), json!(20.0)), "{log}");
    let id = log["items"][0]["id"].as_str().unwrap().to_string();
    let one = admin.get(&format!("/api/v1/integrations/wall-connectors/wc1/sessions/{id}")).await.json();
    assert_eq!(one["points"].as_array().map(Vec::len), Some(2), "{one}");
    assert_eq!(admin.get("/api/v1/integrations/wall-connectors/wc1/sessions/12").await.status, 404);

    // no live session: the car's /now says none
    let now = admin.get(&format!("/api/v1/cars/c{}/now", w.car)).await;
    assert_eq!(now.status, 200, "{}", now.text());
    assert_eq!(now.json()["wall_connector"], Value::Null);
    w.svc.stop();
}

/// A made-up AC charge of `car` at `place`.
fn home_charge(car: CarId, place: model::PlaceId, start: u64, hours: u64, pack_kwh: f64) -> model::Charge {
    model::Charge {
        id: start,
        car,
        start_ms: start,
        end_ms: start + hours * 3_600_000,
        position: Some(model::Position { lat: 10.0, lon: -30.0, ..model::Position::default() }),
        place: Some(place),
        address: None,
        kind: Some(model::ChargeKind::Ac),
        energy_added_kwh: Some(pack_kwh),
        energy_used_kwh: None,
        energy_spans: None,
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        power_max_kw: Some(7.7),
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source: model::Source::Live,
        inputs: Default::default(),
        rules_version: 0,
    }
}

/// A made-up session of `connector` from `start` for `hours`, `kwh` from the wall.
fn wall_session(connector: &str, start: u64, hours: u64, kwh: f64) -> wallconnector::Session {
    let mut s = wallconnector::Session::start(connector, start);
    let v = wallconnector::Vitals {
        contactor_closed: Some(true),
        vehicle_connected: Some(true),
        vehicle_current_a: Some(32.0),
        grid_v: Some(240.0),
        session_energy_wh: Some(kwh * 1000.0),
        ..Default::default()
    };
    s.add(start, &v);
    s.add(start + hours * 3_600_000 - 60_000, &v);
    s.end(start + hours * 3_600_000);
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_report_splits_by_car_hides_other_cars_and_takes_an_admins_word() {
    let w = world().await;
    let other = w
        .engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: None,
            model: Some('Y'),
            year: Some(2024),
            display_name: Some("Made-up Second Car".into()),
        })
        .unwrap();
    let home =
        w.db.add_place(model::Place {
            id: 0,
            name: "Made-up home".into(),
            kind: model::PlaceKind::Home,
            lat: 10.0,
            lon: -30.0,
            radius_m: 200.0,
            price: Some(model::PricePlan { currency: "USD".into(), per_kwh: 0.25, rates: vec![], session_fee: None }),
        })
        .unwrap();
    w.engine.places_changed();
    let day = 1_780_000_000_000u64;
    // the first car charges on day 1, the second on day 2, and on day 3 a session no charge overlaps
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 3, 18.4)]).unwrap();
    w.db.upsert(other, &[home_charge(other, home.id, day + 86_400_000, 2, 9.0)]).unwrap();
    // a connector that names no car: whichever car charges there
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    for s in [
        wall_session(&c.id, day - 60_000, 3, 20.0),
        wall_session(&c.id, day + 86_400_000, 2, 10.0),
        wall_session(&c.id, day + 2 * 86_400_000, 1, 5.0),
    ] {
        w.svc.store().put_session(&s).unwrap();
    }
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - 86_400_000, day + 4 * 86_400_000);
    let mut admin = w.s.admin().await;
    let r = admin.get(&q).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let rep = r.json();
    assert_eq!(
        (rep["totals"]["energy_kwh"].clone(), rep["totals"]["sessions"].clone()),
        (json!(35.0), json!(3)),
        "{rep}"
    );
    let cars = rep["cars"].as_array().unwrap();
    assert_eq!(cars.len(), 2, "{rep}");
    let first = cars.iter().find(|c| c["car"] == format!("c{}", w.car)).unwrap();
    assert_eq!((first["energy_kwh"].clone(), first["sessions"].clone()), (json!(20.0), json!(1)));
    assert_eq!(first["efficiency"], 0.92);
    assert_eq!((first["cost"].clone(), first["currency"].clone()), (json!(5.0), json!("USD")));
    assert_eq!(first["share_pct"], 57.1);
    assert_eq!((rep["unknown"]["energy_kwh"].clone(), rep["unknown"]["sessions"].clone()), (json!(5.0), json!(1)));
    assert_eq!(rep["other_cars"], Value::Null);
    assert_eq!(rep["items"].as_array().unwrap().len(), 3);
    assert_eq!(rep["buckets"].as_array().unwrap().len(), 3);
    assert_eq!(rep["source"], "Data from the Wall Connector");
    assert!(!rep.to_string().contains("127.0.0.1"), "no address in the report");
    // the sessions as CSV
    let csv = admin.get(&format!("{q}&format=csv")).await;
    assert_eq!(csv.status, 200, "{}", csv.text());
    assert!(csv.text().lines().count() >= 4, "{}", csv.text());

    // an admin says the unknown session was the second car's: audited
    let unknown = rep["items"].as_array().unwrap().iter().find(|i| i["car"].is_null()).unwrap()["session"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/api/v1/integrations/wall-connectors/{}/sessions/{unknown}/car", c.id);
    let r = admin.put(&path, json!({ "car": format!("c{other}") })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let rep = admin.get(&q).await.json();
    assert_eq!(rep["unknown"]["sessions"], 0);
    let second = rep["cars"].as_array().unwrap().iter().find(|c| c["car"] == format!("c{other}")).unwrap().clone();
    assert_eq!((second["energy_kwh"].clone(), second["sessions"].clone()), (json!(15.0), json!(2)));
    let audit = admin.get("/api/v1/audit?limit=50").await.json();
    assert!(audit["items"].as_array().unwrap().iter().any(|e| e["action"] == "wall-connector-session-assigned"));

    // a watch account that sees the first car only: its sessions, the rest as one total without details
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    assert_eq!(watch.put(&path, json!({ "car": null })).await.status, 403);
    let rep = watch.get(&q).await.json();
    assert_eq!(rep["cars"].as_array().unwrap().len(), 1, "{rep}");
    assert_eq!(rep["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        (rep["other_cars"]["energy_kwh"].clone(), rep["other_cars"]["sessions"].clone()),
        (json!(15.0), json!(2))
    );
    assert_eq!(rep["unknown"], Value::Null);
    assert!(!rep.to_string().contains("Second Car"), "{rep}");
    w.svc.stop();
}
