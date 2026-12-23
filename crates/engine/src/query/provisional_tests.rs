//! The drive or charge under way that the history has no row of yet, on the first page of the drives and charges
//! lists ([`super::now::provisional_of`]).

#![allow(clippy::unwrap_used)]

use super::Paging;
use super::charges::{self, ChargesQuery};
use super::drives::{self, DrivesQuery};
use crate::Engine;
use model::{Car, CarId, Charge, Drive, Gear, Input, Now, Sample, Source, State};
use std::sync::Arc;

const MIN: u64 = 60_000;

struct Kit {
    _dir: tempfile::TempDir,
    e: Engine,
    car: CarId,
    other: CarId,
    _rt: tokio::runtime::Runtime,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let new_car = |name: &str| {
        db.create_car(Car {
            id: 0,
            name: name.into(),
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
        .id
    };
    let (car, other) = (new_car("Under way"), new_car("Someone else's"));
    let e = Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default());
    // a runtime for the queries, as a started engine has (a charges list reads the keys' chains on it), without the
    // engine's own work
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    *crate::lock(&e.inner.handle) = Some(rt.handle().clone());
    Kit { _dir: dir, e, car, other, _rt: rt }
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
    // each second as it came, the car's Now then being that second (seconds more than `OLD_LOG_MS` older than the
    // Now they come with say nothing new: a charge longer than that told in one go would start late)
    for s in &samples {
        k.e.inner.live.note_activity(k.car, Input::Smo, std::slice::from_ref(s), s.t_ms, None, None, Some(doing));
    }
}

fn drive(car: CarId, start: u64, end: u64) -> Drive {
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
        inputs: model::Inputs::SMO,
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
        inputs: model::Inputs::SMO,
        rules_version: 0,
    }
}

/// The whole answer and the short list (`summary=0`) have the rows and the cursor the pass over every row gives, and
/// the whole answer its summary, the drive under way with them (its time so far is the moment's, so it is left out of
/// the look).
fn short_is_whole(k: &Kit, q: &DrivesQuery, paging: &Paging) {
    let still = |mut rows: Vec<drives::DriveView>| {
        for v in rows.iter_mut().filter(|v| v.flags.in_progress) {
            (v.duration_ms, v.speed_avg_kph) = (0, None);
        }
        rows
    };
    let every = drives::answer(&k.e, k.car, q, paging, true).unwrap().body;
    let whole = drives::drives(&k.e, k.car, q, paging).unwrap().body;
    let short = drives::short_list(&k.e, k.car, q, paging).unwrap().body;
    let rows = still(every.items);
    assert_eq!(still(short.items), rows, "{q:?} {paging:?}");
    assert_eq!(still(whole.items), rows, "{q:?} {paging:?}");
    assert_eq!((&short.next, &whole.next), (&every.next, &every.next), "{q:?} {paging:?}");
    let (mut summary, want) = (whole.summary, every.summary);
    assert!(summary.duration_ms.abs_diff(want.duration_ms) < MIN, "{summary:?} {want:?}");
    summary.duration_ms = want.duration_ms;
    assert_eq!(summary, want, "{q:?} {paging:?}");
}

#[test]
fn the_short_list_has_the_drive_under_way_where_the_whole_answer_has_it() {
    let k = kit();
    let now = crate::now_ms();
    let day = 86_400_000;
    let old: Vec<Drive> = (1..=3).map(|d| drive(k.car, now - d * day, now - d * day + 20 * MIN)).collect();
    k.e.db().upsert(k.car, &old).unwrap();
    let start = now - 10 * MIN;
    let look = || {
        for dir in ["asc", "desc"] {
            let q = DrivesQuery { dir: Some(dir.into()), ..DrivesQuery::default() };
            let going = DrivesQuery { flags: Some("in_progress".into()), ..q.clone() };
            let before = DrivesQuery { period: super::Period::new(None, Some(start)), ..q.clone() };
            for q in [q, going, before] {
                for limit in [1, 2, 3, 4, 10] {
                    let mut paging = Paging::first(limit);
                    loop {
                        short_is_whole(&k, &q, &paging);
                        paging.after = drives::short_list(&k.e, k.car, &q, &paging).unwrap().body.next;
                        if paging.after.is_none() {
                            break;
                        }
                    }
                }
            }
        }
    };
    look();
    under_way(&k, true, start, now - 5_000);
    let q = DrivesQuery::default();
    assert!(drives::short_list(&k.e, k.car, &q, &Paging::first(1)).unwrap().body.items[0].flags.provisional);
    look();
    // the history has its row
    k.e.db().upsert(k.car, &[drive(k.car, start, now - 4 * MIN)]).unwrap();
    let rows = drives::short_list(&k.e, k.car, &q, &Paging::first(1)).unwrap().body.items;
    assert!(!rows[0].flags.provisional);
    look();
    // (its time runs to now, not to its row's end)
    let summary = drives::drives(&k.e, k.car, &q, &Paging::first(1)).unwrap().body.summary;
    assert_eq!(summary.count, 4);
    assert!(summary.duration_ms >= 70 * MIN, "{summary:?}");
}

#[test]
fn a_drive_under_way_the_history_lacks_heads_the_first_page_only_with_no_made_up_figures() {
    let k = kit();
    let now = crate::now_ms();
    let day = 86_400_000;
    // three drives in the history, days ago
    let old: Vec<Drive> = (1..=3).map(|d| drive(k.car, now - d * day, now - d * day + 20 * MIN)).collect();
    k.e.db().upsert(k.car, &old).unwrap();
    let start = now - 10 * MIN;
    under_way(&k, true, start, now - 5_000);
    let q = DrivesQuery::default();
    let page = drives::drives(&k.e, k.car, &q, &Paging::first(2)).unwrap().body;
    assert_eq!(page.items.len(), 2);
    let p = &page.items[0];
    assert_eq!(p.id, timeline::drive_id(k.car, start).to_string());
    assert!(p.flags.provisional && p.flags.in_progress, "{:?}", p.flags);
    assert_eq!((p.start_ms, p.end_ms), (start, None));
    // the odometer's distance so far; nothing the history works out
    assert!(p.distance_km.is_some_and(|km| (km - 10.0).abs() < 0.2), "{:?}", p.distance_km);
    assert_eq!((p.energy_kwh, p.wh_per_km, p.speed_max_kph, p.start_soc_pct), (None, None, None, None));
    assert_eq!(p.end.label.as_deref(), Some("Driving now"));
    assert!(!page.items[1].flags.provisional);
    // the summary counts the history's rows alone
    assert_eq!(page.summary.count, 3);
    // the next page: the history's rows, never the provisional one again
    let next = Paging { limit: Some(2), after: page.next.clone() };
    let rest = drives::drives(&k.e, k.car, &q, &next).unwrap().body;
    assert_eq!(rest.items.len(), 2, "{:?}", rest.items.iter().map(|d| &d.id).collect::<Vec<_>>());
    assert!(rest.items.iter().all(|d| !d.flags.provisional));
    assert!(rest.next.is_none());
    // a filter its inputs do not pass (SMO's values, not the Tesla API's), or a period it does not start in
    let api = DrivesQuery { source: Some("tesla_api".into()), ..DrivesQuery::default() };
    assert!(drives::drives(&k.e, k.car, &api, &Paging::first(10)).unwrap().body.items.is_empty());
    let before = DrivesQuery { period: super::Period::new(None, Some(start)), ..DrivesQuery::default() };
    let rows = drives::drives(&k.e, k.car, &before, &Paging::first(10)).unwrap().body.items;
    assert!(rows.iter().all(|d| !d.flags.provisional));
    // `flags=in_progress` keeps it
    let going = DrivesQuery { flags: Some("in_progress".into()), ..DrivesQuery::default() };
    let rows = drives::drives(&k.e, k.car, &going, &Paging::first(10)).unwrap().body.items;
    assert_eq!(rows.iter().map(|d| d.flags.provisional).collect::<Vec<_>>(), [true]);
    // no charges list shows it
    let cs = charges::car_charges(&k.e, k.car, &ChargesQuery::default(), &Paging::first(10)).unwrap();
    assert!(cs.items.is_empty());
}

#[test]
fn the_history_s_row_takes_the_provisional_drive_s_place() {
    let k = kit();
    let now = crate::now_ms();
    let start = now - 10 * MIN;
    under_way(&k, true, start, now - 5_000);
    // the car's work got to part of the drive: its row reaches into it
    k.e.db().upsert(k.car, &[drive(k.car, start, now - 4 * MIN)]).unwrap();
    let rows = drives::drives(&k.e, k.car, &DrivesQuery::default(), &Paging::first(10)).unwrap().body.items;
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].flags.provisional);
}

#[test]
fn a_drive_whose_data_stopped_long_ago_is_left_to_the_history() {
    let k = kit();
    let at = crate::now_ms() - 2 * super::now::STALE_MS;
    under_way(&k, true, at - 10 * MIN, at);
    let rows = drives::drives(&k.e, k.car, &DrivesQuery::default(), &Paging::first(10)).unwrap().body.items;
    assert!(rows.is_empty(), "{rows:?}");
}

#[test]
fn a_charge_under_way_shows_since_when_and_nothing_else_on_the_first_page_of_the_cars_that_see_it() {
    let k = kit();
    let now = crate::now_ms();
    let day = 86_400_000;
    let old: Vec<Charge> = (1..=3).map(|d| charge(k.car, now - d * day, now - d * day + 60 * MIN)).collect();
    k.e.db().upsert(k.car, &old).unwrap();
    let start = now - 30 * MIN;
    let at = now - 5_000;
    under_way(&k, false, start, at);
    let q = ChargesQuery::default();
    let page = charges::charges(&k.e, &[k.car, k.other], &q, &Paging::first(2)).unwrap();
    assert_eq!(page.items.len(), 2);
    let p = &page.items[0];
    assert_eq!(p.id, timeline::charge_id(k.car, start).to_string());
    assert!(p.flags.provisional && p.flags.in_progress && !p.has_gaps, "{:?}", p.flags);
    assert_eq!((p.start_ms, p.end_ms, p.charging_ms), (start, None, Some(at - start)));
    assert_eq!((p.energy_added_kwh, p.energy_grid_kwh, p.power_avg_kw, p.start_soc_pct), (None, None, None, None));
    assert!(p.cost.is_none() && p.place.is_none() && p.kind.is_none());
    // the totals count the history's rows alone
    assert_eq!(page.totals.count, 3);
    let next = Paging { limit: Some(2), after: page.next.clone() };
    let rest = charges::charges(&k.e, &[k.car, k.other], &q, &next).unwrap();
    assert_eq!(rest.items.len(), 2);
    assert!(rest.items.iter().all(|c| !c.flags.provisional));
    // an account that does not see the car is never given it
    let theirs = charges::charges(&k.e, &[k.other], &q, &Paging::first(10)).unwrap();
    assert!(theirs.items.is_empty(), "{:?}", theirs.items);
    // its kind is unknown: `kind=dc` passes it over, `kind=unknown` keeps it
    let dc = ChargesQuery { kind: Some("dc".into()), ..ChargesQuery::default() };
    assert!(charges::car_charges(&k.e, k.car, &dc, &Paging::first(10)).unwrap().items.is_empty());
    let unknown = ChargesQuery { kind: Some("unknown".into()), ..ChargesQuery::default() };
    let rows = charges::car_charges(&k.e, k.car, &unknown, &Paging::first(10)).unwrap().items;
    assert_eq!(rows.iter().map(|c| c.flags.provisional).collect::<Vec<_>>(), [true]);
    // no drives list shows it
    assert!(drives::drives(&k.e, k.car, &DrivesQuery::default(), &Paging::first(10)).unwrap().body.items.is_empty());
}

#[test]
fn the_now_says_its_drive_under_way_is_provisional_until_the_history_has_its_row() {
    let k = kit();
    let now = crate::now_ms();
    let start = now - 10 * MIN;
    under_way(&k, true, start, now - 5_000);
    // no page or track to read for it yet
    let d = super::now::now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().drive.unwrap();
    assert_eq!(d.drive_id, timeline::drive_id(k.car, start).to_string());
    assert!(d.provisional, "{d:?}");
    k.e.db().upsert(k.car, &[drive(k.car, start, now - 5_000)]).unwrap();
    let d = super::now::now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().drive.unwrap();
    assert!(!d.provisional, "{d:?}");
}

#[test]
fn a_charge_under_way_is_at_no_place_kind_its_place_being_unknown_yet() {
    let k = kit();
    let now = crate::now_ms();
    under_way(&k, false, now - 30 * MIN, now - 5_000);
    let all = charges::car_charges(&k.e, k.car, &ChargesQuery::default(), &Paging::first(10)).unwrap().items;
    assert_eq!(all.iter().map(|c| c.flags.provisional).collect::<Vec<_>>(), [true]);
    // not "at no saved place": it may be at home or at a Supercharger
    for kind in ["none", "home", "charger"] {
        let q = ChargesQuery { place_kind: Some(kind.into()), ..ChargesQuery::default() };
        let rows = charges::car_charges(&k.e, k.car, &q, &Paging::first(10)).unwrap().items;
        assert!(rows.is_empty(), "place_kind={kind}: {rows:?}");
    }
}

#[test]
fn oldest_first_the_drive_under_way_is_on_the_last_page_and_a_list_by_distance_leaves_it_out() {
    let k = kit();
    let now = crate::now_ms();
    let day = 86_400_000;
    let old: Vec<Drive> = (1..=3).map(|d| drive(k.car, now - d * day, now - d * day + 20 * MIN)).collect();
    k.e.db().upsert(k.car, &old).unwrap();
    let start = now - 10 * MIN;
    under_way(&k, true, start, now - 5_000);
    let asc = DrivesQuery { sort: Some("start".into()), dir: Some("asc".into()), ..DrivesQuery::default() };
    let first = drives::drives(&k.e, k.car, &asc, &Paging::first(2)).unwrap().body;
    assert!(first.items.iter().all(|d| !d.flags.provisional));
    let next = Paging { limit: Some(2), after: first.next.clone() };
    let last = drives::drives(&k.e, k.car, &asc, &next).unwrap().body;
    assert_eq!(last.items.iter().map(|d| d.flags.provisional).collect::<Vec<_>>(), [false, true]);
    assert_eq!(last.items[1].id, timeline::drive_id(k.car, start).to_string());
    assert!(last.next.is_none());
    // by distance (it grows as it goes on): left out
    let far = DrivesQuery { sort: Some("distance".into()), ..DrivesQuery::default() };
    let rows = drives::drives(&k.e, k.car, &far, &Paging::first(10)).unwrap().body.items;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|d| !d.flags.provisional));
}

#[test]
fn oldest_first_the_charge_under_way_is_on_the_last_page_and_a_list_by_duration_leaves_it_out() {
    let k = kit();
    let now = crate::now_ms();
    let day = 86_400_000;
    let old: Vec<Charge> = (1..=3).map(|d| charge(k.car, now - d * day, now - d * day + 60 * MIN)).collect();
    k.e.db().upsert(k.car, &old).unwrap();
    let start = now - 30 * MIN;
    under_way(&k, false, start, now - 5_000);
    let asc = ChargesQuery { sort: Some("start".into()), dir: Some("asc".into()), ..ChargesQuery::default() };
    let first = charges::car_charges(&k.e, k.car, &asc, &Paging::first(2)).unwrap();
    assert!(first.items.iter().all(|c| !c.flags.provisional));
    let next = Paging { limit: Some(2), after: first.next.clone() };
    let last = charges::car_charges(&k.e, k.car, &asc, &next).unwrap();
    assert_eq!(last.items.iter().map(|c| c.flags.provisional).collect::<Vec<_>>(), [false, true]);
    assert!(last.next.is_none());
    let long = ChargesQuery { sort: Some("duration".into()), ..ChargesQuery::default() };
    let rows = charges::car_charges(&k.e, k.car, &long, &Paging::first(10)).unwrap().items;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|c| !c.flags.provisional));
}

#[test]
fn a_drive_seen_again_soon_after_the_history_s_row_ends_is_that_row_not_a_second_one() {
    let k = kit();
    let now = crate::now_ms();
    // the history's row of the drive ends a minute before the newest values show it going on (a restart while the
    // car's work is behind: the fast path sees the drive from its newest log only)
    let began = now - 30 * MIN;
    let row = drive(k.car, began, now - 11 * MIN);
    k.e.db().upsert(k.car, std::slice::from_ref(&row)).unwrap();
    under_way(&k, true, now - 10 * MIN, now - 5_000);
    let rows = drives::drives(&k.e, k.car, &DrivesQuery::default(), &Paging::first(10)).unwrap().body.items;
    assert_eq!(
        rows.iter().map(|d| (d.id.clone(), d.flags.provisional)).collect::<Vec<_>>(),
        [(row.id.to_string(), false)]
    );
    // the list shows that row going on, as the Now does: to now, not ended at the row's end
    assert!(rows[0].flags.in_progress, "{:?}", rows[0].flags);
    assert_eq!(rows[0].end_ms, None);
    assert_eq!(rows[0].end.label.as_deref(), Some("Driving now"));
    assert!(rows[0].duration_ms >= now - began, "{}", rows[0].duration_ms);
    let n = super::now::now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let d = n.drive.unwrap();
    assert_eq!((d.drive_id.as_str(), d.provisional, d.start_ms), (row.id.to_string().as_str(), false, began));
    assert_eq!(n.since_ms, Some(began));
    // one that began well after the row ended is a drive of its own
    let k = kit();
    k.e.db().upsert(k.car, &[drive(k.car, began, now - 13 * MIN)]).unwrap();
    under_way(&k, true, now - 10 * MIN, now - 5_000);
    let rows = drives::drives(&k.e, k.car, &DrivesQuery::default(), &Paging::first(10)).unwrap().body.items;
    assert_eq!(rows.iter().map(|d| d.flags.provisional).collect::<Vec<_>>(), [true, false]);
}

#[test]
fn a_charge_seen_again_soon_after_the_history_s_row_ends_is_that_row_not_a_second_one() {
    let k = kit();
    let now = crate::now_ms();
    let began = now - 60 * MIN;
    let row = charge(k.car, began, now - 12 * MIN);
    k.e.db().upsert(k.car, std::slice::from_ref(&row)).unwrap();
    under_way(&k, false, now - 10 * MIN, now - 5_000);
    let rows = charges::car_charges(&k.e, k.car, &ChargesQuery::default(), &Paging::first(10)).unwrap().items;
    assert_eq!(
        rows.iter().map(|c| (c.id.clone(), c.flags.provisional)).collect::<Vec<_>>(),
        [(row.id.to_string(), false)]
    );
    // the list shows that row going on, as the Now does
    assert!(rows[0].flags.in_progress, "{:?}", rows[0].flags);
    assert_eq!(rows[0].end_ms, None);
    assert_eq!(
        super::now::now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().since_ms,
        Some(began)
    );
}
