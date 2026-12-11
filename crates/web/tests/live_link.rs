#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A car's live stream through the real router (web::testkit): switched on and off by an admin (the password again to
//! turn it on, audited, an admin of some cars only for their cars), opened on the upload port by the car's upload
//! token while it is on (the frames kept in memory only), and nothing else: an older live link's token, or the file an
//! older version kept of the links, opens nothing. The car's Overview shows the stream (its own switch, while the
//! stream is on, never for a sold car) to those who see the car only. Made-up cars.

use engine::Engine;
use model::{Car, CarId, VinInfo};
use serde_json::{Value, json};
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
    assert_eq!(r.json()["streams"][0]["age_ms"], Value::Null, "nothing streamed yet: no age either");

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
    // the server tells how long ago that was by its own clock (the page never compares with its clock)
    let age = v["streams"][0]["age_ms"].as_u64().unwrap_or_else(|| panic!("age_ms is a number once a frame came: {v}"));
    assert!(age < 5_000, "the frame just arrived: {v}");
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    let later = admin.get(BASE).await.json()["streams"][0]["age_ms"].as_u64().unwrap();
    assert!(later >= age + 50, "the age grows with the server's clock: {age} then {later}");

    // turned off: Blue's live view goes at once (the Stream Deck is not live for its last frames), Red's untouched;
    // the stream ends at its next frames, which are not read
    let r = admin.patch(&on, json!({ "stream": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(streams(&r.json()), Vec::<String>::new());
    assert!(p.engine.live_can_now(p.cars[0]).is_none(), "Blue's view let go");
    tx.send_data(format!("({:.6}) can0 321#A001000000000000\n", now_s()).into()).await.unwrap();
    let (s, b) = req.await.unwrap();
    assert_eq!((s, b["ended"].as_str()), (200, Some("live_off")), "{b}");
    assert!(p.engine.live_can_now(p.cars[0]).is_none(), "nothing read after it");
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

/// The car's live view once it has `n` frames (within 5 s).
async fn view_with(p: &Port, car: CarId, n: u64) -> engine::live_can::LiveCanNow {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(v) = p.engine.live_can_now(car).filter(|v| v.frames >= n) {
            return v;
        }
        assert!(std::time::Instant::now() < until, "the frames did not reach the live view");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// A stream that ends for the bridge to open the next (its body over: `done`) keeps the car's live view, and so does one
/// whose upload token reads as revoked (`bad_token`, as a token file not read for a moment reads too): the view's
/// freshness decides when the Stream Deck stops showing it. Only the car's stream turned off lets it go at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_ends_but_not_turned_off_keeps_the_cars_live_view() {
    let p = Arc::new(port().await);
    let mut admin = p.s.admin().await;
    let blue = p.tokens[0].clone();
    let r = admin.patch(&format!("{BASE}/c1"), json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let now_s = || (accounts::system_clock())() as f64 / 1000.0;
    let open = || {
        let (tx, rx) = http_body_util::channel::Channel::<axum::body::Bytes, axum::Error>::new(8);
        let (p2, b2) = (p.clone(), blue.clone());
        (tx, tokio::spawn(async move { call(&p2, "POST", &b2, axum::body::Body::new(rx)).await }))
    };

    // the body over: `done`, the view kept as it was
    let (mut tx, req) = open();
    tx.send_data(format!("({:.6}) can0 321#6C01000000000000\n", now_s()).into()).await.unwrap();
    let first = view_with(&p, p.cars[0], 1).await;
    drop(tx);
    let (s, b) = req.await.unwrap();
    assert_eq!((s, b["ended"].as_str()), (200, Some("done")), "{b}");
    let kept = p.engine.live_can_now(p.cars[0]).expect("the view kept");
    assert_eq!((kept.frames, kept.arrived_ms), (first.frames, first.arrived_ms));

    // the next stream goes on in the same view; its token revoked, it ends `bad_token`, and the view is kept
    let (mut tx, req) = open();
    tx.send_data(format!("({:.6}) can0 321#7001000000000000\n", now_s()).into()).await.unwrap();
    let second = view_with(&p, p.cars[0], first.frames + 1).await;
    let id = p.up.tokens.find(&blue).await.unwrap().id;
    assert!(p.up.tokens.revoke(&id).await.unwrap());
    tokio::time::sleep(ingest::live::TOKEN_RECHECK + std::time::Duration::from_millis(200)).await;
    tx.send_data(format!("({:.6}) can0 321#7401000000000000\n", now_s()).into()).await.unwrap();
    let (s, b) = req.await.unwrap();
    assert_eq!((s, b["ended"].as_str()), (200, Some("bad_token")), "{b}");
    let kept = p.engine.live_can_now(p.cars[0]).expect("the view kept");
    assert_eq!(kept.frames, second.frames, "nothing read after it");
    assert!(p.engine.live_can_now(p.cars[1]).is_none(), "Red's view untouched");
}

/// The live streams' page only reads: while the history stops (a move, after which it never runs again here) it still
/// answers, holding no writer, never `503 stopping`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_live_streams_page_answers_while_the_history_stops() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let r = admin.patch(&format!("{BASE}/c1"), json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    p.engine.stopping();
    let r = admin.get(BASE).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(streams(&r.json()), vec!["c1"]);
    assert_eq!(p.engine.writers_running(), 0, "the page held a writer");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_live_links_token_and_the_file_of_the_links_open_nothing() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    // a server that an older version made links on: its file is in the data folder, and is never read
    let file = p.s.dir.path().join("data/web/live-links.sealed");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"not a sealed file").unwrap();
    // the stream of a car is on, as before
    let r = admin.patch(&format!("{BASE}/c1"), json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // a live link's token (`sml_`) is not an upload token: 401, the same as any wrong token
    for m in ["GET", "POST"] {
        let (s, b) = call(&p, m, "sml_an-older-live-links-token", "".into()).await;
        assert_eq!((s, b["code"].as_str()), (401, Some("bad_token")), "{m}: {b}");
    }
    // the answer has the streams only: no links, no address to paste, no pin
    let v = admin.get(BASE).await.json();
    assert_eq!(streams(&v), vec!["c1"]);
    assert_eq!(v.as_object().unwrap().keys().collect::<Vec<_>>(), vec!["streams"], "{v}");
    // links cannot be made or turned off any more
    let r = admin.post(BASE, json!({ "car": "c1", "confirm_password": ADMIN_PASSWORD })).await;
    assert!(matches!(r.status, 404 | 405), "{} {}", r.status, r.text());
    let r = admin.delete(&format!("{BASE}/c1"), Value::Null).await;
    assert!(matches!(r.status, 404 | 405), "{} {}", r.status, r.text());
    // none of the routes read, rewrote or took it away
    assert!(file.exists(), "the routes leave the old file alone");
    assert_eq!(std::fs::read(&file).unwrap(), b"not a sealed file");
    // the server takes it away when it starts (src/main.rs calls this, not on a server whose data moved away)
    web::resources::live_link::forget_old_links(&p.s.app);
    assert!(!file.exists(), "the old file is taken away at start");
    // and the streams are as they were
    assert_eq!(streams(&admin.get(BASE).await.json()), vec!["c1"]);
}

/// A sold car is not read, so its live stream cannot be turned on (409 `car_sold`, nothing saved); one that was on when
/// the car was sold can still be turned off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sold_cars_live_stream_cannot_be_turned_on_but_can_be_turned_off() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let r = admin.patch(&format!("{BASE}/c2"), json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    for car in ["c2", "c3"] {
        let sold = json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" });
        let r = admin.patch(&format!("/api/v1/cars/{car}"), sold).await;
        assert_eq!(r.status, 200, "{}", r.text());
    }
    // c3, sold, never on: refused, and nothing was saved
    let r = admin.patch(&format!("{BASE}/c3"), json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("car_sold")), "{}", r.text());
    assert_eq!(streams(&admin.get(BASE).await.json()), vec!["c2"]);
    // c2, sold while on: still listed as on, and turned off
    let r = admin.patch(&format!("{BASE}/c2"), json!({ "stream": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(streams(&r.json()), Vec::<String>::new());
    // another car is not affected
    let r = admin.patch(&format!("{BASE}/c1"), json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(streams(&r.json()), vec!["c1"]);
}

fn overview_of(v: &Value, car: &str) -> Option<bool> {
    v["streams"].as_array().unwrap().iter().find(|s| s["car"]["id"] == car).and_then(|s| s["overview"].as_bool())
}

fn audit_rows(v: &Value) -> Vec<(String, String)> {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["action"].as_str().unwrap().to_string(), e["target"].as_str().unwrap_or("").to_string()))
        .collect()
}

/// The Overview's switch: on with the stream (told to the engine, audited with it), an admin's only to turn off and
/// on again, only while the stream is on (`409 live_off`), and off again with the stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_overview_switch_is_an_admins_while_the_stream_is_on_and_goes_off_with_the_stream() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let on = format!("{BASE}/c1");
    // the stream off: refused, nothing saved, the engine shows no car live
    let r = admin.patch(&on, json!({ "overview": true })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("live_off")), "{}", r.text());
    assert!(p.engine.live_now_cars().is_empty());
    // one at a time, and a boolean
    let r = admin.patch(&on, json!({ "overview": true, "stream": true })).await;
    assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")));
    // the stream on: on its Overview with it, told to the engine
    let r = admin.patch(&on, json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(overview_of(&r.json(), "c1"), Some(true));
    assert_eq!(r.json()["streams"][0]["overview_applied"], true, "{}", r.text());
    assert_eq!(p.engine.live_now_cars(), vec![p.cars[0]]);
    let r = admin.patch(&on, json!({ "overview": "yes" })).await;
    assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")));
    // a watch account, even of the car: not at all
    let mut watch = p.s.watch(&mut admin, &[p.cars[0]]).await;
    let r = watch.patch(&on, json!({ "overview": false })).await;
    assert_eq!(r.status, 403, "{}", r.text());
    assert_eq!(p.engine.live_now_cars(), vec![p.cars[0]]);
    // the admin: off, told to the engine; on again (no password again: the stream's was asked)
    let r = admin.patch(&on, json!({ "overview": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(overview_of(&r.json(), "c1"), Some(false));
    assert_eq!(r.json()["streams"][0]["overview_applied"], false, "{}", r.text());
    assert!(p.engine.live_now_cars().is_empty());
    let r = admin.patch(&on, json!({ "overview": true })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(overview_of(&r.json(), "c1"), Some(true));
    assert_eq!(p.engine.live_now_cars(), vec![p.cars[0]]);
    // the same again writes nothing
    assert_eq!(admin.patch(&on, json!({ "overview": true })).await.status, 200);
    // the stream off takes the Overview's switch with it, and on again it is on again
    let r = admin.patch(&on, json!({ "stream": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(p.engine.live_now_cars().is_empty(), "off with the stream");
    let r = admin.patch(&on, json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(overview_of(&r.json(), "c1"), Some(true), "{}", r.text());
    assert_eq!(p.engine.live_now_cars(), vec![p.cars[0]]);
    // turned off, then off again: nothing to do
    assert_eq!(admin.patch(&on, json!({ "overview": false })).await.status, 200);
    assert_eq!(admin.patch(&on, json!({ "overview": false })).await.status, 200);
    let rows = audit_rows(&admin.get("/api/v1/audit?limit=50").await.json());
    let of = |a: &str| rows.iter().filter(|(x, _)| x == a).map(|(_, t)| t.clone()).collect::<Vec<_>>();
    // (on with the stream twice and by hand once; off by hand twice and with the stream once)
    assert_eq!(of("live-overview-enabled"), vec!["live-link:c1"; 3], "{rows:?}");
    assert_eq!(of("live-overview-disabled"), vec!["live-link:c1"; 3], "{rows:?}");
}

/// A car whose stream sends while its Overview switch is off: its `/now` says so (`live.state` `hidden`, when the
/// newest frame came) and carries none of the stream's values, for an admin and a watch account alike; the switch on,
/// the values are shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_not_shown_on_the_overview_is_hidden_on_the_now_with_no_values() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let on = format!("{BASE}/c1");
    let r = admin.patch(&on, json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.patch(&on, json!({ "overview": false })).await.status, 200);
    let mut watch = p.s.watch(&mut admin, &[p.cars[0]]).await;
    let (mut tx, rx) = http_body_util::channel::Channel::<axum::body::Bytes, axum::Error>::new(8);
    let p = Arc::new(p);
    let (p2, blue) = (p.clone(), p.tokens[0].clone());
    let req = tokio::spawn(async move { call(&p2, "POST", &blue, axum::body::Body::new(rx)).await });
    // (the battery inlet at 7.375 °C, raw 0x17B: a value the stored Now never had)
    let frame = || format!("({:.6}) can0 321#7B01000000000000\n", (accounts::system_clock())() as f64 / 1000.0);
    tx.send_data(frame().into()).await.unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while p.engine.live_can_now(p.cars[0]).is_none() {
        assert!(std::time::Instant::now() < until, "the frame did not reach the live view");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    for who in [&mut admin, &mut watch] {
        let v = who.get("/api/v1/cars/c1/now").await.json();
        assert_eq!(v["live"]["state"], "hidden", "{v}");
        assert!(v["live"]["arrived_ms"].as_u64().is_some(), "{v}");
        let text = v.to_string();
        assert!(!text.contains("smo_live"), "no value of the stream's: {v}");
        assert_ne!(v["battery_inlet_c"]["value"].as_f64(), Some(7.375), "{v}");
    }
    // the switch on: the values shown
    assert_eq!(admin.patch(&on, json!({ "overview": true })).await.status, 200);
    tx.send_data(frame().into()).await.unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let v = admin.get("/api/v1/cars/c1/now").await.json();
        if v["live"]["state"] == "live" && v.to_string().contains("smo_live") {
            break;
        }
        assert!(std::time::Instant::now() < until, "{v}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    drop(tx);
    let _ = req.await;
}

/// Passes the engine's Nows on to the web server's live stream, as the server's own forwarding does (each as whole).
fn forward(engine: &Engine, events: web::Events) -> tokio::task::JoinHandle<()> {
    let mut rx = engine.subscribe();
    tokio::spawn(async move {
        while let Ok(e) = rx.recv().await {
            if let engine::Event::Now { car, now, .. } = e {
                let whole = Arc::new(serde_json::to_value(&*now).unwrap());
                events.publish(web::Event::Now { car, whole: whole.clone(), delta: whole, seq: 0, base: None });
            }
        }
    })
}

/// A car whose Overview shows its stream: `/now` carries `live` and the live values, its live stream's `now` events
/// too, and an account that does not see the car gets `404` on its `/now` and none of its events.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_opted_in_cars_now_carries_its_live_stream_to_those_who_see_the_car_only() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let on = format!("{BASE}/c1");
    let r = admin.patch(&on, json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = admin.patch(&on, json!({ "overview": true })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut other = p.s.watch(&mut admin, &[p.cars[1]]).await;
    let _fwd = forward(&p.engine, p.s.app.events.clone());
    // nothing streamed yet: no live part
    let v = admin.get("/api/v1/cars/c1/now").await;
    assert_eq!(v.status, 200, "{}", v.text());
    assert_eq!(v.json()["live"], Value::Null, "{}", v.text());

    // the car streams while both accounts' pages are open
    let (mut tx, rx) = http_body_util::channel::Channel::<axum::body::Bytes, axum::Error>::new(8);
    let p = Arc::new(p);
    let (p2, blue) = (p.clone(), p.tokens[0].clone());
    let req = tokio::spawn(async move { call(&p2, "POST", &blue, axum::body::Body::new(rx)).await });
    let send = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        // (each frame a different coolant temperature: a Now goes as the values change, not as frames come)
        for i in 0..12u8 {
            let t = (accounts::system_clock())() as f64 / 1000.0;
            tx.send_data(format!("({t:.6}) can0 321#{:02X}01000000000000\n", 0x6C + i).into()).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        tx
    });
    let (mine, theirs) = tokio::join!(admin.events_for(3_000), other.events_for(3_000));
    let tx = send.await.unwrap();
    assert!(mine.contains("event: now") && mine.contains(r#""car":"c1""#), "the admin's page got c1's Now: {mine}");
    assert!(mine.contains(r#""kind":"smo_live""#) && mine.contains(r#""state":"live"}"#), "live values: {mine}");
    assert!(theirs.contains("retry: 3000"), "their stream opened: {theirs}");
    // (c1 as a JSON string: the bare letters can be part of the build's hash in the headers)
    assert!(!theirs.contains(r#""c1""#) && !theirs.contains("battery_inlet"), "nothing of c1: {theirs}");
    // (as the values changed, up to four a second, not once every few seconds: the frames for 2.5 s of the 3 s)
    let c1_nows = mine.split("event: now").filter(|e| e.contains(r#""car":"c1""#)).count();
    assert!(c1_nows >= 4, "{c1_nows} Nows of c1: {mine}");
    assert!(p.engine.live_now_stats().pushed >= 3, "{:?}", p.engine.live_now_stats());

    // `/now` with the stream fresh: live, the value the stream sent, labelled as the stream's
    let v = admin.get("/api/v1/cars/c1/now").await.json();
    assert_eq!(v["live"]["state"], "live", "{v}");
    assert_eq!((v["live"]["every_ms"].as_u64(), v["live"]["every_s"].as_u64()), (Some(250), Some(1)), "{v}");
    assert!(v.to_string().contains("smo_live"), "a value of the stream's: {v}");
    // the account that does not see the car: as a car that does not exist
    let r = other.get("/api/v1/cars/c1/now").await;
    let missing = other.get("/api/v1/cars/c99/now").await;
    assert_eq!((r.status, r.json()), (404, missing.json()));
    // the other car's Now has no live part
    assert_eq!(admin.get("/api/v1/cars/c2/now").await.json()["live"], Value::Null);
    drop(tx);
    let _ = req.await;
}

/// A sale is saved and answered as such even when the file of the live streams can't be read, and the car's Overview
/// shows no live stream from then on all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sale_is_answered_as_saved_and_ends_the_cars_overview_stream_when_the_streams_file_cannot_be_read() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    p.engine.set_live_now_cars([p.cars[0]]);
    std::fs::write(p.s.dir.path().join("data/web/live-streams.sealed"), b"not a sealed file").unwrap();
    let sold = json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" });
    let r = admin.patch("/api/v1/cars/c1", sold).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(p.engine.live_now_cars().is_empty());
}

/// A sold car's Overview shows no live stream: turning it on is `409 car_sold`, and selling a car whose Overview
/// showed it turns that off (audited), so its `/now` has no live values even while frames still come.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sold_cars_overview_shows_no_live_stream() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let on = format!("{BASE}/c1");
    let r = admin.patch(&on, json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.patch(&on, json!({ "overview": true })).await.status, 200);
    assert_eq!(p.engine.live_now_cars(), vec![p.cars[0]]);
    // a frame: the Overview shows it
    let (mut tx, rx) = http_body_util::channel::Channel::<axum::body::Bytes, axum::Error>::new(8);
    let p = Arc::new(p);
    let (p2, blue) = (p.clone(), p.tokens[0].clone());
    let req = tokio::spawn(async move { call(&p2, "POST", &blue, axum::body::Body::new(rx)).await });
    let frame = || format!("({:.6}) can0 321#6C01000000000000\n", (accounts::system_clock())() as f64 / 1000.0);
    tx.send_data(frame().into()).await.unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while p.engine.live_can_now(p.cars[0]).is_none() {
        assert!(std::time::Instant::now() < until, "the frame did not reach the live view");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(admin.get("/api/v1/cars/c1/now").await.json()["live"]["state"], "live");

    // sold: the switch is off, the engine shows no car live, and the Now has no live part
    let sold = json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" });
    let r = admin.patch("/api/v1/cars/c1", sold).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(p.engine.live_now_cars().is_empty());
    assert_eq!(overview_of(&admin.get(BASE).await.json(), "c1"), Some(false));
    tx.send_data(frame().into()).await.unwrap();
    let v = admin.get("/api/v1/cars/c1/now").await.json();
    assert_eq!(v["live"], Value::Null, "{v}");
    assert!(!v.to_string().contains("smo_live"), "{v}");
    // and it cannot be turned on again while sold
    let r = admin.patch(&on, json!({ "overview": true })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("car_sold")), "{}", r.text());
    let rows = audit_rows(&admin.get("/api/v1/audit?limit=50").await.json());
    assert!(rows.contains(&("live-overview-disabled".into(), "live-link:c1".into())), "{rows:?}");
    drop(tx);
    let _ = req.await;
}

/// A sale while the file of the live streams can't be read: answered as saved, and the engine stops showing the car's
/// live stream; the switch in the file goes off once it reads again, even after a restart, when the car is marked not
/// sold, so that never turns its Overview's live stream on again (and the switch going off in the file is audited
/// once, then).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sale_the_streams_file_missed_turns_the_overview_off_for_good_once_the_file_reads_again() {
    let mut p = port().await;
    let mut admin = p.s.admin().await;
    let on = format!("{BASE}/c1");
    let r = admin.patch(&on, json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.patch(&on, json!({ "overview": true })).await.status, 200);
    assert_eq!(p.engine.live_now_cars(), vec![p.cars[0]]);
    // a restart (the file not read since), and the file can't be read at the sale
    let (ids, e2) = (p.cars.iter().copied().collect::<std::collections::HashSet<CarId>>(), p.engine.clone());
    p.s.restart(move |bl| bl.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    let file = p.s.dir.path().join("data/web/live-streams.sealed");
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"not a sealed file").unwrap();
    let mut admin = p.s.sign_in_admin().await;
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(p.engine.live_now_cars().is_empty());
    let rows = audit_rows(&admin.get("/api/v1/audit?limit=50").await.json());
    let off = rows.iter().filter(|r| *r == &("live-overview-disabled".to_string(), "live-link:c1".to_string())).count();
    assert_eq!(off, 0, "the file's switch did not go off yet: {rows:?}");
    // a restart again (what the sale left to clear, in memory, is gone), the file reads again (still saying on), and
    // the car is not sold any more: its Overview stays off
    let (ids, e2) = (p.cars.iter().copied().collect::<std::collections::HashSet<CarId>>(), p.engine.clone());
    p.s.restart(move |bl| bl.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    std::fs::write(&file, good).unwrap();
    let mut admin = p.s.sign_in_admin().await;
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 2, "sold": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(p.engine.live_now_cars().is_empty(), "turned on again by the file's older switch");
    assert_eq!(overview_of(&admin.get(BASE).await.json(), "c1"), Some(false));
    let rows = audit_rows(&admin.get("/api/v1/audit?limit=50").await.json());
    let off = rows.iter().filter(|r| *r == &("live-overview-disabled".to_string(), "live-link:c1".to_string())).count();
    assert_eq!(off, 1, "audited once, as it went off in the file: {rows:?}");
}

/// A sale while the file can't be read, after a start that could not read it either (the engine never showed the
/// car's live stream, so the sale turned nothing off it): the switch in the file goes off once the file reads again,
/// and that is audited then, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sale_the_streams_file_missed_is_audited_when_the_file_turns_the_overview_off() {
    let mut p = port().await;
    let mut admin = p.s.admin().await;
    let on = format!("{BASE}/c1");
    let r = admin.patch(&on, json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.patch(&on, json!({ "overview": true })).await.status, 200);
    // a restart that could not read the file: the engine shows no car's live stream
    let (ids, e2) = (p.cars.iter().copied().collect::<std::collections::HashSet<CarId>>(), p.engine.clone());
    p.s.restart(move |bl| bl.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    let file = p.s.dir.path().join("data/web/live-streams.sealed");
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"not a sealed file").unwrap();
    p.engine.set_live_now_cars([]);
    let mut admin = p.s.sign_in_admin().await;
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let off_rows = |v: &Value| {
        let rows = audit_rows(v);
        (
            rows.iter().filter(|r| *r == &("live-overview-disabled".to_string(), "live-link:c1".to_string())).count(),
            rows,
        )
    };
    let (off, rows) = off_rows(&admin.get("/api/v1/audit?limit=50").await.json());
    assert_eq!(off, 0, "nothing went off yet: {rows:?}");
    // the file reads again (still saying on): its switch goes off, audited
    std::fs::write(&file, good).unwrap();
    assert_eq!(overview_of(&admin.get(BASE).await.json(), "c1"), Some(false));
    let (off, rows) = off_rows(&admin.get("/api/v1/audit?limit=50").await.json());
    assert_eq!(off, 1, "the file's switch went off: {rows:?}");
    // not sold any more: it stays off, and nothing more is audited
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 2, "sold": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(p.engine.live_now_cars().is_empty());
    let (off, rows) = off_rows(&admin.get("/api/v1/audit?limit=50").await.json());
    assert_eq!(off, 1, "{rows:?}");
}

/// A sold car is not marked not sold while the file of the live streams can't be read (`503 streams_unreadable`, with
/// `Retry-After`; the car stays sold): its Overview switch could still be on from before the sale. Once the file reads
/// again, the same change marks it not sold.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn marking_a_sold_car_not_sold_is_refused_while_the_streams_file_cannot_be_read() {
    let mut p = port().await;
    let mut admin = p.s.admin().await;
    let r = admin.patch(&format!("{BASE}/c1"), json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // a restart (the file not read since), and the file can't be read
    let (ids, e2) = (p.cars.iter().copied().collect::<std::collections::HashSet<CarId>>(), p.engine.clone());
    p.s.restart(move |bl| bl.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    let file = p.s.dir.path().join("data/web/live-streams.sealed");
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"not a sealed file").unwrap();
    let mut admin = p.s.sign_in_admin().await;
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 2, "sold": false })).await;
    assert_eq!((r.status, r.code().as_deref()), (503, Some("streams_unreadable")), "{}", r.text());
    assert!(r.header("retry-after").is_some(), "Retry-After");
    let car = admin.get("/api/v1/cars/c1").await.json();
    assert_eq!((car["sold"].clone(), car["version"].clone()), (json!(true), json!(2)), "{car}");
    // it reads again: the same change goes through
    std::fs::write(&file, good).unwrap();
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 2, "sold": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.get("/api/v1/cars/c1").await.json()["sold"], json!(false));
}

/// Each change of a car's Overview switch is audited once, and nothing that changes no switch is: a sale that turns it
/// off (one entry; marking the car not sold again then changes nothing); a sale the file missed (a restart, the file
/// unreadable, the engine still showing the car's live stream) changes no switch in the file, nor does the un-sell it
/// refuses, and once the file reads the un-sell turns the switch on from before the sale off (one entry), after which
/// turning it on is one entry more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cars_overview_switch_is_audited_once_for_each_change_of_it() {
    let mut p = port().await;
    let mut admin = p.s.admin().await;
    let on = format!("{BASE}/c1");
    let counts = |v: &Value| {
        let rows = audit_rows(v);
        let n = |a: &str| rows.iter().filter(|r| r.0 == a && r.1 == "live-link:c1").count();
        (n("live-overview-enabled"), n("live-overview-disabled"))
    };
    let r = admin.patch(&on, json!({ "stream": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.patch(&on, json!({ "overview": true })).await.status, 200);
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(counts(&admin.get("/api/v1/audit?limit=100").await.json()), (1, 1), "the sale");
    assert_eq!(overview_of(&admin.get(BASE).await.json(), "c1"), Some(false));
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 2, "sold": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(counts(&admin.get("/api/v1/audit?limit=100").await.json()), (1, 1), "the un-sell changed no switch");
    assert_eq!(admin.patch(&on, json!({ "overview": true })).await.status, 200);
    assert_eq!(p.engine.live_now_cars(), vec![p.cars[0]]);
    // a restart (the file not read since, the engine still showing the car's live stream), and the file can't be read
    let (ids, e2) = (p.cars.iter().copied().collect::<std::collections::HashSet<CarId>>(), p.engine.clone());
    p.s.restart(move |bl| bl.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    let file = p.s.dir.path().join("data/web/live-streams.sealed");
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"not a sealed file").unwrap();
    let mut admin = p.s.sign_in_admin().await;
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 3, "sold": true, "sold_date": "2026-03-14" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(p.engine.live_now_cars().is_empty());
    assert_eq!(counts(&admin.get("/api/v1/audit?limit=100").await.json()), (2, 1), "no switch changed in the file");
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 4, "sold": false })).await;
    assert_eq!(counts(&admin.get("/api/v1/audit?limit=100").await.json()), (2, 1), "the refused un-sell");
    assert_eq!((r.status, r.code().as_deref()), (503, Some("streams_unreadable")), "{}", r.text());
    // the file reads again: the un-sell turns the switch on from before the sale off, once
    std::fs::write(&file, good).unwrap();
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 4, "sold": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(counts(&admin.get("/api/v1/audit?limit=100").await.json()), (2, 2), "the switch went off in the file");
    assert_eq!(overview_of(&admin.get(BASE).await.json(), "c1"), Some(false));
    assert_eq!(admin.patch(&on, json!({ "overview": true })).await.status, 200);
    assert_eq!(counts(&admin.get("/api/v1/audit?limit=100").await.json()), (3, 2), "turned on again");
    assert_eq!(p.engine.live_now_cars(), vec![p.cars[0]]);
}
