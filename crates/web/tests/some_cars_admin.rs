#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
#![recursion_limit = "256"]
//! An admin of some cars, outside the integrations: the accounts they are told of and may make or change (never an
//! account that sees a car they do not, nor every car: no way to see more than they do), and the server's storage
//! (every car's: for an admin who sees every car only). Made-up names and cars only.

use engine::Engine;
use model::CarId;
use serde_json::{Value, json};
use std::sync::Arc;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer, WATCH, WATCH_PASSWORD};

const PW: &str = "a long enough password here";

#[tokio::test]
async fn an_admin_of_some_cars_knows_and_changes_only_the_accounts_of_their_cars() {
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    // a watch account of the hidden car, one of their car; the limited admin sees car 1
    let _ = s.watch(&mut admin, &[2]).await;
    let r = admin
        .post(
            "/api/v1/accounts",
            json!({ "name": "mine-watch", "password": WATCH_PASSWORD, "role": "watch", "cars": ["c1"],
                    "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let mine_watch = r.json()["id"].as_str().unwrap().to_string();
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let all = admin.get("/api/v1/accounts").await.json();
    let id_of = |name: &str| {
        all["items"].as_array().unwrap().iter().find(|a| a["name"] == name).unwrap()["id"].as_str().unwrap().to_string()
    };
    let (owner, hidden, fleet) = (id_of(web::testkit::ADMIN), id_of(WATCH), id_of("fleet"));
    assert_eq!(all["total"], 4);

    // the list: the accounts of their cars alone (theirs too), no total of the others
    let r = some.get("/api/v1/accounts").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let names: Vec<String> =
        r.json()["items"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.contains(&"fleet".to_string()) && names.contains(&"mine-watch".to_string()), "{names:?}");
    assert!(!r.text().contains("\"c2\""), "{}", r.text());
    assert_eq!(r.json()["total"], Value::Null);
    // another account: as one that does not exist, for every route
    let missing = some.get("/api/v1/accounts/a99").await;
    assert_eq!((missing.status, missing.code().as_deref()), (404, Some("no_such_account")));
    for id in [&owner, &hidden] {
        let p = format!("/api/v1/accounts/{id}");
        assert_eq!(some.get(&p).await.json(), missing.json(), "{p}");
        let r = some.patch(&p, json!({ "version": 1, "name": "x", "confirm_password": PW })).await;
        assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_account")), "{p}");
        let r = some.delete(&p, json!({ "confirm_password": PW })).await;
        assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_account")), "{p}");
        let r = some.delete(&format!("{p}/two-step"), json!({ "confirm_password": PW })).await;
        assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_account")), "{p}");
    }
    assert_eq!(some.get(&format!("/api/v1/accounts/{mine_watch}")).await.status, 200);

    // no account that would see more than they do: not every car, not another car, not by a change of theirs
    for cars in [json!("all"), json!(["c1", "c2"]), json!(["c2"])] {
        let r = some
            .post(
                "/api/v1/accounts",
                json!({ "name": "more", "password": PW, "role": "admin", "cars": cars, "confirm_password": PW }),
            )
            .await;
        assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{cars}: {}", r.text());
    }
    let r = some
        .post("/api/v1/accounts", json!({ "name": "more", "password": PW, "role": "admin", "confirm_password": PW }))
        .await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "no list: every car");
    let me = some.get(&format!("/api/v1/accounts/{fleet}")).await.json();
    for cars in [json!("all"), json!(["c1", "c2"])] {
        for id in [&fleet, &mine_watch] {
            let v = some.get(&format!("/api/v1/accounts/{id}")).await.json()["version"].clone();
            let r = some
                .patch(&format!("/api/v1/accounts/{id}"), json!({ "version": v, "cars": cars, "confirm_password": PW }))
                .await;
            assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{id} {cars}: {}", r.text());
        }
    }
    assert_eq!(some.get(&format!("/api/v1/accounts/{fleet}")).await.json()["cars"], me["cars"]);
    // within their cars: as before
    let r = some
        .post(
            "/api/v1/accounts",
            json!({ "name": "helper", "password": PW, "role": "watch", "cars": ["c1"], "confirm_password": PW }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
}

/// A car an admin of some cars does not see, given to an account they make or change, answers as one that does not
/// exist: the same `422` (a different one would tell them which ids are cars).
#[tokio::test]
async fn an_admin_of_some_cars_is_answered_the_same_for_a_hidden_car_and_a_missing_one() {
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let answer = |r: web::testkit::Res| (r.status, r.json()["error"].clone());
    let make =
        |cars: Value| json!({ "name": "made", "password": PW, "role": "watch", "cars": cars, "confirm_password": PW });
    let hidden = answer(some.post("/api/v1/accounts", make(json!(["c2"]))).await);
    let missing = answer(some.post("/api/v1/accounts", make(json!(["c9"]))).await);
    assert_eq!(hidden.0, 422, "{hidden:?}");
    assert_eq!(hidden, missing);
    let r = some.post("/api/v1/accounts", make(json!(["c1"]))).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let made = r.json();
    let p = format!("/api/v1/accounts/{}", made["id"].as_str().unwrap());
    let change = |cars: Value| json!({ "version": made["version"], "cars": cars, "confirm_password": PW });
    let hidden = answer(some.patch(&p, change(json!(["c1", "c2"]))).await);
    let missing = answer(some.patch(&p, change(json!(["c1", "c9"]))).await);
    assert_eq!(hidden.0, 422, "{hidden:?}");
    assert_eq!(hidden, missing);
}

/// A name is one per server, also of an account an admin of some cars is not told of: a new account under it is
/// refused (`409 name_taken`), with the same words whoever has it, saying nothing of an account or whose it is.
#[tokio::test]
async fn a_name_in_use_tells_an_admin_of_some_cars_nothing_of_whose_it_is() {
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let _ = s.watch(&mut admin, &[2]).await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let mut answers = Vec::new();
    // an account they are not told of, the owner (every car), and their own
    for name in [WATCH, web::testkit::ADMIN, "fleet"] {
        let r = some
            .post(
                "/api/v1/accounts",
                json!({ "name": name, "password": PW, "role": "watch", "cars": ["c1"], "confirm_password": PW }),
            )
            .await;
        assert_eq!((r.status, r.code().as_deref()), (409, Some("name_taken")), "{name}: {}", r.text());
        let message = r.json()["error"]["message"].as_str().unwrap().to_string();
        assert!(!message.contains("account") && !message.contains(name), "{message}");
        answers.push(r.json());
    }
    assert!(answers.windows(2).all(|w| w[0] == w[1]), "{answers:?}");
}

/// The accounts list of an admin of some cars pages over the accounts they are told of alone: each page is full and
/// its cursor names the last account it gives, never one they are not told of ("family" sorts before theirs, "owner"
/// after), nor says that one is there.
#[tokio::test]
async fn the_accounts_pages_of_an_admin_of_some_cars_name_no_hidden_account() {
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let _ = s.watch(&mut admin, &[2]).await;
    let r = admin
        .post(
            "/api/v1/accounts",
            json!({ "name": "mine-watch", "password": WATCH_PASSWORD, "role": "watch", "cars": ["c1"],
                    "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let mut names = Vec::new();
    let mut path = "/api/v1/accounts?limit=1".to_string();
    for _ in 0..10 {
        let r = some.get(&path).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let page = r.json();
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{page}");
        names.push(items[0]["name"].as_str().unwrap().to_string());
        let Some(next) = page["next"].as_str() else { break };
        // the cursor is signed, not hidden: its first part is the name it pages on
        use base64::Engine as _;
        let key = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(next.split('.').next().unwrap()).unwrap();
        let key: String = serde_json::from_slice(&key).unwrap();
        assert!(["fleet", "mine-watch"].contains(&key.as_str()), "{key}");
        path = format!("/api/v1/accounts?limit=1&after={next}");
    }
    assert_eq!(names, ["fleet", "mine-watch"]);
}

/// The live `job` and `connections` events of an admin of some cars: a change of another car's alone sends them
/// nothing new (a frame for each would tell them when that car is busy), and a full rebuild of none of their cars
/// has no id in the event either.
#[tokio::test]
async fn another_cars_live_figures_send_an_admin_of_some_cars_no_frame() {
    use std::sync::Arc;
    use web::events::Event;
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let events = s.app.events.clone();
    let live = |name: &'static str, data: Value| Event::Live {
        name,
        car: None,
        admins_only: true,
        every_car: false,
        data: Arc::new(data),
    };
    let publish = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        for done in [10, 20, 30] {
            let status = json!({
                "state": "running", "id": "9137", "scope": "car", "cars": ["c2"], "car": "c2", "phase": "decoding",
                "logs": { "done": done, "total": 100, "failed": 0 }, "days": { "done": 0, "total": 0 },
                "bytes": { "done": done, "total": 100, "copied": 0 }, "percent": done, "errors": [], "by": "owner",
                "version": { "server": "x", "stale_cars": [], "auto": true }, "history": [],
            });
            events.publish(live("job", json!({ "kind": "full_rebuild", "id": "9137", "status": status })));
            let conns = json!({
                "read_ms": done, "connections": [{ "kind": "tesla", "id": "tesla:1", "status": "ok", "count": done }],
                "problems": [],
            });
            events.publish(live("connections", conns));
        }
    });
    let text = some.events_for(1500).await;
    publish.await.unwrap();
    let count = |name: &str| text.lines().filter(|l| *l == format!("event: {name}")).count();
    // (the full rebuild's job is their own status read again from the engine, which this server has not: another
    // car's run sends them nothing, not even the event)
    assert_eq!(count("job"), 0, "{text}");
    assert_eq!(count("connections"), 1, "{text}");
    assert!(!text.contains("9137") && !text.contains("tesla:1"), "{text}");
}

/// The voltages of every brick of another car's pack (the `bricks` of its Now): not read through the Now's route (a
/// hidden car answers as one that does not exist), and not sent in a live frame either.
#[tokio::test]
async fn another_cars_bricks_are_neither_read_nor_streamed_to_an_admin_of_some_cars() {
    use std::sync::Arc;
    use web::events::Event;
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let answer = |r: web::testkit::Res| (r.status, r.json()["error"].clone());
    let hidden = answer(some.get("/api/v1/cars/c2/now").await);
    let missing = answer(some.get("/api/v1/cars/c9/now").await);
    assert_eq!(hidden.0, 404, "{hidden:?}");
    assert_eq!(hidden, missing, "a hidden car is one that does not exist");
    // (nor its thermal readings through theirs)
    let hidden = answer(some.get("/api/v1/cars/c2/thermal").await);
    assert_eq!((hidden.0, &hidden), (404, &answer(some.get("/api/v1/cars/c9/thermal").await)));
    let events = s.app.events.clone();
    let publish = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        for (car, volts) in [(2u32, 3.9871), (1, 3.9123)] {
            let bricks = json!({ "at_ms": 5, "count": 2, "v": [volts, volts], "coolest_c": null, "warmest_c": null });
            let whole = Arc::new(json!({ "state": "parked", "bricks": bricks }));
            events.publish(Event::Now { car, whole: whole.clone(), delta: whole, seq: 0, base: None });
        }
    });
    let text = some.events_for(1500).await;
    publish.await.unwrap();
    assert!(text.contains("3.9123"), "their own car's bricks: {text}");
    assert!(!text.contains("3.9871") && !text.contains("\"c2\""), "another car's bricks: {text}");
}

/// The filtered live figures an admin of some cars was last sent are forgotten when their cars change: after a
/// while with every car (unfiltered frames), back to their car, the next one goes out although it reads as the one
/// sent before (the page shows the unfiltered one until then).
#[tokio::test]
async fn a_change_of_an_admin_of_some_cars_cars_sends_their_filtered_figures_again() {
    use std::sync::Arc;
    use web::events::Event;
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let all = admin.get("/api/v1/accounts").await.json();
    let fleet = all["items"].as_array().unwrap().iter().find(|a| a["name"] == "fleet").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let events = s.app.events.clone();
    let conns = |n: u64| Event::Live {
        name: "connections",
        car: None,
        admins_only: true,
        every_car: false,
        data: Arc::new(json!({
            "read_ms": n, "connections": [{ "kind": "tesla", "id": "tesla:1", "status": "ok" }], "problems": [],
        })),
    };
    let path = format!("/api/v1/accounts/{fleet}");
    let change = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        events.publish(conns(1));
        for cars in [json!("all"), json!(["c1"])] {
            let version = admin.get(&path).await.json()["version"].clone();
            let r = admin
                .patch(&path, json!({ "version": version, "cars": cars, "confirm_password": ADMIN_PASSWORD }))
                .await;
            assert_eq!(r.status, 200, "{}", r.text());
            // (seeing every car: the figures as they are)
            events.publish(conns(2));
        }
    };
    let (text, ()) = tokio::join!(some.events_for(4000), change);
    let frames: Vec<&str> = text.lines().filter(|l| *l == "event: connections").collect();
    // their own (no row), every car's, and their own again
    assert_eq!(frames.len(), 3, "{text}");
}

#[tokio::test]
async fn the_servers_storage_is_for_an_admin_who_sees_every_car() {
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    for p in ["/api/v1/system/storage", "/api/v1/system/storage/detail"] {
        let r = some.get(p).await;
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{p}: {}", r.text());
    }
    let r = some.post("/api/v1/system/storage/compact", json!({})).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{}", r.text());
    // (the admin of every car is let through: this server has no engine to read it from)
    let r = admin.get("/api/v1/system/storage/detail").await;
    assert_ne!(r.status, 403, "{}", r.text());
}

/// A full rebuild of three cars, the one under way hidden from an admin of the first, read as a run of their car
/// alone (`engine::full_view`): their car queued for its turn, nothing of the other cars (no id, count, speed, time,
/// starter or cause of theirs), and who asked named by no one; then their car's own progress alone.
#[test]
fn a_full_rebuild_with_other_cars_reads_to_an_admin_of_some_cars_as_a_run_of_theirs_alone() {
    use engine::full::{FullRecord, Phase, Reason};
    use engine::versions::Cause;
    use web::resources::full_rebuild::seen_json;
    let gps = Cause::new("gps_layout", "The car's GPS layout changed: its positions are read again");
    let mut r = FullRecord::begin(
        41,
        vec![(2, vec![Cause::owner(Some("alice")), gps.clone()]), (1, vec![Cause::owner(Some("alice"))])],
        false,
        Reason::Owner,
        Some("alice".into()),
        None,
        "v".into(),
        5_000,
    );
    r.take_in(
        vec![(3, vec![Cause::new("server_update", "Server updated: made up")])],
        false,
        Reason::Version,
        None,
        None,
        6_000,
    );
    r.phase_at(Phase::Decoding, 7_000);
    (r.logs_done, r.logs_total, r.bytes_done, r.bytes_total) = (900, 1_000, 9_000, 10_000);
    let sees_1 = |c: model::CarId| c == 1;
    let mine = engine::full_view::seen_by(&r, &sees_1).expect("their car is in it");
    let v = seen_json(Some(&mine), &[], 9_000, json!({}), Some(true));
    assert_eq!(
        (v["state"].as_str(), v["phase"].as_str(), v["car"].as_str()),
        (Some("running"), Some("queued"), Some("c1"))
    );
    assert_eq!(
        (v["cars"].clone(), v["cars_done"].as_u64(), v["cars_total"].as_u64()),
        (json!(["c1"]), Some(0), Some(1))
    );
    assert_eq!((v["started_ms"].as_u64(), v["reason"].as_str()), (Some(5_000), Some("owner")), "{v}");
    assert_eq!(v["causes"], json!([{ "code": "owner", "text": "Asked for by an admin", "link": null }]), "{v}");
    assert_eq!(v["logs"], json!({ "done": 0, "total": 0, "failed": 0 }), "{v}");
    assert_eq!((v["id"].as_str(), &v["by"], &v["speed"]), (Some("c1-5000"), &Value::Null, &Value::Null), "{v}");
    for hidden in ["c2", "c3", "alice", "GPS", "Server updated", "900", "41"] {
        assert!(!v.to_string().contains(hidden), "{hidden}: {v}");
    }
    // the run of none of their cars: none (their cars' last run is what they read)
    assert!(engine::full_view::seen_by(&r, &|c| c == 9).is_none());
    // their own car under way: its own figures alone, on top of none
    r.next_car_at(8_000);
    r.phase_at(Phase::Decoding, 9_000);
    (r.logs_done, r.logs_total) = (900 + 40, 900 + 100);
    let mine = engine::full_view::seen_by(&r, &sees_1).expect("their car is in it");
    let v = seen_json(Some(&mine), &[], 10_000, json!({}), Some(true));
    assert_eq!(
        (v["phase"].as_str(), v["logs"]["done"].as_u64(), v["logs"]["total"].as_u64()),
        (Some("decoding"), Some(40), Some(100))
    );
    assert_eq!(v["car_progress"]["logs"]["done"], 40, "{v}");
}

/// The audit log of an admin of some cars: no entry about an account they are not told of (made, changed, its
/// sign-ins), and no name or address of one in another entry; their own cars' accounts as before.
#[tokio::test]
async fn the_audit_log_names_no_account_an_admin_of_some_cars_is_not_told_of() {
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let _hidden = s.watch(&mut admin, &[2]).await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let all = admin.get("/api/v1/accounts").await.json();
    let id_of = |name: &str| {
        all["items"].as_array().unwrap().iter().find(|a| a["name"] == name).unwrap()["id"].as_str().unwrap().to_string()
    };
    let (owner, hidden, fleet) = (id_of(web::testkit::ADMIN), id_of(WATCH), id_of("fleet"));
    let full = admin.get("/api/v1/audit?limit=500").await.json();
    assert!(full.to_string().contains(&format!("account:{hidden}")), "{full}");
    let r = some.get("/api/v1/audit?limit=500").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let items = r.json()["items"].as_array().unwrap().clone();
    for i in &items {
        assert_ne!(i["target"], json!(format!("account:{hidden}")), "{i}");
        assert_ne!(i["target"], json!(format!("account:{owner}")), "{i}");
        assert!(i["account"].is_null() || i["account"] == "fleet", "{i}");
        if i["account"].is_null() {
            assert!(i["address"].is_null(), "{i}");
        }
    }
    assert!(!r.text().contains(WATCH) && !r.text().contains(&format!("\"{}\"", web::testkit::ADMIN)), "{}", r.text());
    // nor found by their name
    for who in [WATCH, web::testkit::ADMIN] {
        let r = some.get(&format!("/api/v1/audit?limit=500&who={who}")).await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!(r.json()["items"], json!([]), "{who}");
    }
    // their own account's entries are there
    assert!(items.iter().any(|i| i["target"] == json!(format!("account:{fleet}"))), "{items:?}");
}

/// The two-step rule is for every account, so an admin of some cars reads it and changes nothing of it, weaker or
/// stronger, and is told so before their password is looked at.
#[tokio::test]
async fn an_admin_of_some_cars_does_not_change_the_two_step_rule() {
    const RULE: &str = "/api/v1/two-step-policy";
    let s = TestServer::start(&[1, 2]).await;
    let mut admin = s.admin().await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let r = admin.put(RULE, json!({ "outside": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let rule = admin.get(RULE).await.json();
    assert_eq!(rule["outside"], true, "{rule}");
    for body in [
        json!({ "outside": false, "confirm_password": PW }),
        json!({ "everyone": true, "confirm_password": PW }),
        json!({ "everyone": true }),
    ] {
        let r = some.put(RULE, body.clone()).await;
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{body}: {}", r.text());
    }
    assert_eq!(admin.get(RULE).await.json(), rule);
    assert_eq!(some.get(RULE).await.json()["outside"], true);
}

fn made_up_car(e: &Engine, name: &str) -> CarId {
    let car = model::Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: None,
        profile_setting: None,
        time_zone: "UTC".into(),
        time_zone_typed: None,
        efficiency_wh_km: None,
        created_ms: 1_790_000_000_000,
        inputs: Default::default(),
    };
    e.db().create_car(car).unwrap().id
}

/// A charge of the car at this point: what makes a place there one of the car's.
fn charged_at(e: &Engine, car: CarId, lat: f64, lon: f64) {
    let start_ms = 1_790_000_000_000;
    let position = model::Position { t_ms: start_ms, lat, lon, ..model::Position::default() };
    let charge = model::Charge {
        id: start_ms,
        car,
        start_ms,
        end_ms: start_ms + 3_600_000,
        position: Some(position),
        place: None,
        address: None,
        kind: Some(model::ChargeKind::Ac),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(15.0),
        energy_used_kwh: None,
        energy_spans: None,
        start_soc: Some(40.0),
        end_soc: Some(60.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: None,
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source: model::Source::Live,
        inputs: model::Inputs::NONE,
        rules_version: 1,
    };
    e.db().upsert(car, &[charge]).unwrap();
}

async fn new_place(c: &mut Client, name: &str, lat: f64, lon: f64) -> String {
    let r = c
        .post("/api/v1/places", json!({ "name": name, "kind": "other", "lat": lat, "lon": lon, "radius_m": 200 }))
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    r.json()["id"].as_str().unwrap().to_string()
}

/// The places of an admin of some cars: those their cars have used and those they made themselves. Another is as one
/// that does not exist on every route (a stale version says no more), while an admin who sees every car sees and
/// changes every place. Points in the open sea.
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_of_some_cars_sees_and_changes_the_places_of_their_cars_and_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let engine = Engine::new(db, ingest::Store::new(data.join("can"), v), engine::Options::default());
    let (one, two) = (made_up_car(&engine, "Car 1"), made_up_car(&engine, "Car 2"));
    charged_at(&engine, one, 1.0, 1.0);
    charged_at(&engine, two, 2.0, 2.0);
    let e2 = engine.clone();
    let s = TestServer::start_with(move |b| {
        b.cars(Arc::new(web::FixedCars([one, two].into_iter().collect()))).service(Arc::new(e2))
    })
    .await;
    let mut admin = s.admin().await;
    let mut some = s.admin_of(&mut admin, &[one]).await;
    let mut watch = s.watch(&mut admin, &[one]).await;
    let shared = new_place(&mut admin, "Shared spot", 1.0, 1.0).await;
    let hidden = new_place(&mut admin, "Hidden spot", 2.0, 2.0).await;

    for c in [&mut some, &mut watch] {
        let r = c.get("/api/v1/places").await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert!(r.text().contains("Shared spot") && !r.text().contains("Hidden spot"), "{}", r.text());
        let r = c.get("/api/v1/places?format=csv").await;
        assert!(r.text().contains("Shared spot") && !r.text().contains("Hidden spot"), "{}", r.text());
        let r = c.get("/api/v1/places/at?lat=2.0&lon=2.0").await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert!(!r.text().contains("Hidden spot"), "{}", r.text());
    }
    let p = format!("/api/v1/places/{hidden}");
    for (what, r) in [
        ("read", some.get(&p).await),
        ("change", some.patch(&p, json!({ "version": 1, "name": "Theirs" })).await),
        ("change, stale", some.patch(&p, json!({ "version": 9, "name": "Theirs" })).await),
        ("delete", some.delete(&p, Value::Null).await),
        ("delete, stale", some.delete(&format!("{p}?version=9"), Value::Null).await),
        ("reprice", some.post(&format!("{p}/reprice"), json!({ "dry_run": true })).await),
    ] {
        assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_place")), "{what}: {}", r.text());
    }
    for body in [json!({ "place": hidden, "delete": true }), json!({ "id": hidden, "radius_m": 300 })] {
        let r = some.post("/api/v1/places/preview", body.clone()).await;
        assert_eq!(r.status, 422, "{body}: {}", r.text());
    }
    // nothing of it changed
    let r = admin.get(&p).await;
    assert_eq!((r.json()["name"].clone(), r.json()["version"].clone()), (json!("Hidden spot"), json!(1)));

    // a place of their car, though another admin made it
    let p = format!("/api/v1/places/{shared}");
    let r = some.patch(&p, json!({ "version": 1, "name": "Our spot" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // their own, though no car has been there yet; not another account's
    let own = new_place(&mut some, "New spot", 3.0, 3.0).await;
    let p = format!("/api/v1/places/{own}");
    assert!(some.get("/api/v1/places").await.text().contains("New spot"));
    assert_eq!(watch.get(&p).await.status, 404);
    let r = some.patch(&p, json!({ "version": 1, "radius_m": 250 })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // every place for an admin who sees every car
    let all = admin.get("/api/v1/places").await.text();
    for name in ["Our spot", "Hidden spot", "New spot"] {
        assert!(all.contains(name), "{name}: {all}");
    }
    let r = some.delete(&p, Value::Null).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(some.get(&p).await.status, 404);
    let r = admin.delete(&format!("/api/v1/places/{hidden}"), Value::Null).await;
    assert_eq!(r.status, 200, "{}", r.text());
}
