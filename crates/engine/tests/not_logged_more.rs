//! Charges no input logged, estimated when read ([`engine::query::not_logged`]): what holds an estimate back (a log
//! that waits, a rebuild, a held lot, a charge that is not shown), what the charges beside it take off it, where the
//! car stood and how cold it was, a cost typed on one, and what never sees an estimate. Rows seeded straight into the
//! database; made-up values, the open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::costs::{self, Mode};
use engine::importer::imported_id_of;
use engine::invoices::Session;
use engine::query::charges::{ChargeView, ChargesQuery};
use engine::query::imports::{Matches, TeslafiSettings, teslafi_run};
use engine::query::{Paging, Period};
use engine::rehome::{self, Bundle, HoldAs};
use engine::{Engine, Options, query};
use model::{
    Car, CarId, Charge, ChargeKind, ChargePoint, Drive, Input, Inputs, Position, Sample, Source, State, StateSpan,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
const MIN: u64 = 60_000;
const H: u64 = 60 * MIN;
const DAY: u64 = 24 * H;
const TM: Source = Source::Teslamate;
const KEY: &str = "c0ffeec0ffee";
/// From the end of the fifth day's drive to the start of the sixth's: the charge between them was not logged.
const WINDOW: (u64, u64) = (T0 + 4 * DAY + 9 * H, T0 + 5 * DAY + 8 * H);

struct Kit {
    db: db::Db,
    e: Engine,
    store: ingest::Store,
    car: CarId,
    /// Where its rows come from.
    source: Source,
    _dir: tempfile::TempDir,
}

fn add_car(db: &db::Db, name: &str, keys: &[&str]) -> CarId {
    let car = Car {
        id: 0,
        name: name.into(),
        vehicle_keys: keys.iter().map(|k| (*k).to_string()).collect(),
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

/// A car with no rows.
fn bare(source: Source, keys: &[&str]) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let vault = Arc::new(v);
    let db = db::Db::open(&data, vault.clone(), db::Options::default()).unwrap();
    let car = add_car(&db, "Made-up", keys);
    let store = ingest::Store::new(data.join("can"), vault);
    let e = Engine::new(db.clone(), store.clone(), Options { workers: 1, ..Options::default() });
    Kit { db, e, store, car, source, _dir: dir }
}

/// A car with a drive each morning of six days, and a charge at the same spot on the first four evenings.
fn kit_of(source: Source, keys: &[&str]) -> Kit {
    let k = bare(source, keys);
    k.db.upsert(k.car, &(0..6).map(|d| k.drive(d)).collect::<Vec<_>>()).unwrap();
    k.db.upsert(k.car, &(0..4).map(|d| k.charge(d)).collect::<Vec<_>>()).unwrap();
    k
}

fn kit() -> Kit {
    kit_of(TM, &[])
}

impl Kit {
    fn id(&self, day: u64, start_ms: u64) -> u64 {
        match self.source {
            Source::Live => timeline::drive_id(self.car, start_ms),
            _ => imported_id_of(self.source, self.car, day as i64 + 1),
        }
    }

    /// A round trip of an hour and 70 km: from 80 to 60 % and from 320 to 240 km of range, at 15 °C.
    fn drive(&self, day: u64) -> Drive {
        let start_ms = T0 + day * DAY + 8 * H;
        let odo = 20_000.0 + day as f64 * 70.0;
        let at = |t_ms, km| Position { t_ms, lat: -30.0, lon: -140.0, odometer_km: Some(km), ..Position::default() };
        Drive {
            id: self.id(day, start_ms),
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
            source: self.source,
            inputs: Inputs::NONE,
            rules_version: 0,
        }
    }

    /// The charge of a day's evening: from 60 to 80 %, 15 kWh added of 16.5 from the grid.
    fn charge(&self, day: u64) -> Charge {
        let start_ms = T0 + day * DAY + 20 * H;
        Charge {
            id: self.id(day, start_ms),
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
            source: self.source,
            inputs: Inputs::NONE,
            rules_version: 0,
        }
    }

    /// The fifth evening's charge logged for its first half alone (60 to 70 %), with `kwh` added: what is missing after
    /// it takes 7.5 kWh.
    fn first_half(&self, kwh: f64) -> Charge {
        Charge {
            end_soc: Some(70.0),
            end_range_km: Some(280.0),
            energy_added_kwh: Some(kwh),
            energy_used_kwh: Some(kwh * 1.1),
            ..self.charge(4)
        }
    }

    /// The same charge logged for its second half alone (70 to 80 %).
    fn second_half(&self) -> Charge {
        Charge {
            start_soc: Some(70.0),
            start_range_km: Some(280.0),
            energy_added_kwh: Some(7.5),
            energy_used_kwh: Some(8.25),
            ..self.charge(4)
        }
    }

    fn list(&self, car: CarId, not_logged: bool) -> Vec<ChargeView> {
        let q = ChargesQuery { not_logged: Some(not_logged), ..ChargesQuery::default() };
        query::charges::car_charges(&self.e, car, &q, &Paging::first(50)).unwrap().items
    }

    fn estimates(&self) -> Vec<ChargeView> {
        self.list(self.car, true)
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

    fn put(&self, ch: &Charge) {
        self.db.upsert(self.car, std::slice::from_ref(ch)).unwrap();
    }

    /// The car's outside temperature `c`, read at `t`.
    fn read_outside(&self, t_ms: u64, c: f64) {
        let s = Sample { t_ms, outside_temp_c: Some(c), ..Sample::default() };
        self.db.write_points(self.car, self.source, t_ms, t_ms + 1, &[s]).unwrap();
    }

    /// Live logging was there in `[a, b)`: an imported row that starts in it is not shown.
    fn live_there(&self, a: u64, b: u64) {
        let span = StateSpan {
            car: self.car,
            state: State::Online,
            start_ms: a,
            end_ms: b,
            buses: Vec::new(),
            source: Source::Live,
            inputs: Inputs::NONE,
        };
        self.db.upsert(self.car, &[db::StateRow { id: timeline::drive_id(self.car, a), span }]).unwrap();
    }

    /// A new held lot with the fifth evening's charge.
    fn hold(&self, how: &HoldAs) -> String {
        self.hold_charge(how, self.charge(4))
    }

    fn hold_charge(&self, how: &HoldAs, ch: Charge) -> String {
        let lot = rehome::open_lot(&self.db, TM, how, false).unwrap();
        let mut b = Bundle::new(TM);
        b.spans = vec![(ch.start_ms, ch.end_ms)];
        b.charges = vec![ch];
        rehome::hold(&self.db, &lot, b).unwrap();
        lot
    }

    fn type_total(&self, id: u64, amount: f64) {
        costs::set_manual(&self.e, self.car, id, Mode::Total, amount, "EUR", false).unwrap();
    }

    /// The four logged charges cost 0.30 per kWh added.
    fn price_the_others(&self) {
        for day in 0..4 {
            self.type_total(self.charge(day).id, 4.5);
        }
    }

    fn typed_record(&self) -> bool {
        self.db.kv().get("engine", &format!("car/{}/not-logged-costs", self.car)).unwrap().is_some()
    }

    fn cost_on(&self, id: u64) -> Option<f64> {
        query::charges::charge(&self.e, self.car, id).unwrap().charge.cost.map(|k| k.amount)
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

fn json<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap()
}

/// The battery rose by `points`, and the range with it.
fn up(d: &mut Drive, points: f64) {
    d.start_soc = Some(60.0 + points);
    d.start_range_km = Some(240.0 + points * 4.0);
}

/// `d` begins `km` further on.
fn further(d: &mut Drive, km: f64) {
    for x in [&mut d.start_odometer_km, &mut d.end_odometer_km] {
        *x = x.map(|x| x + km);
    }
    for p in [&mut d.start, &mut d.end].into_iter().flatten() {
        p.odometer_km = p.odometer_km.map(|x| x + km);
    }
}

// ---------------------------------------------------------------- what holds one back

/// A log of the window that waits for its sidecar may be the charge that is missing; one of another day is not.
#[test]
fn a_log_that_waits_holds_the_estimate_of_its_time_back() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let k = kit_of(TM, &[KEY]);
    k.estimate();
    let send = |stamp: &str| {
        let (name, bytes) = (format!("{KEY}_{stamp}_1.log.xz"), b"made-up".to_vec());
        let sha = hex::encode(Sha256::digest(&bytes));
        let len = bytes.len() as u64;
        rt.block_on(async {
            assert!(k.store.receive(&name, bytes.into(), 0, len, &sha).await.unwrap().complete);
            let judged = k.e.judge().arrived(&name).await.unwrap().unwrap();
            assert_eq!(judged.status, ingest::judge::Status::Waiting);
        });
    };
    send("20260103T120000Z");
    k.estimate();
    send("20260105T200000Z");
    assert!(k.estimates().is_empty());
}

/// While the history is built again over the window, or over the drives beside it, the charge may only be away.
#[test]
fn a_rebuild_hides_the_estimates_of_its_period_alone() {
    let k = kit();
    let key = format!("car/{}/rebuild", k.car);
    let rebuild = |from: u64, to: u64| {
        let m = serde_json::json!({ "from_ms": from, "to_ms": to, "started_ms": 1, "cleared": true });
        k.db.kv().put("engine", &key, m.to_string().as_bytes()).unwrap();
    };
    rebuild(T0, T0 + 3 * DAY);
    k.estimate();
    rebuild(WINDOW.0 + H, WINDOW.0 + 2 * H);
    assert!(k.estimates().is_empty());
    rebuild(T0, WINDOW.0 - MIN);
    assert!(k.estimates().is_empty(), "the drive before it is being made again");
    k.db.kv().delete("engine", &key).unwrap();
    k.estimate();
}

/// A charge in a held lot that is this car's, or may be by its odometer, is no missing one, until the lot goes to
/// another car.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_lot_of_the_car_holds_it_back_until_it_goes() {
    let k = kit();
    let other = add_car(&k.db, "Made-up 2", &[]);
    let of = |car: CarId| HoldAs { from_car: Some(car), why: "odometer".into(), ..HoldAs::default() };
    let unknown = |a: f64, b: f64| HoldAs {
        first_odo_km: Some(a),
        last_odo_km: Some(b),
        why: "no_vin".into(),
        ..HoldAs::default()
    };
    k.hold(&of(other));
    k.hold(&unknown(50_000.0, 60_000.0));
    k.hold(&HoldAs { why: "no_vin".into(), ..HoldAs::default() });
    k.estimate();
    let lot = k.hold(&of(k.car));
    assert!(k.estimates().is_empty());
    rehome::assign(&k.e, &lot, other).unwrap();
    k.estimate();
    k.hold(&unknown(20_000.0, 21_000.0));
    assert!(k.estimates().is_empty());
}

/// A stored charge the lists do not show covers a window it is longer than; a copy that runs a minute into the window
/// does not.
#[test]
fn a_charge_that_is_not_shown_covers_the_window_too() {
    let k = kit();
    // a window of two hours
    let day = T0 + 4 * DAY;
    assert!(k.with(|_, b| (b.start_ms, b.end_ms) = (day + 11 * H, day + 12 * H)));
    let hidden = |start_ms: u64, end_ms: u64| Charge {
        id: imported_id_of(TM, k.car, 90),
        start_ms,
        end_ms,
        position: Some(Position { t_ms: start_ms, lat: -30.0, lon: -140.0, ..Position::default() }),
        ..k.charge(4)
    };
    k.live_there(day + 7 * H - 10 * MIN, day + 7 * H + 10 * MIN);
    k.live_there(day + 8 * H + 20 * MIN, day + 8 * H + 40 * MIN);
    k.estimate();
    k.put(&hidden(day + 7 * H, day + 9 * H + MIN));
    assert_eq!(k.list(k.car, false).len(), 4, "not shown");
    k.estimate();
    k.put(&hidden(day + 8 * H + 30 * MIN, day + 16 * H + 30 * MIN));
    assert_eq!(k.list(k.car, false).len(), 4, "not shown");
    assert!(k.estimates().is_empty());
}

/// A few seconds in which nothing went in, on the fifth evening, with no level read.
fn took_nothing(k: &Kit) -> Charge {
    let ch = k.charge(4);
    Charge {
        id: imported_id_of(TM, k.car, 91),
        end_ms: ch.start_ms + 20_000,
        energy_added_kwh: Some(0.0),
        energy_used_kwh: None,
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        power_max_kw: None,
        ..ch
    }
}

/// A row that took nothing is not the missing charge: not one the lists do not show, nor one in a held lot, nor one
/// they show, which has no level to compare either. A real one still is.
#[test]
fn a_row_that_took_nothing_does_not_hide_the_estimate() {
    let whole = |k: &Kit| {
        let v = k.estimate();
        assert_eq!((v.start_ms, v.end_ms), (WINDOW.0, Some(WINDOW.1)));
        assert!(near(v.energy_added_kwh, 15.0), "{v:?}");
    };
    let k = kit();
    let empty = took_nothing(&k);
    k.put(&empty);
    assert_eq!(k.list(k.car, false).len(), 5, "shown");
    whole(&k);
    k.live_there(empty.start_ms - 10 * MIN, empty.start_ms + 10 * MIN);
    assert_eq!(k.list(k.car, false).len(), 4, "not shown");
    whole(&k);
    k.put(&k.charge(4));
    assert_eq!(k.list(k.car, false).len(), 4, "not shown");
    assert!(k.estimates().is_empty(), "the real one");

    let k = kit();
    let of_car = HoldAs { from_car: Some(k.car), why: "odometer".into(), ..HoldAs::default() };
    k.hold_charge(&of_car, took_nothing(&k));
    whole(&k);
    k.hold(&of_car);
    assert!(k.estimates().is_empty(), "the real one");
}

/// A row with no energy and no level that was paid for is the charge that was there: an estimate beside it would count
/// its cost twice. With the cost taken off it is an empty row again.
#[test]
fn an_empty_row_with_a_cost_is_the_charge() {
    let k = kit();
    k.price_the_others();
    let empty = took_nothing(&k);
    k.put(&empty);
    k.estimate();
    k.type_total(empty.id, 5.0);
    assert!(k.estimates().is_empty());
    assert_eq!(k.cost_on(empty.id), Some(5.0));
    assert!(costs::clear_manual(&k.e, k.car, empty.id).unwrap());
    assert_eq!(cost_of(&k.estimate()), Some((4.5, "estimated")));
}

/// So is an import's row with no energy whose curve tells one from its volts and amps.
#[test]
fn an_empty_row_whose_curve_has_energy_is_the_charge() {
    let k = kit();
    let ch = Charge { end_ms: k.charge(4).end_ms, ..took_nothing(&k) };
    k.put(&ch);
    k.estimate();
    let read = |t_ms| ChargePoint {
        t_ms,
        power_kw: Some(0.0),
        voltage_v: Some(230.0),
        current_a: Some(16.0),
        ..ChargePoint::default()
    };
    let curve: Vec<ChargePoint> = (ch.start_ms..=ch.end_ms).step_by(60_000).map(read).collect();
    k.db.write_points(k.car, TM, ch.start_ms, ch.end_ms + 1, &curve).unwrap();
    assert!(k.estimates().is_empty());
}

/// Rows taken off the car because their odometer was another car's say nothing of this one; its own do.
#[test]
fn a_held_lot_with_another_cars_odometer_does_not_hide_the_estimate() {
    let k = kit();
    let read = |a: f64, b: f64| HoldAs {
        from_car: Some(k.car),
        first_odo_km: Some(a),
        last_odo_km: Some(b),
        why: "odometer".into(),
        ..HoldAs::default()
    };
    k.hold(&read(50_000.0, 60_000.0));
    k.estimate();
    k.hold(&read(20_000.0, 21_000.0));
    assert!(k.estimates().is_empty());
}

// ---------------------------------------------------------------- the charges beside it

/// What the charge before the window took over its own rise is off the estimate; with under half left there is none.
#[test]
fn the_energy_a_charge_beside_it_holds_is_off_the_estimate() {
    let k = kit();
    // (its own rise takes 7.5 kWh)
    for (kwh, left) in [(8.4, 7.5), (10.0, 6.0)] {
        k.put(&k.first_half(kwh));
        let v = k.estimate();
        assert_eq!((v.start_soc_pct, v.end_soc_pct), (Some(70.0), Some(80.0)));
        assert!(near(v.energy_added_kwh, left), "{kwh} kWh: {v:?}");
        assert!(near(v.energy_grid_kwh, left * 1.1), "{kwh} kWh: {v:?}");
    }
    k.put(&k.first_half(14.0));
    assert!(k.estimates().is_empty());
}

fn session(car: CarId, start_ms: u64, end_ms: u64) -> Session {
    Session {
        key: "tesla-1".into(),
        source: "tesla".into(),
        account: "ta1".into(),
        vehicle: None,
        car: Some(car),
        invoice_id: None,
        invoice_name: None,
        site: Some("Made-up Supercharger".into()),
        lat: None,
        lon: None,
        country_code: None,
        start_ms,
        end_ms,
        total: Some(2.25),
        currency: Some("EUR".into()),
        kwh_billed: Some(8.0),
        minutes_billed: None,
        fees: Vec::new(),
        first_seen_ms: 0,
        updated_ms: 0,
        pdf: false,
        pdf_bytes: 0,
        pdf_read: 0,
        taxed: None,
    }
}

/// Where the invoice of the charge before the window goes on into it, that one paid for what the window took: the
/// estimate says its energy alone.
#[test]
fn an_invoice_that_reaches_into_the_window_has_its_cost() {
    let k = kit();
    k.price_the_others();
    let dc = Charge { kind: Some(ChargeKind::Dc), power_max_kw: Some(50.0), ..k.first_half(7.5) };
    k.put(&dc);
    // (the cable stays in for a few minutes)
    k.e.invoice_upsert(&[session(k.car, dc.start_ms, dc.end_ms + 5 * MIN)]).unwrap();
    assert_eq!(k.cost_on(dc.id), Some(2.25), "the session is that charge's");
    let v = k.estimate();
    assert!(near(v.cost.as_ref().map(|c| c.amount), 2.25) && v.energy_grid_kwh.is_some(), "{v:?}");
    k.e.invoice_upsert(&[session(k.car, dc.start_ms, dc.end_ms + 30 * MIN)]).unwrap();
    let v = k.estimate();
    assert_eq!((cost_of(&v), v.energy_grid_kwh, v.energy_grid_source), (None, None, None), "{v:?}");
    assert!(near(v.energy_added_kwh, 7.5), "{v:?}");
}

/// So it is where the kWh typed as billed for the charge before are far more than it took.
#[test]
fn typed_kwh_far_over_the_charge_before_have_its_cost() {
    let k = kit();
    k.price_the_others();
    let before = k.first_half(7.5);
    k.put(&before);
    let bill = |kwh: f64| {
        costs::set_manual_billed(&k.e, k.car, before.id, Mode::Total, 2.25, "EUR", false, Some(kwh)).unwrap();
        k.estimate()
    };
    let v = bill(8.5);
    assert!(near(v.cost.as_ref().map(|c| c.amount), 2.25) && v.energy_grid_kwh.is_some(), "{v:?}");
    let v = bill(17.0);
    assert_eq!((cost_of(&v), v.energy_grid_kwh), (None, None), "{v:?}");
    assert!(near(v.energy_added_kwh, 7.5), "{v:?}");
}

// ---------------------------------------------------------------- where it stood, and how cold it was

/// A fix from before the garage (its own odometer says so) is no sign that the car moved; one read there is, and 2 km
/// away it contradicts the odometer.
#[test]
fn a_stale_fix_does_not_say_the_car_moved() {
    let k = kit();
    // about 2 km away, by a fix whose odometer was `back` km less than the drive's
    let off = |back: f64| {
        k.with(|_, b| {
            let p = b.start.as_mut().unwrap();
            p.lat -= 0.02;
            p.odometer_km = p.odometer_km.map(|km| km - back);
        })
    };
    assert!(off(2.0));
    assert!(!off(0.0));
}

/// Moved across the road with no drive logged, both fixes read where they say: a large rise is a charge, in the totals,
/// but where it was is not known. So it has no place, no kind and no cost of the others', and one can be typed on it.
#[test]
fn a_car_moved_a_little_has_an_estimate_with_no_place() {
    let k = kit();
    k.price_the_others();
    let moved = |points: f64| {
        k.with(|_, b| {
            further(b, 0.6);
            up(b, points);
            b.start.as_mut().unwrap().lat -= 0.002;
        })
    };
    assert!(!moved(11.0));
    assert!(moved(20.0));
    let v = k.estimate();
    assert_eq!((v.start_ms, v.end_ms), (WINDOW.0, Some(WINDOW.1)));
    assert!(near(v.energy_added_kwh, 15.0), "{v:?}");
    assert!(v.place.is_none() && v.position.is_none() && v.address.short.is_none(), "{v:?}");
    assert_eq!((v.kind, v.energy_grid_kwh, cost_of(&v)), (None, None, None), "{v:?}");

    let all = query::charges::car_charges(&k.e, k.car, &ChargesQuery::default(), &Paging::first(50)).unwrap().totals;
    assert_eq!((all.count, all.charges_not_logged), (5, 1));
    assert!(near(Some(all.energy_added_kwh), 75.0));
    let totals = query::reports::totals(&k.e, k.car, None).unwrap().body;
    assert!(near(Some(totals.energy_added_kwh), 75.0), "{totals:?}");
    let q = ChargesQuery::default();
    let spots = query::charges::charging_places(&k.e, &[k.car], &q, None, &Paging::first(5)).unwrap().items;
    assert_eq!(spots.iter().map(|s| (s.sessions, s.charges_not_logged)).collect::<Vec<_>>(), [(4, 0)]);

    k.type_total(id_of(&v), 6.0);
    assert_eq!(cost_of(&k.estimate()), Some((6.0, "manual")));
}

/// A charge that says no odometer lies between two readings: where they are 40 km apart, the car may have driven on
/// either side of it.
#[test]
fn a_charge_with_no_odometer_hides_no_drive() {
    let k = kit();
    k.put(&k.second_half());
    let v = k.estimate();
    assert_eq!((v.start_soc_pct, v.end_soc_pct), (Some(60.0), Some(70.0)));
    assert!(!k.with(|_, b| further(b, 40.0)));
    k.put(&k.first_half(7.5));
    assert!(k.estimates().is_empty());
    assert!(k.with(|_, _| {}));
}

/// Two logged rows with SMO in both may still have their % from two inputs: only a rise of 12 points counts. Of other
/// inputs than each other's, none does.
#[test]
fn rows_of_other_inputs_need_a_larger_rise() {
    let k = kit_of(Source::Live, &[]);
    let (smo, api) = (Inputs::from(Input::Smo), Inputs::from(Input::TeslaApi));
    let rise = |a: Inputs, b: Inputs, points: f64| {
        k.with(|before, after| {
            (before.inputs, after.inputs) = (a, b);
            up(after, points);
        })
    };
    for same in [smo, api, smo.union(api)] {
        assert!(rise(same, same, 7.0), "{same:?}");
    }
    assert!(!rise(smo.union(api), smo, 11.0));
    assert!(rise(smo.union(api), smo, 13.0));
    assert!(!rise(api, smo, 20.0));
    assert!(!rise(smo, api, 20.0));
}

fn small_rise_no_temperature(a: &mut Drive, b: &mut Drive) {
    up(b, 7.0);
    (a.outside_temp_avg_c, b.outside_temp_avg_c) = (None, None);
}

/// Rows that say no temperature: the samples within an hour of the window's ends do.
#[test]
fn the_temperature_is_read_from_the_samples_beside_the_window() {
    let k = kit();
    assert!(!k.with(small_rise_no_temperature));
    k.read_outside(WINDOW.0 - 90 * MIN, 12.0);
    k.read_outside(WINDOW.1 + 90 * MIN, 12.0);
    assert!(k.estimates().is_empty(), "too far off");
    k.read_outside(WINDOW.0 - 10 * MIN, 12.0);
    k.read_outside(WINDOW.1 + 10 * MIN, 9.0);
    k.estimate();
    k.read_outside(WINDOW.1 + 10 * MIN, -3.0);
    assert!(k.estimates().is_empty(), "cold at one end");
}

/// The pass over a car's rows is made again once a row is written, not at each sample that streams in: samples that
/// would make an estimate of a small rise do so with the next row.
#[test]
fn samples_that_stream_in_do_not_go_through_the_rows_again() {
    let k = kit_of(Source::Live, &[]);
    assert!(!k.with(small_rise_no_temperature));
    let at = |k: &Kit| {
        let v = k.db.version(k.car);
        (v.rows, v.imported, v.shared)
    };
    let before = at(&k);
    k.read_outside(WINDOW.0 - 10 * MIN, 12.0);
    k.read_outside(WINDOW.1 + 10 * MIN, 12.0);
    assert_eq!(at(&k), before);
    assert!(k.estimates().is_empty(), "answered from the pass kept");
    assert!(k.with(small_rise_no_temperature));
    assert_ne!(at(&k), before);
}

// ---------------------------------------------------------------- a cost typed on one

/// A log that brings only a part of the window's charge does not get the cost typed for the whole, nor does one that
/// joins it to the charge after it: the record stays as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cost_typed_for_the_window_is_not_given_to_a_part_or_to_more() {
    let k = kit();
    k.e.start().unwrap();
    k.e.idle().await;
    k.type_total(id_of(&k.estimate()), 6.0);
    let part = k.second_half();
    k.put(&part);
    k.price().await;
    assert_eq!((k.cost_on(part.id), cost_of(&k.estimate())), (None, None));
    assert!(k.typed_record());

    let k = kit();
    k.e.start().unwrap();
    k.put(&k.second_half());
    k.e.idle().await;
    k.type_total(id_of(&k.estimate()), 3.0);
    // (a late log: the charge began ten hours before)
    let joined = Charge { start_ms: k.charge(4).start_ms - 10 * H, ..k.charge(4) };
    k.put(&joined);
    k.price().await;
    assert!(k.estimates().is_empty());
    assert_eq!(k.cost_on(joined.id), None);
    assert!(k.typed_record());
}

/// TeslaFi's polls of two drives ten and a half hours apart, wall times: the battery is at 59 % after the first and at
/// 85 % before the second, the car where it was.
fn two_drives() -> String {
    let mut s = String::from(
        "data_id,Date,state,shift_state,charging_state,latitude,longitude,speed,power,odometer,battery_level,\
         battery_range,charger_power,fast_charger_present,vin\n",
    );
    let mut id = 0;
    let mut poll = |t: String, driving: bool, step: u32, soc: u32| {
        id += 1;
        let (gear, speed, power) = if driving { ("D", "30", 15) } else { ("P", "None", 0) };
        let (k, range) = (f64::from(step), f64::from(soc) * 2.5);
        let (lat, lon, odo) = (40.1 + k * 0.004, -89.2 + k * 0.004, 20_000.0 + k * 0.5);
        s.push_str(&format!(
            "{id},{t}:00,online,{gear},Disconnected,{lat:.6},{lon:.6},{speed},{power},{odo:.2},{soc},{range:.1},0,\
             False,5YJ3E1EA1PF000077\n"
        ));
    };
    poll("2025-09-10 18:50".into(), false, 1, 69);
    for i in 1..=11 {
        poll(format!("2025-09-10 19:{:02}", 2 * i), true, i, 70 - i);
    }
    poll("2025-09-10 19:24".into(), false, 11, 59);
    poll("2025-09-11 06:00".into(), false, 11, 85);
    for i in 0..=10 {
        poll(format!("2025-09-11 06:{:02}", 2 + 2 * i), true, 11 + i, 85 - i);
    }
    poll("2025-09-11 06:24".into(), false, 21, 75);
    s
}

/// An import an older server read as UTC is dated again: the cost typed on an estimate between its rows goes along.
#[test]
fn a_typed_cost_is_dated_again_with_its_rows() {
    let mut k = bare(Source::Teslafi, &[]);
    let mut m = Matches::default();
    m.to.insert(1, None);
    let utc = TeslafiSettings { time_zone: Some("UTC".into()), ..Default::default() };
    k.car = teslafi_run(&k.e, two_drives().as_bytes(), &m, &utc).unwrap().made[0];
    k.e.teslafi_as_older_server_for_tests(k.car).unwrap();
    let before = k.estimate();
    k.type_total(id_of(&before), 6.0);

    assert_eq!(k.e.teslafi_utc_repair().unwrap().repaired.len(), 1);
    let after = k.estimate();
    // (Central daylight time)
    assert_eq!((after.start_ms, after.end_ms), (before.start_ms + 5 * H, before.end_ms.map(|t| t + 5 * H)));
    assert_eq!(cost_of(&after), Some((6.0, "manual")));
    let kept = k.db.kv().get("engine", &format!("car/{}/not-logged-costs", k.car)).unwrap().unwrap();
    let kept: Value = serde_json::from_slice(&kept).unwrap();
    assert_eq!(kept.as_array().map(Vec::len), Some(1), "{kept}");
    assert_eq!(kept[0]["from_ms"], after.start_ms);
}

// ---------------------------------------------------------------- what never sees one

/// Curves, capacity, efficiency and the events told are of measured charges alone: the same for a car with an estimate
/// and for one with the very same rows and none (a held lot has the charge).
#[test]
fn what_needs_a_measured_charge_is_the_same_without_it() {
    let (with, without) = (kit(), kit());
    without.hold(&HoldAs { from_car: Some(without.car), why: "odometer".into(), ..HoldAs::default() });
    let id = with.estimate().id;
    assert!(without.estimates().is_empty());
    let all = Period::new(Some(T0), Some(T0 + 7 * DAY));
    let told = |k: &Kit| {
        k.db.set_now(model::Now { car: k.car, at_ms: T0 + 20 * DAY, ..model::Now::default() }).unwrap();
        query::published::drive_charge_events(&k.e, k.car, T0, T0 + 7 * DAY, 200).unwrap()
    };
    let events = told(&with);
    let keys = |word: &str| events.iter().filter(|p| p.key.starts_with(word)).count();
    assert_eq!((keys("charge_started:"), keys("charge_ended:"), keys("drive_ended:")), (4, 4, 6));
    assert_eq!(events, told(&without));

    let figures = |k: &Kit| {
        let (e, car) = (&k.e, k.car);
        let curves = query::charges::curves(e, car, &all, &[], None, None).unwrap();
        assert_eq!(curves.body.items.len(), 4);
        let capacity = query::battery::capacity(e, car, &all, None, None, &Paging::first(50)).unwrap();
        assert!(!capacity.body.items.is_empty());
        // (what the car used while parked is not known over the stay an estimate lies in)
        let mut efficiency = json(&query::battery::efficiency(e, car, &all, None, None, T0 + 20 * DAY).unwrap());
        for stay in ["parked_kwh", "gross_wh_per_km"] {
            assert!(efficiency.as_object_mut().unwrap().remove(stay).is_some());
        }
        // (its lifetime energy is that of the totals, estimates in it)
        let mut battery = json(&query::battery::battery(e, car).unwrap());
        assert!(battery.as_object_mut().unwrap().remove("lifetime").is_some());
        [json(&curves), json(&capacity), efficiency, battery, json(&k.list(car, false))]
    };
    let names = ["curves", "capacity", "efficiency", "battery", "the logged charges"];
    for ((name, a), b) in names.iter().zip(figures(&with)).zip(figures(&without)) {
        assert_eq!(a, b, "{name}");
    }
    let curve = query::charges::curve(&with.e, with.car, id.parse().unwrap(), &[], None).unwrap().body;
    assert!(curve.t_ms.is_empty() && curve.values.values().all(query::charges::Column::is_empty), "{curve:?}");
}
