#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! TeslaFi imports through the real router (web::testkit), over an engine with one made-up car: two made-up months
//! of TeslaFi's raw data in a zip, uploaded, recognised by their header, checked (the car matched by its VIN prefix,
//! the times read in the car's time zone), imported with the source `import:teslafi`, and imported again (nothing is
//! added); TeslaFi's other lists and bad settings refused.

#[path = "../../import/tests/tf/mod.rs"]
mod tf;

use engine::Engine;
use model::{Car, CarId, VinInfo};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer};

struct Kit {
    s: TestServer,
    car: CarId,
    engine: Engine,
    imports: Arc<web::resources::imports::Imports>,
    _dir: tempfile::TempDir,
}

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

async fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(Car {
            id: 0,
            name: "Here".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: Some(VinInfo {
                vin_prefix: "5YJ3E1EA1PF".into(),
                model: Some('3'),
                year: Some(2023),
                plant: Some('F'),
                via: 0x405,
            }),
            profile_setting: None,
            time_zone: "America/New_York".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: 1_790_000_000_000,
            inputs: Default::default(),
        })
        .unwrap();
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db.clone(), store, engine::Options::default());
    engine.start().unwrap();
    let (e2, d2) = (engine.clone(), db.clone());
    let imports = Arc::new(web::resources::imports::Imports::new());
    let i2 = imports.clone();
    let s =
        TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2)).service(imports)).await;
    Kit { s, car: car.id, engine, imports: i2, _dir: dir }
}

async fn upload(c: &mut Client, name: &str, bytes: &[u8]) -> String {
    let r = c.post("/api/v1/imports", json!({ "name": name, "bytes_total": bytes.len() })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    let mut off = 0;
    while off < bytes.len() {
        let part = &bytes[off..(off + 900_000).min(bytes.len())];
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
    for _ in 0..1200 {
        let r = c.get(&format!("/api/v1/imports/{id}")).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let j = r.json();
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

fn months() -> Vec<u8> {
    let mut g = tf::Gen::new(tf::VIN1);
    let march = tf::month(&mut g, 2023, 3);
    let april = tf::month(&mut g, 2023, 4);
    let mut z = import::zip::ManagerZip::new(Vec::new());
    z.entry("TeslaFi42023.csv", april.as_bytes()).unwrap();
    z.entry("TeslaFi32023.csv", march.as_bytes()).unwrap();
    z.finish().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_months_of_teslafi_checked_imported_and_imported_again() {
    let k = kit().await;
    let car = format!("c{}", k.car);
    let mut admin = k.s.admin().await;
    let zip = months();

    let id = upload(&mut admin, "teslafi.zip", &zip).await;
    let j = wait_for(&mut admin, &id, "ready").await;
    assert_eq!(j["kind"], "teslafi", "{j}");
    assert_eq!(j["compression"], "zip");
    assert_eq!(j["cars_to_match"], json!(0), "matched by its VIN prefix: {j}");
    let rep = &j["report"];
    assert_eq!(rep["kind"], "teslafi");
    assert_eq!(rep["imported"], json!(false));
    assert_eq!(rep["files"], json!(2));
    assert_eq!(rep["found"]["drives"], json!(122), "{rep}");
    assert_eq!(rep["found"]["charges"], json!(122));
    // 2023-03-12 02:00 and 02:30 never happened in New York (the clocks went forward)
    assert_eq!(rep["rows"]["skipped"], json!({ "dst_gap": 2 }), "{rep}");
    assert_eq!(rep["rows"]["read"].as_u64().unwrap(), rep["rows"]["used"].as_u64().unwrap() + 2);
    assert_eq!(
        rep["time_zone"],
        json!({ "name": "America/New_York", "from": "car", "asked": true, "dst_repeated_rows": 0 })
    );
    assert_eq!(rep["units"]["distance"], "mi");
    assert_eq!(rep["units"]["temperature"], "c");
    assert_eq!(rep["tables"]["drives"]["imported"], json!(0));
    let first = rep["span"]["from_ms"].as_u64().unwrap();
    // 2023-03-01 00:00 in New York (EST) is 05:00 UTC
    assert_eq!(first, 1_677_646_800_000);
    let cars = admin.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    assert_eq!(cars["items"][0]["match"], json!(car), "{cars}");
    assert_eq!(cars["items"][0]["vin_prefix"], "5YJ3E1EA1PF");

    // bad settings, and settings only a TeslaFi import takes
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({ "time_zone": "Mars/Olympus" })).await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({ "distance_unit": "parsec" })).await;
    assert_eq!(r.status, 422, "{}", r.text());
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({ "temperature_unit": "kelvin" })).await;
    assert_eq!(r.status, 422, "{}", r.text());

    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({ "time_zone": "America/New_York" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut admin, &id, "done").await;
    let rep = &done["report"];
    assert_eq!(rep["imported"], json!(true), "{rep}");
    assert_eq!(rep["tables"]["drives"]["imported"], json!(122));
    assert_eq!(rep["cars"][0]["match"], json!(car));

    let d = admin.get(&format!("/api/v1/cars/{car}/drives?source=import:teslafi&limit=5")).await;
    assert_eq!(d.status, 200, "{}", d.text());
    let d = d.json();
    let one = &d["items"][0];
    assert_eq!(one["source"], "teslafi", "{one}");
    assert_eq!(one["sources"], json!([{ "kind": "import", "site": "teslafi", "label": "Imported from TeslaFi" }]));
    assert_eq!(one["source_label"], "Imported from TeslaFi");
    let tm = admin.get(&format!("/api/v1/cars/{car}/drives?source=import:teslamate")).await.json();
    assert!(tm["items"].as_array().unwrap().is_empty(), "{tm}");
    let all = admin.get(&format!("/api/v1/cars/{car}/drives?limit=5")).await.json();
    assert_eq!(all["items"].as_array().unwrap().len(), 5, "no live history: the imported drives are shown");
    let fleet = admin.get("/api/v1/cars").await.json();
    assert!(fleet.to_string().contains("Imported from TeslaFi"), "{fleet}");

    // the same files again: nothing new
    let again = upload(&mut admin, "teslafi.zip", &zip).await;
    let j = wait_for(&mut admin, &again, "ready").await;
    let rep = &j["report"];
    assert_eq!(rep["found"]["drives"], json!(0), "{rep}");
    assert_eq!(rep["rows"]["used"], json!(0));
    assert_eq!(
        rep["rows"]["skipped"]["already_imported"].as_u64().unwrap() + 2,
        rep["rows"]["read"].as_u64().unwrap(),
        "{rep}"
    );
    let r = admin.post(&format!("/api/v1/imports/{again}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut admin, &again, "done").await;
    assert_eq!(done["report"]["tables"]["drives"]["imported"], json!(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn teslafis_drive_list_and_junk_are_refused_with_why() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let drives = "Date,\"Start Time\",\"End Time\",\"Driving Time\",\"Starting Address\",\"Ending Address\",\
                  \"Kilometers Driven\",\"Drive Number\"\n2023-03-04,10:15,10:45,0:30,A,B,31,1\n";
    let id = upload(&mut admin, "drives.csv", drives.as_bytes()).await;
    let j = wait_for(&mut admin, &id, "failed").await;
    assert_eq!(j["kind"], "teslafi");
    assert_eq!(j["error"]["code"], "teslafi_summary", "{j}");
    assert!(j["error"]["message"].as_str().unwrap().contains("Download TeslaFi Data"), "{j}");
    let r = admin.delete(&format!("/api/v1/imports/{id}"), json!({})).await;
    assert_eq!(r.status, 200);
    let id = upload(&mut admin, "notes.csv", b"a,b,c\n1,2,3\n").await;
    let j = wait_for(&mut admin, &id, "failed").await;
    assert_ne!(j["kind"], "teslafi", "{j}");
}

async fn drive_starts(c: &mut Client, car: &str) -> Vec<u64> {
    let d = c.get(&format!("/api/v1/cars/{car}/drives?source=import:teslafi&limit=200")).await;
    assert_eq!(d.status, 200, "{}", d.text());
    d.json()["items"].as_array().unwrap().iter().map(|x| x["start_ms"].as_u64().unwrap()).collect()
}

/// A month with one row missing its VIN, zipped after a readme; then the same month read again in another zone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blank_vin_a_readme_first_and_a_month_read_again_in_another_zone() {
    let k = kit().await;
    let car = format!("c{}", k.car);
    let mut admin = k.s.admin().await;
    let mut g = tf::Gen::new(tf::VIN1);
    let march = tf::month(&mut g, 2023, 3);
    let mut lines: Vec<String> = march.lines().map(String::from).collect();
    let asleep = lines.iter().skip(300).position(|l| l.contains(",asleep,")).unwrap() + 300;
    lines[asleep] = lines[asleep].replace(tf::VIN1, "");
    let blanked = lines.join("\r\n");
    let mut z = import::zip::ManagerZip::new(Vec::new());
    z.entry("readme.txt", b"TeslaFi data download").unwrap();
    z.entry("TeslaFi32023.csv", blanked.as_bytes()).unwrap();
    let zip = z.finish().unwrap();

    let id = upload(&mut admin, "teslafi.zip", &zip).await;
    let j = wait_for(&mut admin, &id, "ready").await;
    assert_eq!(j["kind"], "teslafi", "the readme is passed over: {j}");
    assert_eq!(j["cars_to_match"], json!(0), "one car, matched: {j}");
    assert_eq!(j["report"]["files_skipped"], json!({ "readme.txt": "not TeslaFi's data" }));
    let cars = admin.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    assert_eq!(cars["items"].as_array().unwrap().len(), 1, "{cars}");
    assert_eq!(cars["items"][0]["match"], json!(car));
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut admin, &id, "done").await;
    assert_eq!(done["report"]["tables"]["drives"]["imported"], json!(62), "{done}");
    let ny = drive_starts(&mut admin, &car).await;
    assert_eq!(ny.len(), 62);

    // the same month, the owner saying it was Berlin's time: read again there, its earlier rows replaced
    let again = upload(&mut admin, "TeslaFi32023.csv", march.as_bytes()).await;
    let j = wait_for(&mut admin, &again, "ready").await;
    assert_eq!(j["report"]["rows"]["used"], json!(0), "in the car's zone it is all in: {j}");
    let r = admin.post(&format!("/api/v1/imports/{again}/start"), json!({ "time_zone": "Europe/Berlin" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut admin, &again, "done").await;
    let rep = &done["report"];
    assert_eq!(rep["time_zone"]["name"], "Europe/Berlin");
    assert_eq!(rep["found"]["read_again"], json!(1), "{rep}");
    assert!(rep["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("America/New_York")));
    // (2023-03-26 02:00 and 02:30 never happened in Berlin)
    assert_eq!(rep["rows"]["skipped"], json!({ "dst_gap": 2 }), "{rep}");
    assert_eq!(rep["tables"]["drives"]["imported"], json!(62));
    // 2023-03-01 00:00 in Berlin (CET) is 2023-02-28 23:00 UTC: the car's figures are this run's, not the check's
    assert_eq!(rep["span"]["from_ms"], json!(1_677_625_200_000u64));
    assert_eq!(rep["cars"][0]["first_ms"], rep["span"]["from_ms"], "{rep}");
    assert_eq!(rep["cars"][0]["last_ms"], rep["span"]["to_ms"], "{rep}");
    let berlin = drive_starts(&mut admin, &car).await;
    assert_eq!(berlin.len(), 62, "no drive at the New York times is left");
    let mut shifted: Vec<u64> = ny.iter().map(|t| t - 6 * 3_600_000).collect();
    let mut b = berlin.clone();
    shifted.sort_unstable();
    b.sort_unstable();
    // (until 12 March New York is 6 h behind Berlin)
    assert_eq!(b[..20], shifted[..20]);
}

/// One chunk of file `k` of a multi-file import.
async fn send_part(c: &mut Client, url: &str, bytes: &[u8], off: usize) -> usize {
    let part = &bytes[off..(off + 900_000).min(bytes.len())];
    let (o, l, sha) = (off.to_string(), bytes.len().to_string(), hex::encode(Sha256::digest(part)));
    let r = c
        .request("PATCH", url, Some(part), &[("Upload-Offset", &o), ("Upload-Length", &l), ("Upload-SHA256", &sha)])
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    off + part.len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_monthly_csvs_uploaded_side_by_side_are_one_import_and_a_left_out_car_leaves_the_report() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mut g = tf::Gen::new(tf::VIN1);
    let march = tf::month(&mut g, 2023, 3).into_bytes();
    let april = tf::month(&mut g, 2023, 4).into_bytes();
    let r = admin
        .post(
            "/api/v1/imports",
            json!({ "files": [
                { "name": "TeslaFi42023.csv", "bytes_total": april.len() },
                { "name": "TeslaFi32023.csv", "bytes_total": march.len() },
            ] }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let j = r.json();
    let id = j["id"].as_str().unwrap().to_string();
    assert_eq!(j["name"], "TeslaFi42023.csv and 1 more files");
    let urls: Vec<String> =
        j["files"].as_array().unwrap().iter().map(|f| f["upload_url"].as_str().unwrap().into()).collect();
    assert_eq!(urls.len(), 2);
    // the files' chunks interleaved, as a page sending them side by side does
    let (mut a, mut b) = (0, 0);
    while a < april.len() || b < march.len() {
        if a < april.len() {
            a = send_part(&mut admin, &urls[0], &april, a).await;
        }
        if b < march.len() {
            b = send_part(&mut admin, &urls[1], &march, b).await;
        }
    }
    let j = wait_for(&mut admin, &id, "ready").await;
    let rep = &j["report"];
    assert_eq!(rep["files"], json!(2), "{rep}");
    assert_eq!(rep["found"]["drives"], json!(122), "the same as the two months in one zip: {rep}");
    assert_eq!(rep["uploads"].as_array().unwrap().len(), 2, "{rep}");
    assert_eq!(rep["uploads"][1]["name"], "TeslaFi32023.csv");
    assert_eq!(rep["cars"].as_array().unwrap().len(), 1);

    let cars = admin.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    let tm = cars["items"][0]["tm_car"].clone();
    let r = admin
        .put(&format!("/api/v1/imports/{id}/cars"), json!({ "items": [{ "tm_car": tm, "match": "leave_out" }] }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    let rep = &j["report"];
    assert_eq!(rep["cars"], json!([]), "a left-out car is not in the report: {rep}");
    assert_eq!(rep["found"]["drives"], json!(0), "nor in its counts: {rep}");
    assert_eq!(rep["tables"]["drives"]["read"], json!(0), "{rep}");
    assert_eq!(rep["cars_count"], json!(0), "{rep}");
    let cars = admin.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    assert_eq!(cars["items"][0]["match"], "leave_out", "still in the matching list: {cars}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn several_files_that_are_not_all_teslafi_are_refused() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let mut g = tf::Gen::new(tf::VIN1);
    let march = tf::month(&mut g, 2023, 3).into_bytes();
    let junk = b"-- a TeslaMate backup\nCREATE TABLE x ();\n".to_vec();
    for (files, code) in [
        ([("TeslaFi32023.csv", &march), ("backup.sql", &junk)], "not_a_teslafi_export"),
        ([("backup.sql", &junk), ("TeslaFi32023.csv", &march)], "one_file_only"),
    ] {
        let body: Vec<Value> = files.iter().map(|(n, b)| json!({ "name": n, "bytes_total": b.len() })).collect();
        let j = admin.post("/api/v1/imports", json!({ "files": body })).await.json();
        let id = j["id"].as_str().unwrap().to_string();
        for (i, (_, b)) in files.iter().enumerate() {
            let url = j["files"][i]["upload_url"].as_str().unwrap().to_string();
            let mut off = 0;
            while off < b.len() {
                off = send_part(&mut admin, &url, b, off).await;
            }
        }
        let j = wait_for(&mut admin, &id, "failed").await;
        assert_eq!(j["error"]["code"], code, "{j}");
        assert_eq!(admin.request("DELETE", &format!("/api/v1/imports/{id}"), None, &[]).await.status, 200);
    }
}

/// A file's rows with the VIN, vehicle id and name replaced (made-up: an older car without its VIN).
fn retag(csv: &str, id: impl Fn(&str) -> String, name: &str) -> String {
    csv.lines()
        .enumerate()
        .map(|(i, l)| {
            if i == 0 {
                return l.to_string();
            }
            let mut f: Vec<String> = l.split(',').map(String::from).collect();
            f[33] = String::new();
            f[34] = format!("\"{name}\"");
            f[35] = id(l);
            f.join(",")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_without_a_vin_whose_odometer_jumps_wait_for_a_car_an_admin_chooses() {
    let k = kit().await;
    let car = format!("c{}", k.car);
    let mut admin = k.s.admin().await;
    // January: an older car (made-up, 90,000 mi) without its VIN, a new id each day; February: the car here
    let mut old = tf::Gen::new(tf::VIN2);
    old.odo_mi = 90_000.0;
    for d in 1..=3 {
        old.day(chrono::NaiveDate::from_ymd_opt(2023, 1, d).unwrap());
    }
    let jan = retag(&old.take_csv(), |l| format!("77{}", &l.split(',').nth(1).unwrap()[8..10]), "Old Car");
    let mut g = tf::Gen::new(tf::VIN1);
    g.day(chrono::NaiveDate::from_ymd_opt(2023, 2, 19).unwrap());
    let feb = g.take_csv();
    let mut z = import::zip::ManagerZip::new(Vec::new());
    z.entry("TeslaFi12023.csv", jan.as_bytes()).unwrap();
    z.entry("TeslaFi22023.csv", feb.as_bytes()).unwrap();
    let zip = z.finish().unwrap();

    let id = upload(&mut admin, "teslafi.zip", &zip).await;
    let j = wait_for(&mut admin, &id, "ready").await;
    assert_eq!(j["cars_to_match"], json!(0), "{j}");
    let cars = admin.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    let items = cars["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{cars}");
    let waits = items.iter().find(|c| c["needs_car"] == json!(true)).unwrap();
    assert_eq!((waits["match"].as_str(), waits["name"].as_str()), (Some("needs_car"), Some("Old Car")), "{waits}");
    assert!(waits["odometer_km"][0].as_f64().unwrap() > 140_000.0, "{waits}");
    // a car of its own is a match too; "needs_car" only for such rows
    let tm_vin = items.iter().find(|c| c["needs_car"] == json!(false)).unwrap()["tm_car"].clone();
    let r = admin
        .put(&format!("/api/v1/imports/{id}/cars"), json!({ "items": [{ "tm_car": tm_vin, "match": "needs_car" }] }))
        .await;
    assert_eq!(r.status, 422, "{}", r.text());

    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut admin, &id, "done").await;
    let holds = done["needs_car"].as_array().unwrap();
    assert_eq!(holds.len(), 1, "{done}");
    assert_eq!((holds[0]["status"].as_str(), holds[0]["drives"].as_u64()), (Some("waiting"), Some(6)), "{done}");
    let d = admin.get(&format!("/api/v1/cars/{car}/drives?limit=50")).await.json();
    assert_eq!(d["items"].as_array().unwrap().len(), 2, "only the car's own: {d}");

    // the admin gives them a new car, named as the rows are
    let hold = holds[0]["hold"].as_str().unwrap().to_string();
    let r = admin.post(&format!("/api/v1/import-holds/{hold}"), json!({ "match": "new" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let to = r.json()["move"]["to_car"].as_str().unwrap().to_string();
    assert_eq!(r.json()["move"]["drives"], json!(6));
    let d = admin.get(&format!("/api/v1/cars/{to}/drives?limit=50")).await.json();
    assert_eq!(d["items"].as_array().unwrap().len(), 6, "{d}");
    let fleet = admin.get("/api/v1/cars").await.json();
    assert!(fleet.to_string().contains("Old Car"), "{fleet}");
    let again = admin.post(&format!("/api/v1/import-holds/{hold}"), json!({ "match": "ignore" })).await;
    assert_eq!(again.status, 409, "{}", again.text());
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    assert_eq!(j["needs_car"][0]["status"], "assigned", "{j}");
    assert_eq!(j["moves"][0]["to_car"], json!(to), "{j}");
    let all = admin.get("/api/v1/import-holds").await.json();
    let csv = admin.get("/api/v1/import-holds?format=csv").await;
    assert!(csv.header("content-type").unwrap_or("").starts_with("text/csv"), "{}", csv.text());
    assert_eq!(admin.get("/api/v1/import-holds?format=xml").await.status, 400);
    assert_eq!(all["items"].as_array().unwrap().len(), 1, "{all}");
    let audit = admin.get("/api/v1/audit?limit=50").await.json();
    let moved: Vec<&Value> =
        audit["items"].as_array().unwrap().iter().filter(|r| r["action"] == "import-rows-moved").collect();
    assert_eq!(moved.len(), 1, "{audit}");
    assert!(moved[0]["summary"].as_str().unwrap().contains("Old Car"), "{}", moved[0]);
    // a watch account sees none of it
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    assert_eq!(watch.get("/api/v1/import-holds").await.status, 403);
}

/// An import whose file has two older cars (made-up, no VIN, daily ids) that wait for a car: "Old Car" (90,000 mi,
/// early January) and "Far Car" (95,000 mi, mid January), and the car here in February. Gives the import and its lots.
async fn two_waiting_lots(k: &Kit, admin: &mut Client) -> (String, Vec<String>) {
    let mut zip = import::zip::ManagerZip::new(Vec::new());
    let mut old = tf::Gen::new(tf::VIN2);
    old.odo_mi = 90_000.0;
    for d in 1..=3 {
        old.day(chrono::NaiveDate::from_ymd_opt(2023, 1, d).unwrap());
    }
    let jan = retag(&old.take_csv(), |l| format!("77{}", &l.split(',').nth(1).unwrap()[8..10]), "Old Car");
    let mut far = tf::Gen::new(tf::VIN2);
    far.odo_mi = 95_000.0;
    for d in 10..=12 {
        far.day(chrono::NaiveDate::from_ymd_opt(2023, 1, d).unwrap());
    }
    let mid = retag(&far.take_csv(), |l| format!("66{}", &l.split(',').nth(1).unwrap()[8..10]), "Far Car");
    let mut g = tf::Gen::new(tf::VIN1);
    g.day(chrono::NaiveDate::from_ymd_opt(2023, 2, 19).unwrap());
    let feb = g.take_csv();
    zip.entry("TeslaFi12023.csv", jan.as_bytes()).unwrap();
    zip.entry("TeslaFi1b2023.csv", mid.as_bytes()).unwrap();
    zip.entry("TeslaFi22023.csv", feb.as_bytes()).unwrap();
    let id = upload(admin, "teslafi.zip", &zip.finish().unwrap()).await;
    wait_for(admin, &id, "ready").await;
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(admin, &id, "done").await;
    let holds: Vec<String> =
        done["needs_car"].as_array().unwrap().iter().map(|h| h["hold"].as_str().unwrap().to_string()).collect();
    assert_eq!(holds.len(), 2, "{done}");
    let _ = k;
    (id, holds)
}

async fn moved_entries(c: &mut Client) -> Vec<Value> {
    let audit = c.get("/api/v1/audit?limit=100").await.json();
    audit["items"].as_array().unwrap().iter().filter(|r| r["action"] == "import-rows-moved").cloned().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn several_waiting_lots_go_to_one_car_at_once_or_not_at_all() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (import, holds) = two_waiting_lots(&k, &mut admin).await;
    let path = "/api/v1/import-holds";
    // nothing changes when one check fails
    let r = admin.post(path, json!({ "holds": [holds[0], "h999"], "match": "new" })).await;
    assert_eq!((r.status, r.json()["error"]["code"].clone()), (404, json!("no_such_hold")), "{}", r.text());
    let all = admin.get(path).await.json();
    assert!(all["items"].as_array().unwrap().iter().all(|h| h["status"] == "waiting"), "{all}");
    assert!(moved_entries(&mut admin).await.is_empty());
    // bad lists
    for bad in [json!([]), json!([holds[0], holds[0]]), json!([1]), json!("h1")] {
        let r = admin.post(path, json!({ "holds": bad, "match": "new" })).await;
        assert_eq!(r.status, 400, "{bad}: {}", r.text());
    }
    let r = admin.post(path, json!({ "match": "new" })).await;
    assert_eq!(r.status, 400, "{}", r.text());
    let r = admin.post(path, json!({ "holds": holds, "match": "c999999", "extra": 1 })).await;
    assert_eq!(r.status, 400, "{}", r.text());
    let r = admin.post(path, json!({ "holds": holds, "match": "c999999" })).await;
    assert_eq!(r.status, 422, "{}", r.text());
    // leaving aside and taking back: one entry each, nothing assigned
    let r = admin.post(path, json!({ "holds": holds, "match": "ignore" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["count"].clone(), r.json()["move"].clone()), (json!(2), Value::Null));
    assert!(r.json()["holds"].as_array().unwrap().iter().all(|h| h["status"] == "ignored"));
    let r = admin.post(path, json!({ "holds": holds, "match": "wait" })).await;
    assert!(r.json()["holds"].as_array().unwrap().iter().all(|h| h["status"] == "waiting"), "{}", r.text());
    // both go to one new car, named as the first lot's rows are
    let r = admin.post(path, json!({ "holds": holds, "match": "new" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let j = r.json();
    assert_eq!(j["count"], json!(2), "{j}");
    assert!(j["holds"].as_array().unwrap().iter().all(|h| h["status"] == "assigned"), "{j}");
    assert_eq!(
        (j["move"]["kind"].clone(), j["move"]["drives"].clone(), j["move"]["hold"].clone()),
        (json!("assigned"), json!(12), Value::Null)
    );
    let to = j["move"]["to_car"].as_str().unwrap().to_string();
    assert!(j["holds"].as_array().unwrap().iter().all(|h| h["to_car"] == json!(to)), "{j}");
    let d = admin.get(&format!("/api/v1/cars/{to}/drives?limit=50")).await.json();
    assert_eq!(d["items"].as_array().unwrap().len(), 12, "{d}");
    let moved = moved_entries(&mut admin).await;
    assert_eq!(moved.len(), 1, "one entry for the whole change");
    let said = moved[0]["summary"].as_str().unwrap();
    assert!(
        said.contains("12 drives")
            && said.contains("in 2 lots")
            && said.contains(j["move"]["to_name"].as_str().unwrap()),
        "{said}"
    );
    let imp = admin.get(&format!("/api/v1/imports/{import}")).await.json();
    assert_eq!(imp["moves"].as_array().unwrap().len(), 2, "{imp}");
    assert!(imp["needs_car"].as_array().unwrap().iter().all(|h| h["status"] == "assigned"), "{imp}");
    // gone already: 409, and nothing more is written
    let r = admin.post(path, json!({ "holds": holds, "match": "ignore" })).await;
    assert_eq!((r.status, r.json()["error"]["code"].clone()), (409, json!("already_assigned")), "{}", r.text());
    assert_eq!(moved_entries(&mut admin).await.len(), 1);
    // a watch account may not
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    assert_eq!(watch.post(path, json!({ "holds": holds, "match": "ignore" })).await.status, 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lot_is_suggested_the_one_car_its_odometer_fits_and_never_assigned() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (_, holds) = two_waiting_lots(&k, &mut admin).await;
    let all = admin.get("/api/v1/import-holds").await.json();
    assert!(all["items"].as_array().unwrap().iter().all(|h| h["suggest"].is_null()), "no car fits yet: {all}");
    // a car of its own whose last drive, a few days before January, ended a little below the older car's odometer
    let db = k.engine.db();
    let mut d = db.list::<model::Drive>(k.car, &db::Query::default().limit(1)).unwrap().items.remove(0);
    let old = all["items"].as_array().unwrap().iter().find(|h| h["name"] == "Old Car").unwrap().clone();
    let (lo, first) = (old["odometer_km"][0].as_f64().unwrap(), old["first_ms"].as_u64().unwrap());
    let fit = db
        .create_car(Car {
            id: 0,
            name: "Fit".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: 1_790_000_000_000,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    d.car = fit;
    d.id += 1_000_003;
    d.end_ms = first - 3 * 86_400_000;
    d.start_ms = d.end_ms - 1_800_000;
    d.start_odometer_km = Some(lo - 130.0);
    d.end_odometer_km = Some(lo - 100.0);
    db.upsert(fit, &[d.clone()]).unwrap();
    let all = admin.get("/api/v1/import-holds").await.json();
    let by = |name: &str| all["items"].as_array().unwrap().iter().find(|h| h["name"] == name).unwrap().clone();
    assert_eq!(by("Old Car")["suggest"], json!({ "car": format!("c{fit}"), "why": "odometer" }), "{all}");
    assert!(by("Far Car")["suggest"].is_null(), "{all}");
    assert!(all["items"].as_array().unwrap().iter().all(|h| h["status"] == "waiting"), "{all}");
    // an admin limited to Fit: told of Fit while it is the one car that fits
    let r = admin
        .post(
            "/api/v1/accounts",
            json!({ "name": "limited", "password": "a limited admin passphrase", "role": "admin",
                    "cars": [format!("c{fit}")], "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let mut limited = k.s.client();
    let r =
        limited.post("/api/v1/session", json!({ "name": "limited", "password": "a limited admin passphrase" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let seen = limited.get("/api/v1/import-holds").await.json();
    let old_seen = seen["items"].as_array().unwrap().iter().find(|h| h["name"] == "Old Car").unwrap().clone();
    assert_eq!(old_seen["suggest"]["car"], json!(format!("c{fit}")), "{seen}");
    // a twin it does not see fits as well: the match is unsure, for it as for everyone (never "fits Fit" because
    // the other car is hidden from it), and the twin is named nowhere
    let twin = db
        .create_car(Car {
            id: 0,
            name: "Twin".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: 1_790_000_000_000,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    d.car = twin;
    d.id += 1;
    db.upsert(twin, &[d]).unwrap();
    let all = admin.get("/api/v1/import-holds").await.json();
    assert!(all["items"].as_array().unwrap().iter().all(|h| h["suggest"].is_null()), "two cars fit: {all}");
    let seen = limited.get("/api/v1/import-holds").await.json();
    assert!(seen["items"].as_array().unwrap().iter().all(|h| h["suggest"].is_null()), "{seen}");
    // rows given to the hidden twin: that lot is not listed to the limited admin at all (its dates, odometer and
    // the twin's id are the twin's)
    let far = all["items"].as_array().unwrap().iter().find(|h| h["name"] == "Far Car").unwrap()["hold"].clone();
    let r = admin
        .post(&format!("/api/v1/import-holds/{}", far.as_str().unwrap()), json!({ "match": format!("c{twin}") }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let all = admin.get("/api/v1/import-holds").await.json();
    assert!(all.to_string().contains(&format!("\"c{twin}\"")), "the full admin sees where it went: {all}");
    let seen = limited.get("/api/v1/import-holds").await.json();
    assert!(!seen.to_string().contains(&format!("\"c{twin}\"")), "the hidden car's id is nowhere: {seen}");
    assert!(seen["items"].as_array().unwrap().iter().all(|h| h["hold"] != far), "{seen}");
    assert!(seen["items"].as_array().unwrap().iter().any(|h| h["name"] == "Old Car"), "{seen}");
    // nor can it reach that lot by its id: no such lot (not "already assigned"), alone or with one it sees, and
    // nothing changes
    let old_hold = seen["items"].as_array().unwrap().iter().find(|h| h["name"] == "Old Car").unwrap()["hold"].clone();
    let far_id = far.as_str().unwrap();
    let r = limited.post(&format!("/api/v1/import-holds/{far_id}"), json!({ "match": "wait" })).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_hold")), "{}", r.text());
    assert!(!r.text().contains(&format!("c{twin}")), "{}", r.text());
    let r = limited.post("/api/v1/import-holds", json!({ "holds": [old_hold, far], "match": "ignore" })).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_hold")), "{}", r.text());
    let after = admin.get("/api/v1/import-holds").await.json();
    let lot = |id: &Value| after["items"].as_array().unwrap().iter().find(|h| &h["hold"] == id).unwrap().clone();
    assert_eq!(
        (lot(&far)["status"].as_str(), lot(&far)["to_car"].clone()),
        (Some("assigned"), json!(format!("c{twin}")))
    );
    assert_eq!(lot(&old_hold)["status"], "waiting", "{after}");
    let _ = holds;
}

/// A made-up car (no VIN) with one drive of its own that ends `end_km` on the odometer at `end_ms` (the car here's
/// first drive, copied).
fn car_with_drive(k: &Kit, name: &str, end_ms: u64, end_km: f64) -> (CarId, model::Drive) {
    let db = k.engine.db();
    let mut d = db.list::<model::Drive>(k.car, &db::Query::default().limit(1)).unwrap().items.remove(0);
    let car = db
        .create_car(Car {
            id: 0,
            name: name.into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: 1_790_000_000_000,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    d.car = car;
    d.id += 1_000_003 + u64::from(car);
    d.end_ms = end_ms;
    d.start_ms = end_ms - 1_800_000;
    d.start_odometer_km = Some(end_km - 30.0);
    d.end_odometer_km = Some(end_km);
    db.upsert(car, std::slice::from_ref(&d)).unwrap();
    (car, d)
}

/// `suggested: true` gives the lots their suggested car only while each still fits it alone, as the list weighs it
/// for the asking admin: all or none, `409 not_suggested` naming no car, nothing moved and nothing in the audit log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn suggested_lots_go_to_their_car_only_while_it_still_fits_alone() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let path = "/api/v1/import-holds";
    let (_, _) = two_waiting_lots(&k, &mut admin).await;
    let all = admin.get(path).await.json();
    let by =
        |all: &Value, name: &str| all["items"].as_array().unwrap().iter().find(|h| h["name"] == name).unwrap().clone();
    let old = by(&all, "Old Car");
    let (lo, first) = (old["odometer_km"][0].as_f64().unwrap(), old["first_ms"].as_u64().unwrap());
    let (old, far) =
        (old["hold"].as_str().unwrap().to_string(), by(&all, "Far Car")["hold"].as_str().unwrap().to_string());
    let (fit, fd) = car_with_drive(&k, "Fit", first - 3 * 86_400_000, lo - 100.0);
    let fit_id = format!("c{fit}");
    assert_eq!(by(&admin.get(path).await.json(), "Old Car")["suggest"]["car"], json!(fit_id));
    // Far Car fits no car: the whole request is refused, nothing moves
    let r = admin.post(path, json!({ "holds": [old, far], "match": fit_id, "suggested": true })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("not_suggested")), "{}", r.text());
    let after = admin.get(path).await.json();
    assert!(after["items"].as_array().unwrap().iter().all(|h| h["status"] == "waiting"), "{after}");
    assert!(moved_entries(&mut admin).await.is_empty());
    // not a car, or not a flag
    let r = admin.post(path, json!({ "holds": [old], "match": "new", "suggested": true })).await;
    assert_eq!(r.status, 422, "{}", r.text());
    let r = admin.post(path, json!({ "holds": [old], "match": fit_id, "suggested": "yes" })).await;
    assert_eq!(r.status, 400, "{}", r.text());
    // an admin limited to Fit; a twin it does not see fits as well: not suggested, for it as for everyone, and
    // the twin is named nowhere in the answer
    let r = admin
        .post(
            "/api/v1/accounts",
            json!({ "name": "limited", "password": "a limited admin passphrase", "role": "admin",
                    "cars": [fit_id], "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let mut limited = k.s.client();
    let r =
        limited.post("/api/v1/session", json!({ "name": "limited", "password": "a limited admin passphrase" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let (twin, mut td) = car_with_drive(&k, "Twin", first - 3 * 86_400_000, lo - 100.0);
    let r = limited.post(path, json!({ "holds": [old], "match": format!("c{twin}"), "suggested": true })).await;
    assert_eq!(r.status, 422, "a car it does not see is as one that is not there: {}", r.text());
    let r = limited.post(path, json!({ "holds": [old], "match": fit_id, "suggested": true })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("not_suggested")), "{}", r.text());
    assert!(!r.text().contains(&format!("c{twin}")) && !r.text().contains("Twin"), "{}", r.text());
    let r = admin.post(path, json!({ "holds": [old], "match": fit_id, "suggested": true })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("not_suggested")), "{}", r.text());
    assert!(moved_entries(&mut admin).await.is_empty());
    // Fit's drive reads higher than the rows: only the twin fits. The limited admin may not take them into Fit
    // without `suggested` either, one lot or many (403, naming no car); every car's admin may
    let mut high = fd.clone();
    high.start_odometer_km = Some(lo + 5_000.0);
    high.end_odometer_km = Some(lo + 5_030.0);
    k.engine.db().upsert(fit, &[high]).unwrap();
    let r = limited.post(path, json!({ "holds": [old], "match": fit_id })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{}", r.text());
    assert!(!r.text().contains(&format!("c{twin}")) && !r.text().contains("Twin"), "{}", r.text());
    let r = limited.post(&format!("{path}/{old}"), json!({ "match": "new" })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{}", r.text());
    let r = limited.post(path, json!({ "holds": [old], "match": "ignore" })).await;
    assert_eq!(r.status, 200, "leaving them aside moves nothing: {}", r.text());
    let r = limited.post(path, json!({ "holds": [old], "match": "wait" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(moved_entries(&mut admin).await.is_empty());
    k.engine.db().upsert(fit, &[fd]).unwrap();
    // the twin's drive read higher than the rows: Fit alone fits again, and the limited admin gives them to it
    td.start_odometer_km = Some(lo + 5_000.0);
    td.end_odometer_km = Some(lo + 5_030.0);
    k.engine.db().upsert(twin, &[td]).unwrap();
    let r = limited.post(path, json!({ "holds": [old], "match": fit_id, "suggested": true })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["count"].clone(), r.json()["move"]["to_car"].clone()), (json!(1), json!(fit_id)));
    let moved = moved_entries(&mut admin).await;
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert!(moved[0]["summary"].as_str().unwrap().contains("in 1 lot"), "{}", moved[0]);
    // a watch account may not
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    assert_eq!(watch.post(path, json!({ "holds": [far], "match": fit_id, "suggested": true })).await.status, 403);
}

/// A lot that fails while many move stops the rest: the lots moved before it stay moved and are told (one audit
/// entry with their count, their import's lots and moves), and the answer is `500 partly_moved` with the count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lot_that_fails_part_way_leaves_the_moved_ones_told() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let path = "/api/v1/import-holds";
    let (import, holds) = two_waiting_lots(&k, &mut admin).await;
    // the second lot's rows are damaged in the store (made-up junk): it fails once the first has moved
    k.engine.db().kv().put("engine", &format!("held/{}/part/0", holds[1]), b"not a lot").unwrap();
    let r = admin.post(path, json!({ "holds": holds, "match": format!("c{}", k.car) })).await;
    assert_eq!((r.status, r.code().as_deref()), (500, Some("partly_moved")), "{}", r.text());
    assert_eq!(r.json()["error"]["count"], json!(1), "{}", r.text());
    let all = admin.get(path).await.json();
    let lot = |id: &str| all["items"].as_array().unwrap().iter().find(|h| h["hold"] == id).unwrap().clone();
    assert_eq!(
        (lot(&holds[0])["status"].as_str(), lot(&holds[1])["status"].as_str()),
        (Some("assigned"), Some("waiting"))
    );
    let moved = moved_entries(&mut admin).await;
    assert_eq!(moved.len(), 1, "the moved lot is in the audit log: {moved:?}");
    assert!(moved[0]["summary"].as_str().unwrap().contains("in 1 lot that"), "{}", moved[0]);
    let imp = admin.get(&format!("/api/v1/imports/{import}")).await.json();
    assert_eq!(imp["moves"].as_array().unwrap().len(), 1, "{imp}");
    let st: Vec<&str> = imp["needs_car"].as_array().unwrap().iter().map(|h| h["status"].as_str().unwrap()).collect();
    assert!(st.contains(&"assigned") && st.contains(&"waiting"), "{imp}");
    // the first lot failing gives no lot, but it may have put some rows on the car: told, with a count of 0
    let r = admin.post(path, json!({ "holds": [holds[1]], "match": format!("c{}", k.car) })).await;
    assert_eq!((r.status, r.code().as_deref()), (500, Some("partly_moved")), "{}", r.text());
    assert_eq!(r.json()["error"]["count"], json!(0), "{}", r.text());
    let moved = moved_entries(&mut admin).await;
    assert_eq!(moved.len(), 2, "{moved:?}");
    assert!(moved[0]["summary"].as_str().unwrap().starts_with("Gave no lot"), "{}", moved[0]);
}

/// Every lot moved, then the import they came from can't be saved: the moves are still told (one audit entry with
/// their count) and the answer is `500 partly_moved` with the count, not a bare error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_that_cant_be_saved_after_the_move_still_tells_the_moved_lots() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let path = "/api/v1/import-holds";
    let (import, holds) = two_waiting_lots(&k, &mut admin).await;
    // the import's saved job made a folder with something in it: it can't be written over
    let job = k.s.app.dir.join("imports").join(&import).join("job");
    std::fs::remove_file(&job).unwrap();
    std::fs::create_dir_all(job.join("in-the-way")).unwrap();
    let r = admin.post(path, json!({ "holds": holds, "match": format!("c{}", k.car) })).await;
    assert_eq!((r.status, r.code().as_deref()), (500, Some("partly_moved")), "{}", r.text());
    assert_eq!(r.json()["error"]["count"], json!(2), "{}", r.text());
    assert!(r.text().contains("2 lots of these went to Here and stay there"), "{}", r.text());
    let moved = moved_entries(&mut admin).await;
    assert_eq!(moved.len(), 1, "the moved lots are in the audit log: {moved:?}");
    assert!(moved[0]["summary"].as_str().unwrap().contains("in 2 lots that"), "{}", moved[0]);
    let all = admin.get(path).await.json();
    let st: Vec<&str> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|h| holds.iter().any(|id| h["hold"] == id.as_str()))
        .map(|h| h["status"].as_str().unwrap())
        .collect();
    assert_eq!(st, ["assigned", "assigned"], "{all}");
    std::fs::remove_dir_all(&job).unwrap();
}

/// Rows without a VIN matched `new` whose run was cut by a stop once it made their car: they go on that car again
/// (or are left out), never set to wait for a car nor matched to another car here (they would then be on both).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_without_a_vin_whose_cut_run_made_their_car_go_on_no_other_car() {
    let k = kit().await;
    let here = format!("c{}", k.car);
    let mut admin = k.s.admin().await;
    // January: an older car (made-up) without its VIN, a new id each day; February: the car here
    let mut old = tf::Gen::new(tf::VIN2);
    old.odo_mi = 90_000.0;
    for d in 1..=3 {
        old.day(chrono::NaiveDate::from_ymd_opt(2023, 1, d).unwrap());
    }
    let jan = retag(&old.take_csv(), |l| format!("77{}", &l.split(',').nth(1).unwrap()[8..10]), "Old Car");
    let mut g = tf::Gen::new(tf::VIN1);
    g.day(chrono::NaiveDate::from_ymd_opt(2023, 2, 19).unwrap());
    let feb = g.take_csv();
    let mut z = import::zip::ManagerZip::new(Vec::new());
    z.entry("TeslaFi12023.csv", jan.as_bytes()).unwrap();
    z.entry("TeslaFi22023.csv", feb.as_bytes()).unwrap();
    let zip = z.finish().unwrap();
    let id = upload(&mut admin, "teslafi.zip", &zip).await;
    wait_for(&mut admin, &id, "ready").await;
    let cars = admin.get(&format!("/api/v1/imports/{id}/cars")).await.json();
    let items = cars["items"].as_array().unwrap();
    let pick = |w: bool| items.iter().find(|c| c["needs_car"] == json!(w)).unwrap()["tm_car"].clone();
    let (waits, mine) = (pick(true), pick(false));
    let put = |items: Value| (format!("/api/v1/imports/{id}/cars"), json!({ "items": items }));
    let (p, b) = put(json!([{ "tm_car": waits, "match": "new" }]));
    let r = admin.put(&p, b).await;
    assert_eq!(r.status, 200, "{}", r.text());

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

    // set to wait for a car
    let (p, b) = put(json!([{ "tm_car": waits, "match": "needs_car" }]));
    let r = admin.put(&p, b).await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    // matched to the car here, the car's own rows left out
    let (p, b) = put(json!([{ "tm_car": mine, "match": "leave_out" }, { "tm_car": waits, "match": here }]));
    let r = admin.put(&p, b).await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    // matched to the car it made, as `new` would
    let (p, b) = put(json!([{ "tm_car": waits, "match": format!("c{made}") }]));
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
    let d = admin.get(&format!("/api/v1/cars/c{made}/drives?limit=50")).await.json();
    assert_eq!(d["items"].as_array().unwrap().len(), 6, "{d}");
}

/// A TeslaFi month an older server read as UTC (the car had no zone of its own then), corrected at the start by the
/// server itself: the drives move to where they were in Central daylight time (5 h on), the import's report and the
/// audit log say so, once; a TeslaFi import asked to start while the correction runs waits (`409 import_running`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_month_an_older_server_read_as_utc_is_corrected_at_the_start_once() {
    let k = kit().await;
    let car = format!("c{}", k.car);
    let mut admin = k.s.admin().await;
    let db = k.engine.db().clone();
    let set_zone = |typed: bool| {
        let mut c = db.car(k.car).unwrap().unwrap();
        c.time_zone = "UTC".into();
        c.time_zone_typed = Some(typed);
        db.update_car(c).unwrap();
    };
    // read as UTC: the car's zone then (as an older server read a car with only the default zone)
    set_zone(true);
    let mut g = tf::Gen::new(tf::VIN1);
    (g.lat, g.lon) = (40.1, -89.2);
    let july = tf::month(&mut g, 2023, 7);
    let id = upload(&mut admin, "TeslaFi72023.csv", july.as_bytes()).await;
    wait_for(&mut admin, &id, "ready").await;
    // started as the import page starts one: with the zone its check read (UTC) in the box, no sign of a choice
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({ "time_zone": "UTC" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&mut admin, &id, "done").await;
    assert_eq!(done["report"]["time_zone"]["name"], "UTC", "{}", done["report"]);
    let before = drive_starts(&mut admin, &car).await;
    assert!(!before.is_empty());
    // as an older server left it: no zone of the car's own, the stretch not saying where its zone came from
    set_zone(false);
    k.engine.teslafi_as_older_server_for_tests(k.car).unwrap();
    // (the server here had its first admin made before the import: its start-up pass found nothing then)
    k.engine.teslafi_utc_pass_again_for_tests().unwrap();

    // a TeslaFi import asked to start while the correction runs waits for it
    let again = upload(&mut admin, "TeslaFi72023.csv", july.as_bytes()).await;
    wait_for(&mut admin, &again, "ready").await;
    k.imports.repairing_for_tests(true);
    let r = admin.post(&format!("/api/v1/imports/{again}/start"), json!({})).await;
    assert_eq!((r.status, r.code()), (409, Some("import_running".into())), "{}", r.text());
    k.imports.repairing_for_tests(false);
    assert_eq!(admin.get(&format!("/api/v1/imports/{again}")).await.json()["status"], "ready");

    // a correction cut off (an error, a restart): while it stays stored, nothing writes the car's TeslaFi rows
    k.engine.teslafi_utc_fail_after(Some(0));
    assert_eq!(k.engine.teslafi_utc_repair().unwrap().failed.len(), 1);
    k.engine.teslafi_utc_fail_after(None);
    let d = admin.get(&format!("/api/v1/cars/{car}/drives?source=import:teslafi&limit=1")).await.json();
    let drive = d["items"][0]["id"].as_str().unwrap().to_string();
    let busy = |r: &web::testkit::Res| (r.status, r.code());
    let r = admin.put(&format!("/api/v1/cars/{car}/drives/{drive}/purpose"), json!({ "purpose": "business" })).await;
    assert_eq!(busy(&r), (409, Some("import_running".into())), "a purpose: {}", r.text());
    let r = admin.post(&format!("/api/v1/cars/{car}/repair"), json!({ "table": "drives" })).await;
    assert_eq!(busy(&r), (409, Some("import_running".into())), "a repair of its drives table: {}", r.text());
    let r = admin.post(&format!("/api/v1/imports/{again}/start"), json!({})).await;
    assert_eq!(busy(&r), (409, Some("import_running".into())), "an import into the car: {}", r.text());

    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    let after = drive_starts(&mut admin, &car).await;
    assert_eq!(after.len(), before.len());
    let mut moved: Vec<u64> = before.iter().map(|t| t + 5 * 3_600_000).collect();
    let mut after_sorted = after.clone();
    moved.sort_unstable();
    after_sorted.sort_unstable();
    assert_eq!(after_sorted, moved, "every drive 5 h on (Central daylight time)");
    let j = admin.get(&format!("/api/v1/imports/{id}")).await.json();
    let rep = &j["report"];
    assert_eq!(rep["time_zone"]["name"], "America/Chicago", "{rep}");
    assert_eq!(rep["time_zone"]["from"], "repair");
    assert_eq!(rep["time_zone_corrected"]["from"], "UTC");
    assert_eq!(rep["time_zone_corrected"]["to"], "America/Chicago");
    assert_eq!(rep["time_zone_corrected"]["drives"].as_u64(), Some(before.len() as u64));
    assert_eq!(rep["time_zone_corrected"]["cars"], json!([car]));
    // the rebuild of what is built from the rows is noted owed until one ended done (a crash before asks again)
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while k.engine.teslafi_utc_done(k.car).unwrap().unwrap().rebuild_owed {
        assert!(std::time::Instant::now() < until, "the rebuild after the correction never ended done");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(rep["time_zone_corrected"]["gaps"], json!([]));
    // the times it reports dated again with the rows
    let span = &done["report"]["span"];
    let (from, to) = (span["from_ms"].as_u64().unwrap(), span["to_ms"].as_u64().unwrap());
    assert_eq!(rep["span"], json!({ "from_ms": from + 5 * 3_600_000, "to_ms": to + 5 * 3_600_000 }), "{rep}");
    // the owner's purpose on a drive moved is taken again
    let d = admin.get(&format!("/api/v1/cars/{car}/drives?source=import:teslafi&limit=1")).await.json();
    let drive = d["items"][0]["id"].as_str().unwrap().to_string();
    let r = admin.put(&format!("/api/v1/cars/{car}/drives/{drive}/purpose"), json!({ "purpose": "business" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let corrected = |a: &Value| -> Vec<Value> {
        a["items"].as_array().unwrap().iter().filter(|r| r["action"] == "import-times-corrected").cloned().collect()
    };
    let audit = admin.get("/api/v1/audit?limit=50").await.json();
    let entries = corrected(&audit);
    assert_eq!(entries.len(), 1, "{audit}");
    let said = entries[0]["summary"].as_str().unwrap();
    assert!(said.contains("America/Chicago") && said.contains("TeslaFi72023.csv"), "{said}");

    // the next start: nothing again
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert_eq!(drive_starts(&mut admin, &car).await, after);
    assert_eq!(corrected(&admin.get("/api/v1/audit?limit=50").await.json()).len(), 1);
}

/// March (a short drive on the 31st, then one over the month's end) and April, with another software version from
/// April on.
fn march_and_april() -> (String, String) {
    let mut g = tf::Gen::new(tf::VIN1);
    let at = |t: &str| tf::local(&format!("2023-{t}:00"));
    g.poll(at("03-31 20:00"), tf::Doing::Parked);
    for m in 10..20 {
        g.poll(at(&format!("03-31 20:{m}")), tf::Doing::Drive(30.0));
    }
    for h in 21..24 {
        g.poll(at(&format!("03-31 {h}:00")), tf::Doing::Parked);
    }
    for m in 50..60 {
        g.poll(at(&format!("03-31 23:{m}")), tf::Doing::Drive(30.0));
    }
    let march = g.take_csv();
    g.version = "2023.6.9 9f3e2d1b".into();
    for m in 0..10 {
        g.poll(at(&format!("04-01 00:{m:02}")), tf::Doing::Drive(30.0));
    }
    g.poll(at("04-01 00:15"), tf::Doing::Parked);
    (march, g.take_csv())
}

async fn import_month(admin: &mut Client, name: &str, csv: &str) {
    let id = upload(admin, name, csv.as_bytes()).await;
    wait_for(admin, &id, "ready").await;
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(admin, &id, "done").await;
}

/// The car's drives, states and updates, and how many TeslaFi stretches it remembers.
fn kept(k: &Kit) -> (Vec<model::Drive>, Vec<db::StateRow>, Vec<db::UpdateRow>, usize) {
    let (db, q) = (k.engine.db(), db::Query::default().oldest_first());
    let state = engine::importer::import_state(db, k.car).unwrap().unwrap();
    (
        db.list(k.car, &q).unwrap().items,
        db.list(k.car, &q).unwrap().items,
        db.list(k.car, &q).unwrap().items,
        state.teslafi.map_or(0, |t| t.pieces.len()),
    )
}

/// A month an older server forgot (a TeslaMate import beside it wrote back the import state from before it) is
/// remembered again at the start by itself: the drive over the month's end is one, the update between the months is
/// listed, and nothing is stored twice, however often it runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_month_an_older_server_forgot_is_remembered_again_at_the_start() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (march, april) = march_and_april();
    import_month(&mut admin, "TeslaFi32023.csv", &march).await;
    let after_march = engine::importer::import_state(k.engine.db(), k.car).unwrap().unwrap().teslafi;
    assert_eq!(after_march.map(|t| t.pieces.len()), Some(1));
    engine::importer::teslafi_state_lost_for_tests(&k.engine, k.car, None).unwrap();
    import_month(&mut admin, "TeslaFi42023.csv", &april).await;
    let (halves, _, updates, months) = kept(&k);
    assert_eq!((halves.len(), updates.len(), months), (3, 0, 1), "the drive over the month's end is in two");

    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    let now = kept(&k);
    let (drives, states, updates, months) = &now;
    assert_eq!((drives.len(), updates.len(), *months), (2, 1, 2), "{drives:?}");
    assert_eq!((drives[1].start_ms, drives[1].end_ms), (halves[1].start_ms, halves[2].end_ms), "not one whole drive");
    assert!(states.windows(2).all(|w| w[0].span.end_ms <= w[1].span.start_ms), "states over each other: {states:?}");
    assert!(engine::rehome::done_once(k.engine.db(), engine::importer::TESLAFI_STRETCHES).unwrap());
    assert!(!k.imports.repairing());

    // looked for again (a restart before it was noted done): nothing more
    k.engine.db().kv().delete("engine", &format!("rehome/{}", engine::importer::TESLAFI_STRETCHES)).unwrap();
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert_eq!(kept(&k), now);
    // and the month imported again brings nothing
    import_month(&mut admin, "TeslaFi32023.csv", &march).await;
    assert_eq!(kept(&k), now);
}

/// The update between two months an older server took away (a month read again in other units) or left with the start
/// it had before a month came between: put back at the start from what the car's import state keeps, once, and never
/// where the car's rows of those months are gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_update_between_months_an_older_server_lost_is_put_back_at_the_start() {
    use engine::importer::TESLAFI_UPDATES;
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (march, april) = march_and_april();
    import_month(&mut admin, "TeslaFi32023.csv", &march).await;
    import_month(&mut admin, "TeslaFi42023.csv", &april).await;
    let now = kept(&k);
    assert_eq!((now.2.len(), now.3), (1, 2));
    let db = k.engine.db();
    let again = || db.kv().delete("engine", &format!("rehome/{TESLAFI_UPDATES}")).unwrap();
    let update = now.2[0].clone();
    // lost
    db.delete::<db::UpdateRow>(k.car, &[update.id]).unwrap();
    again();
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert_eq!(kept(&k), now);
    assert!(engine::rehome::done_once(db, TESLAFI_UPDATES).unwrap());
    assert!(!k.imports.repairing());
    // an old start
    let mut old = update.clone();
    old.update.start_ms -= 3_600_000;
    db.upsert(k.car, &[old]).unwrap();
    again();
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert_eq!(kept(&k), now);
    // the months' rows moved off the car: their update is not its own any more
    db.delete_imported_window(k.car, model::Source::Teslafi, 1_680_000_000_000, 1_681_000_000_000).unwrap();
    again();
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert!(kept(&k).2.is_empty());
}

/// Waits until the car's import state remembers `n` TeslaFi stretches and nothing holds imports back.
async fn remembers(k: &Kit, n: usize) {
    for _ in 0..600 {
        if kept(k).3 == n && !k.imports.repairing() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{} stretches remembered, not {n}", kept(k).3);
}

/// Rows that waited for a car and were given this one are its own from then on: their months are remembered (one an
/// older server gave it, at the next start), and a repair of its drives table finds them in the kept upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lot_given_a_car_is_remembered_and_put_back_by_a_repair() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (_, holds) = two_waiting_lots(&k, &mut admin).await;
    let car = k.car;
    assert_eq!(kept(&k).3, 1, "the car's own month");
    let without = engine::importer::import_state(k.engine.db(), car).unwrap().unwrap().teslafi;
    let r = admin.post(&format!("/api/v1/import-holds/{}", holds[0]), json!({ "match": format!("c{car}") })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    remembers(&k, 2).await;
    let now = kept(&k);
    assert_eq!(now.0.len(), 8, "its own two drives and the lot's six");

    // what a repair of the drives table finds: every drive of the car, none of the lot that still waits
    let sorted = |mut d: Vec<model::Drive>| {
        d.sort_by_key(|d| d.id);
        d
    };
    let replay = web::resources::imports::replay(&k.s.app);
    let e = k.engine.clone();
    let got = tokio::task::spawn_blocking(move || replay.drives(&e, car).unwrap()).await.unwrap();
    assert_eq!(sorted(got.drives), sorted(now.0.clone()));
    assert!(got.gone.is_empty() && got.held_out.is_empty(), "{:?} {:?}", got.gone, got.held_out);

    // as an older server left it: the rows on the car, their months not known; the next start finds them
    engine::importer::teslafi_state_lost_for_tests(&k.engine, car, without).unwrap();
    assert_eq!(kept(&k).3, 1);
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    let again = kept(&k);
    assert_eq!((again.0, again.3), (now.0, 2));
    assert!(engine::rehome::done_once(k.engine.db(), engine::importer::TESLAFI_STRETCHES).unwrap());

    // the other lot, given with others at once
    let r = admin.post("/api/v1/import-holds", json!({ "holds": [holds[1]], "match": format!("c{car}") })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    remembers(&k, 3).await;
    assert_eq!(kept(&k).0.len(), 14);
}

/// A forgotten month some rows of which were taken away since is left as it is: its files would bring them back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forgotten_month_with_rows_taken_away_is_left_as_it_is() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let (march, _) = march_and_april();
    import_month(&mut admin, "TeslaFi32023.csv", &march).await;
    let (drives, ..) = kept(&k);
    assert_eq!(drives.len(), 2);
    k.engine.db().delete::<model::Drive>(k.car, &[drives[0].id]).unwrap();
    engine::importer::teslafi_state_lost_for_tests(&k.engine, k.car, None).unwrap();
    let before = kept(&k);
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert_eq!(kept(&k), before);
    assert!(engine::rehome::done_once(k.engine.db(), engine::importer::TESLAFI_STRETCHES).unwrap());
}

/// Three days at two months' ends: the car asleep at the end of each, awake in the morning. `asleep`: the last file
/// begins with the car still asleep.
fn three_files(asleep: bool) -> [String; 3] {
    let mut g = tf::Gen::new(tf::VIN1);
    let at = |t: &str| tf::local(&format!("2023-{t}:00"));
    let day = |g: &mut tf::Gen, d: &str, still: bool| {
        if still {
            g.poll(at(&format!("{d} 00:00")), tf::Doing::Asleep);
        }
        g.poll(at(&format!("{d} 08:00")), tf::Doing::Parked);
        for m in 10..20 {
            g.poll(at(&format!("{d} 08:{m}")), tf::Doing::Drive(30.0));
        }
        g.poll(at(&format!("{d} 08:30")), tf::Doing::Parked);
        for h in 22..24 {
            g.poll(at(&format!("{d} {h}:00")), tf::Doing::Asleep);
        }
        g.take_csv()
    };
    [day(&mut g, "03-31", false), day(&mut g, "04-30", false), day(&mut g, "05-01", asleep)]
}

/// The month after a forgotten one, imported meanwhile, let the sleep at the end of the month before it run over the
/// whole forgotten month: once that is remembered again, the car holds what the three imported in order give, no
/// state of the forgotten month taken away.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sleep_that_ran_over_a_forgotten_month_ends_where_that_month_begins() {
    for asleep in [true, false] {
        let files = three_files(asleep);
        let names = ["TeslaFi32023.csv", "TeslaFi42023.csv", "TeslaFi52023.csv"];
        let right = kit().await;
        let mut admin = right.s.admin().await;
        for (name, csv) in names.iter().zip(&files) {
            import_month(&mut admin, name, csv).await;
        }
        let want = kept(&right);
        let over = |s: &[db::StateRow]| s.windows(2).any(|w| w[0].span.end_ms > w[1].span.start_ms);
        assert!(!over(&want.1), "{:?}", want.1);

        let k = kit().await;
        let mut admin = k.s.admin().await;
        import_month(&mut admin, names[0], &files[0]).await;
        let march = engine::importer::import_state(k.engine.db(), k.car).unwrap().unwrap().teslafi;
        import_month(&mut admin, names[1], &files[1]).await;
        engine::importer::teslafi_state_lost_for_tests(&k.engine, k.car, march).unwrap();
        import_month(&mut admin, names[2], &files[2]).await;
        assert!(over(&kept(&k).1), "the sleep at the end of March does not run over April");
        web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
        assert_eq!(kept(&k), want, "asleep at the start of May: {asleep}");
    }
}

/// A made-up charge of another car on the kit's, two months before the files' first day, that reads far above them.
fn another_cars_charge(k: &Kit) -> model::Charge {
    let start_ms = 1_672_920_000_000;
    let c = model::Charge {
        id: engine::importer::imported_id_of(model::Source::Teslafi, k.car, 1_672_920_000),
        car: k.car,
        start_ms,
        end_ms: start_ms + 2 * 3_600_000,
        position: Some(model::Position {
            t_ms: start_ms,
            lat: 10.0,
            lon: -30.0,
            odometer_km: Some(64_000.0),
            ..Default::default()
        }),
        place: None,
        address: None,
        kind: Some(model::ChargeKind::Ac),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(15.0),
        energy_used_kwh: None,
        energy_spans: None,
        start_soc: Some(50.0),
        end_soc: Some(70.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: Some(7.0),
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source: model::Source::Teslafi,
        inputs: Default::default(),
        rules_version: 0,
    };
    k.engine.db().upsert(k.car, std::slice::from_ref(&c)).unwrap();
    c
}

/// A single charge that the car's own later odometer shows to be another car's is set aside at the end of the import
/// that brings what tells it, and at the start for what an older version left: seen in the waiting lots and the audit
/// log, given back it stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_cars_charge_is_set_aside_after_an_import_and_at_the_start() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let db = k.engine.db();
    let done = || engine::rehome::done_once(db, engine::foreign::FOREIGN_ROWS).unwrap();
    let charges = || {
        let q = db::Query::default().oldest_first().limit(500);
        db.list::<model::Charge>(k.car, &q).unwrap().items
    };
    // nothing of the car's own to tell it by yet: it stays
    let theirs = another_cars_charge(&k);
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert!(done());
    assert_eq!(charges().len(), 1);

    let id = upload(&mut admin, "teslafi.zip", &months()).await;
    wait_for(&mut admin, &id, "ready").await;
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut admin, &id, "done").await;
    let own = charges();
    assert!(own.len() > 100 && own.iter().all(|c| c.id != theirs.id), "{}", own.len());
    assert!(done(), "every car is looked at again");
    let moved = moved_entries(&mut admin).await;
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert!(moved[0]["summary"].as_str().unwrap().contains("their odometer reads above"), "{}", moved[0]);
    let lots = admin.get("/api/v1/import-holds").await.json();
    let lots = lots["items"].as_array().unwrap();
    assert_eq!(lots.len(), 1, "{lots:?}");
    assert_eq!((lots[0]["status"].clone(), lots[0]["why"].clone()), (json!("waiting"), json!("odometer")));

    // left on the car by an older version, which had not looked: the start sets it aside, in the lot it is in already
    another_cars_charge(&k);
    db.kv().delete("engine", &format!("rehome/{}", engine::foreign::FOREIGN_ROWS)).unwrap();
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert!(done());
    assert!(charges().iter().map(|c| c.id).eq(own.iter().map(|c| c.id)));
    assert_eq!(engine::rehome::held_all(db).unwrap().len(), 1);

    // given back to the car, it stays there
    let lot = lots[0]["hold"].as_str().unwrap();
    engine::rehome::assign(&k.engine, lot, k.car).unwrap();
    db.kv().delete("engine", &format!("rehome/{}", engine::foreign::FOREIGN_ROWS)).unwrap();
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    assert!(done());
    assert_eq!(charges().len(), own.len() + 1);
}

/// Another car's charge set aside at the start, and given back by an admin: no logged history of the car is made again
/// for it, so what it logged stays there with what was typed on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn setting_rows_aside_and_giving_them_a_car_leave_the_logged_history_as_it_is() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let id = upload(&mut admin, "teslafi.zip", &months()).await;
    wait_for(&mut admin, &id, "ready").await;
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut admin, &id, "done").await;
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    k.engine.idle().await;
    let db = k.engine.db();

    // (a logged charge half a year later; no log is behind it: a rebuild in place would take it away for good)
    let theirs = another_cars_charge(&k);
    let start_ms = theirs.start_ms + 210 * 86_400_000;
    let logged = model::Charge {
        id: 77,
        start_ms,
        end_ms: start_ms + 3_600_000,
        position: None,
        source: model::Source::Live,
        ..theirs.clone()
    };
    db.upsert(k.car, std::slice::from_ref(&logged)).unwrap();
    engine::costs::set_manual(&k.engine, k.car, 77, engine::costs::Mode::Total, 6.5, "EUR", false).unwrap();
    let as_logged = || {
        let c = engine::query::charges::charge(&k.engine, k.car, 77).unwrap().charge;
        assert_eq!((c.start_ms, c.cost.map(|c| c.amount)), (start_ms, Some(6.5)));
        assert!(k.engine.jobs().is_empty(), "{:#?}", k.engine.jobs());
        assert!(!k.engine.rebuild_pending(k.car));
    };
    as_logged();

    db.kv().delete("engine", &format!("rehome/{}", engine::foreign::FOREIGN_ROWS)).unwrap();
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    k.engine.idle().await;
    assert!(db.get::<model::Charge>(k.car, theirs.id).unwrap().is_none(), "set aside");
    as_logged();

    let lot = engine::rehome::held_all(db).unwrap()[0].id.clone();
    let car = format!("c{}", k.car);
    let r = admin.post(&format!("/api/v1/import-holds/{lot}"), json!({ "match": car })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    k.engine.idle().await;
    assert!(db.get::<model::Charge>(k.car, theirs.id).unwrap().is_some(), "given back");
    as_logged();
}

/// At the start, a car whose rebuild is under way is left as it is, the pass not noted done and no import held back;
/// once the rebuild is done the same start looks at it. A rebuild asked for that no job is there for (the server was
/// killed before it began) is done, not waited for for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_start_looks_at_a_car_being_rebuilt_once_that_is_done() {
    let k = kit().await;
    let mut admin = k.s.admin().await;
    let id = upload(&mut admin, "teslafi.zip", &months()).await;
    wait_for(&mut admin, &id, "ready").await;
    let r = admin.post(&format!("/api/v1/imports/{id}/start"), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&mut admin, &id, "done").await;
    // (what the first admin and the import started, and the look at the car, are over)
    web::resources::imports::spawn_rehome(&k.s.app).await.unwrap();
    k.engine.idle().await;
    let db = k.engine.db();
    let pass = format!("rehome/{}", engine::foreign::FOREIGN_ROWS);
    let done = || engine::rehome::done_once(db, engine::foreign::FOREIGN_ROWS).unwrap();
    assert!(done());

    let theirs = another_cars_charge(&k);
    let there = || db.get::<model::Charge>(k.car, theirs.id).unwrap().is_some();
    db.kv().delete("engine", &pass).unwrap();
    let mark = format!("car/{}/rebuild", k.car);
    let m = json!({ "from_ms": 0, "to_ms": u64::MAX, "started_ms": 1, "cleared": true });
    db.kv().put("engine", &mark, m.to_string().as_bytes()).unwrap();
    let start = web::resources::imports::spawn_rehome(&k.s.app);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert!(there() && !done() && !start.is_finished());
    assert!(!k.imports.repairing(), "imports are let in while it waits");
    assert!(engine::rehome::held_all(db).unwrap().is_empty());
    db.kv().delete("engine", &mark).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(60), start).await.expect("it ends").unwrap();
    assert!(!there() && done());
    assert_eq!(engine::rehome::held_all(db).unwrap().len(), 1);

    k.engine.idle().await;
    db.kv().delete("engine", &pass).unwrap();
    db.kv().put("engine", &format!("car/{}/rebuild_asked", k.car), format!("[[0,{}]]", u64::MAX).as_bytes()).unwrap();
    let start = web::resources::imports::spawn_rehome(&k.s.app);
    tokio::time::timeout(std::time::Duration::from_secs(60), start).await.expect("it ends").unwrap();
    assert!(done(), "the rebuild asked for was done, then the car looked at");
}
