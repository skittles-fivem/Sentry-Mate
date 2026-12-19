//! What an owner typed, and the cost a charge was settled at, through a rebuild that moves a charge or a drive: its
//! start into another month, a charge split in two, one that grew behind a typed cost; and the cost shown before a
//! charge is settled. Synthetic logs and rows seeded straight into the database; a made-up VIN, the open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dbc::{Mux, Profile, Signal};
use engine::costs::{self, Mode};
use engine::query::places::{Asker, Change, Draft, Patch, Price, Rate};
use engine::query::{self, Paging};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use model::{CarId, Charge, ChargeKind, ChargePoint, Drive, Position, Source};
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

/// A charge's amount and where it is from, on its own page.
fn shown(k: &Kit, ch: &Charge) -> Option<(f64, String)> {
    let c = query::charges::charge(&k.engine, ch.car, ch.id).unwrap().charge.cost?;
    Some((c.amount, c.source))
}

fn cost(amount: f64, source: &str) -> Option<(f64, String)> {
    Some((amount, source.into()))
}

/// The car's charges, oldest first.
fn charges(k: &Kit, car: CarId) -> Vec<query::charges::ChargeView> {
    let mut v = query::charges::charges(&k.engine, &[car], &Default::default(), &Paging::default()).unwrap().items;
    v.sort_by_key(|c| c.start_ms);
    v
}

/// The car's one drive, and the purpose and note it shows.
fn the_drive(k: &Kit, car: CarId) -> (u64, u64, Option<(String, String)>) {
    let v = query::drives::drives(&k.engine, car, &Default::default(), &Paging::default()).unwrap().body.items;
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
async fn a_late_log_that_moves_a_start_into_the_month_before_takes_what_was_typed_along() {
    let k = kit();
    send_across(&k, Minute::Charging, &[2]).await;
    let car = the_car(&k);
    let cs = charges(&k, car);
    assert_eq!(cs.len(), 1, "{cs:#?}");
    assert!(cs[0].start_ms >= T0, "it starts in the new month: {}", cs[0].start_ms);
    costs::set_manual(&k.engine, car, cs[0].id.parse().unwrap(), Mode::Total, 12.5, "EUR", false).unwrap();
    send(&k, 2, Minute::Charging, 0.0).await;
    k.engine.idle().await;
    let after = charges(&k, car);
    assert_eq!(after.len(), 1, "{after:#?}");
    assert!(after[0].start_ms < T0, "it starts in the month before now: {}", after[0].start_ms);
    let c = after[0].cost.as_ref().expect("the typed cost");
    assert_eq!((c.amount, c.source.as_str()), (12.5, "manual"));

    // a drive's purpose the same
    let k = kit();
    send_across(&k, Minute::Driving, &[2]).await;
    let car = the_car(&k);
    let (id, start, _) = the_drive(&k, car);
    assert!(start >= T0, "it starts in the new month: {start}");
    give_purpose(&k, car, id);
    send(&k, 2, Minute::Driving, 0.0).await;
    k.engine.idle().await;
    let (_, start, purpose) = the_drive(&k, car);
    assert!(start < T0, "it starts in the month before now: {start}");
    assert_eq!(purpose, business());
}

async fn full_rebuild(k: &Kit, car: CarId) {
    k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
    for _ in 0..6000 {
        let r = k.engine.full_rebuild_status().unwrap().unwrap();
        if !r.running() {
            assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
            k.engine.idle().await;
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the full rebuild did not end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_rebuild_that_moves_a_start_into_the_month_before_takes_what_was_typed_along() {
    // (the history in use has the charge and the drive from the new month's first second on, as rules of before left
    // them; its logs begin it a minute earlier)
    let k = kit();
    send_across(&k, Minute::Charging, &[]).await;
    let car = the_car(&k);
    let mut ch: Charge = k.db.list::<Charge>(car, &db::Query::default()).unwrap().items.remove(0);
    assert!(ch.start_ms < T0);
    k.db.delete::<Charge>(car, &[ch.id]).unwrap();
    (ch.start_ms, ch.id) = (T0, timeline::charge_id(car, T0));
    put(&k, &ch);
    costs::set_manual(&k.engine, car, ch.id, Mode::Total, 12.5, "EUR", false).unwrap();
    full_rebuild(&k, car).await;
    let after = charges(&k, car);
    assert_eq!((after.len(), after[0].id.clone()), (1, ch.id.to_string()), "{after:#?}");
    assert!(after[0].start_ms < T0);
    assert_eq!(shown(&k, &ch), cost(12.5, "manual"));

    let k = kit();
    send_across(&k, Minute::Driving, &[]).await;
    let car = the_car(&k);
    let mut d: Drive = k.db.list::<Drive>(car, &db::Query::default()).unwrap().items.remove(0);
    assert!(d.start_ms < T0);
    k.db.delete::<Drive>(car, &[d.id]).unwrap();
    (d.start_ms, d.id) = (T0, timeline::drive_id(car, T0));
    k.db.upsert(car, std::slice::from_ref(&d)).unwrap();
    give_purpose(&k, car, d.id);
    full_rebuild(&k, car).await;
    let (id, start, purpose) = the_drive(&k, car);
    assert_eq!((id, purpose), (d.id, business()));
    assert!(start < T0);
}

/// What an older server left: the charge's typed cost, and the drive's purpose, by the month each started in before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cost_and_a_purpose_left_in_another_month_are_put_right_in_the_background() {
    let k = kit();
    let car = a_car(&k);
    let pid = home(&k, car, flat(0.30)).await;
    let (feb, mar) = (T0 + 31 * DAY, T0 + 59 * DAY);
    // one settled at 0.30, the place's price another since
    let mut kept = charge(car, mar + 20_000, 60, 20.0);
    put(&k, &kept);
    assert_eq!(settle(&k, &kept), 6.0);
    new_price(&k, car, pid, flat(0.50)).await;
    kept.start_ms = mar - 10_000;
    put(&k, &kept);
    // one with a typed cost
    let mut ch = charge(car, feb + 20_000, 60, 20.0);
    put(&k, &ch);
    assert_eq!(settle(&k, &ch), 10.0);
    costs::set_manual(&k.engine, car, ch.id, Mode::Total, 12.5, "EUR", false).unwrap();
    ch.start_ms = feb - 10_000;
    put(&k, &ch);
    assert_eq!(settle(&k, &ch), 10.0, "the older server priced it again in its new month");
    assert_eq!(shown(&k, &ch), cost(10.0, "tariff"));
    let mut d = drive(car, mar + 5 * MIN);
    k.db.upsert(car, std::slice::from_ref(&d)).unwrap();
    give_purpose(&k, car, d.id);
    d.start_ms = mar - 5 * MIN;
    k.db.upsert(car, std::slice::from_ref(&d)).unwrap();
    assert_eq!(the_drive(&k, car).2, None, "out of sight");

    // (as a start does)
    k.engine.place_costs_soon();
    k.engine.idle().await;
    assert_eq!(shown(&k, &ch), cost(12.5, "manual"));
    assert_eq!(shown(&k, &kept), cost(6.0, "tariff"));
    assert_eq!(the_drive(&k, car).2, business());
    // the place's price it had before the typed one is still there behind it
    assert!(costs::clear_manual(&k.engine, car, ch.id).unwrap());
    k.engine.idle().await;
    assert_eq!(shown(&k, &ch), cost(10.0, "tariff"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_logs_that_split_a_settled_charge_split_its_cost() {
    let k = kit();
    let what = |i: u64| if [1, 2, 7, 8].contains(&i) { Minute::Charging } else { Minute::Parked };
    // the first log makes the car; its four minutes between the two stretches are missing
    send(&k, 0, Minute::Parked, 0.0).await;
    k.engine.idle().await;
    let car = the_car(&k);
    home(&k, car, flat(10.0)).await;
    for i in [1, 2, 7, 8, 9, 10, 11, 12, 13] {
        send(&k, i, what(i), 0.0).await;
    }
    k.engine.idle().await;
    let one = charges(&k, car);
    assert_eq!(one.len(), 1, "{one:#?}");
    let whole = one[0].cost.as_ref().expect("settled").amount;
    // (nothing says yet that it stopped: its curve goes on across the missing minutes)
    assert!((whole - 13.33).abs() < 0.2, "10 kW for eight minutes at 10.00: {whole}");
    // they say the car was unplugged
    for i in 3..7 {
        send(&k, i, what(i), 0.0).await;
    }
    k.engine.idle().await;
    let two = charges(&k, car);
    assert_eq!(two.len(), 2, "{two:#?}");
    let parts: Vec<f64> = two.iter().map(|c| c.cost.as_ref().expect("a cost").amount).collect();
    // two minutes each; what the whole had for the four in which the car was unplugged is in neither
    assert!(parts.iter().all(|p| (p - 3.33).abs() < 0.1), "{parts:?} of {whole}");
    for (c, p) in two.iter().zip(&parts) {
        let kwh = c.energy_added_kwh.expect("its energy");
        assert!((p - kwh * 10.0).abs() < 0.1, "{p} for {kwh} kWh at 10.00");
    }
}

/// The curve of a charge whose logs of a few minutes are missing goes on across them, the energy it shows does not:
/// its first part costs its own energy all the same, at the price the whole was settled at.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_part_of_a_charge_settled_across_missing_minutes_costs_its_own_energy() {
    let k = kit();
    let car = a_car(&k);
    let pid = home(&k, car, flat(0.30)).await;
    // 60 kW from minute 0 to 18 and from 22 to 40: 36 kWh, and 4 more under the curve between them
    let wholes: Vec<Charge> = (1..3).map(|d| charge(car, T0 + d * DAY, 40, 36.0)).collect();
    let curve = |ch: &Charge| -> Vec<ChargePoint> {
        let day = ch.start_ms - (ch.start_ms - T0) % DAY;
        let at = |m: u64| ChargePoint { t_ms: day + m * MIN, power_kw: Some(60.0), ..ChargePoint::default() };
        let all = (0..=40).filter(|m| !(19..22).contains(m)).map(at);
        all.filter(|p| (ch.start_ms..=ch.end_ms).contains(&p.t_ms)).collect()
    };
    let settled = |ch: &Charge| costs::settle(&k.engine, car, ch, &curve(ch), "UTC", true).unwrap().unwrap().amount;
    for ch in &wholes {
        put(&k, ch);
        k.db.write_points(car, Source::Live, ch.start_ms, ch.end_ms + 1, &curve(ch)).unwrap();
        assert_eq!(settled(ch), 12.0);
    }
    new_price(&k, car, pid, flat(0.50)).await;
    for (i, ch) in wholes.iter().enumerate() {
        let a = Charge { end_ms: ch.start_ms + 18 * MIN, energy_added_kwh: Some(18.0), ..ch.clone() };
        let b = charge(car, ch.start_ms + 22 * MIN, 18, 18.0);
        put(&k, &a);
        put(&k, &b);
        if i == 0 {
            // as it is rebuilt
            assert_eq!((settled(&a), settled(&b)), (5.4, 9.0));
        } else {
            // found so in the background
            k.engine.place_costs_soon();
            k.engine.idle().await;
        }
        assert_eq!((shown(&k, &a), shown(&k, &b)), (cost(5.4, "tariff"), cost(9.0, "tariff")));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_split_after_it_was_settled_costs_its_own_part() {
    let k = kit();
    let car = a_car(&k);
    let pid = home(&k, car, flat(0.30)).await;
    // three of 40 kWh over four hours, each settled at 12.00
    let whole: Vec<Charge> = (1..4).map(|d| charge(car, T0 + d * DAY, 240, 40.0)).collect();
    for ch in &whole {
        put(&k, ch);
        assert_eq!(settle(&k, ch), 12.0);
    }
    let first = |ch: &Charge| Charge { end_ms: ch.start_ms + 120 * MIN, energy_added_kwh: Some(20.0), ..ch.clone() };
    let second = |ch: &Charge| charge(car, ch.start_ms + 126 * MIN, 114, 20.0);

    // an older server left the first one's whole cost on its first part, its second part settled too
    let (a, b) = (first(&whole[0]), second(&whole[0]));
    put(&k, &a);
    put(&k, &b);
    assert_eq!(settle(&k, &b), 6.0);
    assert_eq!(shown(&k, &a), cost(12.0, "tariff"));
    // the second one only lost something: no other charge is in what it lost
    let less = first(&whole[1]);
    put(&k, &less);
    k.engine.place_costs_soon();
    k.engine.idle().await;
    assert_eq!((shown(&k, &a), shown(&k, &b)), (cost(6.0, "tariff"), cost(6.0, "tariff")));
    assert_eq!(shown(&k, &less), cost(12.0, "tariff"));
    assert_eq!(settle(&k, &less), 12.0);

    // the third is split once the place's price is another: its first part keeps the price it was settled at
    new_price(&k, car, pid, flat(0.50)).await;
    let (a, b) = (first(&whole[2]), second(&whole[2]));
    put(&k, &a);
    put(&k, &b);
    assert_eq!((settle(&k, &a), settle(&k, &b)), (6.0, 10.0));
    assert_eq!(settle(&k, &a), 6.0, "and stays so");
    // a typed total is the total, split or not
    let last = charge(car, T0 + 5 * DAY, 240, 40.0);
    put(&k, &last);
    costs::set_manual(&k.engine, car, last.id, Mode::Total, 7.77, "EUR", false).unwrap();
    put(&k, &first(&last));
    put(&k, &second(&last));
    assert_eq!(settle(&k, &first(&last)), 7.77);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_not_settled_yet_is_priced_by_the_hours_it_charged_in() {
    let k = kit();
    let car = a_car(&k);
    let night = Rate {
        name: "Off-peak".into(),
        per_kwh: Some(0.10),
        per_minute: None,
        days: "all".into(),
        from: "21:00".into(),
        to: "24:00".into(),
    };
    home(&k, car, Price { rates: vec![night], ..flat(0.50) }).await;
    // from 20:50 to 23:50 at 10 kW: ten minutes of it at 0.50, the rest at 0.10
    let ch = charge(car, T0 + DAY + (20 * 60 + 50) * MIN, 180, 30.0);
    put(&k, &ch);
    let curve: Vec<ChargePoint> = (ch.start_ms..=ch.end_ms)
        .step_by(MIN as usize)
        .map(|t_ms| ChargePoint { t_ms, power_kw: Some(10.0), ..ChargePoint::default() })
        .collect();
    k.db.write_points(car, Source::Live, ch.start_ms, ch.end_ms + 1, &curve).unwrap();
    assert_eq!(shown(&k, &ch), cost(3.67, "tariff"));
    assert_eq!(charges(&k, car)[0].cost.as_ref().map(|c| c.amount), Some(3.67));
    let page = query::charges::charge(&k.engine, car, ch.id).unwrap().cost_breakdown;
    assert_eq!(page.parts.len(), 2, "{page:?}");
    // and the figure does not jump once it is settled
    let kept = costs::settle(&k.engine, car, &ch, &curve, "UTC", true).unwrap().unwrap();
    assert_eq!(kept.amount, 3.67);
    assert_eq!(shown(&k, &ch), cost(3.67, "tariff"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_typed_cost_taken_off_a_charge_that_grew_leaves_the_price_of_the_whole() {
    let k = kit();
    let car = a_car(&k);
    let pid = home(&k, car, flat(0.30)).await;
    let part = charge(car, T0 + DAY, 10, 5.0);
    let same = charge(car, T0 + 2 * DAY, 60, 20.0);
    for (ch, amount) in [(&part, 1.5), (&same, 6.0)] {
        put(&k, ch);
        assert_eq!(settle(&k, ch), amount);
        costs::set_manual(&k.engine, car, ch.id, Mode::Total, 4.0, "EUR", false).unwrap();
    }
    // the missing logs came
    let whole = charge(car, part.start_ms, 60, 30.0);
    put(&k, &whole);
    assert_eq!(settle(&k, &whole), 4.0);
    assert!(costs::clear_manual(&k.engine, car, whole.id).unwrap());
    assert_eq!(shown(&k, &whole), cost(9.0, "tariff"));
    // one that did not grow gets back what it had, whatever the place's price is by now
    new_price(&k, car, pid, flat(0.50)).await;
    assert!(costs::clear_manual(&k.engine, car, same.id).unwrap());
    k.engine.idle().await;
    assert_eq!(shown(&k, &same), cost(6.0, "tariff"));
}

/// A charge first seen by its later logs has the id of their start, and keeps it once the earlier ones joined it. Split
/// again where they met, that id, and the whole's cost with it, is its last part's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_last_part_of_a_split_charge_that_keeps_its_id_costs_its_own_part() {
    let k = kit();
    let car = a_car(&k);
    home(&k, car, flat(0.30)).await;
    for day in [1, 2] {
        let start = T0 + day * DAY;
        let (a, b) = (charge(car, start, 120, 20.0), charge(car, start + 126 * MIN, 114, 20.0));
        let whole = Charge { id: b.id, ..charge(car, start, 240, 40.0) };
        put(&k, &whole);
        assert_eq!(settle(&k, &whole), 12.0);
        put(&k, &a);
        put(&k, &b);
        if day == 1 {
            // as it is rebuilt
            assert_eq!((settle(&k, &a), settle(&k, &b)), (6.0, 6.0));
        } else {
            // found so in the background
            k.engine.place_costs_soon();
            k.engine.idle().await;
        }
        assert_eq!((shown(&k, &a), shown(&k, &b)), (cost(6.0, "tariff"), cost(6.0, "tariff")));
    }
}

/// What is kept as a server before kept it: without the start of the charge a cost was worked out from.
fn forget_start(k: &Kit, ch: &Charge) {
    let key = format!("car/{}/costs/2026-01", ch.car);
    let raw = k.db.kv().get("engine", &key).unwrap().unwrap();
    let mut all: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    let of = all[ch.id.to_string()]["of"].as_object_mut().unwrap();
    assert!(of.remove("start_ms").is_some(), "{of:?}");
    k.db.kv().put("engine", &key, &serde_json::to_vec(&all).unwrap()).unwrap();
}

/// The last part of a split charge that a server before left with the whole's cost, its start not noted: found by the
/// parts before it, and given its own part of the price the whole was settled at. One with no such parts before it only
/// lost something, and keeps its cost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_last_part_of_a_charge_an_older_server_split_costs_its_own_part() {
    let k = kit();
    let car = a_car(&k);
    let place = home(&k, car, flat(0.30)).await;
    // (the day, what is before the last part: minutes long, kWh, and the last part's cost after the run)
    type Case = (u64, Option<(u64, f64)>, f64);
    let cases: [Case; 4] = [
        (1, Some((120, 20.0)), 6.0),
        (2, None, 12.0),
        // (not the whole's energy together)
        (3, Some((120, 5.0)), 12.0),
        // (too long before to have been one charge)
        (4, Some((30, 20.0)), 12.0),
    ];
    let mut lasts = Vec::new();
    for (day, before, want) in cases {
        let start = T0 + day * DAY;
        let last = charge(car, start + 126 * MIN, 114, 20.0);
        let whole = Charge { id: last.id, ..charge(car, start, 240, 40.0) };
        put(&k, &whole);
        assert_eq!(settle(&k, &whole), 12.0);
        forget_start(&k, &whole);
        if let Some((minutes, kwh)) = before {
            put(&k, &charge(car, start, minutes, kwh));
        }
        put(&k, &last);
        lasts.push((last, want));
    }
    // (the price has changed since: the part is the settled price's)
    new_price(&k, car, place, flat(0.50)).await;
    for _ in 0..2 {
        k.engine.place_costs_soon();
        k.engine.idle().await;
        for (last, want) in &lasts {
            assert_eq!(shown(&k, last), cost(*want, "tariff"), "{}", (last.start_ms - T0) / DAY);
        }
    }
}
