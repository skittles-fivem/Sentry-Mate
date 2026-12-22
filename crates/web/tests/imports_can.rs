#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Sentry Six Manager's CAN export through the real router (web::testkit): a zip in the Manager's layout of
//! made-up logs signed by a made-up bridge key (one of them changed after it was signed) uploaded in chunks, told
//! apart from a TeslaMate backup by its contents, checked (nothing stored, no cars to match), imported (the good logs
//! stored and judged as uploads are, the changed one refused), and imported again (nothing doubled). A zip that is
//! not a CAN export fails with a clear error. The first signed log of a car key is taken only from an admin who sees
//! the key's car.

use engine::Engine;
use import::zip::ManagerZip;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer};

const KEY: &str = "abcdef012345";
/// 2026-01-01T00:00:00Z.
const T0_MS: u64 = 1_767_225_600_000;

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: model::CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

struct Kit {
    s: TestServer,
    db: db::Db,
    imports: Arc<web::resources::imports::Imports>,
    engine: Engine,
    store: ingest::Store,
    /// The data folder's write gate the imports store through (a test pauses it to hold a run where it is).
    gate: gate::Gate,
    _dir: tempfile::TempDir,
}

async fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store.clone(), engine::Options::default());
    engine.start().unwrap();
    let (e2, cars) = (engine.clone(), EngineCars(db.clone()));
    let imports = Arc::new(web::resources::imports::Imports::new());
    let gate = gate::Gate::memory();
    imports.set_gate(gate.clone());
    let i2 = imports.clone();
    let s = TestServer::start_with(move |b| b.cars(Arc::new(cars)).service(Arc::new(e2)).service(i2)).await;
    Kit { s, db, imports, engine, store, gate, _dir: dir }
}

/// A made-up car with these car keys, none of which has a signed log.
fn new_car(k: &Kit, name: &str, keys: &[&str]) -> model::CarId {
    let car = model::Car {
        id: 0,
        name: name.into(),
        vehicle_keys: keys.iter().map(|k| k.to_string()).collect(),
        preferred_key: None,
        vin: None,
        profile_setting: None,
        time_zone: "UTC".into(),
        time_zone_typed: Some(true),
        efficiency_wh_km: None,
        created_ms: 1,
        inputs: Default::default(),
    };
    k.db.create_car(car).unwrap().id
}

/// `n` one-minute logs (a few made-up frames each), signed in order; the one at `tamper` changed after signing.
fn export(n: u64, tamper: Option<usize>) -> (Vec<u8>, Vec<String>) {
    export_of(KEY, b"web can import test", n, tamper)
}

/// The log of minute `i` of car key `key`, signed: its text, its name, its bytes and its sidecar.
fn signed_log(signer: &mut synth::Signer, key: &str, i: u64) -> (String, String, Vec<u8>, Value) {
    let start = T0_MS + i * 60_000;
    let text = format!("# canbridge v1 app=test\n({}.010000) can0 118#0000000000000000\n", start / 1000);
    let xz = synth::xz::pack(text.as_bytes(), 1).unwrap();
    let name = format!("{key}_20260101T00{i:02}00Z_{}.log.xz", i + 1);
    let side = json!({ "format": "canbridge-candump-xz/1", "start_wall_ms": start, "end_wall_ms": start + 60_000,
                       "closed_because": "rotate", "integrity": signer.sign(key, &name, &xz) });
    (text, name, xz, side)
}

/// [`export`] of car key `key`, signed by the made-up bridge key of `seed`.
fn export_of(key: &str, seed: &[u8], n: u64, tamper: Option<usize>) -> (Vec<u8>, Vec<String>) {
    let mut signer = synth::Signer::from_seed(seed);
    let mut z = ManagerZip::new(Vec::new());
    let mut names = Vec::new();
    let mut listed = Vec::new();
    for i in 0..n {
        let (text, name, mut xz, side) = signed_log(&mut signer, key, i);
        if tamper == Some(i as usize) {
            let at = xz.len() / 2;
            xz[at] ^= 1;
        }
        z.entry(&format!("{key}/{name}"), &xz).unwrap();
        z.entry(&format!("{key}/{name}.json"), &serde_json::to_vec_pretty(&side).unwrap()).unwrap();
        z.entry(&format!("{key}/{}", name.strip_suffix(".xz").unwrap()), text.as_bytes()).unwrap();
        listed.push(json!({ "name": name, "startedAt": "2026-01-01T00:00:00.000Z", "bytes": xz.len(),
                            "sidecar": true, "format": "canbridge-candump-xz/1", "check": "verified" }));
        names.push(name);
    }
    z.entry("ids.csv", b"bus,id_hex,message,unknown,frames,hz,first_seen_utc,last_seen_utc,minutes_seen\r\n").unwrap();
    let manifest = json!({ "vehicleKey": key, "from": "2026-01-01T00:00:00.000Z", "to": "2026-01-01T01:00:00.000Z",
                           "madeAt": "2026-01-02T00:00:00.000Z", "logs": listed, "ids": { "count": 0, "unknown": 0 },
                           "note": "made-up" });
    z.entry("manifest.json", serde_json::to_string_pretty(&manifest).unwrap().as_bytes()).unwrap();
    (z.finish().unwrap(), names)
}

async fn upload(c: &mut Client, name: &str, bytes: &[u8], step: usize) -> String {
    let r = c.post("/api/v1/imports", json!({ "name": name, "bytes_total": bytes.len() })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let made = r.json();
    let id = made["id"].as_str().unwrap().to_string();
    if name.ends_with(".zip") {
        assert_eq!(made["compression"], "zip");
    }
    assert_eq!(made["kind"], Value::Null, "known once checked");
    let mut off = 0;
    while off < bytes.len() {
        let part = &bytes[off..(off + step).min(bytes.len())];
        let (o, l, sha) = (off.to_string(), bytes.len().to_string(), hex::encode(Sha256::digest(part)));
        let r = c
            .request(
                "PATCH",
                &format!("/api/v1/imports/{id}"),
                Some(part),
                &[("Upload-Offset", &o), ("Upload-Length", &l), ("Upload-SHA256", &sha)],
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.text());
        off += part.len();
    }
    id
}

async fn wait_for(c: &mut Client, id: &str, status: &str) -> Value {
    for _ in 0..600 {
        let j = c.get(&format!("/api/v1/imports/{id}")).await.json();
        if j["status"] == status {
            return j;
        }
        if status != "failed" {
            assert_ne!(j["status"], "failed", "{j}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{id} never got {status}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_manager_can_export_is_checked_imported_and_never_doubled() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (zip, names) = export(5, Some(3));
    let id = upload(&mut admin, "can-abcdef012345-20260101T0000-to-20260101T0100.zip", &zip, 4096).await;
    let ready = wait_for(&mut admin, &id, "ready").await;
    assert_eq!(ready["kind"], "sentry_manager_can", "{ready}");
    assert_eq!(ready["cars_to_match"], 0);
    let rep = &ready["report"];
    assert_eq!(rep["logs"]["read"], 5, "{rep:#}");
    assert_eq!(rep["logs"]["to_import"], 4);
    assert_eq!(rep["logs"]["refused"], 1);
    assert_eq!(rep["refused"]["failed_check"], 1);
    assert_eq!(rep["refused_logs"][0]["name"], names[3]);
    assert_eq!(rep["cars"][0]["key"], KEY);
    assert_eq!(rep["files"]["candump_text"], 5);
    assert_eq!(rep["manifest"]["vehicle_key"], KEY);
    assert!(!k.store.exists(&names[0]), "the check stores nothing");
    let cars = admin.get(&format!("/api/v1/imports/{id}/cars")).await;
    assert_eq!(cars.status, 200);
    assert_eq!(cars.json()["items"], json!([]));

    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut admin, &id, "done").await;
    k.engine.idle().await;
    let rep = &done["report"];
    assert_eq!(rep["imported"], true);
    assert_eq!(rep["logs"]["imported"], 4, "{rep:#}");
    assert_eq!(rep["logs"]["refused"], 1);
    assert_eq!(done["bytes_read"], zip.len());
    for (i, n) in names.iter().enumerate() {
        assert_eq!(k.store.exists(n), i != 3, "{n}");
    }
    let rec = k.engine.judge().record(KEY, &names[0]).await.unwrap();
    assert_eq!(rec.status, ingest::judge::Status::Verified);
    assert!(!k._dir.path().join("data/web/imports").join(&id).join("spool").exists(), "the spool is gone");

    // the same zip again: everything is here already
    let id2 = upload(&mut admin, "again.zip", &zip, 1 << 20).await;
    wait_for(&mut admin, &id2, "ready").await;
    admin.post(&format!("/api/v1/imports/{id2}/start"), json!({})).await;
    let again = wait_for(&mut admin, &id2, "done").await;
    assert_eq!(again["report"]["logs"]["imported"], 0, "{:#}", again["report"]);
    assert_eq!(again["report"]["logs"]["already_here"], 4);
    assert_eq!(k.store.log_count(KEY).await.unwrap(), 4);
}

/// Uploads the zip as `up`, starts it as `run` and waits for its end: the check's report, the run's, and all that the
/// starter reads of the import.
async fn import_as(up: &mut Client, run: &mut Client, zip: &[u8]) -> (Value, Value, String) {
    let id = upload(up, "can-made-up.zip", zip, 1 << 20).await;
    let checked = wait_for(up, &id, "ready").await["report"].clone();
    let r = run.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(run, &id, "done").await;
    (checked, done["report"].clone(), done.to_string())
}

/// `(imported, refused for want of an admin who sees the key's car)` of a run's report.
fn taken(rep: &Value) -> (Option<u64>, u64) {
    (rep["logs"]["imported"].as_u64(), rep["refused"]["needs_every_car_admin"].as_u64().unwrap_or(0))
}

/// The key with which a car key is paired (its fingerprint).
async fn pin(k: &Kit, key: &str) -> Option<String> {
    k.engine.judge().summary(key).await.and_then(|s| s.pin).map(|p| p.fingerprint)
}

/// An admin of some cars brings no first signed log for the key of a car they do not see: nothing is stored or
/// paired, the answer names no such car, and the car's own bridge pairs the key with its next upload. Once paired,
/// they import the bridge's genuine logs as anyone does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_signed_log_of_a_hidden_cars_key_is_refused_to_an_admin_of_some_cars() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (mine, hidden) = (new_car(&k, "Mine", &[]), new_car(&k, "Unseen", &[KEY]));
    let mut some = k.s.admin_of(&mut admin, &[mine]).await;
    let (zip, names) = export_of(KEY, b"made-up other key", 2, None);
    let id = upload(&mut some, "can-made-up.zip", &zip, 1 << 20).await;
    let ready = wait_for(&mut some, &id, "ready").await;
    assert_eq!(ready["report"]["logs"]["to_import"], 0, "{ready:#}");
    assert_eq!(ready["report"]["refused"], json!({ "needs_every_car_admin": 2 }), "{ready:#}");
    let r = some.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut some, &id, "done").await;
    assert_eq!(taken(&done["report"]), (Some(0), 2), "{done:#}");
    assert_eq!(done["report"]["refused_logs"][0]["name"], names[0]);
    for said in [ready.to_string(), done.to_string()] {
        assert!(!said.contains(&format!("\"c{hidden}\"")) && !said.contains("Unseen"), "{said}");
    }
    assert!(names.iter().all(|n| !k.store.exists(n)), "nothing is stored");
    assert_eq!(pin(&k, KEY).await, None);

    // the car's bridge uploads its next log: verified, and the key paired with its signing key
    let mut bridge = synth::Signer::from_seed(b"made-up bridge");
    let (_, name, xz, side) = signed_log(&mut bridge, KEY, 0);
    let side = serde_json::to_vec(&side).unwrap();
    for (n, b) in [(name.clone(), xz), (format!("{name}.json"), side)] {
        let (len, sha) = (b.len() as u64, hex::encode(Sha256::digest(&b)));
        k.store.receive(&n, b.into(), 0, len, &sha).await.unwrap();
    }
    let rec = k.engine.judge().arrived(&format!("{name}.json")).await.unwrap().unwrap();
    assert_eq!(rec.status, ingest::judge::Status::Verified);
    let paired = pin(&k, KEY).await;
    assert!(paired.is_some());
    // now the same admin imports its logs (the first is here), and none by another key
    let (zip, _) = export_of(KEY, b"made-up bridge", 3, None);
    let (_, rep, _) = import_as(&mut some.clone(), &mut some, &zip).await;
    assert_eq!((taken(&rep), &rep["logs"]["already_here"]), ((Some(2), 0), &json!(1)), "{rep:#}");
    assert_eq!(pin(&k, KEY).await, paired);
}

/// Who starts the import counts, not who uploaded it; and an admin of some cars pairs the keys of their own cars.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_signed_log_is_taken_from_an_admin_who_sees_the_keys_car() {
    const OWN: &str = "0123456789ab";
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mine = new_car(&k, "Mine", &[OWN]);
    new_car(&k, "Unseen", &[KEY]);
    let mut some = k.s.admin_of(&mut admin, &[mine]).await;
    let (zip, names) = export(2, None);
    let (checked, rep, _) = import_as(&mut some, &mut admin, &zip).await;
    assert_eq!(checked["refused"]["needs_every_car_admin"], 2, "checked for who uploaded it: {checked:#}");
    assert_eq!(taken(&rep), (Some(2), 0), "{rep:#}");
    assert!(names.iter().all(|n| k.store.exists(n)));
    assert!(pin(&k, KEY).await.is_some());

    let (zip, _) = export_of(OWN, b"made-up own bridge", 2, None);
    let (checked, rep, _) = import_as(&mut some.clone(), &mut some, &zip).await;
    assert_eq!(checked["logs"]["to_import"], 2, "{checked:#}");
    assert_eq!(taken(&rep), (Some(2), 0), "{rep:#}");
    assert!(pin(&k, OWN).await.is_some());
}

/// An import cut by a restart goes on with what the account that started it may do then: a car taken off its list, or
/// the account removed, and the car's key is paired no more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_that_goes_on_after_a_restart_asks_again_what_its_starter_sees() {
    for removed in [false, true] {
        let k = kit().await;
        let mut admin = k.s.admin().await;
        let (mine, other) = (new_car(&k, "Mine", &[]), new_car(&k, "Other", &[KEY]));
        let mut some = k.s.admin_of(&mut admin, &[mine, other]).await;
        let (zip, names) = export(2, None);
        let id = upload(&mut some, "can-made-up.zip", &zip, 1 << 20).await;
        let ready = wait_for(&mut some, &id, "ready").await;
        assert_eq!(ready["report"]["logs"]["to_import"], 2, "{ready:#}");
        let pause = k.gate.pause(Duration::from_secs(5)).unwrap();
        let r = some.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
        assert_eq!(r.status, 200, "{}", r.text());
        at_the_gate(&mut some, &id).await;
        let list = admin.get("/api/v1/accounts").await.json();
        let fleet = list["items"].as_array().unwrap().iter().find(|a| a["name"] == "fleet").unwrap().clone();
        let at = format!("/api/v1/accounts/{}", fleet["id"].as_str().unwrap());
        let r = if removed {
            admin.delete(&at, json!({ "confirm_password": ADMIN_PASSWORD })).await
        } else {
            let change = json!({ "version": fleet["version"], "cars": [web::ids::car(mine)],
                                 "confirm_password": ADMIN_PASSWORD });
            admin.patch(&at, change).await
        };
        assert_eq!(r.status, 200, "{}", r.text());
        restart(&k).await;
        drop(pause);
        let done = wait_for(&mut admin, &id, "done").await;
        assert_eq!(done["resumes"], 1, "{done:#}");
        assert_eq!(taken(&done["report"]), (Some(0), 2), "removed: {removed}: {done:#}");
        assert!(names.iter().all(|n| !k.store.exists(n)));
        assert_eq!(pin(&k, KEY).await, None);
    }
}

/// A new car key that would go to the only car here is not paired by an admin who does not see that car. With no car
/// here it gets a car of its own, whoever imports it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_key_that_goes_to_a_hidden_only_car_is_refused_and_one_that_gets_a_new_car_is_taken() {
    for hidden in [true, false] {
        let k = kit().await;
        let mut admin = k.s.admin().await;
        let car = hidden.then(|| new_car(&k, "Unseen", &[]));
        let mut some = k.s.admin_of(&mut admin, &[]).await;
        let (zip, _) = export(2, None);
        let (_, rep, said) = import_as(&mut some.clone(), &mut some, &zip).await;
        if let Some(car) = car {
            assert_eq!(taken(&rep), (Some(0), 2), "{rep:#}");
            assert!(!said.contains(&format!("\"c{car}\"")) && !said.contains("Unseen"), "{said}");
            assert_eq!(k.db.car_for_key(KEY).unwrap(), None);
            assert_eq!(pin(&k, KEY).await, None);
        } else {
            assert_eq!(taken(&rep), (Some(2), 0), "{rep:#}");
            assert!(k.db.car_for_key(KEY).unwrap().is_some());
        }
    }
}

/// Holds the runs that end until dropped (a test that fails lets them go on, so its runtime can end).
struct Hold(Arc<web::resources::imports::Imports>);

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.hold_runs_for_tests(false);
    }
}

/// A stop that lands once a CAN import stored its last log (its end not yet): the run is saved `done` with its
/// report, not left as cut for the next start to make ready and run again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_can_import_that_stored_its_last_log_before_a_stop_is_saved_done() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (zip, names) = export(2, None);
    let id = upload(&mut admin, "can-made-up.zip", &zip, 1 << 20).await;
    wait_for(&mut admin, &id, "ready").await;
    k.imports.hold_runs_for_tests(true);
    let hold = Hold(k.imports.clone());
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    for _ in 0..600 {
        if k.imports.held_runs() > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(k.imports.held_runs(), 1, "the run never ended");
    assert_eq!(k.imports.stop_all(), 1, "the stop lands after the last log");
    drop(hold);
    let done = wait_for(&mut admin, &id, "done").await;
    assert_eq!(done["report"]["logs"]["imported"], 2, "{done}");
    assert!(names.iter().all(|n| k.store.exists(n)));
    for _ in 0..200 {
        if k.imports.running() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(k.imports.running(), 0);
    // saved so: read again from the disk, as after a restart
    k.imports.forget_jobs();
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.json()["status"], "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_zip_that_is_not_a_can_export_and_a_zip_that_is_not_a_zip_fail_clearly() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mut z = ManagerZip::new(Vec::new());
    z.entry("holiday/notes.txt", b"nothing to see").unwrap();
    let junk = z.finish().unwrap();
    let id = upload(&mut admin, "photos.zip", &junk, 1 << 20).await;
    let f = wait_for(&mut admin, &id, "failed").await;
    assert_eq!(f["error"]["code"], "not_a_can_export", "{f}");
    assert!(f["error"]["message"].as_str().unwrap().contains("CAN export bundle"), "{f}");
    // the check read it all, once
    assert_eq!(f["bytes_read"], junk.len(), "{f}");
    let id = upload(&mut admin, "named.zip", b"-- this is SQL, not a zip\n", 1 << 20).await;
    let f = wait_for(&mut admin, &id, "failed").await;
    assert_eq!(f["error"]["code"], "unreadable", "{f}");
    assert!(f["error"]["message"].as_str().unwrap().contains("not a zip"), "{f}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_entry_name_with_a_wide_character_is_no_log_and_blocks_nothing() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mut z = ManagerZip::new(Vec::new());
    z.entry(&format!("{KEY}/{KEY}_202\u{e9}108T143000Z_1.log.xz"), b"x").unwrap();
    z.entry("manifest.json", br#"{"vehicleKey":"abcdef012345","logs":[]}"#).unwrap();
    let odd = z.finish().unwrap();
    let id = upload(&mut admin, "odd.zip", &odd, 1 << 20).await;
    // checked (it is no log: an other file), not stuck in the check
    let ready = wait_for(&mut admin, &id, "ready").await;
    assert_eq!(ready["report"]["logs"]["read"], 0, "{ready}");
    assert_eq!(ready["report"]["files"]["other"], 1, "{ready}");
    let d = admin.delete(&format!("/api/v1/imports/{id}"), json!({})).await;
    assert_eq!(d.status, 200, "{}", d.text());
    let r = admin.post("/api/v1/imports", json!({ "name": "next.zip", "bytes_total": 10 })).await;
    assert_eq!(r.status, 201, "{}", r.text());
}

/// Polls the import until `f` holds for it (`what` says what it waits for).
async fn wait_until(c: &mut Client, id: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    let mut j = Value::Null;
    for _ in 0..600 {
        j = c.get(&format!("/api/v1/imports/{id}")).await.json();
        if f(&j) {
            return j;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{id} never {what}: {j}");
}

/// The run waits at the paused write gate (it moves on no further).
async fn at_the_gate(c: &mut Client, id: &str) -> Value {
    wait_until(c, id, "waited at the gate", |j| j["phase"] == "waiting_for_gate").await
}

/// A restart as the server does one: every pass told to stop and its thread ended, then the jobs forgotten (the next
/// request reads them from the disk, as a new server does).
async fn restart(k: &Kit) {
    k.imports.stop_all();
    for _ in 0..400 {
        if k.imports.running() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(k.imports.running(), 0, "a pass did not end at its stop");
    k.imports.forget_jobs();
}

/// The soak's stuck import: a restart cut the run off and left the job `ready` (interrupted) for good, holding the one
/// import slot. Now it starts again by itself after the restart (skipping what it stored) and ends `done`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_can_import_cut_by_a_restart_starts_again_by_itself_and_ends_done() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (zip, names) = export(3, None);
    let id = upload(&mut admin, "can-made-up.zip", &zip, 1 << 20).await;
    wait_for(&mut admin, &id, "ready").await;
    // (the writes paused: the run waits before its first log, where a restart cuts it)
    let pause = k.gate.pause(Duration::from_secs(5)).unwrap();
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let j = at_the_gate(&mut admin, &id).await;
    assert!(j["progress_ms"].as_u64().is_some(), "{j}");
    assert_eq!(j["resumes"], 0);
    restart(&k).await;
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    assert_eq!(j["status"], "importing", "started again by itself: {j}");
    assert_eq!(j["resumes"], 1, "{j}");
    assert_eq!(j["error"], Value::Null, "{j}");
    at_the_gate(&mut admin, &id).await;
    drop(pause);
    let done = wait_for(&mut admin, &id, "done").await;
    assert_eq!(done["report"]["logs"]["imported"], 3, "{done}");
    assert_eq!(done["report"]["logs"]["pending"], 0, "{done}");
    assert!(names.iter().all(|n| k.store.exists(n)));
    // done stays done
    restart(&k).await;
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.json()["status"], "done");
    let r = admin.post("/api/v1/imports", json!({ "name": "next.zip", "bytes_total": 10 })).await;
    assert_eq!(r.status, 201, "{}", r.text());
}

/// The soak's import failed by a restart: the server closes the write gate (`restarting`) before it tells the imports
/// to stop, and a run waiting at the gate ended at once with the gate's refusal (`stopped`), its own stop not yet set,
/// so it was saved `failed` and not started again. Now a run the closed gate ends is cut off by the restart as any: it
/// stays `importing`, starts again by itself at the next start and ends `done`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_can_import_ended_by_the_gate_closing_for_a_restart_starts_again_and_ends_done() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (zip, names) = export(3, None);
    let id = upload(&mut admin, "can-made-up.zip", &zip, 1 << 20).await;
    wait_for(&mut admin, &id, "ready").await;
    let pause = k.gate.pause(Duration::from_secs(5)).unwrap();
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    at_the_gate(&mut admin, &id).await;
    // the server's order: the gate closed first, the run ends at its refusal before any stop is told
    k.gate.close(gate::Closed {
        code: "restarting",
        message: "This server is stopping or starting again; try again in a minute.".into(),
        retry_after_s: 30,
    });
    for _ in 0..400 {
        if k.imports.running() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(k.imports.running(), 0, "the run did not end at the closed gate");
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    assert_eq!(j["status"], "importing", "cut off, not failed: {j}");
    assert_eq!(j["error"], Value::Null, "{j}");
    // the next start: the gate open again (its writes paused still, so the run waits where it was cut)
    restart(&k).await;
    k.gate.reopen();
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    assert_eq!(j["status"], "importing", "started again by itself: {j}");
    assert_eq!(j["resumes"], 1, "{j}");
    at_the_gate(&mut admin, &id).await;
    drop(pause);
    let done = wait_for(&mut admin, &id, "done").await;
    assert_eq!(done["report"]["logs"]["imported"], 3, "{done}");
    assert!(names.iter().all(|n| k.store.exists(n)));
}

/// Cut off by restarts again and again, a CAN import starts again by itself at most MAX_RESUMES times; cut once more,
/// it fails (`too_many_interruptions`) and the next import may start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_can_import_cut_again_and_again_fails_and_gives_its_place_back() {
    use web::resources::imports::MAX_RESUMES;
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (zip, _) = export(2, None);
    let id = upload(&mut admin, "can-made-up.zip", &zip, 1 << 20).await;
    wait_for(&mut admin, &id, "ready").await;
    let pause = k.gate.pause(Duration::from_secs(5)).unwrap();
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    for n in 1..=MAX_RESUMES {
        at_the_gate(&mut admin, &id).await;
        restart(&k).await;
        let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
        assert_eq!(j["status"], "importing", "{j}");
        assert_eq!(j["resumes"], n, "{j}");
        let r = admin.post("/api/v1/imports", json!({ "name": "next.zip", "bytes_total": 10 })).await;
        assert_eq!(r.status, 409, "still running: {}", r.text());
    }
    at_the_gate(&mut admin, &id).await;
    restart(&k).await;
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    assert_eq!(j["status"], "failed", "{j}");
    assert_eq!(j["error"]["code"], "too_many_interruptions", "{j}");
    assert_eq!(k.imports.running(), 0, "not started again");
    let r = admin.post("/api/v1/imports", json!({ "name": "next.zip", "bytes_total": 10 })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    drop(pause);
}

/// A CAN import cut by a restart whose run can't start again (its job can't be saved, as with a full disk) is not left
/// `importing` with no run, holding the slot until the next restart: it fails (`resume_failed`) and the next import may
/// start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_can_import_that_cant_start_again_after_a_restart_fails_and_gives_its_place_back() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (zip, _) = export(2, None);
    let id = upload(&mut admin, "can-made-up.zip", &zip, 1 << 20).await;
    wait_for(&mut admin, &id, "ready").await;
    let pause = k.gate.pause(Duration::from_secs(5)).unwrap();
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    at_the_gate(&mut admin, &id).await;
    k.imports.fail_starts_for_tests(true);
    restart(&k).await;
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    k.imports.fail_starts_for_tests(false);
    assert_eq!(j["status"], "failed", "{j}");
    assert_eq!(j["error"]["code"], "resume_failed", "{j}");
    assert_eq!(k.imports.running(), 0, "no run");
    let r = admin.post("/api/v1/imports", json!({ "name": "next.zip", "bytes_total": 10 })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    // saved failed: a later start reads it failed, not cut off
    restart(&k).await;
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.json()["status"], "failed");
    drop(pause);
}

/// A run that moves on no further (here: the writes paused for good) is stopped by the watchdog once nothing moved for
/// STALL_MS by the server's clock, fails (`stalled`) and gives the import slot back. The clock is the test's, moved on
/// by hand: no real wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_can_import_that_does_not_move_on_is_stopped_as_stalled() {
    use web::resources::imports::STALL_MS;
    let k = kit().await;
    k.imports.watch_every_for_tests(Duration::from_millis(10));
    let mut admin = k.s.admin().await;
    let (zip, _) = export(2, None);
    let id = upload(&mut admin, "can-made-up.zip", &zip, 1 << 20).await;
    wait_for(&mut admin, &id, "ready").await;
    let pause = k.gate.pause(Duration::from_secs(5)).unwrap();
    admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    at_the_gate(&mut admin, &id).await;
    // a minute short of the limit: still importing
    k.s.advance(STALL_MS - 60_000);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    assert_eq!(j["status"], "importing", "{j}");
    k.s.advance(2 * 60_000);
    let f = wait_for(&mut admin, &id, "failed").await;
    assert_eq!(f["error"]["code"], "stalled", "{f}");
    assert!(f["error"]["message"].as_str().unwrap().contains("waiting for gate"), "{f}");
    let r = admin.post("/api/v1/imports", json!({ "name": "next.zip", "bytes_total": 10 })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    // its thread ends at its stop, and the job stays failed
    for _ in 0..400 {
        if k.imports.running() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(k.imports.running(), 0);
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.json()["status"], "failed");
    drop(pause);
}

/// An import left `uploading` or `ready` for ABANDONED_MS gives its place to a new one (it fails, `abandoned`);
/// before that, the new one is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_left_uploading_or_ready_gives_its_place_to_a_new_one_after_a_while() {
    use web::resources::imports::ABANDONED_MS;
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let first = admin.post("/api/v1/imports", json!({ "name": "left.zip", "bytes_total": 10 })).await;
    assert_eq!(first.status, 201);
    let first = first.json()["id"].as_str().unwrap().to_string();
    let next = json!({ "name": "next.zip", "bytes_total": 10 });
    assert_eq!(admin.post("/api/v1/imports", next.clone()).await.status, 409);
    k.s.advance(ABANDONED_MS - 1_000);
    assert_eq!(admin.post("/api/v1/imports", next.clone()).await.status, 409);
    k.s.advance(1_000);
    let r = admin.post("/api/v1/imports", next.clone()).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let second = r.json()["id"].as_str().unwrap().to_string();
    let j = admin.get(&format!("/api/v1/imports/{first}")).await.json();
    assert_eq!(j["status"], "failed", "{j}");
    assert_eq!(j["error"]["code"], "abandoned", "{j}");
    // it takes no more chunks
    let sha = hex::encode(Sha256::digest(b"0123456789"));
    let r = admin
        .request(
            "PATCH",
            &format!("/api/v1/imports/{first}"),
            Some(&b"0123456789"[..]),
            &[("Upload-Offset", "0"), ("Upload-Length", "10"), ("Upload-SHA256", &sha)],
        )
        .await;
    assert_eq!(r.status, 409, "{}", r.text());
    // one left ready (checked, never started) too
    assert_eq!(admin.delete(&format!("/api/v1/imports/{second}"), json!({})).await.status, 200);
    let (zip, _) = export(1, None);
    let ready = upload(&mut admin, "can-made-up.zip", &zip, 1 << 20).await;
    wait_for(&mut admin, &ready, "ready").await;
    k.s.advance(ABANDONED_MS - 1_000);
    assert_eq!(admin.post("/api/v1/imports", next.clone()).await.status, 409);
    k.s.advance(1_000);
    assert_eq!(admin.post("/api/v1/imports", next).await.status, 201);
    let j = admin.get(&format!("/api/v1/imports/{ready}")).await.json();
    assert_eq!(j["error"]["code"], "abandoned", "{j}");
}
