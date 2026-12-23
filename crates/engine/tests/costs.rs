//! What charges cost where the charge is not a plain one: a curve with no usable stretch, a rate typed per kWh or per
//! minute on a charge that then changes, a charge with no energy, and a charge that was settled before its late logs
//! came. Rows seeded straight into the database; made-up values, the open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::costs::{self, Mode};
use engine::{Engine, Options, query};
use model::{CarId, Charge, ChargeKind, ChargePoint, Position, Sample, Source};
use std::sync::Arc;

/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
const MIN: u64 = 60_000;
const H: u64 = 3_600_000;
const HOME: (f64, f64) = (-30.0, -140.0);

struct Kit {
    engine: Engine,
    db: db::Db,
    car: CarId,
    _dir: tempfile::TempDir,
    _rt: tokio::runtime::Runtime,
}

/// An engine with one car and a home at 0.30 EUR per kWh.
fn kit() -> Kit {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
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
    let engine = {
        let _in = rt.enter();
        let store = ingest::Store::new(data.join("can"), v);
        let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
        engine.start().unwrap();
        engine
    };
    let price = query::places::Price {
        currency: "EUR".into(),
        per_kwh: Some(0.30),
        per_minute: None,
        rates: Vec::new(),
        session_fee: None,
        tiers: None,
    };
    let home = query::places::Draft {
        name: "Home".into(),
        kind: "home".into(),
        lat: HOME.0,
        lon: HOME.1,
        radius_m: 100.0,
        time_zone: Some("UTC".into()),
        prices: Vec::new(),
        price_at: None,
    }
    .with_price(Some(price));
    // the engine's own work reads the places all the while: one read that began before the place was saved must not
    // be kept after it was (every charge here would then be at no place, and cost nothing)
    let (reader, stop) = (engine.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let reading = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                reader.places_changed();
                let _ = reader.places();
            }
        })
    };
    query::places::create(&engine, &query::places::Asker::admin(vec![car]), home).unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    reading.join().unwrap();
    Kit { engine, db, car, _dir: dir, _rt: rt }
}

/// A live charge from `T0 + 1 day` for `minutes`, at home or nowhere known.
fn charge(k: &Kit, minutes: u64, kind: ChargeKind, added: Option<f64>, grid: Option<f64>, at_home: bool) -> Charge {
    let start = T0 + 24 * H;
    Charge {
        id: timeline::charge_id(k.car, start),
        car: k.car,
        start_ms: start,
        end_ms: start + minutes * MIN,
        position: at_home.then(|| Position { t_ms: start, lat: HOME.0, lon: HOME.1, ..Position::default() }),
        place: None,
        address: None,
        kind: Some(kind),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: added,
        energy_used_kwh: grid,
        energy_spans: None,
        start_soc: Some(40.0),
        end_soc: Some(80.0),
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

fn put(k: &Kit, ch: &Charge) {
    k.db.upsert(k.car, std::slice::from_ref(ch)).unwrap();
}

/// The charge as its page shows it.
fn shown(k: &Kit, ch: &Charge) -> serde_json::Value {
    serde_json::to_value(query::charges::charge(&k.engine, k.car, ch.id).unwrap()).unwrap()
}

fn curve(ch: &Charge, every_ms: u64, kw: f64) -> Vec<ChargePoint> {
    (ch.start_ms..=ch.end_ms)
        .step_by(every_ms as usize)
        .map(|t_ms| ChargePoint { t_ms, power_kw: Some(kw), ..ChargePoint::default() })
        .collect()
}

#[test]
fn a_charge_whose_curve_has_no_usable_stretch_costs_its_energy_at_the_price() {
    let k = kit();
    // 30 kWh from the grid at 0.30: 9.00, as the list shows it while the charge goes on
    let ch = charge(&k, 180, ChargeKind::Ac, Some(27.0), Some(30.0), true);
    put(&k, &ch);
    assert_eq!(shown(&k, &ch)["cost"]["amount"], 9.0);
    // its curve's points are six minutes apart (polls far apart): settled, it still costs 9.00
    let sparse = curve(&ch, 6 * MIN, 10.0);
    let c = costs::settle(&k.engine, k.car, &ch, &sparse, "UTC", true).unwrap().unwrap();
    assert_eq!((c.amount, c.source.as_str()), (9.0, "tariff"));
    assert_eq!(c.gap_ms, 180 * MIN, "the gaps are still told");
    assert_eq!(shown(&k, &ch)["cost"]["amount"], 9.0);

    // a DC charge (no grid energy) whose curve says 0 kW all along: the energy added at the price
    let k = kit();
    let ch = charge(&k, 60, ChargeKind::Dc, Some(5.0), None, true);
    put(&k, &ch);
    let c = costs::settle(&k.engine, k.car, &ch, &curve(&ch, MIN, 0.0), "UTC", true).unwrap().unwrap();
    assert_eq!(c.amount, 1.5);
}

#[test]
fn a_logged_curve_with_a_hole_does_not_price_a_fraction_of_the_charge() {
    // 30 kWh added; the curve has the first half hour (5 kWh) and the last moment
    let k = kit();
    let ch = charge(&k, 180, ChargeKind::Dc, Some(30.0), None, true);
    put(&k, &ch);
    let mut holed = curve(&ch, MIN, 10.0);
    holed.retain(|p| p.t_ms <= ch.start_ms + 30 * MIN || p.t_ms == ch.end_ms);
    let c = costs::settle(&k.engine, k.car, &ch, &holed, "UTC", true).unwrap().unwrap();
    assert_eq!((c.amount, c.gap_ms), (9.0, 150 * MIN));
    assert!((c.parts[0].kwh - 30.0).abs() < 1e-9);
    // a curve without one is what the charge took, though its counter says more
    let k = kit();
    let ch = charge(&k, 60, ChargeKind::Dc, Some(12.0), None, true);
    put(&k, &ch);
    let c = costs::settle(&k.engine, k.car, &ch, &curve(&ch, MIN, 10.0), "UTC", true).unwrap().unwrap();
    assert_eq!((c.amount, c.gap_ms), (3.0, 0));
    // nor does an API's counter, which can be the charge before's, stand in for a curve with one
    let k = kit();
    let mut ch = charge(&k, 180, ChargeKind::Dc, Some(30.0), None, true);
    ch.inputs = [model::Input::TeslaApi].into_iter().collect();
    put(&k, &ch);
    let c = costs::settle(&k.engine, k.car, &ch, &holed, "UTC", true).unwrap().unwrap();
    assert_eq!((c.amount, c.gap_ms), (1.5, 150 * MIN));
}

#[test]
fn a_rate_typed_per_kwh_follows_the_charge() {
    let k = kit();
    // typed at 0.30 per kWh while the charge is going on, 5 kWh in
    let early = charge(&k, 10, ChargeKind::Dc, Some(5.0), None, false);
    put(&k, &early);
    let c = costs::set_manual(&k.engine, k.car, early.id, Mode::PerKwh, 0.30, "EUR", false).unwrap();
    assert_eq!(c.amount, 1.5);
    // the charge ends at 50 kWh: 15.00, beside the rate as typed
    let done = charge(&k, 60, ChargeKind::Dc, Some(50.0), None, false);
    put(&k, &done);
    let v = shown(&k, &done);
    assert_eq!(v["cost"]["amount"], 15.0, "{}", v["cost"]);
    assert_eq!(v["cost"]["source"], "manual");
    assert_eq!(v["price_per_kwh"]["value"], 0.3);
    assert_eq!(v["cost_breakdown"]["total"], 15.0);
    // the pipeline's settling keeps it so
    let kept = costs::settle(&k.engine, k.car, &done, &[], "UTC", true).unwrap().unwrap();
    assert_eq!((kept.amount, kept.entered, kept.mode.as_deref()), (15.0, Some(0.30), Some("per_kwh")));
    let again = costs::settle(&k.engine, k.car, &done, &[], "UTC", true).unwrap().unwrap();
    assert_eq!(again.amount, 15.0);
}

#[test]
fn a_rate_typed_per_minute_follows_the_charge_and_a_total_stays() {
    let k = kit();
    let early = charge(&k, 10, ChargeKind::Dc, Some(5.0), None, false);
    put(&k, &early);
    costs::set_manual(&k.engine, k.car, early.id, Mode::PerMinute, 0.10, "EUR", false).unwrap();
    let done = charge(&k, 60, ChargeKind::Dc, Some(50.0), None, false);
    put(&k, &done);
    assert_eq!(shown(&k, &done)["cost"]["amount"], 6.0);
    // a total is the total, whatever the charge becomes
    costs::set_manual(&k.engine, k.car, done.id, Mode::Total, 7.77, "EUR", false).unwrap();
    let longer = charge(&k, 90, ChargeKind::Dc, Some(70.0), None, false);
    put(&k, &longer);
    assert_eq!(shown(&k, &longer)["cost"]["amount"], 7.77);
    let kept = costs::settle(&k.engine, k.car, &longer, &[], "UTC", true).unwrap().unwrap();
    assert_eq!(kept.amount, 7.77);
}

#[test]
fn the_kwh_billed_typed_with_a_cost_give_the_efficiency() {
    let k = kit();
    let typed = |id: u64, mode: Mode, amount: f64, kwh: Option<f64>| {
        costs::set_manual_billed(&k.engine, k.car, id, mode, amount, "EUR", false, kwh)
    };
    // (grid energy, where it came from, efficiency %)
    let grid = |ch: &Charge| {
        let v = shown(&k, ch);
        let source = v["energy_grid_source"].as_str().map(str::to_string);
        (v["energy_grid_kwh"].as_f64(), source, v["efficiency_pct"].as_f64())
    };
    let by_hand = || Some("typed".to_string());
    let ch = charge(&k, 60, ChargeKind::Dc, Some(36.0), None, true);
    put(&k, &ch);
    assert_eq!(grid(&ch), (None, None, None));
    assert_eq!(typed(ch.id, Mode::Total, 12.0, Some(40.0)).unwrap().amount, 12.0);
    assert_eq!(grid(&ch), (Some(40.0), by_hand(), Some(90.0)));
    let v = shown(&k, &ch);
    assert_eq!(v["losses_kwh"], 4.0);
    assert_eq!(v["price_per_kwh"]["value"], 0.3);
    assert_eq!(v["price_per_kwh"]["basis"], "billed_total");
    // a rate comes back as it was typed
    typed(ch.id, Mode::PerKwh, 0.12346, Some(40.0)).unwrap();
    assert_eq!(shown(&k, &ch)["price_per_kwh"]["value"], 0.12346);
    // a rate per kWh is over them, also once the charge is settled again
    assert_eq!(typed(ch.id, Mode::PerKwh, 0.5, Some(40.0)).unwrap().amount, 20.0);
    let kept = costs::settle(&k.engine, k.car, &ch, &[], "UTC", true).unwrap().unwrap();
    assert_eq!((kept.amount, kept.billed.map(|b| b.kwh)), (20.0, Some(40.0)));
    assert_eq!(shown(&k, &ch)["cost_breakdown"]["parts"][0]["kwh"], 40.0);
    // fewer than went into the pack do not fit: shown, with the reason instead of an efficiency
    typed(ch.id, Mode::Total, 12.0, Some(30.0)).unwrap();
    assert_eq!(grid(&ch), (Some(30.0), by_hand(), None));
    assert!(shown(&k, &ch)["efficiency_note"].as_str().unwrap().contains("120%"));
    // anything but a number above 0 is refused, and what was kept stays
    for bad in [0.0, -1.0, f64::NAN] {
        assert!(typed(ch.id, Mode::Total, 12.0, Some(bad)).is_err());
    }
    assert_eq!(grid(&ch).0, Some(30.0));
    // typed again without them, or taken off: not known again
    typed(ch.id, Mode::Total, 12.0, None).unwrap();
    assert_eq!(grid(&ch), (None, None, None));
    typed(ch.id, Mode::Total, 12.0, Some(40.0)).unwrap();
    costs::clear_manual(&k.engine, k.car, ch.id).unwrap();
    assert_eq!(grid(&ch), (None, None, None));
    // an import's energy used on a fast charge gives way, an AC charge's measured one never
    let fast = charge(&k, 60, ChargeKind::Dc, Some(36.0), Some(36.5), true);
    put(&k, &fast);
    typed(fast.id, Mode::Total, 12.0, Some(40.0)).unwrap();
    assert_eq!(grid(&fast), (Some(40.0), by_hand(), Some(90.0)));
    let ac = charge(&k, 600, ChargeKind::Ac, Some(36.0), Some(39.0), true);
    put(&k, &ac);
    typed(ac.id, Mode::Total, 12.0, Some(40.0)).unwrap();
    assert_eq!(grid(&ac), (Some(39.0), Some("measured".to_string()), Some(92.3)));
}

#[test]
fn a_teslafi_fast_charge_with_no_invoice_gets_its_efficiency_from_its_charging_power() {
    let k = kit();
    let said = |source: Source, minutes: u64, added: f64, every: u64, kw: f64| {
        let ch = Charge { source, ..charge(&k, minutes, ChargeKind::Dc, Some(added), None, false) };
        // (the same charge stored again each time: its points replaced)
        k.db.replace_window::<Charge>(k.car, T0, T0 + 48 * H, std::slice::from_ref(&ch)).unwrap();
        k.db.write_points(k.car, source, ch.start_ms, ch.end_ms + 1, &curve(&ch, every, kw)).unwrap();
        let v = shown(&k, &ch);
        let source = v["energy_grid_source"].as_str().map(str::to_string);
        (v["energy_grid_kwh"].as_f64(), source, v["efficiency_pct"].as_f64())
    };
    // 30 min at 76 kW: 38 kWh at the inlet, 36 of them into the pack
    let estimated = Some("estimated".to_string());
    assert_eq!(said(Source::Teslafi, 30, 36.0, MIN, 76.0), (Some(38.0), estimated, Some(94.7)));
    // too short, too few readings, or a sum that does not fit what the car counted: not known
    let none = (None, None, None);
    assert_eq!(said(Source::Teslafi, 8, 9.0, MIN, 76.0), none);
    assert_eq!(said(Source::Teslafi, 30, 36.0, 5 * MIN, 76.0), none);
    assert_eq!(said(Source::Teslafi, 30, 36.0, MIN, 60.0), none);
    // a charge logged here: its energy added can be the same power added up
    assert_eq!(said(Source::Live, 30, 36.0, MIN, 76.0), none);
}

#[test]
fn a_rate_per_kwh_on_a_charge_without_energy_is_refused() {
    let k = kit();
    let ch = charge(&k, 180, ChargeKind::Dc, None, None, false);
    put(&k, &ch);
    for grid_basis in [true, false] {
        let r = costs::set_manual(&k.engine, k.car, ch.id, Mode::PerKwh, 0.45, "EUR", grid_basis);
        let Err(query::QueryError::Invalid { fields }) = r else { panic!("{r:?}") };
        assert!(fields.contains_key("mode"), "{fields:?}");
    }
    assert!(shown(&k, &ch)["cost"].is_null(), "nothing was kept");
    // an energy of 0 is no energy either
    let zero = charge(&k, 180, ChargeKind::Dc, Some(0.0), None, false);
    put(&k, &zero);
    assert!(costs::set_manual(&k.engine, k.car, zero.id, Mode::PerKwh, 0.45, "EUR", false).is_err());
    // a total and a rate per minute need no energy
    assert_eq!(costs::set_manual(&k.engine, k.car, ch.id, Mode::PerMinute, 0.1, "EUR", false).unwrap().amount, 18.0);
    assert_eq!(costs::set_manual(&k.engine, k.car, ch.id, Mode::Total, 4.0, "EUR", false).unwrap().amount, 4.0);
    // the grid basis on a charge with only the pack's energy is over the pack's
    let pack = charge(&k, 180, ChargeKind::Dc, Some(10.0), None, false);
    put(&k, &pack);
    assert_eq!(costs::set_manual(&k.engine, k.car, pack.id, Mode::PerKwh, 0.45, "EUR", true).unwrap().amount, 4.5);
}

#[test]
fn a_charge_that_grew_after_it_was_settled_is_priced_whole() {
    let k = kit();
    // the first ten minutes are all that is known (later logs came first), and the car's data goes on past them:
    // settled at 5 kWh, 1.50
    let part = charge(&k, 10, ChargeKind::Dc, Some(5.0), None, true);
    put(&k, &part);
    let first = costs::settle(&k.engine, k.car, &part, &curve(&part, 1000, 30.0), "UTC", true).unwrap().unwrap();
    assert_eq!(first.amount, 1.5);
    // the same charge rebuilt as it was costs what it cost
    let same = costs::settle(&k.engine, k.car, &part, &curve(&part, 1000, 30.0), "UTC", true).unwrap().unwrap();
    assert_eq!((same.amount, same.at_ms), (1.5, first.at_ms));
    // the missing logs arrive: the same charge (same start, same id) is an hour and 30 kWh
    let whole = charge(&k, 60, ChargeKind::Dc, Some(30.0), None, true);
    put(&k, &whole);
    let second = costs::settle(&k.engine, k.car, &whole, &curve(&whole, 1000, 30.0), "UTC", true).unwrap().unwrap();
    assert_eq!(second.amount, 9.0);
    assert_eq!(shown(&k, &whole)["cost"]["amount"], 9.0);
    // a typed total on a charge that grows stays as typed
    costs::set_manual(&k.engine, k.car, whole.id, Mode::Total, 2.0, "EUR", false).unwrap();
    let longer = charge(&k, 90, ChargeKind::Dc, Some(45.0), None, true);
    put(&k, &longer);
    let typed = costs::settle(&k.engine, k.car, &longer, &curve(&longer, 1000, 30.0), "UTC", true).unwrap().unwrap();
    assert_eq!((typed.amount, typed.source.as_str()), (2.0, "manual"));
}

/// Two charges no input said the kind of, made up: 25 kWh in 30 min somewhere unknown (50 kW: DC), and 21 kWh over
/// 3 h at home at 7 kW (AC), each with a curve of its charger's voltage and current.
fn two_of_no_kind(k: &Kit) -> (Charge, Charge) {
    let mut dc = charge(k, 30, ChargeKind::Dc, Some(25.0), None, false);
    dc.kind = None;
    let mut ac = charge(k, 180, ChargeKind::Ac, Some(21.0), Some(23.0), true);
    (ac.kind, ac.power_max_kw) = (None, Some(7.0));
    (ac.start_ms, ac.end_ms) = (dc.end_ms + H, dc.end_ms + H + 180 * MIN);
    ac.id = timeline::charge_id(k.car, ac.start_ms);
    for (ch, kw, v) in [(&dc, 50.0, 390.0), (&ac, 7.0, 230.0)] {
        put(k, ch);
        let pts: Vec<ChargePoint> = curve(ch, MIN, kw)
            .into_iter()
            .enumerate()
            .map(|(i, p)| ChargePoint {
                voltage_v: Some(v),
                current_a: Some(kw * 1000.0 / v),
                soc: Some(40.0 + i as f64),
                ..p
            })
            .collect();
        k.db.write_points(k.car, Source::Live, ch.start_ms, ch.end_ms + 1, &pts).unwrap();
    }
    (dc, ac)
}

#[test]
fn a_charge_of_no_stored_kind_inferred_dc_gets_dc_curves_and_free_supercharging() {
    let k = kit();
    let (dc, ac) = two_of_no_kind(&k);
    for (ch, word) in [(&dc, "dc"), (&ac, "ac")] {
        let v = shown(&k, ch);
        assert_eq!((&v["kind"], &v["kind_inferred"]), (&serde_json::json!(word), &serde_json::json!(true)), "{v}");
    }
    // the curve's charger columns follow the kind as listed
    let cols = |ch: &Charge| {
        let cv = query::charges::curve(&k.engine, k.car, ch.id, &["dc_volts_v", "ac_volts_v"], None).unwrap().body;
        let n = |f: &str| match &cv.values[f] {
            query::charges::Column::Numbers(v) => v.iter().flatten().count(),
            query::charges::Column::Words(_) => 0,
        };
        (cv.kind, n("dc_volts_v") > 0, n("ac_volts_v") > 0)
    };
    assert_eq!(cols(&dc), (Some("dc"), true, false));
    assert_eq!(cols(&ac), (Some("ac"), false, true));
    // the DC curve has the inferred DC charge, not the inferred AC one
    let dcc = query::charges::dc_curve(&k.engine, k.car, &query::Period::all(), None, None).unwrap().body;
    let ids: Vec<&str> = dcc.sessions.iter().map(|s| s.charge.as_str()).collect();
    assert_eq!(ids, [dc.id.to_string()]);
    // free Supercharging on the day: the inferred DC charge costs nothing, the inferred AC one its place's price
    let settings = query::fleet::car_settings(&k.engine, k.car).unwrap().body;
    let body = serde_json::json!({
        "version": settings.version,
        "free_supercharging": [{ "from_date": "2026-01-02", "to_date": "2026-01-02" }],
    });
    query::fleet::patch_settings(&k.engine, k.car, body.as_object().unwrap()).unwrap();
    let free = costs::price_now(&k.engine, &dc, &[], "UTC").unwrap();
    assert_eq!((free.amount, free.source.as_str()), (0.0, "free_supercharging"));
    let priced = costs::price_now(&k.engine, &ac, &curve(&ac, MIN, 7.0), "UTC").unwrap();
    assert_ne!(priced.source, "free_supercharging");
    assert!(priced.amount > 0.0, "{priced:?}");
}

#[test]
fn a_charge_curve_has_the_packs_volts_and_amps_from_the_logs_and_none_for_an_import() {
    let k = kit();
    // a logged DC charge: the battery's controller says 380 V and -150 A (negative while charging, as logged)
    let own = charge(&k, 20, ChargeKind::Dc, Some(19.0), None, false);
    put(&k, &own);
    let pts: Vec<ChargePoint> = curve(&own, 1000, 57.0)
        .into_iter()
        .map(|p| ChargePoint { voltage_v: Some(382.0), current_a: Some(149.0), ..p })
        .collect();
    k.db.write_points(k.car, Source::Live, own.start_ms, own.end_ms + 1, &pts).unwrap();
    let samples: Vec<Sample> = (own.start_ms..=own.end_ms)
        .step_by(1000)
        .map(|t_ms| Sample {
            t_ms,
            battery_voltage_v: Some(380.04),
            battery_current_a: Some(-150.04),
            ..Sample::default()
        })
        .collect();
    k.db.write_points::<Sample>(k.car, Source::Live, own.start_ms, own.end_ms + 1, &samples).unwrap();
    // an imported DC charge an hour later: TeslaMate keeps only the charger's volts and amps, no pack figures; the
    // car's logs have samples then too, which an import's curve must not borrow
    let mut imported = charge(&k, 20, ChargeKind::Dc, Some(19.0), None, false);
    (imported.start_ms, imported.end_ms) = (own.end_ms + H, own.end_ms + H + 20 * MIN);
    imported.id = timeline::charge_id(k.car, imported.start_ms);
    imported.source = Source::Teslamate;
    put(&k, &imported);
    let pts: Vec<ChargePoint> = curve(&imported, 5000, 57.0)
        .into_iter()
        .map(|p| ChargePoint { voltage_v: Some(395.0), current_a: Some(144.0), ..p })
        .collect();
    k.db.write_points(k.car, Source::Teslamate, imported.start_ms, imported.end_ms + 1, &pts).unwrap();
    let theirs: Vec<Sample> = (imported.start_ms..=imported.end_ms)
        .step_by(1000)
        .map(|t_ms| Sample {
            t_ms,
            battery_voltage_v: Some(377.0),
            battery_current_a: Some(-90.0),
            ..Sample::default()
        })
        .collect();
    k.db.write_points::<Sample>(k.car, Source::Live, imported.start_ms, imported.end_ms + 1, &theirs).unwrap();

    let cols = |ch: &Charge| {
        let cv = query::charges::curve(&k.engine, k.car, ch.id, &["power_kw", "volts_v", "amps_a", "dc_volts_v"], None)
            .unwrap()
            .body;
        let col = |f: &str| match &cv.values[f] {
            query::charges::Column::Numbers(v) => v.clone(),
            query::charges::Column::Words(_) => panic!("{f} is a column of words"),
        };
        (cv.t_ms.len(), col("volts_v"), col("amps_a"), col("dc_volts_v"))
    };
    let (n, volts, amps, dc) = cols(&own);
    assert!(n > 1000, "{n} points");
    // every point carries the pack's own figures, the current positive into the pack, never the charger's
    assert!(volts.iter().all(|v| *v == Some(380.0)), "{volts:?}");
    assert!(amps.iter().all(|a| *a == Some(150.0)), "{amps:?}");
    assert!(dc.iter().all(|v| *v == Some(382.0)));
    let (n, volts, amps, dc) = cols(&imported);
    assert!(n > 100, "{n} points");
    assert!(volts.iter().chain(&amps).all(Option::is_none), "{volts:?} {amps:?}");
    // the charger's volts stay where they belong
    assert!(dc.iter().all(|v| *v == Some(395.0)));
}
