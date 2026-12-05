#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Figures that must agree between pages: an API-only drive's gaps, track and speed bands; Wh/km over the drives with
//! energy; the logbook against the drives list; unknown parked energy; Trip's charge kinds and moving speed; track
//! thinning. Rows are seeded straight into the database; made-up values, the open sea.

use engine::query::{self, Paging, Period};
use engine::{Engine, Options};
use model::{CarId, Charge, Drive, Gear, Position, Sample, Source};
use std::sync::Arc;
use timeline::{ApiSpan, ApiState};

/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
const MIN: u64 = 60_000;
const H: u64 = 3_600_000;
/// The day the seeded rows are on (UTC midnight).
const D: u64 = T0 + 24 * H;
const HOME: (f64, f64) = (-30.0, -140.0);

struct Kit {
    engine: Engine,
    db: db::Db,
    car: CarId,
    _dir: tempfile::TempDir,
    rt: tokio::runtime::Runtime,
}

fn kit() -> Kit {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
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
        let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
        let opts = Options { workers: 2, api_rebuild_ms: 0, rebuild_settle_ms: 200, ..Options::default() };
        let engine = Engine::new(db.clone(), store, opts);
        engine.start().unwrap();
        engine
    };
    Kit { engine, db, car, _dir: dir, rt }
}

fn live_drive(k: &Kit, start: u64, minutes: u64, km: f64, kwh: Option<f64>) -> Drive {
    Drive {
        id: timeline::drive_id(k.car, start),
        car: k.car,
        start_ms: start,
        end_ms: start + minutes * MIN,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: None,
        end_odometer_km: None,
        distance_km: Some(km),
        speed_max_kmh: None,
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: kwh,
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

fn put_drives(k: &Kit, drives: &[Drive]) {
    k.db.upsert(k.car, drives).unwrap();
}

fn day() -> Period {
    Period::new(Some(D), Some(D + 24 * H))
}

fn now_after_day() -> u64 {
    D + 72 * H
}

// ---------------------------------------------------------------------------------------------------------------
// A drive read by an API alone has data all along (its readings are an API's pace apart): no gaps, one track, speed
// bands, and the list and the page agree.

fn api_readings(every: u64, a: u64, b: u64, to: u64) -> Vec<Sample> {
    (0..to)
        .step_by(every as usize)
        .map(|s| {
            let moving = (a..b).contains(&s);
            let driven_km = (s.clamp(a, b) - a) as f64 * 0.01; // 36 km/h
            Sample {
                t_ms: T0 + s * 1000,
                lat: Some(10.0),
                lon: Some(-30.0 + driven_km / 110.0),
                speed_kmh: moving.then_some(36.0),
                gear: moving.then_some(Gear::D),
                odometer_km: Some(12_345.0 + driven_km),
                soc: Some(70.0),
                range_km: Some(200.0),
                battery_power_kw: Some(if moving { 10.0 } else { 0.2 }),
                inside_temp_c: Some(21.5),
                ..Sample::default()
            }
        })
        .collect()
}

fn api_only_drive(k: &Kit) -> (CarId, query::drives::DriveView) {
    let car = k
        .engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: Some("XP7YGCEK0RB".into()),
            model: Some('Y'),
            year: Some(2024),
            display_name: Some("Blue".into()),
        })
        .unwrap();
    // a 30 minute drive (600 s to 2400 s), one reading every 15 s
    let span = ApiSpan {
        start_ms: T0,
        end_ms: T0 + 3000 * 1000,
        state: ApiState::Online,
        data: false,
        inputs: model::Inputs::NONE,
    };
    k.engine.api_points(car, api_readings(15, 600, 2400, 3000), vec![span]);
    k.rt.block_on(k.engine.idle());
    let list = query::drives::drives(&k.engine, car, &Default::default(), &Paging::default()).unwrap().body.items;
    assert_eq!(list.len(), 1, "{list:#?}");
    (car, list.into_iter().next().unwrap())
}

#[test]
fn api_only_drive_page_has_no_gaps() {
    let k = kit();
    let (car, listed) = api_only_drive(&k);
    let detail = query::drives::drive(&k.engine, car, listed.id.parse().unwrap(), None).unwrap();
    assert_eq!(
        detail.drive.flags.gap_ms, 0,
        "the page says {} ms of the drive have no data",
        detail.drive.flags.gap_ms
    );
    assert!(detail.gaps.is_empty(), "{} gaps", detail.gaps.len());
}

#[test]
fn api_only_drive_list_and_page_agree_on_gaps() {
    let k = kit();
    let (car, listed) = api_only_drive(&k);
    let detail = query::drives::drive(&k.engine, car, listed.id.parse().unwrap(), None).unwrap();
    assert_eq!(detail.drive.flags.gap_ms, listed.flags.gap_ms, "list and page disagree");
}

#[test]
fn api_only_drive_track_is_not_cut_into_single_points() {
    let k = kit();
    let (car, listed) = api_only_drive(&k);
    let track = query::drives::track(&k.engine, car, listed.id.parse().unwrap()).unwrap();
    let one_point = track.stretches.iter().filter(|s| s.len() < 2).count();
    assert_eq!(one_point, 0, "{} of {} stretches are a single point", one_point, track.stretches.len());
}

#[test]
fn api_only_drive_has_speed_bands() {
    let k = kit();
    let (car, listed) = api_only_drive(&k);
    let detail = query::drives::drive(&k.engine, car, listed.id.parse().unwrap(), None).unwrap();
    assert!(!detail.speed_bands.is_empty(), "no speed bands");
}

// ---------------------------------------------------------------------------------------------------------------
// Wh/km in Trip, Statistics and Compare counts only the km of drives with energy, as the Drives list does.

/// Two drives of 100 km on one day: 20 kWh and no energy.
fn two_drives_one_without_energy(k: &Kit) {
    put_drives(k, &[live_drive(k, D + 8 * H, 60, 100.0, Some(20.0)), live_drive(k, D + 14 * H, 60, 100.0, None)]);
}

#[test]
fn trip_wh_per_km_leaves_out_drives_without_energy() {
    let k = kit();
    two_drives_one_without_energy(&k);
    let list = query::drives::drives(&k.engine, k.car, &Default::default(), &Paging::default()).unwrap().body;
    assert_eq!(list.summary.wh_per_km, Some(200.0), "the list is the reference");
    let t = query::trips::trip(&k.engine, k.car, &day(), now_after_day()).unwrap().body;
    assert_eq!(t.wh_per_km.net, Some(200.0), "trip: {:?}", t.wh_per_km);
}

#[test]
fn statistics_net_wh_per_km_leaves_out_drives_without_energy() {
    let k = kit();
    two_drives_one_without_energy(&k);
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
    let row = s.items.iter().find(|r| r.drives == 2).unwrap_or_else(|| panic!("the day's row in {:?}", s.items));
    assert_eq!(row.net_wh_per_km, Some(200.0), "statistics: {:?}", row.net_wh_per_km);
}

#[test]
fn compare_wh_per_km_leaves_out_drives_without_energy() {
    let k = kit();
    two_drives_one_without_energy(&k);
    let c = query::reports::compare(&k.engine, &[k.car], Some("wh_per_km"), &day(), None).unwrap();
    assert_eq!(c.series[0].values, vec![200.0], "compare: {:?}", c.series[0].values);
}

// ---------------------------------------------------------------------------------------------------------------
// A live drive whose start an import fills has the same place, odometer and purpose in the logbook as in the list.

#[test]
fn logbook_row_shows_what_the_import_filled_like_the_drives_list() {
    let k = kit();
    let home = query::places::create(
        &k.engine,
        &query::places::Asker::admin(vec![k.car]),
        query::places::Draft {
            name: "Made-up home".into(),
            kind: "home".into(),
            lat: HOME.0,
            lon: HOME.1,
            radius_m: 100.0,
            time_zone: Some("UTC".into()),
            prices: Vec::new(),
            price_at: None,
        },
    )
    .unwrap()
    .place
    .id;
    query::logbook::add_rule(&k.engine, k.car, Some(&home), None, "all", "commute").unwrap();
    // a live drive with no start fix and no odometer; a TeslaMate import covers its start at the saved place
    let start = D + 8 * H + 10_000;
    put_drives(&k, &[live_drive(&k, start, 20, 10.0, Some(1.6))]);
    let import: Vec<Sample> = (0..22 * 6u64)
        .map(|i| Sample {
            t_ms: start - MIN + i * 10_000,
            lat: Some(HOME.0),
            lon: Some(HOME.1),
            odometer_km: Some(1000.0),
            ..Sample::default()
        })
        .collect();
    k.db.write_points(k.car, Source::Teslamate, start - MIN, start + 21 * MIN + 1, &import).unwrap();

    let list = query::drives::drives(&k.engine, k.car, &Default::default(), &Paging::default()).unwrap().body.items;
    let v = &list[0];
    assert_eq!(v.start.place.as_ref().map(|p| p.name.as_str()), Some("Made-up home"), "the list is the reference");
    assert_eq!(v.start_odometer_km, Some(1000.0));
    assert_eq!(v.purpose.as_ref().and_then(|p| p["value"].as_str()), Some("commute"));

    let book = query::logbook::logbook(&k.engine, k.car, &Period::new(Some(D), Some(D + 24 * H))).unwrap().body;
    let row = &book.rows[0];
    assert_eq!(row.start_place.as_deref(), Some("Made-up home"), "start place");
    assert_eq!(row.start_odometer_km, Some(1000.0), "start odometer");
    assert_eq!(row.purpose.as_deref(), Some("commute"), "purpose");
    assert_eq!(book.totals_by_purpose["commute"].drives, 1, "totals by purpose");
}

// ---------------------------------------------------------------------------------------------------------------
// The logbook's continuity check sees distance missing next to a drive without an odometer, and says a plain 0.

fn with_odo(mut d: Drive, start: Option<f64>, end: Option<f64>) -> Drive {
    d.start_odometer_km = start;
    d.end_odometer_km = end;
    d
}

fn continuity(k: &Kit) -> query::logbook::Continuity {
    let q = query::logbook::LogQuery::default();
    query::logbook::logbook_page(&k.engine, k.car, &Period::new(Some(D), Some(D + 24 * H)), &q).unwrap().body.continuity
}

#[test]
fn continuity_sees_missing_km_beside_a_drive_without_odometer() {
    let k = kit();
    put_drives(
        &k,
        &[
            with_odo(live_drive(&k, D + 8 * H, 60, 100.0, Some(15.0)), Some(1000.0), Some(1100.0)),
            with_odo(live_drive(&k, D + 10 * H, 10, 10.0, Some(2.0)), None, None),
            with_odo(live_drive(&k, D + 12 * H, 60, 100.0, Some(15.0)), Some(1600.0), Some(1700.0)),
        ],
    );
    let c = continuity(&k);
    // 1100 -> 1600 is 500 km on the odometer, 10 of them in the drive without one: 490 km are in no row
    assert_eq!(c.gaps, 1, "{c:?}");
    assert!((c.missing_km - 490.0).abs() < 1.0, "missing_km {}", c.missing_km);
}

#[test]
fn continuity_missing_km_is_a_plain_zero_when_nothing_is_missing() {
    let k = kit();
    put_drives(
        &k,
        &[
            with_odo(live_drive(&k, D + 8 * H, 60, 100.0, Some(15.0)), Some(1000.0), Some(1100.0)),
            with_odo(live_drive(&k, D + 12 * H, 60, 100.0, Some(15.0)), Some(1100.0), Some(1200.0)),
        ],
    );
    let c = continuity(&k);
    assert_eq!(c.gaps, 0);
    assert!(c.missing_km == 0.0 && c.missing_km.is_sign_positive(), "missing_km {:?}", c.missing_km);
    let json = serde_json::to_string(&c).unwrap();
    assert!(!json.contains("-0.0"), "{json}");
}

// ---------------------------------------------------------------------------------------------------------------
// Parked energy that is not known is null, not 0 kWh, and Trip has no gross consumption without it.

#[test]
fn unknown_parked_energy_is_not_zero() {
    let k = kit();
    // two drives with nothing known about the car between them (no samples, no ranges)
    put_drives(
        &k,
        &[live_drive(&k, D + 8 * H, 60, 100.0, Some(15.0)), live_drive(&k, D + 34 * H, 60, 10.0, Some(1.5))],
    );
    let p = query::parked::parked(&k.engine, k.car, &Period::new(Some(D), Some(D + 48 * H)), None, &Paging::first(10))
        .unwrap()
        .body;
    assert!(!p.items.is_empty(), "a spell between the drives");
    assert_eq!(p.items[0].energy_kwh, None, "the spell's energy is unknown");
    assert_eq!(p.summary.energy_kwh, None, "summary says {:?} kWh", p.summary.energy_kwh);
    let t = query::trips::trip(&k.engine, k.car, &day(), now_after_day()).unwrap().body;
    assert_eq!(t.wh_per_km.gross, None, "gross {:?} equals net {:?}", t.wh_per_km.gross, t.wh_per_km.net);
}

// ---------------------------------------------------------------------------------------------------------------
// Trip does not count a charge of unknown kind as AC.

#[test]
fn trip_does_not_count_a_charge_of_unknown_kind_as_ac() {
    let k = kit();
    let start = D + 2 * H;
    let ch = Charge {
        id: timeline::charge_id(k.car, start),
        car: k.car,
        start_ms: start,
        // (22 kW for half an hour: no kind can be told from it, AC or DC)
        end_ms: start + 30 * MIN,
        position: Some(Position { t_ms: start, lat: HOME.0, lon: HOME.1, ..Position::default() }),
        place: None,
        address: None,
        kind: None,
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(11.0),
        energy_used_kwh: None,
        energy_spans: None,
        start_soc: Some(40.0),
        end_soc: Some(60.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: None,
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source: Source::Live,
        inputs: Default::default(),
        rules_version: timeline::RULES_VERSION,
    };
    k.db.upsert(k.car, std::slice::from_ref(&ch)).unwrap();
    let t = query::trips::trip(&k.engine, k.car, &day(), now_after_day()).unwrap().body;
    assert_eq!(t.energy_kwh.added_ac, 0.0, "11 kWh of unknown kind counted as AC: {:?}", t.energy_kwh);
    assert_eq!(t.time_ms.charging_ac, 0, "its hour counted as AC charging time");
}

// ---------------------------------------------------------------------------------------------------------------
// Trip's moving speed is right when a drive runs past the end of the period.

#[test]
fn trip_speed_counts_only_the_km_driven_inside_the_period() {
    let k = kit();
    // two drives at 60 km/h: 10:00-11:00 (60 km) and 23:30 to 01:30 the next day (120 km)
    put_drives(
        &k,
        &[
            live_drive(&k, D + 10 * H, 60, 60.0, Some(10.0)),
            live_drive(&k, D + 23 * H + 30 * MIN, 120, 120.0, Some(20.0)),
        ],
    );
    let t = query::trips::trip(&k.engine, k.car, &day(), now_after_day()).unwrap().body;
    assert_eq!(t.time_ms.driving, 90 * MIN, "driving time clipped to the period: {:?}", t.time_ms);
    assert_eq!(t.speed_kph.moving, Some(60.0), "{:?} over {} km", t.speed_kph, t.distance.drives_km);
}

// ---------------------------------------------------------------------------------------------------------------
// A day whose odometer readings were all left out of the car's series has no distance by odometer: null, never the
// 0 km its two ends (the same kept reading from before) would give, in Statistics and in Mileage.

#[test]
fn a_day_whose_odometer_readings_were_all_left_out_has_no_odometer_distance() {
    let k = kit();
    // three days of a 30 km drive from 10,000 km, then a day of two drives read at 60,000 km (a wrong value)
    let mut drives: Vec<Drive> = (0..3u64)
        .map(|i| {
            let o = 10_000.0 + 30.0 * i as f64;
            with_odo(live_drive(&k, D - (3 - i) * 24 * H + 8 * H, 60, 30.0, None), Some(o), Some(o + 30.0))
        })
        .collect();
    drives.push(with_odo(live_drive(&k, D + 8 * H, 60, 40.0, None), Some(60_000.0), Some(60_040.0)));
    drives.push(with_odo(live_drive(&k, D + 14 * H, 60, 40.0, None), Some(60_040.0), Some(60_080.0)));
    put_drives(&k, &drives);
    let span = Period::new(Some(D - 24 * H), Some(D + 24 * H));
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &span, &Paging::first(10)).unwrap();
    let row = |t: u64| {
        s.items.iter().find(|r| r.period_start_ms == t).unwrap_or_else(|| panic!("the row of {t} in {:?}", s.items))
    };
    let (before, bad) = (row(D - 24 * H), row(D));
    assert_eq!(before.distance_odometer_km, Some(30.0), "a day with kept readings: {before:?}");
    assert_eq!(bad.distance_odometer_km, None, "every reading of the day left out: {bad:?}");
    assert_eq!((bad.distance_logged_km, bad.completeness.odometer_dropped), (80.0, 4));
    let m = query::reports::mileage(&k.engine, k.car, &span, Some("day"), &Paging::first(10)).unwrap().body;
    let day = m.items.iter().find(|r| r.period_start_ms == D).unwrap_or_else(|| panic!("{:?}", m.items));
    assert_eq!((day.distance_km, day.odometer_start_km, day.odometer_end_km), (None, None, None), "{day:?}");
    assert_eq!((day.logged_km, day.not_logged_km), (80.0, None));
    let before = m.items.iter().find(|r| r.period_start_ms == D - 24 * H).unwrap();
    assert_eq!((before.distance_km, before.odometer_end_km), (Some(30.0), Some(10_090.0)));
}

// A day whose readings were all left out, with kept readings on the days after it: the next day is measured from its
// own first kept reading, so the bad day's km (shown as logged there) are not counted twice, and the days add up to
// the week and to what the car drove.

#[test]
fn the_day_after_one_whose_readings_were_all_left_out_does_not_count_its_km_again() {
    let k = kit();
    // 30 km a day from 10,000 km, but the third day's 80 km (two drives) read at 60,000 km (a wrong value)
    let mut drives = Vec::new();
    let mut o = 10_000.0;
    for i in 0..5u64 {
        let t = D - 2 * 24 * H + i * 24 * H + 8 * H;
        if i == 2 {
            drives.push(with_odo(live_drive(&k, t, 60, 40.0, None), Some(60_000.0), Some(60_040.0)));
            drives.push(with_odo(live_drive(&k, t + 6 * H, 60, 40.0, None), Some(60_040.0), Some(60_080.0)));
            o += 80.0;
        } else {
            drives.push(with_odo(live_drive(&k, t, 60, 30.0, None), Some(o), Some(o + 30.0)));
            o += 30.0;
        }
    }
    put_drives(&k, &drives);
    let truth = o - 10_000.0;
    let span = Period::new(Some(D - 2 * 24 * H), Some(D + 3 * 24 * H));
    let total = |kind: &str| {
        let s = query::reports::statistics(&k.engine, &[k.car], kind, &span, &Paging::first(10)).unwrap();
        s.items.iter().map(|r| r.distance_odometer_km.unwrap_or(r.distance_logged_km)).sum::<f64>()
    };
    let (day, week) = (total("day"), total("week"));
    assert_eq!((day, week), (truth, truth), "the days, the week and what the car drove");
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &span, &Paging::first(10)).unwrap();
    let after = s.items.iter().find(|r| r.period_start_ms == D + 24 * H).unwrap();
    assert_eq!(after.distance_odometer_km, Some(30.0), "{after:?}");
    let m = query::reports::mileage(&k.engine, k.car, &span, Some("day"), &Paging::first(10)).unwrap().body;
    let after = m.items.iter().find(|r| r.period_start_ms == D + 24 * H).unwrap_or_else(|| panic!("{:?}", m.items));
    assert_eq!(
        (after.distance_km, after.odometer_start_km, after.not_logged_km),
        (Some(30.0), Some(10_140.0), Some(0.0))
    );
    let by_odometer: f64 = m.items.iter().map(|r| r.distance_km.unwrap_or(r.logged_km)).sum();
    assert_eq!(by_odometer, truth, "{:?}", m.items);
}

// The day after one whose readings were all left out, whose first drive has no odometer: it is measured from the kept
// reading before the bad day plus the km the bad day logged, not from its own first kept reading, so its first
// drive's km are not lost; a day in between with a drive but no readings is null, not 0 km. The days, the week and
// Mileage add up to what the car drove.

/// 30 km a day for six days from D - 2 days and 10,000 km; the third day's (D) 80 km read at 60,000 km (a wrong
/// value), the fourth day's drive has no odometer, and the fifth day's first drive (20 km) has none either. What the
/// car drove.
fn seed_left_out_stretch(k: &Kit) -> f64 {
    let mut drives = Vec::new();
    let mut o = 10_000.0;
    for i in 0..6u64 {
        let t = D - 2 * 24 * H + i * 24 * H + 8 * H;
        match i {
            2 => {
                drives.push(with_odo(live_drive(k, t, 60, 40.0, None), Some(60_000.0), Some(60_040.0)));
                drives.push(with_odo(live_drive(k, t + 6 * H, 60, 40.0, None), Some(60_040.0), Some(60_080.0)));
                o += 80.0;
            }
            3 => {
                drives.push(live_drive(k, t, 60, 25.0, None));
                o += 25.0;
            }
            4 => {
                drives.push(live_drive(k, t, 30, 20.0, None));
                drives.push(with_odo(live_drive(k, t + 6 * H, 60, 30.0, None), Some(o + 20.0), Some(o + 50.0)));
                o += 50.0;
            }
            _ => {
                drives.push(with_odo(live_drive(k, t, 60, 30.0, None), Some(o), Some(o + 30.0)));
                o += 30.0;
            }
        }
    }
    put_drives(k, &drives);
    o - 10_000.0
}

#[test]
fn the_day_after_a_left_out_stretch_keeps_the_km_of_its_first_drive_without_an_odometer() {
    let k = kit();
    let truth = seed_left_out_stretch(&k);
    let span = Period::new(Some(D - 2 * 24 * H), Some(D + 4 * 24 * H));
    let stats =
        |kind: &str| query::reports::statistics(&k.engine, &[k.car], kind, &span, &Paging::first(10)).unwrap().items;
    let total = |rows: &[query::reports::StatRow]| {
        rows.iter().map(|r| r.distance_odometer_km.unwrap_or(r.distance_logged_km)).sum::<f64>()
    };
    let days = stats("day");
    let row = |t: u64| days.iter().find(|r| r.period_start_ms == t).unwrap_or_else(|| panic!("{t} in {days:?}"));
    assert_eq!(row(D + 24 * H).distance_odometer_km, None, "a drive and no readings in the stretch");
    assert_eq!(row(D + 2 * 24 * H).distance_odometer_km, Some(50.0), "both of the day's drives");
    let m = query::reports::mileage(&k.engine, k.car, &span, Some("day"), &Paging::first(10)).unwrap().body;
    let by_odometer: f64 = m.items.iter().map(|r| r.distance_km.unwrap_or(r.logged_km)).sum();
    let after = m.items.iter().find(|r| r.period_start_ms == D + 2 * 24 * H).unwrap();
    assert_eq!(
        (after.distance_km, after.odometer_start_km, after.not_logged_km),
        (Some(50.0), Some(10_165.0), Some(0.0))
    );
    assert_eq!((total(&days), total(&stats("week")), by_odometer), (truth, truth, truth), "{:?}", m.items);
}

// The same days asked a page at a time (Statistics newest first, Mileage oldest first, the stretch on another page
// than the day after it) or from the day after the stretch on: every day reads what it reads on the whole page.

#[test]
fn the_day_after_a_left_out_stretch_reads_the_same_on_any_page_and_in_any_span() {
    let k = kit();
    seed_left_out_stretch(&k);
    let whole = Period::new(Some(D - 2 * 24 * H), Some(D + 4 * 24 * H));
    let stats = |span: &Period, limit: usize| {
        let mut out = Vec::new();
        let mut paging = Paging::first(limit);
        loop {
            let s = query::reports::statistics(&k.engine, &[k.car], "day", span, &paging).unwrap();
            out.extend(s.items.iter().map(|r| (r.period_start_ms, r.distance_odometer_km)));
            match s.next {
                Some(c) => paging = Paging { limit: Some(limit), after: Some(c) },
                None => break,
            }
        }
        out.sort_by_key(|x| x.0);
        out
    };
    let mileage = |span: &Period, limit: usize| {
        let mut out = Vec::new();
        let mut paging = Paging::first(limit);
        loop {
            let m = query::reports::mileage(&k.engine, k.car, span, Some("day"), &paging).unwrap().body;
            out.extend(m.items.iter().map(|r| (r.period_start_ms, r.distance_km, r.odometer_start_km)));
            match m.next {
                Some(c) => paging = Paging { limit: Some(limit), after: Some(c) },
                None => break,
            }
        }
        out
    };
    let (all_stats, all_miles) = (stats(&whole, 10), mileage(&whole, 10));
    assert_eq!(all_stats.len(), 6, "{all_stats:?}");
    let after = D + 2 * 24 * H;
    assert!(all_stats.contains(&(after, Some(50.0))), "{all_stats:?}");
    assert!(all_miles.contains(&(after, Some(50.0), Some(10_165.0))), "{all_miles:?}");
    // a page at a time: Statistics' first page of 2 ends on the day after the stretch, Mileage's first of 4 on the
    // stretch's last day
    for limit in 1..=5 {
        assert_eq!(stats(&whole, limit), all_stats, "Statistics, {limit} a page");
        assert_eq!(mileage(&whole, limit), all_miles, "Mileage, {limit} a page");
    }
    // asked from the day after the stretch on
    let later = Period::new(Some(after), Some(D + 4 * 24 * H));
    let tail: Vec<_> = all_stats.iter().filter(|x| x.0 >= after).cloned().collect();
    assert_eq!(stats(&later, 10), tail);
    let tail: Vec<_> = all_miles.iter().filter(|x| x.0 >= after).cloned().collect();
    assert_eq!(mileage(&later, 10), tail);
}

// A page of days that starts on a Monday, after a Friday whose readings were all left out and a weekend parked: the
// Monday is measured from its own first kept reading, not from Thursday's, so Friday's km are not counted in it.

#[test]
fn a_page_after_a_left_out_friday_and_a_parked_weekend_does_not_count_fridays_km() {
    let k = kit();
    // D is a Friday: Thursday 30 km from 10,000 km, Friday 80 km read at 60,000 km (a wrong value), the weekend
    // parked, Monday and Tuesday 30 km a day
    let at = |day: i64| (D as i64 + day * 24 * H as i64) as u64 + 8 * H;
    put_drives(
        &k,
        &[
            with_odo(live_drive(&k, at(-1), 60, 30.0, None), Some(10_000.0), Some(10_030.0)),
            with_odo(live_drive(&k, at(0), 60, 80.0, None), Some(60_000.0), Some(60_080.0)),
            with_odo(live_drive(&k, at(3), 60, 30.0, None), Some(10_110.0), Some(10_140.0)),
            with_odo(live_drive(&k, at(4), 60, 30.0, None), Some(10_140.0), Some(10_170.0)),
        ],
    );
    let monday = D + 3 * 24 * H;
    let span = Period::new(Some(monday), Some(monday + 2 * 24 * H));
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &span, &Paging::first(10)).unwrap();
    let row = s.items.iter().find(|r| r.period_start_ms == monday).unwrap_or_else(|| panic!("{:?}", s.items));
    assert_eq!(row.distance_odometer_km, Some(30.0), "{row:?}");
    let m = query::reports::mileage(&k.engine, k.car, &span, Some("day"), &Paging::first(10)).unwrap().body;
    let row = m.items.iter().find(|r| r.period_start_ms == monday).unwrap_or_else(|| panic!("{:?}", m.items));
    assert_eq!((row.distance_km, row.odometer_start_km), (Some(30.0), Some(10_110.0)), "{row:?}");
}

// A drive without an odometer just before a stretch of left-out readings: its day reads the km it logged by odometer
// (each bound is the newest kept reading plus the km logged since), not 0, so the days add up to their weeks.

#[test]
fn a_day_whose_drive_has_no_odometer_before_a_left_out_stretch_counts_its_km() {
    let k = kit();
    let day = 24 * H;
    // 30 km a day for two weeks from Thursday 1 January and 10,000 km; Friday's drive has no odometer, Saturday's and
    // Sunday's read a wrong 60,000 km
    let mut drives = Vec::new();
    let mut o = 10_000.0;
    for i in 0..14u64 {
        let d = live_drive(&k, T0 + i * day + 8 * H, 60, 30.0, None);
        drives.push(match i {
            1 => with_odo(d, None, None),
            2 | 3 => with_odo(d, Some(60_000.0 + 30.0 * i as f64), Some(60_030.0 + 30.0 * i as f64)),
            _ => with_odo(d, Some(o), Some(o + 30.0)),
        });
        o += 30.0;
    }
    put_drives(&k, &drives);
    let span = Period::new(Some(T0), Some(T0 + 14 * day));
    let walk = |kind: &str, limit: usize| {
        let (mut out, mut paging) = (Vec::new(), Paging::first(limit));
        loop {
            let s = query::reports::statistics(&k.engine, &[k.car], kind, &span, &paging).unwrap();
            out.extend(s.items.iter().map(|r| (r.period_start_ms, r.distance_odometer_km, r.distance_logged_km)));
            match s.next {
                Some(c) => paging = Paging { limit: Some(limit), after: Some(c) },
                None => break,
            }
        }
        out.sort_by_key(|x| x.0);
        out
    };
    let miles = |kind: &str, limit: usize| {
        let (mut out, mut paging) = (Vec::new(), Paging::first(limit));
        loop {
            let m = query::reports::mileage(&k.engine, k.car, &span, Some(kind), &paging).unwrap().body;
            out.extend(m.items.iter().map(|r| (r.period_start_ms, r.distance_km, r.logged_km)));
            match m.next {
                Some(c) => paging = Paging { limit: Some(limit), after: Some(c) },
                None => break,
            }
        }
        out.sort_by_key(|x| x.0);
        out
    };
    let sum = |rows: &[(u64, Option<f64>, f64)], a: u64, b: u64| {
        rows.iter().filter(|r| (a..b).contains(&r.0)).map(|r| r.1.unwrap_or(r.2)).sum::<f64>()
    };
    for (name, days, weeks) in
        [("Statistics", walk("day", 50), walk("week", 50)), ("Mileage", miles("day", 50), miles("week", 50))]
    {
        assert_eq!(days.len(), 14, "{name}: {days:?}");
        assert_eq!(days[1].1, Some(30.0), "{name}: Friday's drive without an odometer, {days:?}");
        let null: Vec<u64> = days.iter().filter(|r| r.1.is_none()).map(|r| (r.0 - T0) / day).collect();
        assert_eq!(null, vec![2, 3], "{name}: the weekend's readings were left out");
        assert_eq!(weeks.len(), 3, "{name}: {weeks:?}");
        let bounds: Vec<u64> = weeks.iter().map(|r| r.0).chain([T0 + 14 * day]).collect();
        for (w, b) in weeks.iter().zip(bounds.windows(2)) {
            assert!(w.1.is_some(), "{name}: {weeks:?}");
            assert_eq!(w.1, Some(sum(&days, b[0], b[1])), "{name}: a week and its days, {days:?} {weeks:?}");
        }
        assert_eq!(sum(&days, T0, T0 + 14 * day), 420.0, "{name}: what the car drove, {days:?}");
        assert_eq!(weeks.iter().filter_map(|r| r.1).sum::<f64>(), 420.0, "{name}: {weeks:?}");
        let paged = if name == "Statistics" { walk("day", 1) } else { miles("day", 1) };
        assert_eq!(paged, days, "{name}, a day a page");
    }
}

// Two weeks with a stretch of left-out readings at the end of the first: every period is measured between the
// odometer at its two bounds, so each week is the sum of its days (a null day counting what its drives logged) and
// what the car drove that week, in Statistics and in Mileage, whatever the page.

#[test]
fn a_week_is_the_sum_of_its_days_when_a_left_out_stretch_ends_it() {
    let k = kit();
    // 30 km a day from Thursday 1 January to Thursday 8 January from 10,000 km; Saturday's and Sunday's drives read
    // a wrong 60,000 km
    let mut drives = Vec::new();
    let mut o = 10_000.0;
    for i in 0..8u64 {
        let t = T0 + i * 24 * H + 8 * H;
        let read = if i == 2 || i == 3 { 60_000.0 + 30.0 * (i - 2) as f64 } else { o };
        drives.push(with_odo(live_drive(&k, t, 60, 30.0, None), Some(read), Some(read + 30.0)));
        o += 30.0;
    }
    put_drives(&k, &drives);
    let monday = T0 + 4 * 24 * H;
    let span = Period::new(Some(T0), Some(T0 + 8 * 24 * H));
    let walk = |kind: &str, limit: usize| {
        let (mut out, mut paging) = (Vec::new(), Paging::first(limit));
        loop {
            let s = query::reports::statistics(&k.engine, &[k.car], kind, &span, &paging).unwrap();
            out.extend(s.items.iter().map(|r| (r.period_start_ms, r.distance_odometer_km, r.distance_logged_km)));
            match s.next {
                Some(c) => paging = Paging { limit: Some(limit), after: Some(c) },
                None => break,
            }
        }
        out.sort_by_key(|x| x.0);
        out
    };
    let miles = |kind: &str, limit: usize| {
        let (mut out, mut paging) = (Vec::new(), Paging::first(limit));
        loop {
            let m = query::reports::mileage(&k.engine, k.car, &span, Some(kind), &paging).unwrap().body;
            out.extend(m.items.iter().map(|r| (r.period_start_ms, r.distance_km, r.logged_km)));
            match m.next {
                Some(c) => paging = Paging { limit: Some(limit), after: Some(c) },
                None => break,
            }
        }
        out
    };
    let in_week = |rows: &[(u64, Option<f64>, f64)], a: u64, b: u64| {
        rows.iter().filter(|r| (a..b).contains(&r.0)).map(|r| r.1.unwrap_or(r.2)).sum::<f64>()
    };
    for (name, days, weeks) in
        [("Statistics", walk("day", 10), walk("week", 10)), ("Mileage", miles("day", 10), miles("week", 10))]
    {
        assert_eq!(days.len(), 8, "{name}: {days:?}");
        let null: Vec<u64> = days.iter().filter(|r| r.1.is_none()).map(|r| r.0).collect();
        assert_eq!(null, vec![T0 + 2 * 24 * H, T0 + 3 * 24 * H], "{name}: the weekend's readings were left out");
        // (the first week from the car's first drive, Thursday morning)
        let by_week: Vec<_> = weeks.iter().map(|r| (r.0 >= monday, r.1)).collect();
        assert_eq!(by_week, vec![(false, Some(120.0)), (true, Some(120.0))], "{name}: {weeks:?}");
        assert_eq!(in_week(&days, T0, monday), 120.0, "{name}: the first week's days {days:?}");
        assert_eq!(in_week(&days, monday, T0 + 8 * 24 * H), 120.0, "{name}: the second week's days {days:?}");
        // a page at a time reads the same
        let paged = if name == "Statistics" { walk("day", 1) } else { miles("day", 1) };
        assert_eq!(paged, days, "{name}, a day a page");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// A car with no stored rated consumption (none typed, none imported) weighs its drives against the one measured from
// its own energy and range readings, as the Efficiency page shows it, and says so; with none at all, no efficiency.

#[test]
fn driving_efficiency_falls_back_to_the_measured_rated_consumption() {
    let k = kit();
    // 100 km at 200 Wh/km
    put_drives(&k, &[live_drive(&k, D + 8 * H, 60, 100.0, Some(20.0))]);
    let row = |k: &Kit| {
        let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
        s.items.into_iter().find(|r| r.drives == 1).unwrap_or_else(|| panic!("the day's row"))
    };
    let none = row(&k);
    assert_eq!(none.net_wh_per_km, Some(200.0));
    assert_eq!(
        (none.driving_efficiency_pct, none.driving_efficiency_rated_wh_per_km, none.driving_efficiency_rated_source),
        (None, None, None),
        "no rated consumption known: none made up"
    );
    // the day before: 50 kWh in the pack for 312.5 km of rated range, 160 Wh/km
    let samples: Vec<Sample> = (0..60u64)
        .map(|i| Sample {
            t_ms: D - 12 * H + i * MIN,
            soc: Some(70.0),
            energy_remaining_kwh: Some(50.0),
            range_km: Some(312.5),
            gear: Some(Gear::P),
            ..Sample::default()
        })
        .collect();
    k.db.write_points::<Sample>(k.car, model::Stream::Smo, samples[0].t_ms, D - 11 * H, &samples).unwrap();
    let r = row(&k);
    assert_eq!(r.driving_efficiency_rated_source, Some("measured"), "{r:?}");
    assert_eq!(r.driving_efficiency_rated_wh_per_km, Some(160.0), "{r:?}");
    assert_eq!(r.driving_efficiency_pct, Some(80.0), "{r:?}");
}

#[test]
fn driving_efficiency_leaves_out_an_imported_factor_a_car_cannot_have_as_efficiency_does() {
    let k = kit();
    put_drives(&k, &[live_drive(&k, D + 8 * H, 60, 100.0, Some(20.0))]);
    let row = |k: &Kit, wh_km: f64| {
        let mut c = k.db.car(k.car).unwrap().unwrap();
        c.efficiency_wh_km = Some(wh_km);
        k.db.update_car(c).unwrap();
        let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
        let r = s.items.into_iter().find(|r| r.drives == 1).unwrap_or_else(|| panic!("the day's row"));
        (r.driving_efficiency_pct, r.driving_efficiency_rated_wh_per_km, r.driving_efficiency_rated_source)
    };
    assert_eq!(row(&k, 160.0), (Some(80.0), Some(160.0), Some("imported")));
    // in Wh per mile by mistake, past what a car can have: none, as the Efficiency page shows none
    assert_eq!(row(&k, 600.0), (None, None, None));
}

// ---------------------------------------------------------------------------------------------------------------
// Track thinning measures against the segment between a stretch's ends, not the endless line through them.

#[test]
fn simplify_keeps_the_turning_point_of_an_out_and_back_on_one_line() {
    let point = |i: usize, km_north: f64| query::drives::TrackPoint {
        t_ms: T0 + i as u64 * 1000,
        lat: 10.0 + km_north / 111.32,
        lon: -30.0,
        elevation_m: None,
        accuracy_m: None,
        speed_kph: None,
        power_kw: None,
        soc_pct: None,
        imported: Vec::new(),
    };
    // 10 km north in 100 m steps, then back down to 30 m north of the start, along the same meridian
    let mut km: Vec<f64> = (0..=100).map(|i| i as f64 * 0.1).collect();
    km.extend((0..100).map(|i| 9.9 - i as f64 * 0.1 + 0.03 * (i as f64 / 99.0)));
    let track: Vec<_> = km.iter().enumerate().map(|(i, k)| point(i, *k)).collect();
    let out = query::drives::simplify(&track, 5.0);
    let farthest = out.iter().map(|p| (p.lat - 10.0) * 111.32).fold(0.0, f64::max);
    assert!(
        farthest > 9.5,
        "{} of {} points kept; the farthest is {farthest:.2} km from the start",
        out.len(),
        track.len()
    );
}
