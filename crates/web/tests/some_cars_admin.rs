#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
#![recursion_limit = "256"]
//! An admin of some cars, outside the integrations: the accounts they are told of and may make or change (never an
//! account that sees a car they do not, nor every car: no way to see more than they do), and the server's storage
//! (every car's: for an admin who sees every car only). Made-up names and cars only.

use serde_json::{Value, json};
use web::testkit::{ADMIN_PASSWORD, TestServer, WATCH, WATCH_PASSWORD};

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
    assert_eq!(count("job"), 1, "{text}");
    assert_eq!(count("connections"), 1, "{text}");
    assert!(!text.contains("9137") && !text.contains("tesla:1"), "{text}");
    // the full rebuild's job keeps its own id, "", as the event gives it to everyone
    let job = text.lines().find(|l| l.starts_with("data: ") && l.contains("full_rebuild")).unwrap();
    let job: Value = serde_json::from_str(&job["data: ".len()..]).unwrap();
    assert_eq!((&job["id"], &job["status"]["state"]), (&json!(""), &json!("idle")), "{job}");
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

/// A full rebuild of three cars, the one under way hidden from an admin of the first: nothing of the hidden car's
/// live work (what holds it, its switch, the worker) and none of the run's counts, speeds or time left (they add up
/// the other cars'); once their own car is under way, its own progress alone. A run of none of their cars says
/// nothing of the worker either.
#[test]
fn a_full_rebuild_shows_an_admin_of_some_cars_their_own_cars_progress_alone() {
    use web::resources::full_rebuild::shown_for;
    let run = |car: &str| {
        json!({
            "state": "running", "id": "7", "scope": "car", "cars": ["c1", "c2", "c3"], "car": car,
            "cars_done": 1, "cars_total": 3, "reason": "owner", "phase": "switching",
            "logs": { "done": 900, "total": 1000, "failed": 3 }, "days": { "done": 40, "total": 60 },
            "bytes": { "done": 9_000, "total": 10_000, "copied": 500 }, "percent": 100,
            "rate_bytes_per_s": 10.0, "rate_logs_per_s": 1.0, "rate_days_per_s": null, "eta_ms": 5_000,
            "speed": { "logs_per_s": 1.0 }, "started_ms": 1, "finished_ms": null, "last_progress_ms": 2,
            "stalled": false, "errors": [], "error": null, "by": "owner",
            "version": { "server": "x", "stale_cars": [], "auto": true }, "causes": [], "hold": null,
            "cancelling": false, "history": [{ "kind": "full", "scope": "car", "cars": ["c1", "c2"], "causes": [], "state": "done", "started_ms": 1, "finished_ms": 2, "took_ms": 1, "logs": 900 }],
            "switch": { "step": "waiting_for_lock", "waiting_for": "the car's live work", "bytes_copied": 5,
                        "attempts": 1, "retry_at_ms": null },
            "waiting_for": "the car's live work", "worker_alive": true, "switch_unfinished": true,
            "car_progress": { "logs": { "done": 90, "total": 100, "failed": 1 }, "days": { "done": 4, "total": 6 },
                              "bytes": { "done": 900, "total": 1_000, "copied": 500 }, "percent": 100 },
        })
    };
    let sees_1 = |c: model::CarId| c == 1;
    // another car under way
    let v = shown_for(sees_1, run("c2"));
    for k in [
        "car",
        "waiting_for",
        "switch",
        "worker_alive",
        "percent",
        "rate_bytes_per_s",
        "rate_logs_per_s",
        "eta_ms",
        "speed",
        "car_progress",
    ] {
        assert_eq!(v[k], Value::Null, "{k}: {v}");
    }
    assert_eq!(v["switch_unfinished"], false);
    assert_eq!((&v["phase"], &v["last_progress_ms"], &v["stalled"]), (&Value::Null, &Value::Null, &json!(false)));
    let past = &v["history"][0];
    assert_eq!(
        (&past["cars"], &past["logs"], &past["took_ms"]),
        (&json!(["c1"]), &Value::Null, &Value::Null),
        "{past}"
    );
    assert_eq!(v["logs"], json!({ "done": 0, "total": 0, "failed": 0 }));
    assert_eq!(v["days"], json!({ "done": 0, "total": 0 }));
    assert_eq!(v["bytes"], json!({ "done": 0, "total": 0, "copied": 0 }));
    assert_eq!(v["cars"], json!(["c1"]));
    for hidden in ["c2", "c3", "live work", "900", "9000"] {
        assert!(!v.to_string().contains(hidden), "{hidden}: {v}");
    }
    // their own car under way: its own figures
    let v = shown_for(sees_1, run("c1"));
    assert_eq!(v["car"], "c1");
    assert_eq!(v["logs"], json!({ "done": 90, "total": 100, "failed": 1 }));
    assert_eq!(v["days"], json!({ "done": 4, "total": 6 }));
    assert_eq!(v["bytes"]["total"], 1_000);
    assert_eq!(v["car_progress"]["logs"]["done"], 90);
    assert_eq!(v["waiting_for"], "the car's live work");
    assert_eq!(v["worker_alive"], true);
    // a run of none of their cars
    let v = shown_for(|c| c == 9, run("c2"));
    assert_eq!(
        (v["state"].as_str(), &v["worker_alive"], &v["switch_unfinished"]),
        (Some("idle"), &Value::Null, &json!(false))
    );
    // an admin who sees the run's every car: as it is
    let all = shown_for(|c| c <= 3, run("c2"));
    assert_eq!((all["logs"]["done"].as_u64(), all["percent"].as_u64()), (Some(900), Some(100)));
}

/// Who started a full rebuild is an account an admin of some cars may not be told of: no `by`, whichever cars the
/// run has (theirs among them, or theirs alone).
#[test]
fn a_full_rebuild_names_no_starter_to_an_admin_of_some_cars() {
    use web::resources::full_rebuild::shown_for;
    let run = |cars: Value, car: &str| {
        json!({
            "state": "running", "id": "7", "scope": "car", "cars": cars, "car": car, "cars_done": 0, "cars_total": 2,
            "reason": "version", "phase": "decoding", "logs": { "done": 1, "total": 2, "failed": 0 },
            "days": { "done": 0, "total": 0 }, "bytes": { "done": 1, "total": 2, "copied": 0 }, "percent": 50,
            "errors": [], "error": null, "by": "owner", "history": [], "car_progress": null,
            "version": { "server": "x", "stale_cars": [], "auto": true },
        })
    };
    for (cars, car) in [(json!(["c1", "c2"]), "c1"), (json!(["c1"]), "c1"), (json!(["c2"]), "c2")] {
        let v = shown_for(|c| c == 1, run(cars.clone(), car));
        assert_eq!(v["by"], Value::Null, "{cars}: {v}");
        assert!(!v.to_string().contains("owner\""), "{v}");
    }
}

/// Nor do a full rebuild's causes name who asked (another admin's ask reads "Asked for by an admin"), in the run or
/// in its history; and of a run, or a past one, with a car they do not see, no cause at all (another car's ask).
#[test]
fn a_full_rebuilds_causes_name_no_one_and_no_other_cars_ask_to_an_admin_of_some_cars() {
    use web::resources::full_rebuild::shown_for;
    let owner = |who: &str| json!({ "code": "owner", "text": format!("Asked for by {who}"), "link": null });
    let neutral = json!({ "code": "owner", "text": "Asked for by an admin", "link": null });
    let gps = json!({ "code": "gps_layout", "text": "The car's GPS layout changed: its positions are read again",
                      "link": null });
    let update = json!({ "code": "server_update", "text": "Server updated: made up", "link": "https://example.com/x" });
    let run = |cars: Value| {
        json!({
            "state": "running", "id": "7", "scope": "car", "cars": cars, "car": "c1", "cars_done": 0, "cars_total": 2,
            "reason": "owner", "phase": "decoding", "logs": { "done": 1, "total": 2, "failed": 0 },
            "days": { "done": 0, "total": 0 }, "bytes": { "done": 1, "total": 2, "copied": 0 }, "percent": 50,
            "errors": [], "error": null, "by": "alice", "car_progress": null,
            "version": { "server": "x", "stale_cars": [], "auto": true },
            "causes": [owner("alice"), owner("bob"), gps.clone()],
            "history": [
                { "kind": "positions", "scope": "car", "cars": ["c1"], "causes": [owner("alice"), gps.clone()],
                  "state": "done", "started_ms": 1, "finished_ms": 2, "took_ms": 1, "logs": 3 },
                { "kind": "full", "scope": "car", "cars": ["c1", "c2"], "causes": [update.clone(), gps.clone(), owner("bob")],
                  "state": "done", "started_ms": 1, "finished_ms": 2, "took_ms": 1, "logs": 3 },
            ],
        })
    };
    let sees_1 = |c: model::CarId| c == 1;
    // a run of their car alone: its causes, the asks naming no one
    let v = shown_for(sees_1, run(json!(["c1"])));
    assert_eq!(v["causes"], json!([neutral.clone(), gps.clone()]), "{v}");
    assert_eq!(v["history"][0]["causes"], json!([neutral.clone(), gps.clone()]), "{v}");
    // a past run with another car: none
    assert_eq!(v["history"][1]["causes"], json!([]), "{v}");
    for name in ["alice", "bob", "Server updated"] {
        assert!(!v.to_string().contains(name), "{name}: {v}");
    }
    // a run with another car: none of its causes
    let v = shown_for(sees_1, run(json!(["c1", "c2"])));
    assert_eq!(v["causes"], json!([]), "{v}");
    assert!(!v.to_string().contains("alice") && !v.to_string().contains("bob"), "{v}");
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
