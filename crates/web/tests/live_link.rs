#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A car's live link through the real router (web::testkit): made by an admin with the password again, its token
//! answered once in the whole link and kept as its SHA-256 only, one per car (a new one stops the older), turned
//! off, audited; and its token opens that car's live view on the upload port's sink (the frames kept in memory
//! only), an upload or Stream Deck token nothing. Made-up cars.

use engine::Engine;
use ingest::live::Refused;
use model::{Car, CarId, VinInfo};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use web::testkit::{ADMIN_PASSWORD, TestServer};

const BASE: &str = "/api/v1/integrations/live-links";

fn made_up_car(name: &str, serial: &str) -> Car {
    Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: Some(VinInfo {
            vin_prefix: format!("5YJY{serial}F"),
            model: Some('Y'),
            year: Some(2024),
            plant: Some('F'),
            via: 0x405,
        }),
        profile_setting: None,
        time_zone: "Europe/Amsterdam".into(),
        time_zone_typed: Some(true),
        efficiency_wh_km: None,
        created_ms: 1_790_000_000_000,
        inputs: Default::default(),
    }
}

struct Kit {
    s: TestServer,
    engine: Engine,
    cars: Vec<CarId>,
    _dir: tempfile::TempDir,
}

async fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let a = db.create_car(made_up_car("Blue", "GCEK0R")).unwrap().id;
    let b = db.create_car(made_up_car("Red", "E1EA7N")).unwrap().id;
    let engine = Engine::new(db, ingest::Store::new(data.join("can"), v), engine::Options::default());
    let ids: std::collections::HashSet<CarId> = [a, b].into_iter().collect();
    let e2 = engine.clone();
    let s = TestServer::start_with(move |bl| bl.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    Kit { s, engine, cars: vec![a, b], _dir: dir }
}

/// 0x321 with the battery inlet at `c` °C.
fn inlet(time_us: u64, c: f64) -> logfmt::Frame {
    let raw = ((c + 40.0) / 0.125) as u16;
    let mut data = [0u8; 64];
    data[0] = raw as u8;
    data[1] = (raw >> 8) as u8 & 0x03;
    logfmt::Frame { time_us, bus: 0, id: 0x321, extended: false, len: 8, data }
}

fn token_of(made: &Value) -> String {
    made["token"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cars_live_link_is_made_once_opens_its_live_view_and_is_turned_off() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let v = admin.get(BASE).await.json();
    assert_eq!(v["links"], json!([]));

    let r = admin.post(BASE, json!({ "car": "c1" })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin.post(BASE, json!({ "car": "c1", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let made = r.json();
    let token = token_of(&made);
    assert!(token.starts_with("sml_") && token.len() == 47, "{token}");
    assert_eq!(made["car"], json!({ "id": "c1", "name": "Blue" }));
    // (the test server has no upload port: no address, so no link to paste)
    assert_eq!(made["link"], "");

    // never read back; on disk only its SHA-256, sealed
    let v = admin.get(BASE).await;
    assert!(!v.text().contains(&token));
    assert_eq!(v.json()["links"][0]["car"], json!({ "id": "c1", "name": "Blue" }));
    let file = k.s.dir.path().join("data/web/live-links.sealed");
    let raw = std::fs::read(&file).unwrap();
    assert!(!raw.windows(token.len()).any(|w| w == token.as_bytes()));
    let plain = k.s.app.vault.read_file(&file, "web/live-links").unwrap().unwrap();
    let kept: Value = serde_json::from_slice(&plain).unwrap();
    assert_eq!(kept[0]["token_sha256"], json!(hex::encode(Sha256::digest(token.as_bytes()))));

    // the token opens the car's live view; its frames are kept in memory only
    let sink = web::resources::live_link::sink(&k.s.app);
    let sink2 = sink.clone();
    let t2 = token.clone();
    let opened = tokio::task::spawn_blocking(move || sink2.open(&t2)).await.unwrap().unwrap();
    assert_eq!(opened.car, "c1");
    assert!(opened.ids.iter().any(|(id, _)| *id == 0x321));
    assert_eq!(sink.open("smd_not-a-live-link"), Err(Refused::BadToken));
    let now_us = (accounts::system_clock())() * 1000;
    assert!(sink.frames(&opened.id, &[inlet(now_us, 23.5)]));
    let live = k.engine.live_can_now(k.cars[0]).unwrap();
    assert_eq!(live.sample.extra.battery_inlet_c, Some(23.5));
    assert!(k.engine.live_can_now(k.cars[1]).is_none(), "another car's view untouched");

    // a second car has a link of its own; a new link of the first stops its older one at once
    let red = admin.post(BASE, json!({ "car": "c2", "confirm_password": ADMIN_PASSWORD })).await.json();
    let newer = admin.post(BASE, json!({ "car": "c1", "confirm_password": ADMIN_PASSWORD })).await.json();
    assert_eq!(sink.open(&token), Err(Refused::BadToken));
    assert!(!sink.frames(&opened.id, &[inlet(now_us + 1_000, 24.0)]), "the older link's stream is refused");
    assert!(sink.open(&token_of(&newer)).is_ok());
    assert!(sink.open(&token_of(&red)).is_ok());
    assert_eq!(admin.get(BASE).await.json()["links"].as_array().unwrap().len(), 2);

    // off
    let r = admin.delete(&format!("{BASE}/c1"), Value::Null).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(sink.open(&token_of(&newer)), Err(Refused::BadToken));
    let r = admin.delete(&format!("{BASE}/c1"), Value::Null).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_link")));

    // audited, never with a token
    let log = admin.get("/api/v1/audit?limit=50").await;
    for t in [&token, &token_of(&newer), &token_of(&red)] {
        assert!(!log.text().contains(t.as_str()));
    }
    let acts: Vec<String> =
        log.json()["items"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap().to_string()).collect();
    assert_eq!(acts.iter().filter(|a| *a == "live-link-made").count(), 3, "{acts:?}");
    assert_eq!(acts.iter().filter(|a| *a == "live-link-off").count(), 1, "{acts:?}");
    assert!(!acts.iter().any(|a| a == "change"));
}
