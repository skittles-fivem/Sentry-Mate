#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A Wall Connector session is counted once: the parts of a charge share its energy on their pages, and of two periods
//! in a row only the one it starts in has it. Its cost goes by the hours and minutes of its charges, each counted once.
//! Through the real router (web::testkit); every name and number is made up, and the connector is never read (its
//! sessions are written as its poller would).

use engine::Engine;
use engine::placing::PlaceExtra;
use engine::query::places::{Price, Rate};
use model::{CarId, Charge, PlaceId};
use serde_json::{Value, json};
use std::sync::Arc;
use web::resources::wall_connector::WallConnectorService;
use web::testkit::{Client, TestServer};

const H: u64 = 3_600_000;
/// 2026-05-29, midnight UTC.
const MIDNIGHT: u64 = 1_780_012_800_000;

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

struct World {
    s: TestServer,
    svc: Arc<WallConnectorService>,
    db: db::Db,
    car: CarId,
    home: PlaceId,
    connector: String,
    _dir: tempfile::TempDir,
}

/// One car, its home (0.25 USD per kWh) and the connector there.
async fn world() -> World {
    world_at(None).await
}

/// [`world`], its home at the price `given` (in UTC).
async fn world_at(given: Option<Price>) -> World {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, engine::Options { workers: 1, ..engine::Options::default() });
    engine.start().unwrap();
    let car = engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: None,
            model: Some('3'),
            year: Some(2023),
            display_name: Some("Made-up Car".into()),
        })
        .unwrap();
    let price = model::PricePlan { currency: "USD".into(), per_kwh: 0.25, rates: vec![], session_fee: None };
    let home = db
        .add_place(model::Place {
            id: 0,
            name: "Made-up home".into(),
            kind: model::PlaceKind::Home,
            lat: 10.0,
            lon: -30.0,
            radius_m: 200.0,
            price: Some(price),
        })
        .unwrap()
        .id;
    if given.is_some() {
        let extra = PlaceExtra { time_zone: Some("UTC".into()), price: given, ..PlaceExtra::default() };
        engine::placing::set_extra(&db, home, Some(&extra)).unwrap();
    }
    engine.places_changed();
    let svc = Arc::new(web::resources::wall_connector::service_with(&data, v, wallconnector::Options::default()));
    let draft =
        wallconnector::Draft { name: "Garage".into(), host: "127.0.0.1".into(), cars: vec![car], place: Some(home) };
    let connector = svc.add(draft).unwrap().id;
    let (d2, s2) = (db.clone(), svc.clone());
    let s =
        TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(engine)).service(s2)).await;
    World { s, svc, db, car, home, connector, _dir: dir }
}

impl World {
    /// An AC charge at home from `start` for `hours`.
    fn charge(&self, start: u64, hours: u64, pack_kwh: Option<f64>) {
        let ch = Charge {
            id: start,
            car: self.car,
            start_ms: start,
            end_ms: start + hours * H,
            position: Some(model::Position { lat: 10.0, lon: -30.0, ..model::Position::default() }),
            place: Some(self.home),
            address: None,
            kind: Some(model::ChargeKind::Ac),
            energy_added_kwh: pack_kwh,
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: None,
            end_soc: None,
            start_range_km: None,
            end_range_km: None,
            power_max_kw: Some(7.7),
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: model::Source::Live,
            inputs: Default::default(),
            charger_phases_max: None,
            charger_voltage_max_v: None,
            rules_version: 0,
        };
        self.db.upsert(self.car, &[ch]).unwrap();
    }

    /// What a charge at home took into the pack from `start` for `hours`, a point a minute: a steady `kw`.
    fn curve(&self, start: u64, hours: u64, kw: f64) {
        let end = start + hours * H;
        let points: Vec<model::ChargePoint> = (start..=end)
            .step_by(60_000)
            .map(|t_ms| model::ChargePoint { t_ms, power_kw: Some(kw), ..Default::default() })
            .collect();
        self.db.write_points(self.car, model::Source::Live, start, end + 1, &points).unwrap();
    }

    /// A session of the connector from `start` for `hours`, `kwh` from the wall at 32 A.
    fn session(&self, start: u64, hours: u64, kwh: f64) {
        let mut s = wallconnector::Session::start(&self.connector, start);
        let v = wallconnector::Vitals {
            contactor_closed: Some(true),
            vehicle_connected: Some(true),
            vehicle_current_a: Some(32.0),
            grid_v: Some(240.0),
            session_energy_wh: Some(kwh * 1000.0),
            ..Default::default()
        };
        s.add(start, &wallconnector::Vitals { session_energy_wh: Some(0.0), session_s: Some(0), ..v.clone() });
        s.add(start + hours * H - 60_000, &wallconnector::Vitals { session_s: Some(hours * 3_600 - 60), ..v });
        s.end(start + hours * H);
        self.svc.store().put_session(&s).unwrap();
    }
}

/// What the Wall Connector's part of the page of the charge that began at `start` says it cost.
async fn on_page(w: &World, admin: &mut Client, start: u64) -> f64 {
    let r = admin.get(&format!("/api/v1/cars/c{}/charges/{start}", w.car)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let wall = r.json()["wall_connector"].clone();
    wall["cost"].as_f64().unwrap_or_else(|| panic!("{wall}"))
}

/// What the report of a period says each session cost, oldest first, and all of them.
async fn in_report(admin: &mut Client, from: u64, to: u64) -> (Vec<f64>, f64) {
    let r = admin.get(&format!("/api/v1/wall-connector-report?from_ms={from}&to_ms={to}")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let rep = r.json();
    let mut items: Vec<(u64, f64)> = rep["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["start_ms"].as_u64().unwrap(), x["cost"].as_f64().unwrap()))
        .collect();
    items.sort_by_key(|x| x.0);
    (items.into_iter().map(|x| x.1).collect(), rep["totals"]["cost"].as_f64().unwrap())
}

/// With prices by the hour each kWh costs what its hour does, on the charge's page and in the report alike: a charge
/// out of the dear hours, one into them, one stored in two parts, and one the connector has in two sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sessions_energy_is_priced_by_the_hours_its_charges_took_it_in() {
    let peak = Rate {
        name: "Peak".into(),
        per_kwh: Some(0.5),
        per_minute: None,
        days: "all".into(),
        from: "16:00".into(),
        to: "21:00".into(),
    };
    let price = Price {
        currency: "USD".into(),
        per_kwh: Some(0.1),
        per_minute: None,
        rates: vec![peak],
        session_fee: None,
        tiers: None,
    };
    let w = world_at(Some(price)).await;
    // (the wall gives 5 kW, the pack takes 4.5 of them)
    let charge = |start: u64, hours: u64| {
        w.charge(start, hours, Some(4.5 * hours as f64));
        w.curve(start, hours, 4.5);
    };
    let day = |n: u64, hour: u64| MIDNIGHT - n * 24 * H + hour * H;
    // 20:00 to 04:00: 5 kWh at 0.50 and 35 at 0.10
    w.session(day(9, 20), 8, 40.0);
    charge(day(9, 20), 8);
    // 15:00 to 19:00: 5 kWh at 0.10 and 15 at 0.50
    w.session(day(7, 15), 4, 20.0);
    charge(day(7, 15), 4);
    // 19:00 to 24:00, in two parts: 10 kWh at 0.50, then 15 at 0.10
    w.session(day(5, 19), 5, 25.0);
    charge(day(5, 19), 2);
    charge(day(5, 21), 3);
    // 20:00 to 24:00, in two sessions: 5 kWh at 0.50 and 5 at 0.10, then 10 at 0.10
    w.session(day(3, 20), 2, 10.0);
    w.session(day(3, 22), 2, 10.0);
    charge(day(3, 20), 4);
    let mut admin = w.s.admin().await;
    let mut pages = Vec::new();
    for start in [day(9, 20), day(7, 15), day(5, 19), day(5, 21), day(3, 20)] {
        pages.push(on_page(&w, &mut admin, start).await);
    }
    assert_eq!(pages, [6.0, 8.0, 5.0, 1.5, 4.0]);
    let (sessions, all) = in_report(&mut admin, day(10, 0), MIDNIGHT).await;
    assert_eq!((sessions, all), (vec![6.0, 8.0, 6.5, 3.0, 1.0], 24.5));
    w.svc.stop();
}

/// A charge's minutes and session fee are paid once: shared out over the two sessions it went on in, and those of both
/// parts of a charge stored in two in their one session. A period with one of the two sessions has that one's share.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charges_minutes_and_session_fee_are_paid_once() {
    let price = Price {
        currency: "USD".into(),
        per_kwh: None,
        per_minute: Some(0.1),
        rates: vec![],
        session_fee: Some(0.5),
        tiers: None,
    };
    let w = world_at(Some(price)).await;
    // 4 hours over two sessions of 2: 24.00 and the fee, which the first one has
    let cut = MIDNIGHT - 5 * 24 * H;
    w.session(cut, 2, 10.0);
    w.session(cut + 2 * H, 2, 10.0);
    w.charge(cut, 4, Some(18.0));
    // one session of 5 hours, its charge in parts of 3 and 2: 18.00 and 12.00, a fee each as on the Charges page
    let split = MIDNIGHT - 3 * 24 * H;
    w.session(split, 5, 25.0);
    w.charge(split, 3, Some(13.5));
    w.charge(split + 3 * H, 2, Some(9.0));
    let mut admin = w.s.admin().await;
    let mut pages = Vec::new();
    for start in [cut, split, split + 3 * H] {
        pages.push(on_page(&w, &mut admin, start).await);
    }
    assert_eq!(pages, [24.5, 18.5, 12.5]);
    assert_eq!(in_report(&mut admin, cut, MIDNIGHT).await, (vec![12.5, 12.0, 31.0], 55.5));
    assert_eq!(in_report(&mut admin, cut + H, split).await, (vec![12.0], 12.0));
    w.svc.stop();
}

/// A part whose energy into the pack is not known: the parts share the session by their time in it, and their costs add
/// up to the session's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_parts_of_a_charge_share_the_sessions_energy_by_time_when_one_has_none() {
    let w = world().await;
    let day = MIDNIGHT - 10 * H;
    w.session(day, 3, 21.0);
    w.charge(day, 1, None);
    w.charge(day + 3 * H / 2, 1, Some(6.0));
    let mut admin = w.s.admin().await;
    let mut wall = Vec::new();
    for part in [day, day + 3 * H / 2] {
        let r = admin.get(&format!("/api/v1/cars/c{}/charges/{part}", w.car)).await;
        assert_eq!(r.status, 200, "{}", r.text());
        wall.push(r.json()["wall_connector"].clone());
    }
    for x in &wall {
        assert!((x["energy_kwh"].as_f64().unwrap() - 10.5).abs() < 1e-6, "{x}");
    }
    assert_eq!((wall[0]["efficiency"].clone(), wall[1]["efficiency"].clone()), (Value::Null, json!(0.5714)));
    let cost: f64 = wall.iter().map(|x| x["cost"].as_f64().unwrap()).sum();
    assert!((cost - 21.0 * 0.25).abs() < 0.02, "{wall:?}");
    w.svc.stop();
}

/// A session from 22:00 to 05:00 is in the period (and the bucket) it starts in, whole, and not in the next one: two
/// periods in a row add up to the two as one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_over_the_edge_of_two_periods_is_in_the_first_alone() {
    let w = world().await;
    let start = MIDNIGHT - 2 * H;
    w.session(start, 7, 50.0);
    w.charge(start, 7, Some(46.0));
    w.session(MIDNIGHT + 12 * H, 1, 7.0);
    w.charge(MIDNIGHT + 12 * H, 1, Some(6.4));
    let mut admin = w.s.admin().await;
    let mut rep = Vec::new();
    for (from, to) in
        [(MIDNIGHT - 24 * H, MIDNIGHT), (MIDNIGHT, MIDNIGHT + 24 * H), (MIDNIGHT - 24 * H, MIDNIGHT + 24 * H)]
    {
        let r = admin.get(&format!("/api/v1/wall-connector-report?from_ms={from}&to_ms={to}")).await;
        assert_eq!(r.status, 200, "{}", r.text());
        rep.push(r.json());
    }
    let sums = |r: &Value| {
        let t = &r["totals"];
        (t["sessions"].as_u64().unwrap(), t["energy_kwh"].as_f64().unwrap(), t["cost"].as_f64().unwrap())
    };
    assert_eq!(rep.iter().map(sums).collect::<Vec<_>>(), [(1, 50.0, 12.5), (1, 7.0, 1.75), (2, 57.0, 14.25)]);
    let days = |r: &Value| -> Vec<(String, f64)> {
        r["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| (b["key"].as_str().unwrap().to_string(), b["energy_kwh"].as_f64().unwrap()))
            .collect()
    };
    let (first, second) = (("2026-05-28".to_string(), 50.0), ("2026-05-29".to_string(), 7.0));
    assert_eq!(days(&rep[0]), std::slice::from_ref(&first));
    assert_eq!(days(&rep[1]), std::slice::from_ref(&second));
    assert_eq!(days(&rep[2]), [first, second]);
    w.svc.stop();
}
