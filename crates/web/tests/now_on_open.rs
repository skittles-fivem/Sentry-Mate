#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The live stream sends, as it opens, the newest stored Now of each car the account sees (the engine's
//! [`engine::Engine::latest_nows`]), whole, through the filter of the live ones: a page that reconnects has every
//! car's values at once, and an account never gets a car it does not see. Made-up cars.

use engine::Engine;
use model::{Car, CarId};
use serde_json::{Value, json};
use std::sync::Arc;
use web::events::Event;
use web::testkit::{Client, TestServer, read_until};

fn made_up_car(name: &str) -> Car {
    Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: None,
        profile_setting: None,
        time_zone: "UTC".into(),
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

/// A server over an engine of three made-up cars, each one's stored Now read ([`Engine::seed_latest_nows`]).
async fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let cars: Vec<CarId> = ["Blue", "Red", "Grey"].iter().map(|n| db.create_car(made_up_car(n)).unwrap().id).collect();
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db, store, engine::Options::default());
    let seeded = engine.seed_latest_nows().unwrap().join().unwrap();
    assert_eq!(seeded, cars.len());
    let ids: std::collections::HashSet<CarId> = cars.iter().copied().collect();
    let e2 = engine.clone();
    let s = TestServer::start_with(move |bl| bl.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    Kit { s, engine, cars, _dir: dir }
}

/// Opens the live stream as `c` and reads it until a marker sent after it opened came: what the stream sent first.
async fn opened(k: &Kit, c: &Client) -> String {
    let cookie: Vec<String> = c.cookies.iter().map(|(a, b)| format!("{a}={b}")).collect();
    let cookie = cookie.join("; ");
    let mut stream = c.open_stream("/api/v1/events", &[("Cookie", cookie.as_str())]).await;
    // (sent again and again until read: the stream may not listen yet when the first goes)
    let events = k.s.app.events.clone();
    let marker = tokio::spawn(async move {
        loop {
            events.publish(Event::Notice {
                notice: Arc::new(json!({ "code": "marker" })),
                admins_only: false,
                every_car: false,
            });
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    });
    let text = read_until(&mut stream, "marker", 60_000).await;
    marker.abort();
    assert!(text.contains("marker"), "the stream did not come: {text}");
    text
}

/// The `now` frames read before the first marker: (car, now).
fn nows(text: &str) -> Vec<(String, Value)> {
    let before = &text[..text.find("marker").unwrap()];
    before
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .filter(|v| v["now"].is_object())
        .map(|v| (v["car"].as_str().unwrap().to_string(), v["now"].clone()))
        .collect()
}

/// The car's newest Now as the live path sends it whole (the forwarding's `serde_json::to_value`).
fn whole_of(k: &Kit, car: CarId) -> Value {
    let (_, _, now) = k.engine.latest_nows().into_iter().find(|(c, _, _)| *c == car).unwrap();
    serde_json::to_value(&*now).unwrap()
}

/// An admin's stream, and the same opened again (a reconnect): each time every car's newest Now, whole, before
/// anything else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_opens_or_reconnects_gets_every_cars_newest_now() {
    let k = kit().await;
    let admin = k.s.admin().await;
    for round in 0..2 {
        let got = nows(&opened(&k, &admin).await);
        let want: Vec<(String, Value)> = k.cars.iter().map(|c| (format!("c{c}"), whole_of(&k, *c))).collect();
        assert_eq!(got, want, "round {round}");
    }
}

/// An account that sees one car, and an admin of some cars: their own car's Now alone on (re)connect, the same as
/// the live path sends it (no other car's id, name or values).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_gets_only_its_own_cars_now_when_its_stream_opens() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let watch = k.s.watch(&mut admin, &[k.cars[0]]).await;
    let some = k.s.admin_of(&mut admin, &[k.cars[1]]).await;
    for (c, car, others) in [(&watch, k.cars[0], ["Red", "Grey"]), (&some, k.cars[1], ["Blue", "Grey"])] {
        for round in 0..2 {
            let text = opened(&k, c).await;
            assert_eq!(nows(&text), vec![(format!("c{car}"), whole_of(&k, car))], "round {round}: {text}");
            for other in k.cars.iter().filter(|o| **o != car) {
                assert!(!text.contains(&format!("\"c{other}\"")), "another car's id: {text}");
            }
            for name in others {
                assert!(!text.contains(name), "another car's name: {text}");
            }
        }
    }
}

/// A Now the stream already sent as it opened is not sent again when the live path passes it on, and a delta on top
/// of another Now than the one sent goes whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delta_goes_only_on_top_of_the_now_the_stream_sent() {
    let k = kit().await;
    let admin = k.s.admin().await;
    let car = k.cars[0];
    let text = opened(&k, &admin).await;
    assert_eq!(nows(&text).len(), k.cars.len(), "{text}");
    // (a stream of its own: the one above ended with its marker)
    let cookie: Vec<String> = admin.cookies.iter().map(|(a, b)| format!("{a}={b}")).collect();
    let cookie = cookie.join("; ");
    let mut stream = admin.open_stream("/api/v1/events", &[("Cookie", cookie.as_str())]).await;
    let first = read_until(&mut stream, &format!("\"car\":\"c{}\"", k.cars[2]), 60_000).await;
    assert_eq!(nows(&format!("{first}marker")).len(), k.cars.len(), "{first}");
    let events = k.s.app.events.clone();
    let whole = Arc::new(json!({ "state": "parked", "soc_pct": { "value": 50.5, "at_ms": 1 } }));
    let delta = Arc::new(json!({ "soc_pct": { "value": 50.5, "at_ms": 1 } }));
    // the seeded Now is number 0: a delta on top of Now 7 goes whole; then one on top of the 9 sent goes as it is
    events.publish(Event::Now { car, whole: whole.clone(), delta: delta.clone(), seq: 9, base: Some(7) });
    let a = read_until(&mut stream, "\"value\":50.5", 60_000).await;
    assert!(a.contains("\"state\":\"parked\""), "whole: {a}");
    events.publish(Event::Now { car, whole: whole.clone(), delta: delta.clone(), seq: 9, base: Some(7) });
    let soc2 = Arc::new(json!({ "state": "parked", "soc_pct": { "value": 51, "at_ms": 2 } }));
    let d2 = Arc::new(json!({ "soc_pct": { "value": 51, "at_ms": 2 } }));
    events.publish(Event::Now { car, whole: soc2, delta: d2, seq: 10, base: Some(9) });
    let b = read_until(&mut stream, "\"value\":51", 60_000).await;
    let frames: Vec<&str> = b.lines().filter(|l| l.starts_with("data: {\"car\"")).collect();
    assert_eq!(frames.len(), 1, "the Now sent already is not sent again: {b}");
    assert!(!frames[0].contains("state"), "the delta on top of the one sent: {b}");
}
