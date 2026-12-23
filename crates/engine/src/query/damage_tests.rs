//! Answers over a damaged day of samples: they lack what is in it and nothing else, are never kept so, and come right
//! by themselves once the file is put back by hand while the server runs. Made-up drives.

#![allow(clippy::unwrap_used)]

use super::dayparts::tests::{a_car, engine};
use super::system::Sites;
use super::{Paging, Period, battery, drives, gapfill, odometer, parked, series};
use crate::Engine;
use model::{CarId, Drive, ImportSite, Sample, Source, Stream};
use std::path::{Path, PathBuf};

const DAY: u64 = 86_400_000;
const H: u64 = 3_600_000;
const MIN: u64 = 60_000;
/// 2023-11-14T00:00:00Z.
const D0: u64 = 1_700_000_000_000 / DAY * DAY;

/// A sealed day of the car's samples, as it was written.
struct DayFile {
    path: PathBuf,
    good: Vec<u8>,
    written: std::time::SystemTime,
}

impl DayFile {
    /// The file of `stream`'s day (`2023-11-14`).
    fn of(dir: &Path, e: &Engine, car: CarId, stream: impl Into<Stream>, day: &str) -> DayFile {
        e.db().settle(car, u64::MAX).unwrap();
        let folder = dir.join(format!("data/db/cars/{car}/seg/samples.{}", stream.into().dir_name()));
        let path = folder.join(format!("{day}.snap"));
        let written = std::fs::metadata(&path).unwrap().modified().unwrap();
        DayFile { good: std::fs::read(&path).unwrap(), path, written }
    }

    fn damage(&self) {
        std::fs::write(&self.path, b"not a day").unwrap();
    }

    /// Puts the good copy over the damaged one, with the time it was written at: the file is as it was before.
    fn put_back(&self) {
        std::fs::write(&self.path, &self.good).unwrap();
        std::fs::OpenOptions::new().write(true).open(&self.path).unwrap().set_modified(self.written).unwrap();
    }
}

/// A sample of `stream` every `step` in `[a, b)`, each as `f` makes it of its time.
fn put(e: &Engine, car: CarId, stream: impl Into<Stream>, (a, b): (u64, u64), step: u64, f: impl Fn(u64) -> Sample) {
    let pts: Vec<Sample> = (a..b).step_by(usize::try_from(step).unwrap()).map(f).collect();
    e.db().write_points(car, stream, a, b, &pts).unwrap();
}

fn drive(car: CarId, id: u64, source: Source, start_ms: u64, end_ms: u64) -> Drive {
    serde_json::from_value(serde_json::json!({
        "id": id, "car": car, "start_ms": start_ms, "end_ms": end_ms, "distance_km": 20.0, "source": source,
        "rules_version": timeline::RULES_VERSION,
    }))
    .unwrap()
}

#[test]
fn a_chart_shows_the_days_that_read_and_the_damaged_one_once_it_is_put_back() {
    let (dir, e) = engine();
    let car = a_car(&e);
    let end = D0 + 3 * DAY;
    put(&e, car, Source::Live, (D0, end), 10 * MIN, |t_ms| Sample { t_ms, soc: Some(50.0), ..Sample::default() });
    let day = DayFile::of(dir.path(), &e, car, Source::Live, "2023-11-15");
    day.damage();
    // (buckets of an hour, whose days are kept on disk, and of ten minutes, whose days are kept in memory)
    let chart = |a: u64, b: u64, points: u64| {
        let q = series::SeriesQuery {
            fields: vec!["soc_pct".into()],
            from_ms: Some(a),
            to_ms: Some(b),
            max_points: Some(points),
            ..series::SeriesQuery::default()
        };
        series::series(&e, car, &q, end).map(|s| s.body.values["soc_pct"].clone())
    };
    let per_day = |points: u64| -> Vec<usize> {
        let v = chart(D0, end, points).unwrap();
        v.chunks(v.len() / 3).map(|d| d.iter().flatten().count()).collect()
    };
    let level = || {
        let q = battery::LevelQuery {
            period: Period::new(Some(D0), Some(end)),
            bucket: Some("hour".into()),
            ..battery::LevelQuery::default()
        };
        let body = battery::battery_level(&e, car, &q, end).unwrap().body;
        (body.buckets.iter().filter(|b| b.soc_pct.is_some()).count(), body.buckets.len())
    };
    for _ in 0..2 {
        assert_eq!(per_day(72), [24, 0, 24]);
        assert_eq!(per_day(432), [144, 0, 144]);
        let (some, all) = level();
        assert!(some > 0 && some < all, "{some} of {all}");
    }
    // nothing but the damaged day: not an empty chart, as if the car had sent nothing
    assert!(chart(D0 + DAY, D0 + 2 * DAY, 24).is_err());
    day.put_back();
    assert_eq!(per_day(72), [24, 24, 24]);
    assert_eq!(per_day(432), [144, 144, 144]);
    let (some, all) = level();
    assert_eq!(some, all);
    assert!(chart(D0 + DAY, D0 + 2 * DAY, 24).unwrap().iter().all(Option::is_some));
}

#[test]
fn a_drive_over_midnight_gets_what_the_imports_other_day_fills() {
    let (dir, e) = engine();
    let car = a_car(&e);
    let (start, end) = (D0 + DAY - 30 * MIN, D0 + DAY + 30 * MIN);
    e.db().upsert(car, &[drive(car, 1, Source::Live, start, end)]).unwrap();
    put(&e, car, Source::Teslamate, (D0, D0 + 2 * DAY), MIN, |t_ms| Sample {
        t_ms,
        soc: Some(60.0),
        outside_temp_c: Some(12.0),
        odometer_km: Some(1000.0 + ((t_ms - D0) / MIN) as f64 / 3.0),
        ..Sample::default()
    });
    let day = DayFile::of(dir.path(), &e, car, Source::Teslamate, "2023-11-14");
    day.damage();
    let filled = || {
        let mut d = drive(car, 1, Source::Live, start, end);
        gapfill::Gaps::new(&e, car, None).unwrap().drive(&mut d).unwrap();
        (d.start_soc, d.end_soc, d.outside_temp_avg_c)
    };
    // the first odometer reading the car has: the drive's start once that is filled
    let first_km = || odometer::of(&e, car, None).unwrap().first();
    let at_start = |km: Option<f64>| km.is_some_and(|km| (km - 1470.0).abs() < 0.01);
    for _ in 0..2 {
        assert_eq!(filled(), (None, Some(60.0), Some(12.0)));
        assert!(!at_start(first_km()));
    }
    day.put_back();
    assert_eq!(filled(), (Some(60.0), Some(60.0), Some(12.0)));
    assert!(at_start(first_km()), "{:?}", first_km());
}

/// What an import fills of a drive's odometer is read once: a live write after it reads no import day again (a day
/// damaged meanwhile is not met).
#[test]
fn a_live_write_reads_no_import_day_again_for_a_drive_filled_before() {
    let (dir, e) = engine();
    let car = a_car(&e);
    let first = drive(car, 1, Source::Live, D0 + H, D0 + 2 * H);
    e.db().upsert(car, std::slice::from_ref(&first)).unwrap();
    // (20 km an hour)
    put(&e, car, Source::Teslamate, (D0, D0 + 3 * H), MIN, |t_ms| Sample {
        t_ms,
        odometer_km: Some(1000.0 + ((t_ms - D0) / MIN) as f64 / 3.0),
        ..Sample::default()
    });
    let day = DayFile::of(dir.path(), &e, car, Source::Teslamate, "2023-11-14");
    let ends = || {
        let o = odometer::of(&e, car, None).unwrap();
        (o.first().map(f64::round), o.last().map(|x| x.0.round()))
    };
    assert_eq!(ends(), (Some(1020.0), Some(1040.0)));
    let met = e.db().damage_met(car);
    day.damage();
    let mut next = drive(car, 2, Source::Live, D0 + 4 * H, D0 + 5 * H);
    (next.start_odometer_km, next.end_odometer_km) = (Some(1040.0), Some(1060.0));
    e.db().upsert(car, &[next]).unwrap();
    assert_eq!(ends(), (Some(1020.0), Some(1060.0)), "the series is made again, with what was filled");
    assert_eq!(e.db().damage_met(car), met, "the import's day was not read");
    // (one that does read the day meets it)
    let mut d = first;
    gapfill::Gaps::new(&e, car, None).unwrap().drive(&mut d).unwrap();
    assert_eq!(d.start_odometer_km, None);
    assert!(e.db().damage_met(car) > met);
}

#[test]
fn a_parked_spell_read_whole_goes_past_a_damaged_day() {
    let (dir, e) = engine();
    let car = a_car(&e);
    let spell = D0 + 2 * H;
    let drives = [(1, D0 + H, spell), (2, D0 + 2 * DAY + H, D0 + 2 * DAY + 2 * H)];
    e.db().upsert(car, &drives.map(|(id, a, b)| drive(car, id, Source::Live, a, b))).unwrap();
    // the battery is coldest on the day between
    put(&e, car, Source::Live, (D0, D0 + 3 * DAY), 10 * MIN, |t_ms| Sample {
        t_ms,
        battery_temp_c: Some(if (t_ms - D0) / DAY == 1 { 5.0 } else { 10.0 }),
        ..Sample::default()
    });
    let day = DayFile::of(dir.path(), &e, car, Source::Live, "2023-11-15");
    day.damage();
    let coldest = || {
        let per = Period::new(Some(D0), Some(D0 + 3 * DAY));
        let page = parked::parked(&e, car, &per, None, &Paging::default()).unwrap().body;
        page.items.iter().find(|s| s.start_ms == spell).unwrap().battery_min_c
    };
    for _ in 0..2 {
        assert_eq!(coldest(), Some(10.0));
    }
    day.put_back();
    assert_eq!(coldest(), Some(5.0));
}

/// Two imports with the same drive, the TeslaFi one with more positions: a damaged day of it fails no list, and the
/// import shown stays the one that was.
#[test]
fn the_import_shown_does_not_change_for_a_damaged_day() {
    let (dir, e) = engine();
    let car = a_car(&e);
    let (start, end) = (D0 + DAY / 2, D0 + DAY / 2 + H);
    let id = |source: Source| crate::importer::imported_id_of(source, car, 1);
    let (tm, tf) = (Source::Teslamate, Source::Teslafi);
    e.db().upsert(car, &[tm, tf].map(|s| drive(car, id(s), s, start, end))).unwrap();
    let at = |t_ms: u64| Sample { t_ms, speed_kmh: Some(40.0), ..Sample::default() };
    put(&e, car, tm, (start, end), 6 * MIN, at);
    put(&e, car, tf, (start, end), 3 * MIN, at);
    // a drive of another day, whose list needs to know which import shows
    let other = D0 + 4 * DAY;
    e.db().upsert(car, &[drive(car, 2, Source::Live, other + H, other + 2 * H)]).unwrap();
    put(&e, car, Source::Live, (other + H, other + 2 * H), MIN, at);
    let shown = || {
        let q = drives::DrivesQuery {
            period: Period::new(Some(other), Some(other + DAY)),
            ..drives::DrivesQuery::default()
        };
        let rows = drives::drives(&e, car, &q, &Paging::default()).unwrap().body.items;
        assert_eq!(rows.len(), 1);
        let sites = Sites::new(&e, car).unwrap();
        assert_ne!(sites.shows(ImportSite::Teslafi, start), sites.shows(ImportSite::Teslamate, start));
        if sites.shows(ImportSite::Teslafi, start) { tf } else { tm }
    };
    // new imported data on another day: the choice is worked out again
    let news = |n: u64| put(&e, car, tm, (D0 + (9 + n) * DAY, D0 + (9 + n) * DAY + H), MIN, at);
    assert_eq!(shown(), tf);
    let day = DayFile::of(dir.path(), &e, car, tf, "2023-11-14");
    day.damage();
    for n in 0..2 {
        news(n);
        assert_eq!(shown(), tf);
    }
    day.put_back();
    assert_eq!(shown(), tf);
    // damaged before it was ever worked out: neither has more on a day that reads in both, so TeslaMate's, each time,
    // until the day reads
    day.damage();
    e.db().kv().delete(super::dayparts::NS, &format!("car/{car}/import-ties")).unwrap();
    for n in 2..4 {
        news(n);
        assert_eq!(shown(), tm);
    }
    day.put_back();
    assert_eq!(shown(), tf);
}
