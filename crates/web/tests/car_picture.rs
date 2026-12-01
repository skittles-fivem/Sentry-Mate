#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A car's top-down picture and body colour through the real router (web::testkit), over a made-up fleet of three
//! cars: who may read and change the picture, its etag and `304`, what the server accepts (the type from the first
//! bytes, never the client's word) and what it keeps (no metadata), the crop box, the audit entries and the colour.
//! Every picture is made up here: its pixels are not a real image stream (the cleaner never inflates them).

use engine::Engine;
use model::{Car, CarId, Now, Sample, State, VinInfo};
use serde_json::{Value, json};
use std::sync::Arc;
use web::testkit::{Client, Res, TestServer};

struct Fleet {
    s: TestServer,
    _engine: Engine,
    _dir: tempfile::TempDir,
}

fn made_up_car(name: &str, model: char, year: u16, serial: &str) -> Car {
    Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        // a made-up VIN prefix (the first 11 characters, plant F; no serial)
        vin: Some(VinInfo {
            vin_prefix: format!("5YJ{model}{serial}F"),
            model: Some(model),
            year: Some(year),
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

fn now_of(car: CarId, at_ms: u64) -> Now {
    let sample = Sample { t_ms: at_ms, soc: Some(60.0), ..Sample::default() };
    Now { car, at_ms, state: Some(State::Online), sample, ..Now::default() }
}

/// Cars c1 (Blue), c2 (Red) and c3 (Grey).
async fn fleet() -> Fleet {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let now = (accounts::system_clock())();
    let a = db.create_car(made_up_car("Blue", 'Y', 2024, "GCEK0R")).unwrap();
    let b = db.create_car(made_up_car("Red", '3', 2022, "E1EA7N")).unwrap();
    let c = db.create_car(made_up_car("Grey", 'S', 2023, "A1E26P")).unwrap();
    for car in [&a, &b, &c] {
        db.set_now(now_of(car.id, now - 5_000)).unwrap();
    }
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db, store, engine::Options::default());
    let ids: std::collections::HashSet<CarId> = [a.id, b.id, c.id].into_iter().collect();
    let e2 = engine.clone();
    let s = TestServer::start_with(move |b| b.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    Fleet { s, _engine: engine, _dir: dir }
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    let mut c = (data.len() as u32).to_be_bytes().to_vec();
    c.extend_from_slice(&body);
    c.extend_from_slice(&engine::car_picture::crc32(&body).to_be_bytes());
    c
}

/// A made-up PNG with a text chunk that has to go and `pixels` that stay.
fn png(w: u32, h: u32, text: &[u8], pixels: &[u8]) -> Vec<u8> {
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut f = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    f.extend(chunk(b"IHDR", &ihdr));
    f.extend(chunk(b"tEXt", text));
    f.extend(chunk(b"IDAT", pixels));
    f.extend(chunk(b"IEND", &[]));
    f
}

fn segment(m: u8, data: &[u8]) -> Vec<u8> {
    let mut s = vec![0xFF, m];
    s.extend_from_slice(&((data.len() + 2) as u16).to_be_bytes());
    s.extend_from_slice(data);
    s
}

/// A made-up JPEG with an EXIF segment that has to go.
fn jpeg(w: u16, h: u16, exif: &[u8]) -> Vec<u8> {
    let mut f = vec![0xFF, 0xD8];
    f.extend(segment(0xE1, exif));
    f.extend(segment(0xDB, &[0; 65]));
    let mut sof = vec![8];
    sof.extend_from_slice(&h.to_be_bytes());
    sof.extend_from_slice(&w.to_be_bytes());
    sof.extend_from_slice(&[1, 1, 0x11, 0]);
    f.extend(segment(0xC0, &sof));
    f.extend(segment(0xDA, &[1, 1, 0, 0, 63, 0]));
    f.extend_from_slice(&[0x12, 0x34, 0xFF, 0xD9]);
    f
}

fn webp(w: u16, h: u16, exif: &[u8]) -> Vec<u8> {
    let mut vp8 = vec![0x10, 0x02, 0x00, 0x9D, 0x01, 0x2A];
    vp8.extend_from_slice(&w.to_le_bytes());
    vp8.extend_from_slice(&h.to_le_bytes());
    vp8.extend_from_slice(&[0; 8]);
    let mut body = b"WEBP".to_vec();
    for (name, data) in [(b"VP8 ", vp8), (b"EXIF", exif.to_vec())] {
        body.extend_from_slice(name);
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        let odd = data.len() % 2 == 1;
        body.extend(data);
        if odd {
            body.push(0);
        }
    }
    let mut f = b"RIFF".to_vec();
    f.extend_from_slice(&(body.len() as u32).to_le_bytes());
    f.extend(body);
    f
}

fn has(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

async fn put(c: &mut Client, car: &str, version: u64, bytes: &[u8]) -> Res {
    c.request(
        "PUT",
        &format!("/api/v1/cars/{car}/picture?version={version}"),
        Some(bytes),
        &[("Content-Type", "image/png")],
    )
    .await
}

fn code(r: &Res) -> (u16, Option<String>) {
    (r.status, r.code())
}

fn error_of(r: &Res) -> Value {
    r.json()["error"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_puts_and_viewer_of_car_gets() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    // no picture yet
    let r = admin.get("/api/v1/cars/c1/picture").await;
    assert_eq!(code(&r), (404, Some("no_picture".into())), "{}", r.text());
    assert_eq!(admin.get("/api/v1/cars/c1").await.json()["picture"], Value::Null);

    let sent = png(390, 844, b"Comment\0made up", b"made-up pixels");
    let r = put(&mut admin, "c1", 1, &sent).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let car = r.json();
    assert_eq!(car["id"], json!("c1"));
    assert_eq!(car["version"], json!(2));
    let pic = &car["picture"];
    assert_eq!((&pic["width"], &pic["height"]), (&json!(390), &json!(844)));
    assert!(pic["etag"].as_str().is_some_and(|t| t.starts_with('p') && t.len() == 17), "{pic}");
    assert!(pic["updated_ms"].as_u64().is_some_and(|t| t > 0), "{pic}");
    let crop = &pic["crop"];
    assert!(crop["w"].as_f64().unwrap() > 0.9 && crop["h"].as_f64().unwrap() > 0.9, "the whole picture: {crop}");

    // a watch account of the car reads it; the bytes are the cleaned ones
    let mut watch = f.s.watch(&mut admin, &[1]).await;
    let r = watch.get("/api/v1/cars/c1/picture").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("image/png"));
    assert!(has(&r.body, b"made-up pixels") && !has(&r.body, b"Comment"), "cleaned");
    assert_eq!(watch.get("/api/v1/cars/c1").await.json()["picture"], *pic);
    // no other car has one
    let r = admin.get("/api/v1/cars/c2/picture").await;
    assert_eq!(code(&r), (404, Some("no_picture".into())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_car_is_no_such_car() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    assert_eq!(put(&mut admin, "c2", 1, &png(390, 844, b"", b"x")).await.status, 200);
    let mut watch = f.s.watch(&mut admin, &[1]).await;
    // the car a watch account does not see: as one that does not exist, picture or not
    let hidden = watch.get("/api/v1/cars/c2/picture").await;
    let unknown = watch.get("/api/v1/cars/c9/picture").await;
    assert_eq!(code(&hidden), (404, Some("no_such_car".into())));
    assert_eq!((hidden.status, hidden.json()), (unknown.status, unknown.json()));
    // and the car it sees, which has none, is a different answer
    assert_eq!(code(&watch.get("/api/v1/cars/c1/picture").await), (404, Some("no_picture".into())));
    // its list and its detail say nothing of c2's picture
    let list = watch.get("/api/v1/cars").await;
    let items = list.json();
    let ids: Vec<&str> = items["items"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["c1"]);
    assert!(!list.text().contains("\"etag\""), "{}", list.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_of_some_cars_cannot_touch_other_car() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    assert_eq!(put(&mut admin, "c2", 1, &png(390, 844, b"", b"other car")).await.status, 200);
    let mut some = f.s.admin_of(&mut admin, &[1]).await;
    let pic = png(390, 844, b"", b"made-up pixels");
    // their own car: theirs to change
    assert_eq!(put(&mut some, "c1", 1, &pic).await.status, 200);
    // the other one: no such car, for every method (the same answer as a car that does not exist)
    let missing = put(&mut some, "c9", 1, &pic).await;
    assert_eq!(code(&missing), (404, Some("no_such_car".into())));
    for (method, body) in [
        ("GET", None),
        ("PUT", Some(pic.clone())),
        (
            "PATCH",
            Some(serde_json::to_vec(&json!({ "version": 2, "crop": { "x": 0, "y": 0, "w": 1, "h": 1 } })).unwrap()),
        ),
        ("DELETE", None),
    ] {
        let r = some.request(method, "/api/v1/cars/c2/picture?version=2", body.as_deref(), &[]).await;
        assert_eq!(code(&r), (404, Some("no_such_car".into())), "{method}: {}", r.text());
        assert_eq!(r.json(), missing.json(), "{method}");
    }
    // c2's picture is still there for the admin of every car
    assert_eq!(admin.get("/api/v1/cars/c2/picture").await.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watch_account_cannot_change() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let sent = png(390, 844, b"", b"made-up pixels");
    assert_eq!(put(&mut admin, "c1", 1, &sent).await.status, 200);
    let mut watch = f.s.watch(&mut admin, &[1]).await;
    let r = put(&mut watch, "c1", 2, &sent).await;
    assert_eq!((r.status, r.json()["error"]["code"].clone()), (403, json!("not_allowed")), "{}", r.text());
    let r = watch
        .patch("/api/v1/cars/c1/picture", json!({ "version": 2, "crop": { "x": 0, "y": 0, "w": 1, "h": 1 } }))
        .await;
    assert_eq!(r.status, 403);
    let r = watch.request("DELETE", "/api/v1/cars/c1/picture?version=2", None, &[]).await;
    assert_eq!(r.status, 403);
    // nothing changed
    assert_eq!(admin.get("/api/v1/cars/c1").await.json()["version"], json!(2));
    assert_eq!(watch.get("/api/v1/cars/c1/picture").await.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn csrf_header_required() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let sent = png(390, 844, b"", b"made-up pixels");
    for (method, path, body) in [
        ("PUT", "/api/v1/cars/c1/picture?version=1", Some(sent.as_slice())),
        ("PATCH", "/api/v1/cars/c1/picture", Some(&b"{}"[..])),
        ("DELETE", "/api/v1/cars/c1/picture?version=1", None),
    ] {
        let r = admin.request(method, path, body, &[("X-Sentry-Mate", "0")]).await;
        assert_eq!(code(&r), (403, Some("csrf".into())), "{method}");
    }
    assert_eq!(code(&admin.get("/api/v1/cars/c1/picture").await), (404, Some("no_picture".into())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn etag_and_304() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let car = put(&mut admin, "c1", 1, &png(390, 844, b"", b"made-up pixels")).await.json();
    let etag = car["picture"]["etag"].as_str().unwrap().to_string();
    let r = admin.get("/api/v1/cars/c1/picture").await;
    assert_eq!(r.header("etag"), Some(format!("\"{etag}\"").as_str()));
    // asked again with the tag: not sent again (and the tag is still said)
    for inm in [format!("\"{etag}\""), format!("W/\"{etag}\""), "*".to_string(), format!("\"zzz\", \"{etag}\"")] {
        let r = admin.request("GET", "/api/v1/cars/c1/picture", None, &[("If-None-Match", inm.as_str())]).await;
        assert_eq!(r.status, 304, "{inm}");
        assert!(r.body.is_empty(), "{inm}");
        assert_eq!(r.header("etag"), Some(format!("\"{etag}\"").as_str()));
    }
    let r = admin.request("GET", "/api/v1/cars/c1/picture", None, &[("If-None-Match", "\"p0000000000000000\"")]).await;
    assert_eq!(r.status, 200);
    // moving the crop keeps the tag; other bytes change it
    let r = admin
        .patch("/api/v1/cars/c1/picture", json!({ "version": 2, "crop": { "x": -0.1, "y": 0, "w": 1.0049, "h": 1 } }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["picture"]["etag"], json!(etag));
    let r = put(&mut admin, "c1", 3, &png(390, 844, b"", b"other made-up pixels")).await;
    assert_ne!(r.json()["picture"]["etag"], json!(etag));
    let old = format!("\"{etag}\"");
    let r = admin.request("GET", "/api/v1/cars/c1/picture", None, &[("If-None-Match", old.as_str())]).await;
    assert_eq!(r.status, 200, "the old tag is not the picture any more");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn type_from_magic_not_client() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let cases: [(Vec<u8>, &str); 3] = [
        (png(390, 844, b"", b"made-up pixels"), "image/png"),
        (jpeg(390, 844, b"Exif\0\0made up"), "image/jpeg"),
        (webp(390, 844, b"Exif made up"), "image/webp"),
    ];
    let mut version = 1;
    for (bytes, mime) in cases {
        // whatever the client calls it
        for said in ["text/html", "application/json", "image/gif"] {
            let r = admin
                .request(
                    "PUT",
                    &format!("/api/v1/cars/c1/picture?version={version}"),
                    Some(&bytes),
                    &[("Content-Type", said)],
                )
                .await;
            assert_eq!(r.status, 200, "{mime} sent as {said}: {}", r.text());
            version += 1;
            let r = admin.get("/api/v1/cars/c1/picture").await;
            assert_eq!(r.header("content-type"), Some(mime), "sent as {said}");
            assert_eq!(r.header("content-disposition").map(|d| d.starts_with("inline; filename=\"car.")), Some(true));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headers_nosniff_private_no_cache() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    put(&mut admin, "c1", 1, &png(390, 844, b"", b"made-up pixels")).await;
    let r = admin.get("/api/v1/cars/c1/picture").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(r.header("cache-control"), Some("private, no-cache"));
    assert_eq!(r.header("content-disposition"), Some("inline; filename=\"car.png\""));
    assert_eq!(r.header("cross-origin-resource-policy"), Some("same-origin"));
    assert!(r.header("content-encoding").is_none(), "an image is not compressed again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_image_415() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    for (what, bytes) in [
        ("html", b"<html><script>alert(1)</script></html>".to_vec()),
        ("svg", b"<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100'/>".to_vec()),
        ("gif", b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec()),
        ("pdf", b"%PDF-1.4 made up".to_vec()),
        ("empty", Vec::new()),
    ] {
        let r = put(&mut admin, "c1", 1, &bytes).await;
        assert_eq!(code(&r), (415, Some("picture_type".into())), "{what}: {}", r.text());
    }
    // a picture that is cut short, animated or too small is a damaged one, not another type
    let whole = png(390, 844, b"", b"made-up pixels");
    for (what, bytes) in [
        ("cut", whole[..whole.len() - 9].to_vec()),
        ("tiny", png(10, 10, b"", b"made-up pixels")),
        ("thin", png(64, 4000, b"", b"made-up pixels")),
    ] {
        let r = put(&mut admin, "c1", 1, &bytes).await;
        assert_eq!(code(&r), (422, Some("picture_invalid".into())), "{what}: {}", r.text());
        assert!(error_of(&r)["fields"]["body"].is_string(), "{what}: {}", r.text());
    }
    assert_eq!(admin.get("/api/v1/cars/c1").await.json()["version"], json!(1), "nothing was kept");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_one_mib_413() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let big = png(390, 844, b"", &vec![7u8; 1 << 20]);
    assert!(big.len() > web::MAX_BODY);
    let r = put(&mut admin, "c1", 1, &big).await;
    assert_eq!(code(&r), (413, Some("too_large".into())));
    assert_eq!(put(&mut admin, "c1", 1, &png(390, 844, b"", &[7u8; 900_000])).await.status, 200, "under 1 MiB is kept");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exif_stripped_when_stored() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let gps = b"made-up GPS 52.0000 4.0000 and a made-up serial";
    for (version, (bytes, name)) in (1u64..).zip([
        (png(390, 844, &[&b"Exif\0"[..], gps].concat(), b"made-up pixels"), "png"),
        (jpeg(390, 844, &[&b"Exif\0\0"[..], gps].concat()), "jpeg"),
        (webp(390, 844, gps), "webp"),
    ]) {
        assert!(has(&bytes, gps), "{name}: the upload carries it");
        let r = put(&mut admin, "c1", version, &bytes).await;
        assert_eq!(r.status, 200, "{name}: {}", r.text());
        let r = admin.get("/api/v1/cars/c1/picture").await;
        assert!(!has(&r.body, b"made-up GPS") && !has(&r.body, b"serial"), "{name}: the metadata is dropped");
        assert!(!has(&r.body, b"Exif"), "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crop_aspect_checked() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let sent = png(390, 844, b"", b"made-up pixels");
    // the box must be 13:28 (to 2 %) in the picture's own pixels, over some of the picture
    let r = admin.request("PUT", "/api/v1/cars/c1/picture?version=1&crop=0,0,1,0.5", Some(&sent), &[]).await;
    assert_eq!(code(&r), (422, Some("invalid".into())), "{}", r.text());
    assert!(error_of(&r)["fields"]["crop"].is_string(), "{}", r.text());
    for bad in ["1,2,3", "a,b,c,d", "0,0,1,NaN"] {
        let r = admin.request("PUT", &format!("/api/v1/cars/c1/picture?version=1&crop={bad}"), Some(&sent), &[]).await;
        assert_eq!(code(&r), (422, Some("invalid".into())), "{bad}");
    }
    let h = 0.8;
    let w = h * (13.0 / 28.0) * (844.0 / 390.0);
    let ok = format!("0.1,0.05,{w},{h}");
    let r = admin.request("PUT", &format!("/api/v1/cars/c1/picture?version=1&crop={ok}"), Some(&sent), &[]).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let crop = r.json()["picture"]["crop"].clone();
    assert!(
        (crop["x"].as_f64().unwrap() - 0.1).abs() < 1e-9 && (crop["h"].as_f64().unwrap() - h).abs() < 1e-9,
        "{crop}"
    );
    // PATCH: the same rules
    let r = admin
        .patch("/api/v1/cars/c1/picture", json!({ "version": 2, "crop": { "x": 0, "y": 0, "w": 1, "h": 0.5 } }))
        .await;
    assert_eq!(code(&r), (422, Some("invalid".into())), "{}", r.text());
    let r = admin.patch("/api/v1/cars/c1/picture", json!({ "version": 2, "crop": { "x": 0, "y": 0, "w": "1" } })).await;
    assert_eq!(code(&r), (400, Some("bad_input".into())), "{}", r.text());
    let r = admin
        .patch(
            "/api/v1/cars/c1/picture",
            json!({ "version": 2, "crop": { "x": 0, "y": 0, "w": w, "h": h }, "more": 1 }),
        )
        .await;
    assert_eq!(code(&r), (400, Some("bad_input".into())), "{}", r.text());
    let r = admin.patch("/api/v1/cars/c1/picture", json!({ "crop": { "x": 0, "y": 0, "w": w, "h": h } })).await;
    assert_eq!(code(&r), (400, Some("bad_input".into())), "a version is needed");
    let r = admin
        .patch("/api/v1/cars/c1/picture", json!({ "version": 2, "crop": { "x": 0.2, "y": 0.1, "w": w, "h": h } }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["version"], json!(3));
    // a stale version, and a car with no picture
    let r = admin
        .patch("/api/v1/cars/c1/picture", json!({ "version": 2, "crop": { "x": 0.2, "y": 0.1, "w": w, "h": h } }))
        .await;
    assert_eq!((code(&r), error_of(&r)["version"].clone()), ((409, Some("stale_version".into())), json!(3)));
    let r = admin
        .patch("/api/v1/cars/c2/picture", json!({ "version": 1, "crop": { "x": 0.2, "y": 0.1, "w": w, "h": h } }))
        .await;
    assert_eq!(code(&r), (404, Some("no_picture".into())));
    // a PUT with no version
    let r = admin.request("PUT", "/api/v1/cars/c1/picture", Some(&sent), &[]).await;
    assert_eq!(code(&r), (400, Some("bad_input".into())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_then_no_picture() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    put(&mut admin, "c1", 1, &png(390, 844, b"", b"made-up pixels")).await;
    // a stale version changes nothing
    let r = admin.request("DELETE", "/api/v1/cars/c1/picture?version=1", None, &[]).await;
    assert_eq!((code(&r), error_of(&r)["version"].clone()), ((409, Some("stale_version".into())), json!(2)));
    assert_eq!(admin.get("/api/v1/cars/c1/picture").await.status, 200);
    let r = admin.request("DELETE", "/api/v1/cars/c1/picture", None, &[]).await;
    assert_eq!(code(&r), (400, Some("bad_input".into())), "a version is needed");
    let r = admin.request("DELETE", "/api/v1/cars/c1/picture?version=2", None, &[]).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["picture"].clone(), r.json()["version"].clone()), (Value::Null, json!(3)));
    assert_eq!(code(&admin.get("/api/v1/cars/c1/picture").await), (404, Some("no_picture".into())));
    assert_eq!(admin.get("/api/v1/cars/c1").await.json()["picture"], Value::Null);
    let r = admin.request("DELETE", "/api/v1/cars/c1/picture?version=3", None, &[]).await;
    assert_eq!(code(&r), (404, Some("no_picture".into())), "nothing to take away");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn detail_has_picture_and_paint_color() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let car = admin.get("/api/v1/cars/c1").await.json();
    assert_eq!(car["picture"], Value::Null);
    assert_eq!(car["config"]["paint_color"], json!({ "value": null, "source": null, "sources": [] }));
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 1, "config": { "paint_color": "#2E6B4F" } })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["config"]["paint_color"], json!({ "value": "#2e6b4f", "source": "owner", "sources": [] }));
    // the paint the car reports is another fact: the name, not the colour
    assert_eq!(r.json()["config"]["paint"], json!({ "value": null, "source": null, "sources": [] }));
    let r = put(&mut admin, "c1", 2, &png(390, 844, b"", b"made-up pixels")).await;
    assert_eq!(r.status, 200);
    let car = admin.get("/api/v1/cars/c1").await.json();
    assert!(car["picture"]["etag"].is_string() && car["picture"]["crop"]["w"].is_number(), "{car}");
    assert_eq!(car["config"]["paint_color"]["value"], json!("#2e6b4f"));
    // a watch account sees both
    let mut watch = f.s.watch(&mut admin, &[1]).await;
    let seen = watch.get("/api/v1/cars/c1").await.json();
    assert_eq!(
        (seen["picture"].clone(), seen["config"]["paint_color"]["value"].clone()),
        (car["picture"].clone(), json!("#2e6b4f"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paint_color_must_be_hex() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    for bad in [json!("green"), json!("#12345"), json!("#1234567"), json!("123456"), json!("#12345g"), json!("")] {
        let r = admin.patch("/api/v1/cars/c1", json!({ "version": 1, "config": { "paint_color": bad } })).await;
        assert_eq!(code(&r), (422, Some("invalid".into())), "{bad}: {}", r.text());
        assert_eq!(error_of(&r)["fields"]["config.paint_color"], json!("A colour as #rrggbb, or null."));
    }
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 1, "config": { "paint_color": 5 } })).await;
    assert_eq!(code(&r), (400, Some("bad_input".into())));
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 1, "config": { "paint_color": "#A0b1C2" } })).await;
    assert_eq!(r.json()["config"]["paint_color"]["value"], json!("#a0b1c2"));
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 2, "config": { "paint_color": null } })).await;
    assert_eq!(r.json()["config"]["paint_color"], json!({ "value": null, "source": null, "sources": [] }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_items_have_no_picture() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    put(&mut admin, "c1", 1, &png(390, 844, b"", b"made-up pixels")).await;
    let list = admin.get("/api/v1/cars").await.json();
    for item in list["items"].as_array().unwrap() {
        assert!(item.get("picture").is_none(), "the list does not carry the picture: {item}");
    }
    let summary = admin.get("/api/v1/fleet/summary").await.text();
    assert!(!summary.contains("etag"), "{summary}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_change_is_in_the_audit_log_in_words() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    put(&mut admin, "c1", 1, &png(390, 844, b"", b"made-up pixels")).await;
    let r = admin
        .patch("/api/v1/cars/c1/picture", json!({ "version": 2, "crop": { "x": -0.1, "y": 0, "w": 1.0049, "h": 1 } }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = admin.request("DELETE", "/api/v1/cars/c1/picture?version=3", None, &[]).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let log = admin.get("/api/v1/audit?limit=50").await.json();
    let rows: Vec<&Value> = log["items"].as_array().unwrap().iter().filter(|a| a["car"] == json!("c1")).collect();
    let mut said: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|a| (a["action"].as_str().unwrap(), a["target"].as_str().unwrap(), a["summary"].as_str().unwrap()))
        .collect();
    said.sort_unstable();
    assert_eq!(
        said,
        [
            ("car-picture-changed", "car:c1", "Changed Blue's picture."),
            ("car-picture-changed", "car:c1", "Changed Blue's picture."),
            ("car-picture-removed", "car:c1", "Removed Blue's picture."),
        ],
        "{log}"
    );
    assert!(!log.to_string().contains("made-up pixels"));
}
