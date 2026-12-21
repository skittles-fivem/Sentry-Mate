#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! An admin of some cars and what takes or tells the whole server's history: the export files, the move to another
//! server and the recovery key are only for an admin who sees every car; an import that names a car they do not see is
//! none to them, and their own names no such car. And an import's changes at once (matches, starts, a discard): each
//! whole, one after the other. The made-up TeslaMate backup of the import crate (two cars with fake VINs).

use engine::Engine;
use model::{Car, CarId, VinInfo};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer};

const BACKUP: &[u8] = include_bytes!("../../import/tests/fixtures/teslamate-4.4.0.sql");
/// The password of [`TestServer::admin_of`]'s account.
const PW: &str = "a long enough password here";

struct Kit {
    s: TestServer,
    engine: Engine,
    /// The car here that is the backup's first.
    car: CarId,
    _dir: tempfile::TempDir,
}

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

/// A made-up car here with that VIN prefix.
fn new_car(db: &db::Db, name: &str, vin_prefix: &str) -> CarId {
    db.create_car(Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: Some(VinInfo { vin_prefix: vin_prefix.into(), model: None, year: None, plant: None, via: 0x405 }),
        profile_setting: None,
        time_zone: "Europe/Amsterdam".into(),
        time_zone_typed: Some(true),
        efficiency_wh_km: None,
        created_ms: 1_790_000_000_000,
        inputs: Default::default(),
    })
    .unwrap()
    .id
}

/// A server with the backup's first car here and its imports.
async fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = new_car(&db, "Here", "5YJ3E1EA0KF");
    let engine = Engine::new(db.clone(), ingest::Store::new(data.join("can"), v), engine::Options::default());
    engine.start().unwrap();
    let (e2, imports) = (engine.clone(), Arc::new(web::resources::imports::Imports::new()));
    let s =
        TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(db))).service(Arc::new(e2)).service(imports)).await;
    Kit { s, engine, car, _dir: dir }
}

/// Uploads the backup as one import and waits for its check.
async fn ready(c: &mut Client) -> String {
    let r = c.post("/api/v1/imports", json!({ "name": "made-up.sql", "bytes_total": BACKUP.len() })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    let mut off = 0;
    while off < BACKUP.len() {
        let part = &BACKUP[off..(off + 900_000).min(BACKUP.len())];
        let r = send_chunk(c, &id, off, part).await;
        assert_eq!(r.status, 200, "{}", r.text());
        off += part.len();
    }
    wait_for(c, &id, "ready").await;
    id
}

async fn send_chunk(c: &mut Client, id: &str, off: usize, part: &[u8]) -> web::testkit::Res {
    let (o, l, sha) = (off.to_string(), BACKUP.len().to_string(), hex::encode(Sha256::digest(part)));
    let headers = [("Upload-Offset", o.as_str()), ("Upload-Length", l.as_str()), ("Upload-SHA256", sha.as_str())];
    c.request("PATCH", &format!("/api/v1/imports/{id}"), Some(part), &headers).await
}

async fn wait_for(c: &mut Client, id: &str, status: &str) -> Value {
    for _ in 0..1200 {
        let r = c.get(&format!("/api/v1/imports/{id}")).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let j = r.json();
        if j["status"] == status {
            return j;
        }
        assert_ne!(j["status"], "failed", "{j}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{id} never got {status}");
}

/// The backup's two cars, by their names in it: `(Test Three, Test Why)`, the rows of `GET /imports/{import}/cars`.
async fn two_cars(c: &mut Client, id: &str) -> (Value, Value) {
    let r = c.get(&format!("/api/v1/imports/{id}/cars")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let items = r.json()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 2, "{items:?}");
    let by = |name: &str| items.iter().find(|x| x["name"] == name).unwrap().clone();
    (by("Test Three"), by("Test Why"))
}

/// The export files, the move code and the recovery key open every car's history: an admin of some cars is refused
/// each of them before their password is looked at, an export the owner made (its download in any form too) included,
/// and so is an admin whose cars are limited while it is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exports_moves_and_the_recovery_key_are_for_an_admin_who_sees_every_car() {
    // two cars, and a move side on a made-up data folder of its own
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(data.join("db")).unwrap();
    std::fs::create_dir_all(&keys).unwrap();
    vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let site = Arc::new(web::moving::MoveSite::new(data.clone(), keys, env!("CARGO_PKG_VERSION")));
    let cars = Arc::new(web::FixedCars([1, 2].into_iter().collect()));
    let s = TestServer::start_with(move |b| b.cars(cars).service(site)).await;
    s.app.vault.write_file(&data.join("db").join("made-up"), "db/made-up", b"a made-up row").unwrap();
    let mut admin = s.admin().await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let r = admin
        .post(
            "/api/v1/accounts",
            json!({ "name": "second", "password": PW, "role": "admin", "cars": "all",
                    "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let second_at = format!("/api/v1/accounts/{}", r.json()["id"].as_str().unwrap());
    let mut second = s.client();
    assert_eq!(second.post("/api/v1/session", json!({ "name": "second", "password": PW })).await.status, 200);

    let r = admin.post("/api/v1/system/exports", json!({ "password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let ex = format!("/api/v1/system/exports/{}", r.json()["id"].as_str().unwrap());
    let mut one = Value::Null;
    for _ in 0..1200 {
        one = admin.get(&ex).await.json();
        if one["state"] != "preparing" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(one["state"], "ready", "{one}");
    let file = format!("{ex}/file");

    let (pw, undo) = (json!({ "password": PW }), json!({ "password": PW, "confirm": true }));
    let plain = json!({ "password": PW, "kind": "plain_no_secrets" });
    let refused: [(&str, &str, Value); 13] = [
        ("GET", "/api/v1/system/move", Value::Null),
        ("POST", "/api/v1/system/move", pw.clone()),
        ("POST", "/api/v1/system/move", json!({ "password": "not it at all" })),
        ("DELETE", "/api/v1/system/move", json!({})),
        ("POST", "/api/v1/system/move/undo", undo),
        ("GET", "/api/v1/system/exports", Value::Null),
        ("POST", "/api/v1/system/exports", plain),
        ("GET", &ex, Value::Null),
        ("GET", &file, Value::Null),
        ("POST", "/api/v1/system/recovery-key/show", pw.clone()),
        ("POST", "/api/v1/system/recovery-key/new", pw),
        ("POST", "/api/v1/system/recovery-key/saved", json!({})),
        ("DELETE", &ex, json!({})),
    ];
    for (method, path, body) in refused {
        let r = match method {
            "GET" => some.get(path).await,
            "POST" => some.post(path, body).await,
            _ => some.delete(path, body).await,
        };
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{method} {path}: {}", r.text());
    }
    assert_eq!(some.request("HEAD", &file, None, &[]).await.status, 403);
    assert_eq!(some.request("GET", &file, None, &[("Range", "bytes=10-")]).await.status, 403);
    // an id that is none says nothing else
    assert_eq!(some.get("/api/v1/system/exports/ex0").await.status, 403);

    // limited while the file is kept: out of reach at once, with the session it had
    assert_eq!(second.get(&file).await.status, 200);
    let version = admin.get(&second_at).await.json()["version"].clone();
    let cars = json!(["c1"]);
    let r =
        admin.patch(&second_at, json!({ "version": version, "cars": cars, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = second.get(&file).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{}", r.text());

    // nothing of it changed anything, and the admin of every car goes on as before
    assert_eq!(admin.get("/api/v1/system/move").await.json()["state"], "none");
    assert_eq!(admin.get(&file).await.status, 200);
    assert_eq!(admin.post("/api/v1/system/recovery-key/saved", json!({})).await.status, 200);
    assert_eq!(admin.delete(&ex, json!({})).await.status, 200);
}

/// An import that names a car an admin of some cars does not see is none to them: not listed, and `404` on every
/// route of it, as one that does not exist. One whose cars they all see is theirs to see.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_that_names_a_hidden_car_is_none_to_an_admin_of_some_cars() {
    let k = kit().await;
    let hidden = new_car(k.engine.db(), "Hidden", "7SAYGDEE0PF");
    let _third = new_car(k.engine.db(), "Third", "5YJSA1E2XMF");
    let mut admin = k.s.admin().await;
    let mut some = k.s.admin_of(&mut admin, &[k.car]).await;
    let mut both = k.s.admin_named(&mut admin, "both", &[k.car, hidden]).await;
    let id = ready(&mut admin).await;
    let (three, why) = two_cars(&mut admin, &id).await;
    assert_eq!((three["match"].clone(), why["match"].clone()), (car_id(k.car), car_id(hidden)));

    let none_of_it = async |c: &mut Client| {
        assert_eq!(c.get("/api/v1/imports").await.json(), json!({ "items": [], "next": null }));
        assert!(!c.get("/api/v1/imports?format=csv").await.text().contains(&id));
        let at = format!("/api/v1/imports/{id}");
        let items = json!({ "items": [{ "tm_car": three["tm_car"], "match": "leave_out" }] });
        let answers = [
            c.get(&at).await,
            c.get(&format!("{at}/cars")).await,
            c.put(&format!("{at}/cars"), items).await,
            c.post(&format!("{at}/start"), json!({})).await,
            send_chunk(c, &id, 0, &BACKUP[..10]).await,
            c.delete(&at, json!({})).await,
        ];
        for (i, r) in answers.iter().enumerate() {
            assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_import")), "{i}: {}", r.text());
        }
    };
    none_of_it(&mut some).await;
    // they still learn that the one slot is taken, not by what
    let r = some.post("/api/v1/imports", json!({ "bytes_total": 5 })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("import_running")), "{}", r.text());
    assert!(!r.text().contains(&id), "{}", r.text());

    // an admin who sees both its cars (not every car here) may know of it
    let list = both.get("/api/v1/imports").await.json();
    assert_eq!(list["items"][0]["id"], json!(id), "{list}");
    assert_eq!(two_cars(&mut both, &id).await, (three.clone(), why.clone()));
    let r = both.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut admin, &id, "done").await;
    none_of_it(&mut some).await;
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.status, 200, "nothing discarded it");
}

/// A car of the file left out, with no car here it fits, is no car of theirs either: its name and dates are not told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_that_leaves_out_an_unknown_car_is_none_to_an_admin_of_some_cars() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mut some = k.s.admin_of(&mut admin, &[k.car]).await;
    let id = ready(&mut admin).await;
    let (three, why) = two_cars(&mut admin, &id).await;
    assert_eq!((three["match"].clone(), why["suggested"].clone()), (car_id(k.car), Value::Null));
    let at = format!("/api/v1/imports/{id}/cars");
    let r = admin.put(&at, json!({ "items": [{ "tm_car": why["tm_car"], "match": "leave_out" }] })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = some.get(&at).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_import")), "{}", r.text());
    assert_eq!(some.get("/api/v1/imports").await.json()["items"], json!([]));
}

/// An import an admin of some cars started stays theirs, though a car here they do not see fits a car of it: that car
/// is named nowhere, its match is one to choose, and the import can't be started into it. Nor do they lose it when it
/// makes a new car (which they do not see either).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_own_import_of_an_admin_of_some_cars_names_no_hidden_car() {
    let k = kit().await;
    let hidden = new_car(k.engine.db(), "Hidden", "7SAYGDEE0PF");
    let mut admin = k.s.admin().await;
    let mut some = k.s.admin_of(&mut admin, &[k.car]).await;
    let mut other = k.s.admin_named(&mut admin, "other", &[k.car]).await;
    let id = ready(&mut some).await;
    let at = format!("/api/v1/imports/{id}");
    let (three, why) = two_cars(&mut some, &id).await;
    assert_eq!(three["match"], car_id(k.car));
    assert_eq!((why["match"].clone(), why["suggested"].clone()), (Value::Null, Value::Null), "{why}");
    let r = some.get(&at).await;
    assert_eq!(r.json()["cars_to_match"], json!(1), "{}", r.text());
    assert!(!r.text().contains(&format!("\"c{hidden}\"")), "{}", r.text());
    assert_eq!(two_cars(&mut admin, &id).await.1["match"], car_id(hidden), "the admin of every car reads it whole");
    let r = some.post(&format!("{at}/start"), json!({})).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("cars_unmatched")), "{}", r.text());
    // (another admin of the same cars is not told of it)
    assert_eq!(other.get(&at).await.status, 404);

    let items = json!({ "items": [{ "tm_car": why["tm_car"], "match": "new" }] });
    let r = some.put(&format!("{at}/cars"), items).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = some.post(&format!("{at}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut some, &id, "done").await;
    let list = some.get("/api/v1/imports").await;
    assert_eq!(list.json()["items"][0]["id"], json!(id), "{}", list.text());
    for car in engine::query::all_cars(&k.engine).unwrap().into_iter().filter(|c| *c != k.car) {
        assert!(!list.text().contains(&format!("\"c{car}\"")), "c{car}: {}", list.text());
    }
}

fn car_id(car: CarId) -> Value {
    json!(format!("c{car}"))
}

/// A ready import whose second car is matched `new`, and its cars' numbers in the backup.
async fn ready_to_start(c: &mut Client) -> (String, Value, Value) {
    let id = ready(c).await;
    let (three, why) = two_cars(c, &id).await;
    let items = json!({ "items": [{ "tm_car": why["tm_car"], "match": "new" }] });
    let r = c.put(&format!("/api/v1/imports/{id}/cars"), items).await;
    assert_eq!(r.status, 200, "{}", r.text());
    (id, three["tm_car"].clone(), why["tm_car"].clone())
}

/// Several starts of one import at the same moment: one runs, the others find it started, and its new car is made
/// once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_started_many_times_at_once_runs_once() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (id, ..) = ready_to_start(&mut admin).await;
    let mut starts = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let (mut c, path) = (admin.clone(), format!("/api/v1/imports/{id}/start"));
        starts.spawn(async move { c.post(&path, json!({})).await });
    }
    let answers = starts.join_all().await;
    let started = answers.iter().filter(|r| r.status == 200).count();
    let refused = answers.iter().filter(|r| r.status == 409 && r.code().as_deref() == Some("not_ready")).count();
    assert_eq!((started, refused), (1, 7), "{:?}", answers.iter().map(web::testkit::Res::text).collect::<Vec<_>>());
    wait_for(&mut admin, &id, "done").await;
    assert_eq!(engine::query::all_cars(&k.engine).unwrap().len(), 2, "the car here and one new car");
}

/// Matches of two cars of one import changed at the same moment are both kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_matches_changed_at_once_are_both_kept() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (id, three, why) = ready_to_start(&mut admin).await;
    let path = format!("/api/v1/imports/{id}/cars");
    for round in 0..12 {
        let (a, b) =
            if round % 2 == 0 { (json!("leave_out"), json!("leave_out")) } else { (car_id(k.car), json!("new")) };
        let (mut one, mut two) = (admin.clone(), admin.clone());
        let (ra, rb) = tokio::join!(
            one.put(&path, json!({ "items": [{ "tm_car": three, "match": a }] })),
            two.put(&path, json!({ "items": [{ "tm_car": why, "match": b }] })),
        );
        assert_eq!((ra.status, rb.status), (200, 200), "{} {}", ra.text(), rb.text());
        let now = two_cars(&mut admin, &id).await;
        assert_eq!((now.0["match"].clone(), now.1["match"].clone()), (a, b), "round {round}");
    }
}

/// Matches sent while the import is discarded don't bring it back, and while it starts don't put it back to `ready`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_match_beside_a_discard_or_a_start_undoes_neither() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    for discard in [true, false] {
        let (id, _, why) = ready_to_start(&mut admin).await;
        let at = format!("/api/v1/imports/{id}");
        let mut puts = tokio::task::JoinSet::new();
        for _ in 0..6 {
            let (mut c, path) = (admin.clone(), format!("{at}/cars"));
            let items = json!({ "items": [{ "tm_car": why, "match": "new" }] });
            puts.spawn(async move { c.put(&path, items).await });
        }
        let r = if discard {
            admin.delete(&at, json!({})).await
        } else {
            admin.post(&format!("{at}/start"), json!({})).await
        };
        assert_eq!(r.status, 200, "{}", r.text());
        for r in puts.join_all().await {
            assert!([200, if discard { 404 } else { 409 }].contains(&r.status), "{}", r.text());
        }
        if discard {
            assert_eq!(admin.get(&at).await.status, 404, "the discarded import came back");
        } else {
            assert_ne!(admin.get(&at).await.json()["status"], "ready", "its pass runs, or ended");
            wait_for(&mut admin, &id, "done").await;
        }
    }
}

/// The server settings that send every car's places to an address of the admin's choice (the address lookup, the map
/// tiles) or every car's requests through one (the proxy), or change every car's history, are only for an admin who
/// sees every car; the others stay any admin's.
#[tokio::test]
async fn the_settings_that_act_on_every_car_are_for_an_admin_who_sees_every_car() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mut some = k.s.admin_of(&mut admin, &[k.car]).await;
    let path = "/api/v1/settings";
    let before = admin.get(path).await.json();
    let version = before["version"].clone();
    let auto = !before["full_rebuild"]["auto"].as_bool().unwrap();
    let changes = [
        json!({ "version": version, "geocode": { "mode": "online", "url": "https://geo.example.org/" } }),
        json!({ "version": version, "tiles": { "online_url": "https://tiles.example.org/{z}/{x}/{y}.png" } }),
        json!({ "version": version, "outbound": { "proxy": "http://proxy.example.org:3128" } }),
        json!({ "version": version, "default_time_zone": "Asia/Tokyo" }),
        json!({ "version": version, "import_gap_fill": { "enabled": false } }),
        json!({ "version": version, "full_rebuild": { "auto": auto } }),
        json!({ "version": version, "can_trim": { "enabled": true } }),
    ];
    for change in &changes {
        let r = some.patch(path, change.clone()).await;
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{change}: {}", r.text());
    }
    assert_eq!(admin.get(path).await.json(), before, "nothing saved");
    // the same values sent back change nothing; another setting is theirs to change
    let r = some
        .patch(
            path,
            json!({ "version": version, "full_rebuild": before["full_rebuild"], "outside_links": { "maps": true } }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = admin.patch(path, json!({ "version": r.json()["version"], "full_rebuild": { "auto": auto } })).await;
    assert_eq!(r.status, 200, "{}", r.text());
}
