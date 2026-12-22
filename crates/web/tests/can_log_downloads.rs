#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A connection's detail view on the server side: a car's CAN logs filtered, added up and downloaded (as uploaded,
//! as candump text, the sidecar; each download in the audit log, admins only), what one CAN key recorded in a window
//! (raw frames with the ids the DBC does not know marked, or decoded signals), and the ring of what came in on
//! another connection (`/integrations/connections/{connection}/feed`), where a car's position is left out for whoever
//! may not see the car. The car is a made-up one (synth: a made-up VIN, made-up places, a public signing seed).

use engine::Engine;
use model::CarId;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use web::testkit::{Client, TestServer};

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

async fn put(store: &ingest::Store, judge: &ingest::Judge, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete, "{name}");
    judge.arrived(name).await.unwrap();
}

async fn ok(c: &mut Client, path: &str) -> Value {
    let r = c.get(path).await;
    assert_eq!(r.status, 200, "{path}: {}", r.text());
    r.json()
}

const ALL: &str = "from_ms=0&to_ms=4102444799999";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn can_logs_are_filtered_added_up_and_downloaded_and_feeds_hide_positions() {
    let sc = synth::Scenario::new(7).days(1).rates(synth::Rates::Light).with_trouble(false);
    let logs: Vec<synth::LogFile> = sc.logs().collect();
    assert!(logs.len() > 3);
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store.clone(), engine::Options { workers: 2, ..engine::Options::default() });
    let judge = ingest::Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    for log in &logs {
        put(&store, &judge, &log.name, &log.bytes).await;
        put(&store, &judge, &log.sidecar_name(), &log.sidecar_bytes()).await;
    }
    engine.idle().await;
    let car_id = engine::query::all_cars(&engine).unwrap()[0];
    let car = format!("c{car_id}");
    let (e2, d2) = (engine.clone(), db.clone());
    let s = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2))).await;
    let mut admin = s.admin().await;
    let mut watch = s.watch(&mut admin, &[car_id]).await;

    // the list: each row with its size and what its sidecar says; filters by result, key and name
    let list = ok(&mut admin, &format!("/api/v1/cars/{car}/logs?{ALL}&limit=500")).await;
    let rows = list["items"].as_array().unwrap().clone();
    assert_eq!(rows.len(), logs.len());
    let first = logs.iter().find(|l| l.name == rows[0]["name"]).unwrap();
    assert_eq!(rows[0]["size_bytes"].as_u64(), Some(first.bytes.len() as u64), "{}", rows[0]);
    assert!(matches!(rows[0]["format"].as_str(), Some("candump" | "columns")), "{}", rows[0]);
    assert!(rows[0]["app_version"].is_string() && rows[0]["closed_because"].is_string(), "{}", rows[0]);
    let key = rows[0]["key"].as_str().unwrap().to_string();
    let verified = ok(&mut admin, &format!("/api/v1/cars/{car}/logs?{ALL}&limit=500&result=verified")).await;
    let failed = ok(&mut admin, &format!("/api/v1/cars/{car}/logs?{ALL}&limit=500&result=failed")).await;
    let n_ok = verified["items"].as_array().unwrap().len();
    assert_eq!(n_ok + failed["items"].as_array().unwrap().len(), rows.len());
    let by_key = ok(&mut admin, &format!("/api/v1/cars/{car}/logs?{ALL}&limit=500&key={key}")).await;
    assert_eq!(by_key["items"].as_array().unwrap().len(), rows.len());
    let none = ok(&mut admin, &format!("/api/v1/cars/{car}/logs?{ALL}&key=zz9999")).await;
    assert!(none["items"].as_array().unwrap().is_empty());
    let one = rows[1]["name"].as_str().unwrap().to_string();
    let found = ok(&mut admin, &format!("/api/v1/cars/{car}/logs?{ALL}&q={}", &one[one.len() - 14..])).await;
    assert!(found["items"].as_array().unwrap().iter().any(|r| r["name"] == one.as_str()), "{found}");
    // a page and the next with the same filters, a cursor of other filters refused
    let p1 = ok(&mut admin, &format!("/api/v1/cars/{car}/logs?{ALL}&limit=2&result=verified")).await;
    let next = p1["next"].as_str().unwrap().to_string();
    let p2 = ok(&mut admin, &format!("/api/v1/cars/{car}/logs?{ALL}&limit=2&result=verified&after={next}")).await;
    assert_ne!(p1["items"][0]["name"], p2["items"][0]["name"]);
    let r = admin.get(&format!("/api/v1/cars/{car}/logs?{ALL}&limit=2&result=failed&after={next}")).await;
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(admin.get(&format!("/api/v1/cars/{car}/logs?result=nope")).await.status, 400);

    // the totals
    let t = ok(&mut admin, &format!("/api/v1/cars/{car}/logs/totals?{ALL}")).await;
    assert_eq!(t["count"].as_u64(), Some(rows.len() as u64), "{t}");
    assert_eq!(t["verified"].as_u64(), Some(n_ok as u64));
    let bytes: u64 = logs.iter().map(|l| l.bytes.len() as u64).sum();
    assert_eq!(t["bytes"].as_u64(), Some(bytes));
    assert_eq!(t["keys"][0], key.as_str());

    // downloads: the log as uploaded, as candump text, its sidecar; each in the audit log; never for a watch account
    let path = format!("/api/v1/cars/{car}/logs/files/{}", first.name);
    let r = admin.get(&path).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.body, first.bytes);
    assert!(r.header("content-disposition").unwrap().contains(".log.xz"));
    let r = admin.get(&format!("{path}?as=candump")).await;
    assert_eq!(r.status, 200);
    let text = r.text();
    assert!(text.lines().filter(|l| l.starts_with('(')).count() > 10, "{}", &text[..200.min(text.len())]);
    let r = admin.get(&format!("{path}?as=sidecar")).await;
    assert_eq!(r.json()["file"], first.name.as_str());
    assert_eq!(watch.get(&path).await.status, 403);
    let r = admin.get(&format!("/api/v1/cars/{car}/logs/files/zz9999_20261108T100000Z_1.log.xz")).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_log")));
    let audit = ok(&mut admin, "/api/v1/audit?limit=50&group=cars").await;
    let downloaded = audit["items"].as_array().unwrap().iter().filter(|e| e["action"] == "can-log-downloaded").count();
    assert_eq!(downloaded, 3, "{audit}");
    // a download refused for being one too many is not in the audit log as done
    let me = ok(&mut admin, "/api/v1/me").await;
    let id: u64 = me["id"].as_str().unwrap().trim_start_matches('a').parse().unwrap();
    // every turn running is this admin's, and one more of theirs waits: the next is refused at once
    let mut held = Vec::new();
    for _ in 0..web::heavy::RUNNING {
        held.push(s.app.heavy.turn(id).await.unwrap());
    }
    let app = s.app.clone();
    let waiting = tokio::spawn(async move {
        for _ in web::heavy::RUNNING..web::heavy::PER_ACCOUNT {
            drop(app.heavy.turn(id).await);
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let r = admin.get(&format!("{path}?as=candump")).await;
    assert_eq!(r.status, 429, "{}", r.text());
    let (a0, b0) = (first.start_ms, first.start_ms + 60_000);
    let r = admin.get(&format!("/api/v1/cars/{car}/logs/window?key={key}&from_ms={a0}&to_ms={b0}")).await;
    assert_eq!(r.status, 429, "{}", r.text());
    drop(held);
    waiting.await.unwrap();
    let audit = ok(&mut admin, "/api/v1/audit?limit=50&group=cars").await;
    let items = audit["items"].as_array().unwrap();
    assert_eq!(items.iter().filter(|e| e["action"] == "can-log-downloaded").count(), 3, "{audit}");
    assert_eq!(items.iter().filter(|e| e["action"] == "can-window-downloaded").count(), 0, "{audit}");
    // a log cut short says so at the end of its candump text, never passes for a whole one
    // the same key and time as the first, another index (…_<index>.log.xz)
    let cut_name = format!("{}_99999.log.xz", first.name.rsplit_once('_').unwrap().0);
    assert!(trust::LogName::parse(&cut_name).is_some(), "{cut_name}");
    put(&store, &judge, &cut_name, &first.bytes[..first.bytes.len() / 2]).await;
    let r = admin.get(&format!("/api/v1/cars/{car}/logs/files/{cut_name}?as=candump")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    let last = text.lines().last().unwrap_or("");
    assert!(last.starts_with("# stopped:") || last.starts_with("# truncated:"), "{last}");

    // a window: every frame between two times, unknown ids marked; or the signals as CSV
    let (a, b) = (first.start_ms, first.start_ms + 120_000);
    let w = format!("/api/v1/cars/{car}/logs/window?key={key}&from_ms={a}&to_ms={b}");
    // every turn downloads may have is taken (paused ones, say): one more waits, a page's query does not
    let mut open = Vec::new();
    for i in 1..web::heavy::RUNNING as u64 {
        open.push(s.app.heavy.download_turn(u64::MAX - i).await.unwrap());
    }
    let soon = std::time::Duration::from_millis(300);
    for path in [format!("{path}?as=candump"), w.clone()] {
        assert!(tokio::time::timeout(soon, admin.clone().get(&path)).await.is_err(), "{path} took the last turn");
    }
    assert!(s.app.heavy.turn(u64::MAX).await.is_ok());
    drop(open);
    let r = admin.get(&w).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    assert!(text.starts_with("# Sentry Mate"), "{}", &text[..100.min(text.len())]);
    // (the log cut short is named)
    let cut =
        |t: &str| t.lines().any(|l| l.starts_with(&format!("# log {cut_name} ")) && l.contains("could not be read"));
    assert!(cut(&text), "{cut_name}: {}", text.lines().last().unwrap_or(""));
    let frames: Vec<&str> = text.lines().filter(|l| l.starts_with('(')).collect();
    assert!(!frames.is_empty());
    for f in &frames {
        let t: f64 = f[1..f.find(')').unwrap()].parse().unwrap();
        assert!(t * 1000.0 >= a as f64 - 1.0 && t * 1000.0 < b as f64 + 1.0, "{f}");
    }
    let r = admin.get(&format!("{w}&as=signals")).await;
    assert_eq!(r.status, 200);
    assert!(r.text().starts_with("timestamp_utc,t_ms,signal,message,value,unit,value_name,t_time\n"));
    assert!(r.text().lines().count() > 2);
    assert!(cut(&r.text()), "{cut_name}: {}", r.text().lines().last().unwrap_or(""));
    let r =
        admin.get(&format!("/api/v1/cars/{car}/logs/window?key={key}&from_ms={a}&to_ms={}", a + 7 * 3_600_000)).await;
    assert_eq!(r.status, 422, "{}", r.text());
    let r = admin.get(&format!("/api/v1/cars/{car}/logs/window?key=zz9999&from_ms={a}&to_ms={b}")).await;
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(watch.get(&w).await.status, 403);

    // a connection's ring: newest first, filtered, a position only for an admin who sees the car
    let conn = "teslamate_mqtt";
    model::feed::push(conn, model::feed::Entry::new(1_000, "vehicle_list").status(Some(200)));
    model::feed::push(
        conn,
        model::feed::Entry::new(2_000, "vehicle_data").car(Some(car_id)).field("soc", 55.0).private_field("lat", 45.5),
    );
    model::feed::push(conn, model::feed::Entry::new(3_000, "vehicle_data").car(None).private_field("lat", 45.5));
    model::feed::push(
        conn,
        model::feed::Entry::new(4_000, "vehicle_data").ok(false).status(Some(429)).code("rate_limited"),
    );
    let f = ok(&mut admin, &format!("/api/v1/integrations/connections/{conn}/feed")).await;
    let items = f["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(items[0]["status"], 429);
    assert_eq!(f["totals"]["rate_limited"], 1);
    assert_eq!(items[2]["fields"]["lat"], 45.5);
    assert_eq!(items[2]["car"], car.as_str());
    assert!(items[1]["fields"].get("lat").is_none() && items[1]["location_hidden"] == true, "{}", items[1]);
    let errs = ok(&mut admin, &format!("/api/v1/integrations/connections/{conn}/feed?errors=true")).await;
    assert_eq!(errs["items"].as_array().unwrap().len(), 1);
    let since = items[1]["seq"].as_u64().unwrap();
    let newer = ok(&mut admin, &format!("/api/v1/integrations/connections/{conn}/feed?since={since}")).await;
    assert_eq!(newer["items"].as_array().unwrap().len(), 1);
    let paged = ok(&mut admin, &format!("/api/v1/integrations/connections/{conn}/feed?limit=2")).await;
    let back = paged["next"].as_u64().unwrap();
    let older = ok(&mut admin, &format!("/api/v1/integrations/connections/{conn}/feed?limit=2&before={back}")).await;
    assert_eq!(older["items"].as_array().unwrap().len(), 2);
    assert_eq!(older["items"][1]["kind"], "vehicle_list");
    assert_eq!(watch.get(&format!("/api/v1/integrations/connections/{conn}/feed")).await.status, 403);
    // an admin of some cars only has no connection feeds: a ring is about any car, and its counts, newest seq and
    // the pace of its events would say when a car they may not see was busy or failing
    let other = car_id + 1000;
    model::feed::push(conn, model::feed::Entry::new(5_000, "message").car(Some(other)).field("soc", 81.0));
    let r = admin
        .post(
            "/api/v1/accounts",
            serde_json::json!({ "name": "fleet", "password": "a long enough password here", "role": "admin",
                                "cars": [car.as_str()], "confirm_password": web::testkit::ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let mut some = s.client();
    let r = some
        .post("/api/v1/session", serde_json::json!({ "name": "fleet", "password": "a long enough password here" }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    for path in
        [format!("/api/v1/integrations/connections/{conn}/feed"), "/api/v1/integrations/connections/tiles/feed".into()]
    {
        let r = some.get(&path).await;
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{path}");
    }
    // their own car's CAN logs stay theirs
    assert_eq!(some.get(&format!("/api/v1/cars/{car}/logs")).await.status, 200);
    // the admin of every car: every item, counted since the server started
    let full = ok(&mut admin, &format!("/api/v1/integrations/connections/{conn}/feed?q=81")).await;
    assert_eq!(full["items"].as_array().unwrap().len(), 1, "the admin of every car sees it");
    let now = s.app.now();
    for k in 0..20 {
        model::feed::push(
            conn,
            model::feed::Entry::new(now - 1_000 + k, "vehicle_data").car(Some(other)).ok(false).status(Some(429)),
        );
    }
    let full = ok(&mut admin, &format!("/api/v1/integrations/connections/{conn}/feed")).await;
    assert_eq!((&full["totals"]["count"], &full["totals"]["last_minute_errors"]), (&25.into(), &20.into()));
    assert_eq!(full["seq"], full["items"][0]["seq"]);
    // the live `feed` event: to the admin of every car, never to an admin of some cars
    let publish = |app: web::AppState| {
        tokio::spawn(async move {
            for _ in 0..3 {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                app.events.publish(web::events::Event::Feed { newest: Arc::new(model::feed::newest()) });
            }
        })
    };
    let send = publish(s.app.clone());
    let theirs = some.events_for(1_500).await;
    send.await.unwrap();
    assert!(theirs.contains("200 OK") && !theirs.contains("event: feed"), "{theirs}");
    let send = publish(s.app.clone());
    let everyone = admin.events_for(1_500).await;
    send.await.unwrap();
    assert!(
        everyone.contains("event: feed") && everyone.contains(&format!("\"{conn}\":{}", full["seq"])),
        "{everyone}"
    );
    // an account's ring is there only while the account is (ids are used again)
    let r = admin.get("/api/v1/integrations/connections/tesla:tq_gone/feed").await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_feed")));
    let r = admin.get(&format!("/api/v1/integrations/connections/{car}/feed")).await;
    assert_eq!(r.status, 404);
    let r = admin.get(&format!("/api/v1/integrations/connections/smo:{car}/feed")).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_feed")));
}
