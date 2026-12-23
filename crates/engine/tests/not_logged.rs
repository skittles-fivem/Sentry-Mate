//! Charges no input logged, estimated when read ([`engine::query::not_logged`]): which rises of the battery count, what
//! one costs, a cost typed on one, and the totals it is in. Rows seeded straight into the database; made-up values, the
//! open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::costs::{self, Mode};
use engine::importer::imported_id_of;
use engine::query::charges::{ChargeView, ChargesQuery};
use engine::query::not_logged::is_id;
use engine::query::places::{Asker, Draft, Price};
use engine::query::{Paging, Period};
use engine::{Engine, Options, query, rehome};
use model::{Car, CarId, Charge, ChargeKind, Drive, Inputs, Position, Source};
use std::sync::Arc;

/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
const MIN: u64 = 60_000;
const H: u64 = 60 * MIN;
const DAY: u64 = 24 * H;
const TM: Source = Source::Teslamate;
/// From the end of the fifth day's drive to the start of the sixth's: the charge between them was not logged.
const WINDOW: (u64, u64) = (T0 + 4 * DAY + 9 * H, T0 + 5 * DAY + 8 * H);

struct Kit {
    db: db::Db,
    e: Engine,
    car: CarId,
    _dir: tempfile::TempDir,
}

fn add_car(db: &db::Db, name: &str) -> CarId {
    let car = Car {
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
    };
    db.create_car(car).unwrap().id
}

/// A car with a drive each morning of six days, and a charge at the same spot on the first `charged` evenings.
fn kit(charged: u64) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let vault = Arc::new(v);
    let db = db::Db::open(&data, vault.clone(), db::Options::default()).unwrap();
    let car = add_car(&db, "Made-up");
    let store = ingest::Store::new(data.join("can"), vault);
    let e = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
    let k = Kit { db, e, car, _dir: dir };
    k.db.upsert(car, &(0..6).map(|d| k.drive(d)).collect::<Vec<_>>()).unwrap();
    k.db.upsert(car, &(0..charged).map(|d| k.charge(d)).collect::<Vec<_>>()).unwrap();
    k
}

impl Kit {
    /// A round trip of an hour and 70 km: from 80 to 60 % and from 320 to 240 km of range, at 15 °C.
    fn drive(&self, day: u64) -> Drive {
        let start_ms = T0 + day * DAY + 8 * H;
        let odo = 20_000.0 + day as f64 * 70.0;
        let at = |t_ms, km| Position { t_ms, lat: -30.0, lon: -140.0, odometer_km: Some(km), ..Position::default() };
        Drive {
            id: imported_id_of(TM, self.car, day as i64 + 1),
            car: self.car,
            start_ms,
            end_ms: start_ms + H,
            start: Some(at(start_ms, odo)),
            end: Some(at(start_ms + H, odo + 70.0)),
            start_place: None,
            end_place: None,
            start_address: None,
            end_address: None,
            start_odometer_km: Some(odo),
            end_odometer_km: Some(odo + 70.0),
            distance_km: Some(70.0),
            speed_max_kmh: None,
            power_max_kw: None,
            power_min_kw: None,
            energy_used_kwh: Some(14.0),
            start_soc: Some(80.0),
            end_soc: Some(60.0),
            start_range_km: Some(320.0),
            end_range_km: Some(240.0),
            outside_temp_avg_c: Some(15.0),
            inside_temp_avg_c: None,
            ascent_m: None,
            descent_m: None,
            source: TM,
            inputs: Inputs::NONE,
            rules_version: 0,
        }
    }

    /// The charge of a day's evening: from 60 to 80 %, 15 kWh added of 16.5 from the grid.
    fn charge(&self, day: u64) -> Charge {
        let start_ms = T0 + day * DAY + 20 * H;
        Charge {
            id: imported_id_of(TM, self.car, day as i64 + 1),
            car: self.car,
            start_ms,
            end_ms: start_ms + 3 * H,
            position: Some(Position { t_ms: start_ms, lat: -30.0, lon: -140.0, ..Position::default() }),
            place: None,
            address: None,
            kind: Some(ChargeKind::Ac),
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: Some(15.0),
            energy_used_kwh: Some(16.5),
            energy_spans: None,
            start_soc: Some(60.0),
            end_soc: Some(80.0),
            start_range_km: Some(240.0),
            end_range_km: Some(320.0),
            power_max_kw: Some(7.0),
            outside_temp_avg_c: Some(15.0),
            battery_temp_avg_c: None,
            cost: None,
            source: TM,
            inputs: Inputs::NONE,
            rules_version: 0,
        }
    }

    /// A top-up at the same spot, `n` hours into the fifth day: 0.5 kWh added of 0.8 from the grid.
    fn top_up(&self, n: u64) -> Charge {
        let start_ms = T0 + 4 * DAY + n * H;
        Charge {
            id: imported_id_of(TM, self.car, 20 + n as i64),
            start_ms,
            end_ms: start_ms + H / 2,
            position: Some(Position { t_ms: start_ms, lat: -30.0, lon: -140.0, ..Position::default() }),
            energy_added_kwh: Some(0.5),
            energy_used_kwh: Some(0.8),
            start_soc: Some(80.0),
            start_range_km: Some(320.0),
            ..self.charge(4)
        }
    }

    fn put(&self, ch: &Charge) {
        self.db.upsert(self.car, std::slice::from_ref(ch)).unwrap();
    }

    fn list(&self, car: CarId, not_logged: Option<bool>) -> query::charges::ChargesPage {
        let q = ChargesQuery { not_logged, ..ChargesQuery::default() };
        query::charges::car_charges(&self.e, car, &q, &Paging::first(50)).unwrap()
    }

    fn estimates(&self) -> Vec<ChargeView> {
        self.list(self.car, Some(true)).items
    }

    /// The one estimate of the car.
    fn estimate(&self) -> ChargeView {
        let mut all = self.estimates();
        assert_eq!(all.len(), 1, "{all:?}");
        all.remove(0)
    }

    /// Whether there is an estimate once `change` was made to the drive before the window and the one after it.
    fn with(&self, change: impl FnOnce(&mut Drive, &mut Drive)) -> bool {
        let (mut before, mut after) = (self.drive(4), self.drive(5));
        change(&mut before, &mut after);
        self.db.upsert(self.car, &[before, after]).unwrap();
        !self.estimates().is_empty()
    }

    fn type_total(&self, id: u64, amount: f64) {
        costs::set_manual(&self.e, self.car, id, Mode::Total, amount, "EUR", false).unwrap();
    }

    fn typed_record(&self, car: CarId) -> bool {
        self.db.kv().get("engine", &format!("car/{car}/not-logged-costs")).unwrap().is_some()
    }

    /// Saves the spot as a place, with a price per kWh or none.
    fn save_spot(&self, radius_m: f64, per_kwh: Option<f64>) -> Asker {
        let spot = Draft {
            name: "Made-up spot".into(),
            kind: "other".into(),
            lat: -30.0,
            lon: -140.0,
            radius_m,
            time_zone: Some("UTC".into()),
            prices: Vec::new(),
            price_at: None,
        };
        let price = per_kwh.map(|_| Price {
            currency: "EUR".into(),
            per_kwh,
            per_minute: None,
            rates: Vec::new(),
            session_fee: None,
            tiers: None,
        });
        let who = Asker::admin(vec![self.car]);
        query::places::create(&self.e, &who, spot.with_price(price)).unwrap();
        who
    }

    async fn price(&self) {
        self.e.place_costs_soon();
        self.e.idle().await;
    }
}

fn id_of(v: &ChargeView) -> u64 {
    v.id.parse().unwrap()
}

fn cost_of(v: &ChargeView) -> Option<(f64, &str)> {
    v.cost.as_ref().map(|k| (k.amount, k.source.as_str()))
}

fn near(v: Option<f64>, want: f64) -> bool {
    v.is_some_and(|x| (x - want).abs() < 0.02)
}

/// The charge between two drives, with what the car's other charges at the spot say of it.
#[test]
fn a_rise_no_input_logged_a_charge_for_is_estimated() {
    let k = kit(4);
    let v = k.estimate();
    assert!(is_id(id_of(&v)) && v.flags.not_logged, "{v:?}");
    assert_eq!((v.start_ms, v.end_ms, v.charging_ms), (WINDOW.0, Some(WINDOW.1), None));
    assert_eq!((v.start_soc_pct, v.end_soc_pct, v.kind), (Some(60.0), Some(80.0), Some("ac")));
    assert!(near(v.energy_added_kwh, 15.0) && near(v.energy_grid_kwh, 16.5), "{v:?}");
    assert_eq!((v.energy_grid_source, v.efficiency_pct, v.power_avg_kw), (Some("estimated"), None, None));
    assert!(v.cost.is_none(), "none of the others has a cost: {v:?}");
    assert_eq!(k.list(k.car, Some(false)).items.len(), 4);
    assert!(!k.typed_record(k.car), "reading writes nothing");
}

/// Each rule just under and just over its limit.
#[test]
fn only_a_rise_a_charge_alone_makes_counts() {
    let k = kit(4);
    let up = |d: &mut Drive, points: f64| {
        d.start_soc = Some(60.0 + points);
        d.start_range_km = Some(240.0 + points * 4.0);
    };
    let outside = |a: &mut Drive, b: &mut Drive, c: Option<f64>| {
        (a.outside_temp_avg_c, b.outside_temp_avg_c) = (c, c);
    };
    assert!(k.with(|_, _| {}));
    // how far it rose
    assert!(!k.with(|_, b| up(b, 5.5)), "under 6 points");
    assert!(k.with(|_, b| up(b, 6.5)));
    // in the cold, or with no temperature known, a battery that warms up may have made it
    for c in [Some(-5.0), None] {
        assert!(!k.with(|a, b| {
            up(b, 11.0);
            outside(a, b, c);
        }));
        assert!(k.with(|a, b| {
            up(b, 13.0);
            outside(a, b, c);
        }));
    }
    // the range rose with it
    assert!(!k.with(|_, b| b.start_range_km = Some(240.0)));
    assert!(!k.with(|_, b| b.start_range_km = Some(280.0)));
    // a % that is not known is worked out from the range
    assert!(k.with(|_, b| b.start_soc = None));
    // the car stood still
    let further = |d: &mut Drive, km: f64| {
        d.start_odometer_km = d.start_odometer_km.map(|x| x + km);
        if let Some(p) = d.start.as_mut() {
            p.odometer_km = d.start_odometer_km;
        }
    };
    assert!(!k.with(|_, b| further(b, 1.5)));
    assert!(k.with(|_, b| further(b, 0.9)));
    // no car charges that fast
    assert!(!k.with(|a, b| a.end_ms = b.start_ms - 2 * MIN));
    // both rows are of one source
    k.db.delete::<Drive>(k.car, &[k.drive(5).id]).unwrap();
    let other = Drive { id: imported_id_of(Source::Teslafi, k.car, 6), source: Source::Teslafi, ..k.drive(5) };
    k.db.upsert(k.car, &[k.drive(4), other]).unwrap();
    assert!(k.estimates().is_empty());
}

/// A charge that is there takes the estimate's place by being there.
#[test]
fn a_real_charge_in_the_window_takes_its_place() {
    let k = kit(4);
    k.estimate();
    k.db.upsert(k.car, &[k.charge(4)]).unwrap();
    assert!(k.estimates().is_empty());
    assert_eq!(k.list(k.car, None).totals.count, 5);
}

/// The cost is what the others at the spot cost per kWh, in one currency; fewer than three say nothing.
#[test]
fn it_costs_what_the_others_there_cost() {
    let k = kit(4);
    for day in 0..4 {
        k.type_total(k.charge(day).id, 4.5);
    }
    assert_eq!(cost_of(&k.estimate()), Some((4.5, "estimated")));
    costs::set_manual(&k.e, k.car, k.charge(2).id, Mode::Total, 4.5, "USD", false).unwrap();
    assert_eq!(cost_of(&k.estimate()), None, "two currencies");

    // the first four days alone, so that one charge is missing
    let few = kit(2);
    few.db.delete::<Drive>(few.car, &[few.drive(4).id, few.drive(5).id]).unwrap();
    for day in 0..2 {
        few.type_total(few.charge(day).id, 4.5);
    }
    let v = few.estimate();
    assert_eq!((v.kind, v.energy_grid_kwh, cost_of(&v)), (None, None, None), "{v:?}");
}

/// The nearest charges at the spot are top-ups of 0.5 kWh, which lose a good part on the way: the cost is still its
/// energy from the grid at the price per kWh from the grid, as the page says both. With no grid energy known it is over
/// the energy added, at what the larger charges cost.
#[test]
fn top_ups_beside_it_do_not_make_it_dearer() {
    let k = kit(4);
    let all: Vec<Charge> = (0..4).map(|d| k.charge(d)).chain((1..=5).map(|n| k.top_up(n))).collect();
    // (0.30 per kWh from the grid)
    for ch in &all {
        k.put(ch);
        k.type_total(ch.id, (ch.energy_used_kwh.unwrap() * 30.0).round() / 100.0);
    }
    let price = |v: &ChargeView| v.price_per_kwh.as_ref().map(|p| (p.value, p.basis));
    let v = k.estimate();
    assert!(near(v.energy_grid_kwh, 16.5), "{v:?}");
    assert_eq!((cost_of(&v), price(&v)), (Some((4.95, "estimated")), Some((0.3, "grid"))), "{v:?}");

    for ch in all {
        k.put(&Charge { energy_used_kwh: None, ..ch });
    }
    let v = k.estimate();
    assert!(v.energy_grid_kwh.is_none(), "{v:?}");
    assert_eq!((cost_of(&v), price(&v)), (Some((4.95, "estimated")), Some((0.33, "pack"))), "{v:?}");
}

/// Where there are top-ups alone they do not say what a larger charge costs, unless they were free: so is it then.
#[test]
fn top_ups_alone_say_only_that_a_spot_is_free() {
    let k = kit(4);
    // (the larger charges were somewhere else)
    for ch in (0..4).map(|d| k.charge(d)) {
        let position = ch.position.clone().map(|p| Position { lat: -31.0, ..p });
        k.put(&Charge { position, ..ch });
    }
    let cost_at = |each: f64| {
        for n in 1..=5 {
            let ch = Charge { energy_used_kwh: None, ..k.top_up(n) };
            k.put(&ch);
            k.type_total(ch.id, each);
        }
        k.estimate().cost.map(|c| c.amount)
    };
    assert_eq!(cost_at(0.0), Some(0.0));
    assert_eq!(cost_at(0.24), None);
}

/// A place's price per kWh is exact in the smallest charge: the nearest top-ups say it, not the larger charges of
/// before, which cost another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_nearest_top_ups_say_a_places_price() {
    let k = kit(4);
    for day in 0..4 {
        k.type_total(k.charge(day).id, 1.98);
    }
    for n in 1..=5 {
        k.put(&k.top_up(n));
    }
    k.e.start().unwrap();
    k.save_spot(100.0, Some(0.3));
    k.price().await;
    let v = k.estimate();
    assert!(near(v.energy_grid_kwh, 16.5), "{v:?}");
    assert_eq!(cost_of(&v), Some((4.95, "estimated")), "{v:?}");
}

/// Moved from one end of a saved place to the other with no drive logged, it charged at that place all the same.
#[test]
fn a_car_moved_within_a_saved_place_charged_there() {
    let k = kit(4);
    for day in 0..4 {
        k.type_total(k.charge(day).id, 4.5);
    }
    // (about 220 m)
    assert!(k.with(|_, b| {
        b.start_odometer_km = b.start_odometer_km.map(|km| km + 0.6);
        let p = b.start.as_mut().unwrap();
        (p.lat, p.odometer_km) = (p.lat - 0.002, b.start_odometer_km);
    }));
    let v = k.estimate();
    assert!(v.position.is_none() && v.kind.is_none() && v.cost.is_none(), "no saved place: {v:?}");
    k.save_spot(400.0, None);
    let v = k.estimate();
    assert!(v.place.is_some() && v.position.is_some(), "{v:?}");
    assert!(near(v.energy_grid_kwh, 16.5), "{v:?}");
    assert_eq!((v.kind, cost_of(&v)), (Some("ac"), Some((4.5, "estimated"))), "{v:?}");
}

/// A cost typed on an estimate stays on it, and goes to the real charge that comes in its place, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_typed_cost_goes_to_the_charge_that_was_missing() {
    let k = kit(4);
    k.e.start().unwrap();
    k.e.idle().await;
    let id = id_of(&k.estimate());
    assert!(!costs::clear_manual(&k.e, k.car, id).unwrap(), "none typed yet");
    assert!(costs::set_manual(&k.e, k.car, id, Mode::PerMinute, 0.1, "EUR", false).is_err());
    let per_kwh = costs::set_manual(&k.e, k.car, id, Mode::PerKwh, 0.2, "EUR", true).unwrap();
    assert!(near(Some(per_kwh.amount), 3.3), "over the energy from the grid: {per_kwh:?}");
    k.type_total(id, 6.0);
    assert_eq!(cost_of(&k.estimate()), Some((6.0, "manual")));
    k.price().await;
    assert_eq!(cost_of(&k.estimate()), Some((6.0, "manual")), "no real charge yet");

    let real = k.charge(4);
    k.db.upsert(k.car, std::slice::from_ref(&real)).unwrap();
    k.price().await;
    let shown = || query::charges::charge(&k.e, k.car, real.id).unwrap().charge;
    assert_eq!(cost_of(&shown()), Some((6.0, "manual")));
    assert!(k.estimates().is_empty() && !k.typed_record(k.car));
    // taken off, it stays off
    assert!(costs::clear_manual(&k.e, k.car, real.id).unwrap());
    k.price().await;
    assert_eq!(cost_of(&shown()), None);
}

/// A cost typed on the real charge wins over the one typed on the estimate before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cost_typed_on_the_real_charge_stays() {
    let k = kit(4);
    k.e.start().unwrap();
    k.e.idle().await;
    k.type_total(id_of(&k.estimate()), 6.0);
    let real = k.charge(4);
    k.db.upsert(k.car, std::slice::from_ref(&real)).unwrap();
    k.type_total(real.id, 5.0);
    k.price().await;
    let shown = || query::charges::charge(&k.e, k.car, real.id).unwrap().charge;
    assert_eq!(cost_of(&shown()), Some((5.0, "manual")));
    // and with that one taken off, the other does not come back on it
    assert!(costs::clear_manual(&k.e, k.car, real.id).unwrap());
    k.price().await;
    assert_eq!(cost_of(&shown()), None);
}

/// Where a real charge takes only a part of the window, it has its own cost and the estimate of the rest its own: the
/// cost typed for the whole is on neither, and is there again once the real one is gone.
#[test]
fn a_typed_cost_is_not_on_what_a_real_charge_leaves() {
    let k = kit(4);
    k.type_total(id_of(&k.estimate()), 6.0);
    let half = Charge {
        start_soc: Some(70.0),
        start_range_km: Some(280.0),
        energy_added_kwh: Some(7.5),
        energy_used_kwh: Some(8.25),
        ..k.charge(4)
    };
    k.db.upsert(k.car, std::slice::from_ref(&half)).unwrap();
    let rest = k.estimate();
    assert_eq!((rest.start_soc_pct, rest.end_soc_pct, cost_of(&rest)), (Some(60.0), Some(70.0), None), "{rest:?}");
    assert!(!costs::clear_manual(&k.e, k.car, id_of(&rest)).unwrap(), "none is on it");
    k.db.delete::<Charge>(k.car, &[half.id]).unwrap();
    assert_eq!(cost_of(&k.estimate()), Some((6.0, "manual")));
}

/// A cost typed on one estimate leaves the one typed on another, though that one's window met both.
#[test]
fn a_cost_typed_on_one_estimate_leaves_the_others() {
    let k = kit(4);
    assert!(k.with(|a, _| {
        a.end_soc = Some(20.0);
        a.end_range_km = Some(80.0);
    }));
    k.type_total(id_of(&k.estimate()), 6.0);
    // a small charge in between makes two of it
    let small = Charge {
        start_soc: Some(69.0),
        end_soc: Some(71.0),
        start_range_km: Some(276.0),
        end_range_km: Some(284.0),
        energy_added_kwh: Some(1.5),
        energy_used_kwh: Some(1.65),
        ..k.charge(4)
    };
    k.db.upsert(k.car, &[small]).unwrap();
    // (the newest first)
    let typed = || k.estimates().iter().map(|v| cost_of(v).map(|c| c.0)).collect::<Vec<_>>();
    assert_eq!(typed(), [None, Some(6.0)]);
    let second = id_of(&k.estimates()[0]);
    for amount in [2.0, 3.0] {
        k.type_total(second, amount);
        assert_eq!(typed(), [Some(amount), Some(6.0)]);
    }
    assert!(costs::clear_manual(&k.e, k.car, second).unwrap());
    assert_eq!(typed(), [None, Some(6.0)]);
}

/// With no time of its own it comes last in a list sorted by time, whichever way, from page to page.
#[test]
fn sorted_by_duration_it_comes_last() {
    let k = kit(4);
    let long = Charge { end_ms: k.charge(1).end_ms + H, ..k.charge(1) };
    k.db.upsert(k.car, &[long]).unwrap();
    for (dir, first) in [("asc", 3 * H), ("desc", 4 * H)] {
        let q = ChargesQuery { sort: Some("duration".into()), dir: Some(dir.into()), ..ChargesQuery::default() };
        let (mut paging, mut times) = (Paging::first(2), Vec::new());
        loop {
            let page = query::charges::car_charges(&k.e, k.car, &q, &paging).unwrap();
            times.extend(page.items.iter().map(|v| v.charging_ms));
            if page.next.is_none() {
                break;
            }
            paging.after = page.next;
        }
        assert_eq!((times.len(), times[0], times[4]), (5, Some(first), None), "{dir}: {times:?}");
    }
}

/// A saved place counts it among its charges, and says so.
#[test]
fn a_place_says_how_many_of_its_charges_are_estimates() {
    let k = kit(4);
    let who = k.save_spot(100.0, None);
    let places = query::places::places(&k.e, &who, &Default::default(), &Paging::first(5)).unwrap().items;
    let counts = &places[0].counts;
    assert_eq!((places.len(), counts.charges, counts.charges_not_logged), (1, 5, 1));
}

/// The rows moved to another car take the cost typed on an estimate between them along.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_typed_cost_moves_with_its_rows() {
    let k = kit(4);
    k.type_total(id_of(&k.estimate()), 6.0);
    k.e.start().unwrap();
    k.e.idle().await;
    let to = add_car(&k.db, "Made-up 2");
    rehome::move_rows(&k.e, k.car, &rehome::Dest::Car(to), TM, &[(0, u64::MAX)]).unwrap().unwrap();
    assert!(!k.typed_record(k.car) && k.typed_record(to));
    let there = k.list(to, Some(true)).items;
    assert_eq!(there.iter().map(cost_of).collect::<Vec<_>>(), [Some((6.0, "manual"))]);
}

/// Every page counts it alike, and it is in no figure that needs a measured charge.
#[test]
fn the_lists_and_the_reports_agree() {
    let k = kit(4);
    for day in 0..4 {
        k.type_total(k.charge(day).id, 4.5);
    }
    let (e, all) = (&k.e, Period::new(Some(T0), Some(T0 + 7 * DAY)));
    let list = k.list(k.car, None).totals;
    assert_eq!((list.count, list.charges_not_logged, list.unpriced), (5, 1, 0));
    assert_eq!(list.avg_duration_ms, Some(3 * H), "over the four whose time is known");
    let amounts = |m: &[query::Money]| m.iter().map(|m| (m.amount * 100.0).round()).collect::<Vec<_>>();
    assert_eq!(amounts(&list.cost_by_currency), [2250.0]);
    assert_eq!(amounts(&list.cost_not_logged_by_currency), [450.0]);

    let stats = query::charges::charging_stats(e, &[k.car], &ChargesQuery::default()).unwrap();
    assert_eq!((stats.count, stats.charges_not_logged), (5, 1));
    assert_eq!(stats.cost_by_currency, list.cost_by_currency);

    let spots = query::charges::charging_places(e, &[k.car], &ChargesQuery::default(), None, &Paging::first(5));
    let spot = spots.unwrap().items.remove(0);
    assert_eq!((spot.sessions, spot.charges_not_logged), (5, 1));
    assert_eq!(spot.cost_by_currency, list.cost_by_currency);
    assert_eq!(spot.cost_not_logged_by_currency, list.cost_not_logged_by_currency);

    let rows = query::reports::statistics(e, &[k.car], "all", &all, &Paging::first(5)).unwrap().items;
    let row = &rows[0];
    assert_eq!((row.charges, row.charges_not_logged), (5, 1));
    assert_eq!((row.charges_priced, row.charges_estimated), (4, 1));
    assert_eq!(row.cost_total_by_currency, list.cost_by_currency);
    assert!(near(Some(row.energy_added_kwh), 75.0) && near(row.energy_grid_kwh, 82.5), "{row:?}");

    let totals = query::reports::totals(e, k.car, None).unwrap().body;
    assert_eq!((totals.charges, totals.charges_not_logged, totals.ac.charges), (5, 1, 5));
    assert!(near(Some(totals.energy_added_kwh), 75.0) && near(totals.energy_grid_kwh, 82.5), "{totals:?}");

    let trip = query::trips::trip(e, k.car, &all, T0 + 7 * DAY).unwrap().body;
    assert_eq!((trip.charges.len(), trip.charges_not_logged), (5, 1));
    assert_eq!(trip.cost.by_currency, list.cost_by_currency);

    let visits = query::travel::visits_summary(e, &[k.car], &query::travel::VisitsQuery::default()).unwrap();
    assert_eq!((visits.charges_not_logged, visits.efficiency.charges_counted), (1, 4));
    assert_eq!(visits.cost_by_currency, list.cost_by_currency);

    // its own row beside the stay, whose loss it hides
    let id = k.estimate().id;
    let q = query::timeline::TimelineQuery { period: all, ..Default::default() };
    let rows = query::timeline::timeline(e, k.car, &q, &Paging::first(100)).unwrap().body.items;
    let its: Vec<_> = rows.iter().filter(|r| r.kind == "charge" && r.duration_ms.is_none()).collect();
    assert_eq!(its.len(), 1, "{its:?}");
    assert_eq!(its[0].reference, Some(serde_json::json!({ "charge": id })));
    let spells = query::parked::parked(e, k.car, &all, None, &Paging::first(100)).unwrap().body.items;
    let stay = spells.iter().find(|s| s.start_ms == WINDOW.0).unwrap();
    assert_eq!((stay.charge_not_logged.as_deref(), stay.energy_kwh), (Some(id.as_str()), None));
    assert_eq!(spells.iter().filter(|s| s.charge_not_logged.is_some()).count(), 1);
}
