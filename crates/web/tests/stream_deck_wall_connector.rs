#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Stream Deck link's Wall Connector readings (`GET /api/v1/deck/wall-connector...`) through the real router
//! (web::testkit, over TLS): a link sees a connector only when the connector names cars and every one of them is
//! one of the link's cars that still exist, or when it names none and the link's cars are every car that exists (a
//! sold car is one too, unless the link's maker is now an admin of every car: then it need not be read); any other connector (another car's, one that names two cars of which one is outside the
//! link, one that names none on a link of some cars) is not listed and answers exactly as a connector that does not
//! exist; a connector whose open session an admin said is another car's is off the link while it is open; the token
//! opens these routes and the `deck/now` ones and nothing else; the rate limits are the link's own. The connectors
//! are tiny fakes on this machine (one per 127.0.0.N, each with its own made-up numbers); every name and number is
//! made up.

use engine::Engine;
use model::{Car, CarId, VinInfo};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use web::resources::wall_connector::WallConnectorService;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer};

const BASE: &str = "/api/v1/integrations/stream-deck";
const WC: &str = "/api/v1/deck/wall-connector";

/// The cars that exist: a car can be taken out while the server runs.
struct Cars(Arc<Mutex<HashSet<CarId>>>);

impl web::CarDirectory for Cars {
    fn exists(&self, car: CarId) -> bool {
        self.0.lock().unwrap().contains(&car)
    }

    fn all(&self) -> Option<Vec<CarId>> {
        let mut v: Vec<CarId> = self.0.lock().unwrap().iter().copied().collect();
        v.sort_unstable();
        Some(v)
    }
}

/// A fake connector's numbers by the last part of the address it was reached at (127.0.0.N): 10 + 6N A at 240 V,
/// N + 1 kWh into the session.
fn amps(n: u8) -> f64 {
    10.0 + 6.0 * f64::from(n)
}

/// A fake Wall Connector on every 127.0.0.N: a car plugged in and charging, made-up JSON.
async fn fake() -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = l.accept().await {
            let n = match c.local_addr().map(|a| a.ip()) {
                Ok(std::net::IpAddr::V4(ip)) => ip.octets()[3],
                _ => 0,
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 2048];
                let mut k = 0;
                while !buf[..k].windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut buf[k..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(r) => k += r,
                    }
                }
                let head = String::from_utf8_lossy(&buf[..k]).to_string();
                let path = head.split(' ').nth(1).unwrap_or("").to_string();
                let body = match path.as_str() {
                    "/api/1/version" => format!(
                        r#"{{"firmware_version":"99.1.0-test","part_number":"TEST-PART-01","serial_number":"WC-TEST-000{n}"}}"#
                    ),
                    "/api/1/vitals" => format!(
                        r#"{{"contactor_closed":true,"vehicle_connected":true,"grid_v":240.0,"handle_temp_c":22.0,
                            "vehicle_current_a":{a},"currentA_a":{a},"currentB_a":{a},"session_s":10,
                            "session_energy_wh":{wh},"uptime_s":5000,"current_alerts":[]}}"#,
                        a = amps(n),
                        wh = 1000 * (u32::from(n) + 1)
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
    port
}

fn made_up_car(name: &str, model: char, serial: &str) -> Car {
    Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: Some(VinInfo {
            vin_prefix: format!("5YJ{model}{serial}F"),
            model: Some(model),
            year: Some(2024),
            plant: Some('F'),
            via: 0x405,
        }),
        profile_setting: None,
        time_zone: "Europe/Amsterdam".into(),
        time_zone_typed: Some(true),
        efficiency_wh_km: None,
        created_ms: 1_790_000_000_000,
        inputs: Default::default(),
    }
}

struct World {
    s: TestServer,
    svc: Arc<WallConnectorService>,
    cars: Arc<Mutex<HashSet<CarId>>>,
    /// Car A (c1) and car B (c2).
    a: CarId,
    b: CarId,
    _dir: tempfile::TempDir,
}

/// A car added to the directory later (not in the engine's db: only what the server's car list holds).
const NEW_CAR: CarId = 999;

/// Connectors by what they name (all at 127.0.0.N, N the number in the id):
/// wc1 "Garage" [A], wc2 "Driveway" [B], wc3 "Shared" [A, B], wc4 "Any car" [] (names none), wc5 "Carport" [A].
async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let a = db.create_car(made_up_car("Blue", 'Y', "GCEK0R")).unwrap().id;
    let b = db.create_car(made_up_car("Red", '3', "E1EA7N")).unwrap().id;
    let store = ingest::Store::new(data.join("can"), v.clone());
    let engine = Engine::new(db, store, engine::Options::default());
    let cars: Arc<Mutex<HashSet<CarId>>> = Arc::new(Mutex::new([a, b].into_iter().collect()));
    let port = fake().await;
    let opts = wallconnector::Options {
        http: wallconnector::Http::new(
            port,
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
    for (name, n, named) in [
        ("Garage", 1, vec![a]),
        ("Driveway", 2, vec![b]),
        ("Shared", 3, vec![a, b]),
        ("Any car", 4, vec![]),
        ("Carport", 5, vec![a]),
    ] {
        svc.add(wallconnector::Draft { name: name.into(), host: format!("127.0.0.{n}"), cars: named, place: None })
            .unwrap();
    }
    svc.start();
    let (e2, s2, c2) = (engine, svc.clone(), cars.clone());
    let s = TestServer::start_with(move |bld| {
        bld.cars(Arc::new(Cars(c2))).service(Arc::new(e2)).service(s2).requests_per_minute(1_000_000)
    })
    .await;
    // every connector read, and a session open on each
    for _ in 0..200 {
        if (1..=5).all(|n| {
            let st = svc.status(&format!("wc{n}"));
            st.vitals.is_some() && st.session.as_ref().is_some_and(|x| x.energy_wh.is_some())
        }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!((1..=5).all(|n| svc.status(&format!("wc{n}")).session.is_some()), "the fakes were read");
    World { s, svc, cars, a, b, _dir: dir }
}

impl World {
    async fn read(&self, path: &str, token: &str) -> web::testkit::Res {
        let auth = format!("Bearer {token}");
        self.s.client().request("GET", path, None, &[("Authorization", &auth)]).await
    }

    /// A link for `cars`: its token.
    async fn link(&self, admin: &mut Client, cars: &[&str]) -> String {
        let r = admin.post(BASE, json!({ "cars": cars, "confirm_password": ADMIN_PASSWORD })).await;
        assert_eq!(r.status, 201, "{}", r.text());
        r.json()["token"].as_str().unwrap().to_string()
    }

    /// The ids listed for a token.
    async fn ids(&self, token: &str) -> Vec<String> {
        let r = self.read(WC, token).await;
        assert_eq!(r.status, 200, "{}", r.text());
        r.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["connector"]["id"].as_str().unwrap().to_string())
            .collect()
    }

    fn stop(&self) {
        self.svc.stop();
    }
}

/// Every object key of a JSON value, anywhere in it.
fn keys(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                out.push(k.clone());
                keys(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| keys(x, out)),
        _ => {}
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_sees_the_readings_of_its_own_cars_connectors() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let token = w.link(&mut admin, &["c1"]).await;

    // listed: the two that name car A alone, by id
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"]);
    let list = w.read(WC, &token).await;
    let items = list.json()["items"].clone();
    let one = &items[0];
    assert_eq!(one["connector"], json!({ "id": "wc1", "name": "Garage" }));
    assert_eq!(one["stale"], false);
    assert_eq!(one["charging"], true);
    assert!(one["age_s"].as_u64().unwrap() < 60, "{one}");
    // 16 A at 240 V is 3.84 kW; the session's energy is the connector's own: 2 kWh
    assert_eq!(one["stats"]["power"], json!({ "label": "Power", "value": 3.8, "unit": "kW", "text": "3.8 kW" }));
    assert_eq!(one["stats"]["amps"], json!({ "label": "Current", "value": 16.0, "unit": "A", "text": "16.0 A" }));
    assert_eq!(one["stats"]["volts"], json!({ "label": "Voltage", "value": 240.0, "unit": "V", "text": "240 V" }));
    assert_eq!(
        one["stats"]["sessionEnergy"],
        json!({ "label": "Session", "value": 2.0, "unit": "kWh", "text": "2.0 kWh" })
    );
    let ids: Vec<&str> = web::resources::stream_deck::wall_connector::STATS.iter().map(|s| s.0).collect();
    let mut have: Vec<&str> = one["stats"].as_object().unwrap().keys().map(String::as_str).collect();
    have.sort_unstable();
    let mut want = ids.clone();
    want.sort_unstable();
    assert_eq!(have, want);
    // the other one of its connectors has its own numbers: 40 A, 6 kWh
    assert_eq!(items[1]["connector"]["name"], "Carport");
    assert_eq!(items[1]["stats"]["amps"]["text"], "40.0 A");
    assert_eq!(items[1]["stats"]["sessionEnergy"]["text"], "6.0 kWh");

    // one, by id or by name (any case), as JSON and as text
    let r = w.read(&format!("{WC}/wc1"), &token).await;
    assert_eq!(r.json(), *one);
    assert_eq!(w.read(&format!("{WC}/GARAGE"), &token).await.json(), *one);
    for (stat, text) in [("power", "3.8 kW"), ("amps", "16.0 A"), ("volts", "240 V"), ("sessionEnergy", "2.0 kWh")] {
        let r = w.read(&format!("{WC}/wc1/{stat}"), &token).await;
        assert_eq!((r.status, r.text()), (200, text.to_string()), "{stat}");
        assert_eq!(r.header("content-type"), Some("text/plain; charset=utf-8"));
    }
    assert_eq!(w.read(&format!("{WC}/wc1/power.txt"), &token).await.text(), "3.8 kW");
    let r = w.read(&format!("{WC}/wc1/battery"), &token).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_stat")));
    // the token in the query works too
    assert_eq!(w.s.client().get(&format!("{WC}/wc1/amps?token={token}")).await.text(), "16.0 A");

    // nothing in it names a car, a serial number, an address or a place
    let mut k = Vec::new();
    keys(&list.json(), &mut k);
    k.sort();
    k.dedup();
    assert_eq!(
        k,
        [
            "age_s",
            "amps",
            "at_ms",
            "charging",
            "connector",
            "id",
            "items",
            "label",
            "name",
            "power",
            "sessionEnergy",
            "stale",
            "stats",
            "text",
            "unit",
            "value",
            "volts"
        ]
    );
    for bad in ["127.0.0", "WC-TEST", "\"c1\"", "\"c2\"", "Blue", "Red", "place", "host", "serial", "\"car\"", "cars"] {
        assert!(!list.text().contains(bad), "{bad}: {}", list.text());
    }
    w.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connector_of_another_car_or_of_two_or_of_none_is_not_on_the_link_at_all() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let token = w.link(&mut admin, &["c1"]).await;

    // not listed: wc2 (car B), wc3 (A and B: one car outside the link), wc4 (names no car: it could charge any)
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"]);
    let all = w.read(WC, &token).await.text();
    for gone in ["wc2", "wc3", "wc4", "Driveway", "Shared", "Any car"] {
        assert!(!all.contains(gone), "{gone}: {all}");
    }

    // asking for one answers exactly as one that does not exist: by id, by name, as JSON and as text
    let nothing = w.read(&format!("{WC}/wc99"), &token).await;
    assert_eq!((nothing.status, nothing.code().as_deref()), (404, Some("no_such_wall_connector")));
    for hidden in ["wc2", "wc3", "wc4", "WC2", "Driveway", "shared", "Any%20car"] {
        let r = w.read(&format!("{WC}/{hidden}"), &token).await;
        assert_eq!((r.status, &r.body), (nothing.status, &nothing.body), "{hidden}");
        assert_eq!(r.header("content-type"), nothing.header("content-type"), "{hidden}");
        let r = w.read(&format!("{WC}/{hidden}/power"), &token).await;
        assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_wall_connector")), "{hidden}/power");
        assert_eq!(r.body, w.read(&format!("{WC}/wc99/power"), &token).await.body, "{hidden}/power");
    }

    // a link for both cars (every car there is) sees what names only them (wc2, wc3: A and B; wc1, wc5) and now also
    // the one naming none: no other car is there for it to tell of
    let both = w.link(&mut admin, &["c1", "c2"]).await;
    assert_eq!(w.ids(&both).await, ["wc1", "wc2", "wc3", "wc4", "wc5"]);
    assert_eq!(w.read(&format!("{WC}/Driveway/amps"), &both).await.text(), "22.0 A");
    assert_eq!(w.read(&format!("{WC}/wc3"), &both).await.json()["connector"]["name"], "Shared");
    assert_eq!(w.read(&format!("{WC}/wc4"), &both).await.json()["connector"]["name"], "Any car");
    // (the older link stopped at once)
    assert_eq!(w.read(WC, &token).await.code().as_deref(), Some("bad_token"));

    // a link for car B alone: the connector of car B only
    let only_b = w.link(&mut admin, &["c2"]).await;
    assert_eq!(w.ids(&only_b).await, ["wc2"]);
    let r = w.read(&format!("{WC}/wc1"), &only_b).await;
    assert_eq!((r.status, &r.body), (nothing.status, &nothing.body));
    w.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_that_is_gone_takes_its_connectors_off_the_link() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let token = w.link(&mut admin, &["c1", "c2"]).await;
    assert_eq!(w.ids(&token).await, ["wc1", "wc2", "wc3", "wc4", "wc5"]);
    // car B is removed: what names it (alone or with A) is off the link; A's own stay, and so does the one naming
    // none (the link's car is now every car that exists)
    w.cars.lock().unwrap().remove(&w.b);
    assert_eq!(w.ids(&token).await, ["wc1", "wc4", "wc5"]);
    let r = w.read(&format!("{WC}/wc3"), &token).await;
    let nothing = w.read(&format!("{WC}/wc99"), &token).await;
    assert_eq!((r.status, &r.body), (nothing.status, &nothing.body));
    // and with every car gone the link lists none (not even a connector that names none: a link of no car)
    w.cars.lock().unwrap().remove(&w.a);
    assert_eq!(w.ids(&token).await, Vec::<String>::new());
    w.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connector_that_names_no_car_is_on_a_link_of_every_car_and_on_no_other_link() {
    let w = world().await;
    let mut admin = w.s.admin().await;

    // a link of every car that exists: listed, by id and by name, as JSON and as text
    let every = w.link(&mut admin, &["c1", "c2"]).await;
    assert!(w.ids(&every).await.contains(&"wc4".to_string()));
    let r = w.read(&format!("{WC}/wc4"), &every).await;
    assert_eq!((r.status, r.json()["connector"].clone()), (200, json!({ "id": "wc4", "name": "Any car" })));
    assert_eq!(w.read(&format!("{WC}/Any%20car"), &every).await.json(), r.json());
    // its numbers are its own (the fake's 127.0.0.4: 34 A, 5 kWh), and nothing in it names a car
    assert_eq!(w.read(&format!("{WC}/wc4/amps"), &every).await.text(), "34.0 A");
    assert_eq!(w.read(&format!("{WC}/wc4/sessionEnergy"), &every).await.text(), "5.0 kWh");
    for bad in ["127.0.0", "WC-TEST", "\"c1\"", "\"c2\"", "Blue", "Red", "cars"] {
        assert!(!r.text().contains(bad), "{bad}: {}", r.text());
    }

    // a link of some cars (one of two, either): it could be the other car's, so it is not there at all
    for cars in [&["c1"][..], &["c2"][..]] {
        let some = w.link(&mut admin, cars).await;
        assert!(!w.ids(&some).await.contains(&"wc4".to_string()), "{cars:?}");
        let gone = w.read(&format!("{WC}/wc99"), &some).await;
        for path in [format!("{WC}/wc4"), format!("{WC}/Any%20car"), format!("{WC}/wc4/power")] {
            let r = w.read(&path, &some).await;
            assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_wall_connector")), "{cars:?} {path}");
        }
        assert_eq!(w.read(&format!("{WC}/wc4"), &some).await.body, gone.body, "{cars:?}: as one that does not exist");
        assert!(!w.read(WC, &some).await.text().contains("Any car"), "{cars:?}");
    }

    // the same link again as every car: back on it (the answer is made for the cars the link reads, not kept from
    // the link before it)
    let every = w.link(&mut admin, &["c1", "c2"]).await;
    assert!(w.ids(&every).await.contains(&"wc4".to_string()));
    w.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_made_by_an_admin_of_every_car_need_not_read_a_sold_car_to_show_a_connector_that_names_no_car() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let some = w.link(&mut admin, &["c1"]).await;
    assert!(!w.ids(&some).await.contains(&"wc4".to_string()), "car B exists, is not sold and is not the link's");

    // car B is marked sold (the owner's case: one car in use, one sold, a link of the car in use made by the admin who
    // sees both): the sold car is left out of the cars the link must read, so the link of car A is a link of every car
    // in use, the same link, at once
    let r = admin.patch("/api/v1/cars/c2", json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(w.ids(&some).await, ["wc1", "wc4", "wc5"]);
    let r = w.read(&format!("{WC}/wc4"), &some).await;
    assert_eq!((r.status, r.json()["connector"].clone()), (200, json!({ "id": "wc4", "name": "Any car" })));
    assert_eq!(w.read(&format!("{WC}/wc4/amps"), &some).await.text(), "34.0 A");
    // what names the sold car is still not the link's
    for path in [format!("{WC}/wc2"), format!("{WC}/wc3")] {
        let r = w.read(&path, &some).await;
        assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_wall_connector")), "{path}");
    }
    // another car that exists and is not sold (and not the link's): it counts, so the connector is off the link again
    w.cars.lock().unwrap().insert(NEW_CAR);
    assert_eq!(w.ids(&some).await, ["wc1", "wc5"], "a car in use that the link does not read");
    w.cars.lock().unwrap().remove(&NEW_CAR);
    assert_eq!(w.ids(&some).await, ["wc1", "wc4", "wc5"]);
    // the car is not sold any more: it counts again, the same link, at once
    let r = admin.patch("/api/v1/cars/c2", json!({ "version": 2, "sold": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(w.ids(&some).await, ["wc1", "wc5"], "car B is in use again, and not the link's");

    // a link that reads both cars has it, sold or not
    let both = w.link(&mut admin, &["c1", "c2"]).await;
    assert!(w.ids(&both).await.contains(&"wc4".to_string()), "a link of both cars");

    // a car that is not sold, added later and not read by the link (a new car is in the directory): the connector
    // leaves the link at once, the same link
    w.cars.lock().unwrap().insert(NEW_CAR);
    assert!(!w.ids(&both).await.contains(&"wc4".to_string()), "a car the link does not read now exists");
    assert_eq!(w.ids(&both).await, ["wc1", "wc2", "wc3", "wc5"]);
    // (a car that is gone again: it is back)
    w.cars.lock().unwrap().remove(&NEW_CAR);
    assert!(w.ids(&both).await.contains(&"wc4".to_string()));
    w.stop();
}

/// A second admin who sees every car (`second`), made by `admin`: the client signed in, the account's id and version.
async fn second_admin(w: &World, admin: &mut Client) -> (Client, String, Value) {
    let password = "a long enough password here";
    let r = admin
        .post(
            "/api/v1/accounts",
            json!({ "name": "second", "password": password, "role": "admin", "cars": "all",
                    "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let (id, version) = (r.json()["id"].as_str().unwrap().to_string(), r.json()["version"].clone());
    let mut c = w.s.client();
    let r = c.post("/api/v1/session", json!({ "name": "second", "password": password })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    (c, id, version)
}

/// Car B marked sold, then a link of car A made by `second` (who sees every car): its token.
async fn second_makes_a_link_of_a(w: &World, admin: &mut Client, second: &mut Client) -> String {
    let r = admin.patch("/api/v1/cars/c2", json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = second.post(BASE, json!({ "cars": ["c1"], "confirm_password": "a long enough password here" })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let token = r.json()["token"].as_str().unwrap().to_string();
    assert_eq!(w.ids(&token).await, ["wc1", "wc4", "wc5"], "made by an admin of every car, car B sold");
    token
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_maker_who_is_later_limited_to_some_cars_or_made_a_watcher_takes_the_connector_off_the_link_again() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let (mut second, id, version) = second_admin(&w, &mut admin).await;
    let token = second_makes_a_link_of_a(&w, &mut admin, &mut second).await;

    // limited to car A (an admin of some cars now): the sold car B counts again, the same link, at once
    let r = admin
        .patch(
            &format!("/api/v1/accounts/{id}"),
            json!({ "version": version, "cars": ["c1"], "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"], "the maker is an admin of some cars now");
    let gone = w.read(&format!("{WC}/wc4"), &token).await;
    assert_eq!((gone.status, gone.code().as_deref()), (404, Some("no_such_wall_connector")));

    // every car again: back
    let r = admin
        .patch(
            &format!("/api/v1/accounts/{id}"),
            json!({ "version": r.json()["version"].clone(), "cars": "all", "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(w.ids(&token).await, ["wc1", "wc4", "wc5"], "an admin of every car again");

    // a watcher (every car, but not an admin): not a maker who is known to see every car
    let r = admin
        .patch(
            &format!("/api/v1/accounts/{id}"),
            json!({ "version": r.json()["version"].clone(), "role": "watch", "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"], "the maker is not an admin now");
    w.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_maker_who_is_removed_takes_the_connector_off_the_link_and_a_later_account_of_the_name_does_not_bring_it_back()
 {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let (mut second, id, _) = second_admin(&w, &mut admin).await;
    let token = second_makes_a_link_of_a(&w, &mut admin, &mut second).await;

    let r = admin.delete(&format!("/api/v1/accounts/{id}"), json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"], "the maker is gone: the sold car counts");
    let gone = w.read(&format!("{WC}/wc4"), &token).await;
    assert_eq!((gone.status, gone.code().as_deref()), (404, Some("no_such_wall_connector")));

    // an admin of every car who takes the name later did not make the link
    w.s.advance(5_000);
    let _later = second_admin(&w, &mut admin).await;
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"], "an account of the same name made later is not the maker");
    w.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_of_some_cars_never_gets_a_connector_that_names_no_car_onto_a_link_of_theirs() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    // an admin of car A alone makes a link of A (the only link they may make): car B exists, so wc4 is not on it
    let mut some = w.s.admin_of(&mut admin, &[w.a]).await;
    let r = some.post(BASE, json!({ "cars": ["c1"], "confirm_password": "a long enough password here" })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let token = r.json()["token"].as_str().unwrap().to_string();
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"]);
    // they cannot make one that reads car B to get it
    let r = some.post(BASE, json!({ "cars": ["c1", "c2"], "confirm_password": "a long enough password here" })).await;
    assert!(r.status == 403 || r.status == 404 || r.status == 422, "{} {}", r.status, r.text());
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"], "the link they made is the one still in use");
    // car B marked sold (by the full admin) is still a car they do not see, and still keeps wc4 off their link
    let r = admin.patch("/api/v1/cars/c2", json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"], "a sold car B still counts");
    // the same world with a link of every car made by the full admin lists wc4 (so the cars are known, and the above is
    // the rule and not a car list that cannot be read)
    let every = w.link(&mut admin, &["c1", "c2"]).await;
    assert_eq!(w.ids(&every).await, ["wc1", "wc2", "wc3", "wc4", "wc5"]);
    w.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_an_admin_gave_to_a_car_outside_the_link_takes_its_connector_off_it_while_it_is_open() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let token = w.link(&mut admin, &["c1"]).await;
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"]);
    let open = w.svc.status("wc5").session.unwrap();

    // said to be car B's: nothing of it is shown, and it answers as one that does not exist
    w.svc.store().assign("wc5", open.id, Some(w.b)).unwrap();
    assert_eq!(w.ids(&token).await, ["wc1"]);
    let nothing = w.read(&format!("{WC}/wc99"), &token).await;
    for path in [format!("{WC}/wc5"), format!("{WC}/Carport"), format!("{WC}/wc5/power")] {
        let r = w.read(&path, &token).await;
        assert_eq!(r.status, 404, "{path}");
        assert_eq!(r.code().as_deref(), Some("no_such_wall_connector"), "{path}");
    }
    assert_eq!(w.read(&format!("{WC}/wc5"), &token).await.body, nothing.body);
    assert!(!w.read(WC, &token).await.text().contains("Carport"));

    // said to be car A's (the link's own): shown
    w.svc.store().assign("wc5", open.id, Some(w.a)).unwrap();
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"]);
    // the admin's word taken back: worked out from the charges again (A's connector: car A)
    w.svc.store().assign("wc5", open.id, None).unwrap();
    assert_eq!(w.ids(&token).await, ["wc1", "wc5"]);
    w.stop();
}

/// The server's clock set back (it started hours ahead): an answer kept from before is not shown until the clock gets
/// there again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clock_set_back_does_not_freeze_the_readings() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let token = w.link(&mut admin, &["c1"]).await;
    let right = w.s.app.now();
    w.s.advance(3 * 3_600_000);
    let path = format!("{WC}/wc1");
    let before = w.read(&path, &token).await.json()["at_ms"].as_u64().unwrap();
    w.s.clock_ms.store(right, std::sync::atomic::Ordering::Relaxed);
    // the connector is read again, its session still the same one
    for _ in 0..200 {
        if w.svc.status("wc1").vitals_ms.is_some_and(|t| t > before) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(w.svc.status("wc1").vitals_ms.unwrap() > before, "the fake was read again");
    let after = w.read(&path, &token).await.json()["at_ms"].as_u64().unwrap();
    assert!(after > before, "still the answer from before the clock was set back: {after}");
    w.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_token_opens_the_deck_routes_only_with_the_links_own_limits() {
    let w = world().await;
    let mut admin = w.s.admin().await;

    // without a link: as a wrong token, as the car routes answer
    let r = w.read(WC, "smd_anything").await;
    assert_eq!((r.status, r.code().as_deref()), (401, Some("bad_token")));
    let token = w.link(&mut admin, &["c1"]).await;
    let r = w.read(WC, "smd_wrong").await;
    assert_eq!((r.status, r.code().as_deref()), (401, Some("bad_token")));
    let r = w.read(&format!("{WC}/wc1"), "smd_wrong").await;
    assert_eq!(r.code().as_deref(), Some("bad_token"), "a wrong token learns nothing of the connectors");
    let r = w.read(&format!("{WC}/wc2"), "smd_wrong").await;
    assert_eq!(r.code().as_deref(), Some("bad_token"), "nor which exist");

    // every other route stays closed to it: no sign-in is read from a token
    let wall = "/api/v1/integrations/wall-connectors";
    for path in [
        wall,
        &format!("{wall}/wc1"),
        &format!("{wall}/wc1/readings"),
        &format!("{wall}/wc1/sessions"),
        "/api/v1/wall-connector-report",
        "/api/v1/cars",
        "/api/v1/cars/c1/now",
        BASE,
        "/api/v1/me",
    ] {
        let r = w.read(path, &token).await;
        assert_eq!((r.status, r.code().as_deref()), (401, Some("not_signed_in")), "{path}");
        let r = w.s.client().get(&format!("{path}{}token={token}", if path.contains('?') { "&" } else { "?" })).await;
        assert_eq!((r.status, r.code().as_deref()), (401, Some("not_signed_in")), "?token= {path}");
    }
    // no other deck route is there to be asked
    for path in ["/api/v1/deck", "/api/v1/deck/wall-connectors", "/api/v1/deck/wall-connector-x"] {
        let r = w.read(path, &token).await;
        assert_eq!((r.status, r.code().as_deref()), (404, Some("not_found")), "{path}");
    }
    // the car routes of the same link still work
    assert_eq!(w.read("/api/v1/deck/now", &token).await.status, 200);
    // an admin's session opens none of them: the token is needed
    let r = admin.get(WC).await;
    assert_eq!((r.status, r.code().as_deref()), (401, Some("bad_token")));
    let r = admin.get(&format!("{WC}/wc2")).await;
    assert_eq!(r.code().as_deref(), Some("bad_token"));
    // read only
    let r = w.s.client().request("POST", WC, Some(b"{}"), &[("Authorization", &format!("Bearer {token}"))]).await;
    assert_eq!(r.status, 405);

    // the link's limits: a minute's requests, shared with the car routes
    w.s.advance(61_000);
    for _ in 0..web::resources::stream_deck::PER_MINUTE {
        assert_eq!(w.read(&format!("{WC}/wc1/power"), &token).await.status, 200);
    }
    let r = w.read(&format!("{WC}/wc1/power"), &token).await;
    assert_eq!((r.status, r.code().as_deref()), (429, Some("throttled")));
    assert!(r.header("retry-after").is_some());
    w.s.advance(61_000);
    assert_eq!(w.read(WC, &token).await.status, 200);
    w.stop();
}
