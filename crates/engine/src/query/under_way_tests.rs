//! Which history row the drive or charge under way is ([`super::now::row_under_way`]): the newest row when what the
//! car's newest values show began within the gap the engine's timeline joins one across (`park_ms`, `api_park_ms`
//! for a row from the APIs alone, `charge_gap_ms`), else one of its own (its provisional row shown).

#![allow(clippy::unwrap_used)]

use super::Paging;
use super::charges::{self, ChargesQuery};
use super::drives::{self, DrivesQuery};
use crate::Engine;
use model::{Car, CarId, Charge, Drive, Gear, Input, Inputs, Now, Sample, Source, State};
use std::sync::Arc;

const MIN: u64 = 60_000;

struct Kit {
    _dir: tempfile::TempDir,
    e: Engine,
    car: CarId,
    _rt: tokio::runtime::Runtime,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(Car {
            id: 0,
            name: "Under way".into(),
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
    let e = Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default());
    // a runtime for the queries, as a started engine has (a charges list reads the keys' chains on it), without the
    // engine's own work
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    *crate::lock(&e.inner.handle) = Some(rt.handle().clone());
    Kit { _dir: dir, e, car, _rt: rt }
}

/// The car's Now at `at` (driving, or charging) and the fast path's view of its seconds from `start` to `at`.
fn under_way(k: &Kit, driving: bool, start: u64, at: u64) {
    let second = |t: u64| Sample {
        t_ms: t,
        gear: Some(if driving { Gear::D } else { Gear::P }),
        speed_kmh: Some(if driving { 50.0 } else { 0.0 }),
        charging: Some(!driving),
        odometer_km: Some(1000.0 + (t - start) as f64 / MIN as f64),
        ..Sample::default()
    };
    let samples: Vec<Sample> = (start..=at).step_by(MIN as usize).chain([at]).map(second).collect();
    let now = Now { car: k.car, at_ms: at, state: Some(State::Online), driving, sample: second(at), ..Now::default() };
    k.e.db().set_now(now).unwrap();
    let doing = if driving { crate::live::Doing::Driving } else { crate::live::Doing::Charging };
    k.e.inner.live.note_activity(k.car, Input::Smo, &samples, at, None, None, Some(doing));
}

fn drive(car: CarId, start: u64, end: u64, inputs: Inputs) -> Drive {
    Drive {
        id: timeline::drive_id(car, start),
        car,
        start_ms: start,
        end_ms: end,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(900.0),
        end_odometer_km: Some(910.0),
        distance_km: Some(10.0),
        speed_max_kmh: Some(80.0),
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: Some(1.5),
        start_soc: Some(80.0),
        end_soc: Some(78.0),
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source: Source::Live,
        inputs,
        rules_version: 0,
    }
}

fn charge(car: CarId, start: u64, end: u64) -> Charge {
    Charge {
        id: timeline::charge_id(car, start),
        car,
        start_ms: start,
        end_ms: end,
        position: None,
        place: None,
        address: None,
        kind: Some(model::ChargeKind::Ac),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(7.0),
        energy_used_kwh: None,
        energy_spans: None,
        start_soc: Some(40.0),
        end_soc: Some(50.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: Some(7.0),
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source: Source::Live,
        inputs: Inputs::SMO,
        rules_version: 0,
    }
}

/// A list's row as (id, provisional, in progress).
type Shown = (String, bool, bool);

/// The drives list's first page, and the Now's drive (id, provisional).
fn drives_shown(k: &Kit) -> (Vec<Shown>, Option<(String, bool)>) {
    let rows = drives::drives(&k.e, k.car, &DrivesQuery::default(), &Paging::first(10)).unwrap().body.items;
    let rows = rows.into_iter().map(|d| (d.id, d.flags.provisional, d.flags.in_progress)).collect();
    let now = super::now::now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept)
        .unwrap()
        .drive
        .map(|d| (d.drive_id, d.provisional));
    (rows, now)
}

/// The charges list's first page.
fn charges_shown(k: &Kit) -> Vec<Shown> {
    let rows = charges::car_charges(&k.e, k.car, &ChargesQuery::default(), &Paging::first(10)).unwrap().items;
    rows.into_iter().map(|c| (c.id, c.flags.provisional, c.flags.in_progress)).collect()
}

/// A drive the newest values show starting `gap` after the history's newest row (made from `inputs`) ended.
fn drive_after(gap: u64, inputs: Inputs) -> (Kit, Drive, String) {
    let k = kit();
    let now = crate::now_ms();
    let start = now - 10 * MIN;
    let row = drive(k.car, now - 40 * MIN, start - gap, inputs);
    k.e.db().upsert(k.car, std::slice::from_ref(&row)).unwrap();
    under_way(&k, true, start, now - 5_000);
    let new = timeline::drive_id(k.car, start).to_string();
    (k, row, new)
}

#[test]
fn a_drive_starting_later_than_park_ms_after_the_newest_row_is_its_own_not_that_row_going_on() {
    let park = crate::Options::default().params.park_ms;
    let (k, row, new) = drive_after(park + 30_000, Inputs::SMO);
    let (rows, now) = drives_shown(&k);
    assert_eq!(rows, [(new.clone(), true, true), (row.id.to_string(), false, false)]);
    assert_eq!(now, Some((new, true)));
}

#[test]
fn a_drive_starting_within_park_ms_after_the_newest_row_is_that_row_going_on() {
    let park = crate::Options::default().params.park_ms;
    let (k, row, _) = drive_after(park - 10_000, Inputs::SMO);
    let (rows, now) = drives_shown(&k);
    assert_eq!(rows, [(row.id.to_string(), false, true)]);
    assert_eq!(now, Some((row.id.to_string(), false)));
}

/// A row from the Tesla API alone (read far apart) is joined across the timeline's longer `api_park_ms`.
#[test]
fn a_drive_from_the_api_alone_is_joined_across_api_park_ms_not_beyond() {
    let p = crate::Options::default().params;
    assert!(p.api_park_ms > p.park_ms + 30_000, "{p:?}");
    let (k, row, _) = drive_after(p.park_ms + 30_000, Inputs::TESLA_API);
    let (rows, now) = drives_shown(&k);
    assert_eq!(rows, [(row.id.to_string(), false, true)]);
    assert_eq!(now, Some((row.id.to_string(), false)));
    let (k, row, new) = drive_after(p.api_park_ms + 30_000, Inputs::TESLA_API);
    let (rows, now) = drives_shown(&k);
    assert_eq!(rows, [(new.clone(), true, true), (row.id.to_string(), false, false)]);
    assert_eq!(now, Some((new, true)));
}

/// A charge the newest values show starting `gap` after the history's newest row ended.
fn charge_after(gap: u64) -> (Kit, Charge, String, u64) {
    let k = kit();
    let now = crate::now_ms();
    let start = now - 10 * MIN;
    let row = charge(k.car, now - 60 * MIN, start - gap);
    k.e.db().upsert(k.car, std::slice::from_ref(&row)).unwrap();
    under_way(&k, false, start, now - 5_000);
    let new = timeline::charge_id(k.car, start).to_string();
    (k, row, new, start)
}

#[test]
fn a_charge_starting_later_than_charge_gap_ms_after_the_newest_row_is_its_own_not_that_row_going_on() {
    let gap = crate::Options::default().params.charge_gap_ms;
    let (k, row, new, start) = charge_after(gap + 30_000);
    assert_eq!(charges_shown(&k), [(new, true, true), (row.id.to_string(), false, false)]);
    assert_eq!(
        super::now::now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().since_ms,
        Some(start)
    );
}

#[test]
fn a_charge_starting_within_charge_gap_ms_after_the_newest_row_is_that_row_going_on() {
    let gap = crate::Options::default().params.charge_gap_ms;
    let (k, row, _, _) = charge_after(gap - 30_000);
    assert_eq!(charges_shown(&k), [(row.id.to_string(), false, true)]);
    assert_eq!(
        super::now::now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().since_ms,
        Some(row.start_ms)
    );
}
