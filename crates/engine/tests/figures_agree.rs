#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Figures that must agree between pages: an API-only drive's gaps, track and speed bands; Wh/km over the drives with
//! energy; the logbook against the drives list; unknown parked energy; Trip's charge kinds and moving speed; track
//! thinning. Rows are seeded straight into the database; made-up values, the open sea.

use engine::query::{self, Paging, Period};
use engine::{Engine, Options};
use model::{CarId, Charge, Drive, Gear, Now, Position, Sample, Source, State, StateSpan};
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

/// Speed bands as (from, seconds).
type Bands = Vec<(f64, u64)>;

/// The drive stats' speed bands, and those of the only drive's own page.
fn both_bands(k: &Kit, car: CarId, drive: u64) -> (Bands, Bands) {
    let all = query::drives::drive_stats(&k.engine, car, &Period::all(), None, now_after_day()).unwrap().body;
    assert_eq!(all.count, 1, "{all:?}");
    let one = query::drives::drive(&k.engine, car, drive, None).unwrap();
    (
        all.speed_bands.iter().map(|b| (b.from_kph, b.seconds)).collect(),
        one.speed_bands.iter().map(|b| (b.from_kph, b.seconds)).collect(),
    )
}

#[test]
fn drive_stats_count_the_speed_bands_of_an_api_only_drive_as_its_page_does() {
    let k = kit();
    let (car, listed) = api_only_drive(&k);
    let (stats, page) = both_bands(&k, car, listed.id.parse().unwrap());
    assert!(!stats.is_empty(), "no speed bands in the drive stats");
    assert_eq!(stats, page);
}

#[test]
fn drive_stats_count_the_stretch_of_a_drive_only_an_api_read() {
    let k = kit();
    // 20 minutes: the bridge every second at 55 km/h for the first ten, an API every 15 s at 75 km/h all along
    let start = D + 8 * H;
    let at = |s: u64, kmh: f64| Sample { t_ms: start + s * 1000, speed_kmh: Some(kmh), ..Sample::default() };
    let smo: Vec<Sample> = (0..600).map(|s| at(s, 55.0)).collect();
    let api: Vec<Sample> = (0..=1200).step_by(15).map(|s| at(s, 75.0)).collect();
    let end = start + 20 * MIN;
    k.db.write_points(k.car, model::Stream::Smo, start, end + 1, &smo).unwrap();
    k.db.write_points(k.car, model::Stream::TeslaApi, start, end + 1, &api).unwrap();
    let mut d = live_drive(&k, start, 20, 22.0, Some(3.0));
    d.inputs = model::Inputs::BOTH;
    let id = d.id;
    put_drives(&k, &[d]);
    let (stats, page) = both_bands(&k, k.car, id);
    let froms: Vec<f64> = stats.iter().map(|b| b.0).collect();
    assert_eq!(froms, vec![50.0, 70.0], "both stretches: {stats:?}");
    assert_eq!(stats, page);
}

// ---------------------------------------------------------------------------------------------------------------
// Time is unknown where no source knows the car's state, once, in Statistics and in a stop alike.

fn state(k: &Kit, source: Source, state: State, a: u64, b: u64) -> db::StateRow {
    let id = match source {
        Source::Live => timeline::drive_id(k.car, a),
        _ => engine::importer::imported_id_of(source, k.car, (a / MIN) as i64),
    };
    let inputs = if source == Source::Live { model::Inputs::SMO } else { model::Inputs::NONE };
    let span = StateSpan { car: k.car, state, start_ms: a, end_ms: b, buses: Vec::new(), source, inputs };
    db::StateRow { id, span }
}

fn ending_at_home(mut d: Drive) -> Drive {
    d.end = Some(Position { t_ms: d.end_ms, lat: HOME.0, lon: HOME.1, ..Position::default() });
    d
}

/// The day's unknown time and recorded share in Statistics, and the unknown time of the stop from 01:00 to 20:00.
fn unknown_with(states: &[(Source, State, u64, u64)]) -> (u64, Option<f64>, u64) {
    let k = kit();
    put_drives(
        &k,
        &[
            ending_at_home(live_drive(&k, D, 60, 10.0, Some(2.0))),
            ending_at_home(live_drive(&k, D + 20 * H, 60, 10.0, Some(2.0))),
        ],
    );
    let rows: Vec<db::StateRow> = states.iter().map(|&(src, s, a, b)| state(&k, src, s, D + a, D + b)).collect();
    k.db.upsert(k.car, &rows).unwrap();
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
    let c = &s.items[0].completeness;
    let q = query::travel::VisitsQuery { period: day(), ..Default::default() };
    let v = query::travel::visits(&k.engine, &[k.car], &q, &Paging::first(10)).unwrap();
    let stop = v.items.iter().find(|v| v.arrived_ms == D + H).unwrap_or_else(|| panic!("the stop in {:?}", v.items));
    (c.unknown_ms, c.recorded_pct, stop.unknown_ms)
}

#[test]
fn an_imports_offline_time_the_cars_own_log_knows_is_not_unknown() {
    let rows = [(Source::Live, State::Asleep, 0, 24 * H), (Source::Teslamate, State::Unknown, 2 * H, 8 * H)];
    assert_eq!(unknown_with(&rows), (0, Some(100.0), 0));
}

#[test]
fn a_little_unknown_time_is_never_all_recorded() {
    // 3 s of a day: 99.9965 % of it recorded
    let (a, b) = (3 * H, 3 * H + 3_000);
    let (unknown, recorded, _) = unknown_with(&[
        (Source::Live, State::Asleep, 0, a),
        (Source::Live, State::Unknown, a, b),
        (Source::Live, State::Asleep, b, 24 * H),
    ]);
    assert_eq!((unknown, recorded), (3_000, Some(99.99)));
}

#[test]
fn time_unknown_to_both_sources_counts_once() {
    let got = unknown_with(&[
        (Source::Live, State::Asleep, 0, 3 * H),
        (Source::Teslamate, State::Unknown, 2 * H, 7 * H),
        (Source::Live, State::Unknown, 3 * H, 6 * H),
        (Source::Live, State::Asleep, 6 * H, 24 * H),
    ]);
    assert_eq!(got, (3 * H, Some(87.5), 3 * H));
}

#[test]
fn a_hole_in_the_cars_own_log_an_import_knows_is_not_unknown() {
    let got = unknown_with(&[
        (Source::Live, State::Asleep, 0, 3 * H),
        (Source::Teslamate, State::Asleep, 2 * H, 7 * H),
        (Source::Live, State::Unknown, 3 * H, 6 * H),
        (Source::Live, State::Asleep, 6 * H, 24 * H),
    ]);
    assert_eq!(got, (0, Some(100.0), 0));
}

/// Data health lists the same unknown time: each moment once whoever tells it, slivers only counted.
#[test]
fn data_health_lists_one_unknown_time_once_and_no_slivers() {
    let k = kit();
    // (an id is of its row's second: another input's row gets the next one)
    let by_api = |mut r: db::StateRow| {
        r.id += 1;
        r.span.inputs = model::Inputs::TESLA_API;
        r
    };
    let (t, u, w) = (D + 3 * H, D + 10 * H, D + 15 * H);
    let rows = [
        state(&k, Source::Live, State::Asleep, D, t),
        // told by two inputs from the same moment
        state(&k, Source::Live, State::Unknown, t, t + 8_000),
        by_api(state(&k, Source::Live, State::Unknown, t, t + 12 * MIN)),
        state(&k, Source::Live, State::Asleep, t + 12 * MIN, u),
        state(&k, Source::Live, State::Unknown, u, u + 200),
        by_api(state(&k, Source::Live, State::Asleep, u + 200, w)),
        // and told in two pieces half a second apart
        state(&k, Source::Live, State::Unknown, w, w + 5 * MIN),
        state(&k, Source::Live, State::Unknown, w + 5 * MIN + 500, w + 9 * MIN),
        state(&k, Source::Live, State::Asleep, w + 9 * MIN, D + 24 * H),
    ];
    k.db.upsert(k.car, &rows).unwrap();
    let h = query::system::health(&k.engine, k.car, &day()).unwrap().body;
    let spans: Vec<(u64, Option<u64>)> = h.unknown_spans.iter().map(|s| (s.start_ms, s.end_ms)).collect();
    assert_eq!(spans, [(t, Some(t + 12 * MIN)), (w, Some(w + 9 * MIN))]);
    assert_eq!(h.unknown_spans_total, 2);
    assert_eq!(h.unknown_ms, 12 * MIN + 200 + 9 * MIN - 500, "all of it");
}

/// A car whose data stopped while it slept: the time since is unknown on every page, not known asleep.
#[test]
fn the_time_since_the_newest_data_is_unknown_on_every_page() {
    let k = kit();
    let stop = D + 12 * H;
    put_drives(&k, &[with_odo(live_drive(&k, D + 8 * H, 60, 30.0, Some(5.0)), Some(1000.0), Some(1030.0))]);
    let rows = [
        state(&k, Source::Live, State::Online, D, D + 10 * H),
        state(&k, Source::Live, State::Asleep, D + 10 * H, stop),
    ];
    k.db.upsert(k.car, &rows).unwrap();
    let two = Period::new(Some(D), Some(D + 48 * H));
    let e = &k.engine;
    let s = query::reports::statistics(e, &[k.car], "day", &two, &Paging::first(10)).unwrap().items;
    let of = |r: &query::reports::StatRow| (r.completeness.unknown_ms, r.distance_odometer_km);
    assert_eq!((of(&s[1]), of(&s[0])), ((12 * H, Some(30.0)), (24 * H, None)), "a day of no data is no 0 km: {s:?}");
    let h = query::system::health(e, k.car, &two).unwrap().body;
    assert_eq!((h.unknown_ms, h.unknown_spans_total), (36 * H, 1), "{:?}", h.unknown_spans);
    let strip = query::timeline::activity(e, k.car, &two).unwrap().body.items;
    let last = strip.last().unwrap();
    assert_eq!((last.kind, last.start_ms, last.end_ms), ("unknown", stop, D + 48 * H), "{strip:?}");
    // the gaps list names it as the one still going, and only where it starts in the period
    let gaps = |p: &Period| query::reports::gaps(e, k.car, p, &Paging::first(10)).unwrap().body.items;
    let g = gaps(&two);
    assert_eq!(g.iter().map(|g| (g.start_ms, g.end_ms)).collect::<Vec<_>>(), [(stop, None)]);
    assert!(g[0].duration_ms > 36 * H);
    assert!(gaps(&Period::new(Some(D + 24 * H), None)).is_empty());
    let q = query::timeline::TimelineQuery { period: two, kinds: Some("gap".into()), ..Default::default() };
    let t = query::timeline::timeline(e, k.car, &q, &Paging::first(10)).unwrap().body.items;
    assert_eq!(t.iter().map(|r| (r.start_ms, r.end_ms)).collect::<Vec<_>>(), [(stop, None)]);
}

#[test]
fn where_the_owner_chose_the_import_its_states_alone_say_what_is_unknown() {
    let k = kit();
    let imported = |n: i64, start: u64| {
        let mut d = live_drive(&k, start, 30, 10.0, Some(2.0));
        d.id = engine::importer::imported_id_of(Source::Teslamate, k.car, n);
        d.source = Source::Teslamate;
        d.inputs = model::Inputs::NONE;
        d
    };
    put_drives(&k, &[imported(1, D + H), imported(2, D + 10 * H)]);
    k.db.upsert(
        k.car,
        &[
            state(&k, Source::Live, State::Asleep, D, D + 24 * H),
            state(&k, Source::Teslamate, State::Unknown, D + 2 * H, D + 8 * H),
        ],
    )
    .unwrap();
    let unknown = || {
        let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
        s.items[0].completeness.unknown_ms
    };
    assert_eq!(unknown(), 0, "the car's own log until the owner says otherwise");
    let o = query::system::overlaps(&k.engine, k.car, &Paging::first(10)).unwrap().body.items;
    assert_eq!(o.len(), 1, "{o:?}");
    query::system::set_overlap(&k.engine, k.car, &o[0].id, "import:teslamate", None).unwrap();
    assert_eq!(unknown(), 6 * H);
}

// ---------------------------------------------------------------------------------------------------------------
// A stop that goes on after the period has its days counted up to the period's end, as its time is.

#[test]
fn a_stop_that_goes_on_lasts_as_long_on_travel_as_in_the_suggested_places() {
    let k = kit();
    // two stops at one spot, the second still going on though the car sent nothing since
    let drives = [D + 8 * H, D + 20 * H].map(|t| ending_at_home(live_drive(&k, t, 60, 10.0, Some(2.0))));
    put_drives(&k, &drives);
    let (e, cars) = (&k.engine, [k.car]);
    let q = query::travel::VisitsQuery::default();
    let g = query::travel::visit_groups(e, &cars, &q, query::travel::Level::Place, None, &Paging::first(5)).unwrap();
    let s = query::places::suggestions(e, &cars, None).unwrap().items;
    assert_eq!((g.items.len(), s.len(), s[0].visits), (1, 1, 2), "{s:?}");
    assert!(s[0].dwell_ms > 11 * H + 24 * H, "the second one goes on: {s:?}");
    assert!(s[0].dwell_ms.abs_diff(g.items[0].dwell_ms) < 60_000, "{} {}", s[0].dwell_ms, g.items[0].dwell_ms);
}

#[test]
fn travel_counts_the_days_of_a_stop_only_inside_the_period() {
    let k = kit();
    let day_ms = 24 * H;
    // at home from 28 December 10:00 to 20 January 08:00; December asked
    let left = T0 + 19 * day_ms + 8 * H;
    put_drives(
        &k,
        &[
            ending_at_home(live_drive(&k, T0 - 4 * day_ms + 9 * H, 60, 10.0, Some(2.0))),
            ending_at_home(live_drive(&k, left, 60, 10.0, Some(2.0))),
        ],
    );
    let asked = |to: u64| query::travel::VisitsQuery {
        period: Period::new(Some(T0 - 31 * day_ms), Some(to)),
        ..Default::default()
    };
    let (e, cars, paging) = (&k.engine, [k.car], Paging::first(50));
    let q = asked(T0);
    for level in [query::travel::Level::Place, query::travel::Level::City] {
        let g = query::travel::visit_groups(e, &cars, &q, level, None, &paging).unwrap();
        assert_eq!((g.items[0].days, g.items[0].dwell_ms), (4, 3 * day_ms + 14 * H), "{level:?}");
    }
    assert_eq!(query::travel::visits_summary(e, &cars, &q).unwrap().days, 4);
    let days = query::travel::visit_days(e, &cars, &q, &paging).unwrap().items;
    let dates: Vec<&str> = days.iter().map(|d| d.date.as_str()).collect();
    assert_eq!(dates, ["2025-12-31", "2025-12-30", "2025-12-29", "2025-12-28"]);
    assert_eq!(days[0].last_ms, T0);
    // a period that ends in the morning the car left, before it did: that day up to there, without the drive out
    let to = left - 2 * H;
    let days = query::travel::visit_days(e, &cars, &asked(to), &paging).unwrap().items;
    assert_eq!((days[0].date.as_str(), days[0].last_ms), ("2026-01-20", to));
    assert!(days[0].drives.is_empty(), "{:?}", days[0]);
}

// ---------------------------------------------------------------------------------------------------------------
// A stay a gap in the data cuts: each parked row has its own change, never the whole stay's.

/// Parked from 18:00 at 80 % (320 km) to 07:00 at 70 % (280 km), with no data from 23:00 to 02:00.
fn a_stay_with_a_gap(k: &Kit) {
    let mut c = k.db.car(k.car).unwrap().unwrap();
    c.efficiency_wh_km = Some(150.0);
    k.db.update_car(c).unwrap();
    let mut before = live_drive(k, D + 17 * H, 60, 30.0, Some(5.0));
    (before.start_soc, before.end_soc) = (Some(90.0), Some(80.0));
    (before.start_range_km, before.end_range_km) = (Some(360.0), Some(320.0));
    let mut after = live_drive(k, D + 31 * H, 60, 30.0, Some(5.0));
    (after.start_soc, after.end_soc) = (Some(70.0), Some(60.0));
    (after.start_range_km, after.end_range_km) = (Some(280.0), Some(240.0));
    put_drives(k, &[before, after]);
    k.db.upsert(
        k.car,
        &[
            state(k, Source::Live, State::Online, D + 17 * H, D + 23 * H),
            state(k, Source::Live, State::Unknown, D + 23 * H, D + 26 * H),
            state(k, Source::Live, State::Online, D + 26 * H, D + 32 * H),
        ],
    )
    .unwrap();
}

/// A parked row's start, battery % at its end and the change of it, and kWh.
type ParkedRow = (u64, Option<f64>, Option<f64>, Option<f64>);

/// The parked rows from the day's start to `to`, oldest first.
fn parked_rows(k: &Kit, to: u64) -> Vec<ParkedRow> {
    let q = query::timeline::TimelineQuery {
        period: Period::new(Some(D), Some(to)),
        kinds: Some("parked".into()),
        ..Default::default()
    };
    let rows = query::timeline::timeline(&k.engine, k.car, &q, &Paging::first(10)).unwrap().body.items;
    rows.iter().rev().map(|r| (r.start_ms, r.soc_end_pct, r.soc_delta_pct, r.energy_delta_kwh)).collect()
}

#[test]
fn the_parked_rows_around_a_gap_each_show_their_own_loss() {
    let k = kit();
    a_stay_with_a_gap(&k);
    let at = |t: u64, soc: f64| Sample { t_ms: t, soc: Some(soc), range_km: Some(soc * 4.0), ..Sample::default() };
    let samples = [
        at(D + 18 * H, 80.0),
        at(D + 23 * H - 10_000, 78.0),
        at(D + 26 * H + 10_000, 76.0),
        at(D + 31 * H - 10_000, 70.0),
    ];
    k.db.write_points(k.car, model::Stream::Smo, D + 17 * H, D + 32 * H, &samples).unwrap();
    let rows = parked_rows(&k, D + 32 * H);
    assert_eq!(rows.len(), 2, "{rows:?}");
    // (the energy from the range: 8 km and 24 km at 150 Wh/km)
    assert_eq!(rows[0], (D + 18 * H, Some(78.0), Some(-2.0), Some(-1.2)));
    assert_eq!(rows[1], (D + 26 * H, Some(70.0), Some(-6.0), Some(-3.6)));
}

#[test]
fn the_parked_rows_around_a_gap_say_nothing_at_the_cut_without_a_sample_there() {
    let k = kit();
    a_stay_with_a_gap(&k);
    let rows = parked_rows(&k, D + 32 * H);
    assert_eq!(rows, [(D + 18 * H, None, None, None), (D + 26 * H, Some(70.0), None, None)]);
}

#[test]
fn the_parked_row_before_the_silence_that_goes_on_ends_with_the_cars_newest_values() {
    let k = kit();
    let mut d = live_drive(&k, D + 17 * H, 60, 30.0, Some(5.0));
    (d.start_soc, d.end_soc) = (Some(90.0), Some(80.0));
    put_drives(&k, &[d]);
    k.db.upsert(k.car, &[state(&k, Source::Live, State::Online, D + 17 * H, D + 20 * H)]).unwrap();
    let sample = Sample { t_ms: D + 20 * H, soc: Some(79.0), ..Sample::default() };
    let now = Now { car: k.car, at_ms: D + 20 * H, state: Some(State::Online), sample, ..Now::default() };
    k.db.set_now(now).unwrap();
    assert_eq!(parked_rows(&k, D + 24 * H), [(D + 18 * H, Some(79.0), Some(-1.0), None)]);
}

// ---------------------------------------------------------------------------------------------------------------
// The share of time parked leaves out the part of a drive that began before the period.

#[test]
fn a_drive_over_midnight_is_driven_time_on_both_days() {
    let k = kit();
    // 23:00 to 02:00, every hour of both days known
    put_drives(&k, &[live_drive(&k, D + 23 * H, 180, 200.0, Some(30.0))]);
    k.db.upsert(k.car, &[state(&k, Source::Live, State::Online, D, D + 48 * H)]).unwrap();
    let parked = |from: u64| {
        let p = Period::new(Some(from), Some(from + 24 * H));
        query::timeline::states(&k.engine, k.car, &p, &Paging::first(10)).unwrap().body.share_pct.parked
    };
    assert_eq!((parked(D), parked(D + 24 * H)), (Some(95.8), Some(91.7)));
}

// ---------------------------------------------------------------------------------------------------------------
// Wh/km in Trip, Statistics and Compare counts only the km of drives with energy, as the Drives list does.

/// Two drives of 100 km on one day: 20 kWh and no energy.
fn two_drives_one_without_energy(k: &Kit) {
    put_drives(k, &[live_drive(k, D + 8 * H, 60, 100.0, Some(20.0)), live_drive(k, D + 14 * H, 60, 100.0, None)]);
}

/// Under 0.5 km a drive's own consumption is noise: its row has none, its energy stays and still counts in the totals.
#[test]
fn a_very_short_drive_has_no_consumption_of_its_own() {
    let k = kit();
    let long = live_drive(&k, D + 8 * H, 60, 100.0, Some(20.0));
    let short = live_drive(&k, D + 14 * H, 2, 0.3, Some(0.3));
    let just = live_drive(&k, D + 16 * H, 2, 0.5, Some(0.1));
    put_drives(&k, &[long, short.clone(), just]);
    let list = query::drives::drives(&k.engine, k.car, &Default::default(), &Paging::default()).unwrap().body;
    let figures: Vec<_> = list.items.iter().map(|d| (d.distance_km, d.energy_kwh, d.wh_per_km)).collect();
    let expected = [(0.5, 0.1, Some(200.0)), (0.3, 0.3, None), (100.0, 20.0, Some(200.0))];
    assert_eq!(figures, expected.map(|(km, kwh, wh)| (Some(km), Some(kwh), wh)));
    let average = list.summary.wh_per_km.unwrap();
    assert!((average - 20.4 * 1000.0 / 100.8).abs() < 0.11, "the short drive counts in the total: {average}");
    // the list told by a filter that keeps every drive (its rows made one by one) sums the same
    let q = query::drives::DrivesQuery { min_distance_km: Some(0.01), ..Default::default() };
    let same = query::drives::drives(&k.engine, k.car, &q, &Paging::default()).unwrap().body;
    assert_eq!(same.summary.wh_per_km, list.summary.wh_per_km);
    // and its own page says the same
    let page = query::drives::drive(&k.engine, k.car, short.id, None).unwrap();
    assert_eq!((page.drive.wh_per_km, page.drive.efficiency_pct, page.drive.energy_kwh), (None, None, Some(0.3)));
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
    // and the km it is over, for a total of several rows
    assert_eq!((row.distance_with_energy_km, row.distance_logged_km), (100.0, 200.0));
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
    // (deleting the place says first that a rule names it)
    let gone = query::places::PreviewOf::Delete(home.trim_start_matches('p').parse().unwrap());
    let told = query::places::preview(&k.engine, &query::places::Asker::admin(vec![k.car]), gone).unwrap();
    assert_eq!((told.delete, told.purpose_rules), (true, 1));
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
    assert_eq!(p.summary.hours, None, "no time it was measured over");
    let t = query::trips::trip(&k.engine, k.car, &day(), now_after_day()).unwrap().body;
    assert_eq!(t.wh_per_km.gross, None, "gross {:?} equals net {:?}", t.wh_per_km.gross, t.wh_per_km.net);
}

// ---------------------------------------------------------------------------------------------------------------
// Trip does not count a charge of unknown kind as AC.

/// Half an hour's live charge of 11 kWh and no known kind (22 kW: none can be told from it, AC or DC).
fn charge(k: &Kit, start: u64, grid: Option<f64>) -> Charge {
    Charge {
        id: timeline::charge_id(k.car, start),
        car: k.car,
        start_ms: start,
        end_ms: start + 30 * MIN,
        position: Some(Position { t_ms: start, lat: HOME.0, lon: HOME.1, ..Position::default() }),
        place: None,
        address: None,
        kind: None,
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(11.0),
        energy_used_kwh: grid,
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
    }
}

#[test]
fn trip_does_not_count_a_charge_of_unknown_kind_as_ac() {
    let k = kit();
    let ch = charge(&k, D + 2 * H, None);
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

// ---------------------------------------------------------------------------------------------------------------
// The drives list and a drive's page weigh a drive against the rated consumption Statistics uses.

#[test]
fn the_drives_list_and_page_weigh_a_drive_against_the_rated_figure_statistics_uses() {
    let k = kit();
    put_drives(&k, &[live_drive(&k, D + 8 * H, 60, 100.0, Some(20.0))]);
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
    let list = query::drives::drives(&k.engine, k.car, &Default::default(), &Paging::default()).unwrap().body.items;
    assert_eq!(list[0].efficiency_pct, Some(80.0));
    let page = query::drives::drive(&k.engine, k.car, list[0].id.parse().unwrap(), None).unwrap();
    assert_eq!((page.drive.efficiency_pct, page.rated_wh_per_km), (Some(80.0), Some(160.0)));
}

// A finished drive with no position at its end is neither an open one nor one whose data stopped.

#[test]
fn a_finished_drive_with_no_position_is_not_an_open_one() {
    let k = kit();
    let mut d = live_drive(&k, D + 8 * H, 60, 100.0, Some(20.0));
    assert!(d.end.is_none(), "no fix in the whole drive");
    // (the address its import kept)
    d.end_address = Some("1 Example Street, Sampleton".into());
    put_drives(&k, &[d]);
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
    let r = s.items.into_iter().find(|r| r.drives == 1).unwrap();
    assert!(!r.completeness.open_drive);
    let list = query::drives::drives(&k.engine, k.car, &Default::default(), &Paging::default()).unwrap().body.items;
    assert_eq!(list[0].end.label.as_deref(), Some("1 Example Street, Sampleton"));
    let stats = query::drives::drive_stats(&k.engine, k.car, &day(), None, now_after_day()).unwrap().body;
    assert_eq!(stats.top_destinations.len(), 1, "its address is a destination: {:?}", stats.top_destinations);
}

// ---------------------------------------------------------------------------------------------------------------
// Driving energy nobody knows is null, never 0 kWh; an imported drive with both ranges gets an estimate, the same on
// every page.

/// An imported drive of 80 km without energy, with its rated range at both ends.
fn imported_drive(k: &Kit, n: i64, start: u64, ranges: Option<(f64, f64)>) -> Drive {
    let mut d = live_drive(k, start, 60, 80.0, None);
    d.id = engine::importer::imported_id_of(Source::Teslamate, k.car, n);
    d.source = Source::Teslamate;
    d.inputs = model::Inputs::NONE;
    (d.start_range_km, d.end_range_km) = (ranges.map(|r| r.0), ranges.map(|r| r.1));
    d
}

// The states of every source count each moment once: Battery's parked time, the Timeline, its strip and Trip.

/// An imported drive.
fn imported_trip(k: &Kit, n: i64, start: u64, minutes: u64) -> Drive {
    let mut d = live_drive(k, start, minutes, 10.0, Some(2.0));
    d.id = engine::importer::imported_id_of(Source::Teslamate, k.car, n);
    d.source = Source::Teslamate;
    d.inputs = model::Inputs::NONE;
    d
}

fn factor(k: &Kit, wh_km: f64) {
    let mut c = k.db.car(k.car).unwrap().unwrap();
    c.efficiency_wh_km = Some(wh_km);
    k.db.update_car(c).unwrap();
}

#[test]
fn an_imports_factor_stands_behind_the_owners_own_and_comes_back_when_that_is_taken_away() {
    let k = kit();
    let set = |v: Option<f64>| {
        let version = query::fleet::car_settings(&k.engine, k.car).unwrap().body.version;
        let body = serde_json::json!({ "version": version, "efficiency_wh_per_km_override": v });
        query::fleet::patch_settings(&k.engine, k.car, body.as_object().unwrap()).unwrap();
        k.db.car(k.car).unwrap().unwrap().efficiency_wh_km
    };
    let import = |v: f64| engine::importer::fill_factor(&k.engine, k.car, Some(v)).unwrap();
    // the owner's figure is there before the import: it stays, and the import's is not lost behind it
    assert_eq!(set(Some(170.0)), Some(170.0));
    assert!(!import(150.0));
    assert!(!import(140.0), "the first one is kept");
    assert_eq!(k.db.car(k.car).unwrap().unwrap().efficiency_wh_km, Some(170.0));
    assert_eq!(set(None), Some(150.0));
}

#[test]
fn driving_energy_no_drive_knows_is_not_zero() {
    let k = kit();
    put_drives(&k, &[imported_drive(&k, 1, D + 8 * H, None), imported_drive(&k, 2, D + 12 * H, None)]);
    // (a range that did not fall says nothing either)
    put_drives(&k, &[imported_drive(&k, 3, D + 16 * H, Some((200.0, 200.0)))]);
    factor(&k, 150.0);
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
    let r = s.items.iter().find(|r| r.drives == 3).unwrap();
    assert_eq!((r.energy_used_kwh, r.drives_with_energy, r.net_wh_per_km), (None, 0, None), "{r:?}");
    let t = query::trips::trip(&k.engine, k.car, &day(), now_after_day()).unwrap().body;
    assert_eq!((t.energy_kwh.drive_net, t.energy_kwh.gross), (None, None), "{:?}", t.energy_kwh);
    let p = query::drives::drive_stats(&k.engine, k.car, &day(), None, now_after_day()).unwrap().body;
    assert_eq!((p.count, p.without_energy), (3, 3), "the patterns say that none has any");
    // a day without drives used nothing driving
    let next = Period::new(Some(D + 24 * H), Some(D + 48 * H));
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &next, &Paging::first(10)).unwrap();
    assert_eq!((s.items[0].drives, s.items[0].energy_used_kwh), (0, Some(0.0)));
}

#[test]
fn grid_energy_no_charge_knows_is_not_zero_in_the_totals() {
    let k = kit();
    let grid = || query::reports::totals(&k.engine, k.car, None).unwrap().body.energy_grid_kwh;
    assert_eq!(grid(), Some(0.0), "no charge took anything");
    k.db.upsert(k.car, &[charge(&k, D + 8 * H, None)]).unwrap();
    assert_eq!(grid(), None);
    k.db.upsert(k.car, &[charge(&k, D + 12 * H, Some(12.0))]).unwrap();
    assert_eq!(grid(), Some(12.0));
}

#[test]
fn an_imported_drive_without_energy_is_estimated_from_its_range_on_every_page() {
    let k = kit();
    factor(&k, 150.0);
    // 100 km of rated range at 150 Wh/km
    put_drives(&k, &[imported_drive(&k, 1, D + 8 * H, Some((300.0, 200.0)))]);
    let list = query::drives::drives(&k.engine, k.car, &Default::default(), &Paging::default()).unwrap().body;
    let v = &list.items[0];
    assert_eq!((v.energy_kwh, v.energy_basis, v.wh_per_km), (Some(15.0), "estimated", Some(187.5)));
    assert_eq!((list.summary.energy_estimated_kwh, list.summary.without_energy), (15.0, 0));
    let page = query::drives::drive(&k.engine, k.car, v.id.parse().unwrap(), None).unwrap().drive;
    assert_eq!((page.energy_kwh, page.energy_basis), (Some(15.0), "estimated"));
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
    let r = s.items.iter().find(|r| r.drives == 1).unwrap();
    assert_eq!((r.energy_used_kwh, r.drives_with_energy, r.net_wh_per_km), (Some(15.0), 1, Some(187.5)), "{r:?}");
    let t = query::trips::trip(&k.engine, k.car, &day(), now_after_day()).unwrap().body;
    assert_eq!((t.energy_kwh.drive_net, t.wh_per_km.net), (Some(15.0), Some(187.5)));
    let c = query::reports::compare(&k.engine, &[k.car], Some("wh_per_km"), &day(), None).unwrap();
    assert_eq!(c.series[0].values, vec![187.5]);
    let x = query::battery::efficiency(&k.engine, k.car, &day(), None, None, now_after_day()).unwrap().body;
    assert_eq!((x.energy_kwh, x.without_energy, x.estimated_drives), (15.0, 0, 1));
}

/// A TeslaFi drive of 50 km in an hour that used 60 km of rated range and 12 % of the battery.
fn teslafi_drive(k: &Kit, n: i64, start: u64, kwh: f64) -> Drive {
    let mut d = live_drive(k, start, 60, 50.0, Some(kwh));
    d.id = engine::importer::imported_id_of(Source::Teslafi, k.car, n);
    d.source = Source::Teslafi;
    d.inputs = model::Inputs::NONE;
    (d.start_range_km, d.end_range_km) = (Some(300.0), Some(240.0));
    (d.start_soc, d.end_soc) = (Some(60.0), Some(48.0));
    d
}

#[test]
fn a_teslafi_drives_energy_is_judged_by_the_cars_factor_and_not_a_typed_one_on_every_page() {
    let k = kit();
    factor(&k, 150.0);
    let version = query::fleet::car_settings(&k.engine, k.car).unwrap().body.version;
    let body = serde_json::json!({ "version": version, "efficiency_wh_per_km_override": 100.0 });
    query::fleet::patch_settings(&k.engine, k.car, body.as_object().unwrap()).unwrap();
    // one whose own energy is right by the car's factor (by the typed one it would not be), and one whose is not
    put_drives(&k, &[teslafi_drive(&k, 1, D + 4 * H, 9.0), teslafi_drive(&k, 2, D + 8 * H, 30.0)]);
    let list = query::drives::drives(&k.engine, k.car, &Default::default(), &Paging::default()).unwrap().body;
    assert_eq!(list.items.iter().map(|v| v.energy_kwh).collect::<Vec<_>>(), [Some(9.0), Some(9.0)]);
    assert_eq!(list.summary.energy_kwh, 18.0);
    let stats = query::drives::drive_stats(&k.engine, k.car, &day(), None, now_after_day()).unwrap().body;
    assert_eq!(stats.energy_kwh, 18.0);
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
    let r = s.items.iter().find(|r| r.drives == 2).unwrap();
    assert_eq!((r.energy_used_kwh, r.driving_efficiency_rated_wh_per_km), (Some(18.0), Some(100.0)), "{r:?}");
    let x = query::battery::efficiency(&k.engine, k.car, &day(), None, None, now_after_day()).unwrap().body;
    assert_eq!(x.energy_kwh, 18.0);
    let c = query::reports::compare(&k.engine, &[k.car], Some("wh_per_km"), &day(), None).unwrap();
    assert_eq!(c.series[0].values, vec![180.0]);
    let (page, settings) = (Paging::first(10), mqtt::Settings::default());
    let events = query::software::events(&k.engine, k.car, &["drive_ended"], &day(), &page, &settings).unwrap().body;
    let kwh: Vec<_> = events.items.iter().map(|x| x.payload["energy_used_kwh"].as_f64()).collect();
    assert_eq!(kwh, [Some(9.0), Some(9.0)]);
}

#[test]
fn a_top_speed_the_drives_page_hides_is_in_no_statistic_and_no_event() {
    let k = kit();
    // 50 km in an hour: a top speed of 20 is none
    let slow = Drive { speed_max_kmh: Some(20.0), ..teslafi_drive(&k, 1, D + 4 * H, 9.0) };
    put_drives(&k, std::slice::from_ref(&slow));
    k.db.set_now(Now { car: k.car, at_ms: D + 24 * H, state: Some(State::Online), ..Now::default() }).unwrap();
    let speeds = || {
        let list = query::drives::drives(&k.engine, k.car, &Default::default(), &Paging::default()).unwrap().body;
        let stats = query::drives::drive_stats(&k.engine, k.car, &day(), None, now_after_day()).unwrap().body;
        let most = [stats.max_speed.period, stats.max_speed.last_30d, stats.max_speed.last_7d];
        let events = query::published::drive_charge_events(&k.engine, k.car, D, D + 24 * H, 100).unwrap();
        let ended = events.into_iter().find_map(|p| match p.event {
            mqtt::Event::DriveEnded { drive, .. } => Some(drive.speed_max_kmh),
            _ => None,
        });
        (list.items[0].speed_max_kph, most.map(|m| m.map(|m| m.kph)), ended)
    };
    assert_eq!(speeds(), (None, [None; 3], Some(None)));
    put_drives(&k, &[Drive { speed_max_kmh: Some(90.0), ..slow }]);
    assert_eq!(speeds(), (Some(90.0), [Some(90.0); 3], Some(Some(90.0))));
}

#[test]
fn many_drives_add_up_to_the_same_energy_and_distance_on_every_page() {
    let k = kit();
    // 40 short drives, each a little under half a Wh and half a metre past its row's figure
    let drives: Vec<Drive> =
        (0..40).map(|i| live_drive(&k, D + 2 * H + i * 20 * MIN, 5, 2.0004, Some(0.3004))).collect();
    put_drives(&k, &drives);
    let list = query::drives::drives(&k.engine, k.car, &Default::default(), &Paging::default()).unwrap().body.summary;
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
    let row = s.items.iter().find(|r| r.drives == 40).unwrap();
    let x = query::battery::efficiency(&k.engine, k.car, &day(), None, None, now_after_day()).unwrap().body;
    assert_eq!((list.energy_kwh, list.distance_km), (12.0, 80.0));
    assert_eq!((row.energy_used_kwh, row.distance_logged_km), (Some(12.0), 80.0));
    assert_eq!((x.energy_kwh, x.distance_km), (12.0, 80.0));
    let m = query::reports::mileage(&k.engine, k.car, &day(), Some("day"), &Paging::first(10)).unwrap().body;
    let t = query::reports::totals(&k.engine, k.car, None).unwrap().body;
    assert_eq!((m.items[0].logged_km, t.distance_km), (80.0, 80.0));
}

// ---------------------------------------------------------------------------------------------------------------
// What the odometer moved with no log of it is one figure: Statistics, Mileage, the totals and the logbook.

#[test]
fn the_distance_not_logged_is_the_same_on_every_page() {
    let k = kit();
    let feb = D + 40 * 24 * H;
    // January logs 2 km more than its odometer moved; the car moved 10 km unlogged before February's drive
    put_drives(
        &k,
        &[
            with_odo(live_drive(&k, D + 8 * H, 60, 100.0, None), Some(1000.0), Some(1098.0)),
            with_odo(live_drive(&k, feb, 60, 50.0, None), Some(1108.0), Some(1158.0)),
        ],
    );
    let span = Period::new(Some(D), Some(D + 50 * 24 * H));
    let stats = |kind: &str| {
        let s = query::reports::statistics(&k.engine, &[k.car], kind, &span, &Paging::first(10)).unwrap();
        s.items.iter().map(|r| (r.label.clone(), r.distance_not_logged_km)).collect::<Vec<_>>()
    };
    assert_eq!(stats("month"), vec![("2026-02".to_string(), Some(10.0)), ("2026-01".to_string(), Some(0.0))]);
    assert_eq!(stats("all"), vec![("All".to_string(), Some(10.0))]);
    let m = query::reports::mileage(&k.engine, k.car, &span, None, &Paging::first(10)).unwrap().body;
    assert_eq!(m.items.iter().map(|r| r.not_logged_km).collect::<Vec<_>>(), vec![Some(0.0), Some(10.0)]);
    let t = query::reports::totals(&k.engine, k.car, None).unwrap().body;
    assert_eq!(t.not_logged_km, Some(10.0));
    let book = |a: u64| {
        let q = query::logbook::LogQuery { limit: 10, ..Default::default() };
        let p = Period::new(Some(a), Some(D + 50 * 24 * H));
        query::logbook::logbook_page(&k.engine, k.car, &p, &q).unwrap().body
    };
    assert_eq!((book(D).continuity.missing_km, book(D).continuity.gaps), (10.0, 1));
    assert_eq!(book(D).items[0].continuity_gap_km, None, "the car's first drive follows none");
    // a logbook that starts with February's drive counts the gap before it, as Statistics does for February
    let one = book(feb - H);
    assert_eq!((one.items.len(), one.continuity.missing_km), (1, 10.0), "{one:?}");
    assert_eq!((one.items[0].continuity_gap_km, one.items[0].prev_end_ms), (Some(10.0), Some(D + 9 * H)));
}

// Turning the import's gap filling off takes the odometers it gave out of the logbook and of every figure worked out
// from the odometer at once.

#[test]
fn the_logbook_and_the_odometer_follow_the_gap_filling_switch() {
    let k = kit();
    let start = D + 8 * H;
    put_drives(
        &k,
        &[
            live_drive(&k, start, 20, 10.0, Some(1.6)),
            with_odo(live_drive(&k, D + 12 * H, 60, 30.0, None), Some(1015.0), Some(1045.0)),
        ],
    );
    let import: Vec<Sample> = (0..22 * 6u64)
        .map(|i| Sample {
            t_ms: start - MIN + i * 10_000,
            odometer_km: Some(1000.0 + (i as f64 * 0.1).min(10.0)),
            ..Sample::default()
        })
        .collect();
    k.db.write_points(k.car, Source::Teslamate, start - MIN, start + 21 * MIN + 1, &import).unwrap();
    let seen = || {
        let book = query::logbook::logbook(&k.engine, k.car, &day()).unwrap().body;
        let first = query::reports::totals(&k.engine, k.car, None).unwrap().body.odometer_first_km;
        (book.rows[0].end_odometer_km, book.rows[1].continuity_gap_km, first.map(|x| x < 1010.0))
    };
    assert_eq!(seen(), (Some(1010.0), Some(5.0), Some(true)), "filled");
    let version = query::fleet::car_settings(&k.engine, k.car).unwrap().body.version;
    let body = serde_json::json!({ "version": version, "import_gap_fill": false });
    query::fleet::patch_settings(&k.engine, k.car, body.as_object().unwrap()).unwrap();
    assert_eq!(seen(), (None, None, Some(false)), "off");
}

// ---------------------------------------------------------------------------------------------------------------
// An import that goes on after the car's own logs stopped keeps its odometer distance.

#[test]
fn an_import_after_the_cars_own_data_stopped_has_its_odometer_distance() {
    let k = kit();
    let asleep = state(&k, Source::Live, State::Asleep, D, D + 6 * H);
    let unknown = state(&k, Source::Live, State::Unknown, D + 6 * H, D + 7 * H);
    let rows = [asleep, unknown];
    k.db.upsert(k.car, &rows).unwrap();
    let later = D + 24 * H;
    put_drives(
        &k,
        &[
            with_odo(imported_drive(&k, 1, later + 8 * H, None), Some(1000.0), Some(1080.0)),
            with_odo(imported_drive(&k, 2, later + 32 * H, None), Some(1090.0), Some(1170.0)),
        ],
    );
    let span = Period::new(Some(D), Some(D + 5 * 24 * H));
    let m = query::reports::mileage(&k.engine, k.car, &span, Some("day"), &Paging::first(10)).unwrap().body;
    let km = |t: u64| m.items.iter().find(|r| r.period_start_ms == t).unwrap().distance_km;
    assert_eq!((km(later), km(later + 24 * H)), (Some(80.0), Some(90.0)), "{:?}", m.items);
    assert_eq!(km(later + 48 * H), None, "after the import's last reading nothing is known");
    let s = query::reports::statistics(&k.engine, &[k.car], "all", &span, &Paging::first(1)).unwrap();
    assert_eq!((s.items[0].distance_odometer_km, s.items[0].distance_not_logged_km), (Some(170.0), Some(10.0)));
}

// ---------------------------------------------------------------------------------------------------------------
// A trip's own distance by odometer leaves out the readings the car's odometer series leaves out.

#[test]
fn a_trip_starting_on_a_wrong_odometer_reading_is_measured_from_the_next() {
    let k = kit();
    let mut drives: Vec<Drive> = (0..5u64)
        .map(|i| {
            let o = 10_000.0 + 30.0 * i as f64;
            with_odo(live_drive(&k, D - (5 - i) * 24 * H + 8 * H, 60, 30.0, None), Some(o), Some(o + 30.0))
        })
        .collect();
    // the day's first drive starts on a value that is no odometer of this car
    drives.push(with_odo(live_drive(&k, D + 8 * H, 60, 30.0, None), Some(1.0), Some(10_180.0)));
    drives.push(with_odo(live_drive(&k, D + 12 * H, 60, 30.0, None), Some(10_180.0), Some(10_210.0)));
    put_drives(&k, &drives);
    let t = query::trips::trip(&k.engine, k.car, &day(), now_after_day()).unwrap().body;
    assert_eq!(t.distance.odometer_km, Some(30.0), "{:?}", t.distance);
}

#[test]
fn the_logbook_shows_no_odometer_reading_the_cars_series_leaves_out() {
    let k = kit();
    let mut drives: Vec<Drive> = (0..5u64)
        .map(|i| {
            let o = 10_000.0 + 30.0 * i as f64;
            with_odo(live_drive(&k, D - (5 - i) * 24 * H + 8 * H, 60, 30.0, None), Some(o), Some(o + 30.0))
        })
        .collect();
    drives.push(with_odo(live_drive(&k, D + 8 * H, 60, 30.0, None), Some(1.0), Some(10_180.0)));
    drives.push(with_odo(live_drive(&k, D + 12 * H, 60, 30.0, None), Some(10_180.0), Some(10_210.0)));
    put_drives(&k, &drives);
    let rows = query::logbook::logbook(&k.engine, k.car, &day()).unwrap().body.rows;
    let read: Vec<_> = rows.iter().map(|x| (x.start_odometer_km, x.end_odometer_km, x.distance_km)).collect();
    assert_eq!(read, [(None, Some(10_180.0), Some(30.0)), (Some(10_180.0), Some(10_210.0), Some(30.0))]);
    let c = continuity(&k);
    assert_eq!((c.first_start_odometer_km, c.last_end_odometer_km), (Some(10_180.0), Some(10_210.0)), "{c:?}");
    assert_eq!((c.first_seq, c.last_seq), (Some(1), Some(2)));
}

// ---------------------------------------------------------------------------------------------------------------
// The energy a page works out for an imported drive is in its event and in the estimated range too.

#[test]
fn a_drives_end_event_has_the_energy_its_page_works_out() {
    let k = kit();
    factor(&k, 150.0);
    let worked = imported_drive(&k, 1, D + 4 * H, Some((300.0, 200.0)));
    // nothing to work it out from: a range that did not fall, or a drive of the car's own logs
    let flat = imported_drive(&k, 2, D + 8 * H, Some((200.0, 200.0)));
    let mut own = live_drive(&k, D + 12 * H, 60, 80.0, None);
    (own.start_range_km, own.end_range_km) = (Some(300.0), Some(200.0));
    let had = live_drive(&k, D + 16 * H, 60, 80.0, Some(12.0));
    put_drives(&k, &[worked.clone(), flat.clone(), own.clone(), had.clone()]);
    k.db.set_now(Now { car: k.car, at_ms: D + 24 * H, state: Some(State::Online), ..Now::default() }).unwrap();
    let (mut started, mut ended) = (Vec::new(), Vec::new());
    for p in query::published::drive_charge_events(&k.engine, k.car, D, D + 24 * H, 100).unwrap() {
        match p.event {
            mqtt::Event::DriveStarted { drive, .. } => started.push((drive.id, drive.energy_used_kwh)),
            mqtt::Event::DriveEnded { drive, .. } => ended.push((drive.id, drive.energy_used_kwh)),
            _ => {}
        }
    }
    assert_eq!(started, [(worked.id, None), (flat.id, None), (own.id, None), (had.id, Some(12.0))]);
    assert_eq!(ended, [(worked.id, Some(15.0)), (flat.id, None), (own.id, None), (had.id, Some(12.0))]);
    // the events list tells the same
    let (page, settings) = (Paging::first(10), mqtt::Settings::default());
    let listed = query::software::events(&k.engine, k.car, &["drive_ended"], &day(), &page, &settings).unwrap().body;
    let kwh: Vec<_> = listed.items.iter().map(|x| x.payload["energy_used_kwh"].as_f64()).collect();
    assert_eq!(kwh, [Some(12.0), None, None, Some(15.0)], "newest first");
}

#[test]
fn the_estimated_range_counts_the_energy_worked_out_for_imported_drives() {
    let k = kit();
    let left = Sample { energy_remaining_kwh: Some(37.5), ..Sample::default() };
    let range = || query::now::estimated_range_km(&k.engine, k.car, &left, D + 24 * H).unwrap();
    // 80 km each: one whose range says nothing, one that used 100 km of it
    put_drives(&k, &[imported_drive(&k, 1, D + 4 * H, None)]);
    assert_eq!(range(), None);
    put_drives(&k, &[imported_drive(&k, 2, D + 8 * H, Some((300.0, 200.0)))]);
    assert_eq!(range(), None, "no rated consumption known yet");
    factor(&k, 150.0);
    assert_eq!(range(), Some(200.0), "15 kWh over 80 km: 187.5 Wh/km");
    // beside a drive with an energy of its own, both count
    put_drives(&k, &[live_drive(&k, D + 12 * H, 60, 80.0, Some(5.0))]);
    assert_eq!(range(), Some(300.0), "20 kWh over 160 km: 125 Wh/km");
}

// ---------------------------------------------------------------------------------------------------------------
// A position an import fills is at its place for the place's counts and the drive statistics, as in the lists.

#[test]
fn a_position_an_import_fills_counts_for_its_place() {
    let k = kit();
    let who = query::places::Asker::admin(vec![k.car]);
    let draft = query::places::Draft {
        name: "Made-up home".into(),
        kind: "home".into(),
        lat: HOME.0,
        lon: HOME.1,
        radius_m: 100.0,
        time_zone: Some("UTC".into()),
        prices: Vec::new(),
        price_at: None,
    };
    let home = query::places::create(&k.engine, &who, draft).unwrap().place.id;
    let (drove, charged) = (D + 8 * H, D + 12 * H);
    // one drive and one charge whose position nobody logged, and a drive that starts elsewhere
    let mut away = live_drive(&k, D + 16 * H, 20, 10.0, Some(1.6));
    away.start = Some(Position { t_ms: away.start_ms, lat: HOME.0 - 1.0, lon: HOME.1, ..Position::default() });
    put_drives(&k, &[live_drive(&k, drove, 20, 10.0, Some(1.6)), away]);
    k.db.upsert(k.car, &[Charge { position: None, ..charge(&k, charged, None) }]).unwrap();
    let seen = || {
        let id = home.trim_start_matches('p').parse().unwrap();
        let n = query::places::place(&k.engine, &who, id).unwrap().counts;
        let left = query::drives::drive_stats(&k.engine, k.car, &day(), Some(&home), now_after_day()).unwrap().body;
        let all = query::drives::drive_stats(&k.engine, k.car, &day(), None, now_after_day()).unwrap().body;
        ((n.drives, n.charges, n.visits), left.count, (all.count, all.distance_km))
    };
    assert_eq!(seen(), ((0, 0, 0), 2, (2, 20.0)), "nothing says where they were");
    for (from, minutes) in [(drove, 20), (charged, 30)] {
        let import: Vec<Sample> = (0..(minutes + 2) * 6u64)
            .map(|i| Sample {
                t_ms: from - MIN + i * 10_000,
                lat: Some(HOME.0),
                lon: Some(HOME.1),
                ..Sample::default()
            })
            .collect();
        let to = from + (minutes + 1) * MIN + 1;
        k.db.write_points(k.car, Source::Teslamate, from - MIN, to, &import).unwrap();
    }
    assert_eq!(seen(), ((1, 1, 0), 1, (2, 20.0)), "filled: at home, the figures as they were");
    // the import's own data changed: the drive started elsewhere by it, not where it was found before
    let left =
        || query::drives::drive_stats(&k.engine, k.car, &day(), Some(&home), now_after_day()).unwrap().body.count;
    let import_at = |lat: f64| {
        let pts: Vec<Sample> = (0..132u64)
            .map(|i| Sample { t_ms: drove - MIN + i * 10_000, lat: Some(lat), lon: Some(HOME.1), ..Sample::default() })
            .collect();
        k.db.write_points(k.car, Source::Teslamate, drove - MIN, drove + 21 * MIN + 1, &pts).unwrap();
    };
    import_at(HOME.0 - 2.0);
    assert_eq!(left(), 2);
    import_at(HOME.0);
    assert_eq!(left(), 1);
    let version = query::fleet::car_settings(&k.engine, k.car).unwrap().body.version;
    let body = serde_json::json!({ "version": version, "import_gap_fill": false });
    query::fleet::patch_settings(&k.engine, k.car, body.as_object().unwrap()).unwrap();
    assert_eq!(seen(), ((0, 0, 0), 2, (2, 20.0)), "off");
}

/// Two drives at 01:00 and 20:00 of the day, the rated range 8 km lower at the second one's start.
fn a_stay_that_lost_range(k: &Kit) -> [Drive; 2] {
    factor(k, 150.0);
    let mut before = ending_at_home(live_drive(k, D, 60, 10.0, Some(2.0)));
    (before.start_range_km, before.end_range_km) = (Some(330.0), Some(320.0));
    let mut after = ending_at_home(live_drive(k, D + 20 * H, 60, 10.0, Some(2.0)));
    (after.start_range_km, after.end_range_km) = (Some(312.0), Some(300.0));
    [before, after]
}

fn parked_in(k: &Kit, from: u64, to: u64) -> query::parked::Parked {
    let p = Period::new(Some(from), Some(to));
    query::parked::parked(&k.engine, k.car, &p, None, &Paging::first(10)).unwrap().body
}

#[test]
fn parked_time_an_import_knows_is_not_unknown_and_counts_in_the_hours() {
    let k = kit();
    put_drives(&k, &a_stay_that_lost_range(&k));
    put_drives(&k, &[imported_trip(&k, 1, D - 10 * H, 60)]);
    k.db.upsert(
        k.car,
        &[
            state(&k, Source::Live, State::Online, D, D + 2 * H),
            state(&k, Source::Live, State::Unknown, D + 2 * H, D + 12 * H),
            state(&k, Source::Teslamate, State::Asleep, D + 2 * H, D + 10 * H),
            state(&k, Source::Live, State::Asleep, D + 12 * H, D + 21 * H),
        ],
    )
    .unwrap();
    let p = parked_in(&k, D + H, D + 20 * H);
    let s = &p.items[0];
    assert_eq!((s.asleep_ms, s.awake_ms, s.unknown_ms), (16 * H, H, 2 * H), "{s:?}");
    // 1.2 kWh over the 19 hours from the one drive to the next, the two unknown ones too
    assert_eq!((p.summary.energy_kwh, p.summary.hours), (Some(1.2), Some(19.0)));
    assert_eq!(p.summary.kwh_per_day, Some(1.516));
    // awake with no buses named is awake, not awake on the vehicle bus alone
    assert_eq!(s.awake_vehicle_bus_only_ms, 0);
}

#[test]
fn a_stay_still_going_says_how_long_its_figures_were_measured_over() {
    let k = kit();
    put_drives(&k, &a_stay_that_lost_range(&k));
    let last = D + 21 * H;
    // the car sent data for 11 minutes after its last drive, then nothing
    k.db.upsert(k.car, &[state(&k, Source::Live, State::Online, last, last + 11 * MIN)]).unwrap();
    let p = parked_in(&k, D, u64::MAX);
    let (going, before) = (&p.items[0], &p.items[1]);
    assert_eq!((going.start_ms, going.end_ms), (last, None), "{going:?}");
    assert_eq!(going.measured_ms, Some(11 * MIN), "{going:?}");
    assert!(going.duration_ms > 11 * MIN);
    // one that ended was measured over its whole length, and says nothing of it
    assert_eq!((before.duration_ms, before.measured_ms), (19 * H, None), "{before:?}");
    assert!(serde_json::to_value(before).unwrap().get("measured_ms").is_none());
}

#[test]
fn what_parked_drain_costs_is_the_home_price_or_says_why_there_is_none() {
    let k = kit();
    let mut drives = a_stay_that_lost_range(&k);
    put_drives(&k, &drives);
    let cost = || {
        let s = parked_in(&k, D + H, D + 20 * H).summary;
        (s.cost.map(|c| (c.amount, c.currency)), s.cost_missing)
    };
    assert_eq!(cost(), (None, Some("no_home_place")));
    let add = |name: &str, kind: &str, (lat, lon): (f64, f64), per_kwh: Option<f64>| {
        let home = query::places::Draft {
            name: name.into(),
            kind: kind.into(),
            lat,
            lon,
            radius_m: 100.0,
            time_zone: Some("UTC".into()),
            prices: Vec::new(),
            price_at: None,
        }
        .with_price(Some(query::places::Price {
            currency: "EUR".into(),
            per_kwh,
            per_minute: None,
            rates: Vec::new(),
            session_fee: Some(1.0),
            tiers: None,
        }));
        query::places::create(&k.engine, &query::places::Asker::admin(vec![k.car]), home).unwrap();
    };
    // no place is of the kind home: a priced place of another name is none, the one place named so is
    add("Office", "other", (HOME.0 + 8.0, HOME.1), Some(3.0));
    assert_eq!(cost(), (None, Some("no_home_place")));
    add(" HOME ", "other", (HOME.0 + 6.0, HOME.1), Some(1.0));
    assert_eq!(cost(), (Some((1.2, "EUR".to_string())), None));
    // two of that name: which is meant is not known
    add("home", "other", (HOME.0 + 7.0, HOME.1), Some(4.0));
    assert_eq!(cost(), (None, Some("no_home_place")));
    // a home without a price per kWh; and once one is marked, the names say nothing
    add("Cabin", "home", (HOME.0 + 9.0, HOME.1), None);
    assert_eq!(cost(), (None, Some("no_home_price")));
    let add_home = |name: &str, at: (f64, f64), per_kwh: f64| add(name, "home", at, Some(per_kwh));
    // (another household's home, saved first: this car was never there)
    add_home("Other home", (HOME.0 + 5.0, HOME.1), 2.0);
    add_home("Home", HOME, 0.5);
    assert_eq!(cost(), (Some((0.6, "EUR".to_string())), None));
    // parked away from home after the second drive, 1.2 kWh more: at the price of the home this car goes to
    drives[1].end = None;
    let mut third = live_drive(&k, D + 40 * H, 60, 10.0, Some(2.0));
    (third.start_range_km, third.end_range_km) = (Some(292.0), Some(280.0));
    put_drives(&k, &drives);
    put_drives(&k, &[third]);
    let both = parked_in(&k, D + H, D + 40 * H).summary;
    assert_eq!((both.energy_kwh, both.cost.map(|c| c.amount)), (Some(2.4), Some(1.2)));
    // energy that is not known costs nothing known
    drives[1].start_range_km = None;
    put_drives(&k, &drives);
    assert_eq!(cost(), (None, Some("energy_unknown")));
}

#[test]
fn a_car_an_import_alone_knows_is_parked_until_its_history_ends() {
    let k = kit();
    put_drives(&k, &[imported_trip(&k, 1, D, 60), imported_trip(&k, 2, D + 10 * H, 60)]);
    let last = state(&k, Source::Teslamate, State::Asleep, D + 11 * H, D + 15 * H);
    k.db.upsert(k.car, &[last]).unwrap();
    let end = k.db.entry(k.car).unwrap().unwrap().summary.last_activity_ms.unwrap();
    assert!(end < D + 24 * H, "{end}");
    // nothing goes on to this day
    let all = parked_in(&k, D, u64::MAX);
    assert!(all.items.iter().all(|s| s.end_ms.is_some_and(|t| t <= end)), "{:?}", all.items);
    let q = query::timeline::TimelineQuery { period: Period::new(Some(D), None), ..Default::default() };
    let rows = query::timeline::timeline(&k.engine, k.car, &q, &Paging::first(20)).unwrap().body.items;
    let open: Vec<&str> = rows.iter().filter(|r| r.end_ms.is_none()).map(|r| r.kind).collect();
    assert!(open.iter().all(|kind| *kind == "gap"), "{open:?}");
    // the parked rows are the import's, with what it knows of them
    for r in rows.iter().filter(|r| r.kind == "parked") {
        assert_eq!(serde_json::to_value(r).unwrap()["source"], "teslamate", "{r:?}");
    }
}

#[test]
fn the_timeline_says_what_an_import_knows_of_a_parked_row() {
    let k = kit();
    put_drives(&k, &[imported_trip(&k, 1, D, 60), imported_trip(&k, 2, D + 10 * H, 60)]);
    put_drives(&k, &[live_drive(&k, D + 48 * H, 60, 10.0, Some(2.0))]);
    k.db.upsert(
        k.car,
        &[
            state(&k, Source::Teslamate, State::Asleep, D + H, D + 9 * H),
            state(&k, Source::Teslamate, State::Unknown, D + 9 * H, D + 10 * H),
            state(&k, Source::Live, State::Online, D + 48 * H, D + 49 * H),
        ],
    )
    .unwrap();
    let q = query::timeline::TimelineQuery { period: Period::new(Some(D), Some(D + 10 * H)), ..Default::default() };
    let rows = query::timeline::timeline(&k.engine, k.car, &q, &Paging::first(20)).unwrap().body.items;
    // (the import's own unknown hour is in the row, no gap of its own)
    let kinds: Vec<&str> = rows.iter().map(|r| r.kind).collect();
    assert_eq!(kinds, ["parked", "drive"], "{rows:?}");
    let j = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!((j["parked_ms"]["asleep"].as_u64(), j["parked_ms"]["unknown"].as_u64()), (Some(8 * H), Some(H)), "{j}");
    assert_eq!(j["source"], "teslamate");
}

#[test]
fn the_strip_and_trip_count_each_moment_once() {
    let k = kit();
    let imported = imported_trip(&k, 1, D - 10 * H, 60);
    put_drives(&k, &[imported, live_drive(&k, D + 20 * H, 60, 10.0, Some(2.0))]);
    k.db.upsert(
        k.car,
        &[
            state(&k, Source::Live, State::Online, D, D + 2 * H),
            state(&k, Source::Live, State::Unknown, D + 2 * H, D + 12 * H),
            state(&k, Source::Teslamate, State::Asleep, D + 2 * H, D + 14 * H),
            state(&k, Source::Live, State::Online, D + 12 * H, D + 24 * H),
        ],
    )
    .unwrap();
    // an update that ran over the sleep
    let update = db::UpdateRow {
        id: engine::importer::imported_id_of(Source::Teslamate, k.car, 9),
        update: model::Update {
            car: k.car,
            start_ms: D + H,
            end_ms: Some(D + 13 * H),
            version: "2026.1.1".into(),
            source: Source::Teslamate,
            inputs: model::Inputs::NONE,
        },
    };
    k.db.upsert(k.car, &[update]).unwrap();
    let items = query::timeline::activity(&k.engine, k.car, &day()).unwrap().body.items;
    for w in items.windows(2) {
        assert!(w[0].end_ms <= w[1].start_ms, "two at once: {w:?}");
    }
    let sum = |kind: &str| items.iter().filter(|s| s.kind == kind).map(|s| s.end_ms - s.start_ms).sum::<u64>();
    assert_eq!((sum("asleep"), sum("unknown"), sum("driving")), (10 * H, 0, H), "{items:?}");
    assert_eq!(sum("online") + sum("updating"), 13 * H, "{items:?}");
    let t = query::trips::trip(&k.engine, k.car, &day(), now_after_day()).unwrap().body;
    assert_eq!((t.time_ms.asleep, t.time_ms.driving), (10 * H, H), "{:?}", t.time_ms);
}

#[test]
fn a_series_counts_live_and_imported_states_of_the_same_time_once() {
    let k = kit();
    put_drives(&k, &[live_drive(&k, D, 60, 50.0, Some(8.0)), imported_trip(&k, 1, D - 10 * H, 60)]);
    k.db.upsert(
        k.car,
        &[
            state(&k, Source::Live, State::Online, D, D + H),
            state(&k, Source::Teslamate, State::Online, D, D + H),
            state(&k, Source::Live, State::Asleep, D + H, D + 2 * H),
            state(&k, Source::Teslamate, State::Unknown, D + H, D + 2 * H),
            state(&k, Source::Live, State::Asleep, D + 2 * H, D + 2 * H + 30 * MIN),
            state(&k, Source::Teslamate, State::Asleep, D + 2 * H, D + 2 * H + 30 * MIN),
        ],
    )
    .unwrap();
    let at = |h: u64| Sample { t_ms: D + h * H, soc: Some(50.0), ..Sample::default() };
    k.db.write_points(k.car, model::Stream::Smo, D, D + 3 * H, &[at(0), at(1), at(2)]).unwrap();
    let q = query::series::SeriesQuery {
        fields: vec!["soc_pct".into()],
        from_ms: Some(D),
        to_ms: Some(D + 3 * H),
        max_points: Some(3),
        ..Default::default()
    };
    let s = query::series::series(&k.engine, k.car, &q, now_after_day()).unwrap().body;
    assert_eq!(s.bucket_ms, H);
    assert_eq!(s.state[..2], [Some("driving"), Some("asleep")], "{:?}", s.state);
    assert_eq!(s.coverage_pct, vec![100.0, 100.0, 50.0]);
}

#[test]
fn energy_of_a_stay_over_midnight_is_shared_out_over_both_days() {
    let k = kit();
    // parked from 20:00 to 04:00, 0.8 kWh gone by the pack's counter: 0.6 by midnight
    put_drives(&k, &[live_drive(&k, D + 19 * H, 60, 10.0, Some(2.0)), live_drive(&k, D + 28 * H, 60, 10.0, Some(2.0))]);
    k.db.upsert(k.car, &[state(&k, Source::Live, State::Online, D + 19 * H, D + 29 * H)]).unwrap();
    let at = |t: u64, kwh: f64| Sample { t_ms: t, total_discharge_kwh: Some(kwh), ..Sample::default() };
    let samples = [at(D + 20 * H, 100.0), at(D + 24 * H, 100.6), at(D + 28 * H, 100.8)];
    k.db.write_points(k.car, model::Stream::Smo, D + 19 * H, D + 29 * H, &samples).unwrap();
    let standing = |from: u64, to: u64| -> Vec<Option<f64>> {
        let p = Period::new(Some(from), Some(to));
        let s = query::reports::statistics(&k.engine, &[k.car], "day", &p, &Paging::first(10)).unwrap();
        s.items.iter().rev().map(|r| r.energy_standing_kwh).collect()
    };
    // the two days on one page, and each on its own: the same figures
    assert_eq!(standing(D, D + 48 * H), [Some(0.6), Some(0.2)]);
    assert_eq!(standing(D, D + 24 * H), [Some(0.6)]);
    assert_eq!(standing(D + 24 * H, D + 48 * H), [Some(0.2)]);
}

#[test]
fn the_last_change_is_the_charges_start_and_does_not_move_with_a_new_log() {
    let k = kit();
    let since = |known_to: u64| {
        let s = query::timeline::states(&k.engine, k.car, &Period::new(Some(D), None), &Paging::first(10)).unwrap();
        assert_eq!(s.body.current.state, "online");
        let open = s.body.items.iter().filter(|x| x.end_ms.is_none()).count();
        assert_eq!(open, 1, "the row still going at {known_to}: {:?}", s.body.items);
        let now = query::now::now_view(&k.engine, k.car, query::vehicle::BuildRead::Fresh).unwrap();
        assert_eq!(s.body.last_change_ms, serde_json::to_value(&now).unwrap()["since_ms"].as_u64());
        s.body.current.since_ms
    };
    let piece = |inputs: model::Inputs, a: u64, b: u64, buses: &[&str]| {
        let mut s = state(&k, Source::Live, State::Online, a, b);
        s.span.inputs = inputs;
        s.span.buses = buses.iter().map(|b| (*b).to_string()).collect();
        s
    };
    let set_now = |at_ms: u64| {
        let sample = Sample { t_ms: at_ms, soc: Some(60.0), ..Sample::default() };
        k.db.set_now(Now { car: k.car, at_ms, state: Some(State::Online), sample, ..Now::default() }).unwrap();
    };
    k.db.upsert(
        k.car,
        &[
            piece(model::Inputs::SMO, D, D + 4 * H, &["can0", "can1"]),
            piece(model::Inputs::TESLA_API, D + 4 * H, D + 5 * H, &[]),
        ],
    )
    .unwrap();
    set_now(D + 5 * H);
    assert_eq!(since(5), Some(D));
    // one more log: the API's piece starts later, the state does not
    k.db.upsert(k.car, &[piece(model::Inputs::TESLA_API, D + 5 * H, D + 6 * H, &["can0"])]).unwrap();
    set_now(D + 6 * H);
    assert_eq!(since(6), Some(D));
}

// ---------------------------------------------------------------------------------------------------------------
// Driving with no log of it is no energy lost while parked: the odometer says where the car drove.

/// [`a_stay_that_lost_range`], the first drive ending at 1,010 km and the second one starting at `next`.
fn a_stay_from_1010_km(k: &Kit, next: f64) -> [Drive; 2] {
    let [before, after] = a_stay_that_lost_range(k);
    [with_odo(before, Some(1000.0), Some(1010.0)), with_odo(after, Some(next), Some(next + 10.0))]
}

#[test]
fn a_stay_the_car_drove_in_without_a_log_has_no_parked_energy() {
    let k = kit();
    // the Timeline's row of the same stay
    let on_timeline = || {
        let q = query::timeline::TimelineQuery { period: day(), kinds: Some("parked".into()), place: None, q: None };
        let t = query::timeline::timeline(&k.engine, k.car, &q, &Paging::first(20)).unwrap();
        let row = t.body.items.iter().find(|r| r.start_ms >= D + H && r.energy_delta_kwh.is_some());
        row.and_then(|r| r.energy_delta_kwh)
    };
    let standing = || {
        let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
        (s.items[0].energy_standing_kwh, s.items[0].gross_wh_per_km)
    };
    // 40 km between the drives that no drive logged
    put_drives(&k, &a_stay_from_1010_km(&k, 1050.0));
    let p = parked_in(&k, D + H, D + 20 * H);
    let s = &p.items[0];
    assert!(s.moved_unlogged, "{s:?}");
    assert_eq!((s.energy_kwh, s.range_lost_km, s.range_lost_per_hour_km, s.avg_power_w), (None, None, None, None));
    assert_eq!((s.range_start_km, s.range_end_km), (Some(320.0), Some(312.0)), "what the car read stays");
    assert_eq!((p.summary.spells, p.summary.energy_kwh, p.summary.hours), (1, None, None));
    assert_eq!(p.summary.cost_missing, Some("energy_unknown"));
    assert_eq!(standing(), (None, None));
    assert_eq!(on_timeline(), None);
    // a period that holds only a part of the stay does not know which part the car drove in
    assert!(parked_in(&k, D + 2 * H, D + 4 * H).items[0].moved_unlogged);
    // half a km is a move about the driveway or rounding: 1.2 kWh lost as before, and the row says nothing of it
    put_drives(&k, &a_stay_from_1010_km(&k, 1010.5));
    let p = parked_in(&k, D + H, D + 20 * H);
    assert_eq!((p.items[0].moved_unlogged, p.summary.energy_kwh), (false, Some(1.2)), "{:?}", p.items[0]);
    assert!(serde_json::to_value(&p.items[0]).unwrap().get("moved_unlogged").is_none());
    assert_eq!(standing().0, Some(1.2));
    assert_eq!(on_timeline(), Some(-1.2));
}

/// The battery rose between two drives and nothing logged a charge: the range at the two ends says nothing of what the
/// car lost, and no figure goes below zero for it.
#[test]
fn a_stay_the_battery_rose_over_has_no_parked_loss_but_a_counted_one() {
    let k = kit();
    let [before, mut after] = a_stay_that_lost_range(&k);
    after.start_range_km = Some(390.0);
    put_drives(&k, &[before, after]);
    let p = parked_in(&k, D + H, D + 20 * H);
    let s = &p.items[0];
    assert_eq!((s.energy_kwh, s.range_lost_km, s.range_lost_per_hour_km, s.avg_power_w), (None, None, None, None));
    assert_eq!((s.range_start_km, s.range_end_km), (Some(320.0), Some(390.0)), "what the car read stays");
    assert_eq!((p.summary.energy_kwh, p.summary.cost_missing), (None, Some("energy_unknown")));
    let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
    assert_eq!((s.items[0].energy_standing_kwh, s.items[0].gross_wh_per_km), (None, None));
    let q = query::timeline::TimelineQuery { period: day(), kinds: Some("parked".into()), place: None, q: None };
    let t = query::timeline::timeline(&k.engine, k.car, &q, &Paging::first(20)).unwrap().body;
    assert!(t.items.iter().any(|r| r.start_ms == D + H), "{:?}", t.items);
    assert!(t.items.iter().all(|r| r.energy_delta_kwh.is_none()), "{:?}", t.items);
    // the pack's own counter measured what went out of it, whatever came in
    let at = |t_ms: u64, kwh: f64| Sample { t_ms, total_discharge_kwh: Some(kwh), ..Sample::default() };
    let samples = [at(D + H, 100.0), at(D + 20 * H, 101.0)];
    k.db.write_points(k.car, model::Stream::Smo, D, D + 21 * H, &samples).unwrap();
    let s = &parked_in(&k, D + H, D + 20 * H).items[0];
    assert_eq!((s.energy_kwh, s.energy_method, s.range_lost_km), (Some(1.0), "counter", None));
}

#[test]
fn a_charge_in_a_hole_of_the_log_says_on_which_side_of_it_the_car_drove_or_both_count() {
    let k = kit();
    put_drives(&k, &a_stay_from_1010_km(&k, 1050.0));
    let at = |odometer_km: Option<f64>| {
        let mut ch = charge(&k, D + 5 * H, None);
        ch.position.as_mut().unwrap().odometer_km = odometer_km;
        k.db.upsert(k.car, &[ch]).unwrap();
    };
    // (oldest first: the stay before the charge, then the one after it)
    let moved = |from: u64, to: u64| {
        let p = parked_in(&k, from, to);
        p.items.iter().rev().map(|s| s.moved_unlogged).collect::<Vec<_>>()
    };
    at(Some(1010.0));
    assert_eq!(moved(D + H, D + 20 * H), [false, true], "it charged where it had parked");
    at(Some(1050.0));
    assert_eq!(moved(D + H, D + 20 * H), [true, false], "it charged where it left from");
    // no odometer, or one that cannot be true between the two drives
    for odometer_km in [None, Some(9000.0)] {
        at(odometer_km);
        assert_eq!(moved(D + H, D + 20 * H), [true, true], "{odometer_km:?}");
        // the same in a period that starts after the charge, or ends with it before the next drive
        assert_eq!(moved(D + 6 * H, D + 20 * H), [true], "{odometer_km:?}");
        assert_eq!(moved(D + H, D + 5 * H), [true], "{odometer_km:?}");
    }
    // nothing driven unlogged: a charge with no odometer moves nothing
    put_drives(&k, &a_stay_from_1010_km(&k, 1010.0));
    at(None);
    assert_eq!(moved(D + H, D + 20 * H), [false, false]);
}

#[test]
fn the_stay_still_going_is_moved_once_the_cars_newest_odometer_says_so() {
    let k = kit();
    put_drives(&k, &a_stay_from_1010_km(&k, 1010.0));
    let going = |odometer_km: f64| {
        let at_ms = D + 23 * H;
        let sample = Sample { t_ms: at_ms, odometer_km: Some(odometer_km), ..Sample::default() };
        k.db.set_now(Now { car: k.car, at_ms, state: Some(State::Online), sample, ..Now::default() }).unwrap();
        let p = parked_in(&k, D, u64::MAX);
        assert_eq!((p.items[0].start_ms, p.items[0].end_ms), (D + 21 * H, None), "{:?}", p.items);
        p.items[0].moved_unlogged
    };
    assert!(!going(1020.0), "where its last drive ended");
    assert!(going(1060.0), "40 km on, with no drive");
}

// ---------------------------------------------------------------------------------------------------------------
// A sold car's last stop and parked spell end when it was sold, not today.

#[test]
fn a_sold_cars_last_stop_ends_the_day_it_was_sold() {
    let k = kit();
    put_drives(&k, &[D, D + 20 * H].map(|t| ending_at_home(live_drive(&k, t, 60, 10.0, Some(2.0)))));
    let last = D + 21 * H;
    k.db.upsert(k.car, &[state(&k, Source::Live, State::Online, last, last + 11 * MIN)]).unwrap();
    let e = &k.engine;
    let sell = |mut body: serde_json::Value| {
        body["version"] = serde_json::json!(query::fleet::car(e, k.car).unwrap().version);
        query::fleet::patch_car(e, k.car, body.as_object().unwrap()).unwrap();
    };
    // the end of the newest parked spell and of the last stop, and the time and the last visit at that spot
    let seen = || {
        let spell = parked_in(&k, D, u64::MAX).items.remove(0);
        let q = query::travel::VisitsQuery::default();
        let stop = query::travel::visits(e, &[k.car], &q, &Paging::first(5)).unwrap().items.remove(0);
        assert_eq!((stop.arrived_ms, stop.left_ms), (last, None));
        let spot = query::places::suggestions(e, &[k.car], None).unwrap().items.remove(0);
        (spell, stop.open_until_ms, spot.dwell_ms, spot.last_visit_ms)
    };
    // not sold: it may be standing there still
    let (spell, until, dwell, _) = seen();
    assert_eq!((spell.start_ms, spell.end_ms, until), (last, None, None));
    assert!(dwell > 19 * H + 48 * H, "{dwell}");
    // sold on 3 January, the day after its last drive
    sell(serde_json::json!({ "sold": true, "sold_date": "2026-01-03" }));
    let end = D + 48 * H;
    let (spell, until, dwell, last_visit) = seen();
    assert_eq!((spell.end_ms, spell.duration_ms, spell.measured_ms), (Some(end), 27 * H, Some(11 * MIN)), "{spell:?}");
    assert!(spell.awake_reasons.is_empty() && !spell.clipped, "{spell:?}");
    assert_eq!((until, dwell, last_visit), (Some(end), 19 * H + 27 * H, end));
    // no day typed: its newest data
    sell(serde_json::json!({ "sold_date": null }));
    let (spell, until, _, last_visit) = seen();
    assert_eq!((spell.end_ms, until, last_visit), (Some(last + 11 * MIN), Some(last + 11 * MIN), last + 11 * MIN));
    // a day before its last drive: never before that ended, so no parked spell follows it
    sell(serde_json::json!({ "sold_date": "2026-01-01" }));
    let (spell, until, _, _) = seen();
    assert_eq!((spell.start_ms, spell.end_ms, until), (D + H, Some(D + 20 * H), Some(last)));
    // not sold after all
    sell(serde_json::json!({ "sold": false }));
    assert_eq!((seen().0.end_ms, seen().1), (None, None));
}

// ---------------------------------------------------------------------------------------------------------------
// Figures per day count the days up to where the car's data stopped: the ones after it are unknown.

#[test]
fn the_drives_pages_days_end_where_the_cars_data_stopped() {
    let k = kit();
    put_drives(&k, &[D + 8 * H, D + 32 * H].map(|t| live_drive(&k, t, 60, 10.0, Some(2.0))));
    let stats = |from: u64, to: u64| {
        let p = Period::new(Some(from), Some(to));
        let s = query::drives::drive_stats(&k.engine, k.car, &p, None, D + 30 * 24 * H).unwrap().body;
        assert_eq!((s.days as usize, s.projection.basis_days), (s.per_day.len(), s.days));
        (s.days, s.projection.per_month_km)
    };
    let states = |b: u64| k.db.upsert(k.car, &[state(&k, Source::Live, State::Online, D, b)]).unwrap();
    // awake for a day after the second drive, then nothing: three days, whatever the period
    states(D + 60 * H);
    assert_eq!(stats(D, D + 20 * 24 * H), (3, Some(202.9)));
    assert_eq!(stats(D, u64::MAX).0, 3);
    assert_eq!(stats(D, D + 24 * H).0, 1, "a period that ends before that is whole");
    assert_eq!(stats(D + 5 * 24 * H, D + 20 * 24 * H), (0, None), "nothing is known of these days");
    // a car heard of just now: every day of the period, those without driving too
    let now = engine::now_ms();
    k.db.upsert(k.car, &[state(&k, Source::Live, State::Online, now - H, now)]).unwrap();
    assert_eq!(stats(D, D + 20 * 24 * H).0, 20);
}

#[test]
fn an_import_that_goes_on_after_the_cars_own_logs_keeps_its_days() {
    let k = kit();
    let unknown = state(&k, Source::Live, State::Unknown, D + 6 * H, D + 7 * H);
    k.db.upsert(k.car, &[state(&k, Source::Live, State::Asleep, D, D + 6 * H), unknown]).unwrap();
    put_drives(&k, &[imported_trip(&k, 1, D + 32 * H, 60), imported_trip(&k, 2, D + 80 * H, 60)]);
    let s = query::drives::drive_stats(&k.engine, k.car, &Period::new(Some(D), None), None, D + 30 * 24 * H);
    let s = s.unwrap().body;
    let days: Vec<(&str, u64)> = s.per_day.iter().map(|d| (d.date.as_str(), d.count)).collect();
    assert_eq!(days, [("2026-01-03", 1), ("2026-01-04", 0), ("2026-01-05", 1)]);
}

#[test]
fn the_cost_per_day_ends_where_the_cars_data_stopped() {
    let k = kit();
    let ch = charge(&k, D + 8 * H, None);
    k.db.upsert(k.car, std::slice::from_ref(&ch)).unwrap();
    engine::costs::set_manual(&k.engine, k.car, ch.id, engine::costs::Mode::Total, 30.0, "EUR", false).unwrap();
    let ten = D + 10 * 24 * H;
    k.db.upsert(k.car, &[state(&k, Source::Live, State::Online, D, ten)]).unwrap();
    let rows = |kind: &str, to: u64| {
        let p = Period::new(Some(D), Some(to));
        let s = query::reports::statistics(&k.engine, &[k.car], kind, &p, &Paging::first(10)).unwrap();
        let per_day = |r: &query::reports::StatRow| r.cost_total_per_day.first().map(|m| m.amount);
        s.items.iter().map(|r| (r.days, per_day(r))).collect::<Vec<_>>()
    };
    // 30 over the ten days with data, however long ago that was
    assert_eq!(rows("all", D + 40 * 24 * H), [(10.0, Some(3.0))]);
    assert_eq!(rows("month", D + 40 * 24 * H), [(0.0, None), (10.0, Some(3.0))], "February, then January");
    // a period that ends before the data did is over its own days, and never over less than one
    assert_eq!(rows("all", D + 5 * 24 * H), [(5.0, Some(6.0))]);
    assert_eq!(rows("all", D + 12 * H), [(0.5, Some(30.0))]);
}

// ---------------------------------------------------------------------------------------------------------------
// A price per kWh is over the charges whose energy is known: what one without any cost does not raise it.

#[test]
fn a_cost_with_no_known_energy_is_in_the_cost_and_not_in_the_price() {
    let k = kit();
    let mut unknown = charge(&k, D + 8 * H, None);
    unknown.energy_added_kwh = None;
    let known = charge(&k, D + 12 * H, None);
    k.db.upsert(k.car, &[unknown.clone(), known.clone()]).unwrap();
    let price = |id: u64, amount: f64| {
        engine::costs::set_manual(&k.engine, k.car, id, engine::costs::Mode::Total, amount, "EUR", false).unwrap();
        let s = query::reports::statistics(&k.engine, &[k.car], "day", &day(), &Paging::first(10)).unwrap();
        let row = &s.items[0];
        (row.cost_by_currency[0].amount, row.price_per_kwh.first().map(|p| p.value))
    };
    assert_eq!(price(unknown.id, 10.0), (10.0, None), "money over no energy is no price");
    // 3.30 for 11 kWh
    assert_eq!(price(known.id, 3.3), (13.3, Some(0.3)));
    // a free charge of known energy is a price of its own
    assert_eq!(price(known.id, 0.0), (10.0, Some(0.0)));
}
