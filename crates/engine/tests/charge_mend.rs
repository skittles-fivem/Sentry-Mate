#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Charges whose recorded energies are not their own, put right when read (`query::charge_mend`): the power at the
//! wall counted as the pack's, the counter of the charge before, TeslaFi's 0 kW, a grid energy far over the charge's
//! power, and nothing to go by at all. Rows seeded straight into the database; made-up values, the open sea.

use engine::costs::{self, Mode};
use engine::importer::imported_id_of;
use engine::query::charges::{ChargeView, charge};
use engine::query::places::{Asker, Draft, Price};
use engine::{Engine, Options, query};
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
        let p: Vec<ChargePoint> = (ch.start_ms..=ch.end_ms)
            .step_by(60_000)
            .map(|t_ms| ChargePoint {
                t_ms,
                power_kw: Some(0.0),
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
    let stale = k.charge(Source::Teslafi, 10, 6, 6.0, Some(40.0), None);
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
        assert_eq!(v.cost.map(|c| c.amount), Some(0.9), "priced over its own energy");
    }
    // a whole charge keeps its own counter
    let v = seen(&e, &whole);
    assert_eq!((v.energy_added_kwh, v.energy_grid_kwh), (Some(9.1), Some(9.6)));
    assert_eq!(eff(&v), (Some(94.8), Some("estimated")));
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
