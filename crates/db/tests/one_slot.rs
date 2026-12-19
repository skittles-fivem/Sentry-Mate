//! A car whose folder is swapped for another (a full rebuild's switch) keeps its one slot, and so its one lock: a use
//! that waited for the car while the switch held it never runs beside the uses that came after.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use db::{AdoptProgress, Options};
use model::{Drive, Source};
use std::cell::{Cell, RefCell};
use std::sync::mpsc::channel;

const H: u64 = 3_600_000;

/// A car with one drive, and a shadow of it with one more.
fn car_and_shadow(t: &TestDb) -> (u32, db::Db) {
    let car = t.db.create_car(new_car("Model Y", &["key-a"])).unwrap().id;
    t.db.upsert(car, &[drive(car, 7, DAY0 + 8 * H, 35, 31.4, Source::Live)]).unwrap();
    let (shadow, _) = t.db.shadow(".full-rebuild", car).unwrap();
    shadow.upsert(car, &[drive(car, 8, DAY0 + 10 * H, 35, 31.4, Source::Live)]).unwrap();
    (car, shadow)
}

#[test]
fn a_use_that_waited_for_the_switch_holds_the_same_car_as_those_after_it() {
    let mut t = test_db(Options::default());
    let (car, shadow) = car_and_shadow(&t);
    let (in_tx, in_rx) = channel::<()>();
    let (go_tx, go_rx) = channel::<()>();
    let (go_rx, waiter) = (Cell::new(Some(go_rx)), RefCell::new(None));
    // the switch holds the car when it says it swaps the folders: a use comes then, and waits
    t.db.adopt_car_with(car, &shadow, &|p| {
        let AdoptProgress::Swapping(_) = p else { return };
        let (db, in_tx, go_rx) = (t.db.clone(), in_tx.clone(), go_rx.take().unwrap());
        let (waits_tx, waits_rx) = channel::<()>();
        *waiter.borrow_mut() = Some(std::thread::spawn(move || {
            let waits = || waits_tx.send(()).unwrap();
            db.with_car_store_waited_for_tests(car, waits, || {
                in_tx.send(()).unwrap();
                go_rx.recv().unwrap();
            });
        }));
        waits_rx.recv().unwrap();
    })
    .unwrap();
    in_rx.recv().unwrap();
    assert!(t.db.car_store_wanted(car), "the use that waited holds another lock than the next one takes");
    go_tx.send(()).unwrap();
    waiter.take().unwrap().join().unwrap();
    // the new history is read, and written
    assert_eq!(t.db.count::<Drive>(car).unwrap(), 2);
    t.db.upsert(car, &[drive(car, 9, DAY0 + 12 * H, 35, 31.4, Source::Live)]).unwrap();
    drop(shadow);
    t.reopen(Options::default());
    assert_eq!(t.db.count::<Drive>(car).unwrap(), 3);
}

/// The same for a switch, one finished in place and a car's folder read again: the car is opened once, its old
/// tables are let go and the new ones read.
#[test]
fn a_car_whose_folder_was_swapped_is_not_opened_a_second_time() {
    let t = test_db(Options::default());
    let (car, shadow) = car_and_shadow(&t);
    let opened = t.db.stats().cars_opened;
    t.db.crash_at(Some(db::Crash::BetweenSwapRenames));
    assert!(t.db.adopt_car(car, &shadow).is_err());
    assert_eq!(t.db.stats().open_bytes, 0, "nothing of the folder before is kept");
    drop(shadow);
    assert!(t.db.finish_pending_adopt().unwrap());
    assert_eq!(t.db.count::<Drive>(car).unwrap(), 2);
    t.db.reload_car(car).unwrap();
    assert_eq!(t.db.count::<Drive>(car).unwrap(), 2);
    t.db.remove_shadow(".full-rebuild").unwrap();
    let (shadow, _) = t.db.shadow(".full-rebuild", car).unwrap();
    t.db.adopt_car(car, &shadow).unwrap();
    assert_eq!(t.db.count::<Drive>(car).unwrap(), 2);
    assert_eq!(t.db.stats().cars_opened, opened);
}
