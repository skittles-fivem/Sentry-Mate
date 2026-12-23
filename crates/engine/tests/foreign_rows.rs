//! Imported rows that a car's own odometer shows to be another car's (`engine::foreign`): a single charge of another
//! car, long before the car's own first drive, goes to a held lot with the states around it, and the car's history
//! begins where its own rows do; what is not that plain stays. Rows seeded straight into the database; made-up cars in
//! the open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use db::{Item, StateRow};
use engine::foreign::{Look, anything, foreign, look, set_aside, sure_car};
use engine::importer::imported_id_of;
use engine::query::{Paging, Period, battery, reports};
use engine::rehome::{self, HoldAs};
use engine::{Engine, Options};
use model::{CarId, Charge, ChargeKind, Drive, Position, Sample, Source, State, StateSpan};
use std::sync::Arc;

const MIN: u64 = 60_000;
const HOUR: u64 = 60 * MIN;
const DAY: u64 = 24 * HOUR;
/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
const SRC: Source = Source::Teslafi;
/// When the other car charged, and what it read.
const THEN: u64 = T0 - 300 * DAY;
const THEIR_KM: f64 = 47_000.0;
/// What the car itself reads first.
const OUR_KM: f64 = 20_000.0;

struct Kit {
    engine: Engine,
    db: db::Db,
    _dir: tempfile::TempDir,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = ingest::Store::new(data.join("can"), v.clone());
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
    engine.start().unwrap();
    Kit { engine, db, _dir: dir }
}

fn car(k: &Kit, name: &str) -> CarId {
    k.db.create_car(model::Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: None,
        profile_setting: None,
        time_zone: "UTC".into(),
        time_zone_typed: Some(true),
        efficiency_wh_km: None,
        created_ms: T0,
        inputs: Default::default(),
    })
    .unwrap()
    .id
}

fn id(source: Source, car: CarId, start: u64) -> u64 {
    imported_id_of(source, car, i64::try_from(start / 1000).unwrap())
}

fn drive_of(source: Source, car: CarId, start: u64, km: f64) -> Drive {
    let at = |t_ms: u64, km: f64| {
        Some(Position { t_ms, lat: 10.0, lon: -30.0, odometer_km: Some(km), ..Position::default() })
    };
    Drive {
        id: id(source, car, start),
        car,
        start_ms: start,
        end_ms: start + HOUR,
        start: at(start, km),
        end: at(start + HOUR, km + 50.0),
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(km),
        end_odometer_km: Some(km + 50.0),
        distance_km: Some(50.0),
        speed_max_kmh: Some(80.0),
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: None,
        start_soc: Some(60.0),
        end_soc: Some(50.0),
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source,
        inputs: Default::default(),
        rules_version: 0,
    }
}

fn charge_of(car: CarId, start: u64, km: Option<f64>) -> Charge {
    Charge {
        id: id(SRC, car, start),
        car,
        start_ms: start,
        end_ms: start + 4 * HOUR,
        position: Some(Position { t_ms: start, lat: 10.0, lon: -30.0, odometer_km: km, ..Position::default() }),
        place: None,
        address: None,
        kind: Some(ChargeKind::Ac),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(37.0),
        energy_used_kwh: Some(41.0),
        energy_spans: None,
        start_soc: Some(40.0),
        end_soc: Some(90.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: Some(11.0),
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source: SRC,
        inputs: Default::default(),
        rules_version: 0,
    }
}

fn state(car: CarId, state: State, start: u64, end: u64) -> StateRow {
    let span = StateSpan {
        car,
        state,
        start_ms: start,
        end_ms: end,
        buses: Vec::new(),
        source: SRC,
        inputs: Default::default(),
    };
    StateRow { id: id(SRC, car, start), span }
}

/// The car's own: `n` days with a drive each from `T0` on, awake around it and asleep between, and a charge on the
/// first evening.
fn own(k: &Kit, car: CarId, n: u64) {
    let km = |i: u64| OUR_KM + 50.0 * i as f64;
    let drives: Vec<Drive> = (0..n).map(|i| drive_of(SRC, car, T0 + i * DAY + 8 * HOUR, km(i))).collect();
    k.db.upsert(car, &drives).unwrap();
    k.db.upsert(car, &[charge_of(car, T0 + 18 * HOUR, Some(km(1)))]).unwrap();
    let mut states = Vec::new();
    for i in 0..n {
        let day = T0 + i * DAY;
        states.push(state(car, State::Online, day + 7 * HOUR, day + 23 * HOUR));
        states.push(state(car, State::Asleep, day + 23 * HOUR, day + 31 * HOUR));
    }
    k.db.upsert(car, &states).unwrap();
}

/// The other car's one charge, awake around it, asleep before, and after until the car's own first poll.
fn theirs(k: &Kit, car: CarId) {
    k.db.upsert(car, &[charge_of(car, THEN, Some(THEIR_KM))]).unwrap();
    let states = [
        state(car, State::Asleep, THEN - 9 * HOUR, THEN - HOUR),
        state(car, State::Online, THEN - HOUR, THEN + 5 * HOUR),
        state(car, State::Asleep, THEN + 5 * HOUR, T0 + 7 * HOUR),
    ];
    k.db.upsert(car, &states).unwrap();
}

fn all<T: Item>(k: &Kit, car: CarId) -> Vec<T> {
    k.db.list::<T>(car, &db::Query::default().oldest_first().limit(1000)).unwrap().items
}

/// (drives, charges, states)
fn counts(k: &Kit, car: CarId) -> (usize, usize, usize) {
    (all::<Drive>(k, car).len(), all::<Charge>(k, car).len(), all::<StateRow>(k, car).len())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_charge_of_another_car_goes_with_its_states_and_the_history_begins_with_the_cars_own() {
    let k = kit();
    let here = car(&k, "Here");
    own(&k, here, 8);
    theirs(&k, here);
    engine::costs::set_manual(&k.engine, here, id(SRC, here, THEN), engine::costs::Mode::Total, 9.5, "EUR", false)
        .unwrap();
    let mileage =
        || reports::mileage(&k.engine, here, &Period::new(None, None), None, &Paging::first(100)).unwrap().body;
    let first_reading = || {
        let c = battery::capacity(&k.engine, here, &Period::new(None, None), None, None, &Paging::first(100));
        c.unwrap().body.items.iter().min_by_key(|r| r.t_ms).and_then(|r| r.odometer_km)
    };
    let before = mileage();
    assert_eq!(first_reading(), Some(THEIR_KM));

    let moves = set_aside(&k.engine, here).unwrap();
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!((moves[0].moved.rows, moves[0].moved.charges, moves[0].moved.owner_entries), (4, 1, 1));
    // the car's own are all there, and nothing before them
    assert_eq!(counts(&k, here), (8, 1, 16));
    assert_eq!(all::<StateRow>(&k, here)[0].span.start_ms, T0 + 7 * HOUR);
    let lot = rehome::held(&k.db, moves[0].held.as_deref().unwrap()).unwrap().unwrap();
    assert_eq!((lot.status.as_str(), lot.why.as_str(), lot.from_car), ("waiting", "odometer", Some(here)));
    assert_eq!((lot.first_odo_km, lot.last_odo_km), (Some(THEIR_KM), Some(THEIR_KM)));
    assert_eq!(sure_car(&k.engine, &lot.id).unwrap(), None, "no other car");
    // the history, the yearly distance and the first capacity reading follow
    let after = mileage();
    assert!(before.projection.basis_days - after.projection.basis_days > 295.0, "{before:?} {after:?}");
    assert!(after.projection.km_per_year > before.projection.km_per_year, "{before:?} {after:?}");
    assert_eq!(after.items[0].label, before.items.iter().find(|m| m.period_end_ms > T0).unwrap().label);
    assert_eq!(first_reading(), Some(OUR_KM + 50.0));

    // again: nothing more
    assert!(!anything(&k.engine, here).unwrap());
    assert!(set_aside(&k.engine, here).unwrap().is_empty());
    // an admin gives them back: all of it is there again, and stays
    rehome::assign(&k.engine, &lot.id, here).unwrap();
    assert_eq!(counts(&k, here), (8, 2, 19));
    let cost = engine::query::charges::charge(&k.engine, here, id(SRC, here, THEN)).unwrap().charge.cost;
    assert_eq!(cost.map(|c| c.amount), Some(9.5));
    assert!(!anything(&k.engine, here).unwrap());
    assert!(set_aside(&k.engine, here).unwrap().is_empty());
}

/// Where a gap in the states tells the two apart, every state on the other car's side goes; the car's own days parked
/// before its first drive stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cars_own_parked_days_before_its_first_drive_stay() {
    for joined in [false, true] {
        let k = kit();
        let here = car(&k, "Here");
        own(&k, here, 8);
        k.db.upsert(here, &[charge_of(here, THEN, Some(THEIR_KM))]).unwrap();
        let woke = if joined { THEN + 5 * HOUR } else { T0 - 3 * DAY };
        let states = [
            state(here, State::Online, THEN - HOUR, THEN + 5 * HOUR),
            // the car's own, parked: awake, asleep, awake until its first day
            state(here, State::Online, woke, T0 - 2 * DAY),
            state(here, State::Asleep, T0 - 2 * DAY, T0 - DAY),
            state(here, State::Online, T0 - DAY, T0 + 7 * HOUR),
        ];
        k.db.upsert(here, &states).unwrap();
        let moves = set_aside(&k.engine, here).unwrap();
        assert_eq!((moves.len(), moves[0].moved.rows), (1, 2), "{moves:?}");
        assert_eq!(counts(&k, here), (8, 1, 19));
        assert_eq!(all::<StateRow>(&k, here)[0].span.start_ms, woke);
    }
}

/// The rows go on by themselves only to a car whose own readings on both sides leave no doubt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lot_goes_on_only_to_the_one_car_its_odometer_and_dates_fit() {
    let k = kit();
    let here = car(&k, "Here");
    own(&k, here, 8);
    theirs(&k, here);
    let lot = set_aside(&k.engine, here).unwrap()[0].held.clone().unwrap();
    let other = car(&k, "Other");
    let put = |car: CarId, at: u64, km: f64| {
        k.db.upsert(car, &[drive_of(Source::Teslamate, car, at, km)]).unwrap();
    };
    for i in 0..5 {
        put(other, THEN - (20 - i) * DAY, THEIR_KM - 900.0 + 100.0 * i as f64);
    }
    assert_eq!(sure_car(&k.engine, &lot).unwrap(), None, "nothing of its own after them");
    put(other, THEN + 10 * DAY, THEIR_KM + 400.0);
    assert_eq!(sure_car(&k.engine, &lot).unwrap(), Some(other));
    // a car of near the same odometer then: no longer sure
    let twin = car(&k, "Twin");
    for i in 0..6 {
        let at = if i < 3 { THEN - (10 - i) * DAY } else { THEN + i * DAY };
        put(twin, at, THEIR_KM - 300.0 + 100.0 * i as f64);
    }
    assert_eq!(sure_car(&k.engine, &lot).unwrap(), None, "two cars fit");
    // the twin drove while the rows' car charged: not its
    put(twin, THEN + HOUR, THEIR_KM - 10.0);
    assert_eq!(sure_car(&k.engine, &lot).unwrap(), Some(other));
    rehome::assign(&k.engine, &lot, other).unwrap();
    assert_eq!(counts(&k, other), (6, 1, 3));
    assert!(set_aside(&k.engine, other).unwrap().is_empty());

    // the file read again puts them on the first car once more: they go where they went
    theirs(&k, here);
    let again = set_aside(&k.engine, here).unwrap();
    assert_eq!(again.len(), 1);
    let lot = again[0].held.clone().unwrap();
    assert_eq!(sure_car(&k.engine, &lot).unwrap(), Some(other));
    rehome::assign(&k.engine, &lot, other).unwrap();
    assert_eq!((counts(&k, here), counts(&k, other)), ((8, 1, 16), (6, 1, 3)), "none twice");
}

/// What must be left as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_not_plainly_another_cars_stays() {
    let untouched = |what: &str, seed: &dyn Fn(&Kit, CarId)| {
        let k = kit();
        let here = car(&k, "Here");
        seed(&k, here);
        let before = counts(&k, here);
        assert!(foreign(&k.engine, here).unwrap().is_empty(), "{what}");
        assert!(set_aside(&k.engine, here).unwrap().is_empty(), "{what}");
        assert_eq!(counts(&k, here), before, "{what}");
        assert!(rehome::held_all(&k.db).unwrap().is_empty(), "{what}");
    };
    untouched("too few later readings", &|k, c| {
        own(k, c, 3);
        theirs(k, c);
    });
    untouched("wrong low readings later speak against no good row", &|k, c| {
        own(k, c, 30);
        let low = |at: u64| charge_of(c, T0 + 40 * DAY + at * DAY, Some(12.0 + at as f64));
        k.db.upsert(c, &(0..6).map(low).collect::<Vec<_>>()).unwrap();
    });
    untouched("a charge with no odometer", &|k, c| {
        own(k, c, 8);
        k.db.upsert(c, &[charge_of(c, THEN, None)]).unwrap();
    });
    untouched("not far above the car's own", &|k, c| {
        own(k, c, 8);
        k.db.upsert(c, &[charge_of(c, THEN, Some(OUR_KM + 900.0))]).unwrap();
    });
    untouched("a wrong reading among the car's own days", &|k, c| {
        own(k, c, 30);
        k.db.upsert(c, &[charge_of(c, T0 + 5 * DAY + 12 * HOUR, Some(THEIR_KM))]).unwrap();
    });
    untouched("the car's own odometer in miles", &|k, c| {
        own(k, c, 8);
        k.db.upsert(c, &[charge_of(c, THEN, Some(OUR_KM * 1.609_344))]).unwrap();
    });
    untouched("a single drive", &|k, c| {
        own(k, c, 8);
        k.db.upsert(c, &[drive_of(SRC, c, THEN, THEIR_KM)]).unwrap();
    });
    untouched("the odometer started again: which is the car's is not known", &|k, c| {
        own(k, c, 12);
        let old = |i: u64| drive_of(SRC, c, THEN + i * DAY, THEIR_KM + 50.0 * i as f64);
        k.db.upsert(c, &(0..9).map(old).collect::<Vec<_>>()).unwrap();
    });
    untouched("a live charge", &|k, c| {
        own(k, c, 8);
        let live =
            Charge { id: timeline::charge_id(c, THEN), source: Source::Live, ..charge_of(c, THEN, Some(THEIR_KM)) };
        k.db.upsert(c, &[live]).unwrap();
    });
    untouched("a whole file of the car's own read in the wrong unit", &|k, c| {
        own(k, c, 8);
        let km = |i: u64| OUR_KM * 1.609_344 - 50.0 * (3 - i) as f64;
        k.db.upsert(c, &(0..3).map(|i| drive_of(SRC, c, THEN + i * DAY, km(i))).collect::<Vec<_>>()).unwrap();
    });
    untouched("parked for days between its own drives, one odd reading", &|k, c| {
        own(k, c, 8);
        k.db.upsert(c, &[drive_of(SRC, c, THEN - 20 * DAY, OUR_KM - 200.0)]).unwrap();
        k.db.upsert(c, &[charge_of(c, THEN, Some(THEIR_KM))]).unwrap();
    });
    untouched("the car's live drives read as the charge does: the later rows are the other car's", &|k, c| {
        own(k, c, 12);
        k.db.upsert(c, &[charge_of(c, THEN, Some(THEIR_KM))]).unwrap();
        let live = |i: u64| {
            let at = THEN + (i + 2) * DAY;
            let id = timeline::drive_id(c, at);
            Drive { id, ..drive_of(Source::Live, c, at, THEIR_KM + 50.0 * i as f64) }
        };
        k.db.upsert(c, &(0..3).map(live).collect::<Vec<_>>()).unwrap();
    });
    // the car itself was read during the charge: its odometer is a wrong reading
    untouched("read as the car's own during it", &|k, c| {
        own(k, c, 8);
        k.db.upsert(c, &[charge_of(c, THEN, Some(THEIR_KM))]).unwrap();
        let s = Sample { t_ms: THEN + HOUR, odometer_km: Some(OUR_KM - 100.0), ..Sample::default() };
        k.db.write_points(c, SRC, THEN, THEN + DAY, &[s]).unwrap();
    });
}

/// A run of drives goes as a whole; one charge between the car's own drives only when its samples read as it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_of_drives_and_a_charge_whose_samples_agree_go() {
    let k = kit();
    let here = car(&k, "Here");
    own(&k, here, 8);
    let km = |i: u64| THEIR_KM + 50.0 * i as f64;
    let run: Vec<Drive> = (0..3).map(|i| drive_of(SRC, here, THEN + i * DAY, km(i))).collect();
    k.db.upsert(here, &run).unwrap();
    let moves = set_aside(&k.engine, here).unwrap();
    assert_eq!((moves.len(), moves[0].moved.drives), (1, 3), "{moves:?}");
    assert_eq!(counts(&k, here), (8, 1, 16));

    let k = kit();
    let here = car(&k, "Here");
    own(&k, here, 8);
    k.db.upsert(here, &[drive_of(SRC, here, THEN - 20 * DAY, OUR_KM - 200.0)]).unwrap();
    k.db.upsert(here, &[charge_of(here, THEN, Some(THEIR_KM))]).unwrap();
    let read = |i: u64| Sample { t_ms: THEN + i * 30 * MIN, odometer_km: Some(THEIR_KM), ..Sample::default() };
    k.db.write_points(here, SRC, THEN, THEN + DAY, &(0..5).map(read).collect::<Vec<_>>()).unwrap();
    let moves = set_aside(&k.engine, here).unwrap();
    assert_eq!((moves.len(), moves[0].moved.charges, moves[0].moved.rows), (1, 1, 6), "{moves:?}");
    assert_eq!(counts(&k, here), (9, 1, 16));
}

/// The car's rebuild mark as one in place puts it, or gone.
fn mark(k: &Kit, car: CarId, on: bool) {
    let key = format!("car/{car}/rebuild");
    if on {
        let m = r#"{"from_ms":0,"to_ms":18446744073709551615,"started_ms":1,"cleared":true}"#;
        k.db.kv().put("engine", &key, m.as_bytes()).unwrap();
    } else {
        k.db.kv().delete("engine", &key).unwrap();
    }
}

/// While a rebuild in place has the car's logged drives away, another car's charge on it can't be told: the car waits,
/// nothing is moved, and once they are back it is found. Rows found wait for another car's rebuild too. A car nothing
/// is made again of is looked at at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_being_made_again_waits() {
    let k = kit();
    k.engine.idle().await;
    let here = car(&k, "Here");
    let live = |i: u64| {
        let at = T0 + i * DAY;
        Drive { id: timeline::drive_id(here, at), ..drive_of(Source::Live, here, at, OUR_KM + 50.0 * i as f64) }
    };
    let own: Vec<Drive> = (0..8).map(live).collect();
    k.db.upsert(here, &own).unwrap();
    assert_eq!(look(&k.engine, here).unwrap(), Look::Nothing, "its own alone, and no rebuild");
    k.db.upsert(here, &[charge_of(here, THEN, Some(THEIR_KM))]).unwrap();
    assert_eq!(look(&k.engine, here).unwrap(), Look::Found);

    // under way: marked with all still there, then with the logged ones gone
    mark(&k, here, true);
    assert_eq!(look(&k.engine, here).unwrap(), Look::Waits);
    assert!(set_aside(&k.engine, here).unwrap().is_empty());
    k.db.delete::<Drive>(here, &own.iter().map(|d| d.id).collect::<Vec<_>>()).unwrap();
    assert!(!anything(&k.engine, here).unwrap(), "nothing tells now");
    assert_eq!(look(&k.engine, here).unwrap(), Look::Waits);
    assert_eq!(all::<Charge>(&k, here).len(), 1);
    assert!(rehome::held_all(&k.db).unwrap().is_empty());
    k.db.upsert(here, &own).unwrap();
    mark(&k, here, false);

    // asked for and not begun
    let asked = format!("car/{here}/rebuild_asked");
    k.db.kv().put("engine", &asked, b"[[0,18446744073709551615]]").unwrap();
    assert_eq!(look(&k.engine, here).unwrap(), Look::Waits);
    k.db.kv().delete("engine", &asked).unwrap();

    // another car's: only what is found here waits for it
    let other = car(&k, "Other");
    mark(&k, other, true);
    assert_eq!(look(&k.engine, here).unwrap(), Look::Waits);
    k.db.delete::<Charge>(here, &[id(SRC, here, THEN)]).unwrap();
    assert_eq!(look(&k.engine, here).unwrap(), Look::Nothing);
    k.db.upsert(here, &[charge_of(here, THEN, Some(THEIR_KM))]).unwrap();
    mark(&k, other, false);
    assert_eq!(look(&k.engine, here).unwrap(), Look::Found);
    assert_eq!(set_aside(&k.engine, here).unwrap().len(), 1);
}

/// Two TeslaMate databases number their drives alike: a lot is never given to a car that has another drive under the
/// number, by anyone. The same drive there already is no hindrance.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lot_never_replaces_other_rows_of_the_car() {
    const TM: Source = Source::Teslamate;
    let k = kit();
    let (here, other) = (car(&k, "Here"), car(&k, "Other"));
    let numbered = |car: CarId, n: i64, at: u64| {
        let id = imported_id_of(TM, car, n);
        Drive { id, ..drive_of(TM, car, at, THEIR_KM) }
    };
    k.db.upsert(here, &[numbered(here, 40, THEN), numbered(here, 41, THEN + DAY)]).unwrap();
    let how = HoldAs { from_car: Some(here), why: "odometer".into(), ..Default::default() };
    let lot = rehome::open_lot(&k.db, TM, &how, false).unwrap();
    rehome::hold(&k.db, &lot, rehome::collect(&k.db, here, TM, &[(THEN, THEN + 2 * DAY)]).unwrap()).unwrap();

    let theirs = [numbered(other, 41, T0), numbered(other, 42, T0 + DAY)];
    k.db.upsert(other, &theirs).unwrap();
    assert!(rehome::in_the_way(&k.db, &lot, other).unwrap());
    let refused = rehome::assign(&k.engine, &lot, other).unwrap_err().to_string();
    assert_eq!(refused, rehome::OTHER_ROWS_THERE);
    assert_eq!(all::<Drive>(&k, other), theirs, "nothing changed");
    let h = rehome::held(&k.db, &lot).unwrap().unwrap();
    assert_eq!((h.status.as_str(), h.held.drives), ("waiting", 2));

    // the lot's own drive there already (an assignment cut off), and one of a number the lot has not
    k.db.delete::<Drive>(other, &[theirs[0].id]).unwrap();
    k.db.upsert(other, &[numbered(other, 41, THEN + DAY)]).unwrap();
    assert!(!rehome::in_the_way(&k.db, &lot, other).unwrap());
    assert_eq!(rehome::assign(&k.engine, &lot, other).unwrap().moved.drives, 2);
    let starts: Vec<u64> = all::<Drive>(&k, other).iter().map(|d| d.start_ms).collect();
    assert_eq!(starts, [THEN, THEN + DAY, T0 + DAY]);
}

/// The file read again brings a charge to the first car once more, with the import's cost, and it goes on to the car it
/// went to before: the cost typed there since stays, the import's comes back once the typed one is taken off. With none
/// typed the import's is simply the charge's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cost_typed_since_holds_when_the_rows_come_again() {
    use engine::costs::{Mode, clear_manual, set_manual};
    use import::Sink;
    for typed in [true, false] {
        let k = kit();
        let (here, other) = (car(&k, "Here"), car(&k, "Other"));
        own(&k, here, 8);
        theirs(&k, here);
        let lot = set_aside(&k.engine, here).unwrap()[0].held.clone().unwrap();
        rehome::assign(&k.engine, &lot, other).unwrap();
        let there = id(SRC, other, THEN);
        if typed {
            set_manual(&k.engine, other, there, Mode::Total, 12.5, "EUR", false).unwrap();
            // (a place's price it had before: the import's own goes before it)
            let price = br#"{"amount":7.0,"currency":"EUR","source":"tariff","gap_ms":0,"at_ms":1}"#;
            k.db.kv().put("engine", &format!("car/{other}/cost-before-typed/{there}"), price).unwrap();
        }

        theirs(&k, here);
        let mut sink = engine::importer::DbSink::teslafi(&k.engine);
        sink.currency = Some("EUR".into());
        let tm_id = i64::try_from(THEN / 1000).unwrap();
        sink.charge_costs(vec![import::SeenCost { car: here, tm_id, start_ms: THEN, cost: 4.5 }]).unwrap();
        let lot = set_aside(&k.engine, here).unwrap()[0].held.clone().unwrap();
        assert_eq!(sure_car(&k.engine, &lot).unwrap(), Some(other));
        rehome::assign(&k.engine, &lot, other).unwrap();
        let cost = || {
            let c = engine::query::charges::charge(&k.engine, other, there).unwrap().charge.cost;
            c.map(|c| c.amount)
        };
        assert_eq!(cost(), Some(if typed { 12.5 } else { 4.5 }));
        if typed {
            assert!(clear_manual(&k.engine, other, there).unwrap());
            assert_eq!(cost(), Some(4.5), "the import's, put aside behind it");
        }
    }
}

/// A move cut off part way is finished before another of the car begins: the second one's note would take its place, and
/// what was left on the car would stay there as well as in the first lot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_cut_off_is_finished_before_the_next() {
    let k = kit();
    let here = car(&k, "Here");
    own(&k, here, 8);
    theirs(&k, here);
    let f = foreign(&k.engine, here).unwrap().remove(0);
    let how = HoldAs { from_car: Some(here), why: "odometer".into(), ..Default::default() };
    let first = rehome::open_lot(&k.db, SRC, &how, false).unwrap();
    rehome::hold(&k.db, &first, rehome::collect(&k.db, here, SRC, &[f.span]).unwrap()).unwrap();
    // (killed there: the lot has all, the car has all still)
    k.db.kv().put("engine", &format!("car/{here}/moving-off"), format!("{first:?}").as_bytes()).unwrap();
    let km = |i: u64| THEIR_KM + 500.0 + 50.0 * i as f64;
    let run: Vec<Drive> = (0..3).map(|i| drive_of(SRC, here, THEN + (20 + i) * DAY, km(i))).collect();
    k.db.upsert(here, &run).unwrap();

    let moves = rehome::rehome_strays(&k.engine, here).unwrap();
    assert_eq!((moves.len(), moves[0].moved.drives), (1, 3), "{moves:?}");
    assert_ne!(moves[0].held.as_deref(), Some(first.as_str()));
    assert_eq!(counts(&k, here), (8, 1, 16), "nothing of the first is left");
    assert_eq!(rehome::held(&k.db, &first).unwrap().unwrap().held.rows, 4);
    assert!(!rehome::move_cut_off(&k.db, here).unwrap());
    // nothing cut off, nothing astray: nothing changes
    assert!(rehome::rehome_strays(&k.engine, here).unwrap().is_empty());
    assert_eq!(counts(&k, here), (8, 1, 16));
}

/// A move killed between the lot and the car, before the first row was taken off or part way: the next start ends it,
/// with one lot and nothing left over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_cut_off_is_ended_once() {
    let k = kit();
    let here = car(&k, "Here");
    own(&k, here, 8);
    theirs(&k, here);
    // the rows in the lot, still all on the car
    let f = foreign(&k.engine, here).unwrap().remove(0);
    let how = HoldAs {
        from_car: Some(here),
        first_odo_km: f.first_odo_km,
        last_odo_km: f.last_odo_km,
        why: "odometer".into(),
        ..Default::default()
    };
    let lot = rehome::open_lot(&k.db, SRC, &how, false).unwrap();
    rehome::hold(&k.db, &lot, rehome::collect(&k.db, here, SRC, &[f.span]).unwrap()).unwrap();
    let moves = set_aside(&k.engine, here).unwrap();
    assert_eq!((moves.len(), moves[0].held.as_deref()), (1, Some(lot.as_str())));
    assert_eq!(rehome::held_all(&k.db).unwrap().len(), 1);
    assert_eq!(rehome::held(&k.db, &lot).unwrap().unwrap().held.rows, 4);
    assert_eq!(counts(&k, here), (8, 1, 16));

    // the charge off the car, its states not yet
    assert!(!rehome::finish_move(&k.engine, here).unwrap());
    k.db.upsert(here, &[state(here, State::Online, THEN - HOUR, THEN + 5 * HOUR)]).unwrap();
    k.db.kv().put("engine", &format!("car/{here}/moving-off"), format!("{lot:?}").as_bytes()).unwrap();
    // (and a sample an import brought since, in the lot's time: not in the lot, so it stays)
    let at = THEN + 2 * HOUR;
    let s = Sample { t_ms: at, odometer_km: Some(OUR_KM - 100.0), ..Sample::default() };
    k.db.write_points(here, SRC, at, at + 1, &[s]).unwrap();
    assert!(anything(&k.engine, here).unwrap());
    assert!(rehome::finish_move(&k.engine, here).unwrap());
    assert_eq!(k.db.read_points::<Sample>(here, SRC, THEN, THEN + DAY).unwrap().len(), 1);
    assert_eq!(counts(&k, here), (8, 1, 16));
    assert!(!anything(&k.engine, here).unwrap());
    assert_eq!(rehome::held(&k.db, &lot).unwrap().unwrap().held.rows, 4);
}
