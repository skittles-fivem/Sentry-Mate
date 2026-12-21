#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Trimming old CAN logs on the server side: the setting `can_trim` (off until an admin who sees every car turns it on
//! with their password, 30 days at the least, its own audit entries), and a trimmed log wherever it is listed, shown
//! or downloaded: never as the signed original. A made-up car (synth), its logs filled up with frames nothing reads.

use engine::Engine;
use model::CarId;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer};

const PATH: &str = "/api/v1/settings";

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

struct Kit {
    s: TestServer,
    engine: Engine,
    store: ingest::Store,
    judge: ingest::Judge,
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
    let engine = Engine::new(db.clone(), store.clone(), engine::Options { workers: 2, ..engine::Options::default() });
    let judge = ingest::Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    let e2 = engine.clone();
    let s = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(db))).service(Arc::new(e2))).await;
    Kit { s, engine, store, judge, _dir: dir }
}

async fn put(k: &Kit, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = k.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete, "{name}");
    k.judge.arrived(name).await.unwrap();
}

async fn ok(c: &mut Client, path: &str) -> Value {
    let r = c.get(path).await;
    assert_eq!(r.status, 200, "{path}: {}", r.text());
    r.json()
}

/// The newest audit entries of the settings: their codes and sentences, newest first.
async fn audit(c: &mut Client) -> Vec<(String, String)> {
    let a = ok(c, "/api/v1/audit?limit=20&group=settings").await;
    let text = |v: &Value| v.as_str().unwrap().to_string();
    a["items"].as_array().unwrap().iter().map(|e| (text(&e["action"]), text(&e["summary"]))).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_it_on_asks_for_the_password_and_is_in_the_audit_log() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let s = ok(&mut admin, PATH).await;
    assert_eq!(s["can_trim"], json!({ "enabled": false, "days": 30 }));
    let mut version = s["version"].as_u64().unwrap();

    // days outside the rule, and what is not days at all: said before any password is asked for
    for days in [0, 29, 3651] {
        let r = admin.patch(PATH, json!({ "version": version, "can_trim": { "enabled": true, "days": days } })).await;
        assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{days}: {}", r.text());
        assert!(r.text().contains("can_trim.days"), "{}", r.text());
    }
    for wrong in [json!({ "enabled": "yes" }), json!({ "days": -1 }), json!({ "on": true })] {
        let r = admin.patch(PATH, json!({ "version": version, "can_trim": wrong })).await;
        assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")), "{}", r.text());
    }

    // on: not without the password
    let on = json!({ "version": version, "can_trim": { "enabled": true, "days": 60 } });
    let r = admin.patch(PATH, on.clone()).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")), "{}", r.text());
    assert_eq!(ok(&mut admin, PATH).await["can_trim"]["enabled"], false);
    assert!(!k.engine.can_trim().enabled);
    let mut on = on;
    on["confirm_password"] = json!(ADMIN_PASSWORD);
    let r = admin.patch(PATH, on).await;
    assert_eq!((r.status, &r.json()["can_trim"]), (200, &json!({ "enabled": true, "days": 60 })), "{}", r.text());
    version += 1;
    let now = k.engine.can_trim();
    assert_eq!((now.enabled, now.days), (true, 60));
    let a = audit(&mut admin).await;
    let said = "Turned on trimming CAN logs older than 60 days: what is removed is gone for good.";
    assert_eq!(a[0], ("can-log-trim-on".into(), said.into()));
    assert!(!a.iter().any(|(code, _)| code == "settings-changed"), "one entry: {a:?}");

    // more days leave more whole: no password; fewer ask for it again
    let r = admin.patch(PATH, json!({ "version": version, "can_trim": { "days": 90 } })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    version += 1;
    let (code, said) = audit(&mut admin).await.remove(0);
    assert!(code == "can-log-trim-on" && said.contains("90 days") && said.contains("60 days"), "{code}: {said}");
    let r = admin.patch(PATH, json!({ "version": version, "can_trim": { "days": 30 } })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")), "{}", r.text());

    // off: at once, with nothing asked; another setting changed with it has its own entry
    let off = json!({ "version": version, "can_trim": { "enabled": false }, "outside_links": { "maps": true } });
    let r = admin.patch(PATH, off).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(!k.engine.can_trim().enabled);
    let a = audit(&mut admin).await;
    let codes: Vec<&str> = a.iter().take(2).map(|(c, _)| c.as_str()).collect();
    assert_eq!(codes, ["settings-changed", "can-log-trim-off"], "{a:?}");
    assert!(a[0].1.contains("links to other sites") && !a[0].1.contains("CAN logs"), "{a:?}");

    // the Storage panel's state of it
    let d = ok(&mut admin, "/api/v1/system/storage/detail").await;
    let want = json!({ "enabled": false, "days": 90, "state": "off", "why": null, "trimmed_logs": 0, "before_bytes": 0,
                       "after_bytes": 0, "saved_bytes": 0, "left_logs": null, "left_bytes": null, "whole_logs": 0,
                       "whole": {}, "progress_ms": null, "finished_ms": null, "last_error": null });
    assert_eq!(d["can_trim"], want);
}

/// A log of the made-up car with a frame nothing reads beside each of its own, signed anew.
fn filled(log: &synth::LogFile, key: &str, signer: &mut synth::Signer) -> (Vec<u8>, Value) {
    let (text, _) = logfmt::to_candump(&log.bytes, logfmt::Limits::default()).unwrap();
    let mut full: Vec<Vec<u8>> = Vec::new();
    for (i, l) in text.split(|b| *b == b'\n').filter(|l| !l.is_empty()).enumerate() {
        if let logfmt::Line::Frame(f) = logfmt::Line::parse(l) {
            let noise = hex::encode_upper(&Sha256::digest(format!("{} {i}", log.name))[..8]);
            let (s, us) = (f.time_us / 1_000_000, f.time_us % 1_000_000);
            full.push(format!("({s}.{us:06}) can0 7F1#{noise}").into_bytes());
        }
        full.push(l.to_vec());
    }
    let xz = logfmt::pack(&logfmt::columns::encode(full.iter().map(Vec::as_slice)), 6).unwrap();
    let mut side = log.sidecar.clone();
    side["integrity"] = signer.sign(key, &log.name, &xz);
    (xz, side)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_trimmed_log_is_never_shown_as_the_original() {
    let k = kit().await;
    let sc = synth::Scenario::new(7).days(1).rates(synth::Rates::Light).with_trouble(false);
    let (key, mut signer) = (sc.vehicle_key(), synth::Signer::from_seed(b"web can trim test"));
    let mut sizes = std::collections::BTreeMap::new();
    for log in sc.logs().take(8) {
        let (xz, side) = filled(&log, &key, &mut signer);
        put(&k, &log.name, &xz).await;
        put(&k, &log.sidecar_name(), &serde_json::to_vec(&side).unwrap()).await;
        sizes.insert(log.name.clone(), (xz.len() as u64, log.start_ms));
    }
    k.engine.idle().await;
    let car = format!("c{}", engine::query::all_cars(&k.engine).unwrap()[0]);
    let mut admin = k.s.admin().await;
    let list = format!("/api/v1/cars/{car}/logs?from_ms=0&to_ms=4102444799999&limit=50");
    let before = ok(&mut admin, &list).await["items"].as_array().unwrap().clone();
    assert_eq!(before.len(), sizes.len());
    assert!(before.iter().all(|r| r["trimmed"].is_null() && r["result"] == "verified"), "{before:?}");

    k.engine.set_trim_blocker(Arc::new(|| None));
    // (the logs came now: 40 days on, they are old by the server's clock too)
    k.engine.set_trim_clock_for_tests(Some(engine::now_ms() + 40 * 86_400_000));
    k.engine.set_can_trim(true, 30);
    assert!(tokio::task::block_in_place(|| k.engine.trim_now()));
    let after = ok(&mut admin, &list).await["items"].as_array().unwrap().clone();
    let row = after.iter().find(|r| r["trimmed"].is_object()).unwrap_or_else(|| panic!("{:?}", k.engine.can_trim()));
    let name = row["name"].as_str().unwrap();
    let (size, start) = sizes[name];
    // its result and size stay the original's
    assert_eq!((&row["result"], row["size_bytes"].as_u64()), (&json!("verified"), Some(size)));
    let t = &row["trimmed"];
    assert!(t["bytes"].as_u64().unwrap() < size && t["ms"].as_u64().is_some(), "{t}");
    assert!(t["frames_after"].as_u64().unwrap() < t["frames_before"].as_u64().unwrap(), "{t}");

    // handed out under another name, its text saying so first
    let base = name.strip_suffix(".log.xz").unwrap();
    let path = format!("/api/v1/cars/{car}/logs/files/{name}");
    let r = admin.get(&path).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.header("content-disposition").unwrap().contains(&format!("{base}.trimmed.log.xz")));
    assert_eq!(r.body.len() as u64, t["bytes"].as_u64().unwrap());
    let r = admin.get(&format!("{path}?as=candump")).await;
    assert!(r.header("content-disposition").unwrap().contains(&format!("{base}.trimmed.log\"")));
    let first = "# trimmed by Sentry Mate: messages it can't identify were removed; not the signed original";
    assert_eq!(r.text().lines().next(), Some(first));
    let r = admin.get(&format!("{path}?as=sidecar")).await;
    assert_eq!(r.json()["integrity"]["length"].as_u64(), Some(size), "the sidecar as it came");
    let a = ok(&mut admin, "/api/v1/audit?limit=20&group=cars").await;
    let said: Vec<&str> = a["items"].as_array().unwrap().iter().map(|e| e["summary"].as_str().unwrap()).collect();
    assert_eq!(said.iter().filter(|s| s.contains("not the signed original")).count(), 2, "{said:?}");
    let w = format!("/api/v1/cars/{car}/logs/window?key={key}&from_ms={start}&to_ms={}", start + 60_000);
    let r = admin.get(&w).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("verified, trimmed"), "{}", r.text().lines().take(5).collect::<Vec<_>>().join("\n"));

    // and the bridge asking about it is told what it sent
    let st = k.store.state_of(name).await.unwrap();
    assert_eq!((st.state, st.length), (ingest::store::State::Complete, Some(size)));
}
