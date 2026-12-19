//! A car's history built beside the one in use and switched to: the shadow starts from the car's folder without its
//! SMO series, the switch takes the newest API and import series along, the summary follows the new tables, and a
//! crash between the two renames is finished on the next open.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use db::{Options, Query};
use model::{Drive, Sample, Source, Stream};

const H: u64 = 3_600_000;

fn lons(db: &db::Db, car: u32, stream: Stream) -> Vec<f64> {
    db.read_points::<Sample>(car, stream, DAY0, DAY0 + DAY_MS).unwrap().iter().filter_map(|s| s.lon).collect()
}

/// A car with a CAN drive, an imported drive, SMO samples at longitude -50 and Tesla API samples.
fn car_with_history(t: &TestDb) -> u32 {
    let car = t.db.create_car(new_car("Model Y", &["key-a"])).unwrap().id;
    t.db.upsert(car, &[drive(car, 7, DAY0 + 8 * H, 35, 31.4, Source::Live)]).unwrap();
    t.db.upsert(car, &[drive(car, 1 << 63 | 5, DAY0 + 2 * H, 20, 12.0, Source::Teslamate)]).unwrap();
    let mut smo = samples(DAY0 + 8 * H, 60);
    for s in &mut smo {
        s.lon = Some(-50.0);
    }
    t.db.write_points(car, Stream::Smo, DAY0 + 8 * H, DAY0 + 9 * H, &smo).unwrap();
    t.db.write_points(car, Stream::TeslaApi, DAY0 + 10 * H, DAY0 + 11 * H, &samples(DAY0 + 10 * H, 10)).unwrap();
    car
}

#[test]
fn a_shadow_built_beside_the_car_is_switched_to_with_the_newest_api_series() {
    let t = test_db(Options::default());
    let car = car_with_history(&t);
    let (shadow, bytes) = t.db.shadow(".full-rebuild", car).unwrap();
    assert!(bytes > 0);
    assert!(lons(&shadow, car, Stream::Smo).is_empty(), "SMO's series is made again, not copied");
    assert_eq!(shadow.read_points::<Sample>(car, Stream::TeslaApi, DAY0, DAY0 + DAY_MS).unwrap().len(), 10);
    assert_eq!(shadow.count::<Drive>(car).unwrap(), 2);

    // made again there: the CAN drive moved, the samples where they belong
    shadow.delete_window(car, 0, u64::MAX).unwrap();
    shadow.upsert(car, &[drive(car, 8, DAY0 + 9 * H, 35, 31.4, Source::Live)]).unwrap();
    let mut smo = samples(DAY0 + 8 * H, 60);
    for s in &mut smo {
        s.lon = Some(-30.0);
    }
    shadow.write_points(car, Stream::Smo, DAY0 + 8 * H, DAY0 + 9 * H, &smo).unwrap();
    // meanwhile the history in use is read, and the Tesla API sends more
    assert_eq!(lons(&t.db, car, Stream::Smo)[0], -50.0);
    t.db.write_points(car, Stream::TeslaApi, DAY0 + 12 * H, DAY0 + 13 * H, &samples(DAY0 + 12 * H, 5)).unwrap();

    t.db.adopt_car(car, &shadow).unwrap();
    assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == -30.0));
    assert_eq!(t.db.read_points::<Sample>(car, Stream::TeslaApi, DAY0, DAY0 + DAY_MS).unwrap().len(), 15);
    let ids: Vec<u64> = t.db.list::<Drive>(car, &Query::default()).unwrap().items.iter().map(|d| d.id).collect();
    assert!(ids.contains(&8) && !ids.contains(&7) && ids.contains(&(1 << 63 | 5)), "{ids:?}");
    let e = t.db.entry(car).unwrap().unwrap();
    assert_eq!((e.summary.tally.can.drives, e.summary.tally.teslamate.drives), (1, 1), "{:?}", e.summary.tally);
    assert_eq!(e.car.name, "Model Y", "the record stays the one in use");
    assert!(!t.db.car_folder_exists(0));
    t.db.remove_shadow(".full-rebuild").unwrap();
    assert!(!t.data.join(".full-rebuild").exists());
    // and it all opens again
    let mut t = t;
    t.reopen(Options::default());
    assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == -30.0));
}

#[test]
fn a_switch_a_crash_cut_off_between_its_renames_is_finished_on_the_next_open() {
    let mut t = test_db(Options::default());
    let car = car_with_history(&t);
    let (shadow, _) = t.db.shadow(".full-rebuild", car).unwrap();
    shadow.delete_window(car, 0, u64::MAX).unwrap();
    let mut smo = samples(DAY0 + 8 * H, 60);
    for s in &mut smo {
        s.lon = Some(-30.0);
    }
    shadow.write_points(car, Stream::Smo, DAY0 + 8 * H, DAY0 + 9 * H, &smo).unwrap();
    t.db.crash_at(Some(db::Crash::BetweenSwapRenames));
    assert!(t.db.adopt_car(car, &shadow).is_err());
    assert!(!t.db.car_folder_exists(car), "the old folder is out, the new one not yet in");
    drop(shadow);
    t.reopen(Options::default());
    assert!(t.db.car_folder_exists(car));
    assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == -30.0));
    assert_eq!(t.db.read_points::<Sample>(car, Stream::TeslaApi, DAY0, DAY0 + DAY_MS).unwrap().len(), 10);
}

#[test]
fn a_shadow_is_never_named_outside_the_rule() {
    let t = test_db(Options::default());
    let car = car_with_history(&t);
    assert!(t.db.shadow("db", car).is_err());
    assert!(t.db.shadow("../x", car).is_err());
    assert!(t.db.shadow(".x", 99).is_err());
    assert!(t.db.open_shadow(".nothing").unwrap().is_none());
}

#[test]
fn the_car_is_read_and_written_while_a_switch_copies_its_api_series() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let t = test_db(Options::default());
    let car = car_with_history(&t);
    // twenty days of Tesla API samples: twenty files and more for the switch to copy
    for d in 1..=20 {
        let t0 = DAY0 + d * DAY_MS;
        t.db.write_points(car, Stream::TeslaApi, t0, t0 + H, &samples(t0, 10)).unwrap();
    }
    let (shadow, _) = t.db.shadow(".full-rebuild", car).unwrap();
    // (a file written just now is copied again under the lock: the import is older than that)
    std::thread::sleep(Duration::from_millis(2100));
    // every file copied takes a while, as on a slow disk with a big import
    t.db.pause_copies(Duration::from_millis(60));
    let api = |db: &db::Db| db.read_points::<Sample>(car, Stream::TeslaApi, 0, u64::MAX).unwrap().len();
    let done = AtomicBool::new(false);
    let (longest, (copy, rest, copied, again)) = std::thread::scope(|s| {
        // (the switch in its two parts, as adopt_car makes it: the copy with the car in use, then the rest under its
        // lock, timed apart, with the files each copied)
        let switch = s.spawn(|| {
            let files = std::cell::Cell::new(0);
            let count = |p: db::AdoptProgress| {
                if matches!(p, db::AdoptProgress::Copied(_)) {
                    files.set(files.get() + 1);
                }
            };
            let t0 = Instant::now();
            let prep = t.db.adopt_prepare(car, &shadow, &count).unwrap();
            let (copy, copied) = (t0.elapsed(), files.replace(0));
            let t1 = Instant::now();
            t.db.adopt_finish(car, &shadow, prep, &count).unwrap();
            done.store(true, Ordering::SeqCst);
            (copy, t1.elapsed(), copied, files.get())
        });
        // the car's pages read it all the while; the Tesla API sends more meanwhile, which the switch takes along
        let mut longest = Duration::ZERO;
        let mut sent = false;
        while !done.load(Ordering::SeqCst) {
            let t0 = Instant::now();
            let n = api(&t.db);
            let read = t0.elapsed();
            // (on the first read, which no part of the switch can hold up: the copy takes the car's lock not at all
            // and lasts over a second, so the write lands while it copies however slow the runner)
            if !sent {
                assert_eq!(n, 210, "the history in use, read while the switch copies");
                let t1 = DAY0 + 30 * DAY_MS;
                t.db.write_points(car, Stream::TeslaApi, t1, t1 + H, &samples(t1, 5)).unwrap();
                sent = true;
            }
            longest = longest.max(read);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(sent);
        (longest, switch.join().unwrap())
    });
    assert!(copy >= Duration::from_millis(1200), "the copy was slow: {copy:?}");
    // under the car's lock only what changed since is copied again (the day the API sent meanwhile), not the twenty
    // days: the locked part stays short however big the series
    assert!(again * 2 < copied, "{again} files copied again under the car's lock, of {copied}");
    // a read waits for the rest of the switch at most (what changed since the copy, copied again under the car's
    // lock, and the folders swapped: its own time on a slow runner), never for the copy, which reads went on through
    // every 10 ms
    assert!(
        longest < rest + copy / 2,
        "a read waited {longest:?} (the copy took {copy:?}, the rest of the switch {rest:?})"
    );
    t.db.pause_copies(Duration::ZERO);
    assert_eq!(api(&t.db), 215, "what came while the switch copied is in the new history");
    let mut t = t;
    t.reopen(Options::default());
    assert_eq!(api(&t.db), 215);
}

/// A switch cut off between its renames while the db stays open is finished without a reopen, and the car reads
/// its new folder.
#[test]
fn a_switch_cut_off_between_its_renames_is_finished_in_place() {
    let t = test_db(Options::default());
    let car = car_with_history(&t);
    let (shadow, _) = t.db.shadow(".full-rebuild", car).unwrap();
    shadow.upsert(car, &[drive(car, 8, DAY0 + 9 * H, 35, 31.4, Source::Live)]).unwrap();
    t.db.crash_at(Some(db::Crash::BetweenSwapRenames));
    assert!(t.db.adopt_car(car, &shadow).is_err());
    assert!(t.db.adopt_pending().unwrap());
    drop(shadow);
    assert!(t.db.finish_pending_adopt().unwrap());
    assert!(!t.db.adopt_pending().unwrap());
    assert!(t.db.car_folder_exists(car));
    assert_eq!(t.db.count::<Drive>(car).unwrap(), 3);
    assert!(!t.db.finish_pending_adopt().unwrap());
}

// ---- a power cut, a kill and a failed sync (what the copy stands on is on the disk before it stands on it)

use std::path::PathBuf;
use vault::disk::{Op, Watch, watch};

const SHADOW: &str = ".full-rebuild";

fn stopped() -> std::io::Error {
    std::io::Error::other("stopped here (a test)")
}

/// Stops the watched folder's every step from the first that `at` picks on, as a kill does.
fn kill_at(w: &Watch, at: impl Fn(&Op) -> bool + Send + Sync + 'static) {
    let dead = std::sync::atomic::AtomicBool::new(false);
    w.stop_at(move |op| {
        if at(op) {
            dead.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        dead.load(std::sync::atomic::Ordering::SeqCst).then(stopped)
    });
}

/// The car's history with its SMO samples made again at longitude -30 in a shadow.
fn shadow_made(t: &TestDb, car: u32) -> db::Db {
    let (shadow, _) = t.db.shadow(SHADOW, car).unwrap();
    let mut smo = samples(DAY0 + 8 * H, 60);
    for s in &mut smo {
        s.lon = Some(-30.0);
    }
    shadow.write_points(car, Stream::Smo, DAY0 + 8 * H, DAY0 + 9 * H, &smo).unwrap();
    shadow
}

/// Everything no log gives, and the drives: whole, whichever history the car is on.
fn nothing_lost(db: &db::Db, car: u32) {
    assert_eq!(db.read_points::<Sample>(car, Stream::TeslaApi, DAY0, DAY0 + DAY_MS).unwrap().len(), 10);
    let mut sources: Vec<Source> =
        db.list::<Drive>(car, &Query::default()).unwrap().items.iter().map(|d| d.source).collect();
    sources.sort_by_key(|s| format!("{s:?}"));
    assert_eq!(sources, [Source::Live, Source::Teslamate]);
    assert_eq!(db.entry(car).unwrap().unwrap().car.name, "Model Y");
}

#[test]
fn a_shadows_copy_is_on_the_disk_before_anything_stands_on_it() {
    let t = test_db(Options::default());
    let car = car_with_history(&t);
    let w = watch(&t.data);
    let (shadow, _) = t.db.shadow(SHADOW, car).unwrap();
    assert!(w.ops().iter().filter(|o| matches!(o, Op::Copy(_))).count() >= 5, "{:?}", w.ops());
    drop(shadow);
    // the power goes the instant the copy is said to be made
    assert_eq!(w.power_cut(), 0, "{:#?}", Watch::at_risk(&w.ops()));
    let shadow = t.db.open_shadow(SHADOW).unwrap().unwrap();
    nothing_lost(&shadow, car);
}

#[test]
fn a_power_cut_in_the_copy_leaves_the_car_and_the_copy_is_made_again() {
    let mut t = test_db(Options::default());
    let car = car_with_history(&t);
    let w = watch(&t.data);
    let n = std::sync::atomic::AtomicUsize::new(0);
    kill_at(&w, move |op| matches!(op, Op::Copy(_)) && n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 3);
    assert!(t.db.shadow(SHADOW, car).is_err());
    w.power_cut();
    t.reopen(Options::default());
    nothing_lost(&t.db, car);
    let shadow = shadow_made(&t, car);
    t.db.adopt_car(car, &shadow).unwrap();
    nothing_lost(&t.db, car);
}

#[test]
fn a_switch_notes_nothing_before_its_copy_is_on_the_disk_and_deletes_nothing_before_its_swap_is() {
    let t = test_db(Options::default());
    let car = car_with_history(&t);
    let w = watch(&t.data);
    let shadow = shadow_made(&t, car);
    t.db.adopt_car(car, &shadow).unwrap();
    let ops = w.ops();
    let dbd = t.data.join("db");
    let at = |what: &str, f: &dyn Fn(&Op) -> bool| ops.iter().position(f).unwrap_or_else(|| panic!("no {what}"));
    let note = at("note", &|o| matches!(o, Op::Rename(_, to) if *to == dbd.join("adopt")));
    let (content, entry) = Watch::at_risk(&ops[..note]);
    assert!(content.is_empty() && entry.is_empty(), "noted with these not on the disk: {content:?} {entry:?}");
    let out = at("old folder out", &|o| matches!(o, Op::Rename(from, _) if *from == dbd.join(format!("cars/{car}"))));
    let into = at("new folder in", &|o| matches!(o, Op::Rename(_, to) if *to == dbd.join(format!("cars/{car}"))));
    let noted = note + ops[note..].iter().position(|o| *o == Op::SyncDir(dbd.clone())).unwrap();
    let placed = into + ops[into..].iter().position(|o| *o == Op::SyncDir(dbd.join("cars"))).unwrap();
    let gone = at("old folder deleted", &|o| matches!(o, Op::Remove(p) if p.starts_with(dbd.join("trash"))));
    assert!(noted < out && out < into && placed < gone, "{noted} {out} {into} {placed} {gone}");
    w.end();
}

/// A power cut at each point of a switch, then a start: the car is whole, on its old history before the first rename
/// and on its new one after it.
fn power_cut_in_a_switch(what: &str, lon: f64, at: fn(&Op, &PathBuf) -> bool) {
    let mut t = test_db(Options::default());
    let car = car_with_history(&t);
    let shadow = shadow_made(&t, car);
    let w = watch(&t.data);
    let dbd = t.data.join("db");
    kill_at(&w, move |op| at(op, &dbd));
    assert!(t.db.adopt_car(car, &shadow).is_err(), "{what}");
    drop(shadow);
    w.power_cut();
    t.reopen(Options::default());
    assert!(!t.db.adopt_pending().unwrap(), "{what}");
    nothing_lost(&t.db, car);
    assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == lon), "{what}: on the wrong history");
    assert!(!t.data.join("db/trash").exists(), "{what}");
}

#[test]
fn a_power_cut_in_a_switchs_copy() {
    power_cut_in_a_switch(
        "in its copy",
        -50.0,
        |o, _| matches!(o, Op::Sync(p) if p.to_string_lossy().contains("tesla-api")),
    );
}

#[test]
fn a_power_cut_before_a_switchs_note() {
    power_cut_in_a_switch(
        "the copy on the disk, not noted",
        -50.0,
        |o, d| matches!(o, Op::Rename(_, to) if *to == d.join("adopt")),
    );
}

#[test]
fn a_power_cut_after_a_switchs_note() {
    power_cut_in_a_switch(
        "noted, before the renames",
        // (the switch had done nothing yet: the history in use stays, and the switch is made again)
        -50.0,
        |o, d| matches!(o, Op::Rename(_, to) if to.starts_with(d.join("trash"))),
    );
}

#[test]
fn a_power_cut_between_a_switchs_renames() {
    power_cut_in_a_switch(
        "between the renames",
        -30.0,
        |o, d| matches!(o, Op::Rename(from, to) if to.starts_with(d.join("cars")) && !from.starts_with(d)),
    );
}

#[test]
fn a_power_cut_as_a_switchs_old_folder_goes() {
    power_cut_in_a_switch(
        "switched, the old folder going",
        -30.0,
        |o, d| matches!(o, Op::Remove(p) if p.starts_with(d.join("trash"))),
    );
}

/// A disk that fails a sync of the copy (full, or going): the switch stops, says so, and the car keeps its history;
/// once it writes again the switch goes through.
#[test]
fn a_failed_sync_stops_the_switch_with_the_old_history_in_place() {
    for folder in [false, true] {
        let t = test_db(Options::default());
        let car = car_with_history(&t);
        let shadow = shadow_made(&t, car);
        let w = watch(&t.data);
        w.stop_at(move |op| match op {
            Op::Sync(p) if !folder && p.to_string_lossy().contains("tesla-api") => Some(stopped()),
            // (after the copy: the folders' own sync just before the note)
            Op::SyncDir(p) if folder && p.ends_with(format!("{SHADOW}/db/cars")) => Some(stopped()),
            _ => None,
        });
        let e = t.db.adopt_car(car, &shadow).unwrap_err().to_string();
        assert!(e.contains("could not be written to the disk, so the car keeps the one it has"), "{e}");
        assert!(!t.db.adopt_pending().unwrap());
        nothing_lost(&t.db, car);
        assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == -50.0));
        w.end();
        t.db.adopt_car(car, &shadow).unwrap();
        nothing_lost(&t.db, car);
        assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == -30.0));
    }
}

/// A kill at any file of a shadow's removal: the shadow is whole or not there, never a part of it that opens; what is
/// left goes at the next start.
#[test]
fn a_shadow_half_removed_is_never_there_to_be_opened() {
    for n in [0, 1, 3, 6] {
        let mut t = test_db(Options::default());
        let car = car_with_history(&t);
        drop(shadow_made(&t, car));
        let files = |d: &std::path::Path| t.db.shadow_bytes(SHADOW) + u64::from(d.exists());
        let whole = files(&t.data.join(SHADOW));
        let w = watch(&t.data);
        let k = std::sync::atomic::AtomicUsize::new(0);
        kill_at(&w, move |op| matches!(op, Op::Remove(_)) && k.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == n);
        assert!(t.db.remove_shadow(SHADOW).is_err());
        w.end();
        let left = files(&t.data.join(SHADOW));
        assert!(left == 0 || left == whole, "{n}: {left} of {whole} bytes left under the shadow's own name");
        assert!(t.db.open_shadow(SHADOW).unwrap().is_none(), "{n}");
        t.reopen(Options::default());
        assert!(!t.data.join("db/trash").exists(), "{n}: what was left stays");
        nothing_lost(&t.db, car);
    }
}

/// A disk with no room for the trash's folder, or for the rename into it: the shadow goes all the same, and one whose
/// removal is cut off at any file is whole or not there.
#[test]
fn a_shadow_on_a_full_disk_is_removed_in_place() {
    for (folder, killed) in [(true, None), (false, None), (true, Some(1)), (true, Some(2)), (true, Some(4))] {
        let mut t = test_db(Options::default());
        let car = car_with_history(&t);
        drop(shadow_made(&t, car));
        assert!(!t.data.join("db/trash").exists());
        let w = watch(&t.data);
        let n = std::sync::atomic::AtomicUsize::new(0);
        w.stop_at(move |op| match op {
            Op::MakeDir(_) if folder => Some(std::io::ErrorKind::StorageFull.into()),
            Op::Rename(..) => Some(std::io::ErrorKind::StorageFull.into()),
            Op::Remove(_) if killed.is_some_and(|k| n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= k) => {
                Some(stopped())
            }
            _ => None,
        });
        assert_eq!(t.db.remove_shadow(SHADOW).is_ok(), killed.is_none(), "{folder} {killed:?}");
        w.end();
        assert_eq!(t.data.join(SHADOW).exists(), killed.is_some(), "{folder} {killed:?}");
        if killed != Some(1) {
            assert!(t.db.open_shadow(SHADOW).unwrap().is_none(), "{folder} {killed:?}");
            assert_eq!(t.db.shadow_car_folder(SHADOW, car).unwrap(), None);
        }
        t.reopen(Options::default());
        t.db.remove_shadow(SHADOW).unwrap();
        assert!(!t.data.join(SHADOW).exists());
        nothing_lost(&t.db, car);
    }
}

/// Files an import stores between the switch's copy and its hold: found from their stamps, copied with the car in use,
/// and none left for the hold.
#[test]
fn many_files_stored_after_a_switchs_copy_are_copied_before_its_hold() {
    let t = test_db(Options::default());
    let car = car_with_history(&t);
    let shadow = shadow_made(&t, car);
    let mut prep = t.db.adopt_prepare(car, &shadow, &|_| {}).unwrap();
    let days = 3 * db::SETTLED_COPY_FILES as u64;
    for d in 0..days {
        let at = DAY0 + (d + 5) * DAY_MS;
        t.db.write_points(car, Stream::Teslamate, at, at + H, &samples(at, 2)).unwrap();
    }
    assert!(t.db.adopt_much_left(car, &prep).unwrap());
    // (a file written just before its copy is copied again once: its stamp may not tell)
    std::thread::sleep(std::time::Duration::from_millis(2_100));
    t.db.adopt_again(car, &shadow, &mut prep, &|_| {}).unwrap();
    assert!(!t.db.adopt_much_left(car, &prep).unwrap());
    let w = watch(&t.data);
    t.db.adopt_finish(car, &shadow, prep, &|_| {}).unwrap();
    let copied = w.ops().iter().filter(|o| matches!(o, Op::Copy(_))).count();
    w.end();
    assert!(copied <= db::SETTLED_COPY_FILES, "{copied} files copied under the hold");
    let all = t.db.read_points::<Sample>(car, Stream::Teslamate, DAY0, DAY0 + (days + 6) * DAY_MS).unwrap();
    assert_eq!(all.len() as u64, 2 * days);
    nothing_lost(&t.db, car);
}

/// A folder that can't be synced at a start: the server starts, and what waits in the trash (maybe the only copy on
/// the disk) stays until a start that can tell.
#[test]
fn a_start_that_cannot_sync_keeps_the_trash_and_opens() {
    for noted in [false, true] {
        let mut t = test_db(Options::default());
        let car = car_with_history(&t);
        let trash = t.data.join("db/trash");
        if noted {
            let shadow = shadow_made(&t, car);
            t.db.crash_at(Some(db::Crash::BetweenSwapRenames));
            assert!(t.db.adopt_car(car, &shadow).is_err());
        } else {
            std::fs::create_dir_all(trash.join("shadow.full-rebuild")).unwrap();
        }
        let w = watch(&t.data);
        w.stop_at(|op| matches!(op, Op::SyncDir(_)).then(stopped));
        t.reopen(Options::default());
        w.end();
        assert!(trash.exists(), "{noted}");
        assert_eq!(t.db.adopt_pending().unwrap(), noted);
        nothing_lost(&t.db, car);
        t.reopen(Options::default());
        assert!(!trash.exists() && !t.db.adopt_pending().unwrap(), "{noted}");
        nothing_lost(&t.db, car);
    }
}

// ---- a switch that fails between its note and the note's removal: nothing written since is lost, nothing older comes

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

fn full() -> std::io::Error {
    std::io::ErrorKind::StorageFull.into()
}

/// The switch's note being written, its two renames, and its note's removal.
fn noted(o: &Op, d: &Path) -> bool {
    matches!(o, Op::Rename(_, to) if *to == d.join("adopt"))
}
fn out(o: &Op, d: &Path) -> bool {
    matches!(o, Op::Rename(from, to) if from.starts_with(d.join("cars")) && to.starts_with(d.join("trash")))
}
fn into(o: &Op, d: &Path) -> bool {
    matches!(o, Op::Rename(from, to) if to.starts_with(d.join("cars")) && from.to_string_lossy().contains(SHADOW))
}
fn back(o: &Op, d: &Path) -> bool {
    matches!(o, Op::Rename(from, to) if to.starts_with(d.join("cars")) && from.starts_with(d.join("trash")))
}
fn unnoted(o: &Op, d: &Path) -> bool {
    matches!(o, Op::Remove(p) if *p == d.join("adopt"))
}

/// What the car gets after a switch failed: 7 Tesla API samples two days on, and how many it has there.
fn store_more(db: &db::Db, car: u32) -> db::Result<()> {
    let at = DAY0 + 2 * DAY_MS;
    db.write_points(car, Stream::TeslaApi, at, at + H, &samples(at, 7)).map(drop)
}
fn more(db: &db::Db, car: u32) -> usize {
    db.read_points::<Sample>(car, Stream::TeslaApi, DAY0 + 2 * DAY_MS, DAY0 + 3 * DAY_MS).unwrap().len()
}

/// What the engine does with a car whose switch failed: the renames cut off finished or undone, then the switch tried
/// again where the car is still on its old history.
fn switched_after(t: &TestDb, car: u32) {
    t.db.finish_pending_adopt().unwrap();
    if t.db.shadow_car_folder(SHADOW, car).unwrap() == Some(true) {
        let shadow = t.db.open_shadow(SHADOW).unwrap().unwrap();
        t.db.adopt_car(car, &shadow).unwrap();
    }
    assert!(!t.db.adopt_pending().unwrap());
    assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == -30.0));
}

/// Which steps of a switch fail, and whether with a panic.
type Fails = fn(&Op, &Path) -> bool;

/// Each step of a switch failing, alone or with the steps that undo it: what is stored in the car between the failure
/// and the retry (or the next start) is there after it, and a car whose folder could not be put back refuses to be
/// read or written rather than start another.
#[test]
fn what_is_stored_between_a_failed_switch_and_its_retry_is_kept() {
    let cases: [(&str, Fails, bool); 10] = [
        ("the trash's folder", |o, d| matches!(o, Op::MakeDir(p) if *p == d.join("trash")), false),
        ("the trash's sync", |o, d| matches!(o, Op::SyncDir(p) if *p == d.join("trash")), false),
        ("the note", noted, false),
        ("the first rename", out, false),
        ("the first rename, the note staying", |o, d| out(o, d) || unnoted(o, d), false),
        ("the second rename", into, false),
        ("the second rename, the note staying", |o, d| into(o, d) || unnoted(o, d), false),
        ("the second rename, not undone", |o, d| into(o, d) || back(o, d), false),
        ("the first rename, a panic", out, true),
        ("the second rename, a panic", into, true),
    ];
    for (what, fails, panics) in cases {
        for restart in [false, true] {
            let mut t = test_db(Options::default());
            let car = car_with_history(&t);
            let shadow = shadow_made(&t, car);
            let w = watch(&t.data);
            let d = t.data.join("db");
            w.stop_at(move |op| {
                let met = fails(op, &d);
                assert!(!(met && panics), "a test's panic");
                met.then(full)
            });
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| t.db.adopt_car(car, &shadow)));
            assert!(!matches!(r, Ok(Ok(()))), "{what}");
            assert_eq!(r.is_err(), panics, "{what}");
            drop(shadow);
            let away = what.ends_with("not undone");
            assert_eq!(store_more(&t.db, car).is_err(), away, "{what}");
            if away {
                let e = t.db.read_points::<Sample>(car, Stream::TeslaApi, DAY0, DAY0 + DAY_MS).unwrap_err();
                assert!(e.to_string().contains("not in its place"), "{e}");
                assert!(t.db.backup(std::io::sink()).is_err(), "a backup without the car");
                assert!(t.db.finish_pending_adopt().is_err());
            } else {
                nothing_lost(&t.db, car);
                assert_eq!(more(&t.db, car), 7, "{what}");
                assert_eq!(t.db.adopt_pending().unwrap(), what.ends_with("the note staying"), "{what}");
            }
            w.end();
            if restart {
                t.reopen(Options::default());
                assert!(!t.db.adopt_pending().unwrap(), "{what}");
            }
            switched_after(&t, car);
            nothing_lost(&t.db, car);
            assert_eq!(more(&t.db, car), if away { 0 } else { 7 }, "{what}, restart {restart}");
            store_more(&t.db, car).unwrap();
            t.reopen(Options::default());
            nothing_lost(&t.db, car);
            assert_eq!(more(&t.db, car), 7);
        }
    }
}

/// The steps of a whole switch from its note to the note's removal, on the disk.
fn steps_of_a_switch() -> usize {
    let t = test_db(Options::default());
    let car = car_with_history(&t);
    let shadow = shadow_made(&t, car);
    let w = watch(&t.data);
    t.db.adopt_car(car, &shadow).unwrap();
    w.end();
    let d = t.data.join("db");
    let at = |f: fn(&Op, &Path) -> bool| w.ops().iter().position(|o| f(o, &d)).unwrap();
    at(unnoted) - at(noted) + 2
}

/// The power cut, or the disk full from then on, at each step between the note and its removal, and the start after it
/// on a disk full still, or not: it starts, the car is whole on one of its two histories, what was stored since is
/// there, and the switch is done in the end.
#[test]
fn a_switch_cut_off_at_any_step_leaves_the_car_whole() {
    let steps = steps_of_a_switch();
    assert!(steps >= 7, "{steps}");
    for k in 0..steps {
        for cut in [true, false] {
            for full_start in [false, true] {
                let what = format!("step {k} of {steps}, power cut {cut}, full at the start {full_start}");
                let mut t = test_db(Options::default());
                let car = car_with_history(&t);
                let shadow = shadow_made(&t, car);
                let w = watch(&t.data);
                let d = t.data.join("db");
                let n = AtomicUsize::new(0);
                w.stop_at(move |op| {
                    if n.load(Ordering::SeqCst) == 0 && !noted(op, &d) {
                        return None;
                    }
                    let gone = n.fetch_add(1, Ordering::SeqCst) >= k;
                    let frees = matches!(op, Op::Remove(_) | Op::SyncDir(_));
                    (gone && (cut || !frees)).then(|| if cut { stopped() } else { full() })
                });
                let r = t.db.adopt_car(car, &shadow);
                drop(shadow);
                let mut stored = 0;
                if cut {
                    assert!(r.is_err(), "{what}");
                    w.power_cut();
                } else {
                    w.end();
                    if store_more(&t.db, car).is_ok() {
                        stored = 7;
                    }
                }
                if full_start {
                    let w = watch(&t.data);
                    w.stop_at(|op| matches!(op, Op::MakeDir(_) | Op::Rename(..) | Op::Copy(_)).then(full));
                    t.reopen(Options::default());
                    w.end();
                }
                t.reopen(Options::default());
                assert!(!t.db.adopt_pending().unwrap() && !t.data.join("db/trash").exists(), "{what}");
                nothing_lost(&t.db, car);
                assert_eq!(more(&t.db, car), stored, "{what}");
                let l = lons(&t.db, car, Stream::Smo);
                assert!(l.len() == 60 && l.iter().all(|x| *x == l[0]), "{what}: {l:?}");
                switched_after(&t, car);
                nothing_lost(&t.db, car);
                assert_eq!(more(&t.db, car), stored, "{what}");
            }
        }
    }
}

/// A switch cut off just before its first rename, its note made one of an older server's (with no mark that the copy
/// was synced); its folders: the new one, the one in use, the one in the trash.
fn an_older_servers_note(t: &TestDb, car: u32) -> [PathBuf; 3] {
    let shadow = shadow_made(t, car);
    let w = watch(&t.data);
    let d = t.data.join("db");
    kill_at(&w, move |o| out(o, &d));
    assert!(t.db.adopt_car(car, &shadow).is_err());
    w.end();
    let file = t.data.join("db/adopt");
    let b = t.vault.read_file(&file, "db/adopt").unwrap().expect("no note");
    let mark = b",\"synced\":true";
    let i = b.windows(mark.len()).position(|x| x == mark).expect("the note has no mark");
    let older = [&b[..i], &b[i + mark.len()..]].concat();
    t.vault.write_file(&file, "db/adopt", &older).unwrap();
    [
        t.data.join(format!("{SHADOW}/db/cars/{car}")),
        t.data.join(format!("db/cars/{car}")),
        t.data.join(format!("db/trash/{car}-replaced")),
    ]
}

/// Every file under `dir` as a power cut leaves one never synced.
fn emptied(dir: &Path) {
    for e in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
        if e.is_dir() {
            emptied(&e);
        } else {
            std::fs::write(e, b"").unwrap();
        }
    }
}

/// The folders as an older server's switch left them when the power went, its copies never synced: the car's old
/// folder is kept, or put back, wherever it is, whatever step of that is cut off or refused; a new one is used only
/// where no old one is left.
#[test]
fn an_older_servers_switch_is_undone_wherever_the_power_cut_it() {
    for (what, lon, new_kept) in [
        ("noted", -50.0, true),
        ("between its renames", -50.0, true),
        ("both renames done", -50.0, true),
        ("both renames done, the old folder gone", -30.0, false),
        ("between its renames, the old folder gone", -30.0, false),
        ("between its renames, the new folder gone", -50.0, false),
        ("the second rename failed, the car written since", -50.0, true),
        ("noted, an older switch's folder back in the trash", -50.0, true),
        ("long done, the shadow gone", -30.0, false),
    ] {
        // (cut off at each step of the start that puts it right, or refused every rename there; then started again)
        for at in [None, Some(0), Some(1), Some(2), Some(3), Some(usize::MAX)] {
            let mut t = test_db(Options::default());
            let car = car_with_history(&t);
            let [new, real, old] = an_older_servers_note(&t, car);
            if lon == -50.0 {
                emptied(&new);
            }
            let mv = |a: &Path, b: &Path| {
                std::fs::create_dir_all(b.parent().unwrap()).unwrap();
                std::fs::rename(a, b).unwrap();
            };
            match what {
                "noted" => {}
                "between its renames" => mv(&real, &old),
                "both renames done" => {
                    mv(&real, &old);
                    mv(&new, &real);
                }
                "both renames done, the old folder gone" => {
                    std::fs::remove_dir_all(&real).unwrap();
                    mv(&new, &real);
                }
                "between its renames, the old folder gone" => std::fs::remove_dir_all(&real).unwrap(),
                "between its renames, the new folder gone" => {
                    mv(&real, &old);
                    std::fs::remove_dir_all(&new).unwrap();
                }
                "the second rename failed, the car written since" => {
                    mv(&real, &old);
                    std::fs::create_dir_all(real.join("seg")).unwrap();
                    std::fs::write(real.join("seg/late"), b"stored since").unwrap();
                }
                "noted, an older switch's folder back in the trash" => {
                    std::fs::create_dir_all(&old).unwrap();
                    std::fs::write(old.join("half"), b"of it").unwrap();
                }
                _ => {
                    mv(&real, &old);
                    emptied(&old);
                    mv(&new, &real);
                    std::fs::remove_dir_all(t.data.join(SHADOW)).unwrap();
                }
            }
            let what = format!("{what}, {at:?}");
            let mut stored = 0;
            if let Some(at) = at {
                let w = watch(&t.data);
                let n = AtomicUsize::new(0);
                w.stop_at(move |op| {
                    let renames = matches!(op, Op::Rename(..) | Op::MakeDir(_));
                    if at == usize::MAX {
                        return renames.then(full);
                    }
                    (n.fetch_add(1, Ordering::SeqCst) >= at).then(stopped)
                });
                // (a start never fails for it; nothing is stored in a folder that will not stay)
                match t.try_reopen(Options::default()) {
                    Ok(db) => stored = if store_more(&db, car).is_ok() { 7 } else { 0 },
                    // (a kill while the trash goes, the car in its place already)
                    Err(e) => assert!(at != usize::MAX && !t.data.join("db/adopt").exists(), "{what}: {e}"),
                }
                w.end();
            }
            t.reopen(Options::default());
            assert!(!t.db.adopt_pending().unwrap() && !t.data.join("db/trash").exists(), "{what}");
            nothing_lost(&t.db, car);
            assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == lon), "{what}: on the wrong history");
            assert_eq!(t.db.shadow_car_folder(SHADOW, car).unwrap() == Some(true), new_kept, "{what}");
            assert_eq!(more(&t.db, car), stored, "{what}: what was stored after the start cut off");
            if what.starts_with("the second rename failed") {
                let kept = std::fs::read_dir(real.join("aside")).unwrap().next().unwrap().unwrap().path();
                assert_eq!(std::fs::read(kept.join("seg/late")).unwrap(), b"stored since", "{what}");
            }
        }
    }
}

/// A car whose folder an older server's switch left to be put back, on a disk that refuses the renames: the server
/// starts, the other cars are in use, this one refuses to be written, and the next start has it whole.
#[test]
fn a_start_on_a_full_disk_keeps_a_car_not_in_its_place_from_being_written() {
    let mut t = test_db(Options::default());
    let car = car_with_history(&t);
    let other = t.db.create_car(new_car("Model 3", &["key-b"])).unwrap().id;
    let [new, real, old] = an_older_servers_note(&t, car);
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::rename(&real, &old).unwrap();
    std::fs::rename(&new, &real).unwrap();
    let w = watch(&t.data);
    w.stop_at(|op| matches!(op, Op::Rename(..) | Op::MakeDir(_)).then(full));
    t.reopen(Options::default());
    w.end();
    assert!(t.db.adopt_pending().unwrap());
    assert!(store_more(&t.db, car).is_err(), "stored in a folder that is put away");
    store_more(&t.db, other).unwrap();
    // (the engine's next look puts it right with no start)
    assert!(t.db.finish_pending_adopt().unwrap());
    store_more(&t.db, car).unwrap();
    nothing_lost(&t.db, car);
    assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == -50.0));
    t.reopen(Options::default());
    assert_eq!((more(&t.db, car), more(&t.db, other)), (7, 7));
}

/// The removal of a switch's note is on the disk before the next copy has a file, and a note that came back all the
/// same never puts a copy half made in the car's place.
#[test]
fn a_switchs_note_never_meets_a_later_copy() {
    let mut t = test_db(Options::default());
    let car = car_with_history(&t);
    let shadow = shadow_made(&t, car);
    let d = t.data.join("db");
    let w = watch(&t.data);
    let (note, kept) = (d.join("adopt"), t.data.join("kept"));
    let (gone, dd) = (AtomicUsize::new(0), d.clone());
    w.stop_at(move |op| {
        if unnoted(op, &dd) {
            std::fs::copy(&note, &kept).unwrap();
            gone.store(1, Ordering::SeqCst);
        }
        // (the sync of its removal fails)
        (gone.load(Ordering::SeqCst) == 1 && matches!(op, Op::SyncDir(p) if *p == dd)).then(stopped)
    });
    assert!(t.db.adopt_car(car, &shadow).is_err());
    drop(shadow);
    // still failing: no copy is begun
    let before = w.ops().len();
    assert!(t.db.shadow(SHADOW, car).is_err());
    let made = |ops: &[Op]| {
        ops.iter().position(|o| matches!(o, Op::Copy(p) | Op::MakeDir(p) if p.starts_with(t.data.join(SHADOW))))
    };
    assert_eq!(made(&w.ops()[before..]), None, "a copy begun with the note's removal not on the disk");
    w.end();
    // and written again: the sync first; the copy is cut off half way
    let w = watch(&t.data);
    let n = AtomicUsize::new(0);
    kill_at(&w, move |op| matches!(op, Op::Copy(_)) && n.fetch_add(1, Ordering::SeqCst) == 5);
    assert!(t.db.shadow(SHADOW, car).is_err());
    let ops = w.ops();
    let synced = ops.iter().position(|o| *o == Op::SyncDir(d.clone())).unwrap();
    assert!(synced < made(&ops).unwrap());
    w.end();
    std::fs::create_dir_all(t.data.join(format!("{SHADOW}/db/cars/{car}"))).unwrap();
    std::fs::rename(t.data.join("kept"), d.join("adopt")).unwrap();
    t.reopen(Options::default());
    assert!(!t.db.adopt_pending().unwrap());
    nothing_lost(&t.db, car);
    assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == -30.0));
}

/// Every file under `dir`, as text.
fn texts(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for p in std::fs::read_dir(dir).into_iter().flatten().map(|e| e.unwrap().path()) {
        if p.is_dir() { out.extend(texts(&p)) } else { out.extend(std::fs::read_to_string(p)) }
    }
    out
}

/// An older server whose second rename failed, the car written meanwhile, then tried again: it deleted the car's old
/// folder and put the one made meanwhile in the trash. The new folder is the only whole history and is kept; so are
/// the files stored meanwhile, beside it, and those stored in the new folder while that server's note stayed.
#[test]
fn an_older_servers_second_try_never_costs_the_only_whole_history() {
    for (what, lon, stored) in [
        ("made meanwhile in the trash, none in place", -30.0, 1),
        ("made meanwhile in the trash, the new one in place", -30.0, 1),
        ("made meanwhile in place, the old one gone", -30.0, 1),
        ("made meanwhile in the trash, another in place", -30.0, 2),
        ("both renames done, the car written since", -50.0, 1),
    ] {
        for at in [None, Some(0), Some(1), Some(2), Some(3), Some(4), Some(5), Some(usize::MAX)] {
            let mut t = test_db(Options::default());
            let car = car_with_history(&t);
            let [new, real, old] = an_older_servers_note(&t, car);
            std::fs::create_dir_all(old.parent().unwrap()).unwrap();
            // (past the tick of the file system's clock the note was written in)
            std::thread::sleep(std::time::Duration::from_millis(20));
            let since = |dir: &Path, n: usize| {
                std::fs::create_dir_all(dir.join("seg/samples.tesla-api")).unwrap();
                std::fs::write(dir.join("seg/samples.tesla-api/since"), format!("stored since {n}")).unwrap();
            };
            if what.starts_with("both renames") {
                std::fs::rename(&real, &old).unwrap();
            } else {
                std::fs::remove_dir_all(&real).unwrap();
            }
            match what {
                "made meanwhile in the trash, none in place" => since(&old, 1),
                "made meanwhile in the trash, the new one in place" => {
                    since(&old, 1);
                    std::fs::rename(&new, &real).unwrap();
                }
                "made meanwhile in place, the old one gone" => since(&real, 1),
                "made meanwhile in the trash, another in place" => {
                    since(&old, 1);
                    since(&real, 2);
                }
                _ => {
                    std::fs::rename(&new, &real).unwrap();
                    since(&real, 1);
                }
            }
            let what = format!("{what}, {at:?}");
            let mut more_stored = 0;
            if let Some(at) = at {
                let w = watch(&t.data);
                let n = AtomicUsize::new(0);
                w.stop_at(move |op| {
                    if at == usize::MAX {
                        return matches!(op, Op::Rename(..) | Op::MakeDir(_)).then(full);
                    }
                    (n.fetch_add(1, Ordering::SeqCst) >= at).then(stopped)
                });
                match t.try_reopen(Options::default()) {
                    Ok(db) => more_stored = if store_more(&db, car).is_ok() { 7 } else { 0 },
                    Err(e) => assert!(at != usize::MAX && !t.data.join("db/adopt").exists(), "{what}: {e}"),
                }
                w.end();
            }
            t.reopen(Options::default());
            assert!(!t.db.adopt_pending().unwrap() && !t.data.join("db/trash").exists(), "{what}");
            nothing_lost(&t.db, car);
            assert!(lons(&t.db, car, Stream::Smo).iter().all(|l| *l == lon), "{what}: on the wrong history");
            assert_eq!(more(&t.db, car), more_stored, "{what}");
            // (the copy goes, as the engine's next run has it go)
            t.db.remove_shadow(SHADOW).unwrap();
            nothing_lost(&t.db, car);
            let mut kept = texts(&real.join("aside"));
            kept.sort();
            let want: Vec<String> = (1..=stored).map(|n| format!("stored since {n}")).collect();
            assert_eq!(kept, want, "{what}");
        }
    }
}

/// A switch that fails after its note: what the car stores before the next try stays.
fn written_while_a_switch_waits(what: &str, at: fn(&Op, &PathBuf) -> bool) {
    let t = test_db(Options::default());
    let car = car_with_history(&t);
    let shadow = shadow_made(&t, car);
    // (as after a server's start: no trash folder)
    let _ = std::fs::remove_dir_all(t.data.join("db/trash"));
    let w = watch(&t.data);
    let dbd = t.data.join("db");
    w.stop_at(move |op| at(op, &dbd).then(|| std::io::Error::from(std::io::ErrorKind::StorageFull)));
    assert!(t.db.adopt_car(car, &shadow).is_err(), "{what}");
    w.end();
    // the car's lock is let go and the disk writes again: the API sends five more, told stored
    t.db.write_points(car, Stream::TeslaApi, DAY0 + 12 * H, DAY0 + 13 * H, &samples(DAY0 + 12 * H, 5)).unwrap();
    t.db.finish_pending_adopt().unwrap();
    let left = t.db.read_points::<Sample>(car, Stream::TeslaApi, DAY0, DAY0 + DAY_MS).unwrap().len();
    assert_eq!(left, 15, "{what}: points stored while the switch waited are gone");
}
#[test]
fn a_switch_that_fails_loses_nothing_stored_since_the_trash_folder_cannot_be_made() {
    written_while_a_switch_waits(
        "no room for the trash folder",
        |o, d| matches!(o, Op::MakeDir(p) if *p == d.join("trash")),
    );
}
#[test]
fn a_switch_that_fails_loses_nothing_stored_since_the_old_folder_cannot_be_moved() {
    written_while_a_switch_waits(
        "first rename fails",
        |o, d| matches!(o, Op::Rename(_, to) if to.starts_with(d.join("trash"))),
    );
}
#[test]
fn a_switch_that_fails_loses_nothing_stored_since_the_new_folder_cannot_be_moved_in() {
    written_while_a_switch_waits(
        "second rename fails",
        |o, d| matches!(o, Op::Rename(from, to) if to.starts_with(d.join("cars")) && !from.starts_with(d)),
    );
}

/// A day found damaged in the history a full rebuild replaces: the new history has a day of the same name, which is
/// not damaged and is not listed as such.
#[test]
fn a_damaged_day_is_no_longer_listed_once_the_car_is_switched_to_another_history() {
    let mut t = test_db(Options::default());
    let car = car_with_history(&t);
    let (from, to) = (DAY0 + DAY_MS, DAY0 + 2 * DAY_MS);
    let day = samples(from + H, 60);
    t.db.write_points(car, Stream::Smo, from, to, &day).unwrap();
    let snap = t.data.join(format!("db/cars/{car}/seg/samples.can/2026-11-17.snap"));
    let mut b = std::fs::read(&snap).unwrap();
    let last = b.len() - 1;
    b[last] ^= 1;
    std::fs::write(&snap, &b).unwrap();
    t.reopen(Options::default());
    assert!(t.db.read_points::<Sample>(car, Stream::Smo, from, to).is_err());
    assert_eq!(t.db.damaged().len(), 1);
    let shadow = shadow_made(&t, car);
    shadow.write_points(car, Stream::Smo, from, to, &day).unwrap();
    t.db.adopt_car(car, &shadow).unwrap();
    assert!(snap.exists(), "the new history has a file of the same name");
    assert!(t.db.damaged().is_empty(), "{:?}", t.db.damaged());
    assert_eq!(t.db.read_points::<Sample>(car, Stream::Smo, from, to).unwrap(), day);
}
