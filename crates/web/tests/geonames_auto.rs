//! The offline town list fetched by the server itself (`web::resources::geonames`): on a server that is set up and
//! has a car, a missing list is downloaded in the background (here by a made-up fetcher: no network), then loaded,
//! so a charge with no address and no invoice is named by its town at once, without a restart. A failure waits
//! longer each time and writes nothing; a list already there is not fetched again; another dataset is. The car pages
//! load the list too, so a restart does not leave bare coordinates. Every town, region and value is made up.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use engine::Engine;
use model::{CarId, Charge, ChargeKind, Position, Source};
use places::geocode::Dataset;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use web::resources::geonames::{self, GeonamesFetcher, State};
use web::testkit::TestServer;

/// 2026-03-02 09:00 UTC: in the past, so the charge has ended.
const T0: u64 = 1_772_442_000_000;
const MIN: u64 = 60_000;
/// A made-up fast charger in the open, near the made-up town of Alphaville.
const LAT: f64 = 46.5;
const LON: f64 = 8.25;

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

/// What the made-up fetcher was asked for, and what it answers next (`true`: the files, `false`: an error).
#[derive(Default)]
struct Script {
    asked: Vec<Dataset>,
    answers: VecDeque<bool>,
}

struct World {
    s: TestServer,
    engine: Engine,
    car: CarId,
    script: Arc<Mutex<Script>>,
    _dir: tempfile::TempDir,
}

/// Made-up GeoNames rows (tab separated, the columns the offline list reads).
fn town_row(id: u32, name: &str, lat: f64, lon: f64, cc: &str, admin1: &str) -> String {
    format!("{id}\t{name}\t{name}\t\t{lat}\t{lon}\tP\tPPL\t{cc}\t\t{admin1}\t\t\t\t1200\t\t300\tEtc/UTC\t2024-01-01\n")
}

/// The made-up town list and region names, as the download keeps them.
fn write_list(data: &Path, dataset: Dataset) {
    let geo = data.join("geonames");
    std::fs::create_dir_all(&geo).unwrap();
    let cities = [
        town_row(1, "Alphaville", LAT + 0.01, LON, "XA", "01"),
        town_row(2, "Betatown", LAT + 1.2, LON + 1.2, "XA", "02"),
    ]
    .concat();
    std::fs::write(geo.join(dataset.txt()), cities).unwrap();
    std::fs::write(
        geo.join("admin1CodesASCII.txt"),
        "XA.01\tRegion One\tRegion One\t1\nXA.02\tRegion Two\tRegion Two\t2\n",
    )
    .unwrap();
}

fn fetcher(script: Arc<Mutex<Script>>) -> GeonamesFetcher {
    GeonamesFetcher(Arc::new(move |cfg, data| {
        let ok = {
            let mut s = script.lock().unwrap();
            s.asked.push(cfg.dataset);
            s.answers.pop_front().unwrap_or(true)
        };
        if !ok {
            return Err("cities1000.zip: the server answered HTTP 503".into());
        }
        write_list(data, cfg.dataset);
        Ok(places::geocode::DownloadReport {
            dataset: cfg.dataset,
            towns: 2,
            regions: 2,
            skipped: 0,
            zip_bytes: 0,
            txt_bytes: 0,
            folder: data.join("geonames"),
        })
    }))
}

/// A server with a made-up car and one DC charge with no place, no address and no invoice.
async fn world(answers: &[bool]) -> World {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, engine::Options { workers: 1, ..engine::Options::default() });
    engine.start().unwrap();
    let car = engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: Some("5YJ3E1EA0PF".into()),
            model: Some('3'),
            year: Some(2023),
            display_name: Some("Made-up three".into()),
        })
        .unwrap();
    db.replace_window::<Charge>(car, T0 - MIN, T0 + 60 * MIN, &[charge(car)]).unwrap();
    let script = Arc::new(Mutex::new(Script { answers: answers.iter().copied().collect(), ..Script::default() }));
    let (e2, d2, f) = (engine.clone(), db.clone(), Arc::new(fetcher(script.clone())));
    let s = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2)).service(f)).await;
    World { s, engine, car, script, _dir: dir }
}

fn charge(car: CarId) -> Charge {
    Charge {
        id: 900,
        car,
        start_ms: T0,
        end_ms: T0 + 30 * MIN,
        position: Some(Position { lat: LAT, lon: LON, ..Position::default() }),
        place: None,
        address: None,
        kind: Some(ChargeKind::Dc),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(30.0),
        energy_used_kwh: None,
        start_soc: Some(20.0),
        end_soc: Some(70.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: Some(150.0),
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        energy_spans: None,
        source: Source::Live,
        inputs: Default::default(),
        rules_version: 0,
    }
}

fn data_of(w: &World) -> PathBuf {
    w.s.app.dir.parent().unwrap().to_path_buf()
}

fn asked(w: &World) -> Vec<Dataset> {
    w.script.lock().unwrap().asked.clone()
}

async fn ok(c: &mut web::testkit::Client, path: &str) -> Value {
    let r = c.get(path).await;
    assert_eq!(r.status, 200, "{path}: {}", r.text());
    r.json()
}

fn name_of(charge: &Value) -> Value {
    charge["address"]["short"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_town_list_is_fetched_once_and_names_the_charge_at_once() {
    let w = world(&[true]).await;
    let mut admin = w.s.admin().await;
    let c = format!("c{}", w.car);
    let path = format!("/api/v1/cars/{c}/charges/900");
    // no list yet: the charge is not named (the page shows its coordinates)
    assert_eq!(name_of(&ok(&mut admin, &path).await), Value::Null);
    let st = ok(&mut admin, "/api/v1/geocode/status").await;
    assert_eq!(st["offline_data"]["present"], false, "{st}");

    assert!(geonames::tick(&w.s.app).await, "fetched");
    assert_eq!(asked(&w), [Dataset::Cities1000]);
    // named by its town on the next read: nothing stored, no restart
    let ch = ok(&mut admin, &path).await;
    assert_eq!(name_of(&ch), json!("Alphaville, Region One, XA"), "{ch}");
    let st = ok(&mut admin, "/api/v1/geocode/status").await;
    let dl = &st["offline_data"]["download"];
    assert_eq!((&st["offline_data"]["present"], &dl["state"], &dl["towns"]), (&json!(true), &json!("done"), &json!(2)));
    assert_eq!((&dl["last_error"], &dl["next_try_ms"]), (&Value::Null, &Value::Null), "{st}");
    assert_eq!(dl["last_used_ms"], json!(w.s.app.now()));
    let net = ok(&mut admin, "/api/v1/network").await;
    let row = net["outbound"].as_array().unwrap().iter().find(|r| r["purpose"] == "geonames_download").unwrap().clone();
    assert_eq!((&row["enabled"], &row["host"]), (&json!(true), &json!("download.geonames.org")), "{row}");
    assert_eq!(row["last_used_ms"], dl["last_used_ms"]);

    // there now: not fetched again
    assert!(!geonames::tick(&w.s.app).await);
    assert_eq!(asked(&w).len(), 1);
    assert_eq!(geonames::state(&w.s.app).state, State::Done);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_download_writes_nothing_and_waits_longer_each_time() {
    let w = world(&[false, false, true]).await;
    let _admin = w.s.admin().await;
    let geo = data_of(&w).join("geonames");

    assert!(geonames::tick(&w.s.app).await);
    let st = geonames::state(&w.s.app);
    assert_eq!((st.state, st.tries, st.next_try_ms), (State::Failed, 1, Some(w.s.app.now() + 60_000)));
    assert!(st.last_error.as_deref().unwrap().contains("HTTP 503"), "{st:?}");
    assert!(!geo.exists(), "nothing written");
    assert!(w.engine.offline_towns().is_none());
    // not before the wait is over
    assert!(!geonames::tick(&w.s.app).await);
    w.s.advance(59_000);
    assert!(!geonames::tick(&w.s.app).await);
    assert_eq!(asked(&w).len(), 1);

    w.s.advance(1_000);
    assert!(geonames::tick(&w.s.app).await);
    let st = geonames::state(&w.s.app);
    assert_eq!((st.state, st.tries, st.next_try_ms), (State::Failed, 2, Some(w.s.app.now() + 300_000)));
    assert!(!geo.exists());
    w.s.advance(299_999);
    assert!(!geonames::tick(&w.s.app).await);

    w.s.advance(1);
    assert!(geonames::tick(&w.s.app).await);
    let st = geonames::state(&w.s.app);
    assert_eq!((st.state, st.tries, st.next_try_ms, st.last_error), (State::Done, 0, None, None));
    assert!(geo.join("cities1000.txt").is_file() && geo.join("admin1CodesASCII.txt").is_file());
    assert!(w.engine.offline_towns().is_some(), "loaded at once");
    assert_eq!(asked(&w).len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_dataset_is_fetched_again() {
    let w = world(&[true, true]).await;
    let mut admin = w.s.admin().await;
    assert!(geonames::tick(&w.s.app).await);
    let v = ok(&mut admin, "/api/v1/settings").await["version"].as_u64().unwrap();
    let r = admin.patch("/api/v1/settings", json!({ "version": v, "geocode": { "dataset": "cities500" } })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(geonames::tick(&w.s.app).await);
    assert_eq!(asked(&w), [Dataset::Cities1000, Dataset::Cities500]);
    assert!(data_of(&w).join("geonames").join("cities500.txt").is_file());
    let st = ok(&mut admin, "/api/v1/geocode/status").await;
    assert_eq!(
        (&st["offline_data"]["present"], &st["offline_data"]["name"], &st["offline_data"]["download"]["dataset"]),
        (&json!(true), &json!("cities500"), &json!("cities500")),
        "{st}"
    );
    assert!(!geonames::tick(&w.s.app).await);
}

/// A server started with the list already there: the start's step and the car pages load it, not only the lists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_restart_the_car_pages_load_the_town_list_too() {
    // the start's step: loads it, fetches nothing, and the network row says the download is on
    let w = world(&[]).await;
    let mut admin = w.s.admin().await;
    write_list(&data_of(&w), Dataset::Cities1000);
    assert!(!geonames::tick(&w.s.app).await);
    assert!(asked(&w).is_empty());
    assert!(w.engine.offline_towns().is_some());
    let net = ok(&mut admin, "/api/v1/network").await;
    let row = net["outbound"].as_array().unwrap().iter().find(|r| r["purpose"] == "geonames_download").unwrap().clone();
    assert_eq!((&row["enabled"], &row["last_used_ms"]), (&json!(true), &Value::Null), "{row}");

    // the Overview's Now, before any list was read
    let w = world(&[]).await;
    let mut admin = w.s.admin().await;
    write_list(&data_of(&w), Dataset::Cities1000);
    let c = format!("c{}", w.car);
    ok(&mut admin, &format!("/api/v1/cars/{c}/now")).await;
    assert!(w.engine.offline_towns().is_some(), "the Now loads the list");

    // a charge's curve, before any list was read
    let w = world(&[]).await;
    let mut admin = w.s.admin().await;
    write_list(&data_of(&w), Dataset::Cities1000);
    let c = format!("c{}", w.car);
    ok(&mut admin, &format!("/api/v1/cars/{c}/charges/900/curve")).await;
    assert!(w.engine.offline_towns().is_some(), "the charge page's curve loads the list");
    let ch = ok(&mut admin, &format!("/api/v1/cars/{c}/charges/900")).await;
    assert_eq!(name_of(&ch), json!("Alphaville, Region One, XA"));
}
