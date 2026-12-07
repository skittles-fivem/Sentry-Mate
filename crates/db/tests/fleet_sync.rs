//! The fleet's writes and reads under load: every change waiting is written with one sync (group commit), a read
//! never waits for a sync and sees only what is on disk, a failed sync fails every change it carried and shows none
//! of them, and a reopened db holds every change acknowledged, in the order it was made.
//!
//! A test hook ([`db::Db::fleet_sync_hook`]) runs before each write of the fleet's journal: it parks or slows the
//! sync, or fails it, so these timings don't depend on the disk.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use db::{Error, FleetQuery, Options, StateRow};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex, mpsc};
use std::time::{Duration, Instant};

fn now(car: model::CarId, at_ms: u64) -> model::Now {
    model::Now { car, at_ms, ..Default::default() }
}

/// Every car's entry, by id.
fn entries(db: &db::Db) -> Vec<db::FleetEntry> {
    let mut out: Vec<db::FleetEntry> =
        db.car_ids().unwrap().into_iter().map(|id| db.entry(id).unwrap().unwrap()).collect();
    out.sort_by_key(|e| e.car.id);
    out
}

#[test]
fn reads_do_not_wait_for_a_fleet_sync() {
    let t = test_db(Options::default());
    let car = t.db.create_car(new_car("A", &["key-a"])).unwrap().id;
    let other = t.db.create_car(new_car("B", &["key-b"])).unwrap().id;
    t.db.set_now(now(car, DAY0)).unwrap();
    // the next sync parks until it is let go
    let (parked_tx, parked_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let (parked_tx, go_rx) = (Mutex::new(parked_tx), Mutex::new(go_rx));
    t.db.fleet_sync_hook(Some(Arc::new(move || {
        parked_tx.lock().unwrap().send(()).unwrap();
        go_rx.lock().unwrap().recv().unwrap();
        Ok(())
    })));
    let db = t.db.clone();
    let writer = std::thread::spawn(move || db.set_now(now(car, DAY0 + 1_000)));
    parked_rx.recv_timeout(Duration::from_secs(10)).expect("the write reaches its sync");
    // reads from another thread while the sync is parked, timed from the reader's own start (not its spawning: a
    // busy machine can be slow to run a new thread, whatever the fleet's locks do)
    let db = t.db.clone();
    let (read_tx, read_rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let start = Instant::now();
        let key = db.car_for_key("key-a").unwrap();
        let entry = db.entry(car).unwrap();
        let rec = db.car(car).unwrap();
        let ids = db.car_ids().unwrap();
        let page = db.fleet(&FleetQuery::default()).unwrap();
        let fleet_took = start.elapsed();
        // a car's table read for the first time (its summary checked against it): it opens a file, so it gets a
        // limit of its own
        let start = Instant::now();
        let rows = db.count::<StateRow>(other).unwrap();
        read_tx.send((fleet_took, start.elapsed())).unwrap();
        (key, entry, rec, ids, page, rows)
    });
    // (a read that waited for the sync would never return while it is parked: this only bounds how long that takes
    // to show)
    let took = read_rx.recv_timeout(Duration::from_secs(10));
    // (let the sync go whatever happened, so a failure here never hangs)
    t.db.fleet_sync_hook(None);
    go_tx.send(()).unwrap();
    let (key, entry, rec, ids, page, rows) = reader.join().unwrap();
    writer.join().unwrap().unwrap();
    let (fleet_took, count_took) = took.expect("the reads returned while a fleet sync was parked");
    eprintln!("reads while a sync is parked: the fleet's {fleet_took:?}, a car's table {count_took:?}");
    assert!(fleet_took <= Duration::from_millis(50), "the fleet's reads took {fleet_took:?} while a sync was parked");
    assert!(count_took <= Duration::from_secs(2), "a car's table took {count_took:?} while a sync was parked");
    assert_eq!(key, Some(car));
    assert!(rec.is_some());
    assert_eq!(ids, vec![car, other]);
    assert_eq!(page.cars.len(), 2);
    assert_eq!(rows, 0);
    // what was read is what was on disk then: not the Now still being written
    assert_eq!(entry.unwrap().summary.now.map(|n| n.at_ms), Some(DAY0));
    assert_eq!(t.db.entry(car).unwrap().unwrap().summary.now.map(|n| n.at_ms), Some(DAY0 + 1_000));
}

#[test]
fn many_writers_share_a_few_syncs() {
    let t = test_db(Options::default());
    let cars: Vec<model::CarId> =
        (0..256).map(|i| t.db.create_car(new_car(&format!("Car {i}"), &[&format!("key-{i}")])).unwrap().id).collect();
    // each sync takes 5 ms more, as a slow disk's would
    let syncs = Arc::new(AtomicU64::new(0));
    let counted = syncs.clone();
    t.db.fleet_sync_hook(Some(Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(5));
        Ok(())
    })));
    let start_line = Arc::new(Barrier::new(cars.len() + 1));
    let threads: Vec<_> = cars
        .iter()
        .map(|&car| {
            let (db, start_line) = (t.db.clone(), start_line.clone());
            std::thread::spawn(move || {
                start_line.wait();
                let start = Instant::now();
                db.set_now(now(car, DAY0 + u64::from(car))).unwrap();
                start.elapsed()
            })
        })
        .collect();
    start_line.wait();
    let start = Instant::now();
    let each: Vec<Duration> = threads.into_iter().map(|h| h.join().unwrap()).collect();
    let all = start.elapsed();
    t.db.fleet_sync_hook(None);
    let syncs = syncs.load(Ordering::SeqCst);
    let slowest = each.iter().max().copied().unwrap_or_default();
    eprintln!("256 writers, 5 ms a sync: {syncs} syncs, all done in {all:?}, the slowest writer {slowest:?}");
    for &car in &cars {
        assert_eq!(t.db.entry(car).unwrap().unwrap().summary.now.map(|n| n.at_ms), Some(DAY0 + u64::from(car)));
    }
    // (the number of syncs is what shows the writes shared them; the time only bounds a stall, generously, since
    // starting 256 threads on a busy machine can take a while whatever the fleet does)
    assert!(syncs <= 32, "{syncs} syncs for 256 writes");
    assert!(all <= Duration::from_secs(5), "256 writes took {all:?}");
}

#[test]
fn a_reopened_fleet_has_every_change_in_order() {
    // folded often, so a fold comes between batches too
    let opts = Options { fold_min_bytes: 1, ..Options::default() };
    let mut t = test_db(opts.clone());
    let cars: Vec<model::CarId> =
        (0..4).map(|i| t.db.create_car(new_car(&format!("Car {i}"), &[&format!("key-{i}")])).unwrap().id).collect();
    t.db.fleet_sync_hook(Some(Arc::new(|| {
        std::thread::sleep(Duration::from_millis(1));
        Ok(())
    })));
    // many writers on the same few cars: each change replaces the car's whole entry, so the last one written wins
    // only if the journal has them in the order they were made
    let start_line = Arc::new(Barrier::new(32));
    let threads: Vec<_> = (0..32u64)
        .map(|i| {
            let (db, start_line, cars) = (t.db.clone(), start_line.clone(), cars.clone());
            std::thread::spawn(move || {
                start_line.wait();
                let mut rng = Rng::new(i + 1);
                for n in 0..20u64 {
                    let car = *rng.pick(&cars);
                    let mut c = db.car(car).unwrap().unwrap();
                    if n % 3 == 0 {
                        c.name = format!("Car {car} by {i}.{n}");
                        db.update_car(c).unwrap();
                    } else {
                        db.set_now(now(car, DAY0 + rng.u64() % 100_000)).unwrap();
                    }
                }
            })
        })
        .collect();
    for h in threads {
        h.join().unwrap();
    }
    t.db.fleet_sync_hook(None);
    let before = entries(&t.db);
    t.reopen(opts);
    assert_eq!(entries(&t.db), before);
}

#[test]
fn an_error_waits_for_the_changes_it_was_worked_out_from() {
    let t = test_db(Options::default());
    let a = t.db.create_car(new_car("A", &["key-a"])).unwrap().id;
    let b = t.db.create_car(new_car("B", &["key-b"])).unwrap().id;
    // the next sync parks until it is let go, then fails
    let (parked_tx, parked_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let (parked_tx, go_rx) = (Mutex::new(parked_tx), Mutex::new(go_rx));
    let calls = Arc::new(AtomicU64::new(0));
    let counted = calls.clone();
    t.db.fleet_sync_hook(Some(Arc::new(move || {
        if counted.fetch_add(1, Ordering::SeqCst) > 0 {
            return Ok(());
        }
        parked_tx.lock().unwrap().send(()).unwrap();
        go_rx.lock().unwrap().recv().unwrap();
        Err(Error::Io(std::io::Error::other("the disk is gone")))
    })));
    // A takes key-x; its write parks
    let mut a_car = t.db.car(a).unwrap().unwrap();
    a_car.vehicle_keys = vec!["key-x".into()];
    let db = t.db.clone();
    let first = std::thread::spawn(move || db.update_car(a_car));
    parked_rx.recv_timeout(Duration::from_secs(10)).expect("the write reaches its sync");
    // B wants key-x too: taken by A's change, which isn't on disk yet
    let mut b_car = t.db.car(b).unwrap().unwrap();
    b_car.vehicle_keys = vec!["key-x".into()];
    let (db, retry) = (t.db.clone(), b_car.clone());
    let (b_tx, b_rx) = mpsc::channel();
    std::thread::spawn(move || b_tx.send(db.update_car(b_car)).unwrap());
    std::thread::sleep(Duration::from_millis(100));
    go_tx.send(()).unwrap();
    let e = first.join().unwrap().expect_err("A's write failed");
    assert!(e.to_string().contains("the disk is gone"), "{e}");
    match b_rx.recv_timeout(Duration::from_secs(10)).expect("B's call returned") {
        // the error B's decision stood on was never on disk: B fails with the write's error, not KeyTaken
        Err(e) => assert!(e.to_string().contains("the disk is gone"), "{e}"),
        // (B came after the failed write on a slow machine: key-x was free)
        Ok(()) => eprintln!("B decided after A's write failed"),
    }
    // key-x is free again: B gets it
    t.db.update_car(retry).unwrap();
    assert_eq!(t.db.car_for_key("key-x").unwrap(), Some(b));
}

#[test]
fn a_panic_during_a_fleet_sync_fails_every_waiting_writer() {
    let t = test_db(Options::default());
    let cars: Vec<model::CarId> =
        (0..5).map(|i| t.db.create_car(new_car(&format!("Car {i}"), &[&format!("key-{i}")])).unwrap().id).collect();
    for &car in &cars {
        t.db.set_now(now(car, DAY0)).unwrap();
    }
    // the first sync parks until the others are waiting behind it, then panics
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let go_rx = Mutex::new(go_rx);
    t.db.fleet_sync_hook(Some(Arc::new(move || {
        go_rx.lock().unwrap().recv().unwrap();
        panic!("the sync crashed");
    })));
    let base = t.db.stats();
    let (done_tx, done_rx) = mpsc::channel();
    let spawn = |car: model::CarId| {
        let (db, done_tx) = (t.db.clone(), done_tx.clone());
        std::thread::spawn(move || {
            let r = db.set_now(now(car, DAY0 + 1));
            done_tx.send(r.map_err(|e| e.to_string())).unwrap();
        })
    };
    let first = spawn(cars[0]);
    let wait_for = |commits: u64| {
        let start = Instant::now();
        while t.db.stats().fleet_commits < base.fleet_commits + commits {
            assert!(start.elapsed() < Duration::from_secs(10), "the changes were never taken in");
            std::thread::yield_now();
        }
    };
    wait_for(1);
    let rest: Vec<_> = cars[1..].iter().map(|&car| spawn(car)).collect();
    wait_for(5);
    go_tx.send(()).unwrap();
    assert!(first.join().is_err(), "the leader's thread panicked");
    for _ in &cars[1..] {
        let r = done_rx.recv_timeout(Duration::from_secs(10)).expect("a writer behind the panic returned");
        let e = r.expect_err("a change behind a panicked sync");
        assert!(e.contains("restart Sentry Mate"), "{e}");
    }
    for h in rest {
        h.join().unwrap();
    }
    // nothing more is written, and it says so; the fleet still reads as the disk had it
    t.db.fleet_sync_hook(None);
    let e = t.db.set_now(now(cars[1], DAY0 + 2)).expect_err("a write after the panic");
    assert!(e.to_string().contains("restart Sentry Mate"), "{e}");
    for &car in &cars {
        assert_eq!(t.db.entry(car).unwrap().unwrap().summary.now.map(|n| n.at_ms), Some(DAY0));
    }
}

// -- what the db's stats tell of it --

#[test]
fn a_failed_sync_fails_every_change_it_carried() {
    let mut t = test_db(Options::default());
    let cars: Vec<model::CarId> =
        (0..9).map(|i| t.db.create_car(new_car(&format!("Car {i}"), &[&format!("key-{i}")])).unwrap().id).collect();
    for &car in &cars {
        t.db.set_now(now(car, DAY0)).unwrap();
    }
    // the first sync parks until the others are waiting behind it, the second fails
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let go_rx = Mutex::new(go_rx);
    let calls = Arc::new(AtomicU64::new(0));
    let counted = calls.clone();
    t.db.fleet_sync_hook(Some(Arc::new(move || match counted.fetch_add(1, Ordering::SeqCst) {
        0 => {
            go_rx.lock().unwrap().recv().unwrap();
            Ok(())
        }
        1 => Err(Error::Io(std::io::Error::other("the disk is gone"))),
        _ => Ok(()),
    })));
    let base = t.db.stats();
    let spawn = |car: model::CarId, at_ms: u64| {
        let db = t.db.clone();
        std::thread::spawn(move || db.set_now(now(car, at_ms)))
    };
    let first = spawn(cars[0], DAY0 + 1);
    let wait_for = |commits: u64| {
        let start = Instant::now();
        while t.db.stats().fleet_commits < base.fleet_commits + commits {
            assert!(start.elapsed() < Duration::from_secs(10), "the changes were never taken in");
            std::thread::yield_now();
        }
    };
    wait_for(1);
    let rest: Vec<_> = cars[1..].iter().map(|&car| spawn(car, DAY0 + 2)).collect();
    wait_for(9);
    go_tx.send(()).unwrap();
    first.join().unwrap().unwrap();
    for h in rest {
        let e = h.join().unwrap().expect_err("a change whose sync failed");
        assert!(e.to_string().contains("the disk is gone"), "{e}");
    }
    let after = t.db.stats();
    assert_eq!(after.fleet_commits - base.fleet_commits, 9);
    assert_eq!(after.fleet_syncs - base.fleet_syncs, 2);
    assert_eq!(after.fleet_max_batch, 8);
    // none of the failed changes shows, and the next change works
    assert_eq!(t.db.entry(cars[0]).unwrap().unwrap().summary.now.map(|n| n.at_ms), Some(DAY0 + 1));
    for &car in &cars[1..] {
        assert_eq!(t.db.entry(car).unwrap().unwrap().summary.now.map(|n| n.at_ms), Some(DAY0));
    }
    t.db.set_now(now(cars[1], DAY0 + 3)).unwrap();
    assert_eq!(t.db.entry(cars[1]).unwrap().unwrap().summary.now.map(|n| n.at_ms), Some(DAY0 + 3));
    t.db.fleet_sync_hook(None);
    let before = entries(&t.db);
    t.reopen(Options::default());
    assert_eq!(entries(&t.db), before);
}

#[test]
fn a_backup_is_not_held_off_by_writes_that_keep_coming() {
    let t = test_db(Options::default());
    let cars: Vec<model::CarId> =
        (0..8).map(|i| t.db.create_car(new_car(&format!("Car {i}"), &[&format!("key-{i}")])).unwrap().id).collect();
    // each sync takes 5 ms, so the writers whose changes were just written take in new ones meanwhile
    let syncs = Arc::new(AtomicU64::new(0));
    let counted = syncs.clone();
    t.db.fleet_sync_hook(Some(Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(5));
        Ok(())
    })));
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Vec<_> = cars
        .iter()
        .map(|&car| {
            let (db, stop) = (t.db.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut at = DAY0;
                while !stop.load(Ordering::SeqCst) {
                    at += 1;
                    db.set_now(now(car, at)).unwrap();
                }
                at
            })
        })
        .collect();
    let start = Instant::now();
    while syncs.load(Ordering::SeqCst) < 4 {
        assert!(start.elapsed() < Duration::from_secs(10), "the writes never started");
        std::thread::yield_now();
    }
    let db = t.db.clone();
    let (done_tx, done_rx) = mpsc::channel();
    let backup = std::thread::spawn(move || {
        let start = Instant::now();
        let r = db.backup(std::io::sink()).map(|_| ());
        done_tx.send(start.elapsed()).unwrap();
        r
    });
    let took = done_rx.recv_timeout(Duration::from_secs(10));
    // (stop the writers whatever happened, so a failure here never hangs)
    stop.store(true, Ordering::SeqCst);
    let last: Vec<u64> = writers.into_iter().map(|h| h.join().unwrap()).collect();
    backup.join().unwrap().unwrap();
    t.db.fleet_sync_hook(None);
    let took = took.expect("the backup finished while the writes kept coming");
    eprintln!("a backup while 8 writers keep writing (5 ms a sync): {took:?}");
    for (&car, &at) in cars.iter().zip(&last) {
        assert_eq!(t.db.entry(car).unwrap().unwrap().summary.now.map(|n| n.at_ms), Some(at));
    }
}

#[test]
fn the_stats_count_the_fleet_commits_and_syncs() {
    let t = test_db(Options::default());
    let car = t.db.create_car(new_car("A", &["key-a"])).unwrap().id;
    let base = t.db.stats();
    assert!(t.db.set_now(now(car, DAY0)).unwrap());
    // an older Now is no change: nothing written; nor is the very Now kept
    assert!(!t.db.set_now(now(car, DAY0 - 1)).unwrap());
    assert!(!t.db.set_now(now(car, DAY0)).unwrap());
    let s = t.db.stats();
    assert_eq!((s.fleet_commits - base.fleet_commits, s.fleet_syncs - base.fleet_syncs), (1, 1));
    assert!(s.fleet_max_batch >= 1);
}

/// A car's table read for the first time checks the car's summary against it from the fleet as the disk holds it:
/// agreeing, it writes nothing and waits for no write, not even for a change of the same car still waiting for its
/// sync. That change is not reported written by the read that skipped: the read returns while the sync is parked, the
/// change does not show, and when its sync then fails, only its own caller hears it.
#[test]
fn a_table_check_that_agrees_skips_a_pending_change_of_its_car() {
    let t = test_db(Options::default());
    let car = t.db.create_car(new_car("A", &["key-a"])).unwrap().id;
    t.db.set_now(now(car, DAY0)).unwrap();
    // the next sync parks until it is let go, and then fails
    let (parked_tx, parked_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let (parked_tx, go_rx) = (Mutex::new(parked_tx), Mutex::new(go_rx));
    t.db.fleet_sync_hook(Some(Arc::new(move || {
        parked_tx.lock().unwrap().send(()).unwrap();
        go_rx.lock().unwrap().recv().unwrap();
        Err(Error::Io(std::io::Error::other("the disk is gone")))
    })));
    let db = t.db.clone();
    let writer = std::thread::spawn(move || db.set_now(now(car, DAY0 + 1_000)));
    parked_rx.recv_timeout(Duration::from_secs(10)).expect("the write reaches its sync");
    let base = t.db.stats();
    // the car's table read for the first time while its change is parked (a check that waited for that change would
    // not return until it is let go: the time given only bounds how long a failure takes to show)
    let db = t.db.clone();
    let (read_tx, read_rx) = mpsc::channel();
    let reader = std::thread::spawn(move || read_tx.send(db.count::<StateRow>(car)).unwrap());
    let read = read_rx.recv_timeout(Duration::from_secs(30));
    let skipped = t.db.stats();
    let shown = t.db.entry(car).unwrap().unwrap().summary.now.map(|n| n.at_ms);
    let pending = !writer.is_finished();
    // (let the sync go whatever happened, so a failure here never hangs)
    t.db.fleet_sync_hook(None);
    go_tx.send(()).unwrap();
    reader.join().unwrap();
    let written = writer.join().unwrap();
    assert_eq!(read.expect("the check waited for the car's change still waiting for its sync").unwrap(), 0);
    assert_eq!(skipped.tables_read - base.tables_read, 1);
    assert_eq!(skipped.table_checks_unwritten - base.table_checks_unwritten, 1, "the check went through a write");
    assert_eq!(skipped.fleet_commits, base.fleet_commits, "the check took a change in");
    assert!(pending, "the change ended before its sync was let go");
    assert_eq!(shown, Some(DAY0), "the change still waiting for its sync shows");
    // the failed sync is its own caller's alone; the summary is as the disk holds it
    let e = written.expect_err("a change whose sync failed");
    assert!(e.to_string().contains("the disk is gone"), "{e}");
    assert_eq!(t.db.entry(car).unwrap().unwrap().summary.now.map(|n| n.at_ms), Some(DAY0));
}

/// A table whose files are gone while the summary counts rows in it is reported damaged by the check made from the
/// fleet as the disk holds it, writing nothing to the fleet (never mended to zero).
#[test]
fn a_lost_table_is_damaged_without_a_write_of_the_fleet() {
    let mut t = test_db(Options::default());
    let car = t.db.create_car(new_car("A", &["key-a"])).unwrap().id;
    let rows: Vec<model::Drive> =
        (0..2).map(|i| drive(car, DAY0 + i * 3_600_000, DAY0 + i * 3_600_000, 10, 5.0, model::Source::Live)).collect();
    t.db.upsert(car, &rows).unwrap();
    t.reopen(Options::default());
    let dir = t.data.join("db/cars").join(car.to_string());
    for f in ["drives.snap", "drives.log"] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    let base = t.db.stats();
    let e = t.db.count::<model::Drive>(car).expect_err("a lost table");
    assert!(matches!(e, Error::Damaged { .. }), "{e}");
    assert!(e.to_string().contains("counts 2 rows"), "{e}");
    assert_eq!(t.db.stats().fleet_commits, base.fleet_commits);
    assert_eq!(t.db.entry(car).unwrap().unwrap().summary.tally.can.drives, 2);
}
