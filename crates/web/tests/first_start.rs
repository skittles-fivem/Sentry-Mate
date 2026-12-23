#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! What a server writes to its database before anyone set it up: nothing of its own, so a move or a restore into a
//! server that was started once still finds it new. The start's one-time pass over imported rows notes itself done
//! only once there is something it could have checked (a car), or once the first admin is made.

use engine::Engine;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use web::testkit::TestServer;

struct Kit {
    s: TestServer,
    db: db::Db,
    data: PathBuf,
    keys: PathBuf,
    /// How often the offline town list was asked for.
    asked: Arc<AtomicUsize>,
    _engine: Engine,
    _dir: tempfile::TempDir,
}

async fn kit(with_car: bool) -> Kit {
    kit_with(with_car, false).await
}

/// A fetcher of the offline town list that only notes it was asked (a server that may not fetch never asks it).
fn noting_fetcher(asked: Arc<AtomicUsize>) -> web::resources::geonames::GeonamesFetcher {
    web::resources::geonames::GeonamesFetcher(Arc::new(move |_, _| {
        asked.fetch_add(1, Ordering::SeqCst);
        Err("made-up: no network in tests".into())
    }))
}

/// [`kit`], optionally with the move side (its data moved away once [`mark_moved`] wrote the mark).
async fn kit_with(with_car: bool, moved: bool) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    if with_car {
        db.create_car(model::Car {
            id: 0,
            name: "Here".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: None,
            efficiency_wh_km: None,
            created_ms: 1_790_000_000_000,
            inputs: Default::default(),
        })
        .unwrap();
    }
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db.clone(), store, engine::Options::default());
    engine.start().unwrap();
    let e2 = engine.clone();
    let imports = Arc::new(web::resources::imports::Imports::new());
    // (the built-in MQTT broker too: off, and nothing of it stored, until an admin turns it on)
    let broker = Arc::new(web::resources::mqtt_broker::BrokerService::new());
    let asked = Arc::new(AtomicUsize::new(0));
    let fetcher = Arc::new(noting_fetcher(asked.clone()));
    let site =
        moved.then(|| Arc::new(web::moving::MoveSite::new(data.clone(), keys.clone(), env!("CARGO_PKG_VERSION"))));
    let s = TestServer::start_with(move |b| {
        let b = b.service(Arc::new(e2)).service(imports).service(broker).service(fetcher);
        match site {
            Some(site) => b.service(site),
            None => b,
        }
    })
    .await;
    Kit { s, db, data, keys, asked, _engine: engine, _dir: dir }
}

fn files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            if e.file_type().unwrap().is_dir() {
                todo.push(e.path());
            } else {
                out.push(e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

fn first_start() -> Vec<String> {
    moving::import::WEB_FIRST_START.iter().map(|s| s.to_string()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_no_one_set_up_writes_nothing_of_its_own_to_the_database() {
    let k = kit(false).await;
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    // the built-in MQTT broker's start reads its setting and writes none
    let broker = web::resources::mqtt_broker::spawn(k.s.app.clone());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(files(&k.data.join("db")), ["kv/names.key"], "only the key the records' names are hashed with");
    moving::import::unused_but(&k.data, &k.keys, &first_start()).unwrap();
    assert!(!engine::rehome::done_once(&k.db, "strays-v1").unwrap());
    assert!(!engine::rehome::done_once(&k.db, engine::foreign::FOREIGN_ROWS).unwrap());

    // the first admin: the pass is noted done (nothing imported before now is left to check)
    let mut admin = k.s.admin().await;
    // reading the built-in MQTT broker writes nothing either
    let r = admin.get("/api/v1/integrations/mqtt-broker").await;
    assert_eq!((r.status, r.json()["enabled"].clone()), (200, serde_json::json!(false)), "{}", r.text());
    assert!(k.db.setting("mqtt_broker").unwrap().is_none());
    // nor does car control: nothing is paired, and there is no key
    for path in ["/api/v1/settings/car-control", "/api/v1/account/car-control", "/api/v1/accounts/a1/car-control"] {
        let r = admin.get(path).await;
        assert_eq!(r.status, 200, "{path}: {}", r.text());
    }
    assert!(k.db.setting(web::control::pairing::KEY).unwrap().is_none());
    assert!(k.db.setting(web::control::settings::KEY).unwrap().is_none());
    assert!(!k.data.join(".carlink").exists() && !k.s.dir.path().join("data/.carlink").exists());
    broker.abort();
    let mut noted = false;
    for _ in 0..200 {
        noted = engine::rehome::done_once(&k.db, "strays-v1").unwrap()
            && engine::rehome::done_once(&k.db, engine::foreign::FOREIGN_ROWS).unwrap();
        if noted {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(noted, "the one-time pass is noted once the server is set up");
    assert!(moving::import::unused_but(&k.data, &k.keys, &first_start()).is_err(), "a database with a record is data");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_with_a_car_checks_its_imported_rows_once_as_before() {
    let k = kit(true).await;
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert!(engine::rehome::done_once(&k.db, "strays-v1").unwrap());
    assert!(engine::rehome::done_once(&k.db, engine::foreign::FOREIGN_ROWS).unwrap());
    assert!(moving::import::unused_but(&k.data, &k.keys, &first_start()).is_err(), "a car is data");
}

/// The geonames folder of the server's data folder (the web folder's parent).
fn geonames_of(k: &Kit) -> PathBuf {
    k.s.app.dir.parent().unwrap().join("geonames")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_no_one_set_up_never_fetches_the_town_list() {
    // no car, no admin
    let k = kit(false).await;
    assert!(!web::resources::geonames::tick(&k.s.app).await);
    assert_eq!(k.asked.load(Ordering::SeqCst), 0, "nothing asked of the network");
    assert!(!geonames_of(&k).exists(), "nothing written");
    assert_eq!(files(&k.data.join("db")), ["kv/names.key"]);
    // a car but still no admin: the same
    let k = kit(true).await;
    assert!(!web::resources::geonames::tick(&k.s.app).await);
    assert_eq!(k.asked.load(Ordering::SeqCst), 0);
    assert!(!geonames_of(&k).exists());
    let net = web::resources::geonames::network_row(&k.s.app);
    assert_eq!(net["enabled"], false, "{net}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_whose_data_moved_away_never_fetches_the_town_list() {
    let k = kit_with(true, true).await;
    let _admin = k.s.admin().await;
    mark_moved(&k);
    assert!(web::moving::data_moved(&k.s.app));
    assert!(!web::resources::geonames::tick(&k.s.app).await);
    assert_eq!(k.asked.load(Ordering::SeqCst), 0);
    assert!(!geonames_of(&k).exists());
    let st = web::resources::geonames::state(&k.s.app);
    assert_eq!((st.state, st.allowed), (web::resources::geonames::State::Idle, false));
}

/// The move's mark in the data folder: what a server whose data moved away finds.
fn mark_moved(k: &Kit) {
    let mark = k.data.join(moving::old::DIR).join("moved.sealed");
    std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
    std::fs::write(&mark, b"made-up").unwrap();
}
