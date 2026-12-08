//! A stop with an import under way: the real start (engine, web side, imports), a made-up TeslaMate backup (the
//! import crate's fixture) imported through `/api/v1` with every batch of rows slowed, then the server's own stop.
//! The stop ends the import (it writes nothing more), so it returns in seconds rather than wait for the import; the
//! next start has the job `ready` (interrupted), and a run again stores each row once, on the car the cut run made
//! for a car matched `new` rather than on another.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use crate::e2e::{Client, free_port, set_up};
use rustls::pki_types::ServerName;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const BACKUP: &[u8] = include_bytes!("../../import/tests/fixtures/teslamate-4.4.0.sql");
const PASSWORD: &str = "correct horse battery staple";

/// `PATCH path` with raw bytes and these headers: the answer's status.
async fn patch_bytes(c: &Client, path: &str, body: &[u8], headers: &[(&str, String)]) -> u16 {
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", c.port)).await.unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(c.tls.clone()).connect(name, tcp).await.unwrap();
    let mut req = format!(
        "PATCH {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nX-Sentry-Mate: 1\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(ck) = &c.cookie {
        req.push_str(&format!("Cookie: {ck}\r\n"));
    }
    req.push_str("\r\n");
    tls.write_all(req.as_bytes()).await.unwrap();
    tls.write_all(body).await.unwrap();
    let mut raw = Vec::new();
    let _ = tls.read_to_end(&mut raw).await;
    String::from_utf8_lossy(&raw).split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0)
}

async fn wait_for(c: &mut Client, id: &str, status: &str) -> Value {
    for _ in 0..1200 {
        let j = c.get(&format!("/api/v1/imports/{id}")).await.json();
        if j["status"] == status {
            return j;
        }
        assert_ne!(j["status"], "failed", "{j}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{id} never got {status}");
}

/// The real start on free ports, its web port served by a task of the test (the upload port is not needed). A port
/// taken between the pick and the bind (by a program outside this one) is tried again with new ones.
async fn started(data: &Path, keys: &Path, gate: &gate::Gate) -> (Instance, u16, tokio::task::JoinHandle<()>) {
    let claim = web::moving::ClaimKeep::default();
    let mut tries = 0;
    let (mut inst, web_port) = loop {
        let web_port = free_port();
        let net = Net { bind: "127.0.0.1".into(), upload: free_port(), web: web_port };
        match start(data, keys, gate, &net, &[], &MoveEnv::default(), accounts::Hashing::FAST_FOR_TESTS, &claim).await {
            Ok(inst) => break (inst, web_port),
            Err(e)
                if tries < 5
                    && e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) =>
            {
                tries += 1;
            }
            Err(e) => panic!("start: {e}"),
        }
    };
    let web = std::mem::replace(&mut inst.side.web, Box::pin(std::future::pending()));
    let task = tokio::spawn(async move {
        let _ = web.await;
    });
    for _ in 0..600 {
        if tokio::net::TcpStream::connect(("127.0.0.1", web_port)).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (inst, web_port, task)
}

/// Every drive stored, over every car.
fn drives(inst: &Instance) -> usize {
    let db = inst.side.engine.as_ref().unwrap().engine.db();
    db.car_ids().unwrap().into_iter().map(|c| db.count::<model::Drive>(c).unwrap()).sum()
}

/// The backup uploaded and checked: its id.
async fn uploaded(c: &mut Client) -> String {
    let r = c
        .request("POST", "/api/v1/imports", Some(json!({ "name": "teslamate.bck", "bytes_total": BACKUP.len() })))
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    let headers = [
        ("Content-Type", "application/offset+octet-stream".to_string()),
        ("Upload-Offset", "0".to_string()),
        ("Upload-Length", BACKUP.len().to_string()),
        ("Upload-SHA256", hex::encode(Sha256::digest(BACKUP))),
    ];
    assert_eq!(patch_bytes(c, &format!("/api/v1/imports/{id}"), BACKUP, &headers).await, 200);
    wait_for(c, &id, "ready").await;
    id
}

/// The import started with each batch of rows a second apart, still under way 1.5 s on, then the server's stop
/// (as `serve` stops on SIGTERM): it ends the import in time.
async fn started_then_stopped(mut inst: Instance, web: tokio::task::JoinHandle<()>, c: &mut Client, id: &str) {
    let im = inst.side.app.as_ref().unwrap().service::<web::resources::imports::Imports>().unwrap();
    inst.side.engine.as_ref().unwrap().engine.import_batch_pause_for_tests(1000);
    let r = c.request("POST", &format!("/api/v1/imports/{id}/start"), Some(json!({}))).await;
    assert_eq!(r.status, 200, "{}", r.text());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(c.get(&format!("/api/v1/imports/{id}")).await.json()["status"], "importing");
    assert_eq!(im.running(), 1);
    let t = std::time::Instant::now();
    inst.housekeeping.abort();
    inst.ticker.abort();
    web.abort();
    let (left, _) = inst.side.stop(site::ENGINE_STOP, IMPORTS_STOP).await;
    let took = t.elapsed();
    assert_eq!(left, 0, "the import ended");
    assert_eq!(im.running(), 0);
    assert!(took < Duration::from_secs(12), "the stop took {took:?}");
}

/// Signed in as the owner on a start after the first.
async fn signed_in(web_port: u16) -> Client {
    let mut c = Client { port: web_port, tls: crate::e2e::any_cert(), cookie: None };
    let r = c.request("POST", "/api/v1/session", Some(json!({ "name": "owner", "password": PASSWORD }))).await;
    assert_eq!(r.status, 200, "{}", r.text());
    c
}

/// A car matched `new` that a run cut by a stop made is the car a run again goes on with: one car, each row once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_car_an_import_cut_by_a_stop_made_is_the_car_its_run_again_goes_on_with() {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    Vault::create(&data, &keys, Kdf::FAST_FOR_TESTS).unwrap();
    let gate = gate::Gate::open(&data).unwrap();
    let (inst, web_port, web) = started(&data, &keys, &gate).await;
    let mut c = set_up(&keys, web_port, PASSWORD).await;
    let id = uploaded(&mut c).await;
    // the backup's made-up Model 3 to a new car, the other car left out
    let cars = c.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    let items: Vec<Value> = cars["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            let to = if x["vin_prefix"] == "5YJ3E1EA0KF" { "new" } else { "leave_out" };
            json!({ "tm_car": x["tm_car"], "match": to })
        })
        .collect();
    assert!(items.iter().any(|x| x["match"] == "new"), "{cars}");
    let r = c.request("PUT", &format!("/api/v1/imports/{id}/cars"), Some(json!({ "items": items }))).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(inst.side.engine.as_ref().unwrap().engine.db().car_ids().unwrap().len(), 0);

    // cut by the stop once it made the car and stored some of its rows
    started_then_stopped(inst, web, &mut c, &id).await;

    let (mut inst, web_port, web) = started(&data, &keys, &gate).await;
    let mut c = signed_in(web_port).await;
    let j = c.get(&format!("/api/v1/imports/{id}")).await.json();
    assert_eq!((j["status"].as_str(), j["error"]["code"].as_str()), (Some("ready"), Some("interrupted")), "{j}");
    let made = inst.side.engine.as_ref().unwrap().engine.db().car_ids().unwrap();
    assert_eq!(made.len(), 1, "the cut run made the car");

    // a run again goes on with that car: one car, each drive once
    let r = c.request("POST", &format!("/api/v1/imports/{id}/start"), Some(json!({}))).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut c, &id, "done").await;
    assert_eq!(inst.side.engine.as_ref().unwrap().engine.db().car_ids().unwrap(), made, "no second car: {done}");
    let imported = done["report"]["tables"]["drives"]["imported"].as_u64().unwrap();
    assert!(imported > 0, "{done}");
    assert_eq!(drives(&inst) as u64, imported, "each drive stored once: {done}");

    inst.housekeeping.abort();
    inst.ticker.abort();
    web.abort();
    inst.side.stop(site::ENGINE_STOP, IMPORTS_STOP).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_ends_an_import_under_way_and_the_next_start_has_it_ready_again() {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = Vault::create(&data, &keys, Kdf::FAST_FOR_TESTS).unwrap();
    // the backup's made-up Model 3 is here already (by its VIN prefix): an interrupted run again goes to the same car
    {
        let db = db::Db::open(&data, Arc::new(v), db::Options::default()).unwrap();
        db.create_car(model::Car {
            id: 0,
            name: "Here".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: Some(model::VinInfo {
                vin_prefix: "5YJ3E1EA0KF".into(),
                model: Some('3'),
                year: Some(2019),
                plant: Some('F'),
                via: 0x405,
            }),
            profile_setting: None,
            time_zone: "Europe/Amsterdam".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: 1_790_000_000_000,
            inputs: Default::default(),
        })
        .unwrap();
    }
    let gate = gate::Gate::open(&data).unwrap();
    let (inst, web_port, web) = started(&data, &keys, &gate).await;
    let mut c = set_up(&keys, web_port, PASSWORD).await;

    // the upload, its check, the other car of the backup left out
    let id = uploaded(&mut c).await;
    let cars = c.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    let items: Vec<Value> = cars["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["match"].is_null())
        .map(|x| json!({ "tm_car": x["tm_car"], "match": "leave_out" }))
        .collect();
    let r = c.request("PUT", &format!("/api/v1/imports/{id}/cars"), Some(json!({ "items": items }))).await;
    assert_eq!(r.status, 200, "{}", r.text());

    // the import, still under way when the server stops
    started_then_stopped(inst, web, &mut c, &id).await;

    // the next start: the job is ready again, with why
    let (mut inst, web_port, web) = started(&data, &keys, &gate).await;
    let mut c = signed_in(web_port).await;
    let j = c.get(&format!("/api/v1/imports/{id}")).await.json();
    assert_eq!((j["status"].as_str(), j["error"]["code"].as_str()), (Some("ready"), Some("interrupted")), "{j}");

    // a run again stores each row once: what the cut run stored is replaced
    let r = c.request("POST", &format!("/api/v1/imports/{id}/start"), Some(json!({}))).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut c, &id, "done").await;
    let imported = done["report"]["tables"]["drives"]["imported"].as_u64().unwrap();
    assert!(imported > 0, "{done}");
    assert_eq!(drives(&inst) as u64, imported, "each drive stored once: {done}");

    inst.housekeeping.abort();
    inst.ticker.abort();
    web.abort();
    inst.side.stop(site::ENGINE_STOP, IMPORTS_STOP).await;
}
