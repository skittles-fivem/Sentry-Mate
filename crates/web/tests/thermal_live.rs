#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Thermal page's readings on the live stream (`thermal` events): who gets them and for how long, how often, and
//! that a page which puts each event over what it read has what a read gives. Made-up cars and frames.

use engine::{Engine, Options};
use model::{Car, CarId};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer, WATCH};

struct Kit {
    s: TestServer,
    engine: Engine,
    cars: Vec<CarId>,
    _dir: tempfile::TempDir,
}

/// A server over two made-up cars, each with a live stream open and shown.
async fn kit(opts: Options, watch_for: Duration) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = |name: &str| Car {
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
    };
    let cars: Vec<CarId> = ["Blue", "Red"].map(|n| db.create_car(car(n)).unwrap().id).to_vec();
    let engine = Engine::new(db, ingest::Store::new(data.join("can"), v), opts);
    engine.set_live_now_cars(cars.clone());
    for c in &cars {
        assert!(engine.live_can_open(*c).is_some());
    }
    let ids: std::collections::HashSet<CarId> = cars.iter().copied().collect();
    let e2 = engine.clone();
    let s = TestServer::start_with(move |b| {
        b.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2)).thermal_watch(watch_for)
    })
    .await;
    Kit { s, engine, cars, _dir: dir }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

fn frame(id: u32, bytes: [u8; 8]) -> logfmt::Frame {
    let mut data = [0u8; 64];
    data[..8].copy_from_slice(&bytes);
    logfmt::Frame { time_us: now_ms() * 1000, bus: 0, id, extended: false, len: 8, data }
}

/// The compressor asked for `raw` (0x2A1): its speed is `raw` x 11, cut to tens.
fn compressor(raw: u16) -> logfmt::Frame {
    let [a, b] = raw.to_le_bytes();
    frame(0x2A1, [a, b, 0, 0, 0, 0, 0, 0])
}

fn octovalve(deg: u8) -> logfmt::Frame {
    frame(0x2C1, [2, 0, deg, 0, 0, 0, 0, 0])
}

/// The `thermal` events of an open live stream as they come, with when.
#[derive(Clone)]
struct Seen(Arc<Mutex<Vec<(Instant, Value)>>>);

impl Seen {
    fn all(&self) -> Vec<Value> {
        self.0.lock().unwrap().iter().map(|(_, v)| v.clone()).collect()
    }

    fn of(&self, car: CarId) -> Vec<Value> {
        let car = json!(format!("c{car}"));
        self.all().into_iter().filter(|v| v["car"] == car).collect()
    }

    async fn until(&self, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        for _ in 0..600 {
            let all = self.all();
            if done(&all) {
                return all;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never {what}: {:?}", self.all());
    }
}

/// Opens the live stream as `c` (returns once its opening came) and reads its `thermal` events on a task of its own.
async fn listen(c: &Client) -> Seen {
    let cookies: Vec<String> = c.cookies.iter().map(|(a, b)| format!("{a}={b}")).collect();
    let mut s = c.open_stream("/api/v1/events", &[("Cookie", &cookies.join("; "))]).await;
    let seen = Seen(Arc::default());
    let (out, opened) = (seen.clone(), Arc::new(tokio::sync::Notify::new()));
    let tell = opened.clone();
    tokio::spawn(async move {
        let (mut text, mut buf) = (String::new(), [0u8; 4096]);
        while let Ok(n) = s.read(&mut buf).await {
            if n == 0 {
                return;
            }
            text.push_str(std::str::from_utf8(&buf[..n]).unwrap());
            while let Some(end) = text.find("\n\n") {
                let event: String = text.drain(..end + 2).collect();
                if event.contains("event: nows\n") {
                    tell.notify_one();
                }
                if event.contains("event: thermal\n") {
                    let data = event.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
                    out.0.lock().unwrap().push((Instant::now(), serde_json::from_str(data).unwrap()));
                }
            }
        }
    });
    tokio::time::timeout(Duration::from_secs(30), opened.notified()).await.unwrap();
    seen
}

async fn thermal(c: &mut Client, car: CarId, query: &str) -> Value {
    let r = c.get(&format!("/api/v1/cars/c{car}/thermal{query}")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()
}

/// What a page does with an event: its values put over those it has. `false`: one was missed.
fn apply(page: &mut Value, e: &Value) -> bool {
    if e["seq"].as_u64() <= page["seq"].as_u64() {
        return true;
    }
    if e["prev"] != page["seq"] {
        return false;
    }
    for (k, v) in e["values"].as_object().unwrap() {
        page["values"][k] = v.clone();
    }
    for k in ["at_ms", "live", "seq"] {
        page[k] = e[k].clone();
    }
    true
}

async fn wait(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// A page that watches: the changes as they come, four a second at most however many frames, numbered without a hole,
/// and put together exactly what a read gives. The Overview's `now` is not sent for any of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watching_page_gets_every_change_and_ends_with_what_a_read_gives() {
    let k = kit(Options::default(), Duration::from_secs(30)).await;
    let mut admin = k.s.admin().await;
    let car = k.cars[0];
    k.engine.live_can_frames(car, &[octovalve(5), compressor(0)]);
    let seen = listen(&admin).await;
    let mut nows = k.engine.subscribe();
    let mut page = thermal(&mut admin, car, "?watch=1").await;
    assert_eq!(page["live"]["state"], "live");
    assert_eq!(page["values"]["octovalve_deg"]["live"], json!(true));
    wait(1_000).await;
    while nows.try_recv().is_ok() {}
    let began = Instant::now();
    // frames every 10 ms for a little over two seconds, each with another speed and none with a change of the Now's
    for i in 0..220u16 {
        assert!(k.engine.live_can_frames(car, &[compressor(100 + i), octovalve(if i % 2 == 0 { 95 } else { 125 })]));
        wait(10).await;
    }
    let took = began.elapsed().as_millis() as usize;
    k.engine.live_can_frames(car, &[compressor(500), octovalve(65)]);
    let all = seen
        .until("the last speed", |v| v.last().is_some_and(|e| e["values"]["compressor_rpm"]["value"] == 5500.0))
        .await;
    assert!(all.len() >= 5 && all.len() <= took / 250 + 4, "{} events in {took} ms", all.len());
    {
        let at: Vec<Instant> = seen.0.lock().unwrap().iter().map(|(t, _)| *t).collect();
        // (as they arrived here: any five of them cover about a second)
        for w in at.windows(5) {
            assert!(w[4] - w[0] >= Duration::from_millis(900), "{:?}", w[4] - w[0]);
        }
    }
    for e in &all {
        assert_eq!(e["car"], json!(format!("c{car}")));
        assert!(e["sent_ms"].is_u64() && e["live"]["age_ms"].is_u64(), "{e}");
        assert!(apply(&mut page, e), "a hole before {e}");
        assert!(
            e["values"]
                .as_object()
                .unwrap()
                .keys()
                .all(|n| { ["compressor_rpm", "compressor_on", "octovalve_deg"].contains(&n.as_str()) }),
            "only what changed: {e}"
        );
    }
    let sent = std::iter::from_fn(|| nows.try_recv().ok()).filter(|e| matches!(e, engine::Event::Now { .. })).count();
    assert!(sent <= took / 2_000 + 2, "the Now went {sent} times for readings it does not have");
    // a read of another page of the session gives a state of the same line, and the first page follows it by its event
    let read = thermal(&mut admin, car, "?watch=1").await;
    for e in seen.until("the read's state", |v| v.last().is_some_and(|e| e["seq"] == read["seq"])).await {
        assert!(apply(&mut page, &e), "a hole before {e}");
    }
    assert_eq!((&page["values"], &page["at_ms"], &page["seq"]), (&read["values"], &read["at_ms"], &read["seq"]));
}

/// Values that stay the same: no event for their newer times but every five seconds, with all of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn newer_times_alone_go_every_five_seconds() {
    let k = kit(Options::default(), Duration::from_secs(30)).await;
    let mut admin = k.s.admin().await;
    let car = k.cars[0];
    let same = || [octovalve(5), compressor(0)];
    k.engine.live_can_frames(car, &same());
    let seen = listen(&admin).await;
    let mut page = thermal(&mut admin, car, "?watch=1").await;
    let began = Instant::now();
    let mut last = 0;
    while began.elapsed() < Duration::from_millis(6_500) {
        last = same()[0].time_us / 1000;
        k.engine.live_can_frames(car, &same());
        wait(50).await;
    }
    let all = seen.0.lock().unwrap().clone();
    assert_eq!(all.len(), 1, "{all:?}");
    let after = all[0].0 - began;
    assert!((4_800..6_200).contains(&(after.as_millis() as u64)), "{after:?}");
    assert!(apply(&mut page, &all[0].1));
    for n in ["octovalve_deg", "compressor_on", "compressor_rpm"] {
        let at = page["values"][n]["at_ms"].as_u64().unwrap();
        assert!(at + 2_500 > last && all[0].1["values"][n].is_object(), "{n}: {at}, {last}");
    }
}

/// The stream stops: one event at the end of the fresh window, though no frame comes to say so, and the values stay,
/// no longer live. Frames again: live again at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_stream_is_told_by_the_clock() {
    let fresh = 1_500;
    let k = kit(Options { live_now_fresh_ms: fresh, ..Options::default() }, Duration::from_secs(30)).await;
    let mut admin = k.s.admin().await;
    let car = k.cars[0];
    let seen = listen(&admin).await;
    k.engine.live_can_frames(car, &[octovalve(95)]);
    let began = Instant::now();
    let mut page = thermal(&mut admin, car, "?watch=1").await;
    let all = seen.until("stopped", |v| v.last().is_some_and(|e| e["live"]["state"] == "stopped")).await;
    let after = seen.0.lock().unwrap().last().unwrap().0 - began;
    assert!((fresh - 50..fresh + 700).contains(&(after.as_millis() as u64)), "{after:?}");
    assert!(all.iter().all(|e| apply(&mut page, e)));
    let octo = &page["values"]["octovalve_deg"];
    assert_eq!((&octo["value"], &octo["live"]), (&json!(95.0), &json!(false)));
    wait(1_200).await;
    assert_eq!(seen.all().len(), all.len(), "said once");
    k.engine.live_can_frames(car, &[octovalve(95)]);
    let again = seen.until("live again", |v| v.last().is_some_and(|e| e["live"]["state"] == "live")).await;
    assert_eq!(again.last().unwrap()["values"]["octovalve_deg"]["live"], json!(true));
    // the stream turned off: nothing of it is left
    k.engine.live_can_close(car);
    let off = seen.until("let go", |v| v.last().is_some_and(|e| e["values"]["octovalve_deg"] == Value::Null)).await;
    assert_eq!(off.last().unwrap()["live"], json!({ "state": "stopped", "age_ms": null, "asleep": [] }));
}

/// Nobody watches: no event, and nothing is worked out. A page that stopped asking: the same, a while after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_sent_or_worked_out_while_no_page_watches() {
    let k = kit(Options::default(), Duration::from_secs(4)).await;
    let mut admin = k.s.admin().await;
    let car = k.cars[0];
    let seen = listen(&admin).await;
    let looks = || k.s.app.thermal.looks();
    let send = |deg: u8| k.engine.live_can_frames(car, &[octovalve(deg)]);
    // a plain read is no watching, and another word than 1 is refused
    assert_eq!(thermal(&mut admin, car, "").await["seq"], Value::Null);
    for q in ["?watch=0", "?watch=true"] {
        assert_eq!(admin.get(&format!("/api/v1/cars/c{car}/thermal{q}")).await.status, 400, "{q}");
    }
    for deg in 0..10 {
        send(deg);
        wait(30).await;
    }
    assert_eq!((seen.all().len(), looks()), (0, 0));
    thermal(&mut admin, car, "?watch=1").await;
    send(95);
    seen.until("the change", |v| !v.is_empty()).await;
    assert!(looks() > 0);
    wait(4_500).await;
    let (n, worked) = (seen.all().len(), looks());
    for deg in 0..10 {
        send(deg);
        wait(130).await;
    }
    assert_eq!((seen.all().len(), looks()), (n, worked), "the watch ran out");
    // asked again: it goes on from what the answer says
    let page = thermal(&mut admin, car, "?watch=1").await;
    send(125);
    let all = seen.until("the next change", |v| v.len() > n).await;
    assert_eq!(all[n]["prev"], page["seq"]);
    // a session that watches with no event stream open has nothing worked out either
    let mut other = k.s.sign_in_admin().await;
    wait(4_500).await;
    let worked = looks();
    thermal(&mut other, car, "?watch=1").await;
    send(5);
    wait(500).await;
    assert_eq!(looks(), worked);
    // its stream opened: at once, with no read of the page in between
    let late = listen(&other).await;
    send(65);
    late.until("the change", |v| !v.is_empty()).await;
}

/// Only the sessions that watch, each the car it watches, and only a car their account sees.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_events_go_to_the_watching_session_of_an_account_that_sees_the_car() {
    let k = kit(Options::default(), Duration::from_secs(30)).await;
    let mut admin = k.s.admin().await;
    let (blue, red) = (k.cars[0], k.cars[1]);
    let mut watch = k.s.watch(&mut admin, &[blue]).await;
    let other = k.s.sign_in_admin().await;
    let (a, w, o) = (listen(&admin).await, listen(&watch).await, listen(&other).await);
    // signed out: 401. A car the account does not see: as one that does not exist
    let mut anon = k.s.client();
    assert_eq!(anon.get(&format!("/api/v1/cars/c{blue}/thermal?watch=1")).await.status, 401);
    let hidden = watch.get(&format!("/api/v1/cars/c{red}/thermal?watch=1")).await;
    let none = watch.get("/api/v1/cars/c99/thermal?watch=1").await;
    assert_eq!((hidden.status, hidden.code(), hidden.text()), (404, none.code(), none.text()));
    // two cars at once: the admin's page shows Red, the watch account's Blue
    let mut red_page = thermal(&mut admin, red, "?watch=1").await;
    let mut blue_page = thermal(&mut watch, blue, "?watch=1").await;
    for i in 0..8u8 {
        k.engine.live_can_frames(red, &[octovalve(10 + i)]);
        k.engine.live_can_frames(blue, &[octovalve(100 + i)]);
        wait(100).await;
    }
    let is = |deg: f64| move |v: &[Value]| v.last().is_some_and(|e| e["values"]["octovalve_deg"]["value"] == deg);
    let reds = a.until("Red's last", is(17.0)).await;
    let blues = w.until("Blue's last", is(107.0)).await;
    assert!(reds.iter().all(|e| apply(&mut red_page, e)) && blues.iter().all(|e| apply(&mut blue_page, e)));
    assert_eq!((a.of(blue).len(), w.of(red).len()), (0, 0), "a car the page does not show");
    assert_eq!(o.all(), Vec::<Value>::new(), "another session of the admin");
    // the account loses the car: no event more, though it asked a moment ago
    let list = admin.get("/api/v1/accounts").await.json();
    let id = list["items"].as_array().unwrap().iter().find(|a| a["name"] == WATCH).unwrap()["id"].clone();
    let path = format!("/api/v1/accounts/{}", id.as_str().unwrap());
    let v = admin.get(&path).await.json()["version"].clone();
    let body = json!({ "version": v, "cars": [format!("c{red}")], "confirm_password": ADMIN_PASSWORD });
    let r = admin.patch(&path, body).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait(300).await;
    let n = w.all().len();
    for i in 0..5u8 {
        k.engine.live_can_frames(blue, &[octovalve(50 + i)]);
        wait(100).await;
    }
    assert_eq!(w.all().len(), n);
    // signed out: its stream ends
    thermal(&mut admin, red, "?watch=1").await;
    let mut gone = admin.clone();
    assert!(gone.delete("/api/v1/session", json!({})).await.status < 300);
    wait(300).await;
    let n = a.all().len();
    k.engine.live_can_frames(red, &[octovalve(77)]);
    wait(400).await;
    assert_eq!(a.all().len(), n);
}

/// A car marked sold while a page shows it: its stream is no longer the car's, and none of its values stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sold_cars_stream_is_no_longer_shown() {
    let k = kit(Options::default(), Duration::from_secs(30)).await;
    let mut admin = k.s.admin().await;
    let car = k.cars[0];
    let seen = listen(&admin).await;
    k.engine.live_can_frames(car, &[octovalve(95)]);
    let page = thermal(&mut admin, car, "?watch=1").await;
    assert_eq!(page["values"]["octovalve_deg"]["value"], json!(95.0));
    let version = admin.get(&format!("/api/v1/cars/c{car}")).await.json()["version"].clone();
    let r = admin.patch(&format!("/api/v1/cars/c{car}"), json!({ "version": version, "sold": true })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let all = seen.until("stopped", |v| v.last().is_some_and(|e| e["live"]["state"] == "stopped")).await;
    assert_eq!(all.last().unwrap()["values"]["octovalve_deg"], Value::Null);
    let page = thermal(&mut admin, car, "?watch=1").await;
    assert!(page["values"].as_object().unwrap().values().all(Value::is_null), "{page}");
    let n = seen.all().len();
    k.engine.live_can_frames(car, &[octovalve(5)]);
    wait(1_500).await;
    assert_eq!(seen.all().len(), n, "{:?}", seen.all());
}

/// A frame of the page `page` of a message, sent at `t_ms`, with these fields `(start bit, raw value)`.
fn paged(t_ms: u64, id: u32, page: u64, fields: &[(u32, u64)]) -> logfmt::Frame {
    let raw = fields.iter().fold(page, |v, (start, raw)| v | raw << start);
    logfmt::Frame { time_us: t_ms * 1000, ..frame(id, raw.to_le_bytes()) }
}

/// The answers, the event and the Now's 12 V cells have the fields the demo server is tested on
/// (ui/devserver/tests/thermal_shape.json, test_thermal.py), so a page made with that one works with this one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_answers_have_the_fields_of_the_demo_servers() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/devserver/tests/thermal_shape.json");
    let shape: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let want = |what: &str| -> BTreeSet<String> { serde_json::from_value(shape[what].clone()).unwrap() };
    let names = |v: &Value| -> BTreeSet<String> { v.as_object().unwrap().keys().cloned().collect() };
    let k = kit(Options::default(), Duration::from_secs(30)).await;
    let mut admin = k.s.admin().await;
    let car = k.cars[0];
    // a lithium 12 V battery: three frames with its cells, the last two seconds ago
    let began = now_ms() - 8_000;
    for n in 0..3 {
        let t = began + n * 3_000;
        let frames = [
            paged(t, 0x261, 1, &[(32, 2_884)]),
            paged(t + 10, 0x261, 2, &[(3, 1_580)]),
            paged(t + 20, 0x677, 1, &[(8, 15_770), (24, 3_951), (40, 3)]),
            paged(t + 30, 0x677, 4, &[(24, 3_944), (40, 3_938), (56, 2)]),
            paged(t + 40, 0x677, 0, &[(41, 119)]),
            paged(t + 50, 0x73A, 0, &[(8, 3_942), (24, 3_938), (37, 3_951), (50, 3_945)]),
        ];
        assert!(k.engine.live_can_frames(car, &frames));
    }
    k.engine.live_can_frames(car, &[octovalve(95)]);
    let seen = listen(&admin).await;
    for query in ["", "?watch=1"] {
        let answer = thermal(&mut admin, car, query).await;
        assert_eq!(names(&answer), want("thermal"), "{query}");
        assert_eq!(names(&answer["live"]), want("live"), "{query}");
        assert_eq!(names(&answer["values"]), names(&shape["values"]), "{query}");
        assert_eq!(names(&answer["values"]["octovalve_deg"]), want("reading"), "{query}");
    }
    wait(5).await;
    k.engine.live_can_frames(car, &[octovalve(125)]);
    let is = |e: &Value| e["values"]["octovalve_deg"]["value"] == 125.0;
    let all = seen.until("the change", |v| v.iter().any(is)).await;
    let event = all.iter().find(|e| is(e)).unwrap();
    assert_eq!(names(event), want("event"));
    assert_eq!(names(&event["live"]), want("live"));
    assert_eq!(names(&event["values"]["octovalve_deg"]), want("reading"));
    let r = admin.get(&format!("/api/v1/cars/c{car}/now")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let cells = r.json()["lv_cells"].clone();
    assert_eq!(names(&cells), want("lv_cells"));
    assert_eq!(cells["v"], json!([3.942, 3.938, 3.951, 3.945]));
}
