//! A car removed whole: its folder and what switches left of it before its place in the fleet, so a removal cut off
//! anywhere is done again whole; no other car's files, also with an id that starts with this one's; and the fleet's
//! and the settings' journals gone after.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use db::{DAY_MS, Error, Options, Query};
use model::{Drive, Sample, Source};
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use vault::disk::Op;

const H: u64 = 3_600_000;
const SHADOW: &str = ".full-rebuild";

/// `n` cars, each with a drive and a day of points.
fn cars(t: &TestDb, n: u64) -> Vec<u32> {
    (0..n)
        .map(|i| {
            let car = t.db.create_car(new_car(&format!("Car {i}"), &[&format!("bridge-{i}")])).unwrap().id;
            t.db.upsert(car, &[drive(car, 1, DAY0 + i * H, 30, 5.0, Source::Live)]).unwrap();
            t.db.write_points(car, Source::Live, DAY0, DAY0 + DAY_MS, &samples(DAY0, 20)).unwrap();
            car
        })
        .collect()
}

/// Everything read of a car is as [`cars`] wrote it.
fn whole(db: &db::Db, car: u32) {
    assert_eq!(db.list::<Drive>(car, &Query::default()).unwrap().items.len(), 1, "car {car}'s drive");
    assert_eq!(db.read_points::<Sample>(car, Source::Live, 0, u64::MAX).unwrap().len(), 20, "car {car}'s points");
}

/// The files and folders of the db whose path names the car (`cars/<id>`, `trash/<id>-...`).
fn left_of(t: &TestDb, car: u32) -> Vec<String> {
    let of = |dir: &str, is: &dyn Fn(&str) -> bool| -> Vec<String> {
        std::fs::read_dir(t.data.join("db").join(dir))
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| is(n))
            .collect()
    };
    let mut out = of("cars", &|n| n == car.to_string());
    out.extend(of("trash", &|n| n.starts_with(&format!("{car}-"))));
    out
}

#[test]
fn a_car_goes_and_the_cars_whose_ids_start_like_its_own_stay_whole() {
    let mut t = test_db(Options::default());
    let ids = cars(&t, 11);
    let (one, ten) = (ids[0], ids[9]);
    assert_eq!(ten, one * 10, "made for the ids 1 and 10");
    // (what an older switch of either left in the trash)
    for id in [one, ten] {
        std::fs::create_dir_all(t.data.join("db/trash").join(format!("{id}-replaced/seg"))).unwrap();
        std::fs::write(t.data.join("db/trash").join(format!("{id}-replaced/seg/x")), b"x").unwrap();
    }
    assert!(t.db.remove_car(one).unwrap());
    assert_eq!(left_of(&t, one), Vec::<String>::new());
    assert!(t.data.join("db/trash").join(format!("{ten}-replaced/seg/x")).exists());
    for &car in &ids[1..] {
        whole(&t.db, car);
    }
    t.reopen(Options::default());
    assert_eq!(t.db.car_ids().unwrap(), &ids[1..]);
    for &car in &ids[1..] {
        whole(&t.db, car);
    }
}

#[test]
fn a_removal_stopped_at_any_step_is_done_whole_by_the_next() {
    // (each step of the disk refused in turn, until the removal takes none past it)
    for n in 0.. {
        let mut t = test_db(Options::default());
        let ids = cars(&t, 2);
        let w = vault::disk::watch(&t.data);
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        w.stop_at(move |_| (count.fetch_add(1, Ordering::SeqCst) == n).then(|| ErrorKind::StorageFull.into()));
        let r = t.db.remove_car(ids[0]);
        w.end();
        whole(&t.db, ids[1]);
        if let Err(e) = r {
            assert!(e.is_full(), "step {n}: a full disk is told as one: {e}");
            // the same process, or a new one
            if n % 2 == 0 {
                t.reopen(Options::default());
            }
            t.db.remove_car(ids[0]).unwrap();
        }
        assert_eq!(left_of(&t, ids[0]), Vec::<String>::new(), "after step {n}");
        t.reopen(Options::default());
        assert_eq!(t.db.car_ids().unwrap(), &ids[1..], "after step {n}");
        whole(&t.db, ids[1]);
        if seen.load(Ordering::SeqCst) <= n {
            assert!(n > 3, "no step of the disk was seen");
            break;
        }
    }
}

#[test]
fn a_folder_the_fleet_has_no_car_for_goes_too() {
    let mut t = test_db(Options::default());
    let ids = cars(&t, 2);
    let dir = t.data.join("db/cars").join(ids[0].to_string());
    assert!(t.db.remove_car(ids[0]).unwrap());
    std::fs::create_dir_all(dir.join("seg")).unwrap();
    std::fs::write(dir.join("seg/x"), b"x").unwrap();
    assert!(!t.db.remove_car(ids[0]).unwrap(), "no such car in the fleet");
    assert_eq!(left_of(&t, ids[0]), Vec::<String>::new());
    t.reopen(Options::default());
    whole(&t.db, ids[1]);
}

#[test]
fn a_switch_cut_off_brings_nothing_of_a_removed_car_back() {
    let mut t = test_db(Options::default());
    let ids = cars(&t, 2);
    let (shadow, _) = t.db.shadow(SHADOW, ids[0]).unwrap();
    t.db.crash_at(Some(db::Crash::BetweenSwapRenames));
    assert!(t.db.adopt_car(ids[0], &shadow).is_err());
    drop(shadow);
    assert!(t.db.adopt_pending().unwrap());
    // another car's removal leaves the note alone
    t.db.forget_switch_of(ids[1]).unwrap();
    assert!(t.db.adopt_pending().unwrap());
    // a note that can't be dropped stops the removal before anything is moved
    let w = vault::disk::watch(&t.data);
    w.stop_at(|op| matches!(op, Op::Remove(p) if p.is_file()).then(|| ErrorKind::PermissionDenied.into()));
    assert!(t.db.forget_switch_of(ids[0]).is_err());
    assert!(t.db.remove_car(ids[0]).is_err());
    w.end();
    assert!(t.db.car(ids[0]).unwrap().is_some());

    t.db.forget_switch_of(ids[0]).unwrap();
    t.db.remove_shadow(SHADOW).unwrap();
    assert!(t.db.remove_car(ids[0]).unwrap());
    assert_eq!(left_of(&t, ids[0]), Vec::<String>::new());
    t.reopen(Options::default());
    assert_eq!(left_of(&t, ids[0]), Vec::<String>::new(), "nothing is put back by the next open");
    assert!(!t.data.join(SHADOW).exists());
    whole(&t.db, ids[1]);
}

#[test]
fn the_fleets_and_the_settings_journals_are_folded_when_asked() {
    let mut t = test_db(Options::default());
    let ids = cars(&t, 2);
    t.db.set_setting("car-order", serde_json::json!(ids)).unwrap();
    assert!(t.data.join("db/fleet.log").exists() && t.data.join("db/settings.log").exists());
    assert!(t.db.remove_car(ids[0]).unwrap());
    t.db.fold_shared().unwrap();
    assert!(!t.data.join("db/fleet.log").exists() && !t.data.join("db/settings.log").exists());
    // and both go on being written
    t.db.set_setting("map", serde_json::json!("offline")).unwrap();
    let c = t.db.create_car(new_car("Another", &["bridge-0"])).unwrap().id;
    t.reopen(Options::default());
    assert_eq!(t.db.car_ids().unwrap(), vec![ids[1], c]);
    assert_eq!(t.db.settings().unwrap().len(), 2);
    assert!(matches!(t.db.get::<Drive>(ids[0], 1), Err(Error::NoSuchCar(_))));
}

#[test]
fn a_namespace_none_of_whose_files_open_is_counted_all_the_same() {
    let t = test_db(Options::default());
    t.db.kv().put("a", "x", b"1").unwrap();
    t.db.kv().put("b", "x", b"1").unwrap();
    assert_eq!((t.db.kv().namespaces().unwrap(), t.db.kv().usage().unwrap().len()), (2, 2));
    let f = all_files(&t.data.join("db/kv")).into_iter().find(|p| p.extension().is_some_and(|x| x == "kv")).unwrap();
    std::fs::write(&f, b"not a record").unwrap();
    assert_eq!((t.db.kv().namespaces().unwrap(), t.db.kv().usage().unwrap().len()), (2, 1));
}
