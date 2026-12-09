//! Supercharger invoices in the engine: made-up sessions kept once, their PDFs sealed in the store, matched to the
//! right charge (a DC charge at the same time and place; never an AC one), the charge costing what the invoice says,
//! a typed cost winning over it, a rebuilt charge (a new id) matched again, an unmatched session listed. Made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::invoices::{Fee, Session};
use engine::{Engine, Options, query};
use model::{Charge, ChargeKind, Position, Source};
use serde_json::json;
use std::sync::Arc;

const T0: u64 = 1_800_000_000_000;
const MIN: u64 = 60_000;

struct Kit {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    v: Arc<vault::Vault>,
    engine: Engine,
    db: db::Db,
    car: u32,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let (db, engine) = open(&data, &v);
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
            created_ms: 0,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    Kit { _dir: dir, data, v, engine, db, car }
}

fn open(data: &std::path::Path, v: &Arc<vault::Vault>) -> (db::Db, Engine) {
    let db = db::Db::open(data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
    (db, engine)
}

fn charge(car: u32, id: u64, start: u64, end: u64, kind: ChargeKind, lat: f64) -> Charge {
    Charge {
        id,
        car,
        start_ms: start,
        end_ms: end,
        position: Some(Position { lat, lon: 7.0, ..Position::default() }),
        place: None,
        address: None,
        kind: Some(kind),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(30.0),
        energy_used_kwh: None,
        start_soc: Some(20.0),
        end_soc: Some(70.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: Some(if kind == ChargeKind::Dc { 150.0 } else { 11.0 }),
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        energy_spans: None,
        source: Source::Live,
        inputs: Default::default(),
        rules_version: 0,
    }
}

fn session(key: &str, car: Option<u32>, start: u64, end: u64, total: f64) -> Session {
    Session {
        key: key.into(),
        source: "tesla".into(),
        account: "ta1".into(),
        vehicle: Some("tv1".into()),
        car,
        invoice_id: Some(format!("made-up-{key}")),
        invoice_name: Some("MADE-UP.pdf".into()),
        site: Some("Made-up Supercharger".into()),
        lat: None,
        lon: None,
        country_code: Some("US".into()),
        start_ms: start,
        end_ms: end,
        total: Some(total),
        currency: Some("USD".into()),
        kwh_billed: Some(31.5),
        minutes_billed: None,
        fees: vec![
            Fee {
                kind: "charging".into(),
                amount: total - 2.0,
                rate: Some(0.4),
                usage: Some(31.5),
                unit: Some("kwh".into()),
            },
            Fee { kind: "idle".into(), amount: 2.0, rate: Some(1.0), usage: Some(2.0), unit: Some("min".into()) },
        ],
        first_seen_ms: 0,
        updated_ms: 0,
        pdf: false,
        pdf_bytes: 0,
    }
}

fn cost_of(k: &Kit, id: u64) -> Option<(f64, String, String)> {
    let d = query::charges::charge(&k.engine, k.car, id).unwrap();
    d.charge.cost.map(|c| (c.amount, c.currency, c.source))
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

#[test]
fn an_invoice_prices_its_dc_charge_and_a_typed_cost_wins() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    let (dc, ac) = (
        charge(k.car, 11, T0, T0 + 30 * MIN, ChargeKind::Dc, 45.0),
        charge(k.car, 12, T0 + 120 * MIN, T0 + 300 * MIN, ChargeKind::Ac, 45.0),
    );
    k.db.replace_window::<Charge>(k.car, T0 - 3_600_000, T0 + 86_400_000, &[dc.clone(), ac.clone()]).unwrap();
    // Tesla's session starts a little after the car's charge and ends when the cable is unlatched
    let s = session("tesla-1", Some(k.car), T0 + 2 * MIN, T0 + 36 * MIN, 14.6);
    // one at the time of the AC charge (no DC charge then): listed, not matched
    let lonely = session("tesla-2", Some(k.car), T0 + 150 * MIN, T0 + 160 * MIN, 5.0);
    let up = k.engine.invoice_upsert(&[s.clone(), lonely.clone(), s.clone()]).unwrap();
    assert_eq!((up.new, up.changed, up.same), (2, 0, 1));
    assert_eq!(
        k.engine.invoice_upsert(std::slice::from_ref(&s)).unwrap().same,
        1,
        "the same session again is one session"
    );

    assert_eq!(cost_of(&k, 11), Some((14.6, "USD".into(), "tesla_invoice".into())));
    assert_ne!(cost_of(&k, 12).map(|c| c.2), Some("tesla_invoice".into()), "an AC charge is never an invoice's");
    let d = query::charges::charge(&k.engine, k.car, 11).unwrap();
    assert_eq!(d.invoices.len(), 1);
    assert!(d.invoices[0].applied && !d.invoices[0].pdf);
    assert_eq!(d.cost_breakdown.mode.as_deref(), Some("tesla_invoice"));
    assert_eq!(d.cost_breakdown.parts.len(), 2);
    assert_eq!(d.invoices[0].idle_fee, Some(2.0));

    let listed = k.engine.invoices(None, 0, u64::MAX).unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed.iter().find(|l| l.session.key == "tesla-1").unwrap().charge, Some(11));
    assert_eq!(listed.iter().find(|l| l.session.key == "tesla-2").unwrap().charge, None);

    // a typed cost wins; taken off, the invoice is back
    engine::costs::set_manual(&k.engine, k.car, 11, engine::costs::Mode::Total, 9.99, "EUR", false).unwrap();
    assert_eq!(cost_of(&k, 11), Some((9.99, "EUR".into(), "manual".into())));
    let d = query::charges::charge(&k.engine, k.car, 11).unwrap();
    assert!(!d.invoices[0].applied, "the invoice is shown, its cost not used");
    assert!(engine::costs::clear_manual(&k.engine, k.car, 11).unwrap());
    assert_eq!(cost_of(&k, 11).map(|c| c.2), Some("tesla_invoice".into()));
}

#[test]
fn one_visit_read_by_the_tesla_api_and_teslafi_costs_once() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    let dc = charge(k.car, 11, T0, T0 + 30 * MIN, ChargeKind::Dc, 45.0);
    k.db.replace_window::<Charge>(k.car, T0 - 3_600_000, T0 + 86_400_000, std::slice::from_ref(&dc)).unwrap();
    // the same 20.00 visit as Tesla's charging history has it and as TeslaFi's charge log has it
    let tesla = session("tesla-1", Some(k.car), T0 + 2 * MIN, T0 + 36 * MIN, 20.0);
    let teslafi = Session {
        source: "teslafi".into(),
        invoice_id: None,
        invoice_name: None,
        ..session("teslafi-77", Some(k.car), T0 + MIN, T0 + 31 * MIN, 20.0)
    };
    k.engine.invoice_upsert(&[teslafi.clone(), tesla.clone()]).unwrap();
    assert_eq!(cost_of(&k, 11), Some((20.0, "USD".into(), "tesla_invoice".into())));
    let d = query::charges::charge(&k.engine, k.car, 11).unwrap();
    assert_eq!(d.cost_breakdown.total, Some(20.0));
    assert_eq!(d.cost_breakdown.parts.len(), 2, "the fees of the session that counts");
    let applied: Vec<(&str, bool)> = d.invoices.iter().map(|i| (i.id.as_str(), i.applied)).collect();
    assert_eq!(applied, vec![("teslafi-77", false), ("tesla-1", true)], "both shown, one used");
    // both stay listed with the charge
    let listed = k.engine.invoices(None, 0, u64::MAX).unwrap();
    assert!(listed.iter().all(|l| l.charge == Some(11)));
    // TeslaFi's alone is the charge's cost
    let alone = kit();
    alone.engine.start().unwrap();
    let dc = charge(alone.car, 11, T0, T0 + 30 * MIN, ChargeKind::Dc, 45.0);
    alone.db.replace_window::<Charge>(alone.car, T0 - 3_600_000, T0 + 86_400_000, &[dc]).unwrap();
    alone.engine.invoice_upsert(&[Session { car: Some(alone.car), ..teslafi }]).unwrap();
    assert_eq!(cost_of(&alone, 11), Some((20.0, "USD".into(), "teslafi".into())));
}

#[test]
fn a_rebuilt_charge_is_matched_again_and_a_far_one_is_not() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    k.db.replace_window::<Charge>(
        k.car,
        T0 - 3_600_000,
        T0 + 86_400_000,
        &[charge(k.car, 21, T0, T0 + 30 * MIN, ChargeKind::Dc, 45.0)],
    )
    .unwrap();
    let mut s = session("tesla-7", Some(k.car), T0, T0 + 30 * MIN, 10.0);
    k.engine.invoice_upsert(std::slice::from_ref(&s)).unwrap();
    assert_eq!(cost_of(&k, 21).map(|c| c.2), Some("tesla_invoice".into()));
    // a rebuild gives the charge a new id (a late log moved its start): the invoice follows it
    k.db.replace_window::<Charge>(
        k.car,
        T0 - 3_600_000,
        T0 + 86_400_000,
        &[charge(k.car, 22, T0 - MIN, T0 + 30 * MIN, ChargeKind::Dc, 45.0)],
    )
    .unwrap();
    assert_eq!(cost_of(&k, 22), Some((10.0, "USD".into(), "tesla_invoice".into())));
    // a session known to be a kilometre away is another charger
    s.lat = Some(45.01);
    s.lon = Some(7.0);
    let up = k.engine.invoice_upsert(&[s]).unwrap();
    assert_eq!(up.changed, 1);
    assert_ne!(cost_of(&k, 22).map(|c| c.2), Some("tesla_invoice".into()));
}

#[test]
fn pdfs_are_kept_sealed_once_and_survive_a_restart() {
    let k = kit();
    let s = session("tesla-9", None, T0, T0 + 30 * MIN, 10.0);
    k.engine.invoice_upsert(&[s]).unwrap();
    assert_eq!(k.engine.invoice_pdfs_wanted("tesla", "ta1").unwrap().len(), 1);
    assert!(!k.engine.invoice_put_pdf("tesla-9", b"<html>not a pdf</html>").unwrap());
    assert!(!k.engine.invoice_put_pdf("tesla-404", b"%PDF-1.4 made up").unwrap(), "no such session");
    let pdf = b"%PDF-1.4\n% a made-up invoice\n".to_vec();
    assert!(k.engine.invoice_put_pdf("tesla-9", &pdf).unwrap());
    assert!(k.engine.invoice_pdfs_wanted("tesla", "ta1").unwrap().is_empty());
    // nothing on disk holds the PDF in the clear
    let mut plain = false;
    for e in walk(&k.data) {
        if std::fs::read(&e).unwrap().windows(17).any(|w| w == b"a made-up invoice") {
            plain = true;
        }
    }
    assert!(!plain, "the PDF is sealed");
    // reading the session again keeps what is known of its PDF
    k.engine.invoice_upsert(&[session("tesla-9", None, T0, T0 + 30 * MIN, 10.0)]).unwrap();
    drop(k.engine);
    let (_db, again) = open(&k.data, &k.v);
    assert_eq!(again.invoice_pdf("tesla-9").unwrap(), Some(pdf));
    let all = again.invoice_sessions().unwrap();
    assert!(all["tesla-9"].pdf);
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn j<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap()
}

fn listed_charge(k: &Kit, key: &str) -> (Option<u64>, bool) {
    let l = k.engine.invoices(None, 0, u64::MAX).unwrap();
    let l = l.iter().find(|l| l.session.key == key).unwrap();
    (l.charge, l.hidden)
}

/// The charges list's row of a charge: `(cost, cost source, price per kWh, its basis)`.
fn list_row(k: &Kit, id: u64) -> (serde_json::Value, serde_json::Value, serde_json::Value, serde_json::Value) {
    let page =
        j(&query::charges::car_charges(&k.engine, k.car, &Default::default(), &query::Paging::default()).unwrap());
    let rows = page["items"].as_array().unwrap();
    let r = rows
        .iter()
        .find(|r| r["id"].as_str().and_then(|s| s.parse::<u64>().ok()) == Some(id))
        .unwrap_or_else(|| panic!("{id} listed: {page}"));
    (
        r["cost"]["amount"].clone(),
        r["cost"]["source"].clone(),
        r["price_per_kwh"]["value"].clone(),
        r["price_per_kwh"]["basis"].clone(),
    )
}

fn listed_ids(k: &Kit) -> Vec<String> {
    let page =
        j(&query::charges::car_charges(&k.engine, k.car, &Default::default(), &query::Paging::default()).unwrap());
    page["items"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect()
}

fn state(car: u32, id: u64, source: Source, a: u64, b: u64) -> db::StateRow {
    db::StateRow {
        id,
        span: model::StateSpan {
            car,
            state: model::State::Online,
            start_ms: a,
            end_ms: b,
            buses: Vec::new(),
            source,
            inputs: model::Inputs::NONE,
        },
    }
}

#[test]
fn the_row_the_lists_show_has_the_invoice_live_or_imported() {
    let rt = rt();
    // (a day gone by: Statistics end now)
    let t0 = 1_767_297_600_000; // 2026-01-01T20:00:00Z
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    let day = 86_400_000;
    let tm = Source::Teslamate;
    // a TeslaMate import of the days before, and live data from 19:00 on the day of the visit
    let live = charge(k.car, timeline::drive_id(k.car, t0), t0, t0 + 25 * MIN, ChargeKind::Dc, 45.0);
    // the import's row of the same visit, a little longer (it had the cable time): it overlaps the session more
    let imported = Charge {
        id: engine::importer::imported_id_of(tm, k.car, 100),
        start_ms: t0 - MIN,
        end_ms: t0 + 27 * MIN,
        source: tm,
        ..charge(k.car, 0, 0, 0, ChargeKind::Dc, 45.0)
    };
    let older = Charge {
        id: engine::importer::imported_id_of(tm, k.car, 1),
        start_ms: t0 - 3 * day,
        end_ms: t0 - 3 * day + 60 * MIN,
        source: tm,
        ..charge(k.car, 0, 0, 0, ChargeKind::Ac, 45.0)
    };
    k.db.upsert(k.car, &[live.clone(), imported.clone(), older]).unwrap();
    k.db.upsert(
        k.car,
        &[
            state(k.car, engine::importer::imported_id_of(tm, k.car, 1), tm, t0 - 5 * day, t0 + 3 * 3_600_000),
            state(k.car, timeline::drive_id(k.car, t0 - 60 * MIN), Source::Live, t0 - 60 * MIN, t0 + 3 * 3_600_000),
        ],
    )
    .unwrap();
    assert!(listed_ids(&k).contains(&live.id.to_string()) && !listed_ids(&k).contains(&imported.id.to_string()));
    let s = session("tesla-5", Some(k.car), t0 + MIN, t0 + 26 * MIN, 14.6);
    k.engine.invoice_upsert(&[s]).unwrap();

    // the live row, the one shown, has the invoice: in the list, its page, the stats and Statistics
    assert_eq!(listed_charge(&k, "tesla-5"), (Some(live.id), false));
    assert_eq!(list_row(&k, live.id), (json!(14.6), json!("tesla_invoice"), json!(0.4), json!("billed")));
    assert_eq!(cost_of(&k, live.id), Some((14.6, "USD".into(), "tesla_invoice".into())));
    let d = query::charges::charge(&k.engine, k.car, live.id).unwrap();
    assert_eq!((d.invoices.len(), d.invoices[0].applied, d.invoices[0].share), (1, true, 1.0));
    let stats = j(&query::charges::car_charging_stats(&k.engine, k.car, &Default::default()).unwrap());
    assert_eq!(stats["supercharger_cost"], json!([{ "currency": "USD", "amount": 14.6 }]), "{stats}");
    assert_eq!(stats["price_per_kwh"]["dc"][0]["value"], json!(0.4635), "the cost over the kWh billed: {stats}");
    let places =
        j(&query::charges::charging_places(&k.engine, &[k.car], &Default::default(), None, &query::Paging::default())
            .unwrap());
    let here = places["items"].as_array().unwrap().iter().find(|p| p["cost_by_currency"] != json!([])).unwrap();
    assert_eq!(here["price_per_kwh"], json!(0.4635), "{places}");
    let d0 = t0 / day * day;
    let p = query::Period::new(Some(d0), Some(d0 + day));
    let st = j(&query::reports::car_statistics(&k.engine, k.car, "day", &p, &query::Paging::default()).unwrap());
    assert_eq!(st["items"][0]["price_per_kwh"], json!([{ "currency": "USD", "value": 0.4635 }]), "{st}");

    // the overlap flipped to the import: its row is shown, and has the invoice
    let o = j(&query::system::overlaps(&k.engine, k.car, &query::Paging::default()).unwrap());
    let span = o["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == "live" && o["start_ms"].as_u64().unwrap() <= t0)
        .unwrap_or_else(|| panic!("an overlap: {o}"))["id"]
        .as_str()
        .unwrap()
        .to_string();
    query::system::set_overlap(&k.engine, k.car, &span, "import:teslamate", None).unwrap();
    assert!(listed_ids(&k).contains(&imported.id.to_string()));
    assert_eq!(listed_charge(&k, "tesla-5"), (Some(imported.id), false));
    assert_eq!(list_row(&k, imported.id), (json!(14.6), json!("tesla_invoice"), json!(0.4), json!("billed")));
    let stats = j(&query::charges::car_charging_stats(&k.engine, k.car, &Default::default()).unwrap());
    assert_eq!(stats["supercharger_cost"], json!([{ "currency": "USD", "amount": 14.6 }]), "{stats}");
}

#[test]
fn a_charge_split_in_two_rows_shares_its_invoice_by_energy() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    let a = Charge { energy_added_kwh: Some(10.0), ..charge(k.car, 31, T0, T0 + 12 * MIN, ChargeKind::Dc, 45.0) };
    let b = Charge {
        energy_added_kwh: Some(20.0),
        ..charge(k.car, 32, T0 + 14 * MIN, T0 + 30 * MIN, ChargeKind::Dc, 45.0)
    };
    // the next visit, an hour on, is another charge
    let next = charge(k.car, 33, T0 + 90 * MIN, T0 + 120 * MIN, ChargeKind::Dc, 45.0);
    k.db.replace_window::<Charge>(k.car, T0 - 3_600_000, T0 + 86_400_000, &[a, b, next]).unwrap();
    k.engine.invoice_upsert(&[session("tesla-8", Some(k.car), T0, T0 + 31 * MIN, 15.0)]).unwrap();
    assert_eq!(cost_of(&k, 31), Some((5.0, "USD".into(), "tesla_invoice".into())));
    assert_eq!(cost_of(&k, 32), Some((10.0, "USD".into(), "tesla_invoice".into())));
    assert_ne!(cost_of(&k, 33).map(|c| c.2), Some("tesla_invoice".into()));
    let d = query::charges::charge(&k.engine, k.car, 32).unwrap();
    assert_eq!(d.invoices[0].share, 0.6667);
    assert_eq!(d.invoices[0].total, Some(15.0), "the invoice as it is");
    assert_eq!(d.cost_breakdown.total, Some(10.0));
    // the parts are priced at the invoice's rate
    assert_eq!(list_row(&k, 31).2, json!(0.4127));
}

#[test]
fn a_short_stop_of_no_kind_inside_the_session_is_its_charge() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    // four minutes at 6 kW, no kind said: too little to tell DC, but it lies inside the session
    let short = Charge {
        kind: None,
        power_max_kw: Some(6.0),
        energy_added_kwh: Some(0.4),
        ..charge(k.car, 41, T0 + MIN, T0 + 5 * MIN, ChargeKind::Dc, 45.0)
    };
    // a long AC charge of no kind at home later is never a Supercharger's
    let home = Charge {
        kind: None,
        power_max_kw: Some(7.0),
        ..charge(k.car, 42, T0 + 600 * MIN, T0 + 780 * MIN, ChargeKind::Ac, 45.0)
    };
    k.db.replace_window::<Charge>(k.car, T0 - 3_600_000, T0 + 86_400_000, &[short, home]).unwrap();
    let tiny = Session { kwh_billed: Some(1.0), ..session("tesla-3", Some(k.car), T0, T0 + 6 * MIN, 2.4) };
    let at_home = session("tesla-4", Some(k.car), T0 + 650 * MIN, T0 + 660 * MIN, 3.0);
    k.engine.invoice_upsert(&[tiny, at_home]).unwrap();
    assert_eq!(cost_of(&k, 41), Some((2.4, "USD".into(), "tesla_invoice".into())));
    assert_eq!(listed_charge(&k, "tesla-3"), (Some(41), false));
    assert_eq!(listed_charge(&k, "tesla-4"), (None, false));
}

/// Made-up sessions of each shape: by the minute (with and without the kWh billed), free, TeslaFi's cost (no rate),
/// on a charge with no energy.
#[test]
fn every_shape_of_invoice_gives_a_cost_and_a_price_where_it_can() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    let h = 3_600_000;
    let rows: Vec<Charge> = (0..5u64)
        .map(|i| charge(k.car, 51 + i, T0 + i * h, T0 + i * h + 30 * MIN, ChargeKind::Dc, 45.0))
        .map(|c| if c.id == 55 { Charge { energy_added_kwh: None, ..c } } else { c })
        .collect();
    k.db.replace_window::<Charge>(k.car, T0 - h, T0 + 86_400_000, &rows).unwrap();
    let at = |i: u64, key: &str| session(key, Some(k.car), T0 + i * h, T0 + i * h + 30 * MIN, 0.0);
    let by_minute = |kwh: Option<f64>, key: &str, i: u64| Session {
        total: Some(6.0),
        kwh_billed: kwh,
        minutes_billed: Some(30.0),
        fees: vec![Fee {
            kind: "charging".into(),
            amount: 6.0,
            rate: Some(0.2),
            usage: Some(30.0),
            unit: Some("min".into()),
        }],
        ..at(i, key)
    };
    let free = Session {
        total: Some(0.0),
        kwh_billed: Some(20.0),
        fees: vec![Fee {
            kind: "charging".into(),
            amount: 0.0,
            rate: Some(0.4),
            usage: Some(20.0),
            unit: Some("kwh".into()),
        }],
        ..at(2, "tesla-c")
    };
    let teslafi = Session {
        source: "teslafi".into(),
        total: Some(9.0),
        kwh_billed: None,
        fees: vec![Fee {
            kind: "charging".into(),
            amount: 9.0,
            rate: None,
            usage: Some(30.0),
            unit: Some("kwh".into()),
        }],
        ..at(3, "teslafi-d")
    };
    let no_energy = session("tesla-e", Some(k.car), T0 + 4 * h, T0 + 4 * h + 30 * MIN, 14.6);
    k.engine
        .invoice_upsert(&[by_minute(None, "tesla-a", 0), by_minute(Some(25.0), "tesla-b", 1), free, teslafi, no_energy])
        .unwrap();
    // by the minute, no kWh billed: worked out over the energy added
    assert_eq!(list_row(&k, 51), (json!(6.0), json!("tesla_invoice"), json!(0.2), json!("pack")));
    // by the minute with the kWh billed: the total over them
    assert_eq!(list_row(&k, 52), (json!(6.0), json!("tesla_invoice"), json!(0.24), json!("billed_total")));
    // free: a cost of nothing, at nothing a kWh
    assert_eq!(list_row(&k, 53), (json!(0.0), json!("tesla_invoice"), json!(0.0), json!("billed")));
    // TeslaFi's cost: over the energy added
    assert_eq!(list_row(&k, 54), (json!(9.0), json!("teslafi"), json!(0.3), json!("pack")));
    // a charge with no energy still has the invoice's rate
    assert_eq!(list_row(&k, 55), (json!(14.6), json!("tesla_invoice"), json!(0.4), json!("billed")));
    let stats = j(&query::charges::car_charging_stats(&k.engine, k.car, &Default::default()).unwrap());
    assert_eq!(stats["supercharger_cost"], json!([{ "currency": "USD", "amount": 35.6 }]), "{stats}");
}

#[test]
fn the_price_per_kwh_billed_is_the_rate_the_invoice_prints() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    k.db.replace_window::<Charge>(
        k.car,
        T0 - 3_600_000,
        T0 + 86_400_000,
        &[charge(k.car, 71, T0, T0 + 30 * MIN, ChargeKind::Dc, 45.0)],
    )
    .unwrap();
    // made up: 0.31 a kWh times 41.83 kWh, the fee rounded to the cent (12.97, not 12.9673)
    let s = Session {
        total: Some(12.97),
        kwh_billed: Some(41.83),
        fees: vec![Fee {
            kind: "charging".into(),
            amount: 12.97,
            rate: Some(0.31),
            usage: Some(41.83),
            unit: Some("kwh".into()),
        }],
        ..session("tesla-71", Some(k.car), T0, T0 + 30 * MIN, 0.0)
    };
    k.engine.invoice_upsert(&[s]).unwrap();
    assert_eq!(list_row(&k, 71), (json!(12.97), json!("tesla_invoice"), json!(0.31), json!("billed")));
}

#[test]
fn a_part_that_added_nothing_takes_none_of_the_invoice() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    let charged = charge(k.car, 81, T0 + 2 * MIN, T0 + 35 * MIN, ChargeKind::Dc, 45.0);
    // a stop of no kind inside the session that added nothing
    let nothing = Charge {
        kind: None,
        power_max_kw: Some(0.0),
        energy_added_kwh: Some(0.0),
        start_soc: Some(70.0),
        end_soc: Some(70.0),
        ..charge(k.car, 82, T0 + 36 * MIN, T0 + 39 * MIN, ChargeKind::Dc, 45.0)
    };
    k.db.replace_window::<Charge>(k.car, T0 - 3_600_000, T0 + 86_400_000, &[charged, nothing]).unwrap();
    k.engine.invoice_upsert(&[session("tesla-81", Some(k.car), T0, T0 + 40 * MIN, 12.0)]).unwrap();
    assert_eq!(cost_of(&k, 81), Some((12.0, "USD".into(), "tesla_invoice".into())));
    assert_ne!(cost_of(&k, 82).map(|c| c.2), Some("tesla_invoice".into()));
}

#[test]
fn local_times_are_put_in_the_zone_of_the_site_the_car_charged_at() {
    use tesla::Sink as _;
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    // a car whose zone is worked out (it started at UTC and the owner set none)
    let mut car = k.db.car(k.car).unwrap().unwrap();
    car.time_zone_typed = Some(false);
    k.db.update_car(car).unwrap();
    // made up: a charge at 15:00Z at a place in America/New_York (UTC-5 in January)
    let at = Charge {
        position: Some(Position { lat: 40.44, lon: -80.0, ..Position::default() }),
        ..charge(k.car, 91, T0 + 7 * 3_600_000, T0 + 7 * 3_600_000 + 30 * MIN, ChargeKind::Dc, 45.0)
    };
    k.db.replace_window::<Charge>(k.car, T0 - 3_600_000, T0 + 86_400_000, &[at]).unwrap();
    // Tesla gave the times with no offset: 10:00 there
    let rec = json!({"sessionId": 91, "siteLocationName": "Made-up Supercharger", "countryCode": "US",
        "chargeStartDateTime": "2027-01-15T10:00:00", "chargeStopDateTime": "2027-01-15T10:28:00",
        "fees": [{"feeType": "CHARGING", "currencyCode": "USD", "rateBase": 0.4, "usageBase": 20,
            "totalDue": 8.0, "netDue": 8.0, "uom": "kwh"}]});
    let session = tesla::invoices::session(&rec).unwrap();
    assert!(session.local_times);
    let found = tesla::invoices::Found {
        key: "tesla-91".into(),
        account: "ta1".into(),
        vehicle: None,
        car: Some(k.car),
        session,
    };
    engine::TeslaSink::new(k.engine.clone()).invoices(&[found]).unwrap();
    let l = k.engine.invoices(None, 0, u64::MAX).unwrap();
    assert_eq!(l[0].session.start_ms, T0 + 7 * 3_600_000, "10:00 in New York is 15:00Z");
    assert_eq!(l[0].charge, Some(91));
    assert_eq!(cost_of(&k, 91), Some((8.0, "USD".into(), "tesla_invoice".into())));
}
