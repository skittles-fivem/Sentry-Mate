//! Past charges without a cost, priced by themselves at their place's price ([`engine::place_costs`]): imported ones
//! and logged ones of before the place had a price, after the update, a price saved, an import, a restart in the
//! middle; and what is never changed by it. Rows seeded straight into the database; made-up values, the open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::costs::{self, Mode};
use engine::importer::{DbSink, imported_id_of};
use engine::query::charges::ChargesQuery;
use engine::query::places::{Asker, Change, Draft, Patch, Price, Rate, typed};
use engine::query::{Paging, Period};
use engine::{Engine, Options, query};
use import::{Batch, Sink};
use model::{CarId, Charge, ChargeKind, ChargePoint, Position, Source, State, StateSpan};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
const MIN: u64 = 60_000;
const H: u64 = 3_600_000;
const DAY: u64 = 24 * H;
const HOME: (f64, f64) = (-30.0, -140.0);
const TM: Source = Source::Teslamate;

/// A server's data: the engine is opened over it, again after a restart.
struct Data {
    db: db::Db,
    vault: Arc<vault::Vault>,
    car: CarId,
    dir: tempfile::TempDir,
}

fn data() -> Data {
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
    Data { db, vault, car, dir }
}

impl Data {
    /// An engine over the data, not started.
    fn open(&self) -> Engine {
        let store = ingest::Store::new(self.dir.path().join("data").join("can"), self.vault.clone());
        Engine::new(self.db.clone(), store, Options { workers: 1, ..Options::default() })
    }

    /// The server starts, and is done with what a start does.
    async fn start(&self) -> Engine {
        let e = self.open();
        e.start().unwrap();
        e.idle().await;
        e
    }

    fn put(&self, rows: &[Charge]) {
        self.db.upsert(self.car, rows).unwrap();
    }

    /// A charge at home from `start`: 22 kWh from the grid, 20 into the pack, over two hours.
    fn charge(&self, source: Source, n: i64, start: u64) -> Charge {
        let id = if source == Source::Live {
            timeline::charge_id(self.car, start)
        } else {
            imported_id_of(source, self.car, n)
        };
        Charge {
            id,
            car: self.car,
            start_ms: start,
            end_ms: start + 2 * H,
            position: Some(Position { t_ms: start, lat: HOME.0, lon: HOME.1, ..Position::default() }),
            place: None,
            address: None,
            kind: Some(ChargeKind::Ac),
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: Some(20.0),
            energy_used_kwh: Some(22.0),
            energy_spans: None,
            start_soc: Some(40.0),
            end_soc: Some(70.0),
            start_range_km: None,
            end_range_km: None,
            power_max_kw: Some(11.0),
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source,
            inputs: if source == Source::Live { [model::Input::Smo].into_iter().collect() } else { Default::default() },
            rules_version: timeline::RULES_VERSION,
        }
    }

    /// The cost kept of a charge, as it is in the database.
    fn kept(&self, ch: &Charge) -> Option<(f64, String)> {
        let month = chrono::DateTime::from_timestamp_millis(ch.start_ms as i64).unwrap().format("%Y-%m");
        let raw = self.db.kv().get("engine", &format!("car/{}/costs/{month}", self.car)).unwrap()?;
        let all: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&raw).unwrap();
        let k = all.get(&ch.id.to_string())?;
        Some((k["amount"].as_f64().unwrap(), k["source"].as_str().unwrap().to_string()))
    }
}

fn flat(per_kwh: f64) -> Price {
    Price {
        currency: "EUR".into(),
        per_kwh: Some(per_kwh),
        per_minute: None,
        rates: Vec::new(),
        session_fee: None,
        tiers: None,
    }
}

fn home(e: &Engine, car: CarId, price: Option<Price>) -> model::PlaceId {
    let d = Draft {
        name: "Home".into(),
        kind: "home".into(),
        lat: HOME.0,
        lon: HOME.1,
        radius_m: 100.0,
        time_zone: Some("UTC".into()),
        prices: Vec::new(),
        price_at: None,
    };
    let s = query::places::create(e, &Asker::admin(vec![car]), d.with_price(price)).unwrap();
    s.place.id.trim_start_matches('p').parse().unwrap()
}

fn save(e: &Engine, car: CarId, id: model::PlaceId, patch: Patch) -> query::places::Effect {
    let who = Asker::admin(vec![car]);
    let v = query::places::place(e, &who, id).unwrap().version;
    match query::places::update(e, &who, id, v, patch).unwrap() {
        Change::Done(s) => s.effect,
        Change::Stale(v) => panic!("stale: {v}"),
    }
}

fn price(p: Price) -> Patch {
    Patch { price: Some(Some(p)), ..Patch::default() }
}

/// A charge's amount and where it is from, on its own page.
fn shown(e: &Engine, ch: &Charge) -> Option<(f64, String)> {
    let c = query::charges::charge(e, ch.car, ch.id).unwrap().charge.cost?;
    Some((c.amount, c.source))
}

fn cost(amount: f64, source: &str) -> Option<(f64, String)> {
    Some((amount, source.into()))
}

/// The total of everything, as each page has it: the list's rows summed, the list's totals, the charging statistics
/// and the statistics.
fn everywhere(e: &Engine, car: CarId) -> Vec<f64> {
    let q = ChargesQuery::default();
    let l = query::charges::charges(e, &[car], &q, &Paging { limit: Some(200), ..Paging::default() }).unwrap();
    let rows: f64 = l.items.iter().filter_map(|c| c.cost.as_ref()).map(|c| c.amount).sum();
    let sum = |v: &[query::Money]| v.iter().map(|m| m.amount).sum::<f64>();
    let st = query::reports::statistics(e, &[car], "all", &Period::all(), &Paging::default()).unwrap();
    let st = serde_json::to_value(&st).unwrap();
    let stat = st["items"][0]["cost_by_currency"][0]["amount"].as_f64().unwrap_or(0.0);
    assert_eq!(st["items"][0]["charges_estimated"], 0, "nothing is left to estimate: {st}");
    vec![
        (rows * 100.0).round() / 100.0,
        sum(&l.totals.cost_by_currency),
        sum(&query::charges::charging_stats(e, &[car], &q).unwrap().cost_by_currency),
        stat,
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_the_update_past_charges_without_a_cost_have_their_places_price() {
    let d = data();
    // an older server's data: home at 0.30, and charges of before logging began, none priced
    let older = d.start().await;
    home(&older, d.car, Some(flat(0.30)));
    older.idle().await;
    assert!(older.stop_writers(Duration::from_secs(30)));
    drop(older);
    let imported = d.charge(TM, 1, T0 + DAY);
    // (no energy from the grid: what went into the pack, whatever its curve of whole kW adds up to)
    let mut fi = d.charge(Source::Teslafi, 2, T0 + 2 * DAY);
    (fi.energy_used_kwh, fi.cost) = (Some(0.0), None);
    // its import was told no currency: an amount gives way to the place's price, a 0 is 0 in any currency
    let mut unnamed = d.charge(TM, 3, T0 + 3 * DAY);
    unnamed.cost = Some(99.0);
    let mut free = d.charge(TM, 4, T0 + 4 * DAY);
    free.cost = Some(0.0);
    // a logged one that had none when the price was saved on the older server: marked so
    let marked = d.charge(Source::Live, 0, T0 + 5 * DAY);
    let mark = format!("car/{}/cost-kept-none/{}", d.car, marked.id);
    d.db.kv().put("engine", &mark, b"true").unwrap();
    // one somewhere else
    let mut away = d.charge(TM, 6, T0 + 6 * DAY);
    away.position = Some(Position { lat: 10.0, lon: -140.0, ..Position::default() });
    d.put(&[imported.clone(), fi.clone(), unnamed.clone(), free.clone(), marked.clone(), away.clone()]);

    let e = d.start().await;
    assert_eq!(shown(&e, &imported), cost(6.6, "tariff"), "22 kWh at 0.30");
    assert_eq!(shown(&e, &fi), cost(6.0, "tariff"), "20 kWh at 0.30");
    assert_eq!(shown(&e, &unnamed), cost(6.6, "tariff"));
    assert_eq!(shown(&e, &free), cost(0.0, "teslamate"));
    assert_eq!(shown(&e, &marked), cost(6.6, "tariff"));
    assert!(d.db.kv().get("engine", &mark).unwrap().is_none(), "the mark is gone");
    assert_eq!(shown(&e, &away), None, "no saved place: none");
    assert_eq!(everywhere(&e, d.car), vec![25.8; 4]);
    // one entry for the audit log, not one a charge
    let told = e.place_cost_audits().unwrap();
    assert_eq!(told.iter().map(|a| a.charges).collect::<Vec<_>>(), [5]);
    assert!(e.place_cost_audits().unwrap().is_empty(), "taken once");
    // a run again has nothing to do
    e.place_costs_soon();
    e.idle().await;
    assert!(e.place_cost_audits().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_price_saved_later_fills_the_charges_without_a_cost_and_leaves_the_others() {
    let d = data();
    let (a, b, typed_on) = (d.charge(TM, 1, T0 + DAY), d.charge(TM, 2, T0 + 40 * DAY), d.charge(TM, 3, T0 + 41 * DAY));
    let live = d.charge(Source::Live, 0, T0 + 42 * DAY);
    d.put(&[a.clone(), b.clone(), typed_on.clone(), live.clone()]);
    let e = d.start().await;
    let pid = home(&e, d.car, None);
    e.idle().await;
    assert_eq!(shown(&e, &a), None, "a place without a price");
    costs::set_manual(&e, d.car, typed_on.id, Mode::Total, 1.23, "EUR", false).unwrap();

    // a price from February on: January's charge is on no priced day
    let dated = vec![engine::placing::DatedPrice { from: Some("2026-02-01".into()), ..typed(flat(0.50)) }];
    let eff = save(&e, d.car, pid, Patch { prices: Some(dated), ..Patch::default() });
    assert_eq!((eff.charges_priced, eff.charges_repriced), (2, 0), "{eff:?}");
    e.idle().await;
    assert_eq!(shown(&e, &a), None, "no price covers its day");
    assert_eq!(shown(&e, &b), cost(11.0, "tariff"));
    assert_eq!(shown(&e, &live), cost(11.0, "tariff"));
    assert_eq!(shown(&e, &typed_on), cost(1.23, "manual"));

    // another price, from the start: only the one still without a cost gets it
    let all = vec![typed(flat(1.0))];
    let eff = save(&e, d.car, pid, Patch { prices: Some(all), ..Patch::default() });
    assert_eq!((eff.charges_priced, eff.charges_repriced), (1, 2), "{eff:?}");
    e.idle().await;
    assert_eq!(shown(&e, &a), cost(22.0, "tariff"));
    assert_eq!(shown(&e, &b), cost(11.0, "tariff"), "a cost kept stays");
    assert_eq!(shown(&e, &live), cost(11.0, "tariff"));

    // a reprice reaches the imported one its place priced, not the typed one
    let r = query::places::reprice(&e, &[d.car], pid, None, None, false, false).unwrap();
    assert_eq!((r.charges, r.repriced, r.unchanged), (3, 2, 1), "{r:?}");
    assert_eq!((shown(&e, &b), shown(&e, &typed_on)), (cost(22.0, "tariff"), cost(1.23, "manual")));

    // the typed cost taken off: the place's price, and a place removed leaves every cost as it is
    costs::clear_manual(&e, d.car, typed_on.id).unwrap();
    e.idle().await;
    assert_eq!(shown(&e, &typed_on), cost(22.0, "tariff"));
    query::places::delete(&e, &Asker::admin(vec![d.car]), pid, None).unwrap();
    e.idle().await;
    assert_eq!(everywhere(&e, d.car), vec![88.0; 4]);
}

/// Stores an import's batch as an import does, done.
fn import(e: &Engine, car: CarId, currency: Option<&str>, batches: Vec<Batch>) {
    let mut sink = DbSink::new(e);
    sink.currency = currency.map(Into::into);
    for b in batches {
        sink.batch(car, b).unwrap();
    }
    sink.finish();
}

fn rows(v: &[(i64, &Charge)]) -> Batch {
    let row = |(n, c): &(i64, &Charge)| import::ChargeRow { tm_id: *n, charge: (*c).clone(), tm: Default::default() };
    Batch::Charges(v.iter().map(row).collect())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_imports_own_cost_holds_and_wins_later_and_rows_gone_leave_nothing() {
    let d = data();
    let e = d.start().await;
    let pid = home(&e, d.car, Some(flat(0.30)));
    let (mut own, mut zero, none, gone) = (
        d.charge(TM, 1, T0 + DAY),
        d.charge(TM, 2, T0 + 2 * DAY),
        d.charge(TM, 3, T0 + 3 * DAY),
        d.charge(TM, 4, T0 + 4 * DAY),
    );
    (own.cost, zero.cost) = (Some(5.0), Some(0.0));
    import(&e, d.car, Some("USD"), vec![rows(&[(1, &own), (2, &zero), (3, &none), (4, &gone)])]);
    e.idle().await;
    assert_eq!(shown(&e, &own), cost(5.0, "teslamate"));
    assert_eq!(shown(&e, &zero), cost(0.0, "teslamate"), "0 is a cost");
    assert_eq!(shown(&e, &none), cost(6.6, "tariff"), "priced after the import");
    // a reprice at another price leaves the import's own
    save(&e, d.car, pid, price(flat(0.40)));
    let r = query::places::reprice(&e, &[d.car], pid, None, None, false, false).unwrap();
    assert_eq!((r.charges, r.repriced), (2, 2), "{r:?}");
    assert_eq!(shown(&e, &own), cost(5.0, "teslamate"));

    // a later import brings a real cost for the one the place priced: it wins; over a typed one it waits behind
    let (mut real, mut behind) = (none.clone(), gone.clone());
    (real.cost, behind.cost) = (Some(7.5), Some(8.5));
    costs::set_manual(&e, d.car, gone.id, Mode::Total, 1.0, "EUR", false).unwrap();
    import(&e, d.car, Some("USD"), vec![rows(&[(3, &real), (4, &behind)])]);
    e.idle().await;
    assert_eq!(shown(&e, &none), cost(7.5, "teslamate"));
    assert_eq!(shown(&e, &gone), cost(1.0, "manual"));
    costs::clear_manual(&e, d.car, gone.id).unwrap();
    assert_eq!(shown(&e, &gone), cost(8.5, "teslamate"));

    // rows read again as another charge, and rows taken away: the place's cost follows, then goes
    let (mut x, y) = (d.charge(TM, 5, T0 + 35 * DAY), d.charge(TM, 6, T0 + 36 * DAY));
    import(&e, d.car, None, vec![rows(&[(5, &x), (6, &y)])]);
    e.idle().await;
    assert_eq!((d.kept(&x), d.kept(&y)), (cost(8.8, "tariff"), cost(8.8, "tariff")));
    (x.end_ms, x.energy_used_kwh) = (x.end_ms + H, Some(33.0));
    let removed = Batch::Removed(vec![(import::Table::ChargingProcesses, 6)]);
    import(&e, d.car, None, vec![rows(&[(5, &x)]), removed]);
    e.idle().await;
    assert_eq!(d.kept(&x), cost(13.2, "tariff"), "33 kWh at 0.40");
    assert_eq!(d.kept(&y), None, "nothing left behind");
    import(&e, d.car, None, vec![Batch::Cleared(vec![(T0 + 35 * DAY, T0 + 36 * DAY)])]);
    e.idle().await;
    assert_eq!(d.kept(&x), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_charge_both_logged_and_imported_counts_once() {
    let d = data();
    let start = T0 + 3 * DAY;
    let (live, tm, older) = (d.charge(Source::Live, 0, start), d.charge(TM, 1, start + MIN), d.charge(TM, 2, T0 + DAY));
    d.put(&[live.clone(), tm.clone(), older.clone()]);
    let awake = |source, a, b| db::StateRow {
        id: if source == TM { imported_id_of(TM, d.car, 1) } else { a },
        span: StateSpan {
            car: d.car,
            start_ms: a,
            end_ms: b,
            state: State::Online,
            source,
            buses: Vec::new(),
            inputs: Default::default(),
        },
    };
    d.db.upsert(d.car, &[awake(TM, T0, start + DAY), awake(Source::Live, start - H, start + DAY)]).unwrap();
    let e = d.start().await;
    home(&e, d.car, Some(flat(0.30)));
    e.idle().await;
    assert_eq!(d.kept(&older), cost(6.6, "tariff"));
    assert_eq!(d.kept(&live), cost(6.6, "tariff"));
    assert_eq!(d.kept(&tm), None, "hidden behind the logged one");
    assert_eq!(everywhere(&e, d.car), vec![13.2; 4]);
    // the imported one shown instead: it has its cost, and still one of the two counts
    let o = query::system::overlaps(&e, d.car, &Paging::default()).unwrap();
    let o = serde_json::to_value(&o).unwrap();
    let id = o["items"][0]["id"].as_str().unwrap_or_else(|| panic!("{o}")).to_string();
    query::system::set_overlap(&e, d.car, &id, "import:teslamate", None).unwrap();
    e.idle().await;
    assert_eq!(d.kept(&tm), cost(6.6, "tariff"));
    assert_eq!(everywhere(&e, d.car), vec![13.2; 4]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn time_of_use_tiers_and_fees_are_the_same_on_every_page() {
    let d = data();
    // from 23:00 to 01:00, its curve flat at whole kW: half at each rate, whatever the kW add up to
    let night = d.charge(TM, 1, T0 + DAY + 23 * H);
    d.put(std::slice::from_ref(&night));
    let pts: Vec<ChargePoint> = (night.start_ms..=night.end_ms)
        .step_by(MIN as usize)
        .map(|t_ms| ChargePoint { t_ms, power_kw: Some(9.0), ..ChargePoint::default() })
        .collect();
    d.db.write_points(d.car, TM, night.start_ms, night.end_ms + 1, &pts).unwrap();
    let e = d.start().await;
    let rate = Rate {
        name: "Night".into(),
        per_kwh: Some(0.10),
        per_minute: None,
        days: "all".into(),
        from: "00:00".into(),
        to: "06:00".into(),
    };
    let pid = home(&e, d.car, Some(Price { rates: vec![rate], session_fee: Some(1.0), ..flat(0.50) }));
    e.idle().await;
    // 11 kWh at 0.50, 11 at 0.10, the fee
    assert_eq!(shown(&e, &night), cost(7.6, "tariff"));
    assert_eq!(everywhere(&e, d.car), vec![7.6; 4]);
    let page = query::charges::charge(&e, d.car, night.id).unwrap().cost_breakdown;
    let parts: Vec<f64> = page.parts.iter().map(|p| p.cost).collect();
    assert_eq!((parts, page.session_fee), (vec![1.1, 5.5], Some(1.0)));

    // tiers: each charge follows on from the month's kWh before it, the imported ones too
    let (a, b) = (d.charge(TM, 2, T0 + 33 * DAY), d.charge(Source::Live, 0, T0 + 34 * DAY));
    let step = |from_kwh, per_kwh| places::Tier { from_kwh, per_kwh };
    let tiers = places::Tiers { steps: vec![step(0.0, 1.0), step(30.0, 2.0)], cycle_day: 1, base_kwh: 0.0 };
    save(&e, d.car, pid, price(Price { per_kwh: None, tiers: Some(tiers), ..flat(0.0) }));
    d.put(&[a.clone(), b.clone()]);
    e.place_costs_soon();
    e.idle().await;
    assert_eq!(shown(&e, &a), cost(22.0, "tariff"));
    assert_eq!(shown(&e, &b), cost(8.0 + 14.0 * 2.0, "tariff"), "8 kWh left of the first step");
    assert_eq!(shown(&e, &night), cost(7.6, "tariff"));
    assert_eq!(everywhere(&e, d.car), vec![65.6; 4]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn free_supercharging_stays_free_and_comes_off_to_the_places_price() {
    let d = data();
    let mut dc = d.charge(TM, 1, T0 + DAY);
    (dc.kind, dc.energy_used_kwh) = (Some(ChargeKind::Dc), None);
    d.put(std::slice::from_ref(&dc));
    let e = d.start().await;
    let set = |free: serde_json::Value| {
        let version = query::fleet::car_settings(&e, d.car).unwrap().body.version;
        let body = serde_json::json!({ "version": version, "free_supercharging": free });
        query::fleet::patch_settings(&e, d.car, body.as_object().unwrap()).unwrap();
    };
    set(serde_json::json!([{ "from_date": "2026-01-01", "to_date": null }]));
    let pid = home(&e, d.car, Some(flat(0.30)));
    save(&e, d.car, pid, Patch { name: Some("Made-up Supercharger".into()), ..Patch::default() });
    // (priced while it was called Home, or not: free either way)
    e.idle().await;
    assert_eq!(shown(&e, &dc), cost(0.0, "free_supercharging"));
    set(serde_json::json!([]));
    e.idle().await;
    assert_eq!(shown(&e, &dc), cost(6.0, "tariff"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_in_the_middle_goes_on_and_is_told_once() {
    let d = data();
    let older = d.start().await;
    home(&older, d.car, Some(flat(0.30)));
    older.idle().await;
    assert!(older.stop_writers(Duration::from_secs(30)));
    // three years of two charges a day, up to the new year
    const N: u64 = 2000;
    let all: Vec<Charge> = (0..N).map(|i| d.charge(TM, 1 + i as i64, T0 - (i + 1) * 12 * H)).collect();
    d.put(&all);
    let priced = || all.iter().filter(|c| d.kept(c).is_some()).count() as u64;

    let cut = d.open();
    cut.start().unwrap();
    let began = Instant::now();
    while d.kept(&all[all.len() - 1]).is_none() && began.elapsed() < Duration::from_secs(60) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(cut.stop_writers(Duration::from_secs(30)));
    let before = priced();
    println!("{before} of {N} priced when it stopped");
    assert!(before > 0);
    // (what it had told of already, were it done before the stop)
    let told = cut.place_cost_audits().unwrap();

    let e = d.start().await;
    assert_eq!(priced(), N);
    let told: Vec<u64> = told.into_iter().chain(e.place_cost_audits().unwrap()).map(|a| a.charges).collect();
    assert_eq!(told, [N], "one entry, with the charges of before the restart");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_with_nothing_to_price_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    std::fs::create_dir_all(&path).unwrap();
    let (v, _) = vault::Vault::create(&path, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&path, v.clone(), db::Options::default()).unwrap();
    let e = Engine::new(db.clone(), ingest::Store::new(path.join("can"), v), Options::default());
    e.start().unwrap();
    e.idle().await;
    assert!(db.kv().keys("place-costs").unwrap().is_empty());
    assert!(db.kv().keys("engine").unwrap().iter().all(|k| !k.contains("cost")));

    // a car with charges and no place, nor one with a price
    let d = data();
    let ch = d.charge(TM, 1, T0 + DAY);
    d.put(std::slice::from_ref(&ch));
    let e = d.start().await;
    home(&e, d.car, None);
    e.idle().await;
    assert!(d.db.kv().keys("place-costs").unwrap().is_empty());
    assert!(d.db.kv().keys("engine").unwrap().iter().all(|k| !k.contains("cost")));
}

/// Ten thousand charges over ten years at a place with tiers and time-of-use rates: priced within seconds, and the
/// preview of another price as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ten_thousand_charges_with_tiers_are_priced_soon() {
    let d = data();
    let all: Vec<Charge> = (0..10_000u64).map(|i| d.charge(TM, 1 + i as i64, T0 - (i + 1) * 8 * H)).collect();
    d.put(&all);
    let e = d.start().await;
    let step = |from_kwh, per_kwh| places::Tier { from_kwh, per_kwh };
    let tiers = places::Tiers { steps: vec![step(0.0, 0.2), step(500.0, 0.1)], cycle_day: 1, base_kwh: 0.0 };
    let tiered = |fee| Price { per_kwh: None, tiers: Some(tiers.clone()), session_fee: Some(fee), ..flat(0.0) };
    let t = Instant::now();
    let pid = home(&e, d.car, Some(tiered(1.0)));
    let saved = t.elapsed();
    e.idle().await;
    let done = t.elapsed();
    assert!(all.iter().step_by(997).all(|c| d.kept(c).is_some()));
    let t = Instant::now();
    let r = query::places::reprice(&e, &[d.car], pid, None, None, false, true).unwrap();
    println!("saved in {saved:?}, all priced after {done:?}, a dry reprice in {:?}", t.elapsed());
    assert_eq!((r.charges, r.repriced), (10_000, 0));
    assert!(done < Duration::from_secs(60), "{done:?}");
}

/// An import that says no energy is priced by its curve: the preview counts it, and the run prices it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_without_its_energy_is_priced_by_its_curve() {
    let d = data();
    let mut ch = d.charge(TM, 1, T0 + DAY);
    (ch.energy_added_kwh, ch.energy_used_kwh) = (None, None);
    d.put(std::slice::from_ref(&ch));
    let pts: Vec<ChargePoint> = (ch.start_ms..=ch.end_ms)
        .step_by(MIN as usize)
        .map(|t_ms| ChargePoint { t_ms, power_kw: Some(9.0), ..ChargePoint::default() })
        .collect();
    d.db.write_points(d.car, TM, ch.start_ms, ch.end_ms + 1, &pts).unwrap();
    let e = d.start().await;
    let pid = home(&e, d.car, None);
    e.idle().await;
    let eff = save(&e, d.car, pid, price(flat(0.30)));
    assert_eq!((eff.charges_priced, eff.charges_repriced), (1, 0), "{eff:?}");
    e.idle().await;
    assert_eq!(shown(&e, &ch), cost(5.4, "tariff"), "two hours at 9 kW, 18 kWh at 0.30");
}

/// A TeslaMate backup of one car (made up): its charges at home, `(id, cost)`, each on the day of its id.
fn backup(charges: &[(i64, &str)]) -> Vec<u8> {
    let mut s = String::from("--\n-- PostgreSQL database dump\n--\n\nSET client_encoding = 'UTF8';\n\n");
    s.push_str("COPY public.cars (id, vin, name) FROM stdin;\n1\t5YJ3E1EA0KF000000\tMade-up\n\\.\n\n");
    s.push_str("COPY public.positions (id, car_id, date, latitude, longitude) FROM stdin;\n");
    for (id, _) in charges {
        s.push_str(&format!("{id}\t1\t2026-01-{:02} 10:00:00\t-30.000000\t-140.000000\n", id + 1));
    }
    s.push_str("\\.\n\nCOPY public.charging_processes (id, car_id, position_id, start_date, end_date, ");
    s.push_str("charge_energy_added, charge_energy_used, cost) FROM stdin;\n");
    for (id, cost) in charges {
        let day = format!("2026-01-{:02}", id + 1);
        s.push_str(&format!("{id}\t1\t{id}\t{day} 10:00:00\t{day} 12:00:00\t20.00\t22.00\t{cost}\n"));
    }
    s.push_str("\\.\n\n--\n-- PostgreSQL database dump complete\n--\n\n");
    s.into_bytes()
}

/// A backup imported as the Import page does it, whole.
fn import_backup(e: &Engine, car: CarId, bytes: &[u8], currency: Option<&str>) {
    let to = query::imports::Matches { to: [(1, Some(car))].into_iter().collect(), ..Default::default() };
    let open = || Ok(std::io::Cursor::new(bytes.to_vec()));
    query::imports::run(e, open, &to, currency.map(Into::into)).unwrap();
}

/// The way back from a place's price: the same backup imported again with its currency, and a newer one with a cost
/// typed in TeslaMate since, bring the costs of charges imported before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_backup_with_its_currency_brings_the_real_costs_back() {
    let d = data();
    let e = d.start().await;
    home(&e, d.car, Some(flat(0.30)));
    let [paid, none, free, typed_on] = [1, 2, 3, 4].map(|n| d.charge(TM, n, T0 + n as u64 * DAY + 10 * H));
    let first = backup(&[(1, "5.00"), (2, "\\N"), (3, "0.00"), (4, "8.00")]);
    import_backup(&e, d.car, &first, None);
    e.idle().await;
    assert_eq!(shown(&e, &paid), cost(6.6, "tariff"), "an amount of no known currency gives way");
    assert_eq!(shown(&e, &none), cost(6.6, "tariff"));
    assert_eq!(shown(&e, &free), cost(0.0, "teslamate"));
    costs::set_manual(&e, d.car, typed_on.id, Mode::Total, 1.23, "EUR", false).unwrap();
    // again without a currency: nothing changes
    import_backup(&e, d.car, &first, None);
    e.idle().await;
    assert_eq!(shown(&e, &paid), cost(6.6, "tariff"));

    // again with it: the import's own costs win, a typed one holds
    import_backup(&e, d.car, &first, Some("USD"));
    e.idle().await;
    let currency = |ch: &Charge| query::charges::charge(&e, d.car, ch.id).unwrap().charge.cost.unwrap().currency;
    assert_eq!((shown(&e, &paid), currency(&paid)), (cost(5.0, "teslamate"), "USD".into()));
    assert_eq!((shown(&e, &free), currency(&free)), (cost(0.0, "teslamate"), "USD".into()));
    assert_eq!(shown(&e, &none), cost(6.6, "tariff"), "the backup has no cost for it");
    assert_eq!(shown(&e, &typed_on), cost(1.23, "manual"));

    // a newer backup: a cost typed in TeslaMate since comes, one kept already stays
    let newer = backup(&[(1, "9.00"), (2, "7.50"), (3, "0.00"), (4, "8.00")]);
    import_backup(&e, d.car, &newer, Some("USD"));
    e.idle().await;
    assert_eq!(shown(&e, &none), cost(7.5, "teslamate"));
    assert_eq!(shown(&e, &paid), cost(5.0, "teslamate"));
    assert!(costs::clear_manual(&e, d.car, typed_on.id).unwrap());
    e.idle().await;
    assert_eq!(shown(&e, &typed_on), cost(8.0, "teslamate"), "it waited behind the typed one");

    // another TeslaMate database, its rows numbered alike: not these charges' costs
    let other = String::from_utf8(backup(&[(1, "70.00"), (2, "71.00")])).unwrap().replace(" 10:00:00", " 11:00:00");
    let d2 = data();
    let e2 = d2.start().await;
    home(&e2, d2.car, Some(flat(0.30)));
    import_backup(&e2, d2.car, &first, None);
    import_backup(&e2, d2.car, other.as_bytes(), Some("USD"));
    e2.idle().await;
    let same = d2.charge(TM, 1, T0 + DAY + 10 * H);
    assert_eq!(shown(&e2, &same), cost(6.6, "tariff"));
}

/// A TeslaFi stretch read again has its rows taken away before they come back: a run meanwhile (a price saved, a
/// restart) leaves the costs kept for them, also once the import was cut there. Rows that do not come back leave none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stretch_read_again_keeps_the_costs_of_its_charges() {
    let d = data();
    let e = d.start().await;
    let pid = home(&e, d.car, Some(flat(0.30)));
    let (a, b) = (d.charge(Source::Teslafi, 1, T0 + DAY), d.charge(Source::Teslafi, 2, T0 + 2 * DAY));
    let done = |sink: &mut DbSink<'_>| {
        let report = import::CarReport { car: Some(d.car), ..Default::default() };
        sink.car_done(report, Some(Default::default())).unwrap();
        sink.finish();
    };
    let mut sink = DbSink::teslafi(&e);
    sink.batch(d.car, rows(&[(1, &a), (2, &b)])).unwrap();
    done(&mut sink);
    e.idle().await;
    assert_eq!((d.kept(&a), d.kept(&b)), (cost(6.6, "tariff"), cost(6.6, "tariff")));

    // cut right after the rows went; another price is saved, and the server starts again
    let cleared = || Batch::Cleared(vec![(T0 + DAY, T0 + 3 * DAY)]);
    let mut cut = DbSink::teslafi(&e);
    cut.batch(d.car, cleared()).unwrap();
    save(&e, d.car, pid, price(flat(1.0)));
    e.idle().await;
    assert!(e.stop_writers(Duration::from_secs(30)));
    let e = d.start().await;
    assert_eq!((d.kept(&a), d.kept(&b)), (cost(6.6, "tariff"), cost(6.6, "tariff")), "they wait for their rows");

    // the import run again: one row comes back as it was, one does not
    let mut again = DbSink::teslafi(&e);
    again.batch(d.car, cleared()).unwrap();
    again.batch(d.car, rows(&[(1, &a)])).unwrap();
    done(&mut again);
    e.idle().await;
    assert_eq!(shown(&e, &a), cost(6.6, "tariff"), "the price saved meanwhile does not reach it");
    assert_eq!(d.kept(&b), None, "nothing left behind");
}

/// An imported charge read again a little different, with no price for its day any more: it keeps the cost it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_charge_no_price_covers_any_more_keeps_its_cost() {
    let d = data();
    let e = d.start().await;
    let pid = home(&e, d.car, Some(flat(0.30)));
    let mut ch = d.charge(TM, 1, T0 + DAY);
    import(&e, d.car, None, vec![rows(&[(1, &ch)])]);
    e.idle().await;
    assert_eq!(d.kept(&ch), cost(6.6, "tariff"));
    let dated = vec![engine::placing::DatedPrice { from: Some("2026-02-01".into()), ..typed(flat(0.50)) }];
    save(&e, d.car, pid, Patch { prices: Some(dated), ..Patch::default() });
    ch.energy_used_kwh = Some(22.5);
    import(&e, d.car, None, vec![rows(&[(1, &ch)])]);
    e.idle().await;
    assert_eq!(d.kept(&ch), cost(6.6, "tariff"));
    assert_eq!(shown(&e, &ch), cost(6.6, "tariff"));
}

/// A logged drive from home, 20 km, over half an hour.
fn drive(car: CarId, start: u64, odometer_km: f64) -> model::Drive {
    model::Drive {
        id: timeline::drive_id(car, start),
        car,
        start_ms: start,
        end_ms: start + 30 * MIN,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(odometer_km),
        end_odometer_km: Some(odometer_km + 20.0),
        distance_km: Some(20.0),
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
        source: Source::Live,
        inputs: model::Inputs::SMO,
        rules_version: timeline::RULES_VERSION,
    }
}

/// Logged charges no input had a position for get the place the car stood at before and after them, and its price: only
/// where the odometer says it never moved and no drive is between. A drive that comes later takes it off again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_without_a_position_is_where_the_car_stood_before_and_after_it() {
    let d = data();
    let older = d.start().await;
    home(&older, d.car, Some(flat(0.30)));
    older.idle().await;
    assert!(older.stop_writers(Duration::from_secs(30)));
    drop(older);
    let at = |day: u64, odometer_km: Option<f64>| {
        let mut ch = d.charge(Source::Live, 0, T0 + day * DAY);
        if let Some(p) = &mut ch.position {
            p.odometer_km = odometer_km;
        }
        ch
    };
    let blind = |day: u64| Charge { position: None, ..at(day, None) };
    // (two in a row it stood through; one it was driven away around, unseen; one with a drive beside it; one whose
    // odometer nothing says after; one nothing comes after)
    let (stood, too) = (blind(2), blind(3));
    let (moved, driven, unknown, last) = (blind(5), blind(7), blind(9), blind(11));
    d.put(&[
        at(1, Some(1000.0)),
        stood.clone(),
        too.clone(),
        at(4, Some(1000.1)),
        moved.clone(),
        at(6, Some(1040.0)),
        driven.clone(),
        at(8, Some(1040.0)),
        unknown.clone(),
        at(10, None),
        last.clone(),
    ]);
    d.db.upsert(d.car, &[drive(d.car, T0 + 7 * DAY + 5 * H, 1040.0)]).unwrap();
    let e = d.start().await;
    for ch in [&stood, &too] {
        assert_eq!(shown(&e, ch), cost(6.6, "tariff"), "22 kWh at 0.30");
        let v = query::charges::charge(&e, d.car, ch.id).unwrap().charge;
        assert_eq!(v.place.unwrap().name, "Home");
        assert_eq!(v.odometer_km, Some(1000.0));
    }
    for ch in [&moved, &driven, &unknown, &last] {
        assert_eq!(shown(&e, ch), None, "day {}", (ch.start_ms - T0) / DAY);
        assert!(query::charges::charge(&e, d.car, ch.id).unwrap().charge.position.is_none());
    }
    assert!(e.stop_writers(Duration::from_secs(30)));
    drop(e);

    // a drive between the two that came late, off at the reading the car stood at: the first was before it all the
    // same, the second is where that drive went
    d.db.upsert(d.car, &[drive(d.car, T0 + 2 * DAY + 5 * H, 1000.0)]).unwrap();
    let e = d.start().await;
    assert_eq!(shown(&e, &stood), cost(6.6, "tariff"));
    assert_eq!((shown(&e, &too), d.kept(&too)), (None, None));
    assert!(query::charges::charge(&e, d.car, too.id).unwrap().charge.position.is_none());
}

/// A logged charge whose position came without the odometer has the reading of before and after it, where the two are
/// the same: from a drive or a charge, through several in a row, and the charge without a position beside it is placed
/// by it. Nothing else of it changes, and where the car moved, a drive has no reading or one side is missing, it stays
/// unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_without_the_odometer_has_the_reading_the_car_stood_at() {
    let d = data();
    let older = d.start().await;
    home(&older, d.car, Some(flat(0.30)));
    older.idle().await;
    assert!(older.stop_writers(Duration::from_secs(30)));
    drop(older);
    let at = |day: u64, odometer_km: Option<f64>| {
        let mut ch = d.charge(Source::Live, 0, T0 + day * DAY);
        if let Some(p) = &mut ch.position {
            p.odometer_km = odometer_km;
        }
        ch
    };
    let (first, second) = (at(2, None), at(3, None));
    let blind = Charge { position: None, ..at(4, None) };
    let (moved, unread, last) = (at(8, None), at(11, None), at(14, None));
    d.put(&[
        first.clone(),
        second.clone(),
        blind.clone(),
        at(5, Some(1000.1)),
        moved.clone(),
        at(9, Some(1050.0)),
        unread.clone(),
        at(13, Some(1050.0)),
        last.clone(),
    ]);
    // (the one of day 12 went off and back unseen by the odometer)
    let mut no_reading = drive(d.car, T0 + 12 * DAY, 0.0);
    (no_reading.start_odometer_km, no_reading.end_odometer_km) = (None, None);
    d.db.upsert(d.car, &[drive(d.car, T0 + DAY, 980.0), drive(d.car, T0 + 7 * DAY, 1000.1), no_reading]).unwrap();
    let stored = |ch: &Charge| {
        let rows = d.db.list::<Charge>(d.car, &db::Query::between(0, u64::MAX).limit(100)).unwrap().items;
        rows.into_iter().find(|c| c.id == ch.id).unwrap()
    };
    let e = d.start().await;
    for ch in [&first, &second] {
        let mut want = ch.position.clone().unwrap();
        want.odometer_km = Some(1000.0);
        let got = stored(ch);
        assert_eq!(got.position, Some(want), "its own position and time");
        assert_eq!((got.start_ms, got.end_ms, got.place), (ch.start_ms, ch.end_ms, ch.place));
        assert_eq!(query::charges::charge(&e, d.car, ch.id).unwrap().charge.odometer_km, Some(1000.0));
        assert_eq!(shown(&e, ch), cost(6.6, "tariff"));
    }
    assert_eq!(shown(&e, &blind), cost(6.6, "tariff"), "placed between the two");
    for ch in [&moved, &unread, &last] {
        assert_eq!(stored(ch).position, ch.position, "day {}", (ch.start_ms - T0) / DAY);
    }
    // the charge worked out again without it (a late log, a rebuild): it has it again at the next run
    assert!(e.stop_writers(Duration::from_secs(30)));
    drop(e);
    d.put(std::slice::from_ref(&first));
    let e = d.start().await;
    assert_eq!(query::charges::charge(&e, d.car, first.id).unwrap().charge.odometer_km, Some(1000.0));
    assert_eq!(shown(&e, &first), cost(6.6, "tariff"));
}

/// A drive that comes late right before a charge takes its place and its cost off, though the charge itself is worked
/// out again with it; and the place removed leaves the cost as it is, as any charge's, when the charge is again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_drive_takes_the_place_and_the_cost_off_a_charge_worked_out_with_it() {
    for driven in [true, false] {
        let d = data();
        let e = d.start().await;
        let place = home(&e, d.car, Some(flat(0.30)));
        let feed = |points: Vec<model::Sample>| e.feed_points(model::Input::TeslaApi, d.car, points, Vec::new());
        let charge = |from: u64, to: u64, placed: bool| {
            let at = |t_ms: u64| model::Sample {
                t_ms,
                gear: Some(model::Gear::P),
                speed_kmh: Some(0.0),
                soc: Some(50.0),
                charging: Some(true),
                charge_kind: Some(ChargeKind::Ac),
                charge_power_kw: Some(11.0),
                lat: placed.then_some(HOME.0),
                lon: placed.then_some(HOME.1),
                odometer_km: placed.then_some(1000.0),
                ..Default::default()
            };
            (from..to).step_by(MIN as usize).map(at).collect::<Vec<_>>()
        };
        let of = |start: u64| {
            let l = query::charges::charges(&e, &[d.car], &ChargesQuery::default(), &Paging::default()).unwrap();
            l.items.into_iter().find(|c| c.start_ms.abs_diff(start) < 10 * MIN).unwrap()
        };
        let blind = T0 + 6 * H;
        feed(charge(T0, T0 + 30 * MIN, true));
        feed(charge(blind, blind + 30 * MIN, false));
        feed(charge(T0 + 12 * H, T0 + 12 * H + 30 * MIN, true));
        e.idle().await;
        let c = of(blind);
        assert_eq!(c.place.map(|p| p.name).as_deref(), Some("Home"));
        let paid = c.cost.unwrap();
        assert!(paid.amount > 0.0 && paid.source == "tariff", "{paid:?}");
        if driven {
            // (18 km off to the north, up to ten minutes before the charge)
            let off = (0..=180u64).map(|i| model::Sample {
                t_ms: blind - 40 * MIN + i * 10_000,
                gear: Some(model::Gear::D),
                speed_kmh: Some(36.0),
                lat: Some(HOME.0 + i as f64 * 0.0009),
                lon: Some(HOME.1),
                ..Default::default()
            });
            feed(off.collect());
            e.idle().await;
            let c = of(blind);
            assert!(c.place.is_none() && c.position.is_none(), "{c:?}");
            assert!(c.cost.is_none(), "{:?}", c.cost);
        } else {
            query::places::delete(&e, &Asker::admin(vec![d.car]), place, None).unwrap();
            e.idle().await;
            // (more of the charge before it: both are worked out again)
            feed(charge(blind - 5 * MIN, blind, false));
            e.idle().await;
            let c = of(blind);
            assert!(c.place.is_none() && c.position.is_some(), "{c:?}");
            let kept = c.cost.unwrap();
            assert!(kept.amount > 0.0 && kept.source == "tariff", "{kept:?}");
            // (and through a rebuild, which makes the charges around it again one after the other)
            e.rebuild(engine::Scope::car(d.car)).unwrap();
            e.idle().await;
            let c = of(blind);
            assert!(c.position.is_some(), "{c:?}");
            assert_eq!(c.cost.map(|k| k.amount), Some(kept.amount));
        }
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
    }
}

/// Imported charges that came without a position get the place the car stood at, by the imported drive before and the
/// charge after, and its price; one it was driven around stays without. Read again without it, one gets it again and
/// keeps its cost; and nothing is taken off a charge that came with its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_imported_charge_without_a_position_is_where_the_car_stood() {
    let d = data();
    let older = d.start().await;
    home(&older, d.car, Some(flat(0.30)));
    older.idle().await;
    assert!(older.stop_writers(Duration::from_secs(30)));
    drop(older);
    let fix = |t_ms: u64, odometer_km: f64| {
        Some(Position { t_ms, lat: HOME.0, lon: HOME.1, odometer_km: Some(odometer_km), ..Position::default() })
    };
    let imported = |source: Source, n: i64, start: u64, odometer_km: f64| {
        let mut x = drive(d.car, start, odometer_km);
        (x.id, x.source, x.inputs) = (imported_id_of(source, d.car, n), source, model::Inputs::NONE);
        x.end = fix(x.end_ms, odometer_km + 20.0);
        x
    };
    let at = |n: i64, day: u64, odometer_km: f64| {
        let ch = d.charge(TM, n, T0 + day * DAY);
        // (its position is the last one before it, as TeslaMate has it)
        Charge { position: fix(ch.start_ms - 5 * MIN, odometer_km), ..ch }
    };
    let blind = |n: i64, day: u64| Charge { position: None, ..at(n, day, 0.0) };
    // (the drive's last reading a little before it stopped, by the other import)
    let there = imported(Source::Teslafi, 1, T0 + DAY, 980.0);
    let (stood, after) = (blind(1, 2), at(2, 3, 1000.26));
    let (moved, back) = (blind(3, 4), at(4, 5, 1003.0));
    d.put(&[stood.clone(), after.clone(), moved.clone(), back.clone()]);
    d.db.upsert(d.car, &[there]).unwrap();
    let e = d.start().await;
    let place = |e: &Engine, ch: &Charge| {
        let v = query::charges::charge(e, d.car, ch.id).unwrap().charge;
        (v.place.map(|p| p.name), v.odometer_km)
    };
    let home_at = |km: f64| (Some("Home".to_string()), Some(km));
    assert_eq!((place(&e, &stood), shown(&e, &stood)), (home_at(1000.0), cost(6.6, "tariff")));
    assert_eq!((place(&e, &moved), shown(&e, &moved)), ((None, None), None));
    assert_eq!((place(&e, &after), place(&e, &back)), (home_at(1000.26), home_at(1003.0)));
    assert!(e.stop_writers(Duration::from_secs(30)));
    drop(e);

    // read again as it came: it gets its place again. With the drive before it gone nothing says so any more; its cost
    // stays all the same
    let kept = d.kept(&stood);
    d.put(std::slice::from_ref(&stood));
    let e = d.start().await;
    assert_eq!((place(&e, &stood), d.kept(&stood)), (home_at(1000.0), kept.clone()));
    assert!(e.stop_writers(Duration::from_secs(30)));
    drop(e);
    d.db.delete::<model::Drive>(d.car, &[imported_id_of(Source::Teslafi, d.car, 1)]).unwrap();
    d.put(std::slice::from_ref(&stood));
    let e = d.start().await;
    assert_eq!((place(&e, &stood), d.kept(&stood)), ((None, None), kept));
    assert_eq!((place(&e, &after), place(&e, &back)), (home_at(1000.26), home_at(1003.0)));
}

/// History imported newest first: a charge that came without a position gets one once an older stretch, imported later,
/// brings the drive before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drive_imported_later_places_the_charge_after_it() {
    let d = data();
    let e = d.start().await;
    home(&e, d.car, Some(flat(0.30)));
    let fix =
        |t_ms: u64| Some(Position { t_ms, lat: HOME.0, lon: HOME.1, odometer_km: Some(1000.0), ..Position::default() });
    let blind = Charge { position: None, ..d.charge(TM, 1, T0 + 5 * DAY) };
    let next = d.charge(TM, 2, T0 + 6 * DAY);
    let next = Charge { position: fix(next.start_ms), ..next };
    import(&e, d.car, None, vec![rows(&[(1, &blind), (2, &next)])]);
    e.idle().await;
    let seen = || {
        let v = query::charges::charge(&e, d.car, blind.id).unwrap().charge;
        (v.place.map(|p| p.name), v.odometer_km)
    };
    assert_eq!((seen(), shown(&e, &blind)), ((None, None), None));

    let mut home_again = drive(d.car, T0 + 2 * DAY, 980.0);
    (home_again.source, home_again.inputs) = (TM, model::Inputs::NONE);
    home_again.end = fix(home_again.end_ms);
    let row = import::DriveRow { tm_id: 1, drive: home_again, tm: Default::default() };
    import(&e, d.car, None, vec![Batch::Drives(vec![row])]);
    e.idle().await;
    assert_eq!((seen(), shown(&e, &blind)), ((Some("Home".into()), Some(1000.0)), cost(6.6, "tariff")));
}

/// A drive's last fix long before its end (a tunnel, a garage) does not say where the car stood after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fix_lost_before_the_drives_end_places_no_charge() {
    let d = data();
    let older = d.start().await;
    home(&older, d.car, Some(flat(0.30)));
    older.idle().await;
    assert!(older.stop_writers(Duration::from_secs(30)));
    drop(older);
    let fix = |t_ms: u64, odometer_km: f64| {
        Some(Position { t_ms, lat: HOME.0, lon: HOME.1, odometer_km: Some(odometer_km), ..Position::default() })
    };
    let mut there = drive(d.car, T0 + DAY, 980.0);
    there.end = fix(there.end_ms - 3 * MIN, 998.0);
    let mut back = drive(d.car, T0 + 3 * DAY, 1000.0);
    back.start = fix(back.start_ms + 3 * MIN, 1002.0);
    let below = Charge { position: None, ..d.charge(Source::Live, 0, T0 + 2 * DAY) };
    // (the same with fixes right where it parked, and months between)
    let mut parked = drive(d.car, T0 + 5 * DAY, 1100.0);
    parked.end = fix(parked.end_ms, 1120.0);
    let mut off = drive(d.car, T0 + 90 * DAY, 1120.0);
    off.start = fix(off.start_ms, 1120.0);
    let stood = Charge { position: None, ..d.charge(Source::Live, 0, T0 + 45 * DAY) };
    d.put(&[below.clone(), stood.clone()]);
    d.db.upsert(d.car, &[there, back, parked, off]).unwrap();
    let e = d.start().await;
    assert_eq!((shown(&e, &below), shown(&e, &stood)), (None, cost(6.6, "tariff")));
}

/// A server started again in the middle of a charge keeps the cost of the part stored so far: the rest, once it is
/// stored, is in the cost at once, though the car's data does not go on past the charge yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_logged_charge_that_grows_after_a_start_costs_its_whole() {
    let d = data();
    let older = d.start().await;
    home(&older, d.car, Some(flat(0.30)));
    older.idle().await;
    assert!(older.stop_writers(Duration::from_secs(30)));
    drop(older);
    let whole = d.charge(Source::Live, 0, T0 + DAY);
    let mut part = whole.clone();
    (part.end_ms, part.energy_used_kwh, part.energy_added_kwh) = (part.start_ms + H, Some(11.0), Some(10.0));
    d.put(std::slice::from_ref(&part));
    let e = d.start().await;
    assert_eq!(shown(&e, &part), cost(3.3, "tariff"), "11 kWh at 0.30");

    // the rest comes (settled as the pipeline does, its end not seen yet)
    d.put(std::slice::from_ref(&whole));
    let c = costs::settle(&e, d.car, &whole, &[], "UTC", false).unwrap().unwrap();
    assert_eq!(c.amount, 6.6);
    assert_eq!(shown(&e, &whole), cost(6.6, "tariff"));
    assert_eq!(everywhere(&e, d.car), vec![6.6; 4]);
    // and stays, its end seen
    let kept = costs::settle(&e, d.car, &whole, &[], "UTC", true).unwrap().unwrap();
    assert_eq!((kept.amount, kept.at_ms), (6.6, c.at_ms));
}

/// A damaged day of a charge's curve costs that charge its price, not the ones after it, and the log still has its
/// entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_day_stops_no_other_charge() {
    let d = data();
    let older = d.start().await;
    home(&older, d.car, Some(flat(0.30)));
    older.idle().await;
    assert!(older.stop_writers(Duration::from_secs(30)));
    drop(older);
    // two charges that say no energy: priced by their curves, the first one's cannot be read
    let [bad, good] = [(1, T0 + DAY), (2, T0 + 40 * DAY)].map(|(n, start)| {
        let mut ch = d.charge(TM, n, start);
        (ch.energy_added_kwh, ch.energy_used_kwh) = (None, None);
        let pts: Vec<ChargePoint> = (ch.start_ms..=ch.end_ms)
            .step_by(MIN as usize)
            .map(|t_ms| ChargePoint { t_ms, power_kw: Some(9.0), ..ChargePoint::default() })
            .collect();
        d.db.write_points(d.car, TM, ch.start_ms, ch.end_ms + 1, &pts).unwrap();
        ch
    });
    d.put(&[bad.clone(), good.clone()]);
    // (as they are kept once the server was idle: sealed files; a journal cut short only loses its tail)
    d.db.settle(d.car, u64::MAX).unwrap();
    let Data { db, vault, car, dir } = d;
    drop(db);
    let folder = dir.path().join("data/db/cars").join(car.to_string()).join("seg/charge.teslamate");
    let mut cut = 0;
    for f in std::fs::read_dir(&folder).unwrap() {
        let f = f.unwrap();
        if f.file_name().to_string_lossy().starts_with("2026-01") {
            let len = f.metadata().unwrap().len();
            std::fs::OpenOptions::new().write(true).open(f.path()).unwrap().set_len(len / 2).unwrap();
            cut += 1;
        }
    }
    assert_eq!(cut, 1, "{}", folder.display());
    let db = db::Db::open(&dir.path().join("data"), vault.clone(), db::Options::default()).unwrap();
    let d = Data { db, vault, car, dir };
    assert!(d.db.read_points::<ChargePoint>(car, TM, bad.start_ms, bad.end_ms + 1).is_err(), "the day is damaged");

    let e = d.start().await;
    assert_eq!(d.kept(&bad), None);
    assert_eq!(d.kept(&good), cost(5.4, "tariff"), "18 kWh at 0.30");
    let told: Vec<u64> = e.place_cost_audits().unwrap().iter().map(|a| a.charges).collect();
    assert_eq!(told, [1]);
}

/// Held rows given to a car, stopped part way by a damaged day of it: those on the car by then are priced at once, and
/// the lot can be given again once the day reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_rows_given_only_in_part_are_priced() {
    use engine::rehome::{self, Bundle, HoldAs};
    let d = data();
    let (first, second) = (d.charge(TM, 1, T0 + DAY), d.charge(TM, 2, T0 + 40 * DAY));
    let points = |ch: &Charge, from: u64| -> Vec<ChargePoint> {
        (from..=ch.end_ms)
            .step_by(MIN as usize)
            .map(|t_ms| ChargePoint { t_ms, power_kw: Some(11.0), ..ChargePoint::default() })
            .collect()
    };
    // the car has a part of the second one's curve already, in a day that cannot be read
    d.db.write_points(d.car, TM, second.start_ms, second.end_ms + 1, &points(&second, second.start_ms + H)).unwrap();
    d.db.settle(d.car, u64::MAX).unwrap();
    let folder = d.dir.path().join(format!("data/db/cars/{}/seg/charge.teslamate", d.car));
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
    let e = d.start().await;
    home(&e, d.car, Some(flat(0.30)));
    e.idle().await;

    let lot = rehome::open_lot(&d.db, TM, &HoldAs::default(), false).unwrap();
    for ch in [&first, &second] {
        let mut b = Bundle::new(TM);
        b.spans = vec![(ch.start_ms, ch.end_ms)];
        b.charges = vec![ch.clone()];
        b.points = points(ch, ch.start_ms);
        rehome::hold(&d.db, &lot, b).unwrap();
    }
    assert!(rehome::assign(&e, &lot, d.car).is_err(), "the second one's curve has nowhere to go");
    e.idle().await;
    assert_eq!(rehome::held(&d.db, &lot).unwrap().unwrap().status, "waiting");
    assert_eq!(d.kept(&first), cost(6.6, "tariff"), "22 kWh at 0.30");
    assert_eq!(d.kept(&second), cost(6.6, "tariff"), "its row was on the car before its curve failed");

    for (p, bytes) in &whole {
        std::fs::write(p, bytes).unwrap();
    }
    assert_eq!(rehome::assign(&e, &lot, d.car).unwrap().moved.charges, 2);
    e.idle().await;
    assert_eq!((d.kept(&first), d.kept(&second)), (cost(6.6, "tariff"), cost(6.6, "tariff")));
    let read = d.db.read_points::<ChargePoint>(d.car, TM, second.start_ms, second.end_ms + 1).unwrap();
    assert_eq!(read.len(), 121);
}

/// The entry of a place's new invoice price counts the charges that got a cost from it, not one of before its day.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invoice_prices_entry_counts_only_the_charges_priced() {
    let d = data();
    let (before, after) = (d.charge(TM, 1, T0 + DAY), d.charge(TM, 2, T0 + 10 * DAY));
    d.put(&[before.clone(), after.clone()]);
    // (not started: no run in the background takes the charge first)
    let e = d.open();
    home(&e, d.car, None);
    let session = engine::invoice_prices::InvoiceRate {
        car: d.car,
        charge: after.id,
        start_ms: after.start_ms,
        currency: "EUR".into(),
        per_kwh: 0.40,
    };
    let up = engine::invoice_prices::update(&e, &Vec::from([session])).unwrap();
    assert_eq!((up.charges_priced, up.changes.len()), (1, 1), "{up:?}");
    assert_eq!((shown(&e, &before), shown(&e, &after)), (None, cost(8.8, "tariff")));
}

/// An amount whose currency the import was not told is no cost in the MQTT messages either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtt_tells_the_cost_the_lists_show() {
    let d = data();
    let (mut away, mut own) = (d.charge(TM, 1, T0 + DAY), d.charge(TM, 2, T0 + 2 * DAY));
    (away.cost, own.cost) = (Some(5.0), Some(5.0));
    away.position = Some(Position { lat: 10.0, lon: -140.0, ..Position::default() });
    d.put(&[away.clone(), own.clone()]);
    let e = d.start().await;
    home(&e, d.car, Some(flat(0.30)));
    e.idle().await;
    let mut told: Vec<(u64, Option<f64>)> = Vec::new();
    for p in query::published::drive_charge_events(&e, d.car, T0, T0 + 5 * DAY, 100).unwrap() {
        if let mqtt::Event::ChargeStarted { charge, .. } = p.event {
            told.push((charge.id, charge.cost));
        }
    }
    told.sort_by_key(|x| x.0);
    let amount = |ch: &Charge| (ch.id, shown(&e, ch).map(|c| c.0));
    assert_eq!(told, [(away.id, None), (own.id, Some(6.6))]);
    assert_eq!(told, [amount(&away), amount(&own)], "as on their pages");
}

/// A logged charge whose cost an older server kept over a fraction of it, without a note of what it was over, costs all
/// of its energy at the price it was kept at. One kept over a little less, or over more than it has now, stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cost_left_over_a_fraction_of_a_logged_charge_is_put_over_all_of_it() {
    let d = data();
    let e = d.start().await;
    let pid = home(&e, d.car, Some(flat(0.30)));
    let [cut, near, more] = [1, 2, 3].map(|n| d.charge(Source::Live, 0, T0 + n * DAY));
    d.put(&[cut.clone(), near.clone(), more.clone()]);
    e.place_costs_soon();
    e.idle().await;
    assert_eq!(everywhere(&e, d.car), vec![19.8; 4]);
    save(&e, d.car, pid, price(flat(1.0)));
    e.idle().await;
    let key = format!("car/{}/costs/2026-01", d.car);
    let raw = d.db.kv().get("engine", &key).unwrap().unwrap();
    let mut all: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    for (ch, kwh, amount) in [(&cut, 1.5, 0.45), (&near, 21.9, 6.57), (&more, 30.0, 9.0)] {
        let c = &mut all[ch.id.to_string()];
        c["amount"] = serde_json::json!(amount);
        c["parts"] = serde_json::json!([{ "rate": null, "per_kwh": 0.3, "kwh": kwh, "cost": amount }]);
        assert!(c.as_object_mut().unwrap().remove("of").is_some());
    }
    d.db.kv().put("engine", &key, &serde_json::to_vec(&all).unwrap()).unwrap();
    for _ in 0..2 {
        e.place_costs_soon();
        e.idle().await;
        assert_eq!(shown(&e, &cut), cost(6.6, "tariff"), "22 kWh at the 0.30 it was kept at");
        assert_eq!(query::charges::charge(&e, d.car, cut.id).unwrap().cost_breakdown.parts[0].kwh, Some(22.0));
        assert_eq!(shown(&e, &near), cost(6.57, "tariff"));
        assert_eq!(shown(&e, &more), cost(9.0, "tariff"));
    }
}

/// Live drives and charges an older server stored without a position, though their own seconds have fixes, get it after
/// the update, and a charge its place's price with it. A row whose samples are gone, or give no fix that is used, stays
/// as it was stored, as does everything else of every row. Looked at again, nothing changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_stored_without_the_place_their_samples_have_get_it_and_none_is_lost() {
    let d = data();
    let older = d.start().await;
    let place = home(&older, d.car, Some(flat(0.30)));
    older.idle().await;
    assert!(older.stop_writers(Duration::from_secs(30)));
    drop(older);
    let blind = |day: u64| Charge { position: None, ..d.charge(Source::Live, 0, T0 + day * DAY) };
    let (filled, trimmed, distrusted) = (blind(1), blind(3), blind(5));
    // (its samples have a speed and fixes but no gear: made again, there would be no drive)
    let (there, gone) = (drive(d.car, T0 + 7 * DAY, 1000.0), drive(d.car, T0 + 9 * DAY, 1100.0));
    d.put(&[filled.clone(), trimmed.clone(), distrusted.clone()]);
    d.db.upsert(d.car, &[there.clone(), gone.clone()]).unwrap();
    // a reading every 10 s of the row, from 20 s after its start, `step` degrees north of the one before
    let fixes = |stream: model::Stream, (a, b): (u64, u64), step: f64| {
        let of = |i: u64| model::Sample {
            t_ms: a + 20_000 + i * 10_000,
            lat: Some(HOME.0 + i as f64 * step),
            lon: Some(HOME.1),
            speed_kmh: Some(step * 1e5),
            ..model::Sample::default()
        };
        let v: Vec<model::Sample> = (0..(b - a) / 10_000 - 2).map(of).collect();
        d.db.write_points(d.car, stream, a, b, &v).unwrap();
        v.last().unwrap().clone()
    };
    fixes(model::Stream::TeslaApi, (filled.start_ms, filled.end_ms), 0.0);
    fixes(model::Stream::Smo, (distrusted.start_ms, distrusted.end_ms), 0.0);
    let last = fixes(model::Stream::TeslaApi, (there.start_ms, there.end_ms), 0.0005);
    let word = serde_json::json!({ "trusted": false, "to_ms": T0 + 20 * DAY });
    d.db.kv().put("engine", &format!("car/{}/smo_gps", d.car), &serde_json::to_vec(&word).unwrap()).unwrap();

    for _ in 0..2 {
        d.db.kv().delete("engine", &format!("car/{}/stream_checked", d.car)).unwrap();
        let e = d.start().await;
        assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        let charge = |ch: &Charge| d.db.get::<Charge>(d.car, ch.id).unwrap().expect("the charge is kept");
        let got = charge(&filled);
        let p = got.position.clone().expect("its own first fix");
        assert_eq!((p.t_ms, p.lat, p.lon), (filled.start_ms + 20_000, HOME.0, HOME.1));
        assert_eq!(got, Charge { position: Some(p), place: Some(place), ..filled.clone() });
        assert_eq!(shown(&e, &filled), cost(6.6, "tariff"), "22 kWh at 0.30");
        assert_eq!(charge(&trimmed), trimmed, "no samples");
        assert_eq!(charge(&distrusted), distrusted, "SMO's fixes are not used");

        let drive = |x: &model::Drive| d.db.get::<model::Drive>(d.car, x.id).unwrap().expect("the drive is kept");
        let got = drive(&there);
        let (start, end) = (got.start.clone().unwrap(), got.end.clone().unwrap());
        assert_eq!((start.t_ms, start.lat), (there.start_ms + 20_000, HOME.0));
        assert!(end.t_ms == last.t_ms && (end.lat - last.lat.unwrap()).abs() < 1e-6, "{end:?}");
        let want = model::Drive { start: Some(start), end: Some(end), start_place: Some(place), ..there.clone() };
        assert_eq!(got, want);
        assert_eq!(drive(&gone), gone, "no samples");
        assert!(e.stop_writers(Duration::from_secs(30)));
    }
}
