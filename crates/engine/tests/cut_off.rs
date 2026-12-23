//! Work in two steps that a killed server left between them, finished by the next start or the next import: a place's
//! price per minute from TeslaMate, the whole rebuild a preferred CAN key asks for (moved rows ask for none). Rows
//! seeded straight into the database; made-up cars in the open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::costs::{self, Mode};
use engine::importer::{DbSink, ReplayPlan, ReplaySink, imported_id};
use engine::placing::{PlaceExtra, extra, set_extra};
use engine::rehome::{Dest, move_rows};
use engine::{Engine, Options, query};
use import::{PlaceRow, Sink};
use model::{CarId, Charge, ChargeKind, Drive, Place, PlaceKind, Position, PricePlan, Source};
use std::sync::Arc;

const MIN: u64 = 60_000;
const DAY: u64 = 24 * 60 * MIN;
/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
const LAT: f64 = 10.0;
const LON: f64 = -30.0;

struct Kit {
    engine: Engine,
    db: db::Db,
    store: ingest::Store,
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
    let engine = Engine::new(db.clone(), store.clone(), options());
    engine.start().unwrap();
    Kit { engine, db, store, _dir: dir }
}

fn options() -> Options {
    Options { workers: 1, ..Options::default() }
}

/// The next start on the same folder, its work done.
async fn next_start(k: &Kit) -> Engine {
    let e = Engine::new(k.db.clone(), k.store.clone(), options());
    e.start().unwrap();
    e.idle().await;
    e
}

fn car(k: &Kit, keys: &[&str], preferred: Option<&str>) -> CarId {
    k.db.create_car(model::Car {
        id: 0,
        name: "Made-up".into(),
        vehicle_keys: keys.iter().map(|k| (*k).to_string()).collect(),
        preferred_key: preferred.map(str::to_string),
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

/// How many rebuilds of the car the engine's history has as done.
fn rebuilds(e: &Engine, car: CarId) -> usize {
    e.rebuild_history().unwrap().iter().filter(|r| r.state == "done" && r.cars.contains(&car)).count()
}

/// A logged charge of one hour at the place, 10 kWh.
fn charge(car: CarId, start: u64) -> Charge {
    Charge {
        id: timeline::charge_id(car, start),
        car,
        start_ms: start,
        end_ms: start + 60 * MIN,
        position: Some(Position { t_ms: start, lat: LAT, lon: LON, ..Position::default() }),
        place: None,
        address: None,
        kind: Some(ChargeKind::Ac),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(10.0),
        energy_used_kwh: None,
        energy_spans: None,
        start_soc: Some(40.0),
        end_soc: Some(60.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: None,
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source: Source::Live,
        inputs: Default::default(),
        rules_version: timeline::RULES_VERSION,
    }
}

fn amount(e: &Engine, ch: &Charge) -> Option<f64> {
    query::charges::charge(e, ch.car, ch.id).unwrap().charge.cost.map(|c| c.amount)
}

fn place(price: Option<PricePlan>) -> Place {
    Place { id: 0, name: "Made-up Garage".into(), kind: PlaceKind::Other, lat: LAT, lon: LON, radius_m: 100.0, price }
}

/// The place as TeslaMate's backup has it: 0.05 a minute.
fn row() -> PlaceRow {
    PlaceRow { tm_id: 1, place: place(None), per_minute_price: Some(0.05), session_fee: None, tm_radius_m: Some(100.0) }
}

fn at_0() -> PricePlan {
    PricePlan { currency: "EUR".into(), per_kwh: 0.0, rates: Vec::new(), session_fee: None }
}

fn import(e: &Engine) -> usize {
    let mut sink = DbSink::new(e);
    sink.currency = Some("EUR".into());
    sink.places(vec![row()]).unwrap();
    sink.places_added
}

/// Where an import was killed while it stored the place.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Cut {
    /// A server before: the plan of 0 per kWh stored, the price per minute not.
    PlanOnly,
    /// This one: the place stored, nothing beside it.
    PlaceOnly,
    /// This one: the price per minute stored, the plan not.
    NoPlan,
}

fn leave(k: &Kit, cut: Cut) {
    let p = k.db.add_place(place((cut == Cut::PlanOnly).then(at_0))).unwrap();
    if cut == Cut::NoPlan {
        // (what is beside it, as a whole import stores it on another place)
        let whole = kit();
        assert_eq!(import(&whole.engine), 1);
        let id = whole.db.places().unwrap()[0].id;
        set_extra(&k.db, p.id, extra(&whole.db, id).unwrap().as_ref()).unwrap();
    }
    k.engine.places_changed();
}

fn assert_by_the_minute(k: &Kit, cut: Cut) {
    let all = k.db.places().unwrap();
    assert_eq!(all.len(), 1, "{cut:?}");
    assert_eq!(all[0].price, Some(at_0()), "{cut:?}");
    let x = extra(&k.db, all[0].id).unwrap().expect("its price per minute");
    assert_eq!(x.price.and_then(|p| p.per_minute), Some(0.05), "{cut:?}");
}

/// The same backup imported again finishes a place its import was killed in, and the charges priced at 0 there
/// meanwhile get the price per minute.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_again_finishes_a_place_the_first_was_killed_in() {
    for cut in [Cut::PlanOnly, Cut::PlaceOnly, Cut::NoPlan] {
        let k = kit();
        let car = car(&k, &[], None);
        let ch = charge(car, T0 + DAY);
        k.db.upsert(car, std::slice::from_ref(&ch)).unwrap();
        leave(&k, cut);
        if cut == Cut::PlanOnly {
            k.engine.place_costs_soon();
            k.engine.idle().await;
            assert_eq!(amount(&k.engine, &ch), Some(0.0), "priced at what there was");
        }
        assert_eq!(import(&k.engine), 0, "{cut:?}: a second place");
        k.engine.idle().await;
        assert_by_the_minute(&k, cut);
        let got = amount(&k.engine, &ch).expect("a cost");
        assert!((got - 3.0).abs() < 1e-9, "{cut:?}: {got}");
    }
}

/// The imports' kept uploads, with the place in them.
struct Uploads;

impl engine::repair::ImportReplay for Uploads {
    fn drives(&self, e: &Engine, _: CarId) -> Result<engine::repair::Replayed, engine::repair::Unavailable> {
        ReplaySink::new(e, ReplayPlan::default(), Source::Teslamate).places(vec![row()]).unwrap();
        Ok(Default::default())
    }
}

/// Without another import: the next start finishes the place, from what is beside it or from the kept upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_next_start_finishes_a_place_an_import_was_killed_in() {
    for cut in [Cut::PlanOnly, Cut::NoPlan] {
        let k = kit();
        let car = car(&k, &[], None);
        let ch = charge(car, T0 + DAY);
        k.db.upsert(car, std::slice::from_ref(&ch)).unwrap();
        leave(&k, cut);
        if cut == Cut::PlanOnly {
            k.engine.set_import_replay(Arc::new(Uploads));
        }
        // (what each start queues)
        k.engine.place_costs_soon();
        k.engine.idle().await;
        assert_by_the_minute(&k, cut);
        let got = amount(&k.engine, &ch).expect("a cost");
        assert!((got - 3.0).abs() < 1e-9, "{cut:?}: {got}");
    }
}

/// A cost typed over the 0.00 a charge was priced at meanwhile stays when the place is finished; taken off, the charge
/// gets the price per minute, not the 0.00 put aside behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_typed_cost_at_a_place_finished_since_gives_way_to_its_price_per_minute() {
    for imported_again in [true, false] {
        let k = kit();
        let car = car(&k, &[], None);
        let logged = charge(car, T0 + DAY);
        let imported = Charge { id: imported_id(car, 1), source: Source::Teslamate, ..charge(car, T0 + 5 * DAY) };
        let all = [logged, imported];
        k.db.upsert(car, &all).unwrap();
        leave(&k, Cut::PlanOnly);
        k.engine.place_costs_soon();
        k.engine.idle().await;
        for ch in &all {
            assert_eq!(amount(&k.engine, ch), Some(0.0), "priced at what there was");
            costs::set_manual(&k.engine, car, ch.id, Mode::Total, 12.0, "EUR", false).unwrap();
        }
        if imported_again {
            assert_eq!(import(&k.engine), 0);
        } else {
            k.engine.set_import_replay(Arc::new(Uploads));
            k.engine.place_costs_soon();
        }
        k.engine.idle().await;
        assert_by_the_minute(&k, Cut::PlanOnly);
        for ch in &all {
            assert_eq!(amount(&k.engine, ch), Some(12.0), "imported again: {imported_again}");
            assert!(costs::clear_manual(&k.engine, car, ch.id).unwrap());
        }
        k.engine.idle().await;
        for ch in &all {
            let got = amount(&k.engine, ch).expect("a cost");
            assert!((got - 3.0).abs() < 1e-9, "{:?}, imported again: {imported_again}: {got}", ch.source);
        }
    }
}

/// A place whose price was saved on its page as free stays free, whatever a backup says of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_place_saved_as_free_stays_free() {
    let k = kit();
    car(&k, &[], None);
    let p = k.db.add_place(place(Some(at_0()))).unwrap();
    let saved = PlaceExtra { version: 1, created_ms: Some(T0), ..PlaceExtra::default() };
    set_extra(&k.db, p.id, Some(&saved)).unwrap();
    k.engine.places_changed();
    k.engine.set_import_replay(Arc::new(Uploads));
    assert_eq!(import(&k.engine), 0);
    k.engine.place_costs_soon();
    k.engine.idle().await;
    assert_eq!(extra(&k.db, p.id).unwrap(), Some(saved));
    assert_eq!(k.db.places().unwrap(), vec![p]);
}

/// Rows moved to another car, and the server killed right after: no car's logged history is made again for it, by the
/// server that moved them or the next start, so what the cars logged is there throughout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_moved_between_cars_leave_their_logged_history_as_it_is() {
    let k = kit();
    // (its own start done: it looks at no car any more)
    k.engine.idle().await;
    let (from, to) = (car(&k, &[], None), car(&k, &[], None));
    let start = T0 + DAY;
    let d = Drive {
        id: imported_id(from, 1),
        car: from,
        start_ms: start,
        end_ms: start + 20 * MIN,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(12_000.0),
        end_odometer_km: Some(12_010.0),
        distance_km: Some(10.0),
        speed_max_kmh: None,
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: None,
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source: Source::Teslamate,
        inputs: Default::default(),
        rules_version: 0,
    };
    k.db.upsert(from, &[d]).unwrap();
    // (no log is behind these: a rebuild in place would take them away for good)
    let logged = [charge(from, start + DAY), charge(to, start + DAY)];
    for c in &logged {
        k.db.upsert(c.car, std::slice::from_ref(c)).unwrap();
        costs::set_manual(&k.engine, c.car, c.id, Mode::Total, 6.5, "EUR", false).unwrap();
    }
    let moved = move_rows(&k.engine, from, &Dest::Car(to), Source::Teslamate, &[(start, start + DAY)]).unwrap();
    assert_eq!(moved.expect("a move").moved.drives, 1);
    assert!(!k.engine.rebuild_pending(from) && !k.engine.rebuild_pending(to));
    for _ in 0..2 {
        let e = next_start(&k).await;
        assert_eq!((rebuilds(&e, from), rebuilds(&e, to)), (0, 0));
        assert!(!e.rebuild_pending(from) && !e.rebuild_pending(to));
        assert_eq!(logged.each_ref().map(|c| amount(&e, c)), [Some(6.5); 2]);
    }
}

/// A preferred key a server before stored, which kept the rebuild it asks for in memory alone: a car with no stored
/// second that shows it does not follow the key (two keys that never shared any, here) is not made again, nor is one
/// with nothing to choose from. (One that shows it: `tests/pipeline.rs`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_preferred_key_the_history_does_not_show_unfollowed_starts_no_rebuild() {
    let k = kit();
    // (its own start done: it looks at no car any more)
    k.engine.idle().await;
    let chosen = car(&k, &["feedc0ffee42", "feedc0ffee43"], Some("feedc0ffee43"));
    let none = car(&k, &["feedc0ffee44", "feedc0ffee45"], None);
    let one = car(&k, &["feedc0ffee46"], Some("feedc0ffee46"));
    for _ in 0..2 {
        let e = next_start(&k).await;
        assert_eq!([chosen, none, one].map(|c| rebuilds(&e, c)), [0, 0, 0]);
    }
}
