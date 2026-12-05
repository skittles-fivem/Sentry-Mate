//! A car's top-down picture in the engine: kept once with its crop box, sealed in the store (never in the clear on
//! disk), the etag following the bytes and not the crop, one change at a time with the car's version, kept across a
//! full rebuild. Made-up pictures only: the pixels are not a real image stream (the cleaner never inflates them).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::car_picture::{self, Crop};
use engine::query::QueryError;
use engine::query::fleet::{self, Patched};
use engine::{Engine, Options};
use std::sync::Arc;

struct Kit {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    engine: Engine,
    db: db::Db,
    car: u32,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
    let car = db
        .create_car(model::Car {
            id: 0,
            name: "Made-up".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: 0,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    Kit { _dir: dir, data, engine, db, car }
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    let mut c = (data.len() as u32).to_be_bytes().to_vec();
    c.extend_from_slice(&body);
    c.extend_from_slice(&car_picture::crc32(&body).to_be_bytes());
    c
}

/// A made-up PNG: `text` in a tEXt chunk (to be dropped), `pixels` as its IDAT.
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

fn picture(w: u32, h: u32) -> car_picture::Clean {
    car_picture::clean(&png(w, h, b"Comment\0made-up place", b"made-up pixels")).unwrap()
}

fn done<T: std::fmt::Debug>(p: Patched<T>) -> T {
    match p {
        Patched::Done(t) => t,
        Patched::Stale { version } => panic!("stale: the version is {version}"),
    }
}

fn no_picture<T: std::fmt::Debug>(r: Result<T, QueryError>) -> bool {
    matches!(r, Err(QueryError::NotFound("no_picture")))
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[test]
fn put_get_delete_round_trip() {
    let k = kit();
    let (e, car) = (&k.engine, k.car);
    let start = fleet::car(e, car).unwrap();
    assert_eq!((start.version, start.picture.is_none()), (1, true));
    assert!(fleet::picture(e, car).unwrap().is_none());
    // no picture to move or take away
    assert!(no_picture(fleet::patch_picture_crop(e, car, 1, Crop::fit(390, 844))));
    assert!(no_picture(fleet::delete_picture(e, car, 1)));

    // the whole picture when no crop is given
    let pic = picture(390, 844);
    let d = done(fleet::put_picture(e, car, 1, &pic, None).unwrap());
    assert_eq!(d.version, 2);
    let info = d.picture.clone().unwrap();
    assert_eq!((info.width, info.height), (390, 844));
    assert_eq!(info.crop, Crop::fit(390, 844));
    let got = fleet::picture(e, car).unwrap().unwrap();
    assert_eq!(got.bytes, pic.bytes);
    assert_eq!(got.kind, car_picture::Kind::Png);
    assert_eq!(got.etag, info.etag);
    assert!(!got.bytes.windows(7).any(|w| w == b"Comment"), "the text chunk was dropped");
    assert_eq!(fleet::car(e, car).unwrap().picture, Some(info.clone()));

    // a crop box of the picture's own choosing
    let h = 0.8;
    let crop = Crop { x: 0.1, y: 0.05, w: h * (13.0 / 28.0) * (844.0 / 390.0), h };
    let d = done(fleet::patch_picture_crop(e, car, 2, crop).unwrap());
    assert_eq!((d.version, d.picture.unwrap().crop), (3, crop));

    // away: the record and the bytes
    let d = done(fleet::delete_picture(e, car, 3).unwrap());
    assert_eq!((d.version, d.picture), (4, None));
    assert!(fleet::picture(e, car).unwrap().is_none());
    assert!(picture_keys(&k).is_empty(), "no picture bytes are left");
    assert!(no_picture(fleet::delete_picture(e, car, 4)));
}

/// The keys of the fleet namespace that hold bytes of this car's picture.
fn picture_keys(k: &Kit) -> Vec<String> {
    let prefix = format!("car/{}/picture", k.car);
    k.db.kv().keys("fleet").unwrap().into_iter().filter(|key| key.starts_with(&prefix)).collect()
}

#[test]
fn a_new_picture_takes_the_old_ones_bytes_away_and_a_stray_write_changes_nothing() {
    let k = kit();
    let (e, car) = (&k.engine, k.car);
    let a = picture(390, 844);
    let first = done(fleet::put_picture(e, car, 1, &a, None).unwrap()).picture.unwrap();
    assert_eq!(picture_keys(&k).len(), 1);

    // bytes written for a picture whose record never followed (the write of the record failed): the car's picture
    // is still the old one, bytes and facts, and the detail still describes it
    let b = car_picture::clean(&png(2000, 1000, b"", b"made-up pixels of another picture")).unwrap();
    k.db.kv().put("fleet", &format!("car/{car}/picture/{}", car_picture::etag(&b.bytes)), &b.bytes).unwrap();
    let got = fleet::picture(e, car).unwrap().unwrap();
    assert_eq!((got.bytes, got.etag), (a.bytes.clone(), first.etag.clone()));
    assert_eq!(fleet::car(e, car).unwrap().picture, Some(first.clone()));
    assert_eq!(picture_keys(&k).len(), 2);

    // the real change: the new bytes are served, and only they are kept
    let second = done(fleet::put_picture(e, car, 2, &b, None).unwrap()).picture.unwrap();
    assert_ne!(second.etag, first.etag);
    let got = fleet::picture(e, car).unwrap().unwrap();
    assert_eq!((got.bytes, got.etag), (b.bytes.clone(), second.etag.clone()));
    assert_eq!(picture_keys(&k).len(), 1);

    // the same bytes again keep their key (nothing is lost by taking "the old" ones away)
    let third = done(fleet::put_picture(e, car, 3, &b, None).unwrap()).picture.unwrap();
    assert_eq!(third.etag, second.etag);
    assert_eq!(fleet::picture(e, car).unwrap().unwrap().bytes, b.bytes);
    assert_eq!(picture_keys(&k).len(), 1);
}

#[test]
fn picture_not_in_clear_on_disk() {
    let k = kit();
    let pic = car_picture::clean(&png(300, 500, b"a made-up secret in a text chunk", b"made-up pixels in the clear"))
        .unwrap();
    done(fleet::put_picture(&k.engine, k.car, 1, &pic, None).unwrap());
    let mut plain = false;
    for f in walk(&k.data) {
        let bytes = std::fs::read(&f).unwrap();
        plain |= bytes.windows(27).any(|w| w == b"made-up pixels in the clear");
        plain |= bytes.windows(14).any(|w| w == b"a made-up secr");
    }
    assert!(!plain, "the picture is sealed");
}

#[test]
fn crop_change_keeps_etag() {
    let k = kit();
    let (e, car) = (&k.engine, k.car);
    let pic = picture(390, 844);
    let first = done(fleet::put_picture(e, car, 1, &pic, None).unwrap()).picture.unwrap();
    let moved = Crop { x: -0.05, ..Crop::fit(390, 844) };
    // (the whole picture's box moved a little: still 13:28, still over the picture)
    let second = done(fleet::patch_picture_crop(e, car, 2, moved).unwrap()).picture.unwrap();
    assert_eq!(second.etag, first.etag, "the bytes did not change");
    assert_ne!(second.crop, first.crop);
    // other bytes, another etag
    let other = car_picture::clean(&png(390, 844, b"", b"other made-up pixels")).unwrap();
    let third = done(fleet::put_picture(e, car, 3, &other, Some(moved)).unwrap()).picture.unwrap();
    assert_ne!(third.etag, first.etag);
    assert_eq!(third.crop, moved);
    assert_eq!(fleet::picture(e, car).unwrap().unwrap().etag, third.etag);
}

#[test]
fn a_crop_that_is_not_the_drawings_shape_changes_nothing() {
    let k = kit();
    let (e, car) = (&k.engine, k.car);
    let pic = picture(390, 844);
    // the whole width and half the height: 390 by 422 px, nearly square, far from 13:28 (a half by a half would be
    // 195 by 422, within the 2% the shape is allowed)
    let wrong = Crop { x: 0.0, y: 0.0, w: 1.0, h: 0.5 };
    let r = fleet::put_picture(e, car, 1, &pic, Some(wrong)).map(|_| ());
    assert!(matches!(r, Err(QueryError::Invalid { .. })), "{r:?}");
    assert!(fleet::picture(e, car).unwrap().is_none());
    assert_eq!(fleet::car(e, car).unwrap().version, 1);
    done(fleet::put_picture(e, car, 1, &pic, None).unwrap());
    let r = fleet::patch_picture_crop(e, car, 2, wrong).map(|_| ());
    assert!(matches!(r, Err(QueryError::Invalid { .. })), "{r:?}");
    assert_eq!(fleet::car(e, car).unwrap().version, 2);
}

#[test]
fn stale_version_changes_nothing() {
    let k = kit();
    let (e, car) = (&k.engine, k.car);
    let pic = picture(390, 844);
    // the version of a car with no change is 1
    assert_eq!(fleet::put_picture(e, car, 5, &pic, None).unwrap(), Patched::Stale { version: 1 });
    assert!(fleet::picture(e, car).unwrap().is_none());
    done(fleet::put_picture(e, car, 1, &pic, None).unwrap());
    // a change of the car's name moves the version too: the picture is part of it
    let mut body = serde_json::Map::new();
    body.insert("version".into(), 1.into());
    body.insert("name".into(), "Renamed".into());
    assert_eq!(fleet::patch_car(e, car, &body).unwrap(), Patched::Stale { version: 2 });
    let other = car_picture::clean(&png(390, 844, b"", b"other made-up pixels")).unwrap();
    assert_eq!(fleet::put_picture(e, car, 1, &other, None).unwrap(), Patched::Stale { version: 2 });
    assert_eq!(fleet::patch_picture_crop(e, car, 1, Crop::fit(390, 844)).unwrap(), Patched::Stale { version: 2 });
    assert_eq!(fleet::delete_picture(e, car, 1).unwrap(), Patched::Stale { version: 2 });
    let got = fleet::picture(e, car).unwrap().unwrap();
    assert_eq!(got.bytes, pic.bytes, "nothing changed");
}

#[test]
fn paint_colour_is_kept_in_lower_case_and_forgotten_with_null() {
    let k = kit();
    let (e, car) = (&k.engine, k.car);
    let body = |v: serde_json::Value, version: u64| {
        serde_json::json!({ "version": version, "config": { "paint_color": v } }).as_object().unwrap().clone()
    };
    let d = done(fleet::patch_car(e, car, &body("#2E6B4F".into(), 1)).unwrap());
    assert_eq!(d.config["paint_color"].value, serde_json::json!("#2e6b4f"));
    assert_eq!(d.config["paint_color"].source, Some("owner"));
    for bad in [serde_json::json!("green"), serde_json::json!("#12345"), serde_json::json!("#12345g")] {
        let r = fleet::patch_car(e, car, &body(bad, 2)).map(|_| ());
        assert!(matches!(r, Err(QueryError::Invalid { .. })), "{r:?}");
    }
    let r = fleet::patch_car(e, car, &body(5.into(), 2)).map(|_| ());
    assert!(matches!(r, Err(QueryError::BadInput { .. })), "{r:?}");
    let d = done(fleet::patch_car(e, car, &body(serde_json::Value::Null, 2)).unwrap());
    assert_eq!(d.config["paint_color"].value, serde_json::Value::Null);
    assert_eq!(d.config["paint_color"].source, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn picture_survives_full_rebuild() {
    let k = kit();
    k.engine.start().unwrap();
    let (e, car) = (&k.engine, k.car);
    let pic = picture(390, 844);
    done(fleet::put_picture(e, car, 1, &pic, None).unwrap());
    e.full_rebuild(Some(car), engine::full::Reason::Owner, None).expect("a full rebuild starts");
    let mut ended = false;
    for _ in 0..6000 {
        match e.full_rebuild_status().unwrap() {
            Some(r) if !r.running() => {
                ended = true;
                break;
            }
            _ => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
        }
    }
    assert!(ended, "the full rebuild did not end");
    e.idle().await;
    let got = fleet::picture(e, car).unwrap().expect("the picture is still there");
    assert_eq!(got.bytes, pic.bytes);
    assert!(fleet::car(e, car).unwrap().picture.is_some());
}
