#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The connections overview (`/integrations/overview`) through the real router (web::testkit), over an engine with
//! one made-up car and no logs (nothing to decode): the rows in their order, the hourly counters (day, week, today,
//! the 24 hours), a problem recorded and resolved (the release check against a stand-in GitHub that first does not
//! answer, then does), the counters saved and read back, and a watch account refused.

use engine::Engine;
use model::CarId;
use serde_json::{Value, json};
use std::sync::Arc;
use web::resources::overview::Tracker;
use web::testkit::{Client, FakeGitHub, TestServer};

const THIS_BUILD: &str = "1111111111111111111111111111111111111111";
const NEWEST_BUILD: &str = "abc1234def5678901234567890abcdef12345678";
const HOUR_MS: u64 = 3_600_000;

/// The server's upkeep as the running server makes it: off the async threads (it reads the upload tokens with a
/// blocking call, which a test's async thread may not make).
async fn upkeep(app: &web::AppState) {
    let a = app.clone();
    tokio::task::spawn_blocking(move || web::resources::overview::upkeep(&a)).await.unwrap();
}

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

struct Setup {
    s: TestServer,
    fake: Arc<FakeGitHub>,
    _engine: Engine,
    tokens: Option<Arc<ingest::Tokens>>,
    _dir: tempfile::TempDir,
}

async fn setup() -> Setup {
    setup_with(false).await
}

/// `tokens`: the engine is given upload tokens (as a server's is), with one tied to the car's key.
async fn setup_with(tokens: bool) -> Setup {
    setup_cars(tokens, 1).await
}

/// The key of made-up car `i` (1 on).
fn key_of(i: u32) -> String {
    format!("k{i:016}")
}

/// [`setup_with`] with `cars` made-up cars (`c1` on), each with a CAN Bridge key that has sent nothing yet; only the
/// first has a token.
async fn setup_cars(tokens: bool, cars: u32) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, engine::Options { workers: 1, ..engine::Options::default() });
    let tokens = if tokens {
        let t = Arc::new(ingest::Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap());
        let (_, tok) = t.create("Test car").await.unwrap();
        t.tie(&tok, "k0000000000000001").await.unwrap();
        engine.set_tokens(t.clone());
        Some(t)
    } else {
        None
    };
    engine.start().unwrap();
    // made-up cars, each with a CAN Bridge key that has sent nothing yet
    for i in 1..=cars {
        db.create_car(model::Car {
            id: 0,
            name: if i == 1 { "Test car".into() } else { format!("Test car {i}") },
            vehicle_keys: vec![key_of(i)],
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(false),
            efficiency_wh_km: None,
            created_ms: 1,
            inputs: model::Inputs::SMO,
        })
        .unwrap();
    }
    let fake = Arc::new(FakeGitHub::default());
    let build = release::Build::from_parts("0.1.0", Some("12"), Some(THIS_BUILD), Some("2026-11-22T08:00:00Z"));
    let (e2, d2, f2) = (engine.clone(), db.clone(), fake.clone());
    let s = TestServer::start_with(move |b| {
        b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2)).release_check(f2, build)
    })
    .await;
    Setup { s, fake, _engine: engine, tokens, _dir: dir }
}

fn answer_github(fake: &FakeGitHub) {
    fake.answer(
        "/repos/skittles-fivem/Sentry-Mate/actions/workflows/image.yml/runs?branch=main&status=success&per_page=1",
        json!({ "total_count": 1, "workflow_runs": [
            { "head_sha": NEWEST_BUILD, "run_number": 57, "updated_at": "2026-11-24T10:00:00Z" } ] }),
    );
    fake.answer(
        &format!("/repos/skittles-fivem/Sentry-Mate/compare/{THIS_BUILD}...{NEWEST_BUILD}"),
        json!({ "status": "ahead", "ahead_by": 1, "behind_by": 0, "commits": [
            { "commit": { "message": "A made-up change" } } ] }),
    );
}

async fn overview(c: &mut Client) -> Value {
    let r = c.get("/api/v1/integrations/overview").await;
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()
}

fn conn(o: &Value, id: &str) -> Value {
    o["connections"].as_array().unwrap().iter().find(|c| c["id"] == id).cloned().unwrap_or_else(|| panic!("{id}: {o}"))
}

/// A CAN Bridge row's last contact is the bridge's last request the upload server accepted (a ping every few seconds
/// while it is online), not when the engine got to its newest log; Data health's "Last upload" is the same figure,
/// with the newest log's arrival beside it.
#[tokio::test(flavor = "multi_thread")]
async fn a_can_bridge_s_last_contact_is_its_last_request() {
    let t = setup_with(true).await;
    let mut admin = t.s.admin().await;
    let o = overview(&mut admin).await;
    let smo = conn(&o, "smo:c1");
    assert_eq!((smo["status"].clone(), smo["status_reason"].clone()), (json!("idle"), json!("no_upload_yet")), "{smo}");
    assert_eq!((smo["last_ok_ms"].clone(), smo["newest_log_ms"].clone()), (json!(null), json!(null)));
    assert_eq!(conn(&o, "mqtt")["newest_log_ms"], json!(null), "only on CAN Bridge rows");

    // the bridge pinged a minute ago; its newest log came three hours ago
    let now = o["read_ms"].as_u64().unwrap();
    let c = t.tokens.as_ref().unwrap().contacts();
    let tok = t.tokens.as_ref().unwrap().list().await.remove(0);
    c.log_arrived_at("k0000000000000001", now - 3 * HOUR_MS);
    c.seen_at(&tok.id, Some("k0000000000000001"), ingest::Call::Ping, now - 60_000);
    let o = overview(&mut admin).await;
    let smo = conn(&o, "smo:c1");
    assert_eq!((smo["status"].clone(), smo["status_reason"].clone()), (json!("live"), json!(null)), "{smo}");
    assert_eq!(smo["last_ok_ms"], json!(now - 60_000), "{smo}");
    assert_eq!(smo["newest_log_ms"], json!(now - 3 * HOUR_MS), "{smo}");
    let r = admin.get("/api/v1/cars/c1/health").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let h = r.json();
    assert_eq!(
        (h["last_upload_ms"].clone(), h["newest_log_ms"].clone()),
        (json!(now - 60_000), json!(now - 3 * HOUR_MS))
    );
    let k = &h["keys"][0];
    assert_eq!(
        (k["last_upload_ms"].clone(), k["newest_log_ms"].clone()),
        (json!(now - 60_000), json!(now - 3 * HOUR_MS))
    );

    // nothing for two days: a problem, whatever the logs
    c.seen_at(&tok.id, Some("k0000000000000001"), ingest::Call::Ping, now - 47 * HOUR_MS);
    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!(smo["last_ok_ms"], json!(now - 60_000), "an older request never moves it back");
    let t2 = setup_with(true).await;
    let mut admin2 = t2.s.admin().await;
    let c2 = t2.tokens.as_ref().unwrap().contacts();
    let tok2 = t2.tokens.as_ref().unwrap().list().await.remove(0);
    c2.seen_at(&tok2.id, Some("k0000000000000001"), ingest::Call::Upload, now - 47 * HOUR_MS);
    let smo = conn(&overview(&mut admin2).await, "smo:c1");
    assert_eq!((smo["status"].clone(), smo["status_reason"].clone()), (json!("problem"), json!("quiet")), "{smo}");
    assert_eq!(smo["last_ok_ms"], json!(now - 47 * HOUR_MS));
}

/// What was noted while the server's clock was ahead (a request and a log, in the contacts and in the car's record) is
/// not told as the last contact once the clock is right: the car would look live, and its silence go unsaid, until the
/// clock got there.
#[tokio::test(flavor = "multi_thread")]
async fn a_contact_noted_as_later_than_now_does_not_keep_a_car_live() {
    let t = setup_with(true).await;
    let mut admin = t.s.admin().await;
    let now = overview(&mut admin).await["read_ms"].as_u64().unwrap();
    let tokens = t.tokens.as_ref().unwrap();
    let tok = tokens.list().await.remove(0);
    let ahead = now + 5 * HOUR_MS;
    tokens.contacts().log_arrived_at("k0000000000000001", ahead);
    tokens.contacts().seen_at(&tok.id, Some("k0000000000000001"), ingest::Call::Ping, ahead);
    let arrived = |at_ms: u64| {
        let meta = engine::records::CarMeta { last_arrived_ms: Some(at_ms), ..Default::default() };
        engine::records::put_car_meta(t._engine.db(), 1, &meta).unwrap();
    };
    arrived(ahead);
    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!((smo["status"].clone(), smo["status_reason"].clone()), (json!("idle"), json!("no_upload_yet")), "{smo}");
    assert_eq!((smo["last_ok_ms"].clone(), smo["newest_log_ms"].clone()), (json!(null), json!(null)), "{smo}");
    let h = admin.get("/api/v1/cars/c1/health").await.json();
    assert_eq!((h["last_upload_ms"].clone(), h["newest_log_ms"].clone()), (json!(null), json!(null)), "{h}");
    assert!(!t._engine.smo_live(1));

    arrived(now - 60_000);
    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!(smo["newest_log_ms"], json!(now - 60_000), "{smo}");
    assert!(t._engine.smo_live(1));
}

/// The Overview of many cars reads the upload tokens once for all its rows (each token's file looked at once, none
/// decrypted when none changed), not once for each car: at 256 cars with a token each that was 67 000 token reads
/// and up to a minute for one answer. Each row still says whether its car has a token in use, as the car's health
/// does.
#[tokio::test(flavor = "multi_thread")]
async fn the_overview_of_many_cars_reads_each_upload_token_once() {
    const CARS: u32 = 40;
    let t = setup_cars(true, CARS).await;
    let tokens = t.tokens.clone().unwrap();
    // c1 has its token (from the setup); c2..c30 one each, c31..c35 one revoked, c36..c40 none; 10 for no car yet
    for i in 2..=35 {
        let (_, tok) = tokens.create(&format!("Test car {i}")).await.unwrap();
        tokens.tie(&tok, &key_of(i)).await.unwrap();
        if i > 30 {
            assert!(tokens.revoke(&tok.id).await.unwrap());
        }
    }
    for _ in 0..10 {
        tokens.create("").await.unwrap();
    }
    let all = tokens.list().await.len() as u64;
    assert_eq!(all, 45);
    let mut admin = t.s.admin().await;
    let before = tokens.reads();
    let o = overview(&mut admin).await;
    let first = tokens.reads();
    let o2 = overview(&mut admin).await;
    let second = tokens.reads();
    // (with room for one other read beside it: the server's own upkeep)
    for (a, b) in [(before, first), (first, second)] {
        assert!(
            b.opened - a.opened <= 2 * all,
            "{} token files opened for one Overview of {CARS} cars",
            b.opened - a.opened
        );
    }
    assert_eq!(second.decrypted, first.decrypted, "nothing changed: no token decrypted again");
    assert_eq!(o["connections"], o2["connections"]);
    for i in 1..=CARS {
        let row = conn(&o, &format!("smo:c{i}"));
        let want = if i <= 30 { "no_upload_yet" } else { "uploads_off" };
        assert_eq!(row["status_reason"], json!(want), "c{i}: {row}");
    }
    // the car's health says the same, one car at a time
    for (car, enabled) in [("c1", true), ("c30", true), ("c31", false), ("c40", false)] {
        let r = admin.get(&format!("/api/v1/cars/{car}/health")).await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!(r.json()["uploads_enabled"], json!(enabled), "{car}");
    }
    // a token revoked while the server runs turns its car's row off at the next look
    let c2 = tokens.list().await.into_iter().find(|x| x.vehicle_key.as_deref() == Some(key_of(2).as_str())).unwrap();
    assert!(tokens.revoke(&c2.id).await.unwrap());
    assert_eq!(conn(&overview(&mut admin).await, "smo:c2")["status_reason"], json!("uploads_off"));
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_counters_and_problems() {
    let t = setup().await;
    let mut admin = t.s.admin().await;
    let mut watch = t.s.watch(&mut admin, &[]).await;

    // admins only, reads included
    let r = watch.get("/api/v1/integrations/overview").await;
    assert_eq!(r.status, 403, "{}", r.text());

    // every connection, in the fixed order; nothing set up yet
    let o = overview(&mut admin).await;
    let ids: Vec<&str> = o["connections"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["smo:c1", "teslamate_mqtt", "teslamate_db", "mqtt", "release_check"]);
    // the online map tiles and the address lookup work as before, but are no rows of this list
    assert!(!ids.iter().any(|id| matches!(*id, "tiles" | "geocoding")), "{ids:?}");
    let smo = conn(&o, "smo:c1");
    assert_eq!(
        (smo["kind"].clone(), smo["car"].clone(), smo["status"].clone(), smo["status_reason"].clone()),
        (json!("smo"), json!("c1"), json!("idle"), json!("no_upload_yet"))
    );
    // the row opens the car's CAN Bridge settings (its Live stream switch, upload tokens and keys)
    assert_eq!((smo["unit"].clone(), smo["link"].clone()), (json!("uploads"), json!("/settings/cars/c1#live-stream")));
    let mqtt = conn(&o, "mqtt");
    assert_eq!((mqtt["status"].clone(), mqtt["status_reason"].clone()), (json!("off"), json!("not_added")));
    assert_eq!(mqtt["uptime"], json!({ "day_pct": null, "week_pct": null }), "off all the time");
    let rc = conn(&o, "release_check");
    assert_eq!((rc["status"].clone(), rc["status_reason"].clone()), (json!("off"), json!("turned_off")));
    assert_eq!(conn(&o, "teslamate_mqtt")["status_reason"], "not_added");
    assert_eq!(o["totals"], json!({ "live": 0, "idle": 1, "paused": 0, "off": 4, "problem": 0 }));
    assert_eq!(o["problems"], json!([]));
    let now = o["read_ms"].as_u64().unwrap();
    assert_eq!(rc["hourly"].as_array().unwrap().len(), 24);
    assert_eq!(rc["hourly"][23]["hour_ms"], json!(now - now % HOUR_MS), "the last one the current hour");
    assert_eq!(
        rc["day"],
        json!({ "count": 0, "ok": 0, "errors": 0, "success_pct": null, "expected": 0, "by_kind": [] })
    );

    // counters: some now, some 3 hours ago, some 2 days ago
    let app = &t.s.app;
    app.overview.record("mqtt", now, 4, 1);
    app.overview.record("mqtt", now - 3 * HOUR_MS, 6, 0);
    app.overview.record("mqtt", now - 48 * HOUR_MS, 10, 2);
    app.overview.record("mqtt", now - 200 * HOUR_MS, 99, 0);
    let o = overview(&mut admin).await;
    let g = conn(&o, "mqtt");
    assert_eq!(
        g["day"],
        json!({ "count": 10, "ok": 9, "errors": 1, "success_pct": 90.0, "expected": 0, "by_kind": [] })
    );
    assert_eq!(
        g["week"],
        json!({ "count": 20, "ok": 17, "errors": 3, "success_pct": 85.0, "expected": 0, "by_kind": [] })
    );
    let midnight = now - now % (24 * HOUR_MS);
    let today = 4 + if now - 3 * HOUR_MS >= midnight { 6 } else { 0 };
    assert_eq!(g["today"], json!({ "count": today, "cap": null, "since_ms": midnight, "time_zone": "UTC" }));
    assert_eq!(g["hourly"][23], json!({ "hour_ms": now - now % HOUR_MS, "count": 4, "errors": 1 }));
    assert_eq!(g["hourly"][20]["count"], 6);
    assert_eq!(g["hourly"][22]["count"], 0);

    // the release check on: the stand-in GitHub does not answer, so its check fails -> a problem
    let v = admin.get("/api/v1/settings").await.json()["version"].as_u64().unwrap();
    let r = admin.patch("/api/v1/settings", json!({ "version": v, "release_check": { "enabled": true } })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut rel = Value::Null;
    for _ in 0..200 {
        rel = admin.get("/api/v1/release").await.json();
        if rel["status"] == "error" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(rel["status"], "error", "{rel}");
    let o = overview(&mut admin).await;
    let rc = conn(&o, "release_check");
    assert_eq!((rc["status"].clone(), rc["status_reason"].clone()), (json!("problem"), json!("unreachable")));
    assert_eq!(rc["last_error"]["code"], "unreachable");
    assert_eq!(rc["pace_s"], 86_400);
    assert_eq!((rc["day"]["count"].clone(), rc["day"]["errors"].clone()), (json!(1), json!(1)));
    assert_eq!(o["totals"]["problem"], 1);
    let p = o["problems"][0].clone();
    let start = p["start_ms"].as_u64().unwrap();
    assert_eq!(
        (p["connection"].clone(), p["kind"].clone(), p["resolved"].clone(), p["end_ms"].clone(), p["code"].clone()),
        (json!("release_check"), json!("release_check"), json!(false), Value::Null, json!("unreachable"))
    );
    assert_eq!(p["label"], "Release check");

    // an hour later GitHub answers: "check now" works and the problem ends
    t.s.advance(HOUR_MS);
    let o = overview(&mut admin).await;
    assert_eq!(o["problems"][0]["duration_ms"], json!(o["read_ms"].as_u64().unwrap() - start), "up to now");
    answer_github(&t.fake);
    let r = admin.post("/api/v1/release/check", json!({})).await;
    assert_eq!((r.status, r.json()["status"].clone()), (200, json!("newer")), "{}", r.text());
    let o = overview(&mut admin).await;
    let rc = conn(&o, "release_check");
    assert_eq!((rc["status"].clone(), rc["last_error"].clone()), (json!("live"), Value::Null));
    assert!(rc["last_ok_ms"].is_u64(), "{rc}");
    assert_eq!(
        rc["week"],
        json!({ "count": 2, "ok": 1, "errors": 1, "success_pct": 50.0, "expected": 0, "by_kind": [] })
    );
    let p = o["problems"][0].clone();
    assert_eq!((p["resolved"].clone(), p["end_ms"].as_u64()), (json!(true), Some(start + HOUR_MS)));
    assert_eq!(p["duration_ms"], HOUR_MS);
    assert_eq!(rc["uptime"]["day_pct"], 95.8, "an hour of the day in a problem");
    assert_eq!(o["totals"]["problem"], 0);

    // saved sealed in the web folder; read back by a new start
    app.overview.save(app.now()).unwrap();
    let again = Tracker::open(&app.dir, app.vault.clone());
    let n = app.now();
    assert_eq!(again.sum("mqtt", n - 7 * 24 * HOUR_MS, n), (20, 17, 3));
    assert_eq!(again.sum("release_check", n - 24 * HOUR_MS, n), (2, 1, 1));
    // a damaged file starts empty
    std::fs::write(app.dir.join(web::resources::overview::FILE), b"not sealed").unwrap();
    let empty = Tracker::open(&app.dir, app.vault.clone());
    assert_eq!(empty.sum("mqtt", 0, n), (0, 0, 0));
}

/// The CAN Bridge row's errors are the logs the engine left out of the car's history. They are named by why (with the
/// page that shows them), a log the server asked the car to send again is counted apart and is no error, and a log
/// worked on again (a hole mended) is no new error: the totals fall, which is not a new start.
#[tokio::test(flavor = "multi_thread")]
async fn a_can_bridge_s_errors_are_named_and_a_mended_log_is_no_new_error() {
    let t = setup().await;
    let mut admin = t.s.admin().await;
    // the first look takes the car's numbers in (none yet)
    let o = overview(&mut admin).await;
    assert_eq!(conn(&o, "smo:c1")["day"]["by_kind"], json!([]));
    assert_eq!(conn(&o, "mqtt")["day"]["by_kind"], json!([]), "only a CAN Bridge row names its errors");

    let set = |decoded: u64, could_not_sign: u64, failed_check: u64, not_stored: u64| {
        let mut m = engine::records::CarMeta { decoded, ..Default::default() };
        for (k, n) in [("could_not_sign", could_not_sign), ("failed_check", failed_check), ("not_stored", not_stored)] {
            if n > 0 {
                m.holes_by.insert(k.into(), n);
            }
        }
        m.holes = could_not_sign + failed_check + not_stored;
        engine::records::put_car_meta(t._engine.db(), 1, &m).unwrap();
    };
    set(970, 20, 8, 2);
    let o = overview(&mut admin).await;
    let smo = conn(&o, "smo:c1");
    assert_eq!(smo["day"]["errors"], json!(28), "{smo}");
    assert_eq!(smo["day"]["count"], json!(998), "the two asked of the car again are no try: {smo}");
    assert_eq!(smo["day"]["expected"], json!(2), "{smo}");
    assert_eq!(
        smo["day"]["by_kind"],
        json!([
            { "kind": "could_not_sign", "count": 20, "link": "/cars/c1/health#unsigned-logs" },
            { "kind": "failed_check", "count": 8, "link": "/cars/c1/health" },
        ]),
        "{smo}"
    );

    // one of them is mended (worked on again, now decoded): the counts fall, nothing new went wrong
    set(971, 19, 8, 2);
    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!((smo["day"]["errors"].clone(), smo["day"]["count"].clone()), (json!(28), json!(998)), "{smo}");
    assert_eq!(smo["week"]["by_kind"][0]["count"], json!(20), "{smo}");

    // a new log is left out, and the server asks for another one again
    set(971, 20, 8, 3);
    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!((smo["day"]["errors"].clone(), smo["day"]["expected"].clone()), (json!(29), json!(3)), "{smo}");
    assert_eq!(smo["day"]["by_kind"][0]["count"], json!(21), "{smo}");
}

/// A CAN Bridge's tries are the logs that arrived, each counted in the hour it arrived (the upload server notes it), so
/// a day of logs gives hours of counters whenever the engine works on them; the server's upkeep takes them in with no
/// page open, a look again counts nothing twice, the errors are the logs left out in the hour they were found, and an
/// hour never has fewer tries than errors.
#[tokio::test(flavor = "multi_thread")]
async fn a_can_bridge_s_uploads_are_counted_in_the_hours_they_arrived_with_no_page_open() {
    let t = setup_with(true).await;
    let mut admin = t.s.admin().await;
    let key = "k0000000000000001";
    let c = t.tokens.as_ref().unwrap().contacts();
    let app = &t.s.app;
    let now = app.now();
    let h0 = now - now % HOUR_MS;
    // logs that arrived 0, 1, 3, 6, 9 and 20 hours ago: 21 in all
    let day = [(0u64, 2u64), (1, 5), (3, 1), (6, 4), (9, 3), (20, 6)];
    for (ago, n) in day {
        for i in 0..n {
            c.log_arrived_at(key, h0 - ago * HOUR_MS + 1_000 + i);
        }
    }
    let total: u64 = day.iter().map(|(_, n)| n).sum();
    assert_eq!(total, 21);

    // the upkeep (no request) takes them into the hours they came in
    upkeep(app).await;
    for (ago, n) in day {
        let h = h0 - ago * HOUR_MS;
        assert_eq!(app.overview.sum("smo:c1", h, h + HOUR_MS - 1), (n, n, 0), "{ago} hours ago");
    }
    assert_eq!(
        app.overview.sum("smo:c1", h0 - 2 * HOUR_MS, h0 - 2 * HOUR_MS + HOUR_MS - 1).0,
        0,
        "an hour with no log"
    );

    let o = overview(&mut admin).await;
    let smo = conn(&o, "smo:c1");
    let hourly: Vec<u64> = smo["hourly"].as_array().unwrap().iter().map(|x| x["count"].as_u64().unwrap()).collect();
    assert_eq!(hourly.len(), 24);
    for (ago, n) in day {
        assert_eq!(hourly[23 - ago as usize], n, "{ago} hours ago: {hourly:?}");
    }
    assert_eq!(hourly.iter().filter(|n| **n > 0).count(), day.len(), "{hourly:?}");
    assert_eq!(hourly.iter().sum::<u64>(), total, "the hours add up to the day");
    assert_eq!((smo["day"]["count"].clone(), smo["day"]["errors"].clone()), (json!(total), json!(0)), "{smo}");
    let midnight = now - now % (24 * HOUR_MS);
    let today: u64 = day.iter().filter(|(ago, _)| h0 - ago * HOUR_MS >= midnight).map(|(_, n)| n).sum();
    assert_eq!(smo["today"]["count"], json!(today), "the hours since midnight add up to today: {smo}");

    // looked at again (a page, the upkeep), nothing is counted twice
    upkeep(app).await;
    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!(smo["day"]["count"], json!(total), "{smo}");

    // three more arrive this hour, and two logs are left out: the errors are in this hour, with its tries
    for i in 0..3 {
        c.log_arrived_at(key, h0 + 5_000 + i);
    }
    let mut m = engine::records::CarMeta { decoded: 20, holes: 2, ..Default::default() };
    m.holes_by.insert("failed_check".into(), 2);
    engine::records::put_car_meta(t._engine.db(), 1, &m).unwrap();
    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!(smo["hourly"][23], json!({ "hour_ms": h0, "count": 5, "errors": 2 }), "{smo}");
    assert_eq!(smo["day"]["count"], json!(total + 3), "{smo}");
    assert_eq!((smo["day"]["ok"].clone(), smo["day"]["errors"].clone()), (json!(total + 1), json!(2)), "{smo}");
    assert_eq!(smo["day"]["by_kind"], json!([{ "kind": "failed_check", "count": 2, "link": "/cars/c1/health" }]));

    // more errors than logs arrived in this hour (4 more found, 5 logs arrived, 2 of them errors already): the hour
    // has no fewer tries than errors, and the one error over goes back to the hour before, whose logs arrived earlier
    m.holes += 4;
    m.holes_by.insert("failed_check".into(), 6);
    engine::records::put_car_meta(t._engine.db(), 1, &m).unwrap();
    upkeep(app).await;
    let n = app.overview.sum("smo:c1", h0, h0 + HOUR_MS - 1);
    assert_eq!(n, (5, 0, 5), "5 logs arrived, all 5 left out: 5 tries, none ok");
    let before = app.overview.sum("smo:c1", h0 - HOUR_MS, h0 - 1);
    assert_eq!(before, (5, 4, 1), "the sixth error is on the hour before");
    // the tries are still the logs that arrived (no extra try), the errors all 6, over any span
    let all = app.overview.sum("smo:c1", h0 - 23 * HOUR_MS, h0 + HOUR_MS - 1);
    assert_eq!(all, (total + 3, total - 3, 6));
    // and it all survives a save and a start
    app.overview.save(app.now()).unwrap();
    let again = Tracker::open(&app.dir, app.vault.clone());
    assert_eq!(again.sum("smo:c1", h0 - 23 * HOUR_MS, h0 + HOUR_MS - 1), (total + 3, total - 3, 6));
}

/// Logs that arrive over several hours and are left out when the engine works through them later (a stop, a backlog)
/// are errors of the hours they arrived in as far as the server can tell: the hour they were found in, with no logs of
/// its own, gets no tries, so the day's tries are the logs that arrived and its success rate is the logs that worked.
#[tokio::test(flavor = "multi_thread")]
async fn a_can_bridge_s_errors_found_in_a_later_hour_are_put_on_the_hours_the_logs_arrived() {
    let t = setup_with(true).await;
    let mut admin = t.s.admin().await;
    let key = "k0000000000000001";
    let c = t.tokens.as_ref().unwrap().contacts();
    let app = &t.s.app;
    let now = app.now();
    let h0 = now - now % HOUR_MS;
    // 12 logs arrived 5, 3 and 1 hours ago: 4, 6 and 2; none this hour
    for (ago, n) in [(5u64, 4u64), (3, 6), (1, 2)] {
        for i in 0..n {
            c.log_arrived_at(key, h0 - ago * HOUR_MS + 1_000 + i);
        }
    }
    upkeep(app).await;
    assert_eq!(app.overview.sum("smo:c1", h0 - 23 * HOUR_MS, h0 + HOUR_MS - 1), (12, 12, 0));

    // the engine works through them and leaves 3 out
    let mut m = engine::records::CarMeta { decoded: 9, holes: 3, ..Default::default() };
    m.holes_by.insert("failed_check".into(), 3);
    engine::records::put_car_meta(t._engine.db(), 1, &m).unwrap();
    upkeep(app).await;
    assert_eq!(
        app.overview.sum("smo:c1", h0, h0 + HOUR_MS - 1),
        (0, 0, 0),
        "no log arrived this hour: no try, no error"
    );
    // the newest hours with logs take them: 2 logs of the hour before are the 2 first, the third the hour before that
    assert_eq!(app.overview.sum("smo:c1", h0 - HOUR_MS, h0 - 1), (2, 0, 2));
    assert_eq!(app.overview.sum("smo:c1", h0 - 3 * HOUR_MS, h0 - 3 * HOUR_MS + HOUR_MS - 1), (6, 5, 1));
    assert_eq!(app.overview.sum("smo:c1", h0 - 5 * HOUR_MS, h0 - 5 * HOUR_MS + HOUR_MS - 1), (4, 4, 0));
    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!(
        (smo["day"]["count"].clone(), smo["day"]["ok"].clone(), smo["day"]["errors"].clone()),
        (json!(12), json!(9), json!(3)),
        "{smo}"
    );
    assert_eq!(smo["day"]["success_pct"], json!(75.0), "{smo}");
}

/// The kinds of the errors a look puts on the hours the logs arrived in go to the same hours as the errors, so the day's
/// errors and its kinds always match: logs that arrived 30 hours ago (outside the day) and were left out now are the
/// week's errors and kinds, never the day's kinds with no day's errors; and over two hours, each hour's kinds are as
/// many as its errors.
#[tokio::test(flavor = "multi_thread")]
async fn a_can_bridge_s_kinds_of_errors_found_in_a_later_hour_go_with_the_errors() {
    let t = setup_with(true).await;
    let mut admin = t.s.admin().await;
    let key = "k0000000000000001";
    let c = t.tokens.as_ref().unwrap().contacts();
    let app = &t.s.app;
    let now = app.now();
    let h0 = now - now % HOUR_MS;
    // 5 logs arrived 30 hours ago and 2 an hour ago; nothing since
    for (ago, n) in [(30u64, 5u64), (1, 2)] {
        for i in 0..n {
            c.log_arrived_at(key, h0 - ago * HOUR_MS + 1_000 + i);
        }
    }
    upkeep(app).await;

    // the engine works through them and leaves 3 out: 2 failed their check, 1 could not be signed
    let mut m = engine::records::CarMeta { decoded: 4, holes: 3, ..Default::default() };
    m.holes_by.insert("failed_check".into(), 2);
    m.holes_by.insert("could_not_sign".into(), 1);
    engine::records::put_car_meta(t._engine.db(), 1, &m).unwrap();
    upkeep(app).await;

    // the kinds are dealt out with the errors, newest hour first, in their order (could_not_sign, failed_check): the 2
    // errors of the hour before are could_not_sign and one failed_check, the one of 30 hours ago the other failed_check
    assert_eq!(app.overview.sum("smo:c1", h0 - HOUR_MS, h0 - 1), (2, 0, 2));
    assert_eq!(app.overview.sum("smo:c1", h0 - 30 * HOUR_MS, h0 - 29 * HOUR_MS - 1), (5, 4, 1));
    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!(
        (smo["day"]["count"].clone(), smo["day"]["errors"].clone()),
        (json!(2), json!(2)),
        "the day has the 2 of the hour before: {smo}"
    );
    assert_eq!(
        smo["day"]["by_kind"],
        json!([
            { "kind": "could_not_sign", "count": 1, "link": "/cars/c1/health#unsigned-logs" },
            { "kind": "failed_check", "count": 1, "link": "/cars/c1/health" },
        ]),
        "the day's kinds are the day's errors, no more and no less: {smo}"
    );
    assert_eq!(smo["week"]["errors"], json!(3), "{smo}");
    assert_eq!(
        smo["week"]["by_kind"],
        json!([
            { "kind": "failed_check", "count": 2, "link": "/cars/c1/health" },
            { "kind": "could_not_sign", "count": 1, "link": "/cars/c1/health#unsigned-logs" },
        ]),
        "no unknown row: {smo}"
    );
}

/// Errors with no log of the week to blame (a log left out that never counted as an arrival, such as an import) are
/// tries of their own in the hour they were found, and logs that arrive in that hour later stack on top of them
/// instead of being taken in as those tries: 3 errors then 3 good logs in an hour are 6 tries, 3 of them ok.
#[tokio::test(flavor = "multi_thread")]
async fn a_can_bridge_s_errors_with_no_log_to_blame_keep_their_tries_when_logs_arrive_in_the_hour_later() {
    let t = setup_with(true).await;
    let mut admin = t.s.admin().await;
    let key = "k0000000000000001";
    let c = t.tokens.as_ref().unwrap().contacts();
    let app = &t.s.app;
    let now = app.now();
    let h0 = now - now % HOUR_MS;
    // the first look takes the car's numbers in (none yet)
    upkeep(app).await;

    // 3 logs are left out and none arrived in the week: 3 tries of their own, 3 errors, in this hour
    let mut m = engine::records::CarMeta { decoded: 0, holes: 3, ..Default::default() };
    m.holes_by.insert("failed_check".into(), 3);
    engine::records::put_car_meta(t._engine.db(), 1, &m).unwrap();
    upkeep(app).await;
    assert_eq!(app.overview.sum("smo:c1", h0, h0 + HOUR_MS - 1), (3, 0, 3));

    // 3 good logs arrive later in the same hour: they are 3 more tries, ok, not the 3 tries of the errors
    for i in 0..3 {
        c.log_arrived_at(key, h0 + 5_000 + i);
    }
    upkeep(app).await;
    assert_eq!(app.overview.sum("smo:c1", h0, h0 + HOUR_MS - 1), (6, 3, 3));
    // a look again counts nothing twice
    upkeep(app).await;
    assert_eq!(app.overview.sum("smo:c1", h0, h0 + HOUR_MS - 1), (6, 3, 3));

    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!(smo["hourly"][23], json!({ "hour_ms": h0, "count": 6, "errors": 3 }), "{smo}");
    assert_eq!(
        (smo["day"]["count"].clone(), smo["day"]["ok"].clone(), smo["day"]["errors"].clone()),
        (json!(6), json!(3), json!(3)),
        "{smo}"
    );
    assert_eq!(smo["day"]["success_pct"], json!(50.0), "{smo}");
    assert_eq!(smo["week"]["count"], json!(6), "{smo}");
}

/// Errors that are old logs worked on again (a key changed, a repair, a rehome: logs decoded before are left out now)
/// are no logs that arrived since, so they are not put on the hours of good uploads: they are tries of their own in the
/// hour they were found. Logs that arrive and are left out after that are put on the arrival hours as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_can_bridge_s_logs_worked_on_again_do_not_turn_the_good_uploads_of_earlier_hours_red() {
    let t = setup_with(true).await;
    let mut admin = t.s.admin().await;
    let key = "k0000000000000001";
    let c = t.tokens.as_ref().unwrap().contacts();
    let app = &t.s.app;
    let now = app.now();
    let h0 = now - now % HOUR_MS;
    // 6 logs arrived: 4 two hours ago and 2 an hour ago; the first look takes the car's numbers in (none yet)
    for (ago, n) in [(2u64, 4u64), (1, 2)] {
        for i in 0..n {
            c.log_arrived_at(key, h0 - ago * HOUR_MS + 1_000 + i);
        }
    }
    upkeep(app).await;
    // the engine works through them all, none left out
    let mut m = engine::records::CarMeta { decoded: 6, ..Default::default() };
    engine::records::put_car_meta(t._engine.db(), 1, &m).unwrap();
    upkeep(app).await;
    assert_eq!(app.overview.sum("smo:c1", h0 - 23 * HOUR_MS, h0 + HOUR_MS - 1), (6, 6, 0));

    // a key is changed and 4 of the logs decoded before are left out now: the logs worked on are the same 6, so no
    // log arrived that these could be; the hours of the good uploads stay, and the 4 are tries of this hour
    m.decoded = 2;
    m.holes = 4;
    m.holes_by.insert("failed_check".into(), 4);
    engine::records::put_car_meta(t._engine.db(), 1, &m).unwrap();
    upkeep(app).await;
    assert_eq!(app.overview.sum("smo:c1", h0 - 2 * HOUR_MS, h0 - HOUR_MS - 1), (4, 4, 0));
    assert_eq!(app.overview.sum("smo:c1", h0 - HOUR_MS, h0 - 1), (2, 2, 0));
    assert_eq!(app.overview.sum("smo:c1", h0, h0 + HOUR_MS - 1), (4, 0, 4));
    let smo = conn(&overview(&mut admin).await, "smo:c1");
    assert_eq!(
        (smo["day"]["count"].clone(), smo["day"]["ok"].clone(), smo["day"]["errors"].clone()),
        (json!(10), json!(6), json!(4)),
        "{smo}"
    );
    assert_eq!(smo["day"]["by_kind"], json!([{ "kind": "failed_check", "count": 4, "link": "/cars/c1/health" }]));

    // 2 more logs arrive this hour and 1 of them is left out: new logs are put on the arrival hours as before, here
    // this hour, whose 4 tries of its own and 2 arrivals are 6 tries
    for i in 0..2 {
        c.log_arrived_at(key, h0 + 5_000 + i);
    }
    m.decoded = 3;
    m.holes = 5;
    m.holes_by.insert("failed_check".into(), 5);
    engine::records::put_car_meta(t._engine.db(), 1, &m).unwrap();
    upkeep(app).await;
    assert_eq!(app.overview.sum("smo:c1", h0, h0 + HOUR_MS - 1), (6, 1, 5));
    assert_eq!(app.overview.sum("smo:c1", h0 - 23 * HOUR_MS, h0 + HOUR_MS - 1), (12, 7, 5));
}

/// A car marked sold has no CAN Bridge row (no state, count or problem on the Connections table), so a quiet bridge
/// of a sold car is no open problem; a car marked not sold has its row again.
#[tokio::test(flavor = "multi_thread")]
async fn a_sold_car_has_no_can_bridge_row() {
    let t = setup_with(true).await;
    let mut admin = t.s.admin().await;
    let now = t.s.app.now();
    let c = t.tokens.as_ref().unwrap().contacts();
    let tok = t.tokens.as_ref().unwrap().list().await.remove(0);
    // nothing for two days: a problem, open
    c.seen_at(&tok.id, Some("k0000000000000001"), ingest::Call::Upload, now - 47 * HOUR_MS);
    let o = overview(&mut admin).await;
    assert_eq!(conn(&o, "smo:c1")["status"], "problem");
    assert_eq!(
        (o["problems"][0]["connection"].clone(), o["problems"][0]["resolved"].clone()),
        (json!("smo:c1"), json!(false))
    );

    // marked sold: no row, no count of it, its problem is over
    let v = admin.get("/api/v1/cars/c1").await.json()["version"].clone();
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": v, "sold": true, "sold_date": "2026-03-14" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let o = overview(&mut admin).await;
    let ids: Vec<&str> = o["connections"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["teslamate_mqtt", "teslamate_db", "mqtt", "release_check"]);
    assert_eq!(o["totals"], json!({ "live": 0, "idle": 0, "paused": 0, "off": 4, "problem": 0 }), "{o}");
    assert_eq!(o["problems"], json!([]), "no problem of a car with no row is listed: {o}");

    // not sold any more: the row is back, and quiet for too long again
    let v = admin.get("/api/v1/cars/c1").await.json()["version"].clone();
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": v, "sold": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let o = overview(&mut admin).await;
    assert_eq!(conn(&o, "smo:c1")["status"], "problem", "{o}");
    assert_eq!(o["totals"]["problem"], 1);
}

/// `POST /integrations/overview/{connection}/clear`: a connection's counters start again from now. The hours, the
/// errors and their kinds are gone and stay gone through the server's upkeep (the logs that had arrived are not counted
/// again), the logs that arrive after it are counted, the problem log is as it was, the other rows are as they were, it
/// is written to the audit log with the car, and it is saved at once.
#[tokio::test(flavor = "multi_thread")]
async fn clearing_a_connection_starts_its_counters_again_from_now() {
    let t = setup_with(true).await;
    let mut admin = t.s.admin().await;
    let key = "k0000000000000001";
    let c = t.tokens.as_ref().unwrap().contacts();
    let app = &t.s.app;
    let now = app.now();
    let h0 = now - now % HOUR_MS;
    // 6 logs arrived 3 hours ago, 2 this hour; the first look takes the car's numbers in, then 2 are left out
    for (ago, n) in [(3u64, 6u64), (0, 2)] {
        for i in 0..n {
            c.log_arrived_at(key, h0 - ago * HOUR_MS + 1_000 + i);
        }
    }
    upkeep(app).await;
    let mut m = engine::records::CarMeta { decoded: 6, holes: 2, ..Default::default() };
    m.holes_by.insert("failed_check".into(), 2);
    engine::records::put_car_meta(t._engine.db(), 1, &m).unwrap();
    upkeep(app).await;
    let before = overview(&mut admin).await;
    let smo = conn(&before, "smo:c1");
    assert_eq!((smo["day"]["count"].clone(), smo["day"]["errors"].clone()), (json!(8), json!(2)), "{smo}");
    assert_eq!(smo["day"]["by_kind"][0]["count"], json!(2), "{smo}");

    // the body takes no field, a row that does not exist is 404, a watch account is refused
    let r = admin.post("/api/v1/integrations/overview/smo:c1/clear", json!({ "all": true })).await;
    assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")), "{}", r.text());
    let r = admin.post("/api/v1/integrations/overview/smo:c9/clear", json!({})).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_connection")), "{}", r.text());
    let mut watch = t.s.watch(&mut admin, &[1]).await;
    let r = watch.post("/api/v1/integrations/overview/smo:c1/clear", json!({})).await;
    assert_eq!(r.status, 403, "{}", r.text());
    assert_eq!(conn(&overview(&mut admin).await, "smo:c1")["day"]["count"], json!(8), "nothing was cleared yet");

    // cleared: the answer is the overview, with the row at nothing
    let r = admin.post("/api/v1/integrations/overview/smo:c1/clear", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let o = r.json();
    let smo = conn(&o, "smo:c1");
    for p in ["day", "week"] {
        assert_eq!(
            (smo[p]["count"].clone(), smo[p]["ok"].clone(), smo[p]["errors"].clone(), smo[p]["by_kind"].clone()),
            (json!(0), json!(0), json!(0), json!([])),
            "{p}: {smo}"
        );
    }
    assert_eq!(smo["today"]["count"], json!(0), "{smo}");
    assert!(smo["hourly"].as_array().unwrap().iter().all(|h| h["count"] == 0 && h["errors"] == 0), "{smo}");
    assert_eq!(o["problems"], before["problems"], "the problem log stays");
    for other in ["mqtt", "release_check"] {
        assert_eq!(conn(&o, other)["week"], conn(&before, other)["week"], "{other} is as it was");
    }

    // the upkeep brings none of it back; a log that arrives now is counted
    upkeep(app).await;
    upkeep(app).await;
    assert_eq!(app.overview.sum("smo:c1", 0, now + HOUR_MS), (0, 0, 0));
    c.log_arrived_at(key, now + 500);
    upkeep(app).await;
    assert_eq!(app.overview.sum("smo:c1", h0, now + HOUR_MS).0, 1, "the log that arrived after the clear");
    assert_eq!(app.overview.sum("smo:c1", 0, h0 - 1), (0, 0, 0), "the logs before it stay out");

    // saved at once: a new tracker over the same file has it (the clear came before the last upkeep's look)
    let again = Tracker::open(&app.dir, app.vault.clone());
    assert_eq!(again.sum("smo:c1", 0, h0 - 1), (0, 0, 0));
    assert_eq!(again.sum("smo:c1", h0 - 23 * HOUR_MS, h0 + HOUR_MS - 1).2, 0);

    // in the audit log, against the connection and the car, with no more than the label
    let log = admin.get("/api/v1/audit?limit=20&group=integrations").await.json();
    let row = log["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "connection-counters-cleared")
        .unwrap_or_else(|| panic!("{log}"))
        .clone();
    assert_eq!((row["target"].clone(), row["car"].clone()), (json!("connection:smo:c1"), json!("c1")), "{row}");
    assert!(row["summary"].as_str().unwrap().starts_with("Cleared the counters of CAN Bridge: Test car"), "{row}");

    // a connection of no car can be cleared too
    let r = admin.post("/api/v1/integrations/overview/mqtt/clear", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
}

/// An admin of some cars may clear their own CAN Bridge rows only: another car's, and the rows they are not told of,
/// answer as rows that do not exist (their ids are not told apart from a missing one's), the release check they do see
/// is 403.
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_of_some_cars_clears_only_their_own_can_bridges() {
    let t = setup_with(true).await;
    let mut admin = t.s.admin().await;
    // a second car, not theirs
    t._engine
        .db()
        .create_car(model::Car {
            id: 0,
            name: "Other car".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(false),
            efficiency_wh_km: None,
            created_ms: 1,
            inputs: model::Inputs::SMO,
        })
        .unwrap();
    let mut some = t.s.admin_of(&mut admin, &[1]).await;
    let ids = |o: &Value| -> Vec<String> {
        o["connections"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect()
    };
    let r = some.get("/api/v1/integrations/overview").await;
    assert_eq!(ids(&r.json()), ["smo:c1", "release_check"]);

    let r = some.post("/api/v1/integrations/overview/smo:c1/clear", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(ids(&r.json()), ["smo:c1", "release_check"], "the answer is what they may see");
    let missing = some.post("/api/v1/integrations/overview/nope/clear", json!({})).await;
    assert_eq!((missing.status, missing.code().as_deref()), (404, Some("no_such_connection")));
    for id in ["smo:c2", "mqtt", "teslamate_mqtt", "tesla:ta1"] {
        let r = some.post(&format!("/api/v1/integrations/overview/{id}/clear"), json!({})).await;
        assert_eq!((r.status, r.json()), (404, missing.json()), "{id}");
    }
    let r = some.post("/api/v1/integrations/overview/release_check/clear", json!({})).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{}", r.text());
    // their audit view has the entry of their car; the other car's rows were never touched
    let log = some.get("/api/v1/audit?limit=20&group=integrations").await.json();
    let targets: Vec<&str> =
        log["items"].as_array().unwrap().iter().map(|e| e["target"].as_str().unwrap_or("")).collect();
    assert_eq!(targets, ["connection:smo:c1"], "{log}");
}
