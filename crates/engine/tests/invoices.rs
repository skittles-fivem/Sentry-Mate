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
        pdf_read: 0,
        taxed: None,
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
fn a_failed_stops_invoice_stays_with_it_and_not_the_next_stalls_charge() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    // a stall that failed after three minutes, the next one tried three minutes later; far on, a lone charge
    let failed = Charge { energy_added_kwh: Some(1.5), ..charge(k.car, 35, T0, T0 + 3 * MIN, ChargeKind::Dc, 45.0) };
    let next = charge(k.car, 36, T0 + 6 * MIN, T0 + 40 * MIN, ChargeKind::Dc, 45.0);
    let lone = charge(k.car, 37, T0 + 300 * MIN, T0 + 330 * MIN, ChargeKind::Dc, 45.0);
    k.db.replace_window::<Charge>(k.car, T0 - 3_600_000, T0 + 86_400_000, &[failed, next, lone]).unwrap();
    k.engine
        .invoice_upsert(&[
            session("tesla-35", Some(k.car), T0, T0 + 3 * MIN, 2.8),
            session("tesla-36", Some(k.car), T0 + 6 * MIN, T0 + 40 * MIN, 18.0),
            // (a clock some minutes off: the slack still finds its charge)
            session("tesla-37", Some(k.car), T0 + 334 * MIN, T0 + 360 * MIN, 9.0),
        ])
        .unwrap();
    for (id, key, total) in [(35, "tesla-35", 2.8), (36, "tesla-36", 18.0), (37, "tesla-37", 9.0)] {
        assert_eq!(listed_charge(&k, key), (Some(id), false), "{key}");
        assert_eq!(cost_of(&k, id), Some((total, "USD".into(), "tesla_invoice".into())), "{key}");
    }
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

/// A made-up invoice PDF: a plain font, its rows drawn as text, the amount right of each label.
fn invoice_pdf(subtotal: &str, tax: &str, total: &str) -> Vec<u8> {
    let c = format!(
        "BT /F1 10 Tf 1 0 0 -1 435 454 Tm (Subtotal) Tj 250 0 Td ({subtotal}) Tj ET\n\
         BT /F1 10 Tf 1 0 0 -1 435 474 Tm (Total Tax) Tj 250 0 Td ({tax}) Tj ET\n\
         BT /F1 10 Tf 1 0 0 -1 435 494 Tm (Total Amount \\(USD\\)) Tj 250 0 Td ({total}) Tj ET\n"
    );
    let mut out =
        b"%PDF-1.4\n1 0 obj\n<< /Type /Page /Resources << /Font << /F1 2 0 R >> >> /Contents 3 0 R >>\nendobj\n\
        2 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n"
            .to_vec();
    out.extend_from_slice(
        format!("3 0 obj\n<< /Length {} >>\nstream\n{c}\nendstream\nendobj\n%%EOF\n", c.len()).as_bytes(),
    );
    out
}

/// The charge page's cost: `(amount, before tax, tax, tax note)`, and its price per kWh and basis.
fn taxed_view(k: &Kit, id: u64) -> (serde_json::Value, serde_json::Value) {
    let d = j(&query::charges::charge(&k.engine, k.car, id).unwrap());
    let c = &d["cost"];
    (
        json!([c["amount"], c["before_tax"], c["tax"], c["tax_note"]]),
        json!([d["price_per_kwh"]["value"], d["price_per_kwh"]["basis"]]),
    )
}

#[test]
fn the_cost_is_what_the_invoice_billed_with_its_tax() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    k.db.replace_window::<Charge>(
        k.car,
        T0 - 3_600_000,
        T0 + 86_400_000,
        &[charge(k.car, 101, T0, T0 + 30 * MIN, ChargeKind::Dc, 45.0)],
    )
    .unwrap();
    // made up: 12.60 of charging (31.5 kWh at 0.40) and 2.00 idle, 0.88 tax on the invoice
    let s = session("tesla-101", Some(k.car), T0, T0 + 30 * MIN, 14.6);
    k.engine.invoice_upsert(std::slice::from_ref(&s)).unwrap();
    // no PDF yet: the history's figure, said to be before tax
    assert_eq!(taxed_view(&k, 101).0, json!([14.6, null, null, "no_pdf"]));
    assert!(k.engine.invoice_put_pdf("tesla-101", &invoice_pdf("14.60", "0.88", "15.48")).unwrap());
    // the charge page: the total with tax, its parts, the price per kWh with the tax (12.60 x 15.48 / 14.60 / 31.5)
    assert_eq!(taxed_view(&k, 101), (json!([15.48, 14.6, 0.88, null]), json!([0.4241, "billed_with_tax"])));
    let d = query::charges::charge(&k.engine, k.car, 101).unwrap();
    let parts: Vec<(String, f64)> =
        d.cost_breakdown.parts.iter().map(|p| (p.rate.clone().unwrap_or_default(), p.cost)).collect();
    assert_eq!(parts, vec![("Charging".into(), 12.6), ("Idle fee".into(), 2.0), ("Tax".into(), 0.88)]);
    assert_eq!(d.cost_breakdown.total, Some(15.48));
    let i = &d.invoices[0];
    assert_eq!((i.total, i.before_tax, i.tax, i.tax_note), (Some(15.48), Some(14.6), Some(0.88), None));
    // the list, the stats
    assert_eq!(list_row(&k, 101), (json!(15.48), json!("tesla_invoice"), json!(0.4241), json!("billed_with_tax")));
    let stats = j(&query::charges::car_charging_stats(&k.engine, k.car, &Default::default()).unwrap());
    assert_eq!(stats["supercharger_cost"], json!([{ "currency": "USD", "amount": 15.48 }]), "{stats}");

    // the daily read of the history (no tax in it) keeps the tax the PDF gave
    k.engine.invoice_upsert(&[Session { site: Some("Made-up Supercharger 2".into()), ..s.clone() }]).unwrap();
    assert_eq!(taxed_view(&k, 101).0, json!([15.48, 14.6, 0.88, null]));
    // fees that changed since are no longer what the PDF's subtotal is: the history's figure, before tax
    let more = Session { total: Some(16.0), ..s.clone() };
    k.engine.invoice_upsert(&[more]).unwrap();
    assert_eq!(taxed_view(&k, 101).0, json!([16.0, null, null, "unreadable"]));
}

/// Tesla's history names the invoice of an old session no more: its PDF, its tax and its cost stay.
#[test]
fn a_session_read_again_without_its_invoice_keeps_its_pdf_and_tax() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    k.db.replace_window::<Charge>(
        k.car,
        T0 - 3_600_000,
        T0 + 86_400_000,
        &[charge(k.car, 211, T0, T0 + 30 * MIN, ChargeKind::Dc, 45.0)],
    )
    .unwrap();
    let s = session("tesla-211", Some(k.car), T0, T0 + 30 * MIN, 14.6);
    k.engine.invoice_upsert(std::slice::from_ref(&s)).unwrap();
    let pdf = invoice_pdf("14.60", "0.88", "15.48");
    assert!(k.engine.invoice_put_pdf("tesla-211", &pdf).unwrap());
    let bare = Session { invoice_id: None, invoice_name: None, ..s.clone() };
    assert_eq!(k.engine.invoice_upsert(std::slice::from_ref(&bare)).unwrap().same, 1);
    // ... also when something else of it changed
    let moved = Session { site: Some("Made-up Supercharger 2".into()), ..bare.clone() };
    assert_eq!(k.engine.invoice_upsert(std::slice::from_ref(&moved)).unwrap().changed, 1);
    let kept = k.engine.invoice_sessions().unwrap()["tesla-211"].clone();
    assert_eq!((kept.pdf, kept.pdf_bytes, kept.invoice_id), (true, pdf.len() as u64, s.invoice_id.clone()));
    assert_eq!(kept.site, moved.site);
    assert_eq!(taxed_view(&k, 211).0, json!([15.48, 14.6, 0.88, null]));
    assert!(k.engine.invoice_pdfs_wanted("tesla", "ta1").unwrap().is_empty());

    // as an older server left it, the PDF let go: taken back when the session is read again
    let mut all: serde_json::Value =
        serde_json::from_slice(&k.db.kv().get("invoices", "sessions").unwrap().unwrap()).unwrap();
    let one = all["tesla-211"].as_object_mut().unwrap();
    for field in ["invoice_id", "invoice_name", "pdf", "pdf_bytes", "pdf_read", "taxed"] {
        one.remove(field);
    }
    k.db.kv().put("invoices", "sessions", &serde_json::to_vec(&all).unwrap()).unwrap();
    k.engine.invoice_upsert(std::slice::from_ref(&moved)).unwrap();
    let kept = k.engine.invoice_sessions().unwrap()["tesla-211"].clone();
    assert_eq!((kept.pdf, kept.pdf_bytes), (true, pdf.len() as u64));
    assert_eq!(taxed_view(&k, 211).0, json!([15.48, 14.6, 0.88, null]));
}

/// Another invoice for a session: the new PDF is asked for, and until it comes the cost keeps the tax known.
#[test]
fn a_session_with_another_invoice_keeps_its_tax_until_the_new_pdf_comes() {
    let k = kit();
    let s = session("tesla-221", None, T0, T0 + 30 * MIN, 14.6);
    k.engine.invoice_upsert(std::slice::from_ref(&s)).unwrap();
    assert!(k.engine.invoice_put_pdf("tesla-221", &invoice_pdf("14.60", "0.88", "15.48")).unwrap());
    k.engine.invoice_upsert(&[Session { invoice_id: Some("made-up-other".into()), ..s }]).unwrap();
    let wanted = k.engine.invoice_pdfs_wanted("tesla", "ta1").unwrap();
    assert_eq!(wanted, vec![("tesla-221".to_string(), "made-up-other".to_string(), Some("tv1".to_string()))]);
    let total = || k.engine.invoice_sessions().unwrap()["tesla-221"].billed_total();
    assert_eq!(total(), Some(15.48));
    assert!(k.engine.invoice_put_pdf("tesla-221", &invoice_pdf("14.60", "1.00", "15.60")).unwrap());
    assert_eq!(total(), Some(15.6));
    assert!(k.engine.invoice_pdfs_wanted("tesla", "ta1").unwrap().is_empty());
}

#[test]
fn an_unreadable_invoice_keeps_the_cost_before_tax() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    k.db.replace_window::<Charge>(
        k.car,
        T0 - 3_600_000,
        T0 + 86_400_000,
        &[
            charge(k.car, 111, T0, T0 + 30 * MIN, ChargeKind::Dc, 45.0),
            charge(k.car, 112, T0 + 86_000_000, T0 + 86_000_000 + 30 * MIN, ChargeKind::Dc, 45.0),
        ],
    )
    .unwrap();
    k.engine
        .invoice_upsert(&[
            session("tesla-111", Some(k.car), T0, T0 + 30 * MIN, 14.6),
            session("tesla-112", Some(k.car), T0 + 86_000_000, T0 + 86_000_000 + 30 * MIN, 14.6),
        ])
        .unwrap();
    // a PDF with no amounts in it, and one whose subtotal is not the history's
    assert!(k.engine.invoice_put_pdf("tesla-111", b"%PDF-1.4\n%made up, nothing to read\n").unwrap());
    assert!(k.engine.invoice_put_pdf("tesla-112", &invoice_pdf("20.00", "1.00", "21.00")).unwrap());
    for id in [111, 112] {
        assert_eq!(taxed_view(&k, id), (json!([14.6, null, null, "unreadable"]), json!([0.4, "billed"])));
    }
}

#[test]
fn a_split_charge_shares_the_tax_too() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    let a = Charge { energy_added_kwh: Some(10.0), ..charge(k.car, 121, T0, T0 + 12 * MIN, ChargeKind::Dc, 45.0) };
    let b = Charge {
        energy_added_kwh: Some(30.0),
        ..charge(k.car, 122, T0 + 14 * MIN, T0 + 30 * MIN, ChargeKind::Dc, 45.0)
    };
    k.db.replace_window::<Charge>(k.car, T0 - 3_600_000, T0 + 86_400_000, &[a, b]).unwrap();
    k.engine.invoice_upsert(&[session("tesla-121", Some(k.car), T0, T0 + 30 * MIN, 14.6)]).unwrap();
    assert!(k.engine.invoice_put_pdf("tesla-121", &invoice_pdf("14.60", "0.88", "15.48")).unwrap());
    // a quarter and three quarters, by the energy each added
    assert_eq!(taxed_view(&k, 121).0, json!([3.87, 3.65, 0.22, null]));
    assert_eq!(taxed_view(&k, 122).0, json!([11.61, 10.95, 0.66, null]));
}

#[test]
fn the_pdfs_kept_before_an_update_are_read_once_by_themselves() {
    let rt = rt();
    let _in = rt.enter();
    // (not started: nothing reads them in the background while the test looks)
    let k = kit();
    k.db.replace_window::<Charge>(
        k.car,
        T0 - 3_600_000,
        T0 + 86_400_000,
        &[charge(k.car, 131, T0, T0 + 30 * MIN, ChargeKind::Dc, 45.0)],
    )
    .unwrap();
    let s = session("tesla-131", Some(k.car), T0, T0 + 30 * MIN, 14.6);
    k.engine.invoice_upsert(std::slice::from_ref(&s)).unwrap();
    assert!(k.engine.invoice_put_pdf("tesla-131", &invoice_pdf("14.60", "0.88", "15.48")).unwrap());
    // as a server before this one kept it: the PDF, never read
    let mut all: serde_json::Value =
        serde_json::from_slice(&k.db.kv().get("invoices", "sessions").unwrap().unwrap()).unwrap();
    let one = all["tesla-131"].as_object_mut().unwrap();
    one.remove("pdf_read");
    one.remove("taxed");
    k.db.kv().put("invoices", "sessions", &serde_json::to_vec(&all).unwrap()).unwrap();
    // (a read of the history after it: the engine reads the sessions again)
    k.engine.invoice_upsert(&[Session { site: Some("Made-up Supercharger 2".into()), ..s }]).unwrap();
    assert_eq!(taxed_view(&k, 131).0, json!([14.6, null, null, "not_read"]));

    let mut events = k.engine.subscribe();
    assert_eq!(k.engine.invoice_read_pdfs().unwrap(), 1);
    assert_eq!(taxed_view(&k, 131).0, json!([15.48, 14.6, 0.88, null]));
    let mut told = false;
    while let Ok(e) = events.try_recv() {
        told |= matches!(e, engine::Event::Rows { car, ref kinds, .. } if car == k.car && kinds.contains(&"charges"));
    }
    assert!(told, "the charges' lists are told");
    // once: a second run finds nothing to do and changes nothing
    let before = k.db.kv().get("invoices", "sessions").unwrap();
    assert_eq!(k.engine.invoice_read_pdfs().unwrap(), 0);
    assert_eq!(k.db.kv().get("invoices", "sessions").unwrap(), before);
}

#[test]
fn charges_kept_at_an_invoice_price_before_its_tax_get_it_once_after_an_update() {
    let rt = rt();
    let _in = rt.enter();
    // (not started: the runs are made here, one at a time)
    let k = kit();
    // 2026-03-02 09:00 UTC: in the past, so both charges have ended
    let t = 1_772_442_000_000;
    let place = query::places::Draft {
        name: "Made-up Supercharger".into(),
        kind: "charger".into(),
        lat: 45.0,
        lon: 7.0,
        radius_m: 150.0,
        time_zone: Some("UTC".into()),
        prices: Vec::new(),
        price_at: None,
    };
    let saved = query::places::create(&k.engine, &query::places::Asker::admin(vec![k.car]), place).unwrap();
    let pid = query::parse_place(&saved.place.id).unwrap();
    // an invoiced fast charge, and a slow one there with no invoice (priced at the place's invoice price)
    k.db.replace_window::<Charge>(
        k.car,
        t - 3_600_000,
        t + 86_400_000,
        &[
            charge(k.car, 141, t, t + 30 * MIN, ChargeKind::Dc, 45.0),
            charge(k.car, 142, t + 7_200_000, t + 7_200_000 + 30 * MIN, ChargeKind::Ac, 45.0),
        ],
    )
    .unwrap();
    let s = session("tesla-141", Some(k.car), t, t + 30 * MIN, 14.6);
    k.engine.invoice_upsert(std::slice::from_ref(&s)).unwrap();
    // as a server before this one: the place's price before tax (0.40), and the slow charge's cost kept at it (an
    // admin's Reprice keeps it, as the end of a charge does)
    engine::invoice_prices::run(&k.engine).unwrap();
    let r = query::places::reprice(&k.engine, &[k.car], pid, None, None, false, false).unwrap();
    assert_eq!((r.charges, r.unchanged), (1, 1), "{r:?}");
    assert_eq!(cost_of(&k, 142), Some((12.0, "USD".into(), "tariff".into())));
    assert!(k.engine.invoice_put_pdf("tesla-141", &invoice_pdf("14.60", "0.88", "15.48")).unwrap());
    let mut all: serde_json::Value =
        serde_json::from_slice(&k.db.kv().get("invoices", "sessions").unwrap().unwrap()).unwrap();
    let one = all["tesla-141"].as_object_mut().unwrap();
    one.remove("pdf_read");
    one.remove("taxed");
    k.db.kv().put("invoices", "sessions", &serde_json::to_vec(&all).unwrap()).unwrap();
    k.db.kv().delete("invoice-prices", "taxed-costs").unwrap();
    k.engine.invoice_upsert(&[Session { site: Some("Made-up Supercharger 2".into()), ..s }]).unwrap();
    // (the PDF, as a server before this one kept it: never read; its cost still the one kept at the price before tax)
    assert_eq!(cost_of(&k, 142), Some((12.0, "USD".into(), "tariff".into())));
    // this server's first run after the update: reads the PDF, then prices the slow charge again, with the tax
    let mut events = k.engine.subscribe();
    engine::invoice_prices::run(&k.engine).unwrap();
    // the invoice's cost with its tax, and the slow charge priced again at the place's price with it: 30 kWh at
    // 0.40 x 15.48 / 14.60 = 0.42411
    assert_eq!(cost_of(&k, 141), Some((15.48, "USD".into(), "tesla_invoice".into())));
    assert_eq!(cost_of(&k, 142), Some((12.72, "USD".into(), "tariff".into())));
    let mut told = false;
    while let Ok(e) = events.try_recv() {
        told |= matches!(e, engine::Event::Rows { car, ref kinds, .. } if car == k.car && kinds.contains(&"charges"));
    }
    assert!(told, "the charges' lists are told");
    // once: a later run leaves it all as it is
    let before = k.db.kv().get("invoice-prices", "taxed-costs").unwrap();
    assert!(before.is_some());
    engine::invoice_prices::run(&k.engine).unwrap();
    assert_eq!(k.db.kv().get("invoice-prices", "taxed-costs").unwrap(), before);
    assert_eq!(cost_of(&k, 142), Some((12.72, "USD".into(), "tariff".into())));
}

/// A charge's grid energy and where it came from, with its efficiency: `(energy_grid_kwh, energy_grid_source,
/// efficiency_pct)` of its page.
fn grid_of(k: &Kit, id: u64) -> (serde_json::Value, serde_json::Value, serde_json::Value) {
    let c = j(&query::charges::charge(&k.engine, k.car, id).unwrap().charge);
    (c["energy_grid_kwh"].clone(), c["energy_grid_source"].clone(), c["efficiency_pct"].clone())
}

/// A made-up session billed by the minute.
fn per_minute(key: &str, car: u32, start: u64, end: u64) -> Session {
    Session {
        total: Some(6.0),
        kwh_billed: None,
        minutes_billed: Some(30.0),
        fees: vec![Fee {
            kind: "charging".into(),
            amount: 6.0,
            rate: Some(0.2),
            usage: Some(30.0),
            unit: Some("min".into()),
        }],
        ..session(key, Some(car), start, end, 6.0)
    }
}

#[test]
fn a_fast_charge_with_no_grid_energy_gets_the_kwh_its_invoice_billed() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    let h = 3_600_000;
    let at = |i: u64, id: u64| charge(k.car, id, T0 + i * h, T0 + i * h + 30 * MIN, ChargeKind::Dc, 45.0);
    let measured = Charge { energy_used_kwh: Some(30.0), ..at(1, 162) };
    // a short stop no input said the kind of (too little power to tell it is DC), inside a Supercharger session
    // one whose invoice billed less than it added (not its whole visit), with an import's energy used that fits
    let short = Charge { energy_used_kwh: Some(32.0), ..at(5, 166) };
    let no_kind = Charge { kind: None, energy_added_kwh: Some(3.0), power_max_kw: Some(7.0), ..at(4, 165) };
    k.db.replace_window::<Charge>(
        k.car,
        T0 - h,
        T0 + 86_400_000,
        &[at(0, 161), measured, at(2, 163), at(3, 164), no_kind, short],
    )
    .unwrap();
    let billed = |i: u64, key: &str, kwh: f64| Session {
        kwh_billed: Some(kwh),
        fees: vec![Fee {
            kind: "charging".into(),
            amount: kwh * 0.4,
            rate: Some(0.4),
            usage: Some(kwh),
            unit: Some("kwh".into()),
        }],
        ..session(key, Some(k.car), T0 + i * h, T0 + i * h + 30 * MIN, kwh * 0.4)
    };
    k.engine
        .invoice_upsert(&[
            billed(0, "tesla-161", 32.4),
            billed(1, "tesla-162", 31.0),
            per_minute("tesla-163", k.car, T0 + 2 * h, T0 + 2 * h + 30 * MIN),
            billed(4, "tesla-165", 3.5),
            billed(5, "tesla-166", 20.0),
        ])
        .unwrap();
    // not measured: the kWh the invoice billed, labelled so, and the efficiency over it (30 of 32.4 kWh)
    assert_eq!(grid_of(&k, 161), (json!(32.4), json!("invoice"), json!(92.6)));
    // an import's energy used (the car's inlet reading) gives way to what the invoice billed, so the two kinds of
    // charge read alike; it stays where only it fits the energy added
    assert_eq!(grid_of(&k, 162), (json!(31.0), json!("invoice"), json!(96.8)));
    assert_eq!(grid_of(&k, 166), (json!(32.0), json!("imported"), json!(93.8)));
    let basis = |id: u64| j(&query::charges::charge(&k.engine, k.car, id).unwrap().charge)["efficiency_basis"].clone();
    assert_eq!((basis(161), basis(162), basis(166)), (json!("billed"), json!("billed"), json!("imported")));
    // no known kind but matched to the invoice: the billed kWh and the efficiency over it, as a DC charge's (never
    // billed kWh beside an efficiency said to be unknown)
    assert_eq!(grid_of(&k, 165), (json!(3.5), json!("invoice"), json!(85.7)));
    assert_eq!(basis(165), json!("billed"));
    // billed by the minute, or no invoice: unknown
    assert_eq!(grid_of(&k, 163), (json!(null), json!(null), json!(null)));
    assert_eq!(grid_of(&k, 164), (json!(null), json!(null), json!(null)));
    // the list's rows and totals: four known, three of them from an invoice and one a DC charge's imported value
    let page =
        j(&query::charges::car_charges(&k.engine, k.car, &Default::default(), &query::Paging::default()).unwrap());
    let row = page["items"].as_array().unwrap().iter().find(|r| r["id"] == json!("161")).cloned().unwrap();
    assert_eq!((row["energy_grid_kwh"].clone(), row["energy_grid_source"].clone()), (json!(32.4), json!("invoice")));
    let t = &page["totals"];
    assert_eq!(
        (t["energy_grid_known"].clone(), t["energy_grid_invoiced"].clone(), t["energy_grid_imported"].clone()),
        (json!(4), json!(3), json!(1)),
        "{t}"
    );
    assert_eq!(t["energy_grid_kwh"], json!(98.9), "{t}");
}

#[test]
fn a_split_charges_parts_share_the_kwh_billed() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.start().unwrap();
    let a = Charge { energy_added_kwh: Some(10.0), ..charge(k.car, 171, T0, T0 + 12 * MIN, ChargeKind::Dc, 45.0) };
    let b = Charge {
        energy_added_kwh: Some(20.0),
        ..charge(k.car, 172, T0 + 14 * MIN, T0 + 30 * MIN, ChargeKind::Dc, 45.0)
    };
    k.db.replace_window::<Charge>(k.car, T0 - 3_600_000, T0 + 86_400_000, &[a, b]).unwrap();
    k.engine.invoice_upsert(&[session("tesla-17", Some(k.car), T0, T0 + 31 * MIN, 15.0)]).unwrap();
    let (ga, gb) = (grid_of(&k, 171), grid_of(&k, 172));
    assert_eq!((ga.1.clone(), gb.1.clone()), (json!("invoice"), json!("invoice")));
    let sum = ga.0.as_f64().unwrap() + gb.0.as_f64().unwrap();
    assert!((sum - 31.5).abs() < 0.002, "{ga:?} {gb:?}");
    assert!(ga.0.as_f64().unwrap() < gb.0.as_f64().unwrap(), "shared by energy added");
}

#[test]
fn charges_stored_before_the_update_get_the_invoice_grid_energy_when_read_and_nothing_is_written() {
    let rt = rt();
    let _in = rt.enter();
    // (not started: nothing runs in the background while the test looks)
    let k = kit();
    let ch = Charge { source: Source::Teslafi, ..charge(k.car, 181, T0, T0 + 30 * MIN, ChargeKind::Dc, 45.0) };
    k.db.replace_window::<Charge>(k.car, T0 - 3_600_000, T0 + 86_400_000, std::slice::from_ref(&ch)).unwrap();
    k.engine.invoice_upsert(&[session("tesla-181", Some(k.car), T0, T0 + 30 * MIN, 14.6)]).unwrap();
    let stored = (k.db.get::<Charge>(k.car, 181).unwrap(), k.db.kv().get("invoices", "sessions").unwrap());
    assert_eq!(grid_of(&k, 181), (json!(31.5), json!("invoice"), json!(95.2)));
    // nothing stored changed: the value is worked out on each read
    assert_eq!((k.db.get::<Charge>(k.car, 181).unwrap(), k.db.kv().get("invoices", "sessions").unwrap()), stored);
    assert_eq!(stored.0.and_then(|c| c.energy_used_kwh), None, "the stored row keeps no grid energy");
    assert_eq!(grid_of(&k, 181), (json!(31.5), json!("invoice"), json!(95.2)));
}

/// An import's grid energy that cannot be right gives way to what its invoice billed, whatever its curve says.
#[test]
fn the_kwh_billed_win_over_an_imported_grid_energy_that_cannot_be_right() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    let h = 3_600_000;
    let at = |i: u64, id: u64| Charge {
        source: Source::Teslamate,
        energy_used_kwh: Some(210.0),
        ..charge(k.car, id, T0 + i * h, T0 + i * h + 30 * MIN, ChargeKind::Dc, 45.0)
    };
    let rows = [at(0, 201), at(1, 202), at(2, 203)];
    k.db.replace_window::<Charge>(k.car, T0 - h, T0 + 86_400_000, &rows).unwrap();
    // 66 kW for half an hour are 33 kWh, for the first two; the last has no curve
    for ch in &rows[..2] {
        let p: Vec<model::ChargePoint> = (ch.start_ms..=ch.end_ms)
            .step_by(60_000)
            .map(|t_ms| model::ChargePoint { t_ms, power_kw: Some(66.0), ..Default::default() })
            .collect();
        k.db.write_points(k.car, ch.source, ch.start_ms, ch.end_ms + 1, &p).unwrap();
    }
    let billed = |i: u64, key: &str| session(key, Some(k.car), T0 + i * h, T0 + i * h + 30 * MIN, 14.6);
    k.engine.invoice_upsert(&[billed(0, "tesla-201"), billed(2, "tesla-203")]).unwrap();
    assert_eq!(grid_of(&k, 201), (json!(31.5), json!("invoice"), json!(95.2)));
    assert_eq!(grid_of(&k, 202), (json!(33.0), json!("estimated"), json!(90.9)));
    assert_eq!(grid_of(&k, 203), (json!(31.5), json!("invoice"), json!(95.2)));
}

#[test]
fn a_dc_charges_efficiency_is_over_the_kwh_measured_at_the_charger_or_billed_when_they_fit() {
    let rt = rt();
    let _in = rt.enter();
    // (not started: nothing runs in the background while the test looks)
    let k = kit();
    let h = 3_600_000;
    let at = |i: u64, id: u64, added: f64| Charge {
        energy_added_kwh: Some(added),
        ..charge(k.car, id, T0 + i * h, T0 + i * h + 30 * MIN, ChargeKind::Dc, 45.0)
    };
    let rows = [
        // an import's energy used (the car's inlet reading as TeslaMate works it out): 30.5 of 32.4 kWh
        Charge { energy_used_kwh: Some(32.4), ..at(0, 191, 30.5) },
        // billed by the invoice: 30.5 of 32.4 kWh
        at(1, 192, 30.5),
        // more into the pack than billed, and under half of it: do not fit
        at(2, 193, 33.0),
        at(3, 194, 10.0),
        // no grid energy at all
        at(4, 195, 30.5),
    ];
    k.db.replace_window::<Charge>(k.car, T0 - h, T0 + 86_400_000, &rows).unwrap();
    let billed = |i: u64, key: &str| Session {
        kwh_billed: Some(32.4),
        fees: vec![Fee {
            kind: "charging".into(),
            amount: 12.96,
            rate: Some(0.4),
            usage: Some(32.4),
            unit: Some("kwh".into()),
        }],
        ..session(key, Some(k.car), T0 + i * h, T0 + i * h + 30 * MIN, 12.96)
    };
    k.engine.invoice_upsert(&[billed(1, "tesla-192"), billed(2, "tesla-193"), billed(3, "tesla-194")]).unwrap();
    let stored = k.db.get::<Charge>(k.car, 192).unwrap();
    let eff = |id: u64| {
        let c = j(&query::charges::charge(&k.engine, k.car, id).unwrap().charge);
        (
            c["efficiency_pct"].clone(),
            c["efficiency_basis"].clone(),
            c["losses_kwh"].clone(),
            c["efficiency_note"].clone(),
        )
    };
    assert_eq!(eff(191), (json!(94.1), json!("imported"), json!(1.9), json!(null)));
    assert_eq!(eff(192), (json!(94.1), json!("billed"), json!(1.9), json!(null)));
    let (pct, basis, _, note) = eff(193);
    assert_eq!((pct, basis), (json!(null), json!(null)));
    assert!(note.as_str().unwrap().contains("102%"), "{note}");
    let (pct, _, _, note) = eff(194);
    assert_eq!(pct, json!(null));
    assert!(note.as_str().unwrap().contains("31%"), "{note}");
    assert_eq!(eff(195), (json!(null), json!(null), json!(null), json!(null)));
    // the list shows the same, and nothing stored changed (worked out when read)
    let page =
        j(&query::charges::car_charges(&k.engine, k.car, &Default::default(), &query::Paging::default()).unwrap());
    let row = |id: &str| page["items"].as_array().unwrap().iter().find(|r| r["id"] == json!(id)).cloned().unwrap();
    assert_eq!(
        (row("191")["efficiency_pct"].clone(), row("191")["efficiency_basis"].clone()),
        (json!(94.1), json!("imported"))
    );
    assert_eq!(
        (row("192")["efficiency_pct"].clone(), row("192")["efficiency_basis"].clone()),
        (json!(94.1), json!("billed"))
    );
    assert_eq!(k.db.get::<Charge>(k.car, 192).unwrap(), stored);
}
