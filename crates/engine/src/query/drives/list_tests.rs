//! What a drives list reads: the seconds the drives of a day share, and the short list that ends with its page
//! (`summary=0`). Made-up drives.

#![allow(clippy::unwrap_used)]

use super::super::dayparts::tests::{a_car, engine};
use super::super::{fleet, system};
use super::*;
use crate::records;
use model::{Input, Inputs, Stream};

/// 2026-01-01T00:00:00Z.
const T: u64 = 20_454 * DAY_MS;
const MIN: u64 = 60_000;

fn row(car: CarId, id: u64, start: u64, end: u64, km: f64, inputs: Inputs) -> Drive {
    Drive {
        id,
        car,
        start_ms: start,
        end_ms: end,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: None,
        end_odometer_km: None,
        distance_km: Some(km),
        speed_max_kmh: Some(80.0),
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: Some(km * 0.15),
        start_soc: None,
        end_soc: None,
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

/// Samples of `stream` every `step` seconds in `[a, b)`, none in `hole`.
fn put(e: &Engine, car: CarId, stream: Stream, (a, b): (u64, u64), step: u64, hole: (u64, u64)) {
    let pts: Vec<Sample> = (a..b)
        .step_by((step * 1000) as usize)
        .filter(|t| !(hole.0..hole.1).contains(t))
        .map(|t| Sample { t_ms: t, speed_kmh: t.is_multiple_of(2000).then_some(50.0), ..Sample::default() })
        .collect();
    e.db().write_points(car, stream, a, b, &pts).unwrap();
}

/// Two days of drives, by start: SMO alone with a hole; SMO with the Tesla API, whose readings fill part of its hole;
/// the API alone; SMO with the API over midnight; one the next morning whose log lost frames.
fn two_days(e: &Engine, car: CarId) -> Vec<Drive> {
    let api = Inputs::from(Input::TeslaApi);
    let spans = [
        (T + 60 * MIN, T + 90 * MIN, Inputs::SMO),
        (T + 120 * MIN, T + 150 * MIN, Inputs::BOTH),
        (T + 200 * MIN, T + 260 * MIN, api),
        (T + DAY_MS - 10 * MIN, T + DAY_MS + 10 * MIN, Inputs::BOTH),
        (T + DAY_MS + 60 * MIN, T + DAY_MS + 90 * MIN, Inputs::SMO),
    ];
    let mut out = Vec::new();
    for (i, (a, b, inputs)) in spans.into_iter().enumerate() {
        if inputs.contains(Input::Smo) {
            put(e, car, Stream::Smo, (a, b + 1000), 1, (a + 5 * MIN, a + 7 * MIN));
        }
        if inputs.contains(Input::TeslaApi) {
            put(e, car, Stream::TeslaApi, (a, b + 1000), 10, (a + 6 * MIN, a + 25 * MIN));
        }
        out.push(row(car, timeline::drive_id(car, a), a, b, 10.0 + i as f64, inputs));
    }
    // some of the API's seconds are left out of everything
    let left = vec![(T + 230 * MIN, T + 245 * MIN)];
    records::put(e.db(), records::NS, &format!("car/{car}/stream_out"), &left).unwrap();
    // the last drive's log lost frames
    let mut facts = timeline::LogFacts::new(spans[4].0, spans[4].1 + 1000, timeline::Closed::Rotate);
    facts.dropped = 3;
    let log = records::LogEntry {
        key: "0dd1000000a4".into(),
        outcome: records::Outcome::Decoded { facts, samples_from_ms: None, samples_to_ms: None, samples: 0 },
        profile: "tesla-3y".into(),
        rules: 1,
        usable: true,
        status: "verified".into(),
        reason: None,
        done_ms: 1,
        internal_gps: None,
    };
    let day = records::day_of(spans[4].0);
    let mut rec = records::DayRec::default();
    rec.logs.insert("0dd1000000a4_20260102T010000Z_100.log.xz".into(), log);
    records::put_day(e.db(), car, day, &rec).unwrap();
    records::put_meta(e.db(), car, &records::CarMeta { days: [day].into(), ..records::CarMeta::default() }).unwrap();
    e.db().upsert(car, &out).unwrap();
    out
}

/// The seconds of a drive read for it alone, from whole samples.
fn alone(e: &Engine, d: &Drive) -> Vec<(u64, bool)> {
    let read = |s: Stream| -> Vec<u64> {
        let out = e.stream_out(d.car, s).unwrap();
        let pts = e.db().read_points::<Sample>(d.car, s, d.start_ms, d.end_ms + 1).unwrap();
        pts.iter().map(|p| p.t_ms).filter(|t| !out.has(*t)).collect()
    };
    let mut t: Vec<(u64, bool)> = read(Stream::Smo).into_iter().map(|t| (t, false)).collect();
    for i in d.inputs.without_smo().iter() {
        t.extend(read(Stream::from(i)).into_iter().map(|t| (t, true)));
    }
    t.sort_unstable();
    t.dedup_by_key(|x| x.0);
    t
}

#[test]
fn drives_that_share_a_days_read_have_the_seconds_they_have_alone() {
    let (_dir, e) = engine();
    let car = a_car(&e);
    let drives = two_days(&e, car);
    let mut shared = Seconds::default();
    // newest first, then oldest first, as a list goes
    for d in drives.iter().rev().chain(&drives) {
        let got = data_seconds(&e, d, d.start_ms, d.end_ms + 1, &mut shared).unwrap();
        assert!(!got.is_empty());
        assert_eq!(got, alone(&e, d), "the drive of {}", d.start_ms);
    }
    let left = T + 230 * MIN..=T + 245 * MIN;
    assert!(!alone(&e, &drives[2]).iter().any(|(t, _)| left.contains(t)));
    // a drive over many days is read by its own span, and puts no day out
    let reads = shared.reads;
    let long = row(car, 1, T + 60 * MIN, T + 3 * DAY_MS, 1.0, Inputs::SMO);
    let got = data_seconds(&e, &long, long.start_ms, long.end_ms + 1, &mut shared).unwrap();
    assert_eq!(got, alone(&e, &long));
    assert_eq!(shared.reads, reads + 1);
}

#[test]
fn a_day_is_read_once_for_all_its_drives() {
    let (_dir, e) = engine();
    let car = a_car(&e);
    let drives = two_days(&e, car);
    let mut shared = Seconds::default();
    for d in drives.iter().rev() {
        data_seconds(&e, d, d.start_ms, d.end_ms + 1, &mut shared).unwrap();
    }
    // two days of two streams
    assert_eq!(shared.reads, 4);
    assert_eq!(shared.days.len(), 4);
    // no more than the last few days are held
    for day in 0..20 {
        shared.read(&e, car, Stream::Smo, T + day * DAY_MS, T + day * DAY_MS + MIN).unwrap();
        assert!(shared.days.len() <= Seconds::KEPT);
    }
}

#[test]
fn the_list_marks_every_drive_as_its_own_page_does() {
    let (_dir, e) = engine();
    let car = a_car(&e);
    let drives = two_days(&e, car);
    for dir in ["asc", "desc"] {
        let q = DrivesQuery { dir: Some(dir.into()), ..DrivesQuery::default() };
        let page = super::drives(&e, car, &q, &Paging::first(50)).unwrap().body;
        assert_eq!(page.items.len(), drives.len());
        for (v, d) in page.items.iter().map(|v| (v, drives.iter().find(|d| d.id.to_string() == v.id).unwrap())) {
            let cover = Cover::read(&e, car, d.start_ms - GAP_MS, d.end_ms + GAP_MS + 1).unwrap();
            let mut own = v.clone();
            own.flags = DriveFlags::default();
            mark_gaps(&e, d, &cover, &mut Seconds::default(), &mut own).unwrap();
            assert_eq!(v.flags, own.flags, "{dir}, the drive of {}", d.start_ms);
        }
        let marked = |i: usize| page.items.iter().find(|v| v.id == drives[i].id.to_string()).unwrap().flags.clone();
        assert!(marked(0).gap_ms > 0 && marked(4).gap_ms > 0);
        assert_eq!((marked(0).lost_frames, marked(4).lost_frames), (Some(0), None));
    }
}

/// Every page of the list, whole (by the pass over every row, and as it is answered) and short, side by side.
fn same_pages(e: &Engine, car: CarId, q: &DrivesQuery, limit: usize) -> usize {
    let mut after: Option<String> = None;
    let mut rows = 0;
    loop {
        let paging = Paging { limit: Some(limit), after: after.clone() };
        let whole = answer(e, car, q, &paging, true).unwrap();
        let usual = super::drives(e, car, q, &paging).unwrap();
        let text = |a: &Scoped<DrivesPage>| serde_json::to_string(a).unwrap();
        assert_eq!(text(&usual), text(&whole), "{q:?}, {limit} after {rows}");
        let short = short_list(e, car, q, &paging).unwrap();
        assert_eq!((whole.car, &whole.time_zone), (short.car, &short.time_zone));
        assert_eq!(
            serde_json::to_string(&short.body.items).unwrap(),
            serde_json::to_string(&whole.body.items).unwrap(),
            "{q:?}, {limit} after {rows}"
        );
        assert_eq!(short.body.next, whole.body.next, "{q:?}, {limit} after {rows}");
        rows += short.body.items.len();
        match short.body.next {
            Some(n) => after = Some(n),
            None => return rows,
        }
    }
}

#[test]
fn the_short_list_has_the_whole_answers_rows_page_by_page() {
    let (_dir, e) = engine();
    let car = a_car(&e);
    let mut drives = two_days(&e, car);
    // a month of others, three of them with one start
    for i in 0..30u64 {
        let a = T + (3 + i) * DAY_MS + i * MIN;
        drives.push(row(car, 1000 + i, a, a + 20 * MIN, i as f64, Inputs::SMO));
    }
    let twin = drives[12].start_ms;
    for id in [9, 5000] {
        drives.push(row(car, id, twin, twin + 5 * MIN, 30.0, Inputs::SMO));
    }
    e.db().upsert(car, &drives).unwrap();
    for dir in ["asc", "desc"] {
        let all = DrivesQuery { dir: Some(dir.into()), ..DrivesQuery::default() };
        let far = DrivesQuery { min_distance_km: Some(12.0), sort: Some("start".into()), ..all.clone() };
        let gaps = DrivesQuery { flags: Some("gap".into()), ..all.clone() };
        let api = DrivesQuery { source: Some("tesla_api".into()), ..all.clone() };
        // (edges inside a day, and on a drive's start)
        let part = DrivesQuery { period: Period::new(Some(T + 120 * MIN), Some(twin + 1)), ..all.clone() };
        let none = DrivesQuery { period: Period::new(Some(T + 90 * DAY_MS), Some(T + 91 * DAY_MS)), ..all.clone() };
        for limit in [1, 2, 3, 7, 500] {
            assert_eq!(same_pages(&e, car, &all, limit), drives.len());
            assert!(same_pages(&e, car, &far, limit) > 7);
            assert!(same_pages(&e, car, &gaps, limit) > 0);
            assert_eq!(same_pages(&e, car, &api, limit), 3);
            assert!(same_pages(&e, car, &part, limit) > 7);
            assert_eq!(same_pages(&e, car, &none, limit), 0);
        }
    }
}

#[test]
fn the_short_list_is_only_for_the_order_of_the_drives() {
    let (_dir, e) = engine();
    let car = a_car(&e);
    let q = DrivesQuery { sort: Some("distance".into()), ..DrivesQuery::default() };
    assert_eq!(short_list(&e, car, &q, &Paging::first(3)).unwrap_err().code(), "bad_input");
    assert!(short_list(&e, car, &DrivesQuery::default(), &Paging::first(3)).unwrap().body.items.is_empty());
    let body = serde_json::to_value(short_list(&e, car, &DrivesQuery::default(), &Paging::first(3)).unwrap()).unwrap();
    assert!(body.get("summary").is_none() && body.get("total").is_none(), "{body}");
}

#[test]
fn the_short_list_reads_no_further_than_its_page() {
    let (dir, e) = engine();
    let car = a_car(&e);
    let mut drives = vec![row(car, 1, T + 60 * MIN, T + 90 * MIN, 10.0, Inputs::SMO)];
    for i in 1..=6u64 {
        drives.push(row(car, 1 + i, T + i * DAY_MS, T + i * DAY_MS + 20 * MIN, 10.0, Inputs::SMO));
    }
    e.db().upsert(car, &drives).unwrap();
    // the oldest drive's day cannot be read: what reads it fails
    put(&e, car, Stream::Smo, (T, T + DAY_MS), 60, (0, 0));
    let days = dir.path().join(format!("data/db/cars/{car}/seg/samples.{}", Stream::Smo.dir_name()));
    let day = days.join("2026-01-01.snap");
    assert!(day.exists());
    std::fs::write(&day, b"not a day").unwrap();
    let list = |dir: &str| DrivesQuery { dir: Some(dir.into()), ..DrivesQuery::default() };
    let first = Paging::first(3);
    let gaps = DrivesQuery { flags: Some("gap".into()), ..list("desc") };
    assert!(super::drives(&e, car, &gaps, &first).is_err());
    assert!(super::drives(&e, car, &list("asc"), &first).is_err());
    assert!(short_list(&e, car, &list("asc"), &first).is_err());
    let page = short_list(&e, car, &list("desc"), &first).unwrap().body;
    assert_eq!(page.items.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["7", "6", "5"]);
    assert!(page.next.is_some());
    // with the summary too: it is summed from the stored drives, the oldest one with them
    let whole = super::drives(&e, car, &list("desc"), &first).unwrap().body;
    assert_eq!((whole.items, whole.next), (page.items, page.next));
    assert_eq!(whole.summary.count, 7);
}

/// A damaged day costs its own readings alone: the car's own rated consumption comes from its other days, and a drive
/// of that day loses what its import fills, no other drive.
#[test]
fn a_damaged_day_costs_the_list_its_own_readings_alone() {
    let (dir, e) = engine();
    let car = a_car(&e);
    let noon = T + DAY_MS / 2;
    let drives = [0, 1].map(|i| {
        let a = noon + i * DAY_MS;
        row(car, 1 + i, a, a + 30 * MIN, 10.0, Inputs::SMO)
    });
    e.db().upsert(car, &drives).unwrap();
    for day in [T, T + DAY_MS] {
        let at = |t_ms: u64| Sample { t_ms, ..Sample::default() };
        // 80 kWh over 500 km on the first day, 75 on the second
        let kwh = if day == T { 80.0 } else { 75.0 };
        let live: Vec<Sample> = (0..60)
            .map(|i| Sample { energy_remaining_kwh: Some(kwh), range_km: Some(500.0), ..at(day + i * MIN) })
            .collect();
        e.db().write_points(car, Stream::Smo, day, day + DAY_MS, &live).unwrap();
        let import: Vec<Sample> =
            (0..1440).map(|i| Sample { outside_temp_c: Some(12.0), ..at(day + i * MIN) }).collect();
        e.db().write_points(car, Source::Teslamate, day, day + DAY_MS, &import).unwrap();
    }
    for stream in [Stream::Smo, Stream::Teslamate] {
        let day = dir.path().join(format!("data/db/cars/{car}/seg/samples.{}/2026-01-01.snap", stream.dir_name()));
        assert!(day.exists());
        std::fs::write(&day, b"not a day").unwrap();
    }
    let c = car_of(&e, car).unwrap();
    let (rated, source) = super::super::battery::rated_for_drives(&e, &c).unwrap();
    assert!(rated.is_some_and(|w| (w - 150.0).abs() < 1e-6) && source == Some("measured"), "{rated:?} {source:?}");
    let gaps = super::super::gapfill::Gaps::new(&e, car, None).unwrap();
    let temps = drives.map(|mut d| {
        gaps.drive(&mut d).unwrap();
        d.outside_temp_avg_c
    });
    assert_eq!(temps, [None, Some(12.0)]);
    assert!(super::super::odometer::of(&e, car, None).is_ok());
}

/// Drives of every kind a summary adds up: two days' ([`two_days`]), then one every day and a bit, some with no energy
/// or no distance, read by an API alone, with a climb and a place to start from, or of an import; and an import's
/// samples round the first drive, which fill what it lacks.
fn a_month(e: &Engine, car: CarId) {
    let mut drives = two_days(e, car);
    for i in 0..24u64 {
        let a = T + (3 + i) * DAY_MS + i * MIN;
        let mut d = row(car, 1000 + i, a, a + 17 * MIN + i * 777, 1.234_567_8 * i as f64 + 0.05, Inputs::SMO);
        match i % 6 {
            1 => d.energy_used_kwh = None,
            2 => d.distance_km = None,
            3 => d.inputs = Inputs::from(Input::TeslaApi),
            4 => {
                (d.ascent_m, d.descent_m) = (Some(120.0), Some(15.0));
                d.start = Some(model::Position { t_ms: a, lat: 40.0, lon: -20.0, ..model::Position::default() });
            }
            5 => {
                d.inputs = Inputs::NONE;
                d.source = if i < 12 { Source::Teslamate } else { Source::Teslafi };
            }
            _ => {}
        }
        drives.push(d);
    }
    e.db().upsert(car, &drives).unwrap();
    let (a, b) = (drives[0].start_ms, drives[0].end_ms);
    let pts: Vec<Sample> = (a..=b)
        .step_by(60_000)
        .map(|t_ms| Sample { t_ms, soc: Some(70.0), outside_temp_c: Some(12.0), ..Sample::default() })
        .collect();
    e.db().write_points(car, Source::Teslamate, a, b + 1000, &pts).unwrap();
}

/// Every page of the list is, to the byte, the one the pass over every row gives, its summary too: in both directions,
/// over the whole history and periods that cut a day, a drive over midnight and the rest, on both consumption bases and
/// by source. Answers the whole history's summary.
fn agrees(e: &Engine, car: CarId) -> DrivesSummary {
    let mut asks: Vec<DrivesQuery> = Vec::new();
    for dir in ["asc", "desc"] {
        let all = DrivesQuery { dir: Some(dir.into()), ..DrivesQuery::default() };
        for (from, to) in [
            (None, None),
            (Some(T + 130 * MIN), Some(T + 9 * DAY_MS + 5 * MIN)),
            // (the drive over midnight starts before the one and ends after the other)
            (Some(T + DAY_MS), None),
            (None, Some(T + DAY_MS)),
        ] {
            asks.push(DrivesQuery { period: Period::new(from, to), ..all.clone() });
        }
        for source in ["smo", "tesla_api", "import", "import:teslafi"] {
            asks.push(DrivesQuery { source: Some(source.into()), ..all.clone() });
        }
        asks.push(DrivesQuery { efficiency: Some("hill_corrected".into()), ..all });
    }
    for q in &asks {
        for limit in [11, 500] {
            let mut paging = Paging::first(limit);
            loop {
                let got = super::drives(e, car, q, &paging).unwrap();
                let every = answer(e, car, q, &paging, true).unwrap();
                let (got_text, want) = (serde_json::to_string(&got).unwrap(), serde_json::to_string(&every).unwrap());
                assert_eq!(got_text, want, "{q:?} {paging:?}");
                paging.after = got.body.next;
                if paging.after.is_none() {
                    break;
                }
            }
        }
    }
    super::drives(e, car, &DrivesQuery::default(), &Paging::first(1)).unwrap().body.summary
}

/// Every row of the car's list.
fn every_item(e: &Engine, car: CarId) -> Vec<DriveView> {
    super::drives(e, car, &DrivesQuery::default(), &Paging::first(500)).unwrap().body.items
}

/// Sets one of the car's settings.
fn set(e: &Engine, car: CarId, key: &str, value: serde_json::Value) {
    let version = fleet::car_settings(e, car).unwrap().body.version;
    let body = serde_json::json!({ "version": version, key: value });
    let done = fleet::patch_settings(e, car, body.as_object().unwrap()).unwrap();
    assert!(matches!(done, fleet::Patched::Done(_)), "{key}");
}

#[test]
fn the_list_is_the_pass_over_every_row_after_each_change_of_the_drives() {
    let (_dir, e) = engine();
    let car = a_car(&e);
    a_month(&e, car);
    let first = agrees(&e, car);
    assert_eq!(first.count, 29);
    assert!(first.without_energy > 0 && first.energy_estimated_kwh > 0.0 && first.energy_measured_kwh > 0.0);

    // a new log's drive
    let a = T + 40 * DAY_MS;
    put(&e, car, Stream::Smo, (a, a + 20 * MIN), 1, (0, 0));
    let mut new = row(car, 2000, a, a + 20 * MIN, 21.5, Inputs::SMO);
    e.db().upsert(car, std::slice::from_ref(&new)).unwrap();
    let second = agrees(&e, car);
    assert_eq!(second.count, 30);
    // it goes on, and an old one is worked out anew
    (new.end_ms, new.distance_km) = (a + 25 * MIN, Some(27.25));
    let old = row(car, 1006, T + 9 * DAY_MS + 6 * MIN, T + 9 * DAY_MS + 30 * MIN, 3.5, Inputs::BOTH);
    e.db().upsert(car, &[new, old]).unwrap();
    let third = agrees(&e, car);
    assert_eq!(third.count, 30);
    assert!(third.distance_km != second.distance_km && third.duration_ms != second.duration_ms);
    // both taken out
    assert_eq!(e.db().delete::<Drive>(car, &[2000, 1006]).unwrap(), 2);
    assert_eq!(agrees(&e, car).count, 28);
}

/// What only the rows rest on changes no summary, and the rows are made anew each time.
#[test]
fn the_list_is_the_pass_over_every_row_after_each_change_of_the_settings_and_places() {
    let (_dir, e) = engine();
    let car = a_car(&e);
    a_month(&e, car);
    let first = agrees(&e, car);
    assert!(every_item(&e, car).iter().any(|v| !v.value_sources.is_empty()), "the import fills nothing here");
    set(&e, car, "import_gap_fill", serde_json::json!(false));
    assert_eq!(agrees(&e, car), first);
    assert!(every_item(&e, car).iter().all(|v| v.value_sources.is_empty()));

    assert!(every_item(&e, car).iter().all(|v| v.efficiency_pct.is_none()));
    set(&e, car, "efficiency_wh_per_km_override", serde_json::json!(140.0));
    assert_eq!(agrees(&e, car), first);
    assert!(every_item(&e, car).iter().any(|v| v.efficiency_pct.is_some()));

    let order = ["teslamate_local", "teslafi_api", "tesla_api", "smo"];
    set(&e, car, "source_order", serde_json::json!(order));
    assert_eq!(agrees(&e, car), first);

    let place = model::Place {
        id: 0,
        name: "Made-up Buoy".into(),
        kind: model::PlaceKind::Other,
        lat: 40.0,
        lon: -20.0,
        radius_m: 100.0,
        price: None,
    };
    e.db().add_place(place).unwrap();
    e.places_changed();
    assert_eq!(agrees(&e, car), first);
    assert!(every_item(&e, car).iter().any(|v| v.start.place.is_some()));

    let mut c = e.db().car(car).unwrap().unwrap();
    c.time_zone = "UTC".into();
    e.db().update_car(c).unwrap();
    assert_eq!(agrees(&e, car), first);
}

#[test]
fn the_list_is_the_pass_over_every_row_after_an_import_and_an_overlap_choice() {
    let (_dir, e) = engine();
    let car = a_car(&e);
    a_month(&e, car);
    let first = agrees(&e, car);
    // an import's drives: one alone, and one of a drive that was logged live too
    let day = T + 60 * DAY_MS;
    let hour = 60 * MIN;
    let import = |id: u64, a: u64, km: f64| {
        let mut d = row(car, id, a, a + 12 * MIN, km, Inputs::NONE);
        d.source = Source::Teslamate;
        d
    };
    let live = row(car, 3000, day + 10 * hour + 2 * MIN, day + 10 * hour + 12 * MIN, 9.0, Inputs::SMO);
    let span = model::StateSpan {
        car,
        state: model::State::Online,
        start_ms: day + 9 * hour,
        end_ms: day + 12 * hour,
        buses: Vec::new(),
        source: Source::Live,
        inputs: Inputs::SMO,
    };
    e.db().upsert(car, &[db::StateRow { id: 1, span }]).unwrap();
    let rows = [import(3001, day - 5 * hour, 14.0), import(3002, day + 10 * hour, 9.75), live];
    e.db().upsert(car, &rows).unwrap();
    let shown_live = agrees(&e, car);
    assert_eq!(shown_live.count, first.count + 2);
    let overlaps = system::overlaps(&e, car, &Paging::default()).unwrap().body.items;
    let id = overlaps.iter().find(|o| o.kind == "live" && o.start_ms >= day).unwrap().id.clone();
    system::set_overlap(&e, car, &id, "import:teslamate", None).unwrap();
    let imported = agrees(&e, car);
    assert_eq!(imported.count, shown_live.count);
    assert_ne!(imported.distance_km, shown_live.distance_km);
    system::set_overlap(&e, car, &id, "live", None).unwrap();
    assert_eq!(agrees(&e, car), shown_live);
}

/// However many drives the period has, only the page's rows (and the one after it) are made, each time: the summary
/// makes none.
#[test]
fn the_summary_makes_no_row() {
    let (_dir, e) = engine();
    let car = a_car(&e);
    let day_of = |i: u64| row(car, 1 + i, T + i * DAY_MS, T + i * DAY_MS + 20 * MIN, 10.0, Inputs::SMO);
    e.db().upsert(car, &(0..60).map(day_of).collect::<Vec<_>>()).unwrap();
    let asked = |every_row: bool| {
        ROWS_MADE.set(0);
        let page = answer(&e, car, &DrivesQuery::default(), &Paging::first(3), every_row).unwrap().body;
        assert_eq!(page.items.len(), 3);
        (page.summary.count, ROWS_MADE.get())
    };
    assert_eq!(asked(true), (60, 60));
    assert_eq!(asked(false), (60, 4));
    assert_eq!(asked(false), (60, 4));
    e.db().upsert(car, &[day_of(60)]).unwrap();
    assert_eq!(asked(false), (61, 4));
}

/// A drive of `km` with the energy, the rated range and the battery percentage at both ends given.
fn used(own: Option<f64>, source: Source, km: f64, range: (f64, f64), pct: Option<(f64, f64)>) -> Drive {
    Drive {
        energy_used_kwh: own,
        source,
        start_range_km: Some(range.0),
        end_range_km: Some(range.1),
        start_soc: pct.map(|p| p.0),
        end_soc: pct.map(|p| p.1),
        ..row(1, 1, T, T + 40 * MIN, km, if source == Source::Live { Inputs::SMO } else { Inputs::NONE })
    }
}

/// [`energy_of`], the same where the rated consumption is read only when needed.
fn energy_both_ways(d: &Drive, rated: DriveRated) -> Option<f64> {
    let got = energy_of(d, rated);
    assert_eq!(RatedWhenNeeded::default().energy_of(d, || Ok(rated)).unwrap(), got, "{d:?}");
    got
}

/// A TeslaFi drive's summed power that the range used rules out gives way to the energy by the range, on every reading
/// of it; one that agrees, a short one, a live or TeslaMate one, and one with no rated consumption a car can have keep
/// their own.
#[test]
fn an_energy_the_range_rules_out_gives_way_to_it() {
    // 60 km of range at 150 Wh a km: 9 kWh (5 km of range are 1 %)
    let d = |own: Option<f64>, source: Source, used_km: f64| {
        used(own, source, 50.0, (300.0, 300.0 - used_km), Some((60.0, 60.0 - used_km / 5.0)))
    };
    let fi = Source::Teslafi;
    let rated = Some(150.0);
    for (own, source, used_km, rated, want) in [
        (Some(1.5), fi, 60.0, rated, Some(9.0)),
        (Some(25.0), fi, 60.0, rated, Some(9.0)),
        (Some(8.0), fi, 60.0, rated, Some(8.0)),
        (None, fi, 60.0, rated, Some(9.0)),
        (Some(0.1), fi, 5.0, rated, Some(0.1)),
        (Some(1.5), fi, -60.0, rated, Some(1.5)),
        (Some(1.5), fi, 60.0, None, Some(1.5)),
        (Some(1.5), fi, 60.0, Some(900.0), Some(1.5)),
        (Some(1.5), Source::Teslamate, 60.0, rated, Some(1.5)),
        (Some(1.5), Source::Live, 60.0, rated, Some(1.5)),
    ] {
        let got = energy_both_ways(&d(own, source, used_km), DriveRated { shown: rated, of_car: rated });
        assert_eq!(got, want, "{own:?} {source:?} {used_km} {rated:?}");
    }
}

/// The range rules a drive's own energy out only where it is the whole drive's: the battery percentage must confirm
/// it, with neither at the floor.
#[test]
fn a_range_the_battery_percentage_does_not_confirm_rules_nothing_out() {
    let rated = DriveRated { shown: Some(150.0), of_car: Some(150.0) };
    for (own, km, range, pct, want, what) in [
        (16.0, 100.0, (225.0, 200.0), Some((65.0, 40.0)), 16.0, "a range read only near the end"),
        (16.0, 100.0, (225.0, 200.0), Some((45.0, 40.0)), 16.0, "range and percentage read only near the end"),
        (25.0, 50.0, (300.0, 240.0), None, 25.0, "no percentage"),
        (25.0, 50.0, (300.0, 240.0), Some((60.0, 60.0)), 25.0, "a percentage that did not fall"),
        (25.0, 50.0, (300.0, 240.0), Some((61.0, 48.0)), 9.0, "a whole percent apart"),
        (9.0, 45.0, (40.0, 0.0), Some((8.0, 0.0)), 9.0, "both at 0"),
        (9.0, 45.0, (40.0, 0.0), Some((10.0, 2.0)), 9.0, "the range at 0"),
        (9.0, 45.0, (45.0, 5.0), Some((9.0, 1.0)), 9.0, "the percentage at the floor"),
        (9.0, 45.0, (50.0, 10.0), Some((10.0, 2.0)), 6.0, "both above it"),
    ] {
        let d = used(Some(own), Source::Teslafi, km, range, pct);
        assert_eq!(energy_both_ways(&d, rated), Some(want), "{what}");
    }
}

/// A consumption the owner typed estimates a drive without an energy, and never changes one that has its own.
#[test]
fn a_typed_consumption_rules_no_energy_out() {
    let d = |own: Option<f64>| used(own, Source::Teslafi, 50.0, (300.0, 240.0), Some((60.0, 48.0)));
    let typed = |of_car: Option<f64>| DriveRated { shown: Some(100.0), of_car };
    assert_eq!(energy_both_ways(&d(Some(9.0)), typed(Some(150.0))), Some(9.0));
    assert_eq!(energy_both_ways(&d(Some(25.0)), typed(Some(150.0))), Some(9.0), "at the car's own");
    assert_eq!(energy_both_ways(&d(Some(25.0)), typed(None)), Some(25.0));
    assert_eq!(energy_both_ways(&d(None), typed(Some(150.0))), Some(6.0));
}

/// What a drive's own energy is judged by is the car's imported factor, also while a typed one stands before it.
#[test]
fn a_typed_consumption_leaves_the_imported_one_to_judge_by() {
    let (_dir, e) = engine();
    let car = a_car(&e);
    let mut c = car_of(&e, car).unwrap();
    c.efficiency_wh_km = Some(150.0);
    e.db().update_car(c).unwrap();
    let read = || super::super::battery::rated_of_drives(&e, &car_of(&e, car).unwrap()).unwrap();
    assert_eq!(read(), (DriveRated { shown: Some(150.0), of_car: Some(150.0) }, Some("imported")));
    set(&e, car, "efficiency_wh_per_km_override", serde_json::json!(100.0));
    assert_eq!(read(), (DriveRated { shown: Some(100.0), of_car: Some(150.0) }, Some("owner")));
}

/// An imported drive's top speed below its average is none; a live one's is kept as it is.
#[test]
fn a_top_speed_below_the_average_is_none() {
    // 10 km in 10 minutes: 60 km/h
    let d = |top: f64, source: Source| Drive {
        speed_max_kmh: Some(top),
        source,
        ..row(1, 1, T, T + 10 * MIN, 10.0, if source == Source::Live { Inputs::SMO } else { Inputs::NONE })
    };
    assert_eq!(top_speed(&d(20.0, Source::Teslafi), 10 * MIN), None);
    assert_eq!(top_speed(&d(59.5, Source::Teslafi), 10 * MIN), Some(59.5));
    assert_eq!(top_speed(&d(90.0, Source::Teslafi), 10 * MIN), Some(90.0));
    assert_eq!(top_speed(&d(20.0, Source::Live), 10 * MIN), Some(20.0));
    assert_eq!(top_speed(&d(20.0, Source::Teslafi), 0), Some(20.0));
    // 80 m in 10 seconds: the average (29 km/h) is the false one, and a top speed of 0 is none
    let short = |top: f64, source: Source| speeds(&Drive { distance_km: Some(0.08), ..d(top, source) }, 10_000);
    assert_eq!(short(5.0, Source::Teslamate), (None, Some(5.0)));
    assert_eq!(short(0.0, Source::Teslamate), (None, None));
    assert_eq!(short(40.0, Source::Teslamate).1, Some(40.0));
    assert!(short(40.0, Source::Teslamate).0.is_some());
    assert!(short(5.0, Source::Live).0.is_some());
}
