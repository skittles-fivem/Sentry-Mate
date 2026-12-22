#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A car's SMO app log through the real routers: sent to the upload port with the car's upload token, read, downloaded
//! and deleted on the web port by the admins who see the car, and by no one else. Made-up cars and lines.

use engine::Engine;
use ingest::app_logs::{AppLogs, Limits};
use model::{Car, CarId};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use web::events::Event;
use web::testkit::{Client, TestServer};

const T0: u64 = 1_797_530_400_000;
const MIN: u64 = 60_000;
const RUN_A: &str = "9f2c4e10a7b3d852";
const RUN_B: &str = "0123456789abcdef";
const C1: &str = "/api/v1/cars/c1/app-logs";
const C2: &str = "/api/v1/cars/c2/app-logs";

/// A server with the cars Blue (c1) and Red (c2), each with a CAN key and an upload token, and the upload port's
/// routes over the same app logs.
struct Port {
    s: TestServer,
    logs: Arc<AppLogs>,
    up: Arc<ingest::Uploads>,
    blue: String,
    red: String,
    /// A token of no car yet, and one tied to a CAN key no car here has.
    no_key: String,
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
    let (no_key, _) = tokens.create("").await.unwrap();
    let store = ingest::Store::new(data.join("can"), v.clone());
    let engine = Engine::new(db, store.clone(), engine::Options::default());
    let gate = gate::Gate::memory();
    let logs = AppLogs::with_limits(&data, v, gate.clone(), Limits { free_space: |_| u64::MAX, ..Limits::default() });
    let judge = ingest::Judge::new(store.clone());
    let up = ingest::Uploads::with_app_logs(store, tokens, judge, gate, Duration::from_millis(200), logs.clone());
    let ids: std::collections::HashSet<CarId> = cars.into_iter().collect();
    let (e2, l2) = (engine.clone(), logs.clone());
    let s =
        TestServer::start_with(move |b| b.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2)).service(l2)).await;
    logs.set_cars(web::resources::app_logs::cars(&s.app));
    let gone = secrets.pop().unwrap();
    let red = secrets.pop().unwrap();
    let blue = secrets.pop().unwrap();
    Port { s, logs, up, blue, red, no_key, gone, data, _engine: engine, _dir: dir }
}

fn line(run: &str, seq: u64, t: u64, level: &str, tag: &str, msg: &str) -> Value {
    json!({ "run": run, "seq": seq, "t": t, "level": level, "tag": tag, "msg": msg })
}

/// Sends the lines to the upload port (over TLS, as its server marks it): (status, body).
async fn post(p: &Port, token: &str, lines: &[Value]) -> (u16, Value) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    let mut req = axum::http::Request::builder()
        .method("POST")
        .uri(ingest::app_logs::PATH)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/x-ndjson")
        .body(axum::body::Body::from(body))
        .unwrap();
    req.extensions_mut().insert(ingest::Conn { tls: true, ip: "192.0.2.20".parse().unwrap() });
    let res = ingest::router(p.up.clone()).oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn saved(p: &Port, token: &str, lines: &[Value]) {
    let (status, b) = post(p, token, lines).await;
    assert_eq!((status, b["saved"].as_u64()), (200, Some(lines.len() as u64)), "{b}");
}

/// Blue's lines: a run of three, a freeze of 798 minutes, then a new start of two.
fn blues() -> Vec<Value> {
    let mut error = line(RUN_A, 2, T0 + MIN, "error", "can", "<script>alert(1)</script> Frames lost");
    error["data"] = json!({ "note": "Café" });
    error["build"] = json!(180);
    vec![
        line(RUN_A, 1, T0, "info", "app", "started"),
        error,
        line(RUN_A, 3, T0 + 2 * MIN, "warn", "net", "=1+1"),
        line(RUN_B, 1, T0 + 800 * MIN, "info", "app", "started"),
        line(RUN_B, 2, T0 + 801 * MIN, "error", "net", "later;=1+1;"),
    ]
}

async fn ok(c: &mut Client, path: &str) -> Value {
    let r = c.get(path).await;
    assert_eq!(r.status, 200, "{path}: {}", r.text());
    r.json()
}

/// The run and number of each line.
fn which(items: &Value) -> Vec<(String, u64)> {
    let one = |i: &Value| (i["run"].as_str().unwrap().to_string(), i["seq"].as_u64().unwrap());
    items.as_array().unwrap().iter().map(one).collect()
}

/// The audit log's entries of `action`.
async fn audited(admin: &mut Client, action: &str) -> Vec<Value> {
    let v = ok(admin, "/api/v1/audit?limit=200").await;
    v["items"].as_array().unwrap().iter().filter(|e| e["action"] == action).cloned().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cars_lines_are_its_admins_alone() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    saved(&p, &p.blue, &[line(RUN_A, 1, T0, "info", "app", "words of Blue")]).await;
    // (the same run and number: another car's line all the same)
    saved(&p, &p.red, &[line(RUN_A, 1, T0, "info", "app", "words of Red")]).await;
    for (path, own, other) in [(C1, "Blue", "Red"), (C2, "Red", "Blue")] {
        for path in [path.to_string(), format!("{path}/file"), format!("{path}?format=csv")] {
            let r = admin.get(&path).await;
            assert_eq!(r.status, 200, "{path}: {}", r.text());
            assert!(r.text().contains(&format!("words of {own}")), "{path}: {}", r.text());
            assert!(!r.text().contains(&format!("words of {other}")), "{path}: {}", r.text());
        }
        assert_eq!(ok(&mut admin, &format!("{path}/summary")).await["lines"], 1);
    }

    let reads = ["", "/summary", "/file"];
    // an admin of Red only: Blue's as a car that does not exist
    let mut some = p.s.admin_of(&mut admin, &[2]).await;
    for sub in reads {
        assert_eq!(some.get(&format!("{C2}{sub}")).await.status, 200, "{sub}");
        let hidden = some.get(&format!("{C1}{sub}")).await;
        assert_eq!((hidden.status, hidden.code().as_deref()), (404, Some("no_such_car")), "{sub}");
        let missing = some.get(&format!("/api/v1/cars/c99/app-logs{sub}")).await;
        assert_eq!((missing.status, missing.json()), (404, hidden.json()), "{sub}");
    }
    let r = some.delete(C1, Value::Null).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_car")));
    // a watch account of Blue, and no one signed in
    let mut watch = p.s.watch(&mut admin, &[1]).await;
    let mut nobody = p.s.client();
    for sub in reads {
        let r = watch.get(&format!("{C1}{sub}")).await;
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{sub}");
        let r = nobody.get(&format!("{C1}{sub}")).await;
        assert_eq!((r.status, r.code().as_deref()), (401, Some("not_signed_in")), "{sub}");
    }
    assert_eq!(watch.delete(C1, Value::Null).await.status, 403);
    assert_eq!(nobody.delete(C1, Value::Null).await.status, 401);
    assert_eq!(ok(&mut admin, &format!("{C1}/summary")).await["lines"], 1, "nothing deleted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lines_are_listed_filtered_and_summed_up() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    // none yet
    let v = ok(&mut admin, C1).await;
    assert_eq!(v, json!({ "items": [], "next": null, "newer": { "run_start": false, "gap_ms": null } }));
    let v = ok(&mut admin, &format!("{C1}/summary")).await;
    let none = json!({ "lines": 0, "bytes": 0, "last_received_ms": null, "build": null, "errors_24h": 0, "tags": [],
                       "runs": [], "keep_days": 30, "max_bytes": 52_428_800 });
    assert_eq!(v, none);

    saved(&p, &p.blue, &blues()).await;
    let r = admin.get(C1).await;
    assert!(r.header("content-type").unwrap().starts_with("application/json"));
    let v = r.json();
    let (a, b) = (RUN_A.to_string(), RUN_B.to_string());
    let all = vec![(b.clone(), 2), (b.clone(), 1), (a.clone(), 3), (a.clone(), 2), (a.clone(), 1)];
    assert_eq!(which(&v["items"]), all);
    assert_eq!(v["next"], Value::Null);
    // a start of the app, with the silence before it
    let marks: Vec<(bool, Option<u64>)> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["run_start"].as_bool().unwrap(), i["gap_ms"].as_u64()))
        .collect();
    assert_eq!(marks, [(false, None), (true, Some(798 * MIN)), (false, None), (false, None), (true, None)]);
    assert!(v["items"][0].as_object().unwrap().contains_key("gap_ms"), "null, not left out: {v}");
    // the text as it was sent, and what the app did not send left out
    let error = &v["items"][3];
    assert_eq!(error["msg"], "<script>alert(1)</script> Frames lost");
    assert_eq!((&error["data"], &error["build"]), (&json!({ "note": "Café" }), &json!(180)));
    assert_eq!((error["t"].as_u64(), error["level"].as_str()), (Some(T0 + MIN), Some("error")));
    assert!(error["received"].as_u64().unwrap() > 1_700_000_000_000, "{error}");
    assert!(v["items"][0].get("data").is_none() && v["items"][0].get("build").is_none(), "{v}");

    // the filters
    for (q, n) in [
        ("level=error", 2),
        ("level=error,warn", 3),
        ("tag=net", 2),
        ("tag=net,app", 4),
        ("tag=none", 0),
        (format!("run={RUN_A}").as_str(), 3),
        ("q=FRAMES", 1),
        ("q=caf%C3%A9", 1),
        ("q=%3Cscript", 1),
        ("level=error&tag=net&q=later", 1),
    ] {
        let v = ok(&mut admin, &format!("{C1}?{q}")).await;
        assert_eq!(v["items"].as_array().unwrap().len(), n, "{q}: {v}");
    }
    let long = format!("q={}", "x".repeat(201));
    let run = "run=9f2c4e10a7b3d85z";
    for q in ["level=loud", "level=error,loud", "run=9f2c", run, long.as_str(), "limit=0", "limit=501"] {
        let r = admin.get(&format!("{C1}?{q}")).await;
        assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")), "{q}: {}", r.text());
    }
    // a start and a silence among the lines a filter hides are on the line after them
    let v = ok(&mut admin, &format!("{C1}?level=error&limit=1")).await;
    assert_eq!((&v["items"][0]["run_start"], &v["items"][0]["gap_ms"]), (&json!(true), &json!(798 * MIN)), "{v}");

    // (and before the first line it shows, beside the lines)
    let v = ok(&mut admin, &format!("{C1}?run={RUN_A}&level=info")).await;
    assert_eq!(v["newer"], json!({ "run_start": false, "gap_ms": null }), "another run's are not this one's: {v}");
    let v = ok(&mut admin, &format!("{C1}?q=frames")).await;
    assert_eq!(v["newer"], json!({ "run_start": true, "gap_ms": 798 * MIN }), "{v}");

    // page by page to the end; a cursor goes with its filters
    let (mut got, mut path) = (Vec::new(), format!("{C1}?limit=2"));
    for _ in 0..5 {
        let v = ok(&mut admin, &path).await;
        got.extend(which(&v["items"]));
        let Some(next) = v["next"].as_str() else { break };
        let r = admin.get(&format!("{C1}?limit=2&level=error&after={next}")).await;
        assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")), "{}", r.text());
        path = format!("{C1}?limit=2&after={next}");
    }
    assert_eq!(got, all);

    // CSV: every line, not a page; text a spreadsheet would run is only shown
    let r = admin.get(&format!("{C1}?format=csv&limit=1")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.header("content-type").unwrap().starts_with("text/csv"));
    let csv = r.text();
    let rows: Vec<&str> = csv.trim_start_matches('\u{feff}').trim_end().split("\r\n").collect();
    assert_eq!(rows.len(), 6, "{csv}");
    assert_eq!(rows[0], "build,data,gap_ms,level,msg,received,run,run_start,seq,t,tag,received_time,t_time");
    assert!(rows[5].contains(&format!(",{T0},")), "{csv}");
    assert!(rows[5].ends_with(",2026-12-17 19:00:00 +01:00"), "the app's time for people, in the car's zone: {csv}");
    let error = "180,\"{\"\"note\"\":\"\"Café\"\"}\",,error,<script>alert(1)</script> Frames lost,";
    assert!(rows[4].starts_with(error), "{csv}");
    assert!(rows[3].contains(",'=1+1,"), "{csv}");
    // (also after a semicolon, where a spreadsheet with that list separator cuts)
    assert!(rows[1].contains(",later;'=1+1;,"), "{csv}");
    let csv = admin.get(&format!("{C1}?format=csv&level=warn")).await.text();
    assert_eq!(csv.trim_end().split("\r\n").count(), 2, "{csv}");
    assert_eq!(audited(&mut admin, "app-log-downloaded").await.len(), 2, "each CSV is a download too");

    // the summary
    let v = ok(&mut admin, &format!("{C1}/summary")).await;
    assert_eq!((v["lines"].as_u64(), v["errors_24h"].as_u64(), v["build"].as_u64()), (Some(5), Some(2), Some(180)));
    assert_eq!(v["tags"], json!(["app", "can", "net"]));
    assert!(v["bytes"].as_u64().unwrap() > 0 && v["last_received_ms"].as_u64().is_some(), "{v}");
    let runs = json!([
        { "run": RUN_B, "first_ms": T0 + 800 * MIN, "last_ms": T0 + 801 * MIN, "lines": 2, "build": null },
        { "run": RUN_A, "first_ms": T0, "last_ms": T0 + 2 * MIN, "lines": 3, "build": 180 },
    ]);
    assert_eq!(v["runs"], runs);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_download_is_every_line_oldest_first_and_audited() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    saved(&p, &p.blue, &blues()).await;
    let file = format!("{C1}/file");
    let r = admin.get(&file).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("application/x-ndjson"));
    let name = r.header("content-disposition").unwrap().to_string();
    assert!(name.starts_with("attachment; filename=\"smo-app-log-c1-20") && name.ends_with(".ndjson\""), "{name}");
    let lines: Vec<Value> = r.text().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 5);
    for (got, sent) in lines.iter().zip(blues()) {
        let mut got = got.clone();
        assert!(got.as_object_mut().unwrap().remove("received").is_some_and(|r| r.is_u64()));
        assert_eq!(got, sent, "as it was sent, in the order it was");
    }
    // the same filters
    let r = admin.get(&format!("{file}?level=error&q=LATER")).await;
    assert_eq!(r.text().lines().count(), 1, "{}", r.text());
    assert_eq!(admin.get(&format!("{file}?level=loud")).await.status, 400);

    // each download is audited, with none of the lines' words nor the search's
    let entries = audited(&mut admin, "app-log-downloaded").await;
    assert_eq!(entries.len(), 2, "{entries:?}");
    for e in &entries {
        let words = e["summary"].as_str().unwrap();
        assert!(e["target"] == "car:c1" && words.contains("Blue"), "{e}");
        assert!(!words.to_lowercase().contains("later") && !words.contains("Frames"), "{e}");
    }

    // a download refused for being one too many is not audited
    let me = ok(&mut admin, "/api/v1/me").await;
    let id: u64 = me["id"].as_str().unwrap().trim_start_matches('a').parse().unwrap();
    let mut held = Vec::new();
    for _ in 0..web::heavy::RUNNING {
        held.push(p.s.app.heavy.turn(id).await.unwrap());
    }
    let app = p.s.app.clone();
    let waiting = tokio::spawn(async move {
        for _ in web::heavy::RUNNING..web::heavy::PER_ACCOUNT {
            drop(app.heavy.turn(id).await);
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r = admin.get(&file).await;
    assert_eq!((r.status, r.code().as_deref()), (429, Some("throttled")), "{}", r.text());
    drop(held);
    waiting.await.unwrap();

    // every turn downloads may have is taken (paused ones, say): one more waits, a page's query does not
    let mut open = Vec::new();
    for i in 1..web::heavy::RUNNING as u64 {
        open.push(p.s.app.heavy.download_turn(u64::MAX - i).await.unwrap());
    }
    for path in [file.clone(), format!("{C1}?format=csv")] {
        let early = tokio::time::timeout(Duration::from_millis(300), admin.clone().get(&path)).await;
        assert!(early.is_err(), "{path} took the last turn");
    }
    assert!(p.s.app.heavy.turn(u64::MAX).await.is_ok());
    assert_eq!(audited(&mut admin, "app-log-downloaded").await.len(), 2);
    drop(open);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_takes_one_cars_lines_and_is_audited() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    saved(&p, &p.blue, &blues()).await;
    saved(&p, &p.red, &blues()[..1]).await;

    // the data folder closed to writes: refused, nothing deleted
    let closed = gate::Closed { code: "moving", message: "A copy is being taken.".into(), retry_after_s: 60 };
    p.logs.gate.close(closed);
    let r = admin.delete(C1, Value::Null).await;
    assert_eq!((r.status, r.code().as_deref()), (503, Some("moving")), "{}", r.text());
    assert_eq!(r.header("retry-after"), Some("60"));
    p.logs.gate.reopen();
    assert_eq!(ok(&mut admin, &format!("{C1}/summary")).await["lines"], 5);

    // with no password
    let r = admin.delete(C1, Value::Null).await;
    assert_eq!((r.status, r.json()), (200, json!({ "deleted": 5 })), "{}", r.text());
    assert_eq!(ok(&mut admin, C1).await["items"], json!([]));
    assert_eq!(ok(&mut admin, &format!("{C2}/summary")).await["lines"], 1, "Red's stay");
    // nothing there: nothing to audit
    let r = admin.delete(C1, Value::Null).await;
    assert_eq!((r.status, r.json()), (200, json!({ "deleted": 0 })));
    let entries = audited(&mut admin, "app-log-deleted").await;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["target"], "car:c1");
    assert_eq!(entries[0]["summary"], "Deleted the SMO app log of Blue (5 lines).");
    assert!(audited(&mut admin, "change").await.is_empty(), "never the guard's own entry");
    // what the app sends afterwards is kept
    saved(&p, &p.blue, &blues()[..2]).await;
    assert_eq!(ok(&mut admin, &format!("{C1}/summary")).await["lines"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_without_a_car_here_stores_nothing() {
    let p = port().await;
    for token in [&p.no_key, &p.gone] {
        let (status, b) = post(&p, token, &blues()).await;
        assert_eq!((status, b["code"].as_str()), (409, Some("no_car")), "{b}");
    }
    let (status, b) = post(&p, "smt_not-a-token", &blues()).await;
    assert_eq!((status, b["code"].as_str()), (401, Some("bad_token")), "{b}");
    assert!(!p.data.join("app-logs").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_pages_of_the_cars_admins_hear_of_new_lines_and_of_a_delete() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let mut blues_admin = p.s.admin_named(&mut admin, "blue", &[1]).await;
    let mut reds_admin = p.s.admin_named(&mut admin, "red", &[2]).await;
    let mut watch = p.s.watch(&mut admin, &[1]).await;
    let mut owner = admin.clone();
    // (sent a few times: a stream that opens late hears the later ones)
    let send = async {
        for seq in 1..=6 {
            tokio::time::sleep(Duration::from_millis(400)).await;
            saved(&p, &p.blue, &[line(RUN_A, seq, T0 + seq, "info", "app", "words of Blue")]).await;
        }
    };
    let (owners, blues, reds, watchs, ()) = tokio::join!(
        owner.events_for(3_500),
        blues_admin.events_for(3_500),
        reds_admin.events_for(3_500),
        watch.events_for(3_500),
        send
    );
    for (who, got) in [("the owner", &owners), ("Blue's admin", &blues)] {
        assert!(got.contains("event: app_log\n") && got.contains("data: {\"car\":\"c1\"}\n"), "{who}: {got}");
        assert!(!got.contains("words of"), "{who}: the event has no lines: {got}");
    }
    for (who, got) in [("Red's admin", &reds), ("a watch account", &watchs)] {
        assert!(got.contains("200 OK") && !got.contains("app_log"), "{who}: {got}");
    }

    // a delete; one that finds nothing tells no one
    let mut rx = p.s.app.events.subscribe();
    let mut told = || {
        let mut n = 0;
        while let Ok(e) = rx.try_recv() {
            n += usize::from(matches!(&*e, Event::Live { name: "app_log", car: Some(1), admins_only: true, .. }));
        }
        n
    };
    assert_eq!(admin.delete(C1, Value::Null).await.json()["deleted"], 6);
    assert_eq!(told(), 1);
    assert_eq!(admin.delete(C1, Value::Null).await.json()["deleted"], 0);
    assert_eq!(told(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_app_log_is_no_can_log() {
    let p = port().await;
    let mut admin = p.s.admin().await;
    let before = can_side(&mut admin).await;
    assert_eq!((&before[0], &before[1]["count"]), (&json!([]), &json!(0)), "{before:?}");
    saved(&p, &p.blue, &blues()).await;
    assert_eq!(can_side(&mut admin).await, before);
    // (a folder under can/ alone would make the key one with CAN logs)
    assert!(p.data.join("app-logs/key-blue").is_dir());
    assert!(!p.data.join("can/key-blue").exists());
}

/// What Blue's CAN logs, timeline and upload figures are.
async fn can_side(admin: &mut Client) -> Vec<Value> {
    let period = "from_ms=0&to_ms=4102444799999";
    let mut out = vec![
        ok(admin, &format!("/api/v1/cars/c1/logs?{period}")).await["items"].take(),
        ok(admin, &format!("/api/v1/cars/c1/logs/totals?{period}")).await,
        ok(admin, &format!("/api/v1/cars/c1/timeline?{period}")).await["items"].take(),
    ];
    let mut health = ok(admin, "/api/v1/cars/c1/health").await;
    for figure in ["last_upload_ms", "newest_log_ms", "keys", "logs_waiting", "missing_logs", "log_checks"] {
        assert!(health.get(figure).is_some(), "{figure}: {health}");
        out.push(health[figure].take());
    }
    out
}
