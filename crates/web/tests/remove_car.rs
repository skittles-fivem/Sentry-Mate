#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Removing a car (docs/security.md, "Removing a car"): who may ask for it, what the request has to say, what may not
//! be under way, that a refused one leaves nothing behind, and what the start leaves to the background. The deletion
//! itself is the program's start (crate sentry-mate). Made-up cars and values only.

use engine::Engine;
use engine::removal::{Note, Stage};
use model::{Car, CarId};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use web::testkit::{ADMIN_PASSWORD, Client, Res, TestServer};

const PASSWORD: &str = "a long enough password here";
const C1: &str = "/api/v1/cars/c1";
const REMOVALS: &str = "/api/v1/system/car-removals";
const PREVIEW: &str = "/api/v1/cars/c1/removal-preview";

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

struct Kit {
    s: TestServer,
    engine: Engine,
    _dir: tempfile::TempDir,
}

fn made_up_car(name: &str, key: &str) -> Car {
    Car {
        id: 0,
        name: name.into(),
        vehicle_keys: vec![key.into()],
        preferred_key: None,
        vin: None,
        profile_setting: None,
        time_zone: "Europe/Amsterdam".into(),
        time_zone_typed: Some(true),
        efficiency_wh_km: None,
        created_ms: 1_790_000_000_000,
        inputs: Default::default(),
    }
}

/// A server with the cars c1 (Blue) and c2 (Red), and a move side on a made-up data folder.
async fn kit() -> Kit {
    kit_with(None).await
}

/// The same, with the imports' side when one is given.
async fn kit_with(imports: Option<Arc<web::resources::imports::Imports>>) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    assert_eq!(db.create_car(made_up_car("Blue", "key-blue")).unwrap().id, 1);
    assert_eq!(db.create_car(made_up_car("Red", "key-red")).unwrap().id, 2);
    let engine = Engine::new(db.clone(), ingest::Store::new(data.join("can"), v), engine::Options::default());
    let (moving, moving_keys) = (dir.path().join("moving"), dir.path().join("moving-keys"));
    std::fs::create_dir_all(&moving).unwrap();
    vault::Vault::create(&moving, &moving_keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let site = Arc::new(web::moving::MoveSite::new(moving, moving_keys, env!("CARGO_PKG_VERSION")));
    let e2 = Arc::new(engine.clone());
    let s = TestServer::start_with(move |b| {
        let b = b.cars(Arc::new(EngineCars(db))).service(e2).service(site);
        match imports {
            Some(i) => b.service(i),
            None => b,
        }
    })
    .await;
    Kit { s, engine, _dir: dir }
}

impl Kit {
    fn data(&self) -> PathBuf {
        self.s.dir.path().join("data")
    }

    fn notes(&self) -> Vec<Note> {
        engine::removal::pending(&self.data(), &self.s.app.vault).unwrap()
    }

    fn audited(&self, action: &str) -> Vec<String> {
        let page = self.s.app.accounts.audit().list(500, None).unwrap();
        page.entries.into_iter().filter(|r| r.action == action).map(|r| r.details).collect()
    }

    /// Nothing was asked for: no note, no line that says so, and the car is as it was.
    fn untouched(&self, what: &str) {
        assert!(self.notes().is_empty(), "{what}");
        assert!(self.audited("car-remove-started").is_empty(), "{what}");
        assert!(self.engine.db().car(1).unwrap().is_some(), "{what}");
    }
}

async fn ok(c: &mut Client, path: &str) -> Value {
    let r = c.get(path).await;
    assert_eq!(r.status, 200, "{path}: {}", r.text());
    r.json()
}

/// What a request to remove c1 says when it is right.
async fn asked(c: &mut Client) -> Value {
    let version = ok(c, C1).await["version"].clone();
    assert!(version.is_u64(), "{version}");
    json!({ "version": version, "name": "Blue", "confirm_password": ADMIN_PASSWORD })
}

fn with(mut body: Value, key: &str, value: Value) -> Value {
    body[key] = value;
    body
}

fn is(r: &Res, status: u16, code: &str) {
    assert_eq!((r.status, r.code().as_deref()), (status, Some(code)), "{}", r.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_an_admin_who_sees_every_car_may_remove_one() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let body = asked(&mut admin).await;
    let mut out = k.s.client();
    assert_eq!(out.delete(C1, body.clone()).await.status, 401);
    let mut watch = k.s.watch(&mut admin, &[1]).await;
    // (an admin of this very car: the others' lists change with it)
    let mut some = k.s.admin_of(&mut admin, &[1]).await;
    for (c, password) in [(&mut watch, web::testkit::WATCH_PASSWORD), (&mut some, PASSWORD)] {
        assert_eq!(c.delete(C1, with(body.clone(), "confirm_password", json!(password))).await.status, 403);
        assert_eq!(c.get(PREVIEW).await.status, 403);
        assert_eq!(c.get(REMOVALS).await.status, 403);
    }
    k.untouched("refused");
    is(&admin.delete("/api/v1/cars/c99", body.clone()).await, 404, "no_such_car");
    is(&admin.get("/api/v1/cars/c99/removal-preview").await, 404, "no_such_car");
    k.untouched("another car's address");
    assert_eq!(ok(&mut admin, REMOVALS).await, json!({ "items": [] }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_that_is_not_right_in_every_part_changes_nothing() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let body = asked(&mut admin).await;
    let version = body["version"].as_u64().unwrap();
    for (key, value) in [("version", Value::Null), ("name", Value::Null), ("extra", json!(1))] {
        is(&admin.delete(C1, with(body.clone(), key, value)).await, 400, "bad_input");
    }
    // the other car's name, the car's in other letters, and none
    for name in ["Red", "blue", "Blu", ""] {
        let r = admin.delete(C1, with(body.clone(), "name", json!(name))).await;
        is(&r, 422, "invalid");
        assert!(r.json()["error"]["fields"]["name"].is_string(), "{}", r.text());
    }
    let r = admin.delete(C1, with(body.clone(), "version", json!(version + 1))).await;
    is(&r, 409, "stale_version");
    is(&admin.delete(C1, with(body.clone(), "confirm_password", json!("not it at all"))).await, 403, "wrong_password");
    k.untouched("not right");
    // renamed since: the version and the name of before are another car's as far as the server can tell
    let r = admin.patch(C1, json!({ "version": version, "name": "Green" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    is(&admin.delete(C1, body).await, 409, "stale_version");
    k.untouched("renamed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_two_step_sign_in_on_it_takes_a_code_too() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let secret = admin.post("/api/v1/me/two-step", json!({})).await.json()["secret"].as_str().unwrap().to_string();
    let secret = accounts::totp::base32_decode(&secret).unwrap();
    let now = || accounts::totp::code_for_step(&secret, accounts::totp::step_at(k.s.clock_ms.load(Ordering::Relaxed)));
    let r = admin.post("/api/v1/me/two-step/confirm", json!({ "password": ADMIN_PASSWORD, "code": now() })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    k.s.advance(60_000);
    let body = asked(&mut admin).await;
    is(&admin.delete(C1, body.clone()).await, 401, "wrong_code");
    k.untouched("no code");
    // a wrong name uses no code up
    let coded = with(body, "code", json!(now()));
    is(&admin.delete(C1, with(coded.clone(), "name", json!("Red"))).await, 422, "invalid");
    let r = admin.delete(C1, coded).await;
    assert_eq!(r.status, 202, "{}", r.text());
    assert_eq!(k.notes().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn it_is_noted_audited_and_told_and_nothing_is_deleted_yet() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let p = ok(&mut admin, PREVIEW).await;
    assert_eq!(
        p,
        json!({ "shared_imports": [], "unclaimed_keys": [], "other_lots": 0, "connected": ["can"], "blockers": [] })
    );
    let body = asked(&mut admin).await;
    let r = admin.delete(C1, body.clone()).await;
    assert_eq!((r.status, r.json()), (202, json!({ "accepted": true, "restarting": true, "car": "c1" })));
    let notes = k.notes();
    assert_eq!(notes.len(), 1);
    let n = &notes[0];
    assert!(n.car == 1 && n.name == "Blue" && n.keys == ["key-blue"] && !n.mqtt_owed && n.error.is_none());
    assert!(matches!(n.stage, Stage::Asked));
    let items = ok(&mut admin, REMOVALS).await["items"].clone();
    let one = &items[0];
    assert_eq!((&one["car"], &one["name"], &one["state"]), (&json!("c1"), &json!("Blue"), &json!("asked")));
    let lines = k.audited("car-remove-started");
    assert!(lines.len() == 1 && lines[0].starts_with("[car:c1] ") && lines[0].contains("Blue"), "{lines:?}");
    assert!(k.engine.db().car(1).unwrap().is_some(), "the start removes it, not the request");

    // asked once more, as by a page that lost the answer: the same answer, and nothing twice
    assert_eq!(admin.delete(C1, body.clone()).await.status, 202);
    assert_eq!((k.notes().len(), k.audited("car-remove-started").len()), (1, 1));

    // no export and no move takes a half removed car along
    let mine = json!({ "password": ADMIN_PASSWORD });
    is(&admin.post("/api/v1/system/exports", mine.clone()).await, 409, "car_removing");
    is(&admin.post("/api/v1/system/move", mine).await, 409, "car_removing");

    // a start that could not remove it says why, and it may be asked for again
    let mut failed = k.notes().remove(0);
    failed.error = Some("a made-up reason".into());
    engine::removal::write(&k.data(), &k.s.app.vault, &failed).unwrap();
    let one = ok(&mut admin, REMOVALS).await["items"][0].clone();
    assert_eq!((&one["state"], &one["error"]), (&json!("waiting"), &json!("a made-up reason")));
    let waits = |v: &Value| v["items"].as_array().unwrap().iter().any(|n| n["code"] == "car_removal_waiting");
    assert!(waits(&ok(&mut admin, "/api/v1/notices").await));
    let mut some = k.s.admin_of(&mut admin, &[1]).await;
    assert!(!waits(&ok(&mut some, "/api/v1/notices").await), "not for an admin of some cars");
    assert_eq!(admin.delete(C1, body).await.status, 202);
    let again = k.notes().remove(0);
    assert!(again.error.is_none() && again.keys == ["key-blue"]);
    assert_eq!(k.audited("car-remove-started").len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn it_waits_for_a_move_that_may_begin() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let r = admin.post("/api/v1/system/move", json!({ "password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(ok(&mut admin, PREVIEW).await["blockers"], json!(["move_under_way"]));
    let body = asked(&mut admin).await;
    is(&admin.delete(C1, body.clone()).await, 409, "move_under_way");
    k.untouched("a move code waits");
    let r = admin.delete("/api/v1/system/move", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.delete(C1, body).await.status, 202);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn it_waits_for_an_import_and_for_a_full_rebuild() {
    use engine::full::{Hold, HoldKind, Reason};
    let imports = Arc::new(web::resources::imports::Imports::new());
    let k = kit_with(Some(imports.clone())).await;
    let mut admin = k.s.admin().await;
    // (the look over old imports that the set-up starts holds imports off for a moment)
    for _ in 0..600 {
        if ok(&mut admin, PREVIEW).await["blockers"] == json!([]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let body = asked(&mut admin).await;
    imports.running_for_tests("made-up", true);
    assert_eq!(ok(&mut admin, PREVIEW).await["blockers"], json!(["import_running"]));
    is(&admin.delete(C1, body.clone()).await, 409, "import_running");
    k.untouched("an import runs");
    imports.running_for_tests("made-up", false);
    // one that is only planned, and of the other car: it makes the whole fleet's history anew beside the one in use
    k.engine.start().unwrap();
    let hold = Some(Hold { kind: HoldKind::Paused, until_ms: None });
    k.engine.full_rebuild_for(vec![(2, Vec::new())], false, Reason::Owner, None, hold).unwrap();
    assert_eq!(ok(&mut admin, PREVIEW).await["blockers"], json!(["full_rebuild_running"]));
    is(&admin.delete(C1, body.clone()).await, 409, "full_rebuild_running");
    k.untouched("a full rebuild is planned");
    assert!(k.engine.cancel_full_rebuild().unwrap());
    let r = admin.delete(C1, body).await;
    assert_eq!(r.status, 202, "{}", r.text());
}

/// The note can't be written: the car stays, no start would remove it, and it can be asked for again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_disk_changes_nothing() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let body = asked(&mut admin).await;
    let full = vault::disk::watch(&k.data().join("removals"));
    full.stop_at(|_| Some(std::io::Error::from(std::io::ErrorKind::StorageFull)));
    is(&admin.delete(C1, body.clone()).await, 507, "no_space");
    full.end();
    assert!(k.notes().is_empty() && k.engine.db().car(1).unwrap().is_some());
    // the note is written, and only the last sync of its folder fails: it is taken back
    std::fs::create_dir_all(k.data().join("removals")).unwrap();
    let late = vault::disk::watch(&k.data().join("removals"));
    late.stop_at(|op| {
        let last = matches!(op, vault::disk::Op::SyncDir(_));
        last.then(|| std::io::Error::from(std::io::ErrorKind::StorageFull))
    });
    is(&admin.delete(C1, body.clone()).await, 507, "no_space");
    late.end();
    assert!(k.notes().is_empty() && k.engine.db().car(1).unwrap().is_some());
    assert_eq!(ok(&mut admin, REMOVALS).await, json!({ "items": [] }));
    let r = admin.delete(C1, body).await;
    assert_eq!((r.status, k.notes().len()), (202, 1), "{}", r.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_requests_at_once_are_one_removal() {
    let k = kit().await;
    let mut a = k.s.admin().await;
    let mut b = k.s.sign_in_admin().await;
    let body = asked(&mut a).await;
    let (x, y) = tokio::join!(a.delete(C1, body.clone()), b.delete(C1, body.clone()));
    assert_eq!((x.status, y.status), (202, 202), "{} {}", x.text(), y.text());
    assert_eq!((k.notes().len(), k.audited("car-remove-started").len()), (1, 1));
}

/// A DELETE whose headers are with the server and that waits for its body.
async fn held(s: &TestServer, c: &Client, len: usize) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let tcp = tokio::net::TcpStream::connect(s.addr).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(s.tls.clone()).connect(name, tcp).await.unwrap();
    let cookies: Vec<String> = c.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let head = format!(
        "DELETE {C1} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nX-Sentry-Mate: 1\r\nCookie: {}\r\n\
         Content-Type: application/json\r\nContent-Length: {len}\r\nExpect: 100-continue\r\n\r\n",
        cookies.join("; ")
    );
    tls.write_all(head.as_bytes()).await.unwrap();
    // (asked for once the handler reads the body: what comes before that is done)
    let mut go = [0u8; 25];
    tokio::time::timeout(Duration::from_secs(10), tls.read_exact(&mut go)).await.unwrap().unwrap();
    assert_eq!(&go, b"HTTP/1.1 100 Continue\r\n\r\n");
    tls
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn it_goes_by_the_rights_of_now() {
    let k = kit().await;
    let mut owner = k.s.admin().await;
    let new = json!({ "name": "second", "password": PASSWORD, "role": "admin", "cars": "all",
                      "confirm_password": ADMIN_PASSWORD });
    let r = owner.post("/api/v1/accounts", new).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let at = format!("/api/v1/accounts/{}", r.json()["id"].as_str().unwrap());
    let mut second = k.s.client();
    let r = second.post("/api/v1/session", json!({ "name": "second", "password": PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let body = with(asked(&mut owner).await, "confirm_password", json!(PASSWORD));
    let bytes = serde_json::to_vec(&body).unwrap();
    // they come to see one car only, then are no admin any more, while the request is on its way
    let steps = [
        (json!({ "cars": ["c1"] }), Some(409)),
        (json!({ "cars": "all" }), None),
        (json!({ "role": "watch" }), Some(403)),
    ];
    for (mut what, refused) in steps {
        let waiting = if refused.is_some() { Some(held(&k.s, &second, bytes.len()).await) } else { None };
        what["version"] = ok(&mut owner, &at).await["version"].clone();
        what["confirm_password"] = json!(ADMIN_PASSWORD);
        let r = owner.patch(&at, what).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let (Some(mut tls), Some(status)) = (waiting, refused) else { continue };
        tls.write_all(&bytes).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(20), tls.read_to_end(&mut out)).await.unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        assert!(text.starts_with(&format!("HTTP/1.1 {status} ")), "{text}");
        k.untouched("rights lost on the way");
    }
}

/// What the start left to the background: the files it moved away, what the store still has, and the last line. The
/// car c1 and what begins like the removed one's id stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_background_part_ends_the_removal_and_takes_nothing_of_another_car() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    // c3 is gone from the fleet already; c30 is another car's id
    let moved = k.data().join(".removed").join("c3").join("can");
    std::fs::create_dir_all(&moved).unwrap();
    std::fs::write(moved.join("made-up"), b"made up").unwrap();
    let kv = k.engine.db().kv();
    for key in ["car/3/made-up", "car/30/made-up", "car/1/made-up"] {
        kv.put("made-up", key, b"1").unwrap();
    }
    let n = Note {
        car: 3,
        name: "Grey".into(),
        keys: Vec::new(),
        token_ids: Vec::new(),
        asked_ms: 1,
        by: "made-up".into(),
        stage: Stage::Finishing,
        error: None,
        mqtt_owed: false,
    };
    engine::removal::write(&k.data(), &k.s.app.vault, &n).unwrap();
    assert_eq!(ok(&mut admin, REMOVALS).await["items"][0]["state"], "finishing");
    tokio::time::timeout(Duration::from_secs(60), web::removal::spawn_finish(k.s.app.clone())).await.unwrap().unwrap();
    assert!(k.notes().is_empty());
    assert_eq!(ok(&mut admin, REMOVALS).await, json!({ "items": [] }));
    assert!(!k.data().join(".removed").exists());
    let get = |key: &str| k.engine.db().kv().get("made-up", key).unwrap();
    assert!(get("car/3/made-up").is_none());
    assert!(get("car/30/made-up").is_some() && get("car/1/made-up").is_some());
    assert!(k.engine.db().car(1).unwrap().is_some() && k.engine.db().car(2).unwrap().is_some());
    let lines = k.audited("car-removed");
    assert!(lines.len() == 1 && lines[0].starts_with("[car:c3] ") && lines[0].contains("Grey"), "{lines:?}");
}

/// A note of a car that is still here (it cannot be) ends nothing and deletes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_background_part_leaves_a_car_that_is_here() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let body = asked(&mut admin).await;
    assert_eq!(admin.delete(C1, body).await.status, 202);
    let mut n = k.notes().remove(0);
    n.stage = Stage::Finishing;
    engine::removal::write(&k.data(), &k.s.app.vault, &n).unwrap();
    k.engine.db().kv().put("made-up", "car/1/made-up", b"1").unwrap();
    let task = web::removal::spawn_finish(k.s.app.clone());
    for _ in 0..600 {
        if k.notes()[0].error.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    task.abort();
    assert!(k.notes()[0].error.as_deref().unwrap().contains("still in the list of cars"));
    assert!(k.engine.db().kv().get("made-up", "car/1/made-up").unwrap().is_some());
    assert!(k.audited("car-removed").is_empty());
}

/// Rows that came off a removed car name no car any more. An admin of some cars is told of them no more than before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_off_a_removed_car_are_told_to_who_sees_every_car_only() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let kv = k.engine.db().kv();
    for off_removed in [true, false] {
        let how = engine::rehome::HoldAs { why: "odometer".into(), ..Default::default() };
        let id = engine::rehome::open_lot(k.engine.db(), model::Source::Teslamate, &how, false).unwrap();
        let at = format!("held/{id}/meta");
        let mut lot: Value = serde_json::from_slice(&kv.get("engine", &at).unwrap().unwrap()).unwrap();
        lot["off_removed"] = json!(off_removed);
        kv.put("engine", &at, &serde_json::to_vec(&lot).unwrap()).unwrap();
    }
    let lots = |v: Value| v["items"].as_array().unwrap().iter().map(|h| h["hold"].clone()).collect::<Vec<_>>();
    assert_eq!(lots(ok(&mut admin, "/api/v1/import-holds").await), [json!("h1"), json!("h2")]);
    let mut some = k.s.admin_of(&mut admin, &[1]).await;
    assert_eq!(lots(ok(&mut some, "/api/v1/import-holds").await), [json!("h2")]);
}

/// A removal that stopped once the car had left the list of cars: its page is gone, so the notice does not send there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_that_stopped_after_the_car_went_is_not_asked_for_again() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let stopped = |car: CarId| Note { car, name: "Grey".into(), error: Some("made up".into()), ..Note::default() };
    for (car, fix, words) in [(1, "/settings/cars/c1", "Remove it again"), (3, "/settings/cars", "next starts")] {
        engine::removal::write(&k.data(), &k.s.app.vault, &stopped(car)).unwrap();
        let all = ok(&mut admin, "/api/v1/notices").await["items"].clone();
        let slug = format!("c{car}");
        let mut its = all.as_array().unwrap().iter().filter(|n| n["detail"]["car"] == slug.as_str());
        let n = its.find(|n| n["code"] == "car_removal_waiting").unwrap();
        assert_eq!(n["fix_link"], fix);
        assert!(n["message"].as_str().unwrap().contains(words), "{n}");
    }
}
