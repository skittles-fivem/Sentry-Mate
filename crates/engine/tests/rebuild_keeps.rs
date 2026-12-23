//! What an owner typed on a charge or a drive, through a rebuild in place of its period (the Charges and Drives pages'
//! button, a car's preferred key changed): the row made again keeps its id, and with it the typed cost or purpose, also
//! when a late log had moved its start, the rebuild was cancelled or the server stopped half way. And what a server
//! before lost so, or priced with a rate's energy left free, put right by itself. Synthetic logs and rows seeded
//! straight into the database; a made-up VIN, the open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dbc::{Mux, Profile, Signal};
use engine::costs::{self, Mode};
use engine::query::places::{Asker, Change, Draft, Patch, Price, Rate};
use engine::query::{self, Paging};
use engine::{Engine, Options, Scope};
use ingest::{Judge, Store};
use model::{CarId, Charge, ChargeKind, Drive, Position, Source};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::sync::Arc;

const KEY: &str = "feedc0ffee42";
const VIN: &[u8; 17] = b"XP7YGCEK0RB000042";
const MIN: u64 = 60_000;
const DAY: u64 = 24 * 60 * MIN;
/// 2026-01-01T00:00:00Z: a month (and a year) begins.
const T0: u64 = 1_767_225_600_000;
/// The logs' minute 0: minute 3 is the first of the new month.
const LOGS_FROM: u64 = T0 - 3 * MIN;
const LAT: f64 = 10.0;
const LON: f64 = -30.0;

fn signal(series: &str) -> &'static Signal {
    Profile::Tesla3Y
        .dbc()
        .messages
        .values()
        .flat_map(|m| m.signals.iter())
        .find(|s| s.series == series || s.name == series)
        .unwrap()
}

fn put_signal(bytes: &mut [u8], sig: &Signal, value: f64) {
    let mut raw = ((value - sig.offset) / sig.factor).round() as i64;
    if raw < 0 {
        raw += 1i64 << sig.length;
    }
    let mut set = |bit: u32, on: bool| {
        if on {
            bytes[(bit >> 3) as usize] |= 1 << (bit & 7);
        }
    };
    if sig.little {
        for i in 0..sig.length {
            set(sig.start + i, (raw >> i) & 1 == 1);
        }
    } else {
        let mut bit = sig.start;
        for i in (0..sig.length).rev() {
            set(bit, (raw >> i) & 1 == 1);
            bit = if bit & 7 == 0 { bit + 15 } else { bit - 1 };
        }
    }
}

/// One frame of the message carrying these series, as a candump line.
fn frame(t_ms: u64, values: &[(&str, f64)]) -> String {
    let first = signal(values[0].0);
    let msg = &Profile::Tesla3Y.dbc().messages[&first.message_id];
    let mut bytes = vec![0u8; msg.size as usize];
    for &(series, v) in values {
        let sig = signal(series);
        if let (Mux::Value(m), Some(i)) = (sig.mux, msg.mux) {
            put_signal(&mut bytes, &msg.signals[i], m as f64);
        }
        put_signal(&mut bytes, sig, v);
    }
    let iface = match msg.bus.as_str() {
        "VehicleBus" => "can0",
        "ChassisBus" => "can1",
        other => panic!("{other}"),
    };
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("({}.{:06}) {iface} {:03X}#{hex}\n", t_ms / 1000, (t_ms % 1000) * 1000, msg.id)
}

#[derive(Clone, Copy, PartialEq)]
enum Minute {
    Parked,
    /// Driving in D at 36 km/h.
    Driving,
    /// Charging at 10 kW.
    Charging,
}

/// Minute `i` from [`LOGS_FROM`], the car `km` further than at first when it begins: its log and sidecar (the first
/// carries the VIN).
fn minute(i: u64, what: Minute, km: f64) -> (String, Vec<u8>, Vec<u8>) {
    let start = LOGS_FROM + i * MIN;
    let mut log = String::from("# canbridge v1 app=test\n");
    if i == 0 {
        let mut pages = [[0u8; 8]; 3];
        pages[0][0] = 0x10;
        pages[0][5..8].copy_from_slice(&VIN[0..3]);
        pages[1][0] = 0x11;
        pages[1][1..8].copy_from_slice(&VIN[3..10]);
        pages[2][0] = 0x12;
        pages[2][1..8].copy_from_slice(&VIN[10..17]);
        for (k, p) in pages.iter().enumerate() {
            let hex: String = p.iter().map(|b| format!("{b:02X}")).collect();
            writeln!(log, "({}.{:06}) can0 405#{hex}", start / 1000, 5000 + k * 1000).unwrap();
        }
    }
    let moving = what == Minute::Driving;
    let charging = what == Minute::Charging;
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        log += &frame(t, &[("DI_gear", if moving { 4.0 } else { 1.0 })]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", if moving { 36.0 } else { 0.0 })]);
        let amps = match what {
            Minute::Parked => 0.5,
            Minute::Driving => 25.0,
            Minute::Charging => -25.0,
        };
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", amps)]);
        log += &frame(t + 3, &[("BMS_uiChargeStatus", if charging { 3.0 } else { 0.0 })]);
        if k % 10 == 0 {
            // (36 km/h is 0.01 km a second, and a degree of longitude about 110 km here)
            let driven = if moving { km + (t - start) as f64 / 1000.0 * 0.01 } else { km };
            log += &frame(t + 4, &[("UI_odometer", 12_345.0 + driven)]);
            log += &frame(t + 5, &[("SOCUI292", 70.0)]);
            log += &frame(t + 5, &[("UI_Range", 200.0)]);
            let lon = LON + driven / 110.0;
            log += &frame(t + 6, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", lon), ("GPSAccuracy04F", 5.0)]);
        }
    }
    let stamp = chrono::DateTime::from_timestamp_millis(start as i64).unwrap().format("%Y%m%dT%H%M%SZ");
    let name = format!("{KEY}_{stamp}_{}.log.xz", i + 1);
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut log.as_bytes(), &mut xz).unwrap();
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + MIN,
        "closed_because": "rotate",
    });
    (name, xz, serde_json::to_vec(&side).unwrap())
}

struct Kit {
    store: Store,
    judge: Judge,
    engine: Engine,
    db: db::Db,
    _dir: tempfile::TempDir,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let engine = Engine::new(db.clone(), store.clone(), Options { workers: 2, ..Options::default() });
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    Kit { store, judge, engine, db, _dir: dir }
}

async fn upload(k: &Kit, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = k.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete);
    k.judge.arrived(name).await.unwrap();
}

async fn send(k: &Kit, i: u64, what: Minute, km: f64) {
    let (name, log, side) = minute(i, what, km);
    upload(k, &name, &log).await;
    upload(k, &format!("{name}.json"), &side).await;
}

/// Minutes 2 to 4 of `what` over the month's begin, parked before and after, without those of `late`.
async fn send_across(k: &Kit, what: Minute, late: &[u64]) {
    for i in (0..7).filter(|i| !late.contains(i)) {
        let km = if what == Minute::Driving { i.clamp(2, 5) as f64 * 0.6 - 1.2 } else { 0.0 };
        send(k, i, if (2..5).contains(&i) { what } else { Minute::Parked }, km).await;
    }
    k.engine.idle().await;
}

fn the_car(k: &Kit) -> CarId {
    k.db.car_for_key(KEY).unwrap().expect("a car for the key")
}

/// A car with no logs, for rows seeded.
fn a_car(k: &Kit) -> CarId {
    k.db.create_car(model::Car {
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
    .id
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

/// A place where the charges are, at `price`.
async fn home(k: &Kit, car: CarId, price: Price) -> model::PlaceId {
    let d = Draft {
        name: "Home".into(),
        kind: "home".into(),
        lat: LAT,
        lon: LON,
        radius_m: 100.0,
        time_zone: Some("UTC".into()),
        prices: Vec::new(),
        price_at: None,
    };
    let s = query::places::create(&k.engine, &Asker::admin(vec![car]), d.with_price(Some(price))).unwrap();
    k.engine.idle().await;
    s.place.id.trim_start_matches('p').parse().unwrap()
}

async fn new_price(k: &Kit, car: CarId, id: model::PlaceId, price: Price) {
    let who = Asker::admin(vec![car]);
    let v = query::places::place(&k.engine, &who, id).unwrap().version;
    let patch = Patch { price: Some(Some(price)), ..Patch::default() };
    assert!(matches!(query::places::update(&k.engine, &who, id, v, patch).unwrap(), Change::Done(_)));
    k.engine.idle().await;
}

/// A logged charge at home, `kwh` into the pack.
fn charge(car: CarId, start: u64, minutes: u64, kwh: f64) -> Charge {
    Charge {
        id: timeline::charge_id(car, start),
        car,
        start_ms: start,
        end_ms: start + minutes * MIN,
        position: Some(Position { t_ms: start, lat: LAT, lon: LON, ..Position::default() }),
        place: None,
        address: None,
        kind: Some(ChargeKind::Ac),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(kwh),
        energy_used_kwh: None,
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

fn drive(car: CarId, start: u64) -> Drive {
    Drive {
        id: timeline::drive_id(car, start),
        car,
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
        energy_used_kwh: Some(1.6),
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source: Source::Live,
        inputs: Default::default(),
        rules_version: timeline::RULES_VERSION,
    }
}

fn put(k: &Kit, ch: &Charge) {
    k.db.upsert(ch.car, std::slice::from_ref(ch)).unwrap();
}

/// A charge settled as the pipeline does once it ended.
fn settle(k: &Kit, ch: &Charge) -> f64 {
    costs::settle(&k.engine, ch.car, ch, &[], "UTC", true).unwrap().unwrap().amount
}

fn type_cost(k: &Kit, ch: &Charge, amount: f64) {
    costs::set_manual(&k.engine, ch.car, ch.id, Mode::Total, amount, "EUR", false).unwrap();
}

/// A charge's amount and where it is from, on its own page.
fn shown(k: &Kit, ch: &Charge) -> Option<(f64, String)> {
    let c = query::charges::charge(&k.engine, ch.car, ch.id).unwrap().charge.cost?;
    Some((c.amount, c.source))
}

fn cost(amount: f64, source: &str) -> Option<(f64, String)> {
    Some((amount, source.into()))
}

/// The car's one charge (its id and start), its cost, and what the list says all of them cost.
fn the_charge(e: &Engine, car: CarId) -> (u64, u64, Option<(f64, String)>, Vec<query::Money>) {
    let v = query::charges::charges(e, &[car], &Default::default(), &Paging::default()).unwrap();
    assert_eq!(v.items.len(), 1, "{:#?}", v.items);
    let c = &v.items[0];
    let cost = c.cost.as_ref().map(|c| (c.amount, c.source.clone()));
    (c.id.parse().unwrap(), c.start_ms, cost, v.totals.cost_by_currency)
}

/// The car's one drive (its id and start), and the purpose and note it shows.
fn the_drive(e: &Engine, car: CarId) -> (u64, u64, Option<(String, String)>) {
    let v = query::drives::drives(e, car, &Default::default(), &Paging::default()).unwrap().body.items;
    assert_eq!(v.len(), 1, "{v:#?}");
    let word = |p: &serde_json::Value, f: &str| p[f].as_str().unwrap_or_default().to_string();
    let purpose = v[0].purpose.as_ref().map(|p| (word(p, "value"), word(p, "note")));
    (v[0].id.parse().unwrap(), v[0].start_ms, purpose)
}

fn give_purpose(k: &Kit, car: CarId, drive: u64) {
    query::logbook::set_purpose(&k.engine, car, drive, "business", None, Some("site visit"), 1).unwrap();
}

fn business() -> Option<(String, String)> {
    Some(("business".into(), "site visit".into()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rebuild_in_place_keeps_the_typed_cost_of_a_charge_whose_start_a_late_log_moved() {
    let k = kit();
    send_across(&k, Minute::Charging, &[2]).await;
    let car = the_car(&k);
    home(&k, car, flat(0.30)).await;
    let (id, start, _, _) = the_charge(&k.engine, car);
    assert!(start >= T0, "it starts in the new month: {start}");
    costs::set_manual(&k.engine, car, id, Mode::Total, 12.5, "EUR", false).unwrap();
    // (the late log moves its start into the month before)
    send(&k, 2, Minute::Charging, 0.0).await;
    k.engine.idle().await;
    let before = the_charge(&k.engine, car);
    assert!(before.1 < T0, "{before:?}");
    assert_eq!((before.0, before.2.clone()), (id, cost(12.5, "manual")));
    assert_ne!(id, timeline::charge_id(car, before.1), "its id is not its start's");

    for cancelled in [false, true] {
        let job = k.engine.rebuild(Scope::car(car)).unwrap();
        if cancelled {
            k.engine.cancel(job.id);
        }
        k.engine.idle().await;
        assert!(!k.engine.rebuild_pending(car));
        assert_eq!(the_charge(&k.engine, car), before, "cancelled: {cancelled}");
    }
    assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    // the place's price it had before the typed one is still behind it
    assert!(costs::clear_manual(&k.engine, car, id).unwrap());
    k.engine.idle().await;
    assert_eq!(the_charge(&k.engine, car).2.map(|c| c.1).as_deref(), Some("tariff"));
}

/// The server stops half way through the rebuild, what it clears gone: the next start finishes it, and gives the drive
/// its id back from what was noted before the clearing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rebuild_in_place_finished_by_the_next_start_keeps_a_drives_purpose() {
    let k = kit();
    send_across(&k, Minute::Driving, &[2]).await;
    let car = the_car(&k);
    let (id, _, _) = the_drive(&k.engine, car);
    give_purpose(&k, car, id);
    send(&k, 2, Minute::Driving, 0.0).await;
    k.engine.idle().await;
    let before = the_drive(&k.engine, car);
    assert_eq!((before.0, before.2.clone()), (id, business()));
    assert_ne!(id, timeline::drive_id(car, before.1), "its id is not its start's");

    k.engine.rebuild_log_pause_for_tests(150);
    let job = k.engine.rebuild(Scope::car(car)).unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while k.engine.job(job.id).unwrap().done < 1 {
        assert!(std::time::Instant::now() < until, "the job never got going");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let e = k.engine.clone();
    let ended = tokio::task::spawn_blocking(move || e.stop_writers(std::time::Duration::from_secs(20))).await.unwrap();
    assert!(ended, "the stop gave up on the engine's writers");
    assert!(k.engine.rebuild_pending(car), "the job was done before the stop: the test proves nothing");

    let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
    again.start().unwrap();
    again.idle().await;
    assert!(!again.rebuild_pending(car));
    assert_eq!(the_drive(&again, car), before);
    assert_eq!(again.stats().failures, 0, "{:?}", again.stats().last_error);
}

/// A server stopped half way through a rebuild in place, the logged charge gone and an import's copy of it, with no
/// cost, shown instead: the next start brings the logged one back with its id and cost, typed or its place's, and the
/// copy is hidden again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_an_imports_copy_stood_in_for_comes_back_with_its_cost_at_the_next_start() {
    for typed in [true, false] {
        let k = kit();
        send_across(&k, Minute::Charging, &[]).await;
        let car = the_car(&k);
        home(&k, car, flat(0.30)).await;
        let (id, start, _, _) = the_charge(&k.engine, car);
        let copy = Charge {
            id: engine::importer::imported_id(car, 1),
            source: Source::Teslamate,
            rules_version: 0,
            ..charge(car, start, 2, 0.5)
        };
        put(&k, &copy);
        if typed {
            costs::set_manual(&k.engine, car, id, Mode::Total, 12.5, "EUR", false).unwrap();
        }
        let before = the_charge(&k.engine, car);
        let source = before.2.as_ref().map(|c| c.1.as_str());
        assert_eq!((before.0, source), (id, Some(if typed { "manual" } else { "tariff" })));

        k.engine.rebuild_log_pause_for_tests(150);
        let job = k.engine.rebuild(Scope::car(car)).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while k.engine.job(job.id).unwrap().done < 1 {
            assert!(std::time::Instant::now() < until, "the job never got going");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let e = k.engine.clone();
        let stop = move || e.stop_writers(std::time::Duration::from_secs(20));
        assert!(tokio::task::spawn_blocking(stop).await.unwrap(), "the stop gave up on the engine's writers");
        assert!(k.engine.rebuild_pending(car), "the job was done before the stop: the test proves nothing");

        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        again.idle().await;
        assert!(!again.rebuild_pending(car));
        assert_eq!(the_charge(&again, car), before, "typed: {typed}");
        assert_eq!(again.stats().failures, 0, "{:?}", again.stats().last_error);
    }
}

/// What an older server's rebuild in place left: a typed cost, and a purpose, under the id the row had before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_was_typed_under_an_id_a_rebuild_took_comes_back_in_the_background() {
    let k = kit();
    let car = a_car(&k);
    let pid = home(&k, car, flat(0.30)).await;
    // two made again, one five minutes earlier and one a minute later; one whose new row got another typed cost since;
    // and one no charge is near any more
    let had: Vec<Charge> = (1..5).map(|d| charge(car, T0 + d * DAY, 60, 20.0)).collect();
    for ch in &had {
        put(&k, ch);
        assert_eq!(settle(&k, ch), 6.0);
        type_cost(&k, ch, 12.5);
    }
    new_price(&k, car, pid, flat(0.50)).await;
    k.db.delete::<Charge>(car, &had.iter().map(|c| c.id).collect::<Vec<_>>()).unwrap();
    let at = |i: usize, from: u64, minutes: u64| charge(car, had[i].start_ms - 5 * MIN + from * MIN, minutes, 20.0);
    let now = [at(0, 0, 65), at(1, 6, 59), at(2, 0, 65), at(3, 180, 60)];
    for ch in &now {
        put(&k, ch);
        assert_eq!(settle(&k, ch), 10.0, "settled anew, the typed cost out of sight");
    }
    type_cost(&k, &now[2], 9.0);
    // two that a late log joined, both typed: the first one's cost is the one shown, though typed before the other's
    let joined = charge(car, T0 + 5 * DAY, 60, 20.0);
    put(&k, &joined);
    type_cost(&k, &joined, 7.0);
    let second = charge(car, joined.start_ms + 40 * MIN, 20, 5.0);
    put(&k, &second);
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    type_cost(&k, &second, 3.0);
    k.db.delete::<Charge>(car, &[second.id]).unwrap();
    let d = drive(car, T0 + 6 * DAY);
    k.db.upsert(car, std::slice::from_ref(&d)).unwrap();
    give_purpose(&k, car, d.id);
    k.db.delete::<Drive>(car, &[d.id]).unwrap();
    k.db.upsert(car, &[drive(car, d.start_ms - 5 * MIN)]).unwrap();
    assert_eq!(the_drive(&k.engine, car).2, None, "out of sight");

    // (as a start does)
    k.engine.place_costs_soon();
    k.engine.idle().await;
    assert_eq!(shown(&k, &now[0]), cost(12.5, "manual"));
    assert_eq!(shown(&k, &now[1]), cost(12.5, "manual"));
    assert_eq!(shown(&k, &now[2]), cost(9.0, "manual"), "the one typed last stays");
    assert_eq!(shown(&k, &joined), cost(7.0, "manual"), "the one shown stays");
    assert_eq!(shown(&k, &now[3]), cost(10.0, "tariff"), "another charge");
    assert_eq!(the_drive(&k.engine, car).2, business());
    // the price it was settled at before the typed cost came along behind it
    assert!(costs::clear_manual(&k.engine, car, now[0].id).unwrap());
    k.engine.idle().await;
    assert_eq!(shown(&k, &now[0]), cost(6.0, "tariff"));
}

/// The amount kept of a typed cost under the id of `ch`, its charge there or not.
fn typed_under(k: &Kit, ch: &Charge) -> Option<f64> {
    let raw = k.db.kv().get("engine", &format!("car/{}/costs/2026-01", ch.car)).unwrap()?;
    let all: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    let c = &all[ch.id.to_string()];
    if c["source"] == "manual" { c["amount"].as_f64() } else { None }
}

/// Every place's price looked at, as a start does, twice.
async fn two_starts(k: &Kit) {
    for _ in 0..2 {
        k.engine.place_costs_soon();
        k.engine.idle().await;
    }
}

/// Two charges, and two drives, that a late log joined, each with what its owner typed: what is taken off the one there
/// is now is not followed by what was typed on the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_was_taken_off_does_not_come_back_as_that_of_a_row_joined_with_it() {
    let k = kit();
    let car = a_car(&k);
    home(&k, car, flat(0.30)).await;
    let first = charge(car, T0 + DAY, 20, 5.0);
    let second = charge(car, first.start_ms + 40 * MIN, 20, 5.0);
    for (ch, amount) in [(&first, 7.0), (&second, 3.0)] {
        put(&k, ch);
        assert_eq!(settle(&k, ch), 1.5);
        type_cost(&k, ch, amount);
    }
    k.db.delete::<Charge>(car, &[second.id]).unwrap();
    let joined = Charge { end_ms: second.end_ms, energy_added_kwh: Some(20.0), ..first.clone() };
    put(&k, &joined);

    let a = drive(car, T0 + 2 * DAY);
    let b = drive(car, a.start_ms + 35 * MIN);
    k.db.upsert(car, &[a.clone(), b.clone()]).unwrap();
    query::logbook::set_purpose(&k.engine, car, a.id, "private", None, None, 1).unwrap();
    give_purpose(&k, car, b.id);
    k.db.delete::<Drive>(car, &[b.id]).unwrap();
    k.db.upsert(car, &[Drive { end_ms: b.end_ms, ..a.clone() }]).unwrap();

    two_starts(&k).await;
    assert_eq!(shown(&k, &joined), cost(7.0, "manual"));
    assert_eq!(the_drive(&k.engine, car).2, Some(("private".into(), String::new())));

    assert!(costs::clear_manual(&k.engine, car, joined.id).unwrap());
    assert!(query::logbook::clear_purpose(&k.engine, car, a.id).unwrap());
    two_starts(&k).await;
    assert_eq!(shown(&k, &joined), cost(6.0, "tariff"), "its place's price, of the whole");
    assert_eq!(the_drive(&k.engine, car).2, None);

    // typed anew and taken off again: the same
    type_cost(&k, &joined, 8.0);
    two_starts(&k).await;
    assert_eq!(shown(&k, &joined), cost(8.0, "manual"));
    assert!(costs::clear_manual(&k.engine, car, joined.id).unwrap());
    two_starts(&k).await;
    assert_eq!(shown(&k, &joined), cost(6.0, "tariff"));

    // the other charge there again has what was typed on it
    put(&k, &second);
    assert_eq!(shown(&k, &second), cost(3.0, "manual"));
}

/// Two typed costs under ids no charge has, both of what is one charge now: the one typed last is its cost, the other
/// is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn of_two_typed_costs_that_belong_to_one_charge_now_none_is_lost() {
    let k = kit();
    let car = a_car(&k);
    home(&k, car, flat(0.30)).await;
    let mut all = Vec::new();
    for (day, second_last) in [(1, true), (2, false)] {
        let first = charge(car, T0 + day * DAY, 20, 5.0);
        let second = charge(car, first.start_ms + 40 * MIN, 20, 5.0);
        k.db.upsert(car, &[first.clone(), second.clone()]).unwrap();
        let (early, late) = if second_last { (first.clone(), second) } else { (second, first.clone()) };
        type_cost(&k, &early, 7.0);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        type_cost(&k, &late, 3.0);
        k.db.delete::<Charge>(car, &[early.id, late.id]).unwrap();
        let joined = charge(car, first.start_ms - 5 * MIN, 65, 20.0);
        put(&k, &joined);
        assert_eq!(settle(&k, &joined), 6.0, "settled anew, the typed costs out of sight");
        all.push((early, late, joined));
    }
    two_starts(&k).await;
    for (early, late, joined) in &all {
        assert_eq!(shown(&k, joined), cost(3.0, "manual"), "the one typed last");
        assert_eq!((typed_under(&k, early), typed_under(&k, late)), (Some(7.0), None), "the other is kept");
        assert!(costs::clear_manual(&k.engine, car, joined.id).unwrap());
    }
    two_starts(&k).await;
    for (early, _, joined) in &all {
        assert_eq!(shown(&k, joined), cost(6.0, "tariff"));
        assert_eq!(typed_under(&k, early), Some(7.0));
    }
}

/// Writes the cost kept of `ch` as a server before worked it out: its rate's energy free, `amount` in all.
fn left_free(k: &Kit, ch: &Charge, amount: f64) {
    let key = format!("car/{}/costs/2026-01", ch.car);
    let raw = k.db.kv().get("engine", &key).unwrap().unwrap();
    let mut all: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    let c = &mut all[ch.id.to_string()];
    assert_eq!(c["parts"][0]["rate"], "Peak", "{c}");
    c["parts"][0]["per_kwh"] = serde_json::json!(0.0);
    c["parts"][0]["cost"] = serde_json::json!(0.0);
    c["amount"] = serde_json::json!(amount);
    k.db.kv().put("engine", &key, &serde_json::to_vec(&all).unwrap()).unwrap();
}

/// Servers before charged the kWh of a rate without a price per kWh nothing: such a cost is worked out again, once, and
/// no other is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cost_that_left_a_rates_energy_free_is_worked_out_again_once() {
    let k = kit();
    let car = a_car(&k);
    let peak = Rate {
        name: "Peak".into(),
        per_kwh: None,
        per_minute: Some(0.10),
        days: "all".into(),
        from: "16:00".into(),
        to: "21:00".into(),
    };
    home(&k, car, Price { rates: vec![peak], ..flat(0.30) }).await;
    // 40 kWh in two hours from 17:00: 12.00 for the energy and 12.00 for the minutes
    let all: Vec<Charge> = (1..4).map(|d| charge(car, T0 + d * DAY + 17 * 60 * MIN, 120, 40.0)).collect();
    for ch in &all {
        put(&k, ch);
        assert_eq!(settle(&k, ch), 24.0);
    }
    left_free(&k, &all[0], 12.0);
    // (kept at another price per minute: not this fault alone)
    left_free(&k, &all[1], 7.0);
    // (behind a typed cost)
    left_free(&k, &all[2], 12.0);
    type_cost(&k, &all[2], 5.0);
    // (as the update's first start finds it)
    k.db.kv().delete("place-costs", "free-rates-mended").unwrap();
    k.engine.place_costs_soon();
    k.engine.idle().await;
    assert_eq!(shown(&k, &all[0]), cost(24.0, "tariff"));
    assert_eq!(shown(&k, &all[1]), cost(7.0, "tariff"));
    assert_eq!(shown(&k, &all[2]), cost(5.0, "manual"));
    assert!(costs::clear_manual(&k.engine, car, all[2].id).unwrap());
    k.engine.idle().await;
    assert_eq!(shown(&k, &all[2]), cost(24.0, "tariff"));

    // done once: one kept so later is an owner's price
    left_free(&k, &all[0], 12.0);
    k.engine.place_costs_soon();
    k.engine.idle().await;
    assert_eq!(shown(&k, &all[0]), cost(12.0, "tariff"));
}
