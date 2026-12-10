//! The zone TeslaFi's wall times are read in when the car has none of its own. TeslaFi writes local time without a
//! zone; a car made by the import (or one with no zone set and no position yet) on a server whose default zone is
//! still UTC had its times read as UTC: Central times stored 5 h early (6 h in winter), so no Supercharger invoice
//! found the charge it paid for. The check and the run now read them in the zone of the car's first position (looked
//! up in the boundaries built in), the car's own zone and the owner's setting still first. Made-up data only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::query::imports::{Matches, TeslafiSettings, teslafi_check, teslafi_run};
use engine::{Engine, Options};
use std::sync::Arc;

const VIN: &str = "5YJ3E1EA1PF000077";

struct Kit {
    _dir: tempfile::TempDir,
    engine: Engine,
    db: db::Db,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    // the server's default zone left at UTC, as a server whose owner never set one
    let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
    Kit { _dir: dir, engine, db }
}

fn car(k: &Kit, zone: &str, typed: bool) -> u32 {
    k.db.create_car(model::Car {
        id: 0,
        name: "Made-up".into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: None,
        profile_setting: None,
        time_zone: zone.into(),
        time_zone_typed: Some(typed),
        efficiency_wh_km: None,
        created_ms: 0,
        inputs: Default::default(),
    })
    .unwrap()
    .id
}

fn as_utc(s: &str) -> u64 {
    let d = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
    u64::try_from(d.and_utc().timestamp_millis()).unwrap()
}

/// A DC charge in central Illinois (made-up place) on a September day, TeslaFi's wall times (CDT): parked 10:40,
/// charging 10:49-10:55, done 10:56, parked 11:10.
fn csv() -> String {
    let mut s = String::from(
        "data_id,Date,state,shift_state,charging_state,latitude,longitude,speed,power,odometer,battery_level,\
         battery_range,charger_power,fast_charger_present,vin\n",
    );
    let mut row = |id: u32, t: &str, charging: &str, kw: &str, fast: &str, soc: u32| {
        s.push_str(&format!(
            "{id},2026-09-12 {t}:00,online,P,{charging},40.100000,-89.200000,None,0,20000.00,{soc},200.0,{kw},{fast},\
             {VIN}\n"
        ));
    };
    row(1, "10:40", "Disconnected", "0", "False", 40);
    for (i, m) in (49..=55).enumerate() {
        row(2 + i as u32, &format!("10:{m}"), "Charging", "60", "True", 41 + i as u32);
    }
    row(10, "10:56", "Complete", "0", "False", 48);
    row(11, "11:10", "Disconnected", "0", "False", 48);
    s
}

fn zone(report: &serde_json::Value) -> (String, String) {
    let z = &report["time_zone"];
    (z["name"].as_str().unwrap_or("").into(), z["from"].as_str().unwrap_or("").into())
}

#[test]
fn a_new_car_on_a_utc_server_is_read_in_the_zone_of_its_rows_not_utc() {
    let k = kit();
    assert_eq!(k.engine.default_time_zone(), "UTC");
    let s = TeslafiSettings::default();

    // the check the owner confirms says the zone the run will read in
    let checked = teslafi_check(&k.engine, csv().as_bytes(), &s).unwrap();
    assert_eq!(zone(&checked.report), ("America/Chicago".into(), "position".into()), "{}", checked.report);

    // into a new car: 10:40 CDT is 15:40 UTC, not 10:40 UTC
    let mut m = Matches::default();
    m.to.insert(1, None);
    let done = teslafi_run(&k.engine, csv().as_bytes(), &m, &s).unwrap();
    assert_eq!(
        (done.report.time_zone.as_deref(), done.report.time_zone_from.as_deref()),
        (Some("America/Chicago"), Some("position"))
    );
    assert_eq!(done.report.first_ms, Some(as_utc("2026-09-12 15:40")), "{:?}", done.report);
    assert_eq!(done.report.last_ms, Some(as_utc("2026-09-12 16:10")));
    assert_eq!(done.made.len(), 1);
}

#[test]
fn a_car_with_only_the_servers_default_zone_is_read_where_its_rows_were() {
    let k = kit();
    // no zone set and no position: its zone would be the server's default (UTC)
    let c = car(&k, "UTC", false);
    let mut m = Matches::default();
    m.to.insert(1, Some(c));
    let done = teslafi_run(&k.engine, csv().as_bytes(), &m, &TeslafiSettings::default()).unwrap();
    assert_eq!(
        (done.report.time_zone.as_deref(), done.report.time_zone_from.as_deref()),
        (Some("America/Chicago"), Some("position"))
    );
    assert_eq!(done.report.first_ms, Some(as_utc("2026-09-12 15:40")));
}

#[test]
fn the_cars_own_zone_and_the_owners_setting_still_win() {
    let k = kit();
    // a zone the owner set on the car (even UTC) is the car's
    let c = car(&k, "UTC", true);
    let mut m = Matches::default();
    m.to.insert(1, Some(c));
    let done = teslafi_run(&k.engine, csv().as_bytes(), &m, &TeslafiSettings::default()).unwrap();
    assert_eq!((done.report.time_zone.as_deref(), done.report.time_zone_from.as_deref()), (Some("UTC"), Some("car")));
    assert_eq!(done.report.first_ms, Some(as_utc("2026-09-12 10:40")));

    let k = kit();
    let s = TeslafiSettings { time_zone: Some("America/New_York".into()), ..Default::default() };
    let mut m = Matches::default();
    m.to.insert(1, None);
    let done = teslafi_run(&k.engine, csv().as_bytes(), &m, &s).unwrap();
    assert_eq!(done.report.time_zone_from.as_deref(), Some("setting"));
    assert_eq!(done.report.first_ms, Some(as_utc("2026-09-12 14:40")));
}
