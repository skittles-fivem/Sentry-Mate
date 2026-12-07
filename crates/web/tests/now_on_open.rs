#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The live stream sends, as it opens, the newest Now of each car the account sees (the engine's
//! [`engine::Engine::latest_nows`]), whole, through the filter of the live ones, then a `nows` event: a page that
//! reconnects has every car's values, and an account never gets a car it does not see. Made-up cars.

use engine::Engine;
use model::{Car, CarId};
use serde_json::{Value, json};
use std::sync::Arc;
use web::events::Event;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer, WATCH, read_until};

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

/// A server over an engine of three made-up cars, each one's stored Now read ([`Engine::seed_latest_nows`]) unless
/// `seed` is false.
async fn kit_with(seed: bool) -> Kit {
    kit_of(&["Blue", "Red", "Grey"].map(String::from), seed).await
}

/// [`kit_with`] over made-up cars of these names.
async fn kit_of(names: &[String], seed: bool) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let cars: Vec<CarId> = names.iter().map(|n| db.create_car(made_up_car(n)).unwrap().id).collect();
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db, store, engine::Options::default());
    if seed {
        let seeded = engine.seed_latest_nows().unwrap().join().unwrap();
        assert_eq!(seeded, cars.len());
    }
    let ids: std::collections::HashSet<CarId> = cars.iter().copied().collect();
    let e2 = engine.clone();
    let s = TestServer::start_with(move |bl| bl.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    Kit { s, engine, cars, _dir: dir }
}

async fn kit() -> Kit {
    kit_with(true).await
}

type Stream = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

/// Opens the live stream as `c`.
async fn open(c: &Client) -> Stream {
    let cookie: Vec<String> = c.cookies.iter().map(|(a, b)| format!("{a}={b}")).collect();
    let cookie = cookie.join("; ");
    c.open_stream("/api/v1/events", &[("Cookie", cookie.as_str())]).await
}

/// Reads `s` on into `text` until `done(text)` (each read waits up to 60 s for more).
async fn read_on(s: &mut Stream, text: &mut String, done: impl Fn(&str) -> bool) {
    while !done(text) {
        let more = read_until(s, "\n", 60_000).await;
        assert!(!more.is_empty(), "the stream stopped: {text}");
        text.push_str(&more);
    }
}

/// Whether `text` holds the whole event that starts at the last `start` in it.
fn whole_event(text: &str, start: &str) -> bool {
    text.rfind(start).is_some_and(|i| text[i..].contains("\n\n"))
}

/// Reads the stream up to the end of its `nows` event: what it sent as it opened.
async fn read_opening(s: &mut Stream) -> String {
    let mut text = String::new();
    read_on(s, &mut text, |t| whole_event(t, "event: nows")).await;
    text
}

/// Opens the live stream as `c` and reads it up to the end of its `nows` event.
async fn opened(c: &Client) -> String {
    read_opening(&mut open(c).await).await
}

/// The `now` frames before the `nows` event: (car, now).
fn nows(text: &str) -> Vec<(String, Value)> {
    let before = &text[..text.find("event: nows").unwrap()];
    before
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .filter(|v| v["now"].is_object())
        .map(|v| (v["car"].as_str().unwrap().to_string(), v["now"].clone()))
        .collect()
}

/// The `nows` event's data.
fn nows_end(text: &str) -> Value {
    let after = &text[text.find("event: nows").unwrap()..];
    let data = after.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
    serde_json::from_str(data).unwrap()
}

/// The car's newest Now as the live path sends it whole (the forwarding's `serde_json::to_value`).
fn whole_of(k: &Kit, car: CarId) -> Value {
    let (_, _, now) = k.engine.latest_nows().0.into_iter().find(|(c, _, _)| *c == car).unwrap();
    serde_json::to_value(&*now).unwrap()
}

/// An admin's stream, and the same opened again (a reconnect): each time every car's newest Now, whole, then
/// `nows` saying every car's was there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_opens_or_reconnects_gets_every_cars_newest_now() {
    let k = kit().await;
    let admin = k.s.admin().await;
    for round in 0..2 {
        let text = opened(&admin).await;
        let want: Vec<(String, Value)> = k.cars.iter().map(|c| (format!("c{c}"), whole_of(&k, *c))).collect();
        assert_eq!(nows(&text), want, "round {round}");
        assert_eq!(nows_end(&text), json!({ "complete": true }), "round {round}");
    }
}

/// Before the cars' stored Nows were read (a start), the stream says its Nows are not complete: a page reads `/now`
/// for each car none came of.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_opened_before_the_stored_nows_are_read_says_so() {
    let k = kit_with(false).await;
    let admin = k.s.admin().await;
    let text = opened(&admin).await;
    assert_eq!(nows(&text), vec![], "{text}");
    assert_eq!(nows_end(&text), json!({ "complete": false }), "{text}");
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
            let text = opened(c).await;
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

/// A car given back to an account: its stream gets the car's newest Now (after the `fleet` `added`), not only with
/// the car's next change; no other car's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_given_to_an_account_gets_its_newest_now_on_the_open_stream() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let watch = k.s.watch(&mut admin, &[k.cars[0]]).await;
    let mut stream = open(&watch).await;
    let first = read_opening(&mut stream).await;
    assert_eq!(nows(&first), vec![(format!("c{}", k.cars[0]), whole_of(&k, k.cars[0]))], "{first}");
    let list = admin.get("/api/v1/accounts").await.json();
    let list = list["items"].as_array().unwrap().clone();
    let id = list.iter().find(|a| a["name"] == WATCH).unwrap()["id"].as_str().unwrap().to_string();
    let v = admin.get(&format!("/api/v1/accounts/{id}")).await.json()["version"].clone();
    let cars = json!([format!("c{}", k.cars[0]), format!("c{}", k.cars[1])]);
    let r = admin
        .patch(
            &format!("/api/v1/accounts/{id}"),
            json!({ "version": v, "cars": cars, "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut text = String::new();
    // (its `fleet` event, then its `now`)
    read_on(&mut stream, &mut text, |t| {
        t.find("event: fleet").is_some_and(|f| t[f..].contains("event: now")) && whole_event(t, "event: now")
    })
    .await;
    let fleet = text.find("event: fleet").unwrap();
    assert!(text[fleet..].contains(&format!("\"car\":\"c{}\",\"change\":\"added\"", k.cars[1])), "{text}");
    let got: Vec<(String, Value)> = text[fleet..]
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .filter(|v| v["now"].is_object())
        .map(|v| (v["car"].as_str().unwrap().to_string(), v["now"].clone()))
        .collect();
    assert_eq!(got, vec![(format!("c{}", k.cars[1]), whole_of(&k, k.cars[1]))], "{text}");
    assert!(!text.contains(&format!("\"c{}\"", k.cars[2])), "another car: {text}");
}

/// A Now the stream already sent as it opened is not sent again when the live path passes it on, and a delta on top
/// of another Now than the one sent goes whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delta_goes_only_on_top_of_the_now_the_stream_sent() {
    let k = kit().await;
    let admin = k.s.admin().await;
    let car = k.cars[0];
    let mut stream = open(&admin).await;
    let first = read_opening(&mut stream).await;
    assert_eq!(nows(&first).len(), k.cars.len(), "{first}");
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

/// A restart of many cars: streams opened right after the start, while each car's stored Now is still being built
/// (each takes a while), get every car they see before their `nows` event, which says complete (no page reads each
/// car's `/now` again); an account that sees some cars gets theirs alone. The start built them side by side, a few
/// at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_opened_right_after_a_start_gets_every_cars_now_before_nows_complete() {
    const CARS: usize = 24;
    let names: Vec<String> = (0..CARS).map(|i| format!("Made-up {i}")).collect();
    let k = kit_of(&names, false).await;
    let mut admin = k.s.admin().await;
    let mine = [k.cars[1], k.cars[7], k.cars[20]];
    let watch = k.s.watch(&mut admin, &mine).await;
    // (as the server starts: the engine, then the reading of the stored Nows the forwarding starts)
    // (the start's builds held at a gate, each thread with a car taken, until both streams have opened)
    k.engine.hold_start_nows_for_tests(true);
    k.engine.start().unwrap();
    let seed = k.engine.seed_latest_nows().unwrap();
    let bound = k.engine.start_nows_peak_for_tests().1;
    let began = std::time::Instant::now();
    while k.engine.start_nows_running_for_tests() < bound {
        assert!(began.elapsed() < std::time::Duration::from_secs(60), "the start's threads never all took a car");
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    assert!(k.engine.latest_nows_coming(), "the reading of the stored Nows runs");
    assert!(!k.engine.latest_nows().1, "the stored Nows are still being built");
    let (mut a, mut w) = (open(&admin).await, open(&watch).await);
    // (both streams queued their opening, and wait for the Nows: none is built while the gate holds)
    while k.s.app.events.opening() < 2 {
        assert!(began.elapsed() < std::time::Duration::from_secs(60), "the streams never queued their opening");
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    k.engine.hold_start_nows_for_tests(false);
    let (a, w) = tokio::join!(read_opening(&mut a), read_opening(&mut w));
    let sorted = |text: &str| {
        let mut got: Vec<String> = nows(text).into_iter().map(|(c, _)| c).collect();
        got.sort();
        got
    };
    let mut every: Vec<String> = k.cars.iter().map(|c| format!("c{c}")).collect();
    every.sort();
    assert_eq!(sorted(&a), every, "every car's Now before `nows`: {a}");
    assert_eq!(nows_end(&a), json!({ "complete": true }), "{a}");
    let mut theirs: Vec<String> = mine.iter().map(|c| format!("c{c}")).collect();
    theirs.sort();
    assert_eq!(sorted(&w), theirs, "their cars' alone: {w}");
    assert_eq!(nows_end(&w), json!({ "complete": true }), "{w}");
    for other in k.cars.iter().filter(|c| !mine.contains(c)) {
        assert!(!w.contains(&format!("\"c{other}\"")), "another car's id: {w}");
    }
    assert_eq!(tokio::task::spawn_blocking(move || seed.join().unwrap()).await.unwrap(), 0, "none left to read");
    let (peak, bound) = k.engine.start_nows_peak_for_tests();
    assert_eq!(peak, bound, "side by side, {bound} at once and no more");
}

/// A car's live Nows that come while a stream opens, after the car's opening Now went (a start's lanes and looks send
/// a car's again within seconds): the opening carries each car once, then the `nows` event, then the newest of those
/// alone, whole (the one between never went). Told by the order of the frames, the start's builds held at a gate
/// while the newer ones come.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_opening_carries_each_car_once_and_a_newer_now_follows_its_nows_event() {
    const CARS: usize = 6;
    let names: Vec<String> = (0..CARS).map(|i| format!("Made-up {i}")).collect();
    let k = kit_of(&names, false).await;
    let admin = k.s.admin().await;
    let car = k.cars[0];
    k.engine.hold_start_nows_for_tests(true);
    k.engine.start().unwrap();
    let seed = k.engine.seed_latest_nows().unwrap();
    let mut s = open(&admin).await;
    let began = std::time::Instant::now();
    while k.s.app.events.opening() < 1 {
        assert!(began.elapsed() < std::time::Duration::from_secs(60), "the stream never queued its opening");
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    let events = k.s.app.events.clone();
    let whole = |soc: f64| Arc::new(json!({ "state": "parked", "soc_pct": { "value": soc, "at_ms": 1 } }));
    let delta = |soc: f64| Arc::new(json!({ "soc_pct": { "value": soc, "at_ms": 1 } }));
    // the car's first live Now goes at once, as its opening one
    events.publish(Event::Now { car, whole: whole(40.5), delta: whole(40.5), seq: 1000, base: None });
    let mut text = read_until(&mut s, "\"value\":40.5", 60_000).await;
    // two newer ones while the stream still waits for the other cars' (each taken by the stream before they come)
    events.publish(Event::Now { car, whole: whole(41.5), delta: delta(41.5), seq: 1001, base: Some(1000) });
    events.publish(Event::Now { car, whole: whole(42.5), delta: delta(42.5), seq: 1002, base: Some(1001) });
    while events.unread() > 0 {
        assert!(began.elapsed() < std::time::Duration::from_secs(60), "the stream never took the newer Nows");
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    assert!(!text.contains("event: nows"), "still waiting for the other cars' Nows: {text}");
    k.engine.hold_start_nows_for_tests(false);
    read_on(&mut s, &mut text, |t| whole_event(t, "event: nows")).await;
    read_on(&mut s, &mut text, |t| whole_event(t, "\"value\":42.5")).await;
    let opening = nows(&text);
    let mut got: Vec<String> = opening.iter().map(|(c, _)| c.clone()).collect();
    got.sort();
    let mut every: Vec<String> = k.cars.iter().map(|c| format!("c{c}")).collect();
    every.sort();
    assert_eq!(got, every, "each car once before `nows`: {text}");
    assert_eq!(opening.iter().find(|(c, _)| *c == format!("c{car}")).unwrap().1, *whole(40.5), "{text}");
    assert_eq!(nows_end(&text), json!({ "complete": true }), "{text}");
    let after = &text[text.find("event: nows").unwrap()..];
    let later: Vec<Value> = after
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .filter(|v| v["now"].is_object())
        .map(|v| v["now"].clone())
        .collect();
    assert_eq!(later, vec![(*whole(42.5)).clone()], "the newest alone, whole, after `nows`: {text}");
    assert!(!text.contains("\"value\":41.5"), "the one between never went: {text}");
    assert_eq!(tokio::task::spawn_blocking(move || seed.join().unwrap()).await.unwrap(), 0, "none left to read");
}
