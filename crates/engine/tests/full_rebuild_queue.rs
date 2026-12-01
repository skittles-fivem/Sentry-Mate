#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A full rebuild's asks kept while a run is being cancelled, and records kept by an older server (made-up data
//! only): what the engine does with them on its own paths, with no logs to decode (the cars asked for are none, so a
//! worker that starts ends at once).

use engine::full::{FullRecord, FullStatus, Hold, HoldKind, Reason, derived_version};
use engine::versions::Cause;
use engine::{Engine, Options};
use std::sync::Arc;

struct Kit {
    _dir: tempfile::TempDir,
    db: db::Db,
    store: ingest::Store,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    Kit { _dir: dir, db, store }
}

impl Kit {
    /// An engine over the kit's data, not started (no worker is ever spawned by it).
    fn cold(&self) -> Engine {
        Engine::new(self.db.clone(), self.store.clone(), Options::default())
    }

    /// The full rebuild's record as the engine keeps it.
    fn put(&self, r: &FullRecord) {
        self.db.kv().put("engine", "full-rebuild", &serde_json::to_vec(r).unwrap()).unwrap();
    }
}

fn owner(name: &str) -> Vec<Cause> {
    vec![Cause::owner(Some(name))]
}

/// A run being cancelled that kept an ask, then ended: as the server leaves it when it stops (or a write fails)
/// between writing that end and starting the run of the asks kept.
fn ended_with_queue() -> FullRecord {
    let mut r = FullRecord::begin(
        4,
        vec![(901, owner("a"))],
        false,
        Reason::Owner,
        Some("a".into()),
        None,
        derived_version(),
        1_000,
    );
    r.cancel = true;
    r.queue(vec![(902, owner("b"))], false, Reason::Owner, Some("b".into()), None, 2_000);
    r.end_at(FullStatus::Cancelled, 3_000);
    r
}

/// Asks kept while a run was being cancelled are never lost when its end was written and the next run was not: the
/// next look (the watch's tick, a restart) starts them, and an ask meanwhile joins them rather than dropping them.
#[test]
fn asks_kept_while_a_run_was_cancelled_start_after_a_stop_between_its_end_and_their_run() {
    let k = kit();
    k.put(&ended_with_queue());
    let e = k.cold();
    e.full_rebuild_tick();
    let r = e.full_rebuild_status().unwrap().unwrap();
    assert_eq!((r.id, r.cars.clone(), r.running()), (5, vec![902], true), "{r:#?}");

    // the same left behind, then an admin's ask: it joins the run of the asks kept
    let k = kit();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async {
        let e = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        e.start().unwrap();
        // (put after the start, which would carry it on itself: the ask is what takes it up here)
        k.put(&ended_with_queue());
        let r = e.full_rebuild_of(vec![903], false, Reason::Owner, Some("c".into())).unwrap();
        assert_eq!((r.id, r.cars.clone()), (5, vec![902, 903]), "{r:#?}");
        e.idle().await;
    });
}

/// An update to a new decoding cuts a run off: started again, the run takes its own cars out of date in again (a car
/// it switched already made again, waiting the new version's grace of its own), and no other car; the others are
/// planned as with no run under way, each joining it held for the new version's grace (as a run of it alone would
/// wait), seen so by an admin of that car alone.
#[test]
fn an_update_during_a_run_plans_the_other_cars_with_their_grace() {
    let k = kit();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async {
        let e = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        e.start().unwrap();
        // a run of 901 (switched) and 902 (under way) by the server before, paused by an admin: no worker on it
        let mut r = FullRecord::begin(
            4,
            vec![(901, owner("a")), (902, owner("a"))],
            false,
            Reason::Owner,
            Some("a".into()),
            None,
            "decode-0.rules-0.dbc-00000000".into(),
            1_000,
        );
        r.next_car_at(2_000);
        r.hold = Some(Hold { kind: HoldKind::Paused, until_ms: None });
        k.put(&r);
        for c in [901, 903] {
            e.set_car_version(c, "decode-0.rules-0.dbc-00000000").unwrap();
        }
        let at = engine::now_ms();
        e.full_resume_for_tests();
        // 901 taken in again waits none of the pause (it was of the cars still to do then) but the new version's
        // grace, as a run of it planned alone would; 902, paused, keeps its turn
        let r = e.full_rebuild_status().unwrap().unwrap();
        assert_eq!(r.cars, vec![901, 902, 901], "{r:#?}");
        let paused = r.parts.iter().find(|p| p.car == 902).and_then(|p| p.wait).map(|h| h.kind);
        assert_eq!(paused, Some(HoldKind::Paused), "902 still paused: {r:#?}");
        let again = r.parts.last().unwrap();
        assert_eq!((again.car, again.wait), (901, None), "{r:#?}");
        let grace = again.hold.expect("901 taken in again waits its grace");
        assert_eq!(grace.kind, HoldKind::Grace);
        assert!(grace.until_ms.unwrap() >= at + e.full_rebuild_grace_ms(), "{grace:?}");
        assert_eq!((r.car(), r.hold_now(at).map(|h| h.kind)), (Some(902), Some(HoldKind::Paused)), "{r:#?}");
        // to an admin of 901 alone: a run of theirs planned by the new version, waiting its grace
        let theirs = e.full_rebuild_seen(&|c| c == 901).unwrap().expect("their run");
        assert_eq!(theirs.hold_now(at).map(|h| h.kind), Some(HoldKind::Grace), "{theirs:#?}");
        let r = e.full_rebuild_auto_plan(600_000).unwrap().expect("planned");
        assert_eq!(r.cars, vec![901, 902, 901, 903], "{r:#?}");
        let part = r.parts.last().unwrap();
        assert_eq!(part.hold.map(|h| h.kind), Some(HoldKind::Grace), "{part:#?}");
        // to an admin of 903 alone: their run, waiting its grace (and the paused run of other cars is not theirs)
        let theirs = e.full_rebuild_seen(&|c| c == 903).unwrap().expect("their run");
        let now = theirs.started_ms + 1;
        assert_eq!(theirs.hold_now(now).map(|h| h.kind), Some(HoldKind::Grace), "{theirs:#?}");
        e.idle().await;
    });
}

/// A re-dating of a kept car's data under way (begun after its ask, or cut off by a stop) is waited for, as an ask of
/// the car waits for it: the run of the asks kept starts once it is done, never from data half moved, and the admin of
/// the car is shown it kept meanwhile. While the run is being cancelled a re-dating of a car kept for the next is
/// refused, as one of a car of the run is.
#[test]
fn asks_kept_while_a_run_was_cancelled_wait_for_a_re_dating_of_their_cars() {
    let k = kit();
    k.put(&ended_with_queue());
    let job = "car/902/rezone/tesla_api";
    k.db.kv().put("engine", job, b"{}").unwrap();
    let e = k.cold();
    e.full_rebuild_tick();
    let r = e.full_rebuild_status().unwrap().unwrap();
    assert_eq!((r.id, r.running()), (4, false), "started on data half re-dated: {r:#?}");
    let seen = e.full_rebuild_seen(&|c| c == 902).unwrap().expect("their run");
    assert_eq!((seen.running(), seen.cars.clone()), (true, vec![902]), "{seen:#?}");
    k.db.kv().delete("engine", job).unwrap();
    e.full_rebuild_tick();
    let r = e.full_rebuild_status().unwrap().unwrap();
    assert_eq!((r.id, r.cars.clone(), r.running()), (5, vec![902], true), "{r:#?}");

    let k = kit();
    let mut r = ended_with_queue();
    (r.status, r.finished_ms) = (FullStatus::Running, None);
    k.put(&r);
    let e = k.cold();
    let refused = e.api_rezone(model::Input::TeslaApi, 902, "UTC", "Europe/Berlin", 1_000).map(|_| ());
    assert!(
        refused.as_ref().is_err_and(|x| x.to_string().contains("full rebuild")),
        "a re-dating of a car kept for the next run: {refused:?}"
    );
}
