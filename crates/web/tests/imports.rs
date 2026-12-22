#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! TeslaMate imports through the real router (web::testkit), over an engine with one made-up car: a made-up
//! TeslaMate backup (the import crate's fixture: two cars with fake VINs) uploaded in chunks, checked, its cars
//! matched (one to the car here by its VIN prefix, one as a new car), imported, and discarded; roles, CSRF and the
//! upload's errors.

use base64::Engine as _;
use engine::Engine;
use model::{Car, CarId, VinInfo};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use web::testkit::{Client, TestServer};

const BACKUP: &[u8] = include_bytes!("../../import/tests/fixtures/teslamate-4.4.0.sql");

struct Kit {
    s: TestServer,
    imports: Arc<web::resources::imports::Imports>,
    engine: Engine,
    car: CarId,
    _dir: tempfile::TempDir,
}

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

async fn kit() -> Kit {
    kit_with(None).await
}

/// `per_minute`: the request rate per address (the server's own when `None`).
async fn kit_with(per_minute: Option<u32>) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    // the made-up Model 3 of the backup is already here (by its VIN prefix)
    let car = db
        .create_car(Car {
            id: 0,
            name: "Here".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: Some(VinInfo {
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
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db.clone(), store, engine::Options::default());
    // started, so the charges' views (which read the drive going on) answer
    engine.start().unwrap();
    let (e2, d2) = (engine.clone(), db.clone());
    let imports = Arc::new(web::resources::imports::Imports::new());
    let i2 = imports.clone();
    let s = TestServer::start_with(move |b| {
        let b = b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2)).service(i2);
        match per_minute {
            Some(n) => b.requests_per_minute(n),
            None => b,
        }
    })
    .await;
    Kit { s, imports, engine, car: car.id, _dir: dir }
}

async fn chunk(c: &mut Client, id: &str, off: usize, bytes: &[u8], sha: Option<String>) -> web::testkit::Res {
    let sha = sha.unwrap_or_else(|| hex::encode(Sha256::digest(bytes)));
    let (o, l) = (off.to_string(), BACKUP.len().to_string());
    c.request(
        "PATCH",
        &format!("/api/v1/imports/{id}"),
        Some(bytes),
        &[
            ("Content-Type", "application/offset+octet-stream"),
            ("Upload-Offset", &o),
            ("Upload-Length", &l),
            ("Upload-SHA256", &sha),
        ],
    )
    .await
}

async fn wait_for(c: &mut Client, id: &str, status: &str) -> Value {
    for _ in 0..400 {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_check_match_import_and_discard() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;

    // admin only, CSRF on changes
    assert_eq!(watch.get("/api/v1/imports").await.status, 403);
    assert_eq!(watch.post("/api/v1/imports", json!({ "bytes_total": 10 })).await.status, 403);
    let body = serde_json::to_vec(&json!({ "bytes_total": 10 })).unwrap();
    let r = admin
        .request(
            "POST",
            "/api/v1/imports",
            Some(&body),
            &[("Content-Type", "application/json"), ("X-Sentry-Mate", "0")],
        )
        .await;
    assert_eq!((r.status, r.code()), (403, Some("csrf".into())));
    // a file's name is one line of plain text
    for name in ["made\u{0}up.sql", "made\r\nup.sql", "\u{202e}lqs.pu-edam"] {
        let r = admin.post("/api/v1/imports", json!({ "bytes_total": 10, "name": name })).await;
        assert_eq!((r.status, r.json()["error"]["fields"]["name"].as_str()), (422, Some("No control characters.")));
        let files = json!([{ "name": "a.csv", "bytes_total": 5 }, { "name": name, "bytes_total": 5 }]);
        let r = admin.post("/api/v1/imports", json!({ "files": files })).await;
        assert_eq!(r.status, 422, "{}", r.text());
        assert!(r.json()["error"]["fields"]["files.1.name"].is_string(), "{}", r.text());
    }
    let r = admin.post("/api/v1/imports", json!({})).await;
    assert_eq!((r.status, r.code()), (400, Some("bad_input".into())));
    let r = admin.post("/api/v1/imports", json!({ "bytes_total": 0 })).await;
    assert_eq!(r.status, 422);
    let r = admin.post("/api/v1/imports", json!({ "bytes_total": 5, "compression": "bzip2" })).await;
    assert_eq!(r.status, 422);

    // the upload
    let empty = admin.get("/api/v1/imports").await.json();
    assert_eq!(empty, json!({ "items": [], "next": null }));
    let r = admin.post("/api/v1/imports", json!({ "name": "teslamate.bck", "bytes_total": BACKUP.len() })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let j = r.json();
    for key in
        ["id", "name", "compression", "status", "pass", "bytes_read", "bytes_total", "uploaded_bytes", "started_ms"]
    {
        assert!(j.get(key).is_some(), "{key}: {j}");
    }
    assert_eq!((j["status"].as_str(), j["compression"].as_str()), (Some("uploading"), Some("plain")));
    let id = j["id"].as_str().unwrap().to_string();
    assert_eq!(j["upload_url"], json!(format!("/api/v1/imports/{id}")));
    assert!(j["chunk_max_bytes"].as_u64().unwrap() < 1 << 20);
    let r = admin.post("/api/v1/imports", json!({ "bytes_total": 5 })).await;
    assert_eq!((r.status, r.code()), (409, Some("import_running".into())), "one import at a time");
    let r = admin.get(&format!("/api/v1/imports/{id}/cars")).await;
    assert_eq!((r.status, r.code()), (409, Some("not_checked".into())));

    let half = BACKUP.len() / 2;
    let r = chunk(&mut admin, &id, 5, &BACKUP[..10], None).await;
    assert_eq!((r.status, r.code()), (409, Some("wrong_offset".into())));
    assert_eq!(r.json()["error"]["offset"], json!(0));
    assert_eq!(r.header("upload-offset"), Some("0"));
    let r = chunk(&mut admin, &id, 0, &BACKUP[..half], Some(hex::encode([0u8; 32]))).await;
    assert_eq!((r.status, r.code()), (422, Some("checksum_mismatch".into())));
    let r = chunk(&mut admin, &id, 0, &BACKUP[..half], None).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["uploaded_bytes"], json!(half));
    // the SHA-256 in base64 works too
    let rest = &BACKUP[half..];
    let b64 = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(rest));
    let r = chunk(&mut admin, &id, half, rest, Some(b64)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["status"], "checking");
    let r = chunk(&mut admin, &id, BACKUP.len(), b"x", None).await;
    assert_eq!((r.status, r.code()), (409, Some("not_uploading".into())));

    // the check: the cars and what they bring, nothing stored yet
    let ready = wait_for(&mut admin, &id, "ready").await;
    assert!(ready["checked_ms"].is_u64(), "{ready}");
    assert_eq!(ready["report"]["imported"], json!(false));
    assert!(ready["report"]["tables"]["drives"]["read"].as_u64().unwrap() > 0, "{ready}");
    assert_eq!(ready["cars_to_match"], json!(1), "the car here is matched at first: {ready}");
    let cars = admin.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    let csv = admin.get(&format!("/api/v1/imports/{id}/cars?format=csv")).await;
    assert!(csv.header("content-type").unwrap_or("").starts_with("text/csv"), "{}", csv.text());
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}/cars?format=xml")).await.status, 400);
    let items = cars["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 2, "{cars}");
    let three = items.iter().find(|c| c["vin_prefix"] == "5YJ3E1EA0KF").unwrap();
    let why = items.iter().find(|c| c["vin_prefix"] == "7SAYGDEE0PF").unwrap();
    let here = format!("c{}", k.car);
    assert_eq!((three["suggested"].as_str(), three["match"].as_str()), (Some(here.as_str()), Some(here.as_str())));
    assert!(why["match"].is_null() && why["suggested"].is_null(), "{why}");
    assert!(three["drives"].as_u64().unwrap() > 0, "{three}");
    for key in ["tm_car", "name", "vin_prefix", "drives", "charges", "first_ms", "last_ms", "match", "suggested"] {
        assert!(three.get(key).is_some(), "{key}: {three}");
    }
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!((r.status, r.code()), (409, Some("cars_unmatched".into())));

    // matching: a car the account doesn't know is refused, one car here takes one imported car
    let tm_why = why["tm_car"].clone();
    let r = admin
        .put(&format!("/api/v1/imports/{id}/cars"), json!({ "items": [{ "tm_car": tm_why, "match": "c99" }] }))
        .await;
    assert_eq!(r.status, 422, "{}", r.text());
    let r = admin
        .put(&format!("/api/v1/imports/{id}/cars"), json!({ "items": [{ "tm_car": tm_why, "match": here }] }))
        .await;
    assert_eq!(r.status, 422, "{}", r.text());
    let r = admin
        .put(&format!("/api/v1/imports/{id}/cars"), json!({ "items": [{ "tm_car": "999", "match": "new" }] }))
        .await;
    assert_eq!(r.status, 422, "{}", r.text());
    let r = admin
        .put(&format!("/api/v1/imports/{id}/cars"), json!({ "items": [{ "tm_car": tm_why, "match": "new" }] }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.json()["cars_to_match"], json!(0));

    // the import
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({ "currency": "eur" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["status"], "importing");
    let done = wait_for(&mut admin, &id, "done").await;
    assert_eq!(done["report"]["imported"], json!(true));
    assert!(done["report"]["tables"]["drives"]["imported"].as_u64().unwrap() > 0, "{done}");
    let per_car = done["report"]["cars"].as_array().unwrap();
    assert_eq!(per_car.len(), 2);
    assert!(per_car.iter().all(|c| c["imported"].as_u64().unwrap() > 0), "{done}");
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!((r.status, r.code()), (409, Some("not_ready".into())));
    // TeslaMate's geofences came as places, priced in the currency the import was started with: the price per kWh
    // as a plan, the price per minute (with its fee) beside a plan of none per kWh; each says when it came
    let places = admin.get("/api/v1/places?sort=name").await;
    assert_eq!(places.status, 200, "{}", places.text());
    let items = places.json()["items"].as_array().unwrap().clone();
    let named = |n: &str| items.iter().find(|p| p["name"] == n).cloned().unwrap_or_else(|| panic!("{n}: {items:?}"));
    let home = named("Home");
    assert_eq!(home["price"]["currency"], "EUR", "{home}");
    assert_eq!(home["price"]["per_kwh"], json!(0.25), "{home}");
    let sc = named("Testville Supercharger");
    assert_eq!(sc["price"]["currency"], "EUR", "{sc}");
    assert_eq!(
        (sc["price"]["per_minute"].clone(), sc["price"]["session_fee"].clone()),
        (json!(0.1), json!(1.5)),
        "{sc}"
    );
    assert!(sc["price"]["per_kwh"].is_null(), "{sc}");
    assert!(home["created_ms"].is_u64() && sc["created_ms"].is_u64(), "{items:?}");
    // TeslaMate's charge costs came in the same currency
    let mut costs = Vec::new();
    for car in engine::query::all_cars(&k.engine).unwrap() {
        let charges = admin.get(&format!("/api/v1/cars/c{car}/charges?from_ms=0&limit=100")).await;
        assert_eq!(charges.status, 200, "{}", charges.text());
        costs.extend(
            charges.json()["items"].as_array().unwrap().iter().map(|c| c["cost"].clone()).filter(|c| !c.is_null()),
        );
    }
    assert!(!costs.is_empty());
    // (a charge its backup has no cost for gets the price of its place, in the same currency)
    assert!(costs.iter().all(|c| c["currency"] == "EUR"), "{costs:?}");
    assert!(costs.iter().all(|c| c["source"] == "teslamate" || c["source"] == "tariff"), "{costs:?}");
    assert!(costs.iter().any(|c| c["source"] == "teslamate"), "{costs:?}");
    // TeslaMate's consumption factor (0.153 kWh/km) is the car's here too, which was there before its import
    let factor = || k.engine.db().car(k.car).unwrap().unwrap().efficiency_wh_km;
    assert!(factor().is_some_and(|f| (f - 153.0).abs() < 1e-6), "{:?}", factor());
    // the history is there: the car here has imported drives, and a new car was made
    let drives = admin.get(&format!("/api/v1/cars/{here}/drives?source=teslamate")).await;
    assert_eq!(drives.status, 200, "{}", drives.text());
    assert!(!drives.json()["items"].as_array().unwrap().is_empty(), "{}", drives.text());
    let all = engine::query::all_cars(&k.engine).unwrap();
    assert_eq!(all.len(), 2, "{all:?}");
    let list = admin.get("/api/v1/imports").await.json();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["items"][0]["status"], "done");
    let audit = admin.get("/api/v1/audit").await.json().to_string();
    for a in ["import-created", "import-uploaded", "import-cars", "import-started"] {
        assert!(audit.contains(a), "{a}: {audit}");
    }

    // discarding: the record goes, the history stays
    let r = watch.delete(&format!("/api/v1/imports/{id}"), json!({})).await;
    assert_eq!(r.status, 403);
    let r = admin.delete(&format!("/api/v1/imports/{id}"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["deleted"], json!(true));
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.code(), Some("no_such_import".into()));
    assert_eq!(engine::query::all_cars(&k.engine).unwrap().len(), 2);

    // a file that is not a backup fails its check
    let junk = b"hello, this is not a backup\n";
    let r = admin.post("/api/v1/imports", json!({ "name": "notes.txt", "bytes_total": junk.len() })).await;
    let id = r.json()["id"].as_str().unwrap().to_string();
    let sha = hex::encode(Sha256::digest(junk));
    let l = junk.len().to_string();
    let r = admin
        .request(
            "PATCH",
            &format!("/api/v1/imports/{id}"),
            Some(junk),
            &[("Upload-Offset", "0"), ("Upload-Length", &l), ("Upload-SHA256", &sha)],
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut failed = Value::Null;
    for _ in 0..400 {
        failed = admin.get(&format!("/api/v1/imports/{id}")).await.json();
        if failed["status"] == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(failed["status"], "failed", "{failed}");
    assert!(failed["error"]["code"].is_string() && failed["error"]["message"].is_string(), "{failed}");
    // a failed import is finished: another may start
    let r = admin.post("/api/v1/imports", json!({ "bytes_total": 3 })).await;
    assert_eq!(r.status, 201, "{}", r.text());
}

/// Uploads `bytes` as one import in chunks of `step` and waits for its check.
async fn upload(c: &mut Client, bytes: &[u8], step: usize) -> String {
    let r = c.post("/api/v1/imports", json!({ "name": "twins.sql", "bytes_total": bytes.len() })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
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

/// An upload that started fast must not slow down as it goes:
///
/// - its file is opened once, not once per chunk: opening it walks every record already stored, so a file opened per
///   chunk made each chunk cost more than the one before;
/// - its stored chunks don't use up the address's request rate: a big file sent quickly would otherwise empty the
///   bucket and go on at the rate's pace. Here the rate is 10 a minute (a bucket of 20), and 60 chunks go through
///   at once; other requests still count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_opens_its_file_once_and_its_chunks_do_not_use_up_the_rate() {
    let k = kit_with(Some(10)).await;
    let mut admin = k.s.admin().await;
    let step = BACKUP.len().div_ceil(60);
    let id = upload(&mut admin, BACKUP, step).await;
    assert_eq!(k.imports.upload_opens(), 1, "60 chunks, one open");
    let mut last = 0;
    for _ in 0..20 {
        last = admin.get(&format!("/api/v1/imports/{id}")).await.status;
    }
    assert_eq!(last, 429, "reads still count");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_imported_cars_never_go_into_one_and_chunks_take_turns() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let here = format!("c{}", k.car);

    // the same chunk sent eight times at once: one is stored, the others hear where the upload is, none fails
    let r = admin.post("/api/v1/imports", json!({ "name": "race.sql", "bytes_total": BACKUP.len() })).await;
    let id = r.json()["id"].as_str().unwrap().to_string();
    let part = &BACKUP[..BACKUP.len() / 3];
    let mut tries = Vec::new();
    for _ in 0..8 {
        let (mut c, id, part) = (admin.clone(), id.clone(), part.to_vec());
        tries.push(tokio::spawn(async move { chunk(&mut c, &id, 0, &part, None).await }));
    }
    let mut codes = Vec::new();
    for t in tries {
        let r = t.await.unwrap();
        codes.push((r.status, r.code()));
    }
    assert_eq!(codes.iter().filter(|c| c.0 == 200).count(), 1, "{codes:?}");
    assert!(codes.iter().all(|c| c.0 == 200 || *c == (409, Some("wrong_offset".into()))), "{codes:?}");
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    assert_eq!(j["uploaded_bytes"], json!(part.len()), "{j}");
    assert_eq!(admin.delete(&format!("/api/v1/imports/{id}"), json!({})).await.status, 200);

    // a backup whose two cars share the car here's VIN prefix (same model, year and plant): neither is suggested
    let twins = String::from_utf8(BACKUP.to_vec()).unwrap().replace("7SAYGDEE0PF000001", "5YJ3E1EA0KF000999");
    let id = upload(&mut admin, twins.as_bytes(), 200_000).await;
    let ready = wait_for(&mut admin, &id, "ready").await;
    assert_eq!(ready["cars_to_match"], json!(2), "{ready}");
    let cars = admin.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    let items = cars["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{cars}");
    assert!(items.iter().all(|c| c["vin_prefix"] == "5YJ3E1EA0KF"), "{cars}");
    assert!(items.iter().all(|c| c["suggested"].is_null() && c["match"].is_null()), "{cars}");
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!((r.status, r.code()), (409, Some("cars_unmatched".into())));
    // both into the car here is refused; one there and one new imports
    let (a, b) = (items[0]["tm_car"].clone(), items[1]["tm_car"].clone());
    let r = admin
        .put(
            &format!("/api/v1/imports/{id}/cars"),
            json!({ "items": [{ "tm_car": a, "match": here }, { "tm_car": b, "match": here }] }),
        )
        .await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    let r = admin
        .put(
            &format!("/api/v1/imports/{id}/cars"),
            json!({ "items": [{ "tm_car": a, "match": here }, { "tm_car": b, "match": "new" }] }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut admin, &id, "done").await;
    let matched: Vec<&str> =
        done["report"]["cars"].as_array().unwrap().iter().map(|c| c["match"].as_str().unwrap()).collect();
    assert_eq!(matched.iter().filter(|m| **m == here).count(), 1, "{done}");
    assert_eq!(engine::query::all_cars(&k.engine).unwrap().len(), 2);
    // started without a currency: the places come, their prices do not (no price without its currency)
    let places = admin.get("/api/v1/places").await.json();
    let items = places["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{places}");
    assert!(items.iter().all(|p| p["price"].is_null()), "{places}");
    // nor do the charges' costs: an amount with no currency is no cost
    let mut seen = 0;
    for car in engine::query::all_cars(&k.engine).unwrap() {
        let charges = admin.get(&format!("/api/v1/cars/c{car}/charges?from_ms=0&limit=100")).await;
        assert_eq!(charges.status, 200, "{}", charges.text());
        let charges = charges.json();
        let list = charges["items"].as_array().unwrap();
        seen += list.len();
        assert!(list.iter().all(|c| c["cost"].is_null()), "{charges}");
        assert_eq!(charges["totals"]["cost_by_currency"], json!([]), "{charges}");
    }
    assert!(seen > 0);
    // these cars have only imported history (it ends in March 2024): their last stops end with it, not today
    let before_2025 = 1_735_689_600_000_u64;
    for p in items {
        assert!(p["last_visit_ms"].as_u64().is_none_or(|t| t < before_2025), "{p}");
    }
    let sum = admin.get("/api/v1/visits/summary?cars=all&from_ms=0").await;
    assert_eq!(sum.status, 200, "{}", sum.text());
    let sum = sum.json();
    assert!(sum["visits"].as_u64().unwrap() > 0, "{sum}");
    assert!(sum["days"].as_u64().unwrap() <= 31, "{sum}");
    assert!(sum["last_ms"].as_u64().unwrap() < before_2025, "{sum}");
    let days = admin.get("/api/v1/visits/days?cars=all&from_ms=0").await.json();
    let days = days["items"].as_array().unwrap();
    assert!(!days.is_empty() && days.iter().all(|d| d["date"].as_str().unwrap() < "2025-01-01"), "{days:?}");
    let visits = admin.get("/api/v1/visits?cars=all&from_ms=0").await.json();
    let open: Vec<&Value> = visits["items"].as_array().unwrap().iter().filter(|v| v["left_ms"].is_null()).collect();
    assert!(!open.is_empty(), "{visits}");
}

/// The data moved to another server while a check runs: it stops at its next read and writes nothing more (its job
/// stays as it was saved, `checking`; a restart, or the new server, checks it again).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_under_way_when_the_data_moves_stops_and_writes_nothing() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mut big = BACKUP.to_vec();
    let pad = format!("-- {}\n", "made-up padding ".repeat(12));
    while big.len() < 24 << 20 {
        big.extend_from_slice(pad.as_bytes());
    }
    let id = upload(&mut admin, &big, web::resources::imports::CHUNK_MAX).await;
    let job = k.s.app.dir.join("imports").join(&id).join("job");
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.json()["status"], "checking");
    assert_eq!(k.imports.stop_all(), 1, "one check under way");
    let saved = std::fs::metadata(&job).unwrap().modified().unwrap();
    for _ in 0..200 {
        if k.imports.running() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(k.imports.running(), 0, "the check stopped");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(std::fs::metadata(&job).unwrap().modified().unwrap(), saved, "the job was written after the stop");
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.json()["status"], "checking");
}

/// The made-up backup uploaded and checked, its car with no match here matched `new`: ready to start.
async fn ready_to_start(c: &mut Client) -> String {
    let id = upload(c, BACKUP, 200_000).await;
    wait_for(c, &id, "ready").await;
    let cars = c.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    let open: Vec<Value> = cars["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["match"].is_null())
        .map(|x| json!({ "tm_car": x["tm_car"], "match": "new" }))
        .collect();
    let r = c.put(&format!("/api/v1/imports/{id}/cars"), json!({ "items": open })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    id
}

/// Holds the runs that end (`Imports::hold_runs_for_tests`) until dropped: a test that fails lets them go on, so
/// its runtime can end.
struct Hold(Arc<web::resources::imports::Imports>);

impl Hold {
    fn on(im: &Arc<web::resources::imports::Imports>) -> Hold {
        im.hold_runs_for_tests(true);
        Hold(im.clone())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.hold_runs_for_tests(false);
    }
}

/// Waits (up to 30 s) until `n` runs have ended their last batch and wait at `Imports::hold_runs_for_tests`.
async fn held(im: &web::resources::imports::Imports, n: u64) {
    for _ in 0..600 {
        if im.held_runs() >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the run never ended its last batch");
}

/// An import discarded while its thread still runs (here its last batch written, its end not yet) is counted as
/// running until that thread ends: a restart, a switch or a move waiting for the imports to end never starts beside
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_discarded_import_whose_thread_still_runs_counts_as_running_until_it_ends() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let id = ready_to_start(&mut admin).await;
    let hold = Hold::on(&k.imports);
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    held(&k.imports, 1).await;
    assert_eq!(k.imports.running(), 1);
    let r = admin.delete(&format!("/api/v1/imports/{id}"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(k.imports.running(), 1, "a discarded import whose thread still runs is running");
    assert_eq!(k.imports.stop_all(), 0, "nothing under way to tell");
    drop(hold);
    for _ in 0..200 {
        if k.imports.running() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(k.imports.running(), 0, "its thread ended");
}

/// Starts the ready import `id` and stops it once its run made the car of the backup's car matched `new`, then
/// forgets the jobs (as after a restart, the cut job is ready again): the car the run made.
async fn cut_once_made(k: &Kit, admin: &mut Client, id: &str) -> CarId {
    // each batch waits a second: the stop lands once the new car is made
    k.engine.import_batch_pause_for_tests(1000);
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut made = None;
    for _ in 0..600 {
        made = engine::query::all_cars(&k.engine).unwrap().into_iter().find(|c| *c != k.car);
        if made.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let made = made.expect("the run made no car");
    assert_eq!(k.imports.stop_all(), 1);
    for _ in 0..200 {
        if k.imports.running() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(k.imports.running(), 0, "the run stopped");
    k.engine.import_batch_pause_for_tests(0);
    // as after a restart: the cut job is ready again
    k.imports.forget_jobs();
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.json()["status"], "ready");
    made
}

/// The backup's car matched to the car here and its car matched `new`, `(here, new)`, as TeslaMate car numbers.
async fn here_and_new(k: &Kit, admin: &mut Client, id: &str) -> (Value, Value) {
    let cars = admin.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    let items = cars["items"].as_array().unwrap();
    let here = format!("c{}", k.car);
    let pick = |m: &str| items.iter().find(|c| c["match"] == m).unwrap()["tm_car"].clone();
    (pick(&here), pick("new"))
}

/// TeslaMate's consumption factor, which an older server gave only to a car its import made, is put with the car that
/// was here at the start, once, from the kept backup; one the car has already is never written over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_factor_an_older_server_left_out_is_taken_at_the_start() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let id = ready_to_start(&mut admin).await;
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut admin, &id, "done").await;
    let db = k.engine.db();
    let factor = || db.car(k.car).unwrap().unwrap().efficiency_wh_km;
    let set = |v: Option<f64>| {
        let mut c = db.car(k.car).unwrap().unwrap();
        c.efficiency_wh_km = v;
        db.update_car(c).unwrap();
        db.kv().delete("engine", &format!("rehome/{}", engine::importer::TESLAMATE_FACTORS)).unwrap();
    };
    set(None);
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert!(factor().is_some_and(|f| (f - 153.0).abs() < 1e-6), "{:?}", factor());
    assert!(engine::rehome::done_once(db, engine::importer::TESLAMATE_FACTORS).unwrap());
    // a car whose owner had typed a figure before that import: it stays, and TeslaMate's comes back once it is taken
    // away
    set(None);
    let path = format!("/api/v1/cars/c{}/settings", k.car);
    for (typed, pass) in [(json!(170.0), true), (Value::Null, false)] {
        let version = admin.get(&path).await.json()["version"].clone();
        let r = admin.patch(&path, json!({ "version": version, "efficiency_wh_per_km_override": typed })).await;
        assert_eq!(r.status, 200, "{}", r.text());
        if pass {
            web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
            assert_eq!(factor(), Some(170.0));
        }
    }
    assert!(factor().is_some_and(|f| (f - 153.0).abs() < 1e-6), "{:?}", factor());
    // the car's own is left as it is, by the pass and by another import of the backup
    set(Some(170.0));
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert_eq!(factor(), Some(170.0));
    let id = ready_to_start(&mut admin).await;
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut admin, &id, "done").await;
    assert_eq!(factor(), Some(170.0));
}

/// The costs of every car's imported charges that are their import's own, as `(amount, currency)`.
async fn own_costs(k: &Kit, c: &mut Client) -> Vec<(f64, String)> {
    let mut out = Vec::new();
    for car in engine::query::all_cars(&k.engine).unwrap() {
        let j = c.get(&format!("/api/v1/cars/c{car}/charges?from_ms=0&limit=100")).await.json();
        let own = j["items"].as_array().unwrap().iter().map(|x| &x["cost"]).filter(|x| x["source"] == "teslamate");
        out.extend(own.map(|x| (x["amount"].as_f64().unwrap(), x["currency"].as_str().unwrap().to_string())));
    }
    out
}

/// A backup imported without its currency (as every import from the app was) brings no cost and no place price. Told
/// it afterwards, once, the charges get the costs TeslaMate had and its places their prices, without another upload:
/// at once, or at the next start when the server stopped in between; what was saved here meanwhile stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_done_import_told_its_currency_gets_its_costs_and_place_prices() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    let id = ready_to_start(&mut admin).await;
    let at = format!("/api/v1/imports/{id}/currency");
    let r = admin.post(&at, json!({ "currency": "EUR" })).await;
    assert_eq!((r.status, r.code()), (409, Some("not_ready".into())), "{}", r.text());
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut admin, &id, "done").await;
    let said = admin.get(&at).await.json();
    assert_eq!(said, json!({ "import": id, "currency": null, "charges": 1, "working": false }));
    assert!(own_costs(&k, &mut admin).await.is_empty());
    let priced = |places: &Value, name: &str| {
        places["items"].as_array().unwrap().iter().find(|p| p["name"] == name).unwrap()["price"].clone()
    };
    let places = admin.get("/api/v1/places?sort=name").await.json();
    assert!(priced(&places, "Home").is_null() && priced(&places, "Testville Supercharger").is_null(), "{places}");

    for bad in [json!({ "currency": "euro" }), json!({ "currency": "E1R" })] {
        assert_eq!(admin.post(&at, bad).await.status, 422);
    }
    assert_eq!(admin.post(&at, json!({})).await.status, 400);
    assert_eq!(watch.get(&at).await.status, 403);
    assert_eq!(watch.post(&at, json!({ "currency": "EUR" })).await.status, 403);
    let r = admin.post(&at, json!({ "currency": "eur" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["currency"].clone(), r.json()["working"].clone()), (json!("EUR"), json!(true)));
    let mut said = Value::Null;
    for _ in 0..400 {
        said = admin.get(&at).await.json();
        if said["working"] == json!(false) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(said, json!({ "import": id, "currency": "EUR", "charges": 0, "working": false }));
    k.engine.idle().await;
    // another one is refused once it is told: the costs put in are not written over
    let r = admin.post(&at, json!({ "currency": "CHF" })).await;
    assert_eq!((r.status, r.code()), (409, Some("not_ready".into())), "{}", r.text());
    assert_eq!(own_costs(&k, &mut admin).await, vec![(12.34, "EUR".to_string())]);
    assert_eq!(admin.get(&format!("/api/v1/imports/{id}")).await.json()["currency"], "EUR");
    let places = admin.get("/api/v1/places?sort=name").await.json();
    let (home, fast) = (priced(&places, "Home"), priced(&places, "Testville Supercharger"));
    assert_eq!((home["currency"].clone(), home["per_kwh"].clone()), (json!("EUR"), json!(0.25)), "{places}");
    assert_eq!((fast["per_minute"].clone(), fast["session_fee"].clone()), (json!(0.1), json!(1.5)), "{places}");
    let audit = admin.get("/api/v1/audit").await.json();
    let told = audit["items"].as_array().unwrap().iter().find(|r| r["action"] == "import-currency").unwrap();
    assert!(told["summary"].as_str().unwrap().contains("are in EUR"), "{audit}");
}

/// A place the owner saved without a price stays without one when an import's currency is told, and a stop before the
/// costs were put in leaves them to the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_imports_currency_cut_off_by_a_stop_is_put_in_at_the_next_start() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let id = ready_to_start(&mut admin).await;
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut admin, &id, "done").await;
    let db = k.engine.db();
    let home = db.places().unwrap().into_iter().find(|p| p.name == "Home").unwrap();
    let mut extra = engine::placing::extra(db, home.id).unwrap().unwrap();
    extra.version = 1;
    engine::placing::set_extra(db, home.id, Some(&extra)).unwrap();
    // as a stop leaves the job: its currency said, its costs not in yet
    let (job, name) = (k.s.app.dir.join("imports").join(&id).join("job"), format!("web/imports/{id}/job"));
    let mut j: Value = serde_json::from_slice(&k.s.app.vault.read_file(&job, &name).unwrap().unwrap()).unwrap();
    assert!(j.get("currency").is_none() && j.get("currency_due").is_none(), "a job as an older server's: {j}");
    j["currency"] = json!("EUR");
    j["currency_due"] = json!(true);
    k.s.app.vault.write_file(&job, &name, &serde_json::to_vec(&j).unwrap()).unwrap();
    k.imports.forget_jobs();
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    k.engine.idle().await;
    let said = admin.get(&format!("/api/v1/imports/{id}/currency")).await.json();
    assert_eq!(said, json!({ "import": id, "currency": "EUR", "charges": 0, "working": false }));
    assert_eq!(own_costs(&k, &mut admin).await, vec![(12.34, "EUR".to_string())]);
    let places = db.places().unwrap();
    let price = |n: &str| places.iter().find(|p| p.name == n).unwrap().price.clone();
    assert!(price("Home").is_none(), "saved here without a price");
    assert_eq!(price("Testville Supercharger").unwrap().currency, "EUR");
}

/// A run cut by a stop after it made the car of the backup's car matched `new`: that car is the one its next run
/// goes on, so no other car of the backup may be matched to it (two backup cars never land on one car).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_car_a_cut_run_made_takes_no_other_car_of_the_backup() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let id = ready_to_start(&mut admin).await;
    let here = format!("c{}", k.car);
    let (three, _) = here_and_new(&k, &mut admin, &id).await;
    let made = cut_once_made(&k, &mut admin, &id).await;
    let r = admin
        .put(
            &format!("/api/v1/imports/{id}/cars"),
            json!({ "items": [{ "tm_car": three, "match": format!("c{made}") }] }),
        )
        .await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    // the run again goes on as matched: the car here and the car it made, no third car
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut admin, &id, "done").await;
    let mut all = engine::query::all_cars(&k.engine).unwrap();
    all.sort_unstable();
    let mut want = vec![k.car, made];
    want.sort_unstable();
    assert_eq!(all, want);
    for car in [here, format!("c{made}")] {
        let drives = admin.get(&format!("/api/v1/cars/{car}/drives?source=teslamate")).await;
        assert!(!drives.json()["items"].as_array().unwrap().is_empty(), "{car}: {}", drives.text());
    }
}

/// The car a cut run made holds some rows of the backup's car it was made for, whatever that car is matched to
/// later: left out, it still takes no other car of the backup, and it can't be matched to a second car here (its rows
/// would then be on both).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_car_a_cut_run_made_stays_claimed_when_its_backup_car_is_matched_again() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let id = ready_to_start(&mut admin).await;
    let here = format!("c{}", k.car);
    let (three, new) = here_and_new(&k, &mut admin, &id).await;
    let made = cut_once_made(&k, &mut admin, &id).await;
    let put = |items: Value| (format!("/api/v1/imports/{id}/cars"), json!({ "items": items }));
    // left out and the other car moved onto the made car at once
    let (p, b) =
        put(json!([{ "tm_car": new, "match": "leave_out" }, { "tm_car": three, "match": format!("c{made}") }]));
    let r = admin.put(&p, b).await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    // the new car moved onto a second car here
    let (p, b) = put(json!([{ "tm_car": three, "match": "leave_out" }, { "tm_car": new, "match": here }]));
    let r = admin.put(&p, b).await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    // left out first, then the other car onto the made car
    let (p, b) = put(json!([{ "tm_car": new, "match": "leave_out" }]));
    let r = admin.put(&p, b).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let (p, b) = put(json!([{ "tm_car": three, "match": format!("c{made}") }]));
    let r = admin.put(&p, b).await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    // matched to the car it made, as `new` would
    let (p, b) = put(json!([{ "tm_car": new, "match": format!("c{made}") }]));
    let r = admin.put(&p, b).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut admin, &id, "done").await;
    let mut all = engine::query::all_cars(&k.engine).unwrap();
    all.sort_unstable();
    let mut want = vec![k.car, made];
    want.sort_unstable();
    assert_eq!(all, want);
}

/// A stop that lands once a run's last batch is written (its end not yet): the run is saved `done` with its report,
/// not left as cut for the next start to make ready and run again for nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_whose_last_batch_was_written_before_a_stop_is_saved_done() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let id = ready_to_start(&mut admin).await;
    let hold = Hold::on(&k.imports);
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    held(&k.imports, 1).await;
    assert_eq!(k.imports.stop_all(), 1, "the stop lands after the last batch");
    drop(hold);
    let done = wait_for(&mut admin, &id, "done").await;
    assert_eq!(done["report"]["imported"], json!(true), "{done}");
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

/// The server killed after the last chunk was stored but before its job was saved: after the restart the file on
/// disk is whole and the job a chunk behind. The chunk sent again is `409 wrong_offset` at the end (what is on disk
/// counts), and the import goes on to its check and is ready, with no other restart to start the check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_last_chunk_stored_but_not_saved_in_its_job_is_checked_once_sent_again() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let r = admin.post("/api/v1/imports", json!({ "name": "teslamate.bck", "bytes_total": BACKUP.len() })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    let half = BACKUP.len() / 2;
    let r = chunk(&mut admin, &id, 0, &BACKUP[..half], None).await;
    assert_eq!(r.status, 200, "{}", r.text());
    k.imports.lose_next_chunk_save_for_tests();
    let r = chunk(&mut admin, &id, half, &BACKUP[half..], None).await;
    assert_eq!(r.status, 500, "{}", r.text());
    // the restart: the job read again from the disk, still at half
    k.imports.forget_jobs();
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    assert_eq!((j["status"].as_str(), j["uploaded_bytes"].as_u64()), (Some("uploading"), Some(half as u64)), "{j}");
    let r = chunk(&mut admin, &id, half, &BACKUP[half..], None).await;
    assert_eq!((r.status, r.code()), (409, Some("wrong_offset".into())), "{}", r.text());
    assert_eq!(r.json()["error"]["offset"], json!(BACKUP.len()));
    let ready = wait_for(&mut admin, &id, "ready").await;
    assert_eq!(ready["uploaded_bytes"], json!(BACKUP.len()), "{ready}");
    assert!(ready["report"]["tables"]["drives"]["read"].as_u64().unwrap() > 0, "{ready}");
}

/// A backup named in capitals (`BACKUP.SQL.GZ`, as some systems name files) is said to be gzip from its name, as a
/// lower-case one is.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_in_capitals_says_its_compression() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    for (name, word) in [("BACKUP.SQL.GZ", "gzip"), ("BACKUP.SQL.XZ", "xz"), ("BACKUP.ZIP", "zip")] {
        let r = admin.post("/api/v1/imports", json!({ "name": name, "bytes_total": 1000 })).await;
        assert_eq!(r.status, 201, "{}", r.text());
        assert_eq!(r.json()["compression"], word, "{name}: {}", r.text());
        let id = r.json()["id"].as_str().unwrap().to_string();
        admin.request("DELETE", &format!("/api/v1/imports/{id}"), None, &[]).await;
    }
}

/// An admin of some cars whose own import was cut after it made a car (one they can't see), and who matches that car
/// of the backup to one of their own cars, is told no without the made car's id: an account never learns the id of a
/// car it can't see. The admin of every car is told which car it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_car_a_cut_run_made_is_not_named_to_an_admin_who_cannot_see_it() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mut some = k.s.admin_of(&mut admin, &[k.car]).await;
    let id = ready_to_start(&mut some).await;
    let here = format!("c{}", k.car);
    let (three, new) = here_and_new(&k, &mut some, &id).await;
    let made = cut_once_made(&k, &mut some, &id).await;
    let items = json!({ "items": [{ "tm_car": three, "match": "leave_out" }, { "tm_car": new, "match": here }] });
    let path = format!("/api/v1/imports/{id}/cars");
    let r = some.put(&path, items.clone()).await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    assert!(!r.text().contains(&format!("c{made}")), "the id of a car the admin can't see: {}", r.text());
    assert!(r.text().contains("made by a stopped run"), "{}", r.text());
    let r = admin.put(&path, items).await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    assert!(r.text().contains(&format!("car c{made}")), "{}", r.text());
}

/// Waits for the import to fail: what it says.
async fn failed(c: &mut Client, id: &str) -> Value {
    for _ in 0..400 {
        let j = c.get(&format!("/api/v1/imports/{id}")).await.json();
        if j["status"] == "failed" {
            return j["error"].clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{id} never failed");
}

/// A fault in a check or an import (a panic) fails that import and nothing else: it no longer counts as running, also
/// when it was discarded meanwhile, so a restart or a move does not wait for it for good, and the next import runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fault_in_an_import_fails_it_and_holds_nothing_back() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    // in the check
    k.imports.panic_next_for_tests();
    let id = upload(&mut admin, BACKUP, 200_000).await;
    assert_eq!(failed(&mut admin, &id).await["code"], "internal_error");
    assert_eq!(k.imports.running(), 0);
    // in the import
    let id = ready_to_start(&mut admin).await;
    k.imports.panic_next_for_tests();
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(failed(&mut admin, &id).await["code"], "internal_error");
    assert_eq!(k.imports.running(), 0);
    // in one discarded while it ran
    let id = upload(&mut admin, BACKUP, 200_000).await;
    wait_for(&mut admin, &id, "ready").await;
    let before = k.imports.held_runs();
    let hold = Hold::on(&k.imports);
    k.imports.panic_next_for_tests();
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    held(&k.imports, before + 1).await;
    assert_eq!(admin.delete(&format!("/api/v1/imports/{id}"), json!({})).await.status, 200);
    assert_eq!(k.imports.running(), 1);
    drop(hold);
    for _ in 0..200 {
        if k.imports.running() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(k.imports.running(), 0, "the thread that ended still counts as running");
    // and an import goes on
    let id = upload(&mut admin, BACKUP, 200_000).await;
    wait_for(&mut admin, &id, "ready").await;
}

/// A discard waits for the chunk of any of the import's files, and none after it puts its folder back; a folder left
/// behind without its job (by an older server) goes when the jobs are read at the start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_discarded_import_leaves_no_folder_behind() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let imports = k.s.app.dir.join("imports");
    let bytes = vec![b'a'; 200_000];
    for _ in 0..12 {
        let files = json!([{ "name": "a.csv", "bytes_total": 400_000 }, { "name": "b.csv", "bytes_total": 400_000 }]);
        let r = admin.post("/api/v1/imports", json!({ "files": files })).await;
        assert_eq!(r.status, 201, "{}", r.text());
        let id = r.json()["id"].as_str().unwrap().to_string();
        let (mut c, url, part) = (admin.clone(), format!("/api/v1/imports/{id}/files/1"), bytes.clone());
        let sending = tokio::spawn(async move {
            let sha = hex::encode(Sha256::digest(&part));
            let headers = [("Upload-Offset", "0"), ("Upload-Length", "400000"), ("Upload-SHA256", sha.as_str())];
            c.request("PATCH", &url, Some(&part), &headers).await.status
        });
        assert_eq!(admin.delete(&format!("/api/v1/imports/{id}"), json!({})).await.status, 200);
        let sent = sending.await.unwrap();
        assert!(sent == 200 || sent == 404, "{sent}");
        assert!(!imports.join(&id).exists(), "the discarded import's folder is back");
    }
    // as an older server left one
    let left = imports.join("made-up-left-behind");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("backup.1"), b"made-up").unwrap();
    let kept = upload(&mut admin, BACKUP, 200_000).await;
    wait_for(&mut admin, &kept, "ready").await;
    k.imports.forget_jobs();
    let list = admin.get("/api/v1/imports").await.json();
    assert_eq!(list["items"].as_array().unwrap().len(), 1, "{list}");
    assert!(!left.exists(), "the folder of an import that is gone stays");
    assert!(imports.join(&kept).join("backup").exists());
}
