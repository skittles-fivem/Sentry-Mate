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
    /// A car plugged in and charging (32 A, a session ten seconds old).
    charging: Arc<std::sync::atomic::AtomicBool>,
    /// Says a North American part number (the Gen 3's 1457768-*) in place of a made-up one.
    north_american: Arc<std::sync::atomic::AtomicBool>,
}

async fn fake() -> Fake {
    fake_at("127.0.0.1:0").await
}

/// One more connector at an address of its own (the port is the same for every connector).
async fn fake_at(addr: &str) -> Fake {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind(addr).await.unwrap();
    let port = l.local_addr().unwrap().port();
    let alert: Arc<Mutex<Option<String>>> = Arc::default();
    let charging: Arc<std::sync::atomic::AtomicBool> = Arc::default();
    let north_american: Arc<std::sync::atomic::AtomicBool> = Arc::default();
    let (a2, ch2, na2) = (alert.clone(), charging.clone(), north_american.clone());
    tokio::spawn(async move {
        while let Ok((mut c, _)) = l.accept().await {
            let alert = a2.lock().unwrap().clone();
            let on = ch2.load(std::sync::atomic::Ordering::SeqCst);
            let part = if na2.load(std::sync::atomic::Ordering::SeqCst) { "1457768-02-H" } else { "TEST-PART-01" };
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
                    "/api/1/version" => format!(
                        r#"{{"firmware_version":"99.1.0-test","part_number":"{part}","serial_number":"WC-TEST-0001"}}"#
                    ),
                    "/api/1/vitals" => format!(
                        r#"{{"contactor_closed":{on},"vehicle_connected":{on},"grid_v":240.0,"handle_temp_c":{handle},
                            "vehicle_current_a":{amps},"currentA_a":{amps},"currentB_a":{amps},"session_s":10,
                            "session_energy_wh":{wh},"uptime_s":5000,"current_alerts":{alerts}}}"#,
                        amps = if on { 32.0 } else { 0.0 },
                        handle = if alert.as_deref() == Some("made_up_heat") { 71.0 } else { 22.0 },
                        wh = if on { 30.0 } else { 0.0 }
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
    Fake { port, alert, charging, north_american }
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

/// The notice of a hot handle says the temperature in the unit of the admin who reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hot_handle_is_told_in_the_readers_unit() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    *w.fake.alert.lock().unwrap() = Some("made_up_heat".into());
    let r = admin.post(T, json!({ "name": "Garage", "host": "127.0.0.1", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let mut said = Vec::new();
    for unit in ["c", "f"] {
        let r = admin.patch("/api/v1/me/preferences", json!({ "units": { "temperature": unit } })).await;
        assert_eq!(r.status, 200, "{}", r.text());
        for _ in 0..100 {
            let n = admin.get("/api/v1/notices").await.json();
            if let Some(x) = n["items"].as_array().unwrap().iter().find(|n| n["code"] == "wall_connector_handle_hot") {
                said.push(x["message"].as_str().unwrap().to_string());
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[0].contains("reached 71 °C (over 60 °C)"), "{}", said[0]);
    assert!(said[1].contains("reached 160 °F (over 140 °F)"), "{}", said[1]);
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
        charger_phases_max: None,
        charger_voltage_max_v: None,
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
    // (the count starts at 0 with the connector's session)
    s.add(start, &wallconnector::Vitals { session_energy_wh: Some(0.0), session_s: Some(60), ..v.clone() });
    s.add(start + 3 * 3_600_000 - 60_000, &wallconnector::Vitals { session_s: Some(3 * 3_600), ..v });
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
        charger_phases_max: None,
        charger_voltage_max_v: None,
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
    // (the count starts at 0 with the connector's session)
    s.add(start, &wallconnector::Vitals { session_energy_wh: Some(0.0), session_s: Some(0), ..v.clone() });
    s.add(start + hours * 3_600_000 - 60_000, &wallconnector::Vitals { session_s: Some(hours * 3_600 - 60), ..v });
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
    // one bucket per day of the period, the empty ones too (from local midnights)
    let buckets = rep["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 6, "{rep}");
    assert!(buckets.iter().all(|b| b["start_ms"].as_u64().unwrap() % 86_400_000 == 0), "{rep}");
    assert_eq!(buckets.iter().filter(|b| b["energy_kwh"] == 0.0).count(), 3);
    assert_eq!(buckets[0]["key"], "2026-05-27");
    let weeks = admin.get(&format!("{q}&group=week")).await.json();
    let weeks: Vec<&str> = weeks["buckets"].as_array().unwrap().iter().map(|b| b["key"].as_str().unwrap()).collect();
    assert_eq!(weeks, ["2026-05-25", "2026-06-01"], "from Monday");
    assert_eq!(rep["all_connectors"], json!([{ "id": c.id, "name": "Garage" }]));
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
    assert_eq!(rep["unknown"], Value::Null, "no unknown car's sessions left: no row for it");
    let second = rep["cars"].as_array().unwrap().iter().find(|c| c["car"] == format!("c{other}")).unwrap().clone();
    assert_eq!((second["energy_kwh"].clone(), second["sessions"].clone()), (json!(15.0), json!(2)));
    let audit = admin.get("/api/v1/audit?limit=50").await.json();
    assert!(audit["items"].as_array().unwrap().iter().any(|e| e["action"] == "wall-connector-session-assigned"));

    // a watch account that sees the first car only: its sessions, and nothing of the rest
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    assert_eq!(watch.put(&path, json!({ "car": null })).await.status, 403);
    let rep = watch.get(&q).await.json();
    assert_eq!(rep["cars"].as_array().unwrap().len(), 1, "{rep}");
    assert_eq!(rep["items"].as_array().unwrap().len(), 1);
    assert!(rep.get("other_cars").is_none(), "{rep}");
    assert_eq!(rep["unknown"], Value::Null);
    // the totals are its car's alone: energy, sessions, cost, share and efficiency
    assert_eq!(
        (rep["totals"]["energy_kwh"].clone(), rep["totals"]["sessions"].clone(), rep["totals"]["cost"].clone()),
        (json!(20.0), json!(1), json!(5.0)),
        "{rep}"
    );
    assert_eq!((rep["totals"]["efficiency"].clone(), rep["cars"][0]["share_pct"].clone()), (json!(0.92), json!(100.0)));
    assert!(!rep.to_string().contains("Second Car"), "{rep}");
    // the other cars are in that one total only: never in a day's energy, peak or keys
    let mine = format!("c{}", w.car);
    for b in rep["buckets"].as_array().unwrap() {
        let keys: Vec<&String> = b["by_car"].as_object().unwrap().keys().collect();
        assert!(keys.iter().all(|k| **k == mine), "{b}");
        if keys.is_empty() {
            assert_eq!((b["energy_kwh"].clone(), b["power_peak_kw"].clone()), (json!(0.0), json!(0.0)), "{b}");
        }
    }
    let drawn: f64 = rep["buckets"].as_array().unwrap().iter().map(|b| b["energy_kwh"].as_f64().unwrap()).sum();
    assert_eq!(drawn, 20.0, "the watch account's own car's energy alone: {rep}");

    // at most 1000 bars: a longer period by day is refused, by week it is fine; nothing after now
    let long = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - 1001 * 86_400_000, day);
    let r = admin.get(&long).await;
    assert_eq!((r.status, r.json()["error"]["code"].clone()), (400, json!("bad_input")), "{}", r.text());
    assert_eq!(admin.get(&format!("{long}&group=week")).await.status, 200);
    let now = (accounts::system_clock())();
    let ahead = admin
        .get(&format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", now - 86_400_000, now + 9 * 86_400_000))
        .await
        .json();
    assert!(ahead["to_ms"].as_u64().unwrap() <= now + 1_000, "{ahead}");
    assert!(ahead["buckets"].as_array().unwrap().len() <= 2, "{ahead}");
    w.svc.stop();
}

/// Its session from `start`, still open (the car is charging).
fn open_session(connector: &str, start: u64, kwh: f64) -> wallconnector::Session {
    let mut s = wallconnector::Session::start(connector, start);
    let v = wallconnector::Vitals {
        contactor_closed: Some(true),
        vehicle_connected: Some(true),
        vehicle_current_a: Some(32.0),
        grid_v: Some(240.0),
        ..Default::default()
    };
    s.add(start, &wallconnector::Vitals { session_energy_wh: Some(0.0), session_s: Some(0), ..v.clone() });
    s.add(start + 600_000, &wallconnector::Vitals { session_energy_wh: Some(kwh * 1000.0), session_s: Some(600), ..v });
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_that_sees_some_cars_learns_nothing_of_another_cars_sessions_whatever_the_window() {
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let day = 1_780_000_000_000u64;
    let now = (accounts::system_clock())();
    // one connector that names no car: the first car charges there from `day` (3 hours), the second car from an
    // hour later (2 hours), and someone is charging now (no charge of it yet: an unknown car's)
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 3, 18.4)]).unwrap();
    w.svc.store().put_session(&wall_session(&c.id, day - 60_000, 3, 20.0)).unwrap();
    let mut admin = w.s.admin().await;
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    // narrow windows around the second car's session (its start, its end) and up to now
    let theirs = day + 3_600_000;
    let windows = [
        (day - 120_000, theirs + 1_800_000),
        (theirs - 60_000, theirs + 1_800_000),
        (theirs + 3_600_000, theirs + 2 * 3_600_000 + 60_000),
        (now - 3_600_000, now),
    ];
    async fn ask(watch: &mut web::testkit::Client, windows: &[(u64, u64)]) -> Vec<Value> {
        let mut out = Vec::new();
        for (from, to) in windows {
            let r = watch.get(&format!("/api/v1/wall-connector-report?from_ms={from}&to_ms={to}")).await;
            assert_eq!(r.status, 200, "{}", r.text());
            let mut rep = r.json();
            // (the connectors' live state is the poller's, not the sessions')
            rep.as_object_mut().unwrap().remove("connectors");
            out.push(rep);
        }
        out
    }
    let before = ask(&mut watch, &windows).await;
    assert_eq!(before[0]["totals"]["sessions"], 1, "{}", before[0]);
    assert_eq!(before[0]["totals"]["efficiency"], 0.92, "{}", before[0]);

    w.db.upsert(other, &[home_charge(other, home.id, theirs, 2, 9.0)]).unwrap();
    w.svc.store().put_session(&wall_session(&c.id, theirs, 2, 10.0)).unwrap();
    w.svc.store().put_session(&open_session(&c.id, now - 1_200_000, 3.0)).unwrap();
    // an admin sees them
    let all = admin
        .get(&format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", windows[0].0, windows[0].1))
        .await
        .json();
    assert_eq!(all["totals"]["sessions"], 2, "{all}");
    let now_all =
        admin.get(&format!("/api/v1/wall-connector-report?from_ms={}&to_ms={now}", now - 3_600_000)).await.json();
    assert_eq!(now_all["items"][0]["in_progress"], true, "{now_all}");
    // the watch account gets the very same answers: no total, share, efficiency, day or item moved
    let after = ask(&mut watch, &windows).await;
    for (b, a) in before.iter().zip(&after) {
        assert_eq!(b, a);
    }
    w.svc.stop();
}

/// The made-up home of these tests (with a price), the engine told of it.
fn add_home(w: &World) -> model::Place {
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
    home
}

fn second_car(w: &World) -> CarId {
    w.engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: None,
            model: Some('Y'),
            year: Some(2024),
            display_name: Some("Made-up Second Car".into()),
        })
        .unwrap()
}

/// A home with two connectors: one for the first car only ("Garage", a session of 20 kWh while that car charged
/// there), one that names no car ("Carport", 4 kWh a day later); and the report's query over those days.
async fn two_connectors() -> (World, CarId, wallconnector::Connector, wallconnector::Connector, String) {
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let day = 1_780_000_000_000u64;
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 3, 18.4)]).unwrap();
    let draft = |name: &str, host: &str, cars: Vec<CarId>| wallconnector::Draft {
        name: name.into(),
        host: host.into(),
        cars,
        place: Some(home.id),
    };
    let mine = w.svc.add(draft("Garage", "127.0.0.1", vec![w.car])).unwrap();
    let shared = w.svc.add(draft("Carport", "127.0.0.2", vec![])).unwrap();
    w.svc.store().put_session(&wall_session(&mine.id, day - 60_000, 3, 20.0)).unwrap();
    w.svc.store().put_session(&wall_session(&shared.id, day + 86_400_000, 1, 4.0)).unwrap();
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - 86_400_000, day + 3 * 86_400_000);
    (w, other, mine, shared, q)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_report_never_shows_an_account_another_cars_connector_or_a_place_it_has_not_used() {
    let (w, other, mine, shared, q) = two_connectors().await;
    // a watch account of the second car: never the first car's connector, its sessions or totals; the place of
    // the other only where its car has been (it has not)
    let mut admin = w.s.admin().await;
    let mut watch = w.s.watch(&mut admin, &[other]).await;
    let r = watch.get(&q).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let rep = r.json();
    let ids: Vec<&str> = rep["connectors"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [shared.id.as_str()], "{rep}");
    assert_eq!(rep["all_connectors"], json!([{ "id": shared.id, "name": "Carport" }]));
    assert_eq!(rep["connectors"][0]["place"], Value::Null, "a place its cars never used: {rep}");
    // the Carport's session is an unknown car's: nothing of it for an account that does not see every car
    assert_eq!(
        (rep["totals"]["energy_kwh"].clone(), rep["totals"]["sessions"].clone()),
        (json!(0.0), json!(0)),
        "{rep}"
    );
    assert!(!rep.to_string().contains("Garage") && !rep.to_string().contains("Made-up home"), "{rep}");
    assert_eq!(watch.get(&format!("{q}&connector={}", mine.id)).await.status, 404);
    let one = watch.get(&format!("{q}&connector={}", shared.id)).await.json();
    assert_eq!(one["connectors"].as_array().unwrap().len(), 1);
    w.svc.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_report_shows_a_cars_account_its_connectors_places_and_a_chosen_one_alone() {
    let (w, _, mine, _, q) = two_connectors().await;
    // the first car's watch account sees both, the place too (its car charged there)
    let mut admin = w.s.admin().await;
    let mut first = w.s.watch(&mut admin, &[w.car]).await;
    let rep = first.get(&q).await.json();
    assert_eq!(rep["connectors"].as_array().unwrap().len(), 2, "{rep}");
    assert!(rep["connectors"].as_array().unwrap().iter().all(|c| c["place"]["name"] == "Made-up home"), "{rep}");
    // with one chosen: that one alone, and the picker's list of every one
    let rep = first.get(&format!("{q}&connector={}", mine.id)).await.json();
    assert_eq!(rep["connectors"].as_array().unwrap().len(), 1);
    assert_eq!(rep["all_connectors"].as_array().unwrap().len(), 2);
    w.svc.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_gets_only_its_own_sessions_from_the_wall() {
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let day = 1_780_000_000_000u64;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let mut admin = w.s.admin().await;
    let wall_of = |car: CarId, id: u64| format!("/api/v1/cars/c{car}/charges/{id}");

    // the first car charges AC at home while the second Supercharges: the DC charge gets nothing from the wall
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 3, 18.4)]).unwrap();
    let mut dc = home_charge(other, home.id, day, 1, 30.0);
    dc.kind = Some(model::ChargeKind::Dc);
    dc.place = None;
    w.db.upsert(other, &[dc]).unwrap();
    let s1 = wall_session(&c.id, day - 60_000, 3, 20.0);
    w.svc.store().put_session(&s1).unwrap();
    assert_eq!(admin.get(&wall_of(w.car, day)).await.json()["wall_connector"]["energy_kwh"], 20.0);
    assert_eq!(admin.get(&wall_of(other, day)).await.json()["wall_connector"], Value::Null, "a DC charge");

    // an admin says the session was the second car's: the first car's charge no longer has it
    w.svc.store().assign(&c.id, s1.id, Some(other)).unwrap();
    assert_eq!(admin.get(&wall_of(w.car, day)).await.json()["wall_connector"], Value::Null);
    w.svc.store().assign(&c.id, s1.id, None).unwrap();
    assert_eq!(admin.get(&wall_of(w.car, day)).await.json()["wall_connector"]["energy_kwh"], 20.0);

    // a connector without a place: the one AC charge then is still its session's (the second car's is DC)
    let (now_c, _) = w.svc.get(&c.id).unwrap();
    w.svc.change(&c.id, now_c.version, wallconnector::Change { place: Some(None), ..Default::default() }).unwrap();
    assert_eq!(admin.get(&wall_of(w.car, day)).await.json()["wall_connector"]["energy_kwh"], 20.0);
    assert_eq!(admin.get(&wall_of(other, day)).await.json()["wall_connector"], Value::Null, "a DC charge");
    w.svc.stop();
}

/// Brings the server's clock (it stands still from the server's start) to the real time, never back: the poller reads
/// the connector on the real clock, so a session it began after the server started is after the server's now, and the
/// reads (the report's period, the live block's window) end at the server's now.
fn to_real_time(w: &World) {
    w.s.clock_ms.fetch_max((accounts::system_clock())(), std::sync::atomic::Ordering::SeqCst);
}

/// A Now of `car` at the made-up home, charging AC or parked unplugged.
fn now_at_home(car: CarId, charging: bool) -> model::Now {
    let at = (accounts::system_clock())();
    model::Now {
        car,
        at_ms: at,
        state: Some(model::State::Online),
        driving: false,
        sample: model::Sample {
            t_ms: at,
            lat: Some(10.0),
            lon: Some(-30.0),
            soc: Some(50.0),
            charging: Some(charging),
            charge_kind: charging.then_some(model::ChargeKind::Ac),
            charge_power_kw: charging.then_some(7.7),
            ..model::Sample::default()
        },
        place: None,
        ..model::Now::default()
    }
}

/// A Now of `car` at the made-up home, plugged in but not charging.
fn plugged_at_home(car: CarId) -> model::Now {
    let mut n = now_at_home(car, false);
    n.sample.extra.plugged_in = Some(true);
    n
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_live_block_is_only_the_charging_cars_and_fails_closed() {
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    w.fake.charging.store(true, std::sync::atomic::Ordering::SeqCst);
    // a connector that names no car: any car charging at home may be the one on it
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let mut admin = w.s.admin().await;
    let mut watch = w.s.watch(&mut admin, &[other]).await;
    let live = |n: &Value| n["wall_connector"].clone();
    let now_of = |car: CarId| format!("/api/v1/cars/c{car}/now");
    w.db.set_now(now_at_home(w.car, true)).unwrap();
    w.db.set_now(now_at_home(other, false)).unwrap();
    // (a session of more than one reading: it overlaps a charge)
    assert!(until(|| w.svc.status(&c.id).session.is_some_and(|x| x.last_ms > x.start_ms)).await);
    let open = w.svc.status(&c.id).session.unwrap();
    to_real_time(&w);

    // the first car says it charges AC at home, the only car that does: the session is its own at once, before
    // its charge is built
    assert_eq!(live(&admin.get(&now_of(w.car)).await.json())["current_a"], 32.0, "at once");
    assert_eq!(live(&watch.get(&now_of(other)).await.json()), Value::Null);
    let started = (accounts::system_clock())() - 120_000;
    w.db.upsert(w.car, &[home_charge(w.car, home.id, started, 1, 5.0)]).unwrap();
    assert_eq!(live(&admin.get(&now_of(w.car)).await.json())["current_a"], 32.0);
    // the car parked beside it, not plugged in, gets nothing of it
    assert_eq!(live(&watch.get(&now_of(other)).await.json()), Value::Null);
    // nor when it says it charges too (stale, or on another charger): the charges give the session to the first
    w.db.set_now(now_at_home(other, true)).unwrap();
    assert_eq!(live(&watch.get(&now_of(other)).await.json()), Value::Null);
    assert_eq!(live(&admin.get(&now_of(w.car)).await.json())["current_a"], 32.0);

    // an admin says the session is the second car's: it is the second car's alone
    w.svc.store().assign(&c.id, open.id, Some(other)).unwrap();
    assert_eq!(live(&admin.get(&now_of(w.car)).await.json()), Value::Null);
    assert_eq!(live(&watch.get(&now_of(other)).await.json())["current_a"], 32.0);
    w.svc.store().assign(&c.id, open.id, None).unwrap();

    // current flows while the first car is plugged in but not charging: another car's charge, never shown
    w.db.set_now(plugged_at_home(w.car)).unwrap();
    assert_eq!(live(&admin.get(&now_of(w.car)).await.json()), Value::Null);
    w.db.set_now(now_at_home(w.car, true)).unwrap();
    assert_eq!(live(&admin.get(&now_of(w.car)).await.json())["current_a"], 32.0);

    // a connector without a place: still the first car's, found from its charge and its live values
    let (now_c, _) = w.svc.get(&c.id).unwrap();
    w.svc.change(&c.id, now_c.version, wallconnector::Change { place: Some(None), ..Default::default() }).unwrap();
    assert_eq!(live(&admin.get(&now_of(w.car)).await.json())["current_a"], 32.0);
    assert_eq!(live(&watch.get(&now_of(other)).await.json()), Value::Null);
    w.svc.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_connector_answers_with_its_open_session_read_for_the_part_number_like_a_read_does() {
    use std::sync::atomic::Ordering::SeqCst;
    let w = world().await;
    w.fake.north_american.store(true, SeqCst);
    let mut admin = w.s.admin().await;
    let c = w
        .svc
        .add(wallconnector::Draft { name: "Garage".into(), host: "127.0.0.1".into(), cars: vec![], place: None })
        .unwrap();
    // its part number is read: a North American one (one phase)
    assert!(until(|| w.svc.get(&c.id).unwrap().0.identity.part_number.as_deref() == Some("1457768-02-H")).await);
    // the version before saved a session of it still open, with the 3 phases and 15.0 kW it read then, and the
    // poller goes on from it as saved
    w.svc.stop();
    let now = (accounts::system_clock())();
    let mut saved = open_session(&c.id, now - 610_000, 0.5);
    (saved.phases, saved.power_peak_kw) = (Some(3), Some(15.0));
    w.svc.store().put_session(&saved).unwrap();
    w.fake.charging.store(true, SeqCst);
    w.svc.start();
    assert!(
        until(|| w.svc.status(&c.id).session.is_some_and(|s| s.id == saved.id && s.last_ms > saved.last_ms)).await,
        "the poller goes on with the saved session"
    );
    assert_eq!(w.svc.status(&c.id).session.unwrap().phases, Some(3), "the task's own copy is as saved");

    // a read says one phase
    let one = format!("{T}/wc1");
    let got = admin.get(&one).await.json();
    assert_eq!(got["session"]["phases"], 1, "{got}");
    // and so does the answer to a change (it was the poller's own copy, 3 phases)
    let r = admin
        .patch(&one, json!({ "version": got["version"], "name": "Carport", "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let changed = r.json();
    assert_eq!(changed["name"], "Carport");
    assert_eq!(changed["session"]["phases"], 1, "{changed}");
    assert_eq!(changed["session"]["id"], got["session"]["id"]);
    w.svc.stop();
}

/// Waits up to 5 s for `f` to hold.
async fn until(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..100 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// A session of `hours` at `amps` (240 V): its peak power is `amps` × 240 W.
fn wall_session_at(connector: &str, start: u64, hours: u64, kwh: f64, amps: f64) -> wallconnector::Session {
    let mut s = wallconnector::Session::start(connector, start);
    let v = wallconnector::Vitals {
        contactor_closed: Some(true),
        vehicle_connected: Some(true),
        vehicle_current_a: Some(amps),
        grid_v: Some(240.0),
        session_energy_wh: Some(kwh * 1000.0),
        ..Default::default()
    };
    s.add(start, &wallconnector::Vitals { session_energy_wh: Some(0.0), session_s: Some(0), ..v.clone() });
    s.add(start + hours * 3_600_000 - 60_000, &wallconnector::Vitals { session_s: Some(hours * 3_600 - 60), ..v });
    s.end(start + hours * 3_600_000);
    s
}

/// The report's sessions by start: (car, car_by, unknown_why).
async fn picks(c: &mut web::testkit::Client, q: &str) -> Vec<(u64, Value, Value, Value)> {
    let r = c.get(q).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut v: Vec<(u64, Value, Value, Value)> = r.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["start_ms"].as_u64().unwrap(), i["car"].clone(), i["car_by"].clone(), i["unknown_why"].clone()))
        .collect();
    v.sort_by_key(|x| x.0);
    v
}

/// The connector's sessions are given their car without an admin: one car, two cars at different times, two at
/// once told apart by power, a charge without a position, a charge built before its place was saved, a car asleep
/// in the middle of the session, the connector's place unset; truly alike charges stay unknown and say why (to an
/// account that sees every car only); a car found is kept once the session ended, an admin's word still wins and
/// can be taken back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sessions_car_is_picked_without_an_admin() {
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let (a, b) = (format!("c{}", w.car), format!("c{other}"));
    let day = 1_780_000_000_000u64;
    const H: u64 = 3_600_000;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let put = |s: wallconnector::Session| w.svc.store().put_session(&s).unwrap();
    let charge = |car: CarId, start: u64, hours: u64, kwh: f64, kw: f64| {
        let mut ch = home_charge(car, home.id, start, hours, kwh);
        ch.power_max_kw = Some(kw);
        ch
    };
    // 1. one car charging then
    put(wall_session_at(&c.id, day, 2, 15.0, 32.0));
    w.db.upsert(w.car, &[charge(w.car, day + 60_000, 2, 13.8, 7.7)]).unwrap();
    // 2. the two cars at home at different times
    put(wall_session_at(&c.id, day + 4 * H, 1, 7.0, 32.0));
    w.db.upsert(other, &[charge(other, day + 4 * H + 30_000, 1, 6.5, 7.6)]).unwrap();
    // 3. both at once on the connector's day: the one drawing 11.5 kW is the one on it (the other on a 7 kW
    //    charger next door, its position unknown)
    put(wall_session_at(&c.id, day + 8 * H, 2, 23.0, 48.0));
    let mut beside = charge(w.car, day + 8 * H, 2, 13.0, 7.2);
    beside.position = None;
    beside.place = None;
    w.db.upsert(w.car, &[beside]).unwrap();
    w.db.upsert(other, &[charge(other, day + 8 * H + 60_000, 2, 21.0, 11.4)]).unwrap();
    // 4. a charge without a position (the car did not say where it was)
    put(wall_session_at(&c.id, day + 12 * H, 1, 7.0, 32.0));
    let mut nowhere = charge(other, day + 12 * H, 1, 6.4, 7.6);
    nowhere.position = None;
    nowhere.place = None;
    w.db.upsert(other, &[nowhere]).unwrap();
    // 5. a charge built before the place was saved (no place kept on it; its position is at home)
    put(wall_session_at(&c.id, day + 14 * H, 1, 7.0, 32.0));
    let mut before = charge(w.car, day + 14 * H, 1, 6.3, 7.7);
    before.place = None;
    w.db.upsert(w.car, &[before]).unwrap();
    // 6. the car asleep in the middle: its charge in two parts
    put(wall_session_at(&c.id, day + 16 * H, 3, 21.0, 32.0));
    w.db.upsert(
        other,
        &[charge(other, day + 16 * H, 1, 7.0, 7.7), charge(other, day + 17 * H + 20 * 60_000, 1, 6.0, 7.7)],
    )
    .unwrap();
    // 7. two alike charges at once, both at home: no way to tell
    put(wall_session_at(&c.id, day + 20 * H, 1, 7.0, 32.0));
    w.db.upsert(w.car, &[charge(w.car, day + 20 * H, 1, 6.4, 7.7)]).unwrap();
    w.db.upsert(other, &[charge(other, day + 20 * H, 1, 6.4, 7.7)]).unwrap();
    // 8. a car charging at another place then (its position far away) is never a Wall Connector's
    put(wall_session_at(&c.id, day + 22 * H, 1, 7.0, 32.0));
    let mut away = charge(w.car, day + 22 * H, 1, 6.4, 7.7);
    away.position = Some(model::Position { lat: 10.2, lon: -30.0, ..model::Position::default() });
    away.place = None;
    w.db.upsert(w.car, &[away]).unwrap();

    // 9. the second car plugs in 3 minutes after the first one left: the first's charge (widened for the clocks)
    //    touches the session, but it is not the one; the second's charge has not come in
    put(wall_session_at(&c.id, day + 24 * H, 2, 14.0, 32.0));
    let mut left = charge(w.car, day + 23 * H, 1, 6.4, 7.7);
    left.end_ms = day + 24 * H + 3 * 60_000;
    left.id = day + 23 * H + 1;
    w.db.upsert(w.car, &[left]).unwrap();

    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 30 * H);
    let mut admin = w.s.admin().await;
    let auto = json!("auto");
    let got = picks(&mut admin, &q).await;
    let want = vec![
        (day, json!(a), auto.clone(), Value::Null),
        (day + 4 * H, json!(b), auto.clone(), Value::Null),
        (day + 8 * H, json!(b), auto.clone(), Value::Null),
        (day + 12 * H, json!(b), auto.clone(), Value::Null),
        (day + 14 * H, json!(a), auto.clone(), Value::Null),
        (day + 16 * H, json!(b), auto.clone(), Value::Null),
        (day + 20 * H, Value::Null, json!("unknown"), json!("several")),
        (day + 22 * H, Value::Null, json!("unknown"), json!("no_charge")),
        (day + 24 * H, Value::Null, json!("unknown"), json!("no_charge")),
    ];
    assert_eq!(got, want);
    // the car asleep in the middle: both parts of its charge go with the session (pack kWh, and each part's page)
    let rep = admin.get(&q).await.json();
    let six = rep["items"].as_array().unwrap().iter().find(|i| i["start_ms"] == day + 16 * H).unwrap().clone();
    assert_eq!(six["pack_kwh"], 13.0, "{six}");
    // (each its share of the wall's 21 kWh, by its energy into the pack, and the same efficiency)
    for (part, pack) in [(day + 16 * H, 7.0), (day + 17 * H + 20 * 60_000, 6.0)] {
        let wall = admin.get(&format!("/api/v1/cars/{b}/charges/{part}")).await.json()["wall_connector"].clone();
        let kwh = wall["energy_kwh"].as_f64().unwrap();
        assert!((kwh - 21.0 * pack / 13.0).abs() < 1e-6, "{part}: {wall}");
        assert_eq!(wall["efficiency"], 0.619, "{part}: {wall}");
    }

    // the connector's place unset: the cars' charges still tell (session 8's charge is then a candidate too)
    let (now_c, _) = w.svc.get(&c.id).unwrap();
    w.svc.change(&c.id, now_c.version, wallconnector::Change { place: Some(None), ..Default::default() }).unwrap();
    let unset = picks(&mut admin, &q).await;
    assert_eq!(unset[0].1, json!(a));
    assert_eq!(unset[1].1, json!(b));
    assert_eq!(unset[7].1, json!(a), "no place to tell it is elsewhere");
    let (now_c, _) = w.svc.get(&c.id).unwrap();
    w.svc
        .change(&c.id, now_c.version, wallconnector::Change { place: Some(Some(home.id)), ..Default::default() })
        .unwrap();

    // an admin of the first car alone: the second car's sessions are not there, and an unknown one does not say
    // that other cars charged
    let mut some = w.s.admin_of(&mut admin, &[w.car]).await;
    let mine = picks(&mut some, &q).await;
    assert!(mine.iter().all(|x| x.1 != json!(b)), "{mine:?}");
    assert!(mine.iter().all(|x| x.3.is_null()), "{mine:?}");

    // kept once ended: a rebuild that dates the first car's charge elsewhere no longer moves session 1
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 30 * H);
    let kept = w.svc.sessions(&c.id).unwrap();
    let one = kept.iter().find(|s| s.id == day).unwrap();
    assert_eq!((one.car, one.assigned), (Some(w.car), false));
    // a car not known to be at the place (its charge has no position) is kept only later: another car's charge at
    // the place may still come in
    assert!(kept.iter().find(|s| s.id == day + 12 * H).unwrap().car.is_none());
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 12 * H + 3 * 86_400_000 - 60_000);
    let later = w.svc.sessions(&c.id).unwrap();
    assert_eq!(later.iter().find(|s| s.id == day + 12 * H).unwrap().car, Some(other));
    w.db.delete::<model::Charge>(w.car, &[day + 60_000]).unwrap();
    assert_eq!(picks(&mut admin, &q).await[0].1, json!(a), "kept");
    assert!(kept.iter().find(|s| s.id == day + 20 * H).unwrap().car.is_none(), "an unknown car's is not kept");
    // an admin's word wins and stays distinct; taking it back works it out again
    let path = format!("{T}/{}/sessions/{day}/car", c.id);
    let r = admin.put(&path, json!({ "car": b })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(picks(&mut admin, &q).await[0].2, json!("admin"));
    let r = admin.put(&path, json!({ "car": null })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let back = picks(&mut admin, &q).await;
    assert_eq!((back[0].1.clone(), back[0].2.clone()), (Value::Null, json!("unknown")), "its charge is gone now");
    // a car kept without an admin can be taken back too, and that is audited
    let kept = w.svc.sessions(&c.id).unwrap();
    assert_eq!(kept.iter().find(|s| s.id == day + 4 * H).unwrap().car, Some(other));
    let path = format!("{T}/{}/sessions/{}/car", c.id, day + 4 * H);
    let r = admin.put(&path, json!({ "car": null })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(w.svc.sessions(&c.id).unwrap().iter().find(|s| s.id == day + 4 * H).unwrap().car.is_none());
    let audit = admin.get("/api/v1/audit?limit=50").await.json();
    let n =
        audit["items"].as_array().unwrap().iter().filter(|e| e["action"] == "wall-connector-session-assigned").count();
    assert_eq!(n, 3, "said, taken back, and the kept car taken back: {audit}");
    w.svc.stop();
}

/// An admin limited to some cars is told nothing of the other cars at the Wall Connectors: not a connector that
/// charges only other cars, not an unknown car's session (it may be any car's), and they change the car of none
/// but their own cars' sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_of_some_cars_sees_and_changes_only_their_cars_sessions() {
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let day = 1_780_000_000_000u64;
    const H: u64 = 3_600_000;
    let draft = |name: &str, host: &str, cars: Vec<CarId>| wallconnector::Draft {
        name: name.into(),
        host: host.into(),
        cars,
        place: Some(home.id),
    };
    let shared = w.svc.add(draft("Carport", "127.0.0.1", vec![])).unwrap();
    let theirs = w.svc.add(draft("Hidden Garage", "127.0.0.2", vec![other])).unwrap();
    // on the shared one: a session of the first car, one of the second, one no car is known for
    w.svc.store().put_session(&wall_session(&shared.id, day, 1, 7.0)).unwrap();
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 1, 6.4)]).unwrap();
    w.svc.store().put_session(&wall_session(&shared.id, day + 3 * H, 1, 7.0)).unwrap();
    w.db.upsert(other, &[home_charge(other, home.id, day + 3 * H, 1, 6.4)]).unwrap();
    w.svc.store().put_session(&wall_session(&shared.id, day + 6 * H, 1, 7.0)).unwrap();
    w.svc.store().put_session(&wall_session(&theirs.id, day + 9 * H, 1, 9.0)).unwrap();
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 12 * H);
    let mut admin = w.s.admin().await;
    let all = admin.get(&q).await.json();
    assert_eq!(all["totals"]["sessions"], 4, "{all}");
    let mut some = w.s.admin_of(&mut admin, &[w.car]).await;
    let r = some.get(&q).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let rep = r.json();
    let t = rep.to_string();
    assert!(!t.contains("Hidden Garage") && !t.contains(&theirs.id) && !t.contains(&format!("\"c{other}\"")), "{t}");
    assert_eq!(rep["totals"]["sessions"], 1, "only their car's session: {rep}");
    assert_eq!(rep["unknown"], Value::Null, "{rep}");
    assert_eq!(rep["items"][0]["car"], json!(format!("c{}", w.car)));
    assert_eq!(
        some.get(&format!("{q}&connector={}", theirs.id)).await.code().as_deref(),
        Some("no_such_wall_connector")
    );
    // the car of a session: only their own car's
    let path = |c: &str, s: u64| format!("{T}/{c}/sessions/{s}/car");
    let mine = format!("c{}", w.car);
    for (c, s) in [(&shared.id, day + 3 * H), (&shared.id, day + 6 * H)] {
        let r = some.put(&path(c, s), json!({ "car": mine })).await;
        assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_session")), "{s}: {}", r.text());
    }
    let r = some.put(&path(&theirs.id, day + 9 * H), json!({ "car": mine })).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_wall_connector")));
    let r = some.put(&path(&shared.id, day), json!({ "car": mine })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.get(&q).await.json()["totals"]["sessions"], 4);

    // the connectors' own settings, reads and session logs: only one that names their cars alone; no change at all
    let own = w.svc.add(draft("Their garage", "127.0.0.3", vec![w.car])).unwrap();
    let ids = |v: &Value| {
        v["items"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    assert_eq!(ids(&admin.get(T).await.json()).len(), 3);
    let r = some.get(T).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(ids(&r.json()), vec![own.id.clone()]);
    assert!(!r.text().contains("Hidden Garage") && !r.text().contains("Carport"), "{}", r.text());
    for id in [&shared.id, &theirs.id] {
        for p in [
            format!("{T}/{id}"),
            format!("{T}/{id}/readings"),
            format!("{T}/{id}/sessions"),
            format!("{T}/{id}/sessions/{day}"),
        ] {
            let r = some.get(&p).await;
            assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_wall_connector")), "{p}");
        }
    }
    assert_eq!(some.get(&format!("{T}/{}", own.id)).await.status, 200);
    let pw = "a long enough password here";
    for (m, p, body) in [
        ("POST", T.to_string(), json!({ "name": "X", "host": "127.0.0.9", "confirm_password": pw })),
        ("POST", format!("{T}/test"), json!({ "host": "127.0.0.9" })),
        ("PATCH", format!("{T}/{}", own.id), json!({ "version": own.version, "paused": true, "confirm_password": pw })),
        ("DELETE", format!("{T}/{}", own.id), json!({ "version": own.version, "confirm_password": pw })),
    ] {
        let r = match m {
            "POST" => some.post(&p, body).await,
            "PATCH" => some.patch(&p, body).await,
            _ => some.delete(&p, body).await,
        };
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{m} {p}: {}", r.text());
    }
    let r = some
        .patch(&format!("{T}/{}", theirs.id), json!({ "version": 1, "paused": true, "confirm_password": pw }))
        .await;
    assert_eq!(r.code().as_deref(), Some("no_such_wall_connector"));
    w.svc.stop();
}

/// A charge that spans two sessions (the car unplugged and plugged in again while it charged) gives each its share
/// of the pack's energy, never the whole to both; and an admin can say a session was none of the cars here (a
/// guest's car): no car is looked for again, it is not an unknown car's, and it can be taken back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_charge_is_split_and_a_guests_session_stays_a_guests() {
    let w = world().await;
    let home = add_home(&w);
    let day = 1_780_000_000_000u64;
    const H: u64 = 3_600_000;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    // one charge of 2 h and 13 kWh into the pack; two sessions of 1 h each over it
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 2, 13.0)]).unwrap();
    w.svc.store().put_session(&wall_session_at(&c.id, day, 1, 7.0, 32.0)).unwrap();
    w.svc.store().put_session(&wall_session_at(&c.id, day + H, 1, 7.0, 32.0)).unwrap();
    // a session no car of ours charged (a guest's), at another time
    w.svc.store().put_session(&wall_session_at(&c.id, day + 5 * H, 1, 9.0, 32.0)).unwrap();
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 10 * H);
    let mut admin = w.s.admin().await;
    let rep = admin.get(&q).await.json();
    let item = |rep: &Value, start: u64| {
        rep["items"].as_array().unwrap().iter().find(|i| i["start_ms"] == start).unwrap().clone()
    };
    let (a, b) = (item(&rep, day), item(&rep, day + H));
    let pack = a["pack_kwh"].as_f64().unwrap() + b["pack_kwh"].as_f64().unwrap();
    assert!((pack - 13.0).abs() < 0.05, "each its share, 13 kWh in all: {a} {b}");
    assert!((a["pack_kwh"].as_f64().unwrap() - 6.5).abs() < 0.1, "{a}");
    assert_eq!(rep["unknown"]["sessions"], 1, "the guest's, before an admin says so: {rep}");

    // the guest's
    let path = format!("{T}/{}/sessions/{}/car", c.id, day + 5 * H);
    let r = admin.put(&path, json!({ "car": "none" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["car"].clone(), r.json()["assigned"].clone()), (json!("none"), json!(true)));
    let rep = admin.get(&q).await.json();
    let g = item(&rep, day + 5 * H);
    assert_eq!((g["car"].clone(), g["car_by"].clone(), g["guest"].clone()), (Value::Null, json!("admin"), json!(true)));
    assert_eq!(rep["unknown"], Value::Null, "{rep}");
    assert_eq!(rep["guest"]["sessions"], 1, "{rep}");
    // a car of ours charging then would change nothing: no car is looked for again, kept or not
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day + 5 * H, 1, 8.0)]).unwrap();
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 9 * H);
    assert_eq!(item(&admin.get(&q).await.json(), day + 5 * H)["guest"], true);
    let audit = admin.get("/api/v1/audit?limit=20").await.json();
    assert!(audit.to_string().contains("none of the cars here"), "{audit}");
    // taken back: worked out again
    let r = admin.put(&path, json!({ "car": null })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let g = item(&admin.get(&q).await.json(), day + 5 * H);
    assert_eq!((g["car"].clone(), g["guest"].clone()), (json!(format!("c{}", w.car)), json!(false)));
    w.svc.stop();
}

/// A made-up session of `connector` from `start` for `minutes`, `kwh` from the wall at 32 A.
fn wall_session_min(connector: &str, start: u64, minutes: u64, kwh: f64) -> wallconnector::Session {
    let mut s = wallconnector::Session::start(connector, start);
    let v = wallconnector::Vitals {
        contactor_closed: Some(true),
        vehicle_connected: Some(true),
        vehicle_current_a: Some(32.0),
        grid_v: Some(240.0),
        session_energy_wh: Some(kwh * 1000.0),
        ..Default::default()
    };
    s.add(start, &wallconnector::Vitals { session_energy_wh: Some(0.0), session_s: Some(0), ..v.clone() });
    s.add(start + minutes * 60_000 - 60_000, &wallconnector::Vitals { session_s: Some(minutes * 60 - 60), ..v });
    s.end(start + minutes * 60_000);
    s
}

/// A charge split unevenly across two sessions (the car unplugged and plugged in again after half an hour of two
/// hours): each session is weighed against its own share of the charge's energy, not the whole, so the short one
/// is the car's too; at the connector's place, and on a connector whose place is not known (which asks more alike
/// figures).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_uneven_split_of_a_charge_gives_both_sessions_the_car() {
    let w = world().await;
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    let day = 1_780_000_000_000u64;
    const H: u64 = 3_600_000;
    const M: u64 = 60_000;
    let garage = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let carport = w
        .svc
        .add(wallconnector::Draft { name: "Carport".into(), host: "127.0.0.2".into(), cars: vec![], place: None })
        .unwrap();
    // 2 h into the pack (13 kWh added, 15 kWh used); the wall's sessions of 30 and 90 minutes, 3.5 and 10.5 kWh
    let later = day + 3 * 24 * H;
    for (c, start) in [(&garage.id, day), (&carport.id, later)] {
        let mut ch = home_charge(w.car, home.id, start, 2, 13.0);
        ch.energy_used_kwh = Some(15.0);
        w.db.upsert(w.car, &[ch]).unwrap();
        w.svc.store().put_session(&wall_session_min(c, start, 30, 3.5)).unwrap();
        w.svc.store().put_session(&wall_session_min(c, start + 30 * M, 90, 10.5)).unwrap();
    }
    let mut admin = w.s.admin().await;
    for (c, start) in [(&garage.id, day), (&carport.id, later)] {
        let q = format!("/api/v1/wall-connector-report?connector={c}&from_ms={}&to_ms={}", start - H, start + 4 * H);
        let auto = (json!(a), json!("auto"), Value::Null);
        assert_eq!(
            picks(&mut admin, &q).await,
            vec![(start, auto.0.clone(), auto.1.clone(), auto.2.clone()), (start + 30 * M, auto.0, auto.1, auto.2)],
            "{c}"
        );
    }
    w.svc.stop();
}

/// One car cannot charge on two Wall Connectors at once: two connectors at one place (a power-sharing pair, both
/// naming no car), the car charging on the first while a guest charges on the second, give the car to the first's
/// session alone (the one it matches best); the second's is an unknown car's, also once the first's car is kept,
/// and whichever connector the report is asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_car_is_not_given_to_two_connectors_sessions_at_once() {
    let w = world().await;
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    let day = 1_780_000_000_000u64;
    const H: u64 = 3_600_000;
    const M: u64 = 60_000;
    let add = |name: &str, host: &str| {
        w.svc
            .add(wallconnector::Draft { name: name.into(), host: host.into(), cars: vec![], place: Some(home.id) })
            .unwrap()
    };
    let (w1, w2) = (add("Garage left", "127.0.0.1"), add("Garage right", "127.0.0.2"));
    // the car: 18:00 to 22:00 on the first, 20 kWh into the pack; a guest on the second, 18:30 to 21:30, 15 kWh
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 4, 20.0)]).unwrap();
    w.svc.store().put_session(&wall_session_at(&w1.id, day, 4, 22.0, 32.0)).unwrap();
    w.svc.store().put_session(&wall_session_min(&w2.id, day + 30 * M, 180, 15.0)).unwrap();
    let mut admin = w.s.admin().await;
    let q = |c: &str| format!("/api/v1/wall-connector-report?connector={c}&from_ms={}&to_ms={}", day - H, day + 6 * H);
    let unknown = (Value::Null, json!("unknown"), json!("no_charge"));
    let check = |got: Vec<(u64, Value, Value, Value)>, want: (u64, Value, Value, Value)| assert_eq!(got, vec![want]);
    for _ in 0..2 {
        check(picks(&mut admin, &q(&w1.id)).await, (day, json!(a), json!("auto"), Value::Null));
        check(
            picks(&mut admin, &q(&w2.id)).await,
            (day + 30 * M, unknown.0.clone(), unknown.1.clone(), unknown.2.clone()),
        );
        // the first's car kept: the second's still has none
        web::resources::wall_connector::remember_cars_at(&w.s.app, day + 9 * H);
    }
    let all =
        admin.get(&format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H)).await.json();
    assert_eq!(all["unknown"]["sessions"], 1, "{all}");
    w.svc.stop();
}

/// A car at the connector's place is not picked on its times alone: its charge's energy must be not unlike the
/// session's. A charge that ends a little into the next session is the first one's alone: how much they share is
/// told on their own times (the clocks' skew lets a charge be found, it adds no time shared), and one charge is
/// not given to two sessions unless it holds most of each.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sessions_car_needs_alike_figures_and_a_charge_is_one_sessions() {
    let w = world().await;
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    let day = 1_780_000_000_000u64;
    const H: u64 = 3_600_000;
    const M: u64 = 60_000;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let put = |s: wallconnector::Session| w.svc.store().put_session(&s).unwrap();
    // 1. at home at the time, but 2 kWh into the pack of 15 from the wall: not it
    put(wall_session_at(&c.id, day, 2, 15.0, 32.0));
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 2, 2.0)]).unwrap();
    // 2. two sessions one after the other; a short charge of the car (its energy not known) ends 10 minutes into the
    //    second: it is the first's
    put(wall_session_at(&c.id, day + 4 * H, 2, 15.0, 32.0));
    put(wall_session_at(&c.id, day + 6 * H, 2, 15.0, 32.0));
    let mut short = home_charge(w.car, home.id, day + 6 * H - 12 * M, 1, 1.0);
    short.end_ms = day + 6 * H + 10 * M;
    short.energy_added_kwh = None;
    w.db.upsert(w.car, &[short]).unwrap();

    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 10 * H);
    let mut admin = w.s.admin().await;
    let got = picks(&mut admin, &q).await;
    let unknown = (Value::Null, json!("unknown"), json!("no_charge"));
    let want = vec![
        (day, unknown.0.clone(), unknown.1.clone(), unknown.2.clone()),
        (day + 4 * H, json!(a), json!("auto"), Value::Null),
        (day + 6 * H, unknown.0.clone(), unknown.1.clone(), unknown.2.clone()),
    ];
    assert_eq!(got, want);
    // a window that leaves out the first session: the second gets what it gets in a wider one
    let narrow = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day + 6 * H, day + 7 * H);
    assert_eq!(picks(&mut admin, &narrow).await, want[2..].to_vec());
}

/// The car found for the session going on is written down by the server's upkeep (not kept: it may still change), so
/// that a restart (the car's Now no longer saying it charges, no charge of it built yet) does not lose it; evidence
/// that tells another car changes it; an admin's word wins over it, and taking the word back works it out again from
/// nothing found before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_car_found_for_an_open_session_survives_a_restart_and_better_evidence_or_a_word_changes_it() {
    use std::sync::atomic::Ordering::SeqCst;
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let (a, b) = (format!("c{}", w.car), format!("c{other}"));
    w.fake.charging.store(true, SeqCst);
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let mut admin = w.s.admin().await;
    w.db.set_now(now_at_home(w.car, true)).unwrap();
    w.db.set_now(now_at_home(other, false)).unwrap();
    assert!(until(|| w.svc.status(&c.id).session.is_some_and(|x| x.last_ms > x.start_ms)).await);
    let open = w.svc.status(&c.id).session.unwrap();
    to_real_time(&w);
    let now = (accounts::system_clock())();
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", now - 3_600_000, now + 60_000);
    let said = |w: &World| {
        let s = w.svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == open.id).unwrap();
        (s.car, s.assigned, s.auto_car)
    };
    let car_by = |p: &[(u64, Value, Value, Value)]| (p[0].1.clone(), p[0].2.clone());

    // the first car says it charges at home, the only one: it is the car, and it is written down, not kept
    let p = picks(&mut admin, &q).await;
    assert_eq!(car_by(&p), (json!(a), json!("auto")), "{p:?}");
    assert_eq!(said(&w), (None, false, None));
    web::resources::wall_connector::remember_cars(&w.s.app);
    assert_eq!(said(&w), (None, false, Some(w.car)));

    // the server restarts: the car's Now no longer says it charges and no charge of it is built, yet it is the car
    w.svc.stop();
    w.db.set_now(now_at_home(w.car, false)).unwrap();
    w.svc.start();
    let p = picks(&mut admin, &q).await;
    assert_eq!(car_by(&p), (json!(a), json!("auto")), "{p:?}");
    assert!(until(|| w.svc.status(&c.id).session.is_some_and(|x| x.id == open.id && x.last_ms > open.last_ms)).await);
    let p = picks(&mut admin, &q).await;
    assert_eq!(car_by(&p), (json!(a), json!("auto")), "{p:?}");
    assert_eq!(said(&w), (None, false, Some(w.car)), "the poller's saves leave it");

    // better evidence changes it: the second car says it charges at home with the connector's power
    w.db.set_now(now_at_home(other, true)).unwrap();
    let p = picks(&mut admin, &q).await;
    assert_eq!(car_by(&p), (json!(b), json!("auto")), "{p:?}");
    web::resources::wall_connector::remember_cars(&w.s.app);
    assert_eq!(said(&w), (None, false, Some(other)));

    // an admin's word wins and leaves no car found; taken back, it is worked out again from nothing: no car is told
    let path = format!("{T}/{}/sessions/{}/car", c.id, open.id);
    let r = admin.put(&path, json!({ "car": a })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let p = picks(&mut admin, &q).await;
    assert_eq!(car_by(&p), (json!(a), json!("admin")), "{p:?}");
    assert_eq!(said(&w), (Some(w.car), true, None));
    web::resources::wall_connector::remember_cars(&w.s.app);
    assert_eq!(said(&w), (Some(w.car), true, None), "nothing is written down over a word");
    w.db.set_now(now_at_home(other, false)).unwrap();
    let r = admin.put(&path, json!({ "car": null })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let p = picks(&mut admin, &q).await;
    assert_eq!((car_by(&p), p[0].3.clone()), ((Value::Null, json!("unknown")), json!("no_charge")), "{p:?}");
    w.svc.stop();
}

/// The car found for an open session from its live values, while another car's Now had not yet said it charges, does
/// not settle a tie once both say it with the same figures (no charge of either is built yet): the session is unknown
/// (several), and what was written down is left as it was; when the second stops charging, the first is the car again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_car_found_from_live_values_does_not_settle_a_tie_of_cars_told_by_their_live_values_alone() {
    use std::sync::atomic::Ordering::SeqCst;
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    w.fake.charging.store(true, SeqCst);
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let mut admin = w.s.admin().await;
    // the first car says it charges at home, the second's Now is late
    w.db.set_now(now_at_home(w.car, true)).unwrap();
    w.db.set_now(now_at_home(other, false)).unwrap();
    assert!(until(|| w.svc.status(&c.id).session.is_some_and(|x| x.last_ms > x.start_ms)).await);
    let open = w.svc.status(&c.id).session.unwrap();
    to_real_time(&w);
    let now = (accounts::system_clock())();
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", now - 3_600_000, now + 60_000);
    let said = |w: &World| w.svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == open.id).unwrap().auto_car;
    let charged =
        |w: &World| w.svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == open.id).unwrap().auto_charged;
    assert_eq!(picks(&mut admin, &q).await[0].1, json!(a));
    web::resources::wall_connector::remember_cars(&w.s.app);
    assert_eq!(said(&w), Some(w.car));
    assert!(!charged(&w), "found from its live values alone: no charge of it is built");

    // the second car's Now catches up with the same figures: nothing tells them apart, the first is not the car
    w.db.set_now(now_at_home(other, true)).unwrap();
    for _ in 0..2 {
        let p = picks(&mut admin, &q).await;
        assert_eq!((p[0].1.clone(), p[0].2.clone(), p[0].3.clone()), (Value::Null, json!("unknown"), json!("several")));
        web::resources::wall_connector::remember_cars(&w.s.app);
        assert_eq!(said(&w), Some(w.car), "what was written down is left as it was");
        assert!(!charged(&w));
    }

    // the second car stops charging: the first is the one that charges, as before
    w.db.set_now(now_at_home(other, false)).unwrap();
    assert_eq!(picks(&mut admin, &q).await[0].1, json!(a));
    w.svc.stop();
}

/// A car found for an open session because its live values say it charges here, while a charge of it that belongs to
/// the session is weak (it charged on another charger at the place: its pack took far more than this wall gave), was
/// told by its live values alone: the upkeep writes it down as found from live values, not with a charge, so it settles
/// no tie of charges later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_its_live_values_alone_make_strong_over_a_weak_charge_is_noted_as_found_from_live_values() {
    use std::sync::atomic::Ordering::SeqCst;
    const H: u64 = 3_600_000;
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    w.fake.charging.store(true, SeqCst);
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let mut admin = w.s.admin().await;
    // the first car says it charges at home, the second's Now is late
    w.db.set_now(now_at_home(w.car, true)).unwrap();
    w.db.set_now(now_at_home(other, false)).unwrap();
    assert!(until(|| w.svc.status(&c.id).session.is_some_and(|x| x.last_ms > x.start_ms)).await);
    let open = w.svc.status(&c.id).session.unwrap();
    // its charge at home over the session: 20 kWh into the pack, far from the wall's few Wh, so a weak case
    w.db.upsert(w.car, &[home_charge(w.car, home.id, open.start_ms - H, 2, 20.0)]).unwrap();
    to_real_time(&w);
    let now = (accounts::system_clock())();
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", now - 3_600_000, now + 60_000);
    let state = |w: &World| {
        let s = w.svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == open.id).unwrap();
        (s.car, s.auto_car, s.auto_charged)
    };
    assert_eq!(picks(&mut admin, &q).await[0].1, json!(a));
    for _ in 0..2 {
        web::resources::wall_connector::remember_cars(&w.s.app);
        assert_eq!(state(&w), (None, Some(w.car), false), "its weak charge did not tell it: its live values did");
    }
    w.svc.stop();
}

/// A car marked sold is never one of the cars a session is told from: its stale "charging" Now neither is picked nor
/// makes the car in use ambiguous, nor do its charges (a session kept for it before it was sold still names it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sold_car_is_never_a_candidate_for_a_session_and_makes_none_ambiguous() {
    use std::sync::atomic::Ordering::SeqCst;
    let w = world().await;
    let sold = second_car(&w);
    let home = add_home(&w);
    let (a, b) = (format!("c{}", w.car), format!("c{sold}"));
    let day = 1_780_000_000_000u64;
    const H: u64 = 3_600_000;
    w.fake.charging.store(true, SeqCst);
    // (a connector that names no car: every car was looked at, the sold one too, before)
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let mut admin = w.s.admin().await;
    let r = admin
        .patch(&format!("/api/v1/cars/{b}"), json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    // both say they charge at home with the connector's power (the sold car's Now is a stale one from before the sale)
    w.db.set_now(now_at_home(w.car, true)).unwrap();
    w.db.set_now(now_at_home(sold, true)).unwrap();
    assert!(until(|| w.svc.status(&c.id).session.is_some_and(|x| x.last_ms > x.start_ms)).await);
    to_real_time(&w);
    let now = (accounts::system_clock())();
    let open = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", now - 3_600_000, now + 60_000);
    let p = picks(&mut admin, &open).await;
    assert_eq!((p[0].1.clone(), p[0].2.clone(), p[0].3.clone()), (json!(a), json!("auto"), Value::Null), "{p:?}");
    // only the sold car says it charges: no car is told, never the sold one
    w.db.set_now(now_at_home(w.car, false)).unwrap();
    let p = picks(&mut admin, &open).await;
    assert_eq!((p[0].1.clone(), p[0].2.clone(), p[0].3.clone()), (Value::Null, json!("unknown"), json!("no_charge")));

    // closed sessions: one only the sold car's charge fits is no car's; one kept for it before it was sold names it
    let put = |s: wallconnector::Session| w.svc.store().put_session(&s).unwrap();
    put(wall_session_at(&c.id, day, 2, 15.0, 32.0));
    w.db.upsert(sold, &[home_charge(sold, home.id, day + 60_000, 2, 13.8)]).unwrap();
    let mut kept = wall_session_at(&c.id, day + 4 * H, 2, 15.0, 32.0);
    kept.car = Some(sold);
    put(kept);
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 10 * H);
    let got = picks(&mut admin, &q).await;
    assert_eq!(
        got,
        vec![
            (day, Value::Null, json!("unknown"), json!("no_charge")),
            (day + 4 * H, json!(b), json!("auto"), Value::Null),
        ]
    );
    // the car in use charging there then is picked as before
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day + 60_000, 2, 13.8)]).unwrap();
    assert_eq!(picks(&mut admin, &q).await[0].1, json!(a));
    w.svc.stop();
}

/// A charge split in two by a restart, the part before it with no energy: the wall's energy is weighed for the time
/// that has one, so the car's charge still tells its session (without it the pack's energy of the second part alone
/// is far below the wall's and the car is no one's).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_split_by_a_restart_still_gives_its_session_the_car() {
    let w = world().await;
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    let day = 1_780_000_000_000u64;
    const H: u64 = 3_600_000;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    // 3 hours, 21 kWh from the wall; the car's charge: the first 2.5 hours (no energy counted), then 3 kWh in half an hour
    w.svc.store().put_session(&wall_session_at(&c.id, day, 3, 21.0, 32.0)).unwrap();
    let mut first = home_charge(w.car, home.id, day, 3, 0.0);
    first.end_ms = day + 5 * H / 2;
    first.energy_added_kwh = None;
    let mut second = home_charge(w.car, home.id, day + 5 * H / 2, 1, 3.0);
    second.end_ms = day + 3 * H;
    w.db.upsert(w.car, &[first, second]).unwrap();
    let mut admin = w.s.admin().await;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H);
    let p = picks(&mut admin, &q).await;
    assert_eq!(p, vec![(day, json!(a), json!("auto"), Value::Null)]);
    w.svc.stop();
}

/// A car marked sold is left out of the cars a session is looked for, not out of its charges: a session kept for it
/// before it was sold still has its charge (the report's pack energy, efficiency and the charge's id), and the
/// charge's page its energy from the wall.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_kept_for_a_sold_car_keeps_its_charge_and_the_charge_page_its_wall_energy() {
    let w = world().await;
    let sold = second_car(&w);
    let home = add_home(&w);
    let b = format!("c{sold}");
    let day = 1_780_000_000_000u64;
    const H: u64 = 3_600_000;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let mut admin = w.s.admin().await;
    let r = admin
        .patch(&format!("/api/v1/cars/{b}"), json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    // a session kept for the car before it was sold, and the car's charge of it
    let mut kept = wall_session_at(&c.id, day, 2, 15.0, 32.0);
    kept.car = Some(sold);
    w.svc.store().put_session(&kept).unwrap();
    w.db.upsert(sold, &[home_charge(sold, home.id, day + 60_000, 2, 13.8)]).unwrap();

    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H);
    let r = admin.get(&q).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let item = r.json()["items"][0].clone();
    assert_eq!((item["car"].clone(), item["car_by"].clone()), (json!(b), json!("auto")), "{item}");
    assert_eq!(item["charge"], json!((day + 60_000).to_string()), "the sold car's charge goes with its session");
    assert_eq!(item["pack_kwh"], 13.8, "{item}");
    assert_eq!(item["efficiency"], 0.92, "{item}");

    // the charge's page has its energy from the wall (the session is the sold car's)
    let r = admin.get(&format!("/api/v1/cars/{b}/charges/{}", day + 60_000)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let wc = r.json()["wall_connector"].clone();
    assert_eq!(wc["name"], "Garage", "{wc}");
    let kwh = wc["energy_kwh"].as_f64().unwrap();
    assert!((14.0..=15.0).contains(&kwh), "{wc}");
    w.svc.stop();
}

/// The car found for a session before is no evidence against a charge of that car at another place that belongs to
/// the session: it was away, so it is not the car (the car found stays only where nothing tells otherwise).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_car_found_before_is_dropped_when_its_charge_at_that_time_was_at_another_place() {
    let w = world().await;
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    // (recent: the car found before is the car only for a session going on or one that ended less than two hours ago)
    let day = (accounts::system_clock())() - 3 * 3_600_000;
    const H: u64 = 3_600_000;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    w.svc.store().put_session(&wall_session_at(&c.id, day, 2, 15.0, 32.0)).unwrap();
    // an earlier upkeep wrote the car down for it (its Now said it charged there)
    assert!(w.svc.note_auto(&c.id, day, w.car, false).unwrap());
    let mut admin = w.s.admin().await;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H);
    // nothing else tells: it is the car
    assert_eq!(picks(&mut admin, &q).await, vec![(day, json!(a), json!("auto"), Value::Null)]);
    // its charge of that time, far from the connector's place, tells it was away: no car is told
    let mut away = home_charge(w.car, home.id, day, 2, 13.8);
    away.place = None;
    away.position = Some(model::Position { lat: 40.0, lon: 10.0, ..model::Position::default() });
    w.db.upsert(w.car, &[away]).unwrap();
    assert_eq!(
        picks(&mut admin, &q).await,
        vec![(day, Value::Null, json!("unknown"), json!("no_charge"))],
        "the car found before is not kept over a charge of it elsewhere"
    );
    w.svc.stop();
}

/// The car found for a session before settles a tie only after every session has been given its car by its evidence:
/// two cars fit the left connector's session alike (and the car found for it is the first), only the first fits the
/// right connector's session at once, so the right one has it and the left one stays unknown (it never takes it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_car_found_before_never_takes_a_car_from_a_session_the_evidence_tells_it_for() {
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    // (the left session ended 1 h 45 min ago: the car found for it is the car for 15 minutes more; the right one ends
    // 15 minutes from now, on the connector's clock)
    let day = (accounts::system_clock())() - 4 * 3_600_000 + 15 * 60_000;
    const H: u64 = 3_600_000;
    const M: u64 = 60_000;
    let add = |name: &str, host: &str| {
        w.svc
            .add(wallconnector::Draft { name: name.into(), host: host.into(), cars: vec![], place: Some(home.id) })
            .unwrap()
    };
    let (w1, w2) = (add("Garage left", "127.0.0.1"), add("Garage right", "127.0.0.2"));
    // the first car charged 4 hours (20 kWh into the pack), the second the first 2 hours (20 kWh)
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 4, 20.0)]).unwrap();
    w.db.upsert(other, &[home_charge(other, home.id, day, 2, 20.0)]).unwrap();
    // left: 2 hours, 22 kWh: both charges fit alike. Right: from 1 h 50 min on, 130 minutes, 18 kWh: it shares 10
    // minutes with the left one, and only the first car's charge goes with it (the second's ends 10 minutes in)
    w.svc.store().put_session(&wall_session_at(&w1.id, day, 2, 22.0, 32.0)).unwrap();
    w.svc.store().put_session(&wall_session_min(&w2.id, day + 110 * M, 130, 18.0)).unwrap();
    // an earlier upkeep wrote the first car down for the left one (told by a charge of its own)
    assert!(w.svc.note_auto(&w1.id, day, w.car, true).unwrap());
    let mut admin = w.s.admin().await;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H);
    for _ in 0..2 {
        assert_eq!(
            picks(&mut admin, &q).await,
            vec![
                (day, Value::Null, json!("unknown"), json!("several")),
                (day + 110 * M, json!(a), json!("auto"), Value::Null),
            ]
        );
    }
    w.svc.stop();
}

/// The car found for a session before is the car only while the session goes on or ended less than two hours ago (the
/// cars' charges have not all come in): after that the charges tell its car or none. A car found from a stale
/// "charging" Now (another car plugged in just after it left) is never kept for good: the session that ended long ago
/// stays unknown (the upkeep keeps nothing for it however late), the one that ended an hour ago still shows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_car_found_before_is_not_the_car_of_a_session_that_ended_long_ago_nor_kept_for_it() {
    const H: u64 = 3_600_000;
    const DAY: u64 = 86_400_000;
    let w = world().await;
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    let now = (accounts::system_clock())();
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    // two sessions no charge of any car tells: one that ended 6 hours ago, one that ended an hour ago; an earlier
    // upkeep wrote the car down for both (its Now said it charged there while they went on)
    let (old, recent) = (now - 8 * H, now - 3 * H);
    w.svc.store().put_session(&wall_session_at(&c.id, old, 2, 15.0, 32.0)).unwrap();
    w.svc.store().put_session(&wall_session_at(&c.id, recent, 2, 15.0, 32.0)).unwrap();
    assert!(w.svc.note_auto(&c.id, old, w.car, false).unwrap());
    assert!(w.svc.note_auto(&c.id, recent, w.car, false).unwrap());
    let mut admin = w.s.admin().await;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", old - H, now + H);
    assert_eq!(
        picks(&mut admin, &q).await,
        vec![(old, Value::Null, json!("unknown"), json!("no_charge")), (recent, json!(a), json!("auto"), Value::Null),],
        "the car found before is the car of the session that just ended only"
    );
    // the upkeep, even days later (a car whose place is not known is kept after two days), keeps no car for either:
    // the car found before is no charge's word, only a car a charge tells is kept
    let kept = |w: &World| {
        let mut all: Vec<_> = w.svc.sessions(&c.id).unwrap().iter().map(|s| (s.id, s.car, s.auto_car)).collect();
        all.sort();
        all
    };
    web::resources::wall_connector::remember_cars_at(&w.s.app, now + 2 * DAY + H);
    assert_eq!(kept(&w), vec![(old, None, Some(w.car)), (recent, None, Some(w.car))]);
    assert_eq!(picks(&mut admin, &q).await[0], (old, Value::Null, json!("unknown"), json!("no_charge")));
    // a charge that tells the car is kept as before
    w.db.upsert(w.car, &[home_charge(w.car, home.id, old + 60_000, 2, 13.8)]).unwrap();
    web::resources::wall_connector::remember_cars_at(&w.s.app, now + 2 * DAY + H);
    assert_eq!(kept(&w)[0].1, Some(w.car), "the car its charge tells is kept for the old session");
    assert_eq!(kept(&w)[1].1, None, "nothing is kept for the other");
    w.svc.stop();
}

/// A charge of the car found before that belongs to the session at the place but is not enough for it (too little
/// of the energy) is evidence against it, not an absence of evidence: the session is no one's, as without the car
/// found before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_car_found_before_is_not_the_car_when_its_own_charge_at_the_place_is_not_enough() {
    const H: u64 = 3_600_000;
    let w = world().await;
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    let day = (accounts::system_clock())() - 3 * H;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    w.svc.store().put_session(&wall_session_at(&c.id, day, 2, 15.0, 32.0)).unwrap();
    assert!(w.svc.note_auto(&c.id, day, w.car, false).unwrap());
    let mut admin = w.s.admin().await;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H);
    // nothing else tells: it is the car
    assert_eq!(picks(&mut admin, &q).await, vec![(day, json!(a), json!("auto"), Value::Null)]);
    // its own charge of that time at home, 2 kWh into the pack of 15 from the wall: not it
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 2, 2.0)]).unwrap();
    assert_eq!(
        picks(&mut admin, &q).await,
        vec![(day, Value::Null, json!("unknown"), json!("no_charge"))],
        "its charge says it is not the car; the car found before does not overrule it"
    );
    w.svc.stop();
}

/// A charge split by a restart whose first part is not in the db (the car's charge covers the second part alone, its
/// pack energy far below the wall's for the whole session) says nothing against the car found for the session before:
/// the pack's energy is short because a part is missing, so the car found is still the car, with that charge. A charge
/// that begins with the session and still has too little of its energy is evidence against it, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_car_found_before_is_the_car_when_the_first_part_of_its_split_charge_is_missing() {
    const H: u64 = 3_600_000;
    let w = world().await;
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    let day = (accounts::system_clock())() - 3 * H;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    // 2 hours, 15 kWh from the wall; an earlier upkeep wrote the car down for it, told by a charge of its own (the
    // first part, lost since with the restart)
    w.svc.store().put_session(&wall_session_at(&c.id, day, 2, 15.0, 32.0)).unwrap();
    assert!(w.svc.note_auto(&c.id, day, w.car, true).unwrap());
    // its charge is the second hour only (the first part was lost with the restart): 2 kWh into the pack
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day + H, 1, 2.0)]).unwrap();
    let mut admin = w.s.admin().await;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H);
    for _ in 0..2 {
        assert_eq!(
            picks(&mut admin, &q).await,
            vec![(day, json!(a), json!("auto"), Value::Null)],
            "the car found before is kept over a charge that lacks the first part of the session"
        );
    }
    let item = admin.get(&q).await.json()["items"][0].clone();
    assert_eq!(item["pack_kwh"], 2.0, "{item}");
    assert_eq!(item["charge"], json!((day + H).to_string()), "{item}");
    // the same figures with the charge beginning with the session: it is evidence against the car, as before
    w.db.delete::<model::Charge>(w.car, &[day + H]).unwrap();
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 1, 2.0)]).unwrap();
    assert_eq!(
        picks(&mut admin, &q).await,
        vec![(day, Value::Null, json!("unknown"), json!("no_charge"))],
        "a charge that begins with the session and is not enough for it is not a missing part"
    );
    w.svc.stop();
}

/// A car found for a session from the cars' live values alone (another car's Now was late, and it charged at home on
/// another charger) is not made the car by a weak charge of its own that may lack a part: that charge is evidence
/// against it, so the session is no one's, the upkeep neither marks it found with a charge nor keeps it once the
/// session settled, and the other car's charge that comes in later still tells and keeps the right car.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_found_from_live_values_alone_is_not_made_the_car_by_a_weak_charge_that_may_lack_a_part() {
    const H: u64 = 3_600_000;
    const M: u64 = 60_000;
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let b = format!("c{other}");
    let day = (accounts::system_clock())() - 3 * H;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let state = |w: &World| {
        let s = w.svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == day).unwrap();
        (s.car, s.auto_car, s.auto_charged)
    };
    let mut admin = w.s.admin().await;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H);
    // 2 hours, 15 kWh from the wall; the first car was written down from its live values alone; its charge at home is
    // the second hour only, 2 kWh into the pack (it charged on another charger: its pack took far less than the wall)
    w.svc.store().put_session(&wall_session_at(&c.id, day, 2, 15.0, 32.0)).unwrap();
    assert!(w.svc.note_auto(&c.id, day, w.car, false).unwrap());
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day + H, 1, 2.0)]).unwrap();
    for _ in 0..2 {
        assert_eq!(
            picks(&mut admin, &q).await,
            vec![(day, Value::Null, json!("unknown"), json!("no_charge"))],
            "a car found from live values alone is not the car over a weak charge of its own"
        );
    }
    // the upkeep, before and once the session settled, keeps nothing and does not mark it found with a charge
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 4 * H - M);
    assert_eq!(state(&w), (None, Some(w.car), false));
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 4 * H);
    assert_eq!(state(&w), (None, Some(w.car), false));
    // the second car's charge of the session comes in late: it tells the car, and the upkeep keeps it
    w.db.upsert(other, &[home_charge(other, home.id, day, 2, 13.8)]).unwrap();
    assert_eq!(picks(&mut admin, &q).await, vec![(day, json!(b), json!("auto"), Value::Null)]);
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 5 * H);
    assert_eq!(state(&w).0, Some(other));
    w.svc.stop();
}

/// A car that only the car found before tells, with a charge of its own (the charge whose first part is missing, or
/// one of two alike charges the car found before settles), shown while the session has just ended, is kept by the
/// upkeep once the session settled (two hours after it ended), not lost then: the reads stop using the car found
/// before at that moment, so the upkeep must still count it, and it keeps nothing before the session settled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_only_the_car_found_before_tells_is_kept_with_its_charge_when_the_session_settles() {
    const H: u64 = 3_600_000;
    const M: u64 = 60_000;
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    let day = (accounts::system_clock())() - 3 * H;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let kept = |w: &World, start: u64| {
        let s = w.svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == start).unwrap();
        (s.car, s.auto_car)
    };
    let mut admin = w.s.admin().await;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H);

    // 2 hours, 15 kWh from the wall; the first car was found for it while it went on, told by a charge of its own; its
    // charge is the second hour only (the first part was lost with a restart)
    w.svc.store().put_session(&wall_session_at(&c.id, day, 2, 15.0, 32.0)).unwrap();
    assert!(w.svc.note_auto(&c.id, day, w.car, true).unwrap());
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day + H, 1, 2.0)]).unwrap();
    assert_eq!(picks(&mut admin, &q).await, vec![(day, json!(a), json!("auto"), Value::Null)]);
    // not settled yet (the session ended at day + 2 h): nothing is kept
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 4 * H - M);
    assert_eq!(kept(&w, day), (None, Some(w.car)));
    // settled: the car is kept, with the charge that tells it
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 4 * H);
    assert_eq!(kept(&w, day), (Some(w.car), None));
    let item = admin.get(&q).await.json()["items"][0].clone();
    assert_eq!((item["car"].clone(), item["car_by"].clone()), (json!(a), json!("auto")), "{item}");
    assert_eq!(item["pack_kwh"], 2.0, "{item}");
    assert_eq!(item["charge"], json!((day + H).to_string()), "{item}");

    // two cars with the same charge of the same session: the car found before settles the tie while the session has
    // just ended, and is kept once it settled
    let day = day + 10 * H;
    w.svc.store().put_session(&wall_session_at(&c.id, day, 2, 15.0, 32.0)).unwrap();
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 2, 13.8)]).unwrap();
    w.db.upsert(other, &[home_charge(other, home.id, day, 2, 13.8)]).unwrap();
    // (the reads' clock is the server's: it is moved to an hour after this session ended, as it was for the first)
    w.s.clock_ms.store(day + 3 * H, std::sync::atomic::Ordering::SeqCst);
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H);
    assert_eq!(picks(&mut admin, &q).await, vec![(day, Value::Null, json!("unknown"), json!("several"))]);
    // (written down with a charge of its own: a car found from live values alone settles no tie, see the test below)
    assert!(w.svc.note_auto(&c.id, day, w.car, true).unwrap());
    // (the session has just ended for the reads: the car found before settles the tie)
    assert_eq!(picks(&mut admin, &q).await, vec![(day, json!(a), json!("auto"), Value::Null)]);
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 4 * H - M);
    assert_eq!(kept(&w, day), (None, Some(w.car)));
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 4 * H);
    assert_eq!(kept(&w, day), (Some(w.car), None));
    w.svc.stop();
}

/// The car found for a session from the cars' live values alone (another car's Now was late then) settles no tie of two
/// alike charges that come in later, whatever the session's age: the report keeps the session unknown (several) and the
/// upkeep keeps no car for it once it settled. The same car found with a charge of its own does settle it (a car found
/// from live values alone is marked as found with a charge once a charge tells it, and never marked back).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_found_from_live_values_alone_settles_no_tie_of_charges_that_come_in_later() {
    const H: u64 = 3_600_000;
    const M: u64 = 60_000;
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    let day = (accounts::system_clock())() - 3 * H;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let state = |w: &World| {
        let s = w.svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == day).unwrap();
        (s.car, s.auto_car, s.auto_charged)
    };
    let mut admin = w.s.admin().await;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - H, day + 6 * H);

    // while the session went on the first car alone said it charged (the second's Now was late): the upkeep wrote it down
    // from live values alone. The two cars' charges of the session came in later, with the same figures.
    w.svc.store().put_session(&wall_session_at(&c.id, day, 2, 15.0, 32.0)).unwrap();
    assert!(w.svc.note_auto(&c.id, day, w.car, false).unwrap());
    assert!(!w.svc.note_auto(&c.id, day, w.car, false).unwrap(), "it was noted already");
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 2, 13.8)]).unwrap();
    w.db.upsert(other, &[home_charge(other, home.id, day, 2, 13.8)]).unwrap();
    assert_eq!(state(&w), (None, Some(w.car), false));
    // (the session has just ended for the reads: the car found before would count if it were found with a charge)
    for _ in 0..2 {
        assert_eq!(picks(&mut admin, &q).await, vec![(day, Value::Null, json!("unknown"), json!("several"))]);
    }
    // the upkeep keeps no car for it, not when it settled either: nothing tells the cars apart
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 4 * H);
    assert_eq!(state(&w), (None, Some(w.car), false));

    // the same car found with a charge of its own settles the tie: it is written again, once, and never marked back
    assert!(w.svc.note_auto(&c.id, day, w.car, true).unwrap());
    assert!(!w.svc.note_auto(&c.id, day, w.car, true).unwrap());
    assert!(!w.svc.note_auto(&c.id, day, w.car, false).unwrap());
    assert_eq!(state(&w), (None, Some(w.car), true));
    assert_eq!(picks(&mut admin, &q).await, vec![(day, json!(a), json!("auto"), Value::Null)]);
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 4 * H - M);
    assert_eq!(state(&w), (None, Some(w.car), true));
    web::resources::wall_connector::remember_cars_at(&w.s.app, day + 4 * H);
    assert_eq!(state(&w), (Some(w.car), None, false));
    w.svc.stop();
}

/// A connector with no place (a car's place is not known, so the upkeep keeps it only two days after the session
/// ended) shows the car the car found before settles for a tie the whole of that time: not unknown from two hours on
/// and the car again at two days, as the reads stopped using it before the upkeep kept it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_the_car_found_before_settles_where_the_place_is_not_known_shows_until_the_upkeep_keeps_it() {
    const H: u64 = 3_600_000;
    const M: u64 = 60_000;
    const DAY: u64 = 86_400_000;
    let w = world().await;
    let other = second_car(&w);
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    let now = (accounts::system_clock())();
    let c = w
        .svc
        .add(wallconnector::Draft { name: "Garage".into(), host: "127.0.0.1".into(), cars: vec![], place: None })
        .unwrap();
    // a session of 2 hours that ended 6 hours ago (the cars' charges had their two hours to come in), and two cars with
    // the same charge of it: the place is not known, so only the car found before tells them apart
    let start = now - 8 * H;
    let end = start + 2 * H;
    w.svc.store().put_session(&wall_session_at(&c.id, start, 2, 15.0, 32.0)).unwrap();
    w.db.upsert(w.car, &[home_charge(w.car, home.id, start, 2, 13.8)]).unwrap();
    w.db.upsert(other, &[home_charge(other, home.id, start, 2, 13.8)]).unwrap();
    let mut admin = w.s.admin().await;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", start - H, now + H);
    assert_eq!(picks(&mut admin, &q).await, vec![(start, Value::Null, json!("unknown"), json!("several"))]);
    assert!(w.svc.note_auto(&c.id, start, w.car, true).unwrap());
    // (the reads' clock is the real one: the session ended 6 hours ago, more than the 2 hours of a car at the place)
    assert_eq!(picks(&mut admin, &q).await, vec![(start, json!(a), json!("auto"), Value::Null)]);
    let item = admin.get(&q).await.json()["items"][0].clone();
    assert_eq!(item["pack_kwh"], 13.8, "{item}");
    // the upkeep keeps it two days after the session ended, not before
    let kept = || {
        let s = w.svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == start).unwrap();
        (s.car, s.auto_car)
    };
    web::resources::wall_connector::remember_cars_at(&w.s.app, end + 2 * DAY - M);
    assert_eq!(kept(), (None, Some(w.car)));
    web::resources::wall_connector::remember_cars_at(&w.s.app, end + 2 * DAY);
    assert_eq!(kept(), (Some(w.car), None));
    assert_eq!(picks(&mut admin, &q).await, vec![(start, json!(a), json!("auto"), Value::Null)]);
    w.svc.stop();
}

/// A car marked sold is a candidate for the sessions that began before its sale ended (its charges tell their car, and
/// the upkeep keeps it), not for the later ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sold_car_is_still_a_candidate_for_the_sessions_before_its_sale() {
    const H: u64 = 3_600_000;
    const DAY: u64 = 86_400_000;
    let w = world().await;
    let sold = second_car(&w);
    let home = add_home(&w);
    let b = format!("c{sold}");
    // 2026-05-28; the car is sold on 2026-06-10
    let before = 1_780_000_000_000u64;
    let after = before + 20 * DAY;
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    let mut admin = w.s.admin().await;
    let r = admin
        .patch(&format!("/api/v1/cars/{b}"), json!({ "version": 1, "sold": true, "sold_date": "2026-06-10" }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    for start in [before, after] {
        w.svc.store().put_session(&wall_session_at(&c.id, start, 2, 15.0, 32.0)).unwrap();
        w.db.upsert(sold, &[home_charge(sold, home.id, start + 60_000, 2, 13.8)]).unwrap();
    }
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", before - H, after + 6 * H);
    let got = picks(&mut admin, &q).await;
    assert_eq!(
        got,
        vec![
            (before, json!(b), json!("auto"), Value::Null),
            (after, Value::Null, json!("unknown"), json!("no_charge")),
        ]
    );
    let item = admin.get(&q).await.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["start_ms"] == before)
        .cloned()
        .unwrap();
    assert_eq!(item["charge"], json!((before + 60_000).to_string()), "{item}");
    assert_eq!(item["pack_kwh"], 13.8, "{item}");
    // the upkeep keeps the sold car for the session before its sale, nothing for the one after
    web::resources::wall_connector::remember_cars_at(&w.s.app, before + 4 * H);
    let car_of = |start: u64| w.svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == start).unwrap().car;
    assert_eq!(car_of(before), Some(sold));
    web::resources::wall_connector::remember_cars_at(&w.s.app, after + 4 * H);
    assert_eq!(car_of(after), None);
    w.svc.stop();
}

/// A connector that stays out of reach after a restart keeps the session the store held open as its status (it was
/// read a minute before the restart), but the cars charging now are laid over it only while the connector's reading
/// of it is current: later, no car's Now says who is on it, and none is written down for it (a car charging while the
/// connector was away would be kept for a session it never charged).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cars_charging_now_are_not_laid_over_a_session_of_a_connector_out_of_reach_for_long() {
    const H: u64 = 3_600_000;
    const M: u64 = 60_000;
    let w = world().await;
    let home = add_home(&w);
    let a = format!("c{}", w.car);
    // (a host nothing answers on)
    let c = w
        .svc
        .add(wallconnector::Draft {
            name: "Carport".into(),
            host: "127.0.0.2".into(),
            cars: vec![],
            place: Some(home.id),
        })
        .unwrap();
    // the server stops with a session going on, its last reading a minute ago, and comes back with the connector away
    w.svc.stop();
    let now = (accounts::system_clock())();
    let mut open = wallconnector::Session::start(&c.id, now - 10 * M);
    let v = wallconnector::Vitals {
        contactor_closed: Some(true),
        vehicle_connected: Some(true),
        vehicle_current_a: Some(32.0),
        grid_v: Some(240.0),
        session_energy_wh: Some(1000.0),
        ..Default::default()
    };
    open.add(now - 10 * M, &wallconnector::Vitals { session_energy_wh: Some(0.0), session_s: Some(0), ..v.clone() });
    open.add(now - M, &wallconnector::Vitals { session_s: Some(540), ..v });
    w.svc.store().put_session(&open).unwrap();
    w.svc.start();
    assert!(until(|| w.svc.status(&c.id).errors >= 1 && w.svc.status(&c.id).session.is_some()).await);
    let st = w.svc.status(&c.id);
    assert!(st.vitals.is_none(), "nothing was read");
    assert_eq!(st.session.map(|s| s.id), Some(open.id), "the session the store held open is the status's");
    // a car says it charges at home
    w.db.set_now(now_at_home(w.car, true)).unwrap();
    let said = |w: &World| w.svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == open.id).unwrap().auto_car;
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", now - H, now + M);
    let mut admin = w.s.admin().await;
    // the connector was read a minute ago: the car is the one on it
    let p = picks(&mut admin, &q).await;
    assert_eq!((p[0].1.clone(), p[0].2.clone()), (json!(a), json!("auto")), "{p:?}");
    // ten minutes on, the connector still out of reach: its session is not known to go on, no car says it is on it
    w.s.advance(10 * M);
    let mut admin = w.s.sign_in_admin().await;
    let p = picks(&mut admin, &q).await;
    assert_eq!(
        (p[0].1.clone(), p[0].2.clone(), p[0].3.clone()),
        (Value::Null, json!("unknown"), json!("no_charge")),
        "{p:?}"
    );
    web::resources::wall_connector::remember_cars_at(&w.s.app, w.s.app.now());
    assert_eq!(said(&w), None, "no car is written down for it");
    w.svc.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_report_has_the_hottest_of_each_day_and_the_temperatures_now() {
    let w = world().await;
    let second = second_car(&w);
    let home = add_home(&w);
    let day = 1_780_000_000_000u64;
    let draft = |name: &str, host: &str, cars: Vec<CarId>| wallconnector::Draft {
        name: name.into(),
        host: host.into(),
        cars,
        place: Some(home.id),
    };
    let a = w.svc.add(draft("Garage", "127.0.0.1", vec![w.car])).unwrap();
    let _second = fake_at(&format!("127.0.0.2:{}", w.fake.port)).await;
    let b = w.svc.add(draft("Shared", "127.0.0.2", vec![w.car, second])).unwrap();
    w.db.upsert(w.car, &[home_charge(w.car, home.id, day, 2, 9.0)]).unwrap();
    w.db.upsert(second, &[home_charge(second, home.id, day + 3 * 3_600_000, 2, 9.0)]).unwrap();
    let hot = |id: &str, start: u64, handle: Option<f64>, pcba: Option<f64>| {
        let mut s = wall_session(id, start, 2, 10.0);
        (s.handle_temp_max_c, s.pcba_temp_max_c) = (handle, pcba);
        s
    };
    // the first one's hottest handle was kept as 255 °C by a version before
    w.svc.store().put_session(&hot(&a.id, day, Some(255.0), Some(44.5))).unwrap();
    w.svc.store().put_session(&hot(&b.id, day + 3 * 3_600_000, Some(33.5), Some(41.0))).unwrap();
    let q = format!("/api/v1/wall-connector-report?from_ms={}&to_ms={}", day - 86_400_000, day + 86_400_000);
    let mut admin = w.s.admin().await;
    let rep = admin.get(&q).await.json();
    let of = |rep: &Value, id: &str| -> Value {
        rep["items"].as_array().unwrap().iter().find(|s| s["connector"] == id).cloned().unwrap()
    };
    let pair = |x: &Value| (x["handle_temp_max_c"].clone(), x["pcba_temp_max_c"].clone());
    assert_eq!(pair(&of(&rep, &a.id)), (Value::Null, json!(44.5)), "{rep}");
    assert_eq!(pair(&of(&rep, &b.id)), (json!(33.5), json!(41.0)), "{rep}");
    let known: Vec<_> = rep["buckets"].as_array().unwrap().iter().map(&pair).filter(|x| !x.1.is_null()).collect();
    assert_eq!(known, [(json!(33.5), json!(44.5))], "the hottest of the day's sessions, nothing on the others: {rep}");
    let csv = admin.get(&format!("{q}&format=csv")).await.text();
    let header: Vec<&str> = csv.lines().next().unwrap().split(',').collect();
    assert!(header.contains(&"handle_temp_max_c") && header.contains(&"pcba_temp_max_c"), "{csv}");

    // now: what the connector last said, a sensor it does not send not known
    let live = "/api/v1/wall-connector-report/live";
    let mut got = Value::Null;
    for _ in 0..100 {
        got = admin.get(&format!("{live}?connector={}", a.id)).await.json();
        if got["connectors"][0]["temps"]["at_ms"].is_u64() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let one = &got["connectors"][0];
    assert_eq!(got["connectors"].as_array().map(Vec::len), Some(1), "{got}");
    assert_eq!((one["state"].clone(), one["temps"]["handle_c"].clone()), (json!("ok"), json!(22.0)), "{got}");
    assert_eq!((one["temps"]["pcba_c"].clone(), one["temps"]["mcu_c"].clone()), (Value::Null, Value::Null), "{got}");
    assert!(!got.to_string().contains("127.0.0"), "no address");
    assert_eq!(admin.get(live).await.json()["connectors"].as_array().map(Vec::len), Some(2));
    assert_eq!(admin.get(&format!("{live}?connector=wc9")).await.code().as_deref(), Some("no_such_wall_connector"));

    // an account that sees the first car alone: not how warm the shared one is, nor when it was last read (it is read
    // more often while a car is plugged in, and that may be the other car), and nothing of the other car's session
    for _ in 0..100 {
        if admin.get(&format!("{live}?connector={}", b.id)).await.json()["connectors"][0]["last_contact_ms"].is_u64() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    for path in [live.to_string(), q.clone()] {
        let got = watch.get(&path).await.json();
        let cs = got["connectors"].as_array().unwrap();
        let of = |id: &str, key: &str| cs.iter().find(|c| c["id"] == id).unwrap()[key].clone();
        assert_eq!((&of(&a.id, "temps")["handle_c"], of(&b.id, "temps")), (&json!(22.0), Value::Null), "{path}: {got}");
        assert!(of(&a.id, "last_contact_ms").is_u64(), "{path}: {got}");
        assert_eq!(of(&b.id, "last_contact_ms"), Value::Null, "{path}: {got}");
        // (and it was read: an account that sees every car is told when)
        let all = admin.get(&path).await.json();
        let shared = all["connectors"].as_array().unwrap().iter().find(|c| c["id"] == b.id.as_str()).cloned().unwrap();
        assert!(shared["last_contact_ms"].is_u64(), "{path}: {all}");
    }
    let rep = watch.get(&q).await.json();
    assert!(rep["buckets"].as_array().unwrap().iter().all(|b| b["handle_temp_max_c"].is_null()), "{rep}");
    w.svc.stop();
}
