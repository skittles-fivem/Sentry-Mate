#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A car's live link through the real router (web::testkit): made by an admin with the password again, its token
//! answered once in the whole link and kept as its SHA-256 only, one per car (a new one stops the older), turned
//! off, audited; and its token opens that car's live view on the upload port's sink (the frames kept in memory
//! only), an upload or Stream Deck token nothing. Made-up cars.

use engine::Engine;
use ingest::live::Refused;
use model::{Car, CarId, VinInfo};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use web::testkit::{ADMIN_PASSWORD, TestServer};

const BASE: &str = "/api/v1/integrations/live-links";

fn made_up_car(name: &str, serial: &str) -> Car {
    Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: Some(VinInfo {
            vin_prefix: format!("5YJY{serial}F"),
            model: Some('Y'),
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

struct Kit {
    s: TestServer,
    engine: Engine,
    cars: Vec<CarId>,
    _dir: tempfile::TempDir,
}

async fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let a = db.create_car(made_up_car("Blue", "GCEK0R")).unwrap().id;
    let b = db.create_car(made_up_car("Red", "E1EA7N")).unwrap().id;
    let engine = Engine::new(db, ingest::Store::new(data.join("can"), v), engine::Options::default());
    let ids: std::collections::HashSet<CarId> = [a, b].into_iter().collect();
    let e2 = engine.clone();
    let s = TestServer::start_with(move |bl| bl.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    Kit { s, engine, cars: vec![a, b], _dir: dir }
}

/// 0x321 with the battery inlet at `c` °C.
fn inlet(time_us: u64, c: f64) -> logfmt::Frame {
    let raw = ((c + 40.0) / 0.125) as u16;
    let mut data = [0u8; 64];
    data[0] = raw as u8;
    data[1] = (raw >> 8) as u8 & 0x03;
    logfmt::Frame { time_us, bus: 0, id: 0x321, extended: false, len: 8, data }
}

fn token_of(made: &Value) -> String {
    made["token"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cars_live_link_is_made_once_opens_its_live_view_and_is_turned_off() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let v = admin.get(BASE).await.json();
    assert_eq!(v["links"], json!([]));

    let r = admin.post(BASE, json!({ "car": "c1" })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin.post(BASE, json!({ "car": "c1", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let made = r.json();
    let token = token_of(&made);
    assert!(token.starts_with("sml_") && token.len() == 47, "{token}");
    assert_eq!(made["car"], json!({ "id": "c1", "name": "Blue" }));
    // (the test server has no upload port: no address, so no link to paste)
    assert_eq!(made["link"], "");

    // never read back; on disk only its SHA-256, sealed
    let v = admin.get(BASE).await;
    assert!(!v.text().contains(&token));
    assert_eq!(v.json()["links"][0]["car"], json!({ "id": "c1", "name": "Blue" }));
    let file = k.s.dir.path().join("data/web/live-links.sealed");
    let raw = std::fs::read(&file).unwrap();
    assert!(!raw.windows(token.len()).any(|w| w == token.as_bytes()));
    let plain = k.s.app.vault.read_file(&file, "web/live-links").unwrap().unwrap();
    let kept: Value = serde_json::from_slice(&plain).unwrap();
    assert_eq!(kept[0]["token_sha256"], json!(hex::encode(Sha256::digest(token.as_bytes()))));

    // the token opens the car's live view; its frames are kept in memory only
    let sink = web::resources::live_link::sink(&k.s.app);
    let sink2 = sink.clone();
    let t2 = token.clone();
    let opened = tokio::task::spawn_blocking(move || sink2.open(&t2)).await.unwrap().unwrap();
    assert_eq!(opened.car, "c1");
    assert!(opened.ids.iter().any(|(id, _)| *id == 0x321));
    assert_eq!(sink.open("smd_not-a-live-link"), Err(Refused::BadToken));
    let now_us = (accounts::system_clock())() * 1000;
    assert!(sink.frames(&opened.id, &[inlet(now_us, 23.5)]));
    let live = k.engine.live_can_now(k.cars[0]).unwrap();
    assert_eq!(live.sample.extra.battery_inlet_c, Some(23.5));
    assert!(k.engine.live_can_now(k.cars[1]).is_none(), "another car's view untouched");

    // a second car has a link of its own; a new link of the first stops its older one at once
    let red = admin.post(BASE, json!({ "car": "c2", "confirm_password": ADMIN_PASSWORD })).await.json();
    let newer = admin.post(BASE, json!({ "car": "c1", "confirm_password": ADMIN_PASSWORD })).await.json();
    assert_eq!(sink.open(&token), Err(Refused::BadToken));
    assert!(!sink.frames(&opened.id, &[inlet(now_us + 1_000, 24.0)]), "the older link's stream is refused");
    assert!(sink.open(&token_of(&newer)).is_ok());
    assert!(sink.open(&token_of(&red)).is_ok());
    assert_eq!(admin.get(BASE).await.json()["links"].as_array().unwrap().len(), 2);

    // off
    let r = admin.delete(&format!("{BASE}/c1"), Value::Null).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(sink.open(&token_of(&newer)), Err(Refused::BadToken));
    let r = admin.delete(&format!("{BASE}/c1"), Value::Null).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_link")));

    // audited, never with a token
    let log = admin.get("/api/v1/audit?limit=50").await;
    for t in [&token, &token_of(&newer), &token_of(&red)] {
        assert!(!log.text().contains(t.as_str()));
    }
    let acts: Vec<String> =
        log.json()["items"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap().to_string()).collect();
    assert_eq!(acts.iter().filter(|a| *a == "live-link-made").count(), 3, "{acts:?}");
    assert_eq!(acts.iter().filter(|a| *a == "live-link-off").count(), 1, "{acts:?}");
    assert!(!acts.iter().any(|a| a == "change"));
}

/// A server whose cars have CAN Bridge keys and upload tokens, and the upload port's routes over the web's sink.
struct Port {
    s: TestServer,
    engine: Engine,
    cars: Vec<CarId>,
    up: Arc<ingest::Uploads>,
    /// Each car's upload token, and one of no car yet.
    tokens: Vec<String>,
    no_car: String,
    _dir: tempfile::TempDir,
}

const LIVE: &str = "/api/can/live";

async fn port() -> Port {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let tokens = ingest::Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
    let mut cars = Vec::new();
    let mut secrets = Vec::new();
    for (name, serial) in [("Blue", "GCEK0R"), ("Red", "E1EA7N"), ("Grey", "A7B3XQ")] {
        let key = format!("key-{}", name.to_lowercase());
        let mut car = made_up_car(name, serial);
        car.vehicle_keys = vec![key.clone()];
        cars.push(db.create_car(car).unwrap().id);
        let (secret, t) = tokens.create_for(name, std::slice::from_ref(&key)).await.unwrap();
        assert_eq!(tokens.claim(&t, &key, true).await.unwrap().as_deref(), Some(key.as_str()));
        secrets.push(secret);
    }
    let (no_car, _) = tokens.create("").await.unwrap();
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db, store.clone(), engine::Options::default());
    let ids: std::collections::HashSet<CarId> = cars.iter().copied().collect();
    let e2 = engine.clone();
    let s = TestServer::start_with(move |bl| bl.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    let up = ingest::Uploads::new(store.clone(), tokens, ingest::Judge::new(store));
    up.set_live_sink(web::resources::live_link::sink(&s.app));
    Port { s, engine, cars, up, tokens: secrets, no_car, _dir: dir }
}

/// A request to the upload port (over TLS, as its server marks it): (status, body).
async fn call(p: &Port, method: &str, token: &str, body: axum::body::Body) -> (u16, Value) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(LIVE)
        .header("authorization", format!("Bearer {token}"))
        .body(body)
        .unwrap();
    req.extensions_mut().insert(ingest::Conn { tls: true, ip: "192.0.2.20".parse().unwrap() });
    let res = ingest::router(p.up.clone()).oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn streams(v: &Value) -> Vec<String> {
    v["streams"].as_array().unwrap().iter().map(|s| s["car"]["id"].as_str().unwrap().to_string()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cars_upload_token_streams_live_only_while_its_cars_live_stream_is_on() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let (blue, red) = (p.tokens[0].clone(), p.tokens[1].clone());

    // off by default: 404 live_off, for GET and POST; a wrong token, or one of no car yet, as before
    assert_eq!(streams(&admin.get(BASE).await.json()), Vec::<String>::new());
    for m in ["GET", "POST"] {
        let (s, b) = call(&p, m, &blue, "".into()).await;
        assert_eq!((s, b["code"].as_str()), (404, Some("live_off")), "{m}: {b}");
    }
    let (s, b) = call(&p, "GET", "smt_not-a-token", "".into()).await;
    assert_eq!((s, b["code"].as_str()), (401, Some("bad_token")));
    let (s, b) = call(&p, "GET", &p.no_car, "".into()).await;
    assert_eq!((s, b["code"].as_str()), (409, Some("no_car")));

    // on: the password again
    let on = format!("{BASE}/c1");
    let r = admin.patch(&on, json!({ "stream": true })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin.patch(&on, json!({ "stream": "yes", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")));
    let r = admin.patch(&on, json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(streams(&r.json()), vec!["c1"]);
    assert_eq!(r.json()["streams"][0]["car"]["name"], "Blue");
    assert_eq!(r.json()["streams"][0]["last_frame_ms"], Value::Null, "nothing streamed yet");

    // Blue's upload token opens Blue's live view; Red's opens nothing of Blue's (its own car's stream is off)
    let (s, b) = call(&p, "GET", &blue, "".into()).await;
    assert_eq!((s, b["car"].as_str()), (200, Some("c1")), "{b}");
    assert!(b["ids"].as_array().unwrap().iter().any(|i| i == "321"), "{b}");
    let (s, b) = call(&p, "GET", &red, "".into()).await;
    assert_eq!((s, b["code"].as_str()), (404, Some("live_off")), "{b}");

    // a stream: its frames reach Blue's live view as they come
    let (mut tx, rx) = http_body_util::channel::Channel::<axum::body::Bytes, axum::Error>::new(8);
    let p = Arc::new(p);
    let (p2, b2) = (p.clone(), blue.clone());
    let req = tokio::spawn(async move { call(&p2, "POST", &b2, axum::body::Body::new(rx)).await });
    let now_s = || (accounts::system_clock())() as f64 / 1000.0;
    tx.send_data(format!("({:.6}) can0 321#6C01000000000000\n", now_s()).into()).await.unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while p.engine.live_can_now(p.cars[0]).is_none() {
        assert!(std::time::Instant::now() < until, "the frame did not reach the live view");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let first = p.engine.live_can_now(p.cars[0]).unwrap();
    assert_eq!(first.sample.extra.battery_inlet_c, Some(5.5));
    assert!(p.engine.live_can_now(p.cars[1]).is_none(), "Red's view untouched");
    let v = admin.get(BASE).await.json();
    assert_eq!(v["streams"][0]["last_frame_ms"], json!(first.arrived_ms), "{v}");

    // turned off: the stream ends at its next frames, which are not read
    let r = admin.patch(&on, json!({ "stream": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(streams(&r.json()), Vec::<String>::new());
    tx.send_data(format!("({:.6}) can0 321#A001000000000000\n", now_s()).into()).await.unwrap();
    let (s, b) = req.await.unwrap();
    assert_eq!((s, b["ended"].as_str()), (200, Some("live_off")), "{b}");
    assert_eq!(p.engine.live_can_now(p.cars[0]).unwrap().frames, first.frames, "nothing read after it");
    let (s, b) = call(&p, "GET", &blue, "".into()).await;
    assert_eq!((s, b["code"].as_str()), (404, Some("live_off")));

    // the same state again changes nothing and writes no entry; each change is audited, never with a token
    admin.patch(&on, json!({ "stream": false })).await;
    let log = admin.get("/api/v1/audit?limit=50").await;
    assert!(!log.text().contains(&blue));
    let rows: Vec<(String, String)> = log.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["action"].as_str().unwrap().to_string(), e["target"].as_str().unwrap_or("").to_string()))
        .collect();
    let of = |a: &str| rows.iter().filter(|(x, _)| x == a).map(|(_, t)| t.clone()).collect::<Vec<_>>();
    assert_eq!(of("live-stream-enabled"), vec!["live-link:c1"], "{rows:?}");
    assert_eq!(of("live-stream-disabled"), vec!["live-link:c1"], "{rows:?}");
    // kept sealed: no car id in the clear
    let file = p.s.dir.path().join("data/web/live-streams.sealed");
    assert!(!file.exists(), "no stream on: no file");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_of_some_cars_sees_and_switches_only_their_cars_live_streams() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    // the owner turns Grey's (c3) stream on; the limited admin sees c1 and c2 only
    let r = admin.patch(&format!("{BASE}/c3"), json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut some = p.s.admin_of(&mut admin, &[p.cars[0], p.cars[1]]).await;
    let pw = "a long enough password here";
    let v = some.get(BASE).await;
    assert_eq!(streams(&v.json()), Vec::<String>::new(), "{}", v.text());
    assert!(!v.text().contains("c3") && !v.text().contains("Grey"), "{}", v.text());

    // their car: on and off
    let r = some.patch(&format!("{BASE}/c2"), json!({ "stream": true, "confirm_password": pw })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(streams(&r.json()), vec!["c2"]);
    let (s, b) = call(&p, "GET", &p.tokens[1], "".into()).await;
    assert_eq!((s, b["car"].as_str()), (200, Some("c2")), "{b}");

    // a car they do not see: as one that does not exist, both ways, and nothing changes
    let missing = some.patch(&format!("{BASE}/c99"), json!({ "stream": false })).await;
    assert_eq!((missing.status, missing.code().as_deref()), (404, Some("no_such_car")));
    for body in [json!({ "stream": false }), json!({ "stream": true, "confirm_password": pw })] {
        let r = some.patch(&format!("{BASE}/c3"), body).await;
        assert_eq!((r.status, r.json()), (404, missing.json()));
    }
    let (s, b) = call(&p, "GET", &p.tokens[2], "".into()).await;
    assert_eq!((s, b["car"].as_str()), (200, Some("c3")), "Grey's stream is still on: {b}");
    assert_eq!(streams(&admin.get(BASE).await.json()), vec!["c3", "c2"]);
    // a watch account: not at all
    let mut watch = p.s.watch(&mut admin, &[p.cars[0]]).await;
    assert_eq!(watch.patch(&format!("{BASE}/c1"), json!({ "stream": false })).await.status, 403);
}
