#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Charges whose recorded energies are not their own, put right when read (`query::charge_mend`): the power at the
//! wall counted as the pack's, the counter of the charge before, TeslaFi's 0 kW, a grid energy far over the charge's
//! power, and nothing to go by at all. Rows seeded straight into the database; made-up values, the open sea.

use engine::costs::{self, Mode};
use engine::importer::{DbSink, imported_id_of};
use engine::query::charges::{ChargeView, charge};
use engine::query::places::{Asker, Draft, Price};
use engine::{Engine, Options, query};
use import::{Batch, Sink};
use model::{CarId, Charge, ChargeKind, ChargePoint, Input, Position, Source};
use std::sync::Arc;

const T0: u64 = 1_767_225_600_000;
const MIN: u64 = 60_000;
const DAY: u64 = 24 * 60 * MIN;
/// kWh a km of rated range takes in this made-up car.
const PER_KM: f64 = 0.15;

struct Kit {
    db: db::Db,
    vault: Arc<vault::Vault>,
    car: CarId,
    dir: tempfile::TempDir,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let vault = Arc::new(v);
    let db = db::Db::open(&data, vault.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(model::Car {
            id: 0,
            name: "Made-up".into(),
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
        .id;
    Kit { db, vault, car, dir }
}

impl Kit {
    fn open(&self) -> Engine {
        let store = ingest::Store::new(self.dir.path().join("data").join("can"), self.vault.clone());
        Engine::new(self.db.clone(), store, Options { workers: 1, ..Options::default() })
    }

    /// The charge of day `n`, of `minutes`, that gained `km` of range, with the energies its row holds.
    fn charge(&self, source: Source, n: u64, minutes: u64, km: f64, added: Option<f64>, grid: Option<f64>) -> Charge {
        let start_ms = T0 + n * DAY;
        let live = source == Source::Live;
        Charge {
            id: if live {
                timeline::charge_id(self.car, start_ms)
            } else {
                imported_id_of(source, self.car, i64::try_from(n).unwrap())
            },
            car: self.car,
            start_ms,
            end_ms: start_ms + minutes * MIN,
            position: Some(Position { t_ms: start_ms, lat: -30.0, lon: -140.0, ..Position::default() }),
            place: None,
            address: None,
            kind: Some(ChargeKind::Ac),
            charger_phases_max: Some(1),
            charger_voltage_max_v: Some(240.0),
            energy_added_kwh: added,
            energy_used_kwh: grid,
            energy_spans: None,
            start_soc: Some(40.0),
            end_soc: Some(40.0 + km / 5.0),
            start_range_km: Some(200.0),
            end_range_km: Some(200.0 + km),
            power_max_kw: Some(10.0),
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source,
            inputs: if live { [Input::Smo].into_iter().collect() } else { Default::default() },
            rules_version: timeline::RULES_VERSION,
        }
    }

    /// Five charges the car measured: 15 of 16 kWh into the pack (93.8 %), 100 km each.
    fn measured(&self) {
        let rows: Vec<_> =
            (0..5).map(|n| self.charge(Source::Live, n, 100, 100.0, Some(100.0 * PER_KM), Some(16.0))).collect();
        self.db.upsert(self.car, &rows).unwrap();
    }

    fn put(&self, ch: &Charge) {
        self.db.upsert(self.car, std::slice::from_ref(ch)).unwrap();
    }

    /// A reading a minute over a TeslaFi charge: 0 kW throughout, 240 V and `amps`.
    fn curve(&self, ch: &Charge, amps: f64) {
        self.curve_at(ch, 240.0, amps);
    }

    fn curve_at(&self, ch: &Charge, volts: f64, amps: f64) {
        self.curve_of(ch, 0.0, volts, amps);
    }

    fn curve_of(&self, ch: &Charge, kw: f64, volts: f64, amps: f64) {
        let p: Vec<ChargePoint> = (ch.start_ms..=ch.end_ms)
            .step_by(60_000)
            .map(|t_ms| ChargePoint {
                t_ms,
                power_kw: Some(kw),
                voltage_v: Some(volts),
                current_a: Some(amps),
                ..ChargePoint::default()
            })
            .collect();
        self.db.write_points(self.car, ch.source, ch.start_ms, ch.end_ms + 1, &p).unwrap();
    }
}

fn seen(e: &Engine, ch: &Charge) -> ChargeView {
    charge(e, ch.car, ch.id).unwrap().charge
}

fn eff(v: &ChargeView) -> (Option<f64>, Option<&'static str>) {
    (v.efficiency_pct, v.efficiency_basis)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_walls_power_counted_as_the_packs_gives_way_to_the_range_gained() {
    let k = kit();
    k.measured();
    let mut api = k.charge(Source::Live, 10, 60, 60.0, Some(10.1), Some(10.0));
    api.inputs = [Input::TeslaApi].into_iter().collect();
    k.put(&api);
    let own = k.charge(Source::Live, 11, 15, 8.0, Some(1.0), Some(2.6));
    k.put(&own);
    let e = k.open();
    let v = seen(&e, &api);
    assert_eq!((v.energy_added_kwh, v.energy_grid_kwh), (Some(9.0), Some(10.0)));
    assert_eq!(eff(&v), (Some(90.0), Some("estimated")));
    assert!(v.energy_note.is_some());
    // what the car itself measured stays, however little of it went into the pack
    let v = seen(&e, &own);
    assert_eq!((v.energy_added_kwh, eff(&v)), (Some(1.0), (Some(38.5), Some("car"))));
    assert_eq!(v.energy_note, None);
    // the statistics count the charge as its page shows it
    let t = query::reports::totals(&e, k.car, None).unwrap().body;
    assert!((t.energy_added_kwh - (75.0 + 9.0 + 1.0)).abs() < 1e-6, "{t:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_top_up_holding_the_charge_befores_counter_has_its_own_energy_and_cost() {
    let k = kit();
    k.measured();
    // 6 km at the limit; the counter still says 40 kWh, the power 0 kW, 240 V and 40 A for 6 min are 0.96 kWh
    let mut stale = k.charge(Source::Teslafi, 10, 6, 6.0, Some(40.0), None);
    let none = k.charge(Source::Teslafi, 11, 6, 6.0, None, None);
    let whole = k.charge(Source::Teslafi, 12, 60, 60.0, Some(9.1), None);
    for ch in [&stale, &none, &whole] {
        k.put(ch);
        k.curve(ch, 40.0);
    }
    let e = k.open();
    e.start().unwrap();
    one_euro_a_kwh(&e, k.car);
    e.idle().await;
    for ch in [&stale, &none] {
        let v = seen(&e, ch);
        assert_eq!((v.energy_added_kwh, v.energy_grid_kwh), (Some(0.9), Some(0.96)), "{v:#?}");
        assert_eq!((v.energy_grid_source, eff(&v)), (Some("estimated"), (Some(93.8), Some("estimated"))));
        assert_eq!(v.cost.as_ref().map(|c| c.amount), Some(0.96), "priced over its own energy from the wall");
        assert_eq!(v.price_per_kwh.map(|p| (p.value, p.basis)), Some((1.0, "grid")));
        assert_eq!(cost_over(&e, ch), (Some(0.96), Some(0.96)));
    }
    // a whole charge keeps its own counter
    let v = seen(&e, &whole);
    assert_eq!((v.energy_added_kwh, v.energy_grid_kwh), (Some(9.1), Some(9.6)));
    assert_eq!(eff(&v), (Some(94.8), Some("estimated")));
    assert_eq!(cost_over(&e, &whole), (Some(9.6), Some(9.6)));
    // an energy added that is worked out a little over the wall's (0.99) takes no cost back to it
    stale.end_range_km = Some(206.6);
    k.put(&stale);
    e.place_costs_soon();
    e.idle().await;
    assert_eq!(seen(&e, &stale).energy_added_kwh, Some(0.99));
    assert_eq!(cost_over(&e, &stale), (Some(0.96), Some(0.96)));
}

/// Writes the cost kept of `ch` (in January 2026) over with `change`.
fn change_kept(k: &Kit, ch: &Charge, change: impl FnOnce(&mut serde_json::Value)) {
    let key = format!("car/{}/costs/2026-01", k.car);
    let raw = k.db.kv().get("engine", &key).unwrap().unwrap();
    let mut all: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    change(&mut all[ch.id.to_string()]);
    k.db.kv().put("engine", &key, &serde_json::to_vec(&all).unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cost_kept_over_the_energy_added_is_put_over_the_walls_once_at_its_own_prices() {
    let k = kit();
    k.measured();
    // 9.1 kWh added; 240 V and 40 A for an hour are 9.6 from the wall
    let day = |n| k.charge(Source::Teslafi, n, 60, 60.0, Some(9.1), None);
    let (flat, hours, typed, low) = (day(10), day(11), day(12), day(13));
    for (ch, amps) in [(&flat, 40.0), (&hours, 40.0), (&typed, 40.0), (&low, 10.0)] {
        k.put(ch);
        k.curve(ch, amps);
    }
    let e = k.open();
    e.start().unwrap();
    one_euro_a_kwh(&e, k.car);
    e.idle().await;
    // amps that read too low for what went into the pack are no wall energy to price
    let v = seen(&e, &low);
    assert_eq!((v.energy_grid_kwh, v.energy_grid_source), (None, None));
    assert_eq!(v.price_per_kwh.map(|p| p.basis), Some("pack"));
    assert_eq!(cost_over(&e, &low), (Some(9.1), Some(9.1)));
    costs::set_manual(&e, k.car, typed.id, Mode::Total, 5.0, "EUR", false).unwrap();

    // as a server before kept them: over the energy added, at 0.50, and half of it at a night rate, with a fee
    change_kept(&k, &flat, |c| {
        c["amount"] = serde_json::json!(4.55);
        c["energy_basis"] = serde_json::json!("pack");
        c["of"]["kwh"] = serde_json::json!(9.1);
        c["parts"] = serde_json::json!([{ "rate": null, "per_kwh": 0.5, "kwh": 9.1, "cost": 4.55 }]);
    });
    change_kept(&k, &hours, |c| {
        c["amount"] = serde_json::json!(4.64);
        c["energy_basis"] = serde_json::json!("pack");
        c["of"]["kwh"] = serde_json::json!(9.1);
        c["session_fee"] = serde_json::json!(1.0);
        c["parts"] = serde_json::json!([
            { "rate": "Night", "per_kwh": 0.3, "kwh": 4.55, "cost": 1.365 },
            { "rate": null, "per_kwh": 0.5, "kwh": 4.55, "cost": 2.275 },
        ]);
    });
    let mut kept = Vec::new();
    for _ in 0..2 {
        e.place_costs_soon();
        e.idle().await;
        assert_eq!(cost_over(&e, &flat), (Some(4.8), Some(9.6)));
        assert_eq!(seen(&e, &flat).price_per_kwh.map(|p| (p.value, p.basis)), Some((0.5, "grid")));
        // 4.8 kWh at 0.30, 4.8 at 0.50, the fee
        assert_eq!(cost_over(&e, &hours), (Some(4.84), Some(4.8)));
        assert_eq!(cost_over(&e, &typed).0, Some(5.0), "a typed cost stays");
        assert_eq!(cost_over(&e, &low), (Some(9.1), Some(9.1)));
        kept.push(k.db.kv().get("engine", &format!("car/{}/costs/2026-01", k.car)).unwrap());
    }
    assert!(kept[0] == kept[1], "done once: a run again writes nothing");
}

/// A TeslaFi stretch read again has its rows back before their curves: a run in between leaves the cost over the wall
/// energy alone, at the price it was kept at.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_back_without_its_curve_yet_keeps_its_cost_over_the_walls() {
    let k = kit();
    let ch = k.charge(Source::Teslafi, 10, 60, 60.0, Some(9.1), None);
    k.put(&ch);
    k.curve(&ch, 40.0);
    let e = k.open();
    e.start().unwrap();
    one_euro_a_kwh(&e, k.car);
    e.idle().await;
    assert_eq!(cost_over(&e, &ch), (Some(9.6), Some(9.6)));
    // (kept at 0.50, before the place's price was changed to 1.00)
    change_kept(&k, &ch, |c| {
        c["amount"] = serde_json::json!(4.8);
        c["parts"] = serde_json::json!([{ "rate": null, "per_kwh": 0.5, "kwh": 9.6, "cost": 4.8 }]);
    });
    let mut sink = DbSink::teslafi(&e);
    sink.batch(k.car, Batch::Cleared(vec![(ch.start_ms, ch.end_ms)])).unwrap();
    let row = import::ChargeRow { tm_id: 10, charge: ch.clone(), tm: Default::default() };
    sink.batch(k.car, Batch::Charges(vec![row])).unwrap();
    e.place_costs_soon();
    e.idle().await;
    assert_eq!(seen(&e, &ch).energy_grid_kwh, None, "no curve yet");
    assert_eq!(cost_over(&e, &ch), (Some(4.8), Some(9.6)));
    k.curve(&ch, 40.0);
    let report = import::CarReport { car: Some(k.car), ..Default::default() };
    sink.car_done(report, Some(Default::default())).unwrap();
    sink.finish();
    e.idle().await;
    assert_eq!(seen(&e, &ch).energy_grid_kwh, Some(9.6));
    assert_eq!(cost_over(&e, &ch), (Some(4.8), Some(9.6)));
}

/// The same where the row has a grid energy of its own that its volts and amps had put right: while they are away the
/// row's own is back, and is no word against the cost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cost_stays_as_kept_while_the_curve_that_put_its_grid_energy_right_is_away() {
    let k = kit();
    k.measured();
    // five hours at 240 V and 12 A are 14.4 kWh, the row says 40
    let mut ch = k.charge(Source::Teslafi, 10, 300, 80.0, Some(12.0), Some(40.0));
    ch.power_max_kw = Some(3.0);
    k.put(&ch);
    k.curve(&ch, 12.0);
    let e = k.open();
    e.start().unwrap();
    one_euro_a_kwh(&e, k.car);
    e.idle().await;
    assert_eq!(cost_over(&e, &ch), (Some(14.4), Some(14.4)));
    // (kept at 0.50, before the place's price was changed to 1.00)
    change_kept(&k, &ch, |c| {
        c["amount"] = serde_json::json!(7.2);
        c["parts"] = serde_json::json!([{ "rate": null, "per_kwh": 0.5, "kwh": 14.4, "cost": 7.2 }]);
    });
    let mut sink = DbSink::teslafi(&e);
    sink.batch(k.car, Batch::Cleared(vec![(ch.start_ms, ch.end_ms)])).unwrap();
    let row = import::ChargeRow { tm_id: 10, charge: ch.clone(), tm: Default::default() };
    sink.batch(k.car, Batch::Charges(vec![row])).unwrap();
    e.place_costs_soon();
    e.idle().await;
    assert_eq!(seen(&e, &ch).energy_grid_kwh, Some(40.0), "no curve yet");
    assert_eq!(cost_over(&e, &ch), (Some(7.2), Some(14.4)));
    k.curve(&ch, 12.0);
    let report = import::CarReport { car: Some(k.car), ..Default::default() };
    sink.car_done(report, Some(Default::default())).unwrap();
    sink.finish();
    e.idle().await;
    assert_eq!(seen(&e, &ch).energy_grid_kwh, Some(14.4));
    assert_eq!(cost_over(&e, &ch), (Some(7.2), Some(14.4)));
}

/// The grid energy each `charge_ended` event of days 9 to 19 tells, oldest first.
fn told_grid(e: &Engine, car: CarId) -> Vec<Option<f64>> {
    let told = query::published::drive_charge_events(e, car, T0 + 9 * DAY, T0 + 19 * DAY, 100).unwrap();
    told.into_iter()
        .filter_map(|p| match p.event {
            mqtt::Event::ChargeEnded { charge, .. } => Some(charge.energy_used_kwh),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_price_is_over_the_grid_energy_the_page_shows_where_the_curve_gives_two() {
    let k = kit();
    k.measured();
    // 24 min that nothing says the kind or phases of: 7 kW are 2.8 kWh, 230 V and 32 A 2.94, the row says 40
    let mut ch = k.charge(Source::Teslamate, 10, 24, 17.0, Some(2.5), Some(40.0));
    (ch.kind, ch.charger_phases_max, ch.charger_voltage_max_v) = (None, None, Some(230.0));
    ch.power_max_kw = Some(7.0);
    k.put(&ch);
    k.curve_of(&ch, 7.0, 230.0, 32.0);
    let e = k.open();
    e.start().unwrap();
    one_euro_a_kwh(&e, k.car);
    e.idle().await;
    let v = seen(&e, &ch);
    assert_eq!(grid(&v), (Some(2.8), Some("estimated"), false), "{v:#?}");
    assert_eq!(v.price_per_kwh.map(|p| (p.value, p.basis, p.kwh)), Some((1.0, "grid", Some(2.8))));
    assert_eq!(cost_over(&e, &ch), (Some(2.8), Some(2.8)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_ended_event_has_the_grid_energy_the_page_works_out() {
    let k = kit();
    k.measured();
    // no grid energy of its own, and one below what went in: 240 V and 40 A for an hour are 9.6 kWh
    let mut none = k.charge(Source::Teslafi, 10, 60, 58.0, Some(8.7), None);
    none.power_max_kw = Some(0.0);
    let under = k.charge(Source::Teslamate, 11, 60, 58.0, Some(8.7), Some(7.0));
    // a little below an energy added that is worked out (0.99), and far below one that went in
    let near = k.charge(Source::Teslafi, 12, 6, 6.6, None, None);
    let low = k.charge(Source::Teslafi, 13, 60, 60.0, Some(9.1), None);
    // one whose own fits stays
    let own = k.charge(Source::Teslafi, 14, 60, 60.0, Some(9.0), Some(9.5));
    let all = [&none, &under, &near, &low, &own];
    for (ch, amps) in all.into_iter().zip([40.0, 40.0, 40.0, 10.0, 40.0]) {
        k.put(ch);
        k.curve(ch, amps);
    }
    k.db.set_now(model::Now { car: k.car, at_ms: T0 + 20 * DAY, ..model::Now::default() }).unwrap();
    let e = k.open();
    let told = told_grid(&e, k.car);
    assert_eq!(told, [Some(9.6), Some(9.6), Some(0.96), None, Some(9.5)]);
    assert_eq!(told, all.map(|ch| seen(&e, ch).energy_grid_kwh), "as the pages show them");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charging_places_price_leaves_out_what_a_charge_of_unknown_energy_cost() {
    let k = kit();
    let known = k.charge(Source::Teslamate, 10, 120, 120.0, Some(18.0), Some(20.0));
    let mut unknown = k.charge(Source::Teslamate, 11, 60, 0.0, None, None);
    (unknown.start_range_km, unknown.end_range_km) = (None, None);
    k.put(&known);
    k.put(&unknown);
    let e = k.open();
    costs::set_manual(&e, k.car, known.id, Mode::Total, 5.0, "EUR", true).unwrap();
    costs::set_manual(&e, k.car, unknown.id, Mode::Total, 20.0, "EUR", true).unwrap();
    let page =
        query::charges::charging_places(&e, &[k.car], &Default::default(), None, &query::Paging::default()).unwrap();
    let [here] = page.items.as_slice() else { panic!("one spot: {page:#?}") };
    assert_eq!((here.sessions, here.price_per_kwh), (2, Some(0.25)));
    assert_eq!(here.cost_by_currency.iter().map(|m| m.amount).collect::<Vec<_>>(), [25.0], "all that was paid");
}

/// The place all charges here are at, at 1 EUR per kWh.
fn one_euro_a_kwh(e: &Engine, car: CarId) {
    let d = Draft {
        name: "Somewhere".into(),
        kind: "other".into(),
        lat: -30.0,
        lon: -140.0,
        radius_m: 100.0,
        time_zone: Some("UTC".into()),
        prices: Vec::new(),
        price_at: None,
    };
    let flat = Price {
        currency: "EUR".into(),
        per_kwh: Some(1.0),
        per_minute: None,
        rates: Vec::new(),
        session_fee: None,
        tiers: None,
    };
    query::places::create(e, &Asker::admin(vec![car]), d.with_price(Some(flat))).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grid_energy_far_over_the_charges_power_gives_way_to_its_volts_and_amps() {
    let k = kit();
    // 17 min on a household socket: 120 V and 9.4 A are 0.32 kWh, the row says 3.2 (11 kW)
    let mut slow = k.charge(Source::Teslafi, 10, 17, 1.0, Some(0.0), Some(3.2));
    (slow.charger_phases_max, slow.charger_voltage_max_v) = (None, Some(121.0));
    k.put(&slow);
    k.curve_at(&slow, 120.0, 9.4);
    let e = k.open();
    e.start().unwrap();
    one_euro_a_kwh(&e, k.car);
    e.idle().await;
    // (a top power of 10 kW bears the 3.2 kWh out: priced over them, as a server before priced the charge below)
    assert_eq!(seen(&e, &slow).cost.map(|c| c.amount), Some(3.2));
    slow.power_max_kw = Some(1.1);
    k.put(&slow);
    e.place_costs_soon();
    e.idle().await;
    let v = seen(&e, &slow);
    assert_eq!((v.energy_added_kwh, v.energy_grid_kwh), (Some(0.0), Some(0.32)), "{v:#?}");
    assert_eq!((v.energy_grid_source, eff(&v)), (Some("estimated"), (Some(0.0), Some("estimated"))));
    assert_eq!(v.cost.map(|c| c.amount), Some(0.32), "its place's price is over its own energy");
    assert_eq!(charge(&e, k.car, slow.id).unwrap().energy_grid_kept_kwh, Some(0.32));
    let typed = costs::set_manual(&e, k.car, slow.id, Mode::PerKwh, 0.50, "EUR", true).unwrap();
    assert_eq!((typed.amount, typed.energy_basis.as_deref()), (0.16, Some("grid")));
    // a total stays as typed
    costs::set_manual(&e, k.car, slow.id, Mode::Total, 5.0, "EUR", true).unwrap();
    assert_eq!(seen(&e, &slow).cost.map(|c| c.amount), Some(5.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grid_energy_the_charge_can_have_taken_stays() {
    let k = kit();
    // 48 A for an hour, with its top power, and with the 0 kW TeslaFi can give throughout
    let fast = k.charge(Source::Teslafi, 10, 60, 70.0, Some(10.8), Some(12.0));
    let mut no_power = k.charge(Source::Teslafi, 11, 60, 70.0, Some(10.8), Some(12.0));
    no_power.power_max_kw = Some(0.0);
    // three phases at 16 A that nothing says: by one phase's volts and amps it would be a third
    let mut three = k.charge(Source::Teslafi, 12, 60, 65.0, Some(9.8), Some(11.0));
    (three.charger_phases_max, three.charger_voltage_max_v) = (None, Some(230.0));
    three.power_max_kw = Some(3.0);
    // no power, and amps that read far too low: the 10.8 kWh that went into the pack bear the 12 out
    let mut low_amps = k.charge(Source::Teslafi, 15, 60, 70.0, Some(10.8), Some(12.0));
    low_amps.power_max_kw = Some(0.0);
    let imported = [(&fast, 240.0, 48.0), (&no_power, 240.0, 48.0), (&three, 230.0, 16.0), (&low_amps, 240.0, 16.0)];
    for (ch, volts, amps) in imported {
        k.put(ch);
        k.curve_at(ch, volts, amps);
    }
    // logged here: 11 kW from the grid, most of it for heating, 1 kW into the pack
    let mut heating = k.charge(Source::Live, 13, 60, 6.0, Some(1.0), Some(11.0));
    heating.power_max_kw = Some(1.5);
    k.put(&heating);
    // the same with the pack's volts read as the line's: its grid energy is not known
    let mut volts = k.charge(Source::Live, 14, 60, 6.0, Some(1.0), Some(11.0));
    (volts.power_max_kw, volts.charger_voltage_max_v) = (Some(1.5), Some(350.0));
    k.put(&volts);
    let e = k.open();
    for ch in [&fast, &no_power, &three, &low_amps, &heating] {
        let v = seen(&e, ch);
        assert_eq!((v.energy_grid_kwh, v.energy_grid_source), (ch.energy_used_kwh, Some("measured")), "{v:#?}");
    }
    let v = seen(&e, &volts);
    assert_eq!((v.energy_added_kwh, v.energy_grid_kwh, v.energy_grid_source), (Some(1.0), None, None), "{v:#?}");
    // (a rate typed over the grid's energy is over the pack's there)
    let typed = costs::set_manual(&e, k.car, volts.id, Mode::PerKwh, 0.30, "EUR", true).unwrap();
    assert_eq!((typed.amount, typed.energy_basis.as_deref()), (0.3, Some("pack")));
}

/// The charge's cost and the energy its breakdown says it is over.
fn cost_over(e: &Engine, ch: &Charge) -> (Option<f64>, Option<f64>) {
    let d = charge(e, ch.car, ch.id).unwrap();
    (d.charge.cost.map(|c| c.amount), d.cost_breakdown.parts[0].kwh)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rate_typed_per_kwh_is_over_the_energy_the_page_shows() {
    let k = kit();
    k.measured();
    // top-ups of 6 km (0.9 kWh): one holds the charge before's 40 kWh, one no energy at all
    let stale = k.charge(Source::Teslafi, 10, 6, 6.0, Some(40.0), None);
    let none = k.charge(Source::Teslafi, 11, 6, 6.0, None, None);
    // the Tesla API alone: the power at the wall as the energy added, 9 kWh by the range gained
    let mut api = k.charge(Source::Live, 12, 60, 60.0, Some(10.1), Some(10.0));
    api.inputs = [Input::TeslaApi].into_iter().collect();
    for ch in [&stale, &none, &api] {
        k.put(ch);
    }
    let e = k.open();
    let typed = |ch: &Charge, grid: bool| {
        let c = costs::set_manual(&e, k.car, ch.id, Mode::PerKwh, 0.30, "EUR", grid).unwrap();
        c.amount
    };
    for ch in [&stale, &none] {
        assert_eq!(typed(ch, false), 0.27);
        assert_eq!(cost_over(&e, ch), (Some(0.27), Some(0.9)));
    }
    assert_eq!(typed(&api, true), 3.0);
    assert_eq!(cost_over(&e, &api), (Some(3.0), Some(10.0)));
    assert_eq!(typed(&api, false), 2.7);
    assert_eq!(cost_over(&e, &api), (Some(2.7), Some(9.0)));
    // an amount kept over the row's own energy, as servers before kept it, reads right
    for (ch, kept, right) in [(&stale, 12.0, 0.27), (&api, 3.03, 2.7)] {
        let was = costs::settle(&e, k.car, ch, &[], "UTC", true).unwrap().unwrap();
        assert_eq!((was.amount, was.entered), (kept, Some(0.30)));
        assert_eq!(cost_over(&e, ch).0, Some(right));
    }
    // a total stays as typed, beside the energy the page shows
    costs::set_manual(&e, k.car, stale.id, Mode::Total, 5.0, "EUR", false).unwrap();
    assert_eq!(cost_over(&e, &stale), (Some(5.0), Some(0.9)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_events_and_the_capacity_take_a_charge_as_its_page_shows_it() {
    let k = kit();
    k.measured();
    // the wall's power counted as the pack's, and no input that said AC or DC
    let mut api = k.charge(Source::Live, 10, 100, 100.0, Some(16.2), Some(16.0));
    api.inputs = [Input::TeslaApi].into_iter().collect();
    api.kind = None;
    k.put(&api);
    // one the car measured stays as it is
    let own = k.charge(Source::Live, 11, 100, 100.0, Some(15.2), Some(16.0));
    k.put(&own);
    k.db.set_now(model::Now { car: k.car, at_ms: T0 + 20 * DAY, ..model::Now::default() }).unwrap();
    let e = k.open();
    let v = seen(&e, &api);
    assert_eq!((v.kind, v.energy_added_kwh), (Some("ac"), Some(15.0)), "the page is the reference");

    let (from, to) = (T0 + 9 * DAY, T0 + 13 * DAY);
    let (mut started, mut ended) = (Vec::new(), Vec::new());
    for p in query::published::drive_charge_events(&e, k.car, from, to, 100).unwrap() {
        match p.event {
            mqtt::Event::ChargeStarted { charge: c, .. } => started.push((c.id, c.kind, c.energy_added_kwh)),
            mqtt::Event::ChargeEnded { charge: c, .. } => ended.push((c.id, c.kind, c.energy_added_kwh)),
            _ => {}
        }
    }
    let ac = Some(ChargeKind::Ac);
    assert_eq!(ended, [(api.id, ac, Some(15.0)), (own.id, ac, Some(15.2))]);
    // (a start goes out while the charge runs: as it came in)
    assert_eq!(started, [(api.id, None, Some(16.2)), (own.id, ac, Some(15.2))]);
    let (types, period) = (["charge_ended"], query::Period::new(Some(from), Some(to)));
    let settings = mqtt::Settings::default();
    let listed = query::software::events(&e, k.car, &types, &period, &query::Paging::first(10), &settings).unwrap();
    let told: Vec<_> = listed
        .body
        .items
        .iter()
        .map(|x| (x.payload["kind"].as_str(), x.payload["energy_added_kwh"].as_f64()))
        .collect();
    assert_eq!(told, [(Some("ac"), Some(15.2)), (Some("ac"), Some(15.0))], "newest first");

    // 20 % each: 75 kWh by the energy the page shows (81 by the wall's)
    let rows = query::battery::capacity(&e, k.car, &period, None, None, &query::Paging::first(10)).unwrap().body.items;
    let read: Vec<_> = rows.iter().map(|x| (x.usable_basis, x.usable_kwh, x.energy_added_kwh)).collect();
    assert_eq!(read, [("energy_added", Some(75.0), Some(15.0)), ("energy_added", Some(76.0), Some(15.2))]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_nothing_to_go_by_the_cars_usual_figure_is_shown_and_not_counted() {
    let k = kit();
    k.measured();
    let mut blind = k.charge(Source::Teslamate, 10, 30, 0.0, None, Some(5.0));
    (blind.start_range_km, blind.end_range_km) = (None, None);
    k.put(&blind);
    let blip = k.charge(Source::Teslamate, 11, 0, 0.0, Some(0.0), Some(0.01));
    k.put(&blip);
    let heat = k.charge(Source::Live, 12, 10, -2.0, Some(0.0), Some(1.7));
    k.put(&heat);
    let e = k.open();
    let v = seen(&e, &blind);
    assert_eq!((eff(&v), v.losses_kwh), ((Some(93.8), Some("typical")), None));
    let v = seen(&e, &blip);
    assert_eq!(eff(&v), (None, Some("too_short")));
    assert!(v.efficiency_note.is_some());
    // current that only warmed the battery: none of it went in
    assert_eq!(eff(&seen(&e, &heat)), (Some(0.0), Some("car")));
    let t = query::reports::totals(&e, k.car, None).unwrap().body;
    assert_eq!(t.charging_efficiency_pct, Some(93.8), "typical figures are in no total");
}

impl Kit {
    /// A fast charge of day `n`: half an hour, 160 km (24 kWh), with the grid energy its row holds.
    fn fast(&self, source: Source, n: u64, grid: f64) -> Charge {
        let mut ch = self.charge(source, n, 30, 160.0, Some(24.0), Some(grid));
        (ch.kind, ch.charger_phases_max, ch.charger_voltage_max_v) = (Some(ChargeKind::Dc), None, Some(390.0));
        ch.power_max_kw = Some(90.0);
        ch
    }

    /// A reading a minute of the charging power over a charge: `kw`, with no volts and amps.
    fn power(&self, ch: &Charge, kw: f64) {
        let p: Vec<ChargePoint> = (ch.start_ms..=ch.end_ms)
            .step_by(60_000)
            .map(|t_ms| ChargePoint { t_ms, power_kw: Some(kw), ..ChargePoint::default() })
            .collect();
        self.db.write_points(self.car, ch.source, ch.start_ms, ch.end_ms + 1, &p).unwrap();
    }
}

fn grid(v: &ChargeView) -> (Option<f64>, Option<&'static str>, bool) {
    (v.energy_grid_kwh, v.energy_grid_source, v.energy_grid_note.is_some())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fast_charges_grid_energy_far_over_what_went_in_gives_way_to_its_curve_or_to_none() {
    let k = kit();
    k.measured();
    // 210 kWh for 24 into the pack: 52 kW for half an hour are 26; the other has no curve at all
    let (curved, bare, sound) = (
        k.fast(Source::Teslamate, 10, 210.0),
        k.fast(Source::Teslamate, 11, 210.0),
        k.fast(Source::Teslamate, 12, 25.0),
    );
    for ch in [&curved, &bare, &sound] {
        k.put(ch);
    }
    k.power(&curved, 52.0);
    // (first as nothing bears its energy added out: priced over the 210 kWh, as a server before priced it)
    let unsure = Charge { end_soc: None, end_range_km: None, ..bare.clone() };
    k.put(&unsure);
    let e = k.open();
    e.start().unwrap();
    one_euro_a_kwh(&e, k.car);
    e.idle().await;
    let v = seen(&e, &unsure);
    assert_eq!((grid(&v), v.cost.map(|c| c.amount)), ((Some(210.0), Some("imported"), false), Some(210.0)));
    k.put(&bare);
    e.place_costs_soon();
    e.idle().await;
    let v = seen(&e, &curved);
    assert_eq!(grid(&v), (Some(26.0), Some("estimated"), false), "{v:#?}");
    assert_eq!(eff(&v), (Some(92.3), Some("estimated")));
    let v = seen(&e, &bare);
    assert_eq!(grid(&v), (None, None, true), "{v:#?}");
    assert_eq!(v.cost.map(|c| c.amount), Some(24.0), "priced over what went into the pack");
    assert_eq!(grid(&seen(&e, &sound)), (Some(25.0), Some("imported"), false));
    // what is stored is not touched
    assert_eq!(k.db.get::<Charge>(k.car, bare.id).unwrap().unwrap().energy_used_kwh, Some(210.0));
    // the MQTT messages tell what the pages show
    let told = query::published::drive_charge_events(&e, k.car, T0 + 9 * DAY, T0 + 14 * DAY, 100).unwrap();
    let used: Vec<Option<f64>> = told
        .into_iter()
        .filter_map(|p| match p.event {
            mqtt::Event::ChargeStarted { charge, .. } => Some(charge.energy_used_kwh),
            _ => None,
        })
        .collect();
    assert_eq!(used, [Some(26.0), None, Some(25.0)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ac_grid_energy_goes_only_where_no_heating_explains_it() {
    let k = kit();
    k.measured();
    let hours =
        |n: u64, h: u64, km: f64, grid: f64| k.charge(Source::Teslamate, n, h * 60, km, Some(km * PER_KM), Some(grid));
    // ten hours at a cold place, a short top-up, and 24 kWh by the range gained of which the row knows 2
    let heating = hours(10, 10, 20.0, 30.0);
    let top_up = k.charge(Source::Teslamate, 11, 20, 4.0, Some(0.6), Some(4.0));
    let mut doubted = hours(12, 10, 160.0, 30.0);
    doubted.energy_added_kwh = Some(2.0);
    // far more than any heating, on AC and where the kind is not known
    let far = hours(13, 10, 20.0, 300.0);
    let mut no_kind = hours(14, 10, 20.0, 300.0);
    (no_kind.kind, no_kind.power_max_kw, no_kind.charger_phases_max) = (None, None, None);
    for ch in [&heating, &top_up, &doubted, &far, &no_kind] {
        k.put(ch);
    }
    let e = k.open();
    for ch in [&heating, &top_up, &doubted] {
        assert_eq!(grid(&seen(&e, ch)), (ch.energy_used_kwh, Some("measured"), false));
    }
    for ch in [&far, &no_kind] {
        let v = seen(&e, ch);
        assert_eq!(grid(&v), (None, None, true), "{v:#?}");
        assert_eq!(v.energy_added_kwh, Some(3.0));
    }
}

impl Kit {
    /// A reading a minute of `kw` over the first hour of a charge, and none after it.
    fn first_hour(&self, ch: &Charge, kw: f64) {
        self.power(&Charge { end_ms: ch.start_ms + 60 * MIN, ..ch.clone() }, kw);
    }

    /// Fifty hours of which one was read: 5 kWh in, 20 km of range lost by the end, and 250 kWh said from the grid.
    fn drained(&self, n: u64) -> Charge {
        let ch = self.charge(Source::Teslamate, n, 50 * 60, -20.0, Some(5.0), Some(250.0));
        self.put(&ch);
        self.first_hour(&ch, 4.5);
        ch
    }
}

/// TeslaMate goes on counting its last power through hours it read nothing in. The energy added then does not go with
/// the range or % either, and that is no reason to keep the grid energy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grid_energy_counted_through_hours_nothing_was_read_in_goes() {
    let k = kit();
    k.measured();
    let drained = k.drained(10);
    // thirty hours, one read: 40.5 kWh by the 270 km gained (54 %), of which the row has 15; with a curve, and with none
    let long = |n: u64| k.charge(Source::Teslamate, n, 30 * 60, 270.0, Some(15.0), Some(130.0));
    let (missed, bare) = (long(13), long(15));
    // the row has 2 of the 24 kWh the range took, and the whole curve says 26
    let curved = k.charge(Source::Teslamate, 17, 20 * 60, 160.0, Some(2.0), Some(200.0));
    // ten hours of heating, read throughout
    let heating = k.charge(Source::Teslamate, 19, 10 * 60, 20.0, Some(3.0), Some(30.0));
    for ch in [&missed, &bare, &curved, &heating] {
        k.put(ch);
    }
    k.first_hour(&missed, 5.0);
    k.power(&curved, 1.3);
    k.power(&heating, 3.0);
    k.db.set_now(model::Now { car: k.car, at_ms: T0 + 25 * DAY, ..model::Now::default() }).unwrap();
    let e = k.open();
    let v = seen(&e, &drained);
    assert_eq!((v.energy_added_kwh, grid(&v)), (Some(5.0), (None, None, true)), "{v:#?}");
    let v = seen(&e, &missed);
    assert_eq!((v.energy_added_kwh, grid(&v)), (Some(40.5), (None, None, true)), "{v:#?}");
    assert!(v.energy_note.is_some());
    let v = seen(&e, &bare);
    assert_eq!((v.energy_added_kwh, grid(&v)), (Some(15.0), (Some(130.0), Some("measured"), false)), "{v:#?}");
    let v = seen(&e, &curved);
    assert_eq!((v.energy_added_kwh, grid(&v)), (Some(2.0), (Some(26.0), Some("estimated"), false)), "{v:#?}");
    let v = seen(&e, &heating);
    assert_eq!((v.energy_added_kwh, grid(&v)), (Some(3.0), (Some(30.0), Some("measured"), false)), "{v:#?}");
    // what was worked out from the range is no reading of the pack
    let period = query::Period::new(Some(T0 + 12 * DAY), Some(T0 + 14 * DAY));
    let rows = query::battery::capacity(&e, k.car, &period, None, None, &query::Paging::first(10)).unwrap().body.items;
    assert!(rows.is_empty(), "{rows:#?}");
    // nothing stored is changed
    assert_eq!(k.db.get::<Charge>(k.car, missed.id).unwrap(), Some(missed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grid_energies_far_over_what_went_in_make_no_usual_efficiency() {
    let k = kit();
    for n in [10, 13, 16] {
        k.drained(n);
    }
    let mut blind = k.charge(Source::Teslamate, 19, 30, 0.0, None, Some(5.0));
    (blind.start_range_km, blind.end_range_km) = (None, None);
    k.put(&blind);
    let e = k.open();
    assert_eq!(eff(&seen(&e, &blind)).0, None);
}

/// The other way round: a cost over what went into the pack, as its curve showed the row's grid energy to be wrong.
/// While the day of its curve is damaged nothing shows that, and the cost stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cost_over_the_packs_energy_stays_while_the_curve_cannot_be_read() {
    let k = kit();
    k.measured();
    // thirty hours, one read: 40.5 kWh by the range gained, and 130 said from the grid
    let ch = k.charge(Source::Teslamate, 10, 30 * 60, 270.0, Some(15.0), Some(130.0));
    k.put(&ch);
    k.first_hour(&ch, 5.0);
    k.db.settle(k.car, u64::MAX).unwrap();
    let e = k.open();
    e.start().unwrap();
    one_euro_a_kwh(&e, k.car);
    e.idle().await;
    assert_eq!(cost_over(&e, &ch), (Some(40.5), Some(40.5)));
    let costs_kept = || k.db.kv().get("engine", &format!("car/{}/costs/2026-01", k.car)).unwrap().unwrap();
    let kept = costs_kept();
    assert!(e.stop_writers(std::time::Duration::from_secs(30)));
    drop(e);

    let folder = k.dir.path().join(format!("data/db/cars/{}/seg/charge.teslamate", k.car));
    let whole: Vec<_> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|p| p.is_file())
        .map(|p| (p.clone(), std::fs::read(p).unwrap()))
        .collect();
    assert!(!whole.is_empty(), "{}", folder.display());
    for (p, bytes) in &whole {
        std::fs::write(p, &bytes[..bytes.len() / 2]).unwrap();
    }
    let read = || k.db.read_points::<ChargePoint>(k.car, ch.source, ch.start_ms, ch.end_ms + 1);
    assert!(read().is_err(), "the day is damaged");
    let e = k.open();
    e.start().unwrap();
    e.idle().await;
    assert_eq!(seen(&e, &ch).energy_grid_kwh, Some(130.0), "nothing tells it is impossible");
    assert_eq!(cost_over(&e, &ch), (Some(40.5), Some(40.5)));
    assert!(costs_kept() == kept, "nothing is written");
    assert!(e.stop_writers(std::time::Duration::from_secs(30)));
    drop(e);

    for (p, bytes) in &whole {
        std::fs::write(p, bytes).unwrap();
    }
    assert_eq!(read().unwrap().len(), 61);
    let e = k.open();
    e.start().unwrap();
    e.idle().await;
    assert_eq!(seen(&e, &ch).energy_grid_kwh, None);
    assert_eq!(cost_over(&e, &ch), (Some(40.5), Some(40.5)));
    assert!(costs_kept() == kept, "nothing changed");
}

/// A cost a server before kept over such a grid energy is priced again at the next start; a typed one stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cost_kept_over_hours_nothing_was_read_in_is_put_right_at_the_next_start() {
    let k = kit();
    k.measured();
    let (priced, typed) = (k.drained(10), k.drained(14));
    // (first as nothing tells what went in: priced over the 250 kWh, as a server before priced it)
    for ch in [&priced, &typed] {
        k.put(&Charge { end_soc: None, end_range_km: None, ..ch.clone() });
    }
    let e = k.open();
    e.start().unwrap();
    one_euro_a_kwh(&e, k.car);
    e.idle().await;
    assert_eq!(seen(&e, &priced).cost.map(|c| c.amount), Some(250.0));
    costs::set_manual(&e, k.car, typed.id, Mode::Total, 12.0, "EUR", false).unwrap();
    drop(e);
    k.put(&priced);
    k.put(&typed);
    let e = k.open();
    e.start().unwrap();
    e.idle().await;
    assert_eq!(seen(&e, &priced).cost.map(|c| c.amount), Some(5.0), "over what went into the pack");
    assert_eq!(seen(&e, &typed).cost.map(|c| c.amount), Some(12.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_teslafi_grid_energy_under_what_went_in_gives_way_to_its_volts_and_amps_or_to_none() {
    let k = kit();
    k.measured();
    let of = |source: Source, n: u64, grid: f64| k.charge(source, n, 60, 60.0, Some(9.0), Some(grid));
    let (curved, bare) = (of(Source::Teslafi, 10, 6.0), of(Source::Teslafi, 11, 6.0));
    // whole kW a minute apart are a little off, and TeslaMate's own figure is not judged so
    let (near, mate) = (of(Source::Teslafi, 12, 8.8), of(Source::Teslamate, 13, 6.0));
    // no energy added of its own: 9 kWh by the range gained, give or take, so 8 stay and 5 do not
    let of_range = |n: u64, grid: f64| k.charge(Source::Teslafi, n, 60, 60.0, None, Some(grid));
    let (maybe, never) = (of_range(14, 8.0), of_range(15, 5.0));
    for ch in [&curved, &bare, &near, &mate, &maybe, &never] {
        k.put(ch);
    }
    k.curve(&curved, 40.0);
    let e = k.open();
    let v = seen(&e, &curved);
    assert_eq!((grid(&v), eff(&v)), ((Some(9.6), Some("estimated"), false), (Some(93.8), Some("estimated"))), "{v:#?}");
    for ch in [&bare, &never] {
        assert_eq!(grid(&seen(&e, ch)), (None, None, true));
    }
    for ch in [&near, &mate, &maybe] {
        assert_eq!(grid(&seen(&e, ch)), (ch.energy_used_kwh, Some("measured"), false));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_top_power_of_0_kw_is_worked_out_from_the_curve_or_not_known() {
    let k = kit();
    k.measured();
    let of = |n: u64, km: f64, phases: Option<u8>| {
        let mut ch = k.charge(Source::Teslafi, n, 60, km, Some(km * PER_KM), None);
        (ch.power_max_kw, ch.charger_phases_max) = (Some(0.0), phases);
        ch
    };
    // one phase as told, and by the 9 of 9.6 kWh that went in; three by 10.2 kWh of one phase's 3.68
    let (told, one, three) = (of(10, 60.0, Some(1)), of(11, 60.0, None), of(12, 68.0, None));
    // less than half of one phase's went in: heating, or two phases of three; no curve; a fast charger
    let (unsure, bare, mut dc) = (of(13, 30.0, None), of(14, 60.0, Some(1)), of(15, 60.0, None));
    dc.kind = Some(ChargeKind::Dc);
    // nothing went in: 0 kW can be so; and a charge logged here keeps what it says
    let nothing = of(16, 0.0, Some(1));
    let mut live = k.charge(Source::Live, 17, 60, 60.0, Some(9.0), Some(9.6));
    live.power_max_kw = Some(0.0);
    for ch in [&told, &one, &three, &unsure, &bare, &dc, &nothing, &live] {
        k.put(ch);
    }
    for ch in [&told, &one, &unsure, &nothing] {
        k.curve(ch, 40.0);
    }
    k.curve_at(&three, 230.0, 16.0);
    k.curve_at(&dc, 390.0, 25.0);
    let e = k.open();
    let top = |ch: &Charge| {
        let v = seen(&e, ch);
        (v.power_max_kw, v.power_max_source)
    };
    assert_eq!(top(&told), (Some(9.6), Some("estimated")));
    assert_eq!(top(&one), (Some(9.6), Some("estimated")));
    assert_eq!(top(&three), (Some(11.0), Some("estimated")));
    for ch in [&unsure, &bare, &dc] {
        assert_eq!(top(ch), (None, None));
    }
    for ch in [&nothing, &live] {
        assert_eq!(top(ch), (Some(0.0), Some("reported")));
    }
    // (one phase's volts and amps are not three's grid energy)
    assert_eq!(seen(&e, &three).energy_grid_kwh, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_totals_have_the_grid_energy_of_statistics_travel_and_the_charges_list() {
    let k = kit();
    k.measured();
    let (curved, bare, typed, sound) = (
        k.fast(Source::Teslamate, 10, 210.0),
        k.fast(Source::Teslamate, 11, 210.0),
        k.fast(Source::Teslamate, 12, 210.0),
        k.fast(Source::Teslamate, 13, 25.0),
    );
    let ac = k.charge(Source::Teslamate, 14, 60, 60.0, Some(9.0), Some(10.0));
    for ch in [&curved, &bare, &typed, &sound, &ac] {
        k.put(ch);
    }
    k.power(&curved, 52.0);
    let e = k.open();
    costs::set_manual_billed(&e, k.car, typed.id, Mode::Total, 10.0, "EUR", false, Some(27.0)).unwrap();
    let t = query::reports::totals(&e, k.car, None).unwrap().body;
    // measured, worked out, entered, imported, measured; one of the ten is not known
    assert_eq!(t.energy_grid_kwh, Some(80.0 + 26.0 + 27.0 + 25.0 + 10.0), "{t:#?}");
    assert_eq!(t.grid_coverage_pct, Some(90.0));
    // the efficiencies are over measured and imported figures alone, as before
    assert_eq!((t.charging_efficiency_pct, t.charging_efficiency_dc_pct), (Some(93.3), Some(96.0)));
    let period = query::Period::default();
    let s = query::reports::statistics(&e, &[k.car], "all", &period, &query::Paging::first(10)).unwrap();
    assert_eq!(s.items[0].energy_grid_kwh, t.energy_grid_kwh);
    let list = query::charges::charges(&e, &[k.car], &Default::default(), &query::Paging::default()).unwrap();
    assert_eq!(Some(list.totals.energy_grid_kwh), t.energy_grid_kwh);
    let travel = query::travel::visits_summary(&e, &[k.car], &Default::default()).unwrap();
    assert_eq!(Some(travel.energy_grid_kwh), t.energy_grid_kwh);
}
