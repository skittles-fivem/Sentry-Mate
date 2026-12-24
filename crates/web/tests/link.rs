#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! How good a car's SMO app's connection is, through the real routers: sent to the upload port with the car's upload
//! token, read on the web port by everyone who sees the car, and by no one else. Made-up cars and readings.

use engine::Engine;
use ingest::app_logs::Limits;
use ingest::link::{Links, limits};
use model::{Car, CarId};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use web::testkit::{Client, TestServer};

const RUN: &str = "9f2c4e10a7b3d852";
const C1: &str = "/api/v1/cars/c1/link";
const C2: &str = "/api/v1/cars/c2/link";
const MIN: u64 = 60_000;

/// A server with the cars Blue (c1) and Red (c2), each with a CAN key and an upload token, and the upload port's
/// routes over the same readings. `gone`: a token tied to a CAN key no car here has.
struct Port {
    s: TestServer,
    links: Arc<Links>,
    up: Arc<ingest::Uploads>,
    blue: String,
    gone: String,
    data: std::path::PathBuf,
    _engine: Engine,
    _dir: tempfile::TempDir,
}

async fn port() -> Port {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let tokens = ingest::Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
    let mut cars: Vec<CarId> = Vec::new();
    let mut secrets = Vec::new();
    for name in ["Blue", "Red", "Gone"] {
        let key = format!("key-{}", name.to_lowercase());
        if name != "Gone" {
            let car = Car {
                id: 0,
                name: name.into(),
                vehicle_keys: vec![key.clone()],
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "Europe/Amsterdam".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 1_790_000_000_000,
                inputs: Default::default(),
            };
            cars.push(db.create_car(car).unwrap().id);
        }
        let (secret, t) = tokens.create_for(name, std::slice::from_ref(&key)).await.unwrap();
        assert_eq!(tokens.claim(&t, &key, true).await.unwrap().as_deref(), Some(key.as_str()));
        secrets.push(secret);
    }
    assert_eq!(cars, [1, 2]);
    let store = ingest::Store::new(data.join("can"), v.clone());
    let engine = Engine::new(db, store.clone(), engine::Options::default());
    let gate = gate::Gate::memory();
    let logs = ingest::AppLogs::new(&data, v.clone(), gate.clone());
    let links = Links::with_limits(&data, v, gate.clone(), Limits { free_space: |_| u64::MAX, ..limits() });
    let judge = ingest::Judge::new(store.clone());
    let wait = Duration::from_millis(200);
    let up = ingest::Uploads::with_link(store, tokens, judge, gate, wait, logs, links.clone());
    let ids: std::collections::HashSet<CarId> = cars.into_iter().collect();
    let (e2, l2) = (engine.clone(), links.clone());
    let s =
        TestServer::start_with(move |b| b.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2)).service(l2)).await;
    links.set_cars(web::resources::link::cars(&s.app));
    let gone = secrets.pop().unwrap();
    let blue = secrets.swap_remove(0);
    Port { s, links, up, blue, gone, data, _engine: engine, _dir: dir }
}

/// Sends the readings to the upload port (over TLS, as its server marks it): (status, body).
async fn post(p: &Port, token: &str, readings: Value) -> (u16, Value) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let body = json!({ "run": RUN, "readings": readings }).to_string();
    let mut req = axum::http::Request::builder()
        .method("POST")
        .uri(ingest::link::PATH)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body))
        .unwrap();
    req.extensions_mut().insert(ingest::Conn { tls: true, ip: "192.0.2.20".parse().unwrap() });
    let res = ingest::router(p.up.clone()).oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn ok(c: &mut Client, path: &str) -> Value {
    let r = c.get(path).await;
    assert_eq!(r.status, 200, "{path}: {}", r.text());
    r.json()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn everyone_who_sees_the_car_reads_it_and_no_one_else() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let none = json!({ "last": null, "heard_ms": null, "live_ms": null, "state": "none", "state_since_ms": null, "reasons": [],
                       "rebooted": false, "recent": [], "outages": [] });
    assert_eq!(ok(&mut admin, C1).await, none);

    let t = p.s.app.now();
    let sent = json!([{ "seq": 7, "t": t, "up_s": 8120, "event": "net_back", "net": "cellular", "rssi_dbm": -118,
                        "level": 1, "internet": true, "logs_waiting": 3, "upload_error": "http_503",
                        "temp_c": 41.5 }]);
    let (status, b) = post(&p, &p.blue, sent).await;
    assert_eq!((status, b), (200, json!({ "ok": true, "saved": 1, "duplicates": 0, "bad": 0 })));
    let mut watch = p.s.watch(&mut admin, &[1]).await;
    for c in [&mut admin, &mut watch] {
        let v = ok(c, C1).await;
        assert_eq!((&v["state"], &v["reasons"]), (&json!("uploads_stuck"), &json!(["uploads_stuck", "weak"])), "{v}");
        let last = v["last"].as_object().unwrap();
        assert_eq!((&last["run"], &last["seq"], &last["event"]), (&json!(RUN), &json!(7), &json!("net_back")));
        assert_eq!((&last["net"], &last["rssi_dbm"]), (&json!("cellular"), &json!(-118)));
        assert_eq!(last["temp_c"], json!(41.5));
        // null, not left out
        assert!(last["rtt_ms"].is_null() && last.contains_key("can_age_ms"), "{v}");
        assert_eq!(v["heard_ms"], last["received_ms"]);
        assert_eq!(v["recent"].as_array().unwrap().len(), 1);
        assert_eq!((&v["recent"][0]["rssi_dbm"], &v["recent"][0]["internet"]), (&json!(-118), &json!(true)));
    }
    // another car has none of it, and who does not see the car is told as of one that does not exist
    assert_eq!(ok(&mut admin, C2).await, none);
    let hidden = watch.get(C2).await;
    assert_eq!((hidden.status, hidden.code().as_deref()), (404, Some("no_such_car")));
    assert_eq!(p.s.client().get(C1).await.status, 401);
    // a token whose car is not here stores nothing
    let (status, b) = post(&p, &p.gone, json!([{ "seq": 1, "t": t }])).await;
    assert_eq!((status, b["code"].as_str()), (409, Some("no_car")), "{b}");
    assert!(p.data.join("link/key-blue").is_dir() && !p.data.join("link/key-gone").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_spell_offline_and_a_lost_app() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let now = p.s.app.now();
    let (links, start) = (p.links.clone(), now - 60 * MIN);
    tokio::task::spawn_blocking(move || {
        let store = |seq: u64, t: u64, received: u64, net: &str| {
            let r = json!({ "seq": seq, "t": t, "event": "tick", "net": net, "rssi_dbm": -86 });
            let body = json!({ "run": RUN, "readings": [r] }).to_string();
            assert_eq!(links.store("key-blue", body.as_bytes(), received).unwrap().saved, 1);
        };
        store(1, start, start, "wifi");
        store(2, start + 5 * MIN, start + 10 * MIN, "none");
        store(3, start + 10 * MIN, start + 10 * MIN, "wifi");
    })
    .await
    .unwrap();
    let v = ok(&mut admin, C1).await;
    assert_eq!((&v["state"], &v["state_since_ms"]), (&json!("lost"), &json!(start + 10 * MIN)), "{v}");
    let o = json!([{ "start_ms": start, "end_ms": start + 10 * MIN, "why": "signal", "alive": true, "net": "wifi",
                     "rssi_dbm": -86 }]);
    assert_eq!(v["outages"], o);

    // its live stream comes all the same: it is connected
    let mut frame = logfmt::Frame { time_us: 0, bus: 0, id: 0x321, extended: false, len: 8, data: [0; 64] };
    (frame.time_us, frame.data[0], frame.data[1]) = (p.s.app.now() * 1000, 0x6c, 0x01);
    assert!(p._engine.live_can_open(1).is_some() && p._engine.live_can_frames(1, &[frame]));
    let v = ok(&mut admin, C1).await;
    assert_eq!((&v["state"], &v["state_since_ms"], &v["reasons"]), (&json!("ok"), &Value::Null, &json!([])), "{v}");
    assert_eq!(v["heard_ms"], json!(start + 10 * MIN), "when a reading last came in stays told");
    assert!(v["live_ms"].as_u64().is_some_and(|l| l >= now), "{v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cars_open_pages_hear_of_new_readings() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let mut blue = p.s.watch(&mut admin, &[1]).await;
    let mut red = p.s.admin_named(&mut admin, "red", &[2]).await;
    // (sent a few times: a stream that opens late hears the later ones)
    let send = async {
        for seq in 1..=6 {
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert_eq!(post(&p, &p.blue, json!([{ "seq": seq, "t": p.s.app.now() }])).await.0, 200);
        }
    };
    let (blues, reds, ()) = tokio::join!(blue.events_for(3_500), red.events_for(3_500), send);
    assert!(blues.contains("event: link\n") && blues.contains("data: {\"car\":\"c1\"}\n"), "{blues}");
    assert!(reds.contains("200 OK") && !reds.contains("event: link\n"), "{reds}");
}
