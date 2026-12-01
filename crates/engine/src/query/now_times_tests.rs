//! The time each value of the car's Now is shown at ([`super::now::now_view`]): its own, and never the Now's for a
//! value that has none.

#![allow(clippy::unwrap_used)]

use super::now::{STALE_MS, now_view};
use crate::Engine;
use model::{Car, CarId, Input, Now, Sample};
use std::sync::Arc;

struct Kit {
    _dir: tempfile::TempDir,
    e: Engine,
    car: CarId,
    _rt: tokio::runtime::Runtime,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(Car {
            id: 0,
            name: "Times".into(),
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
    let e = Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default());
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    *crate::lock(&e.inner.handle) = Some(rt.handle().clone());
    Kit { _dir: dir, e, car, _rt: rt }
}

/// A frame of the car at `t_ms`: the outside temperature, and the battery's inlet when `inlet` is given.
fn frame(t_ms: u64, outside: f64, inlet: Option<f64>) -> Sample {
    let mut s = Sample { t_ms, outside_temp_c: Some(outside), ..Sample::default() };
    s.extra.battery_inlet_c = inlet;
    s
}

/// The Now as stored, changed by `f` (its time kept, so the change is written over it).
fn edit_now(k: &Kit, f: impl FnOnce(&mut Now)) {
    let mut n = k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap();
    f(&mut n);
    k.e.db().set_now(n).unwrap();
}

#[test]
fn a_value_with_no_time_of_its_own_never_looks_as_new_as_the_now() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 3_000;
    // a live frame: the outside temperature is noted at the frame's time
    k.e.note_now_live(k.car, &[frame(t, 12.0, None)], Input::Smo).unwrap();
    // an inlet reading in the stored Now with no time noted for it (a Now taken in without its times)
    edit_now(&k, |n| n.sample.extra.battery_inlet_c = Some(33.0));
    let v = now_view(&k.e, k.car).unwrap();
    let outside = v.outside_c.unwrap();
    assert_eq!((outside.value, outside.at_ms), (12.0, t), "a value with a time keeps it");
    let inlet = v.battery_inlet_c.unwrap();
    assert_eq!(inlet.value, 33.0, "the value is kept, not dropped");
    assert!(inlet.at_ms < t, "{} is not older than the Now's {t}", inlet.at_ms);
    assert_eq!(inlet.at_ms, t - STALE_MS, "an hour older than the Now: stale for every age shown");
}

#[test]
fn a_live_frame_gives_a_value_its_own_sample_time_and_replaces_an_orphan() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10_000;
    k.e.note_now_live(k.car, &[frame(t, 12.0, None)], Input::Smo).unwrap();
    edit_now(&k, |n| n.sample.extra.battery_inlet_c = Some(33.0));
    // the next frame, two seconds on, carries the inlet: the value and its time are the frame's
    k.e.note_now_live(k.car, &[frame(t + 2_000, 12.5, Some(34.5))], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car).unwrap();
    let inlet = v.battery_inlet_c.unwrap();
    assert_eq!((inlet.value, inlet.at_ms), (34.5, t + 2_000));
    let outside = v.outside_c.unwrap();
    assert_eq!((outside.value, outside.at_ms), (12.5, t + 2_000));
}

#[test]
fn a_now_with_no_times_at_all_is_one_reading_as_old_as_the_now() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 4_000;
    let mut now = Now { car: k.car, at_ms: t, state: Some(model::State::Online), ..Now::default() };
    now.sample = frame(t, 9.0, Some(30.0));
    k.e.db().set_now(now).unwrap();
    let v = now_view(&k.e, k.car).unwrap();
    assert_eq!(v.outside_c.unwrap().at_ms, t);
    assert_eq!(v.battery_inlet_c.unwrap().at_ms, t);
}
