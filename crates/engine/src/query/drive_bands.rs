//! The speed bands of `/cars/{car}/drive-stats`: the time a period's drives spent at each speed.
//!
//! The drives of a finished UTC day (nothing they are read from is written any more as the car goes on:
//! [`DriveStamps::finished`]) are worked out together, a day at a time in the process's places, and kept as one part
//! ([`super::dayparts`]), on disk too, so a restart leaves them. A part has every shown drive that starts that day,
//! whatever the period and the places left out, so it serves every period. The drives of the newest days are read, and
//! kept in memory, one by one ([`super::drives::stat_bands_kept`]).

use super::QResult;
use super::dayparts::{self, DAY, DriveStamps, Keep};
use super::drives::{Bands, GAP_MS, STAT_BAND_KPH, column_bands, each, read_by_an_api, stat_bands, stat_bands_kept};
use super::system::Shown;
use crate::Engine;
use model::{CarId, Drive, Source};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The name the days' bands are kept under.
const DAYS: &str = "drive-bands-day";

/// The make-up of a day's bands: a change to how a drive's speeds are read or counted takes a new number (2: without
/// the speeds that can't be right).
const RULES: u32 = 2;

/// The bands (`(number, ms)`) of each shown drive that starts on a UTC day, by its id.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct DayBands(Vec<(u64, Vec<(u64, u64)>)>);

impl DayBands {
    fn of(&self, drive: u64) -> Option<&[(u64, u64)]> {
        self.0.iter().find(|(id, _)| *id == drive).map(|(_, bands)| bands.as_slice())
    }
}

fn day_of(t_ms: u64) -> u64 {
    t_ms / DAY * DAY
}

/// A key of what a day's bands rest on besides its drives and their files: how they are made ([`RULES`]), the rules the
/// drives' seconds are made by, the bands' width, and how long a reading counts (SMO's, an API's).
fn made_with(rules: u32, timeline_rules: u32, width_kph: f64, gap_ms: u64, api_hold_ms: u64) -> u64 {
    dayparts::key_of(&[&DAYS, &rules, &timeline_rules, &width_kph, &gap_ms, &api_hold_ms])
}

/// The time spent in each band by the drives of `[a, b)` that count. `rows`: every shown drive that starts in it, and
/// whether it counts. `by_day`: finished days a day at a time (else each drive by itself).
pub(super) fn of_period(
    e: &Engine,
    car: CarId,
    (a, b): (u64, u64),
    shown: &Shown,
    rows: &[(Drive, bool)],
    by_day: bool,
) -> QResult<Bands> {
    let mut bands = Bands::new();
    if !rows.iter().any(|(_, counts)| *counts) {
        return Ok(bands);
    }
    let stamps = DriveStamps::of(e, car);
    let days = match &stamps {
        Some(stamps) if by_day => match finished_days(e, car, (a, b), shown, rows, stamps) {
            Ok(days) => days,
            // (it may be of a drive that does not count: each is then read, or fails, by itself)
            Err(_) => super::decoding::go_on().map(|()| BTreeMap::new())?,
        },
        _ => BTreeMap::new(),
    };
    for (d, _) in rows.iter().filter(|(_, counts)| *counts) {
        // (a drive at a time: a cancelled query ends here)
        super::decoding::go_on()?;
        let kept;
        let of = match days.get(&day_of(d.start_ms)).and_then(|day| day.of(d.id)) {
            Some(of) => of,
            None => {
                kept = stat_bands_kept(e, car, d, stamps.as_ref())?;
                kept.as_slice()
            }
        };
        for &(band, ms) in of {
            *bands.entry(band).or_default() += ms;
        }
    }
    Ok(bands)
}

/// The bands of each finished day a drive that counts starts on. Fails when one of them cannot be read.
fn finished_days(
    e: &Engine,
    car: CarId,
    (a, b): (u64, u64),
    shown: &Shown,
    rows: &[(Drive, bool)],
    stamps: &DriveStamps,
) -> QResult<BTreeMap<u64, Arc<DayBands>>> {
    let whole = |day: u64| day >= a && day.saturating_add(DAY) <= b;
    let counted: BTreeSet<u64> = rows.iter().filter(|(_, counts)| *counts).map(|(d, _)| day_of(d.start_ms)).collect();
    let mut days: BTreeMap<u64, Vec<Drive>> = BTreeMap::new();
    for day in counted.into_iter().filter(|day| stamps.finished(day.saturating_add(DAY))) {
        let drives = days.entry(day).or_default();
        // (a day the period cuts: the drives outside it too)
        if !whole(day) {
            each::<Drive>(e, car, day, day.saturating_add(DAY), None, shown, false, |d| {
                drives.push(d);
                Ok(true)
            })?;
        }
    }
    for (d, _) in rows {
        let day = day_of(d.start_ms);
        if whole(day)
            && let Some(drives) = days.get_mut(&day)
        {
            drives.push(d.clone());
        }
    }
    // (a drive that goes on into the newest days)
    days.retain(|_, drives| drives.iter().all(|d| stamps.finished(d.end_ms)));
    let also = made_with(RULES, timeline::RULES_VERSION, STAT_BAND_KPH, GAP_MS, e.options().params.api_max_hold_ms);
    let want: Vec<(u64, u64)> = days
        .iter()
        .map(|(&day, drives)| {
            let of: Vec<(u64, u64)> = drives.iter().map(|d| (d.id, stamps.stamp(d, also))).collect();
            (day, dayparts::key_of(&[&of]))
        })
        .collect();
    let holds = || stamps.holds(e, car);
    let parts = dayparts::parts(
        e,
        car,
        DAYS,
        Keep::StoredWhile { holds: &holds, old: None },
        &want,
        || Ok(()),
        // (the drives the stamp was made of, never those the db has by now)
        |(), day| day_bands(e, car, days.get(&day).map(Vec::as_slice).unwrap_or_default()),
    )?;
    Ok(days.into_keys().zip(parts).collect())
}

/// The bands of a day's `drives`: those of SMO or an import alone cut from one reading of each source's speeds, those
/// an API read each by itself.
fn day_bands(e: &Engine, car: CarId, drives: &[Drive]) -> QResult<DayBands> {
    let mut speeds: Vec<(Source, db::Fields)> = Vec::new();
    let mut out = Vec::with_capacity(drives.len());
    for d in drives {
        super::decoding::go_on()?;
        if read_by_an_api(d) {
            out.push((d.id, stat_bands(e, car, d)?));
            continue;
        }
        if !speeds.iter().any(|(source, _)| *source == d.source) {
            let (mut from, mut to) = (d.start_ms, d.end_ms.max(d.start_ms));
            for o in drives.iter().filter(|o| o.source == d.source && !read_by_an_api(o)) {
                (from, to) = (from.min(o.start_ms), to.max(o.end_ms));
            }
            speeds.push((d.source, e.fields_read(car, d.source, from, to + 1, &["speed_kmh"])?));
        }
        let of = speeds.iter().find(|(source, _)| *source == d.source);
        out.push((d.id, of.map(|(_, f)| column_bands(e, d, f)).unwrap_or_default()));
    }
    Ok(DayBands(out))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::dayparts::tests::{a_car, engine, until};
    use super::super::{Paging, Period, decoding, drives, fleet, system};
    use super::*;
    use model::{Input, Inputs, Position, Sample, State, Stream};
    use std::sync::atomic::{AtomicBool, Ordering};

    const D0: u64 = 1_780_000_000_000 / DAY * DAY;
    const H: u64 = 3_600_000;
    const MIN: u64 = 60_000;

    /// The finished days of [`history`] with drives.
    const FINISHED: u64 = 5;

    /// A made-up drive on the open sea.
    fn drive(car: CarId, start_ms: u64, min: u64, source: Source, inputs: Inputs) -> Drive {
        let at = |t_ms: u64, lat: f64| Some(Position { t_ms, lat, lon: -20.0, ..Position::default() });
        Drive {
            id: timeline::drive_id(car, start_ms),
            car,
            start_ms,
            end_ms: start_ms + min * MIN,
            start: at(start_ms, 40.0),
            end: at(start_ms + min * MIN, 40.1),
            start_place: None,
            end_place: None,
            start_address: None,
            end_address: None,
            start_odometer_km: None,
            end_odometer_km: None,
            distance_km: Some(5.0),
            speed_max_kmh: Some(90.0),
            power_max_kw: None,
            power_min_kw: None,
            energy_used_kwh: Some(1.0),
            start_soc: None,
            end_soc: None,
            start_range_km: None,
            end_range_km: None,
            outside_temp_avg_c: None,
            inside_temp_avg_c: None,
            ascent_m: None,
            descent_m: None,
            source,
            inputs,
            rules_version: timeline::RULES_VERSION,
        }
    }

    /// Samples of `d`'s time, one every `step_s`, at speeds from `kmh` up to 40 km/h more.
    fn write(e: &Engine, d: &Drive, stream: impl Into<Stream>, step_s: u64, kmh: f64) {
        let pts: Vec<Sample> = (d.start_ms..=d.end_ms)
            .step_by(usize::try_from(step_s * 1000).unwrap())
            .enumerate()
            .map(|(i, t_ms)| Sample { t_ms, speed_kmh: Some(kmh + (i % 9) as f64 * 5.0), ..Sample::default() })
            .collect();
        e.db().write_points(d.car, stream, d.start_ms, d.end_ms + 1000, &pts).unwrap();
    }

    /// Eleven drives: SMO's (one over midnight), two imports', one read by SMO and the Tesla API and one by the API
    /// alone, on five finished days, then two of the newest days.
    fn history(e: &Engine, car: CarId) {
        let smo = |at: u64, kmh: f64| {
            let d = drive(car, D0 + at, 10, Source::Live, Inputs::SMO);
            write(e, &d, Input::Smo, 1, kmh);
            d
        };
        let import = |at: u64, source: Source, kmh: f64| {
            let d = drive(car, D0 + at, 20, source, Inputs::NONE);
            write(e, &d, source, 5, kmh);
            d
        };
        let mut rows = vec![
            smo(8 * H, 20.0),
            smo(9 * H, 70.0),
            import(20 * H, Source::Teslamate, 50.0),
            import(DAY + 10 * H, Source::Teslamate, 30.0),
            import(DAY + 12 * H, Source::Teslafi, 100.0),
            smo(2 * DAY + 7 * H, 35.0),
            smo(3 * DAY - 5 * MIN, 15.0),
            smo(11 * DAY + 9 * H, 45.0),
            smo(12 * DAY + 9 * H, 55.0),
        ];
        let both = drive(car, D0 + 3 * DAY + 8 * H, 10, Source::Live, Inputs::BOTH);
        write(e, &both, Input::Smo, 1, 60.0);
        // (SMO lost two minutes of it)
        e.db().write_points::<Sample>(car, Input::Smo, both.start_ms + 2 * MIN, both.start_ms + 4 * MIN, &[]).unwrap();
        write(e, &both, Input::TeslaApi, 10, 110.0);
        let api = drive(car, D0 + 4 * DAY + 8 * H, 10, Source::Live, Inputs::TESLA_API);
        write(e, &api, Input::TeslaApi, 30, 25.0);
        rows.extend([both, api]);
        e.db().upsert(car, &rows).unwrap();
    }

    fn ask(e: &Engine, car: CarId, (from, to): (u64, u64), exclude: Option<&str>, by_day: bool) -> String {
        let period = Period::new(Some(from), Some(to));
        serde_json::to_string(&drives::stats(e, car, &period, exclude, D0 + 30 * DAY, by_day).unwrap()).unwrap()
    }

    const ALL: (u64, u64) = (D0, D0 + 30 * DAY);

    /// The answer over the whole history, the same as with each drive read by itself, and how many days were made for
    /// it. After a restart no finished day is made again.
    fn all(e: &Engine, car: CarId) -> (String, u64) {
        let before = dayparts::made(e);
        let by_day = ask(e, car, ALL, None, true);
        let made = dayparts::made(e) - before;
        e.forget_stamped();
        assert_eq!(by_day, ask(e, car, ALL, None, false));
        e.forget_stamped();
        let before = dayparts::made(e);
        assert_eq!(ask(e, car, ALL, None, true), by_day);
        assert_eq!(dayparts::made(e), before, "a day kept was made again");
        (by_day, made)
    }

    #[test]
    fn the_days_give_what_each_drive_by_itself_gives() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        history(&e, car);
        let place = model::Place {
            id: 0,
            name: "Made-up Buoy".into(),
            kind: model::PlaceKind::Other,
            lat: 40.0,
            lon: -20.0,
            radius_m: 100.0,
            price: None,
        };
        // (one drive starts elsewhere: the only one left when the place is left out)
        let mut away = drive(car, D0 + 9 * H, 10, Source::Live, Inputs::SMO);
        away.start = away.end.clone();
        e.db().upsert(car, &[away]).unwrap();
        let place = format!("p{}", e.db().add_place(place).unwrap().id);
        let asks = [
            (ALL, None, 11),
            (ALL, Some(place.as_str()), 1),
            // from between two drives of a day to before one over midnight, and to inside it
            ((D0 + 8 * H + 30 * MIN, D0 + 3 * DAY - 6 * MIN), None, 5),
            ((D0 + 8 * H + 30 * MIN, D0 + 3 * DAY - 4 * MIN), None, 6),
            ((D0 + 8 * H + 30 * MIN, D0 + 3 * DAY - 4 * MIN), Some(place.as_str()), 1),
            // from inside a drive, whose start is before it
            ((D0 + 3 * DAY - MIN, D0 + 12 * DAY), None, 3),
        ];
        let orders = [
            ["smo", "tesla_api", "teslafi_api", "teslamate_local"],
            ["tesla_api", "smo", "teslafi_api", "teslamate_local"],
            ["teslamate_local", "teslafi_api", "tesla_api", "smo"],
        ];
        let mut answers = BTreeSet::new();
        for order in orders {
            let version = fleet::car_settings(&e, car).unwrap().body.version;
            let body = serde_json::json!({ "version": version, "source_order": order });
            fleet::patch_settings(&e, car, body.as_object().unwrap()).unwrap();
            for (period, exclude, count) in asks {
                let before = dayparts::made(&e);
                let by_day = ask(&e, car, period, exclude, true);
                let kept = ask(&e, car, period, exclude, true);
                assert_eq!(kept, by_day, "{order:?} {period:?} {exclude:?}");
                if period == ALL && exclude.is_none() {
                    assert_eq!(dayparts::made(&e) - before, FINISHED, "{order:?}: each finished day once");
                } else {
                    assert_eq!(dayparts::made(&e), before, "{order:?} {period:?}: a day serves every period");
                }
                let json: serde_json::Value = serde_json::from_str(&by_day).unwrap();
                assert_eq!(json["count"], count, "{period:?} {exclude:?}");
                assert_eq!(by_day, ask(&e, car, period, exclude, false), "{order:?} {period:?} {exclude:?}");
                if period == ALL && exclude.is_none() {
                    answers.insert(by_day);
                }
            }
        }
        assert!(answers.len() > 1, "the order of the inputs changes nothing here");
    }

    #[test]
    fn a_changed_day_is_made_again_and_changes_the_answer() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        history(&e, car);
        let (first, made) = all(&e, car);
        assert_eq!(made, FINISHED);
        assert_eq!(all(&e, car), (first.clone(), 0));

        // a sample of the fourth day: the days whose drives are read as far as that, not the first one
        let at = D0 + 3 * DAY + 8 * H + 3 * MIN;
        let sample = Sample { t_ms: at, speed_kmh: Some(180.0), ..Sample::default() };
        e.db().write_points(car, Input::Smo, at, at + 1000, &[sample]).unwrap();
        let (second, made) = all(&e, car);
        assert_ne!(second, first);
        assert_eq!(made, FINISHED - 1);

        // a second of the API's left out: no file changes
        let out = D0 + 4 * DAY + 8 * H + 5 * MIN;
        crate::records::put(e.db(), crate::records::NS, &format!("car/{car}/stream_out"), &vec![(out, out)]).unwrap();
        crate::lock(&e.inner.stream_out).remove(&car);
        let (third, made) = all(&e, car);
        assert_ne!(third, second);
        assert!(made > 0);

        // a drive of a finished day, shorter now
        let short = drive(car, D0 + 8 * H, 5, Source::Live, Inputs::SMO);
        e.db().upsert(car, &[short]).unwrap();
        let (fourth, made) = all(&e, car);
        assert_ne!(fourth, third);
        assert_eq!(made, 1);
    }

    #[test]
    fn an_overlap_choice_changes_its_day_alone() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        history(&e, car);
        // the sixth day: the same drive logged live and in an import
        let day = D0 + 5 * DAY;
        let live = drive(car, day + 10 * H + 2 * MIN, 10, Source::Live, Inputs::SMO);
        write(&e, &live, Input::Smo, 1, 30.0);
        let import = drive(car, day + 10 * H, 12, Source::Teslamate, Inputs::NONE);
        write(&e, &import, Source::Teslamate, 5, 80.0);
        let span = model::StateSpan {
            car,
            state: State::Online,
            start_ms: day + 9 * H,
            end_ms: day + 12 * H,
            buses: Vec::new(),
            source: Source::Live,
            inputs: Inputs::SMO,
        };
        e.db().upsert(car, &[db::StateRow { id: 1, span }]).unwrap();
        e.db().upsert(car, &[live, import]).unwrap();
        let (live, made) = all(&e, car);
        assert_eq!(made, FINISHED + 1);
        let overlaps = system::overlaps(&e, car, &Paging::default()).unwrap().body.items;
        let id = overlaps.iter().find(|o| o.kind == "live").unwrap().id.clone();
        system::set_overlap(&e, car, &id, "import:teslamate", None).unwrap();
        let (imported, made) = all(&e, car);
        assert_ne!(imported, live);
        assert_eq!(made, 1);
        system::set_overlap(&e, car, &id, "live", None).unwrap();
        assert_eq!(all(&e, car).0, live);
    }

    /// Each number the bands are made with is in the key they are kept by.
    #[test]
    fn each_number_of_the_stamp_counts() {
        let key = made_with(1, 13, 10.0, 10_000, 150_000);
        let others = [
            made_with(2, 13, 10.0, 10_000, 150_000),
            made_with(1, 14, 10.0, 10_000, 150_000),
            made_with(1, 13, 5.0, 10_000, 150_000),
            made_with(1, 13, 10.0, 20_000, 150_000),
            made_with(1, 13, 10.0, 10_000, 60_000),
        ];
        assert!(others.iter().all(|o| *o != key));
    }

    /// The days kept on disk outlive the program: one that counts an API's readings for less long makes them again.
    #[test]
    fn an_engine_with_another_hold_time_makes_the_days_again() {
        let (dir, e) = engine();
        let car = a_car(&e);
        history(&e, car);
        let (first, _) = all(&e, car);
        let data = dir.path().join("data");
        let vault = Arc::new(vault::Vault::open(&data, &dir.path().join("keys")).unwrap());
        let params = timeline::Params { api_max_hold_ms: 1000, ..timeline::Params::default() };
        let opts = crate::Options { params, ..crate::Options::default() };
        let db = e.db().clone();
        drop(e);
        let e = Engine::new(db, ingest::Store::new(data.join("can"), vault), opts);
        let (second, made) = all(&e, car);
        assert_eq!(made, FINISHED);
        assert_ne!(second, first, "the API's readings half a minute apart count no more");
    }

    #[test]
    fn a_cancelled_answer_ends_before_its_next_day() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        history(&e, car);
        let period = Period::new(Some(ALL.0), Some(ALL.1));
        let flag = Arc::new(AtomicBool::new(false));
        dayparts::hold(&e, true);
        std::thread::scope(|s| {
            let asked = s.spawn(|| {
                decoding::with_cancel(flag.clone(), || {
                    drives::stats(&e, car, &period, None, D0 + 30 * DAY, true).is_err()
                })
            });
            until(|| dayparts::held_now(&e) > 0);
            flag.store(true, Ordering::SeqCst);
            assert!(asked.join().unwrap(), "a cancelled answer went on");
        });
        assert_eq!(dayparts::made(&e), 0);
        assert_eq!(e.db().kv().keys(dayparts::NS).unwrap(), Vec::<String>::new());
        assert_eq!(e.grouped_kept_for_tests(car, "drive-bands"), 0, "no drive was read by itself either");
        dayparts::hold(&e, false);
        assert_eq!(all(&e, car).1, FINISHED);
    }

    /// A day's file that cannot be read fails only an answer that needs it, as with each drive read by itself.
    #[test]
    fn a_damaged_day_fails_only_the_periods_that_need_it() {
        let (dir, e) = engine();
        let car = a_car(&e);
        history(&e, car);
        e.db().settle(car, u64::MAX).unwrap();
        let series = dir.path().join(format!("data/db/cars/{car}/seg/samples.teslamate"));
        for file in std::fs::read_dir(series).unwrap() {
            let file = std::fs::OpenOptions::new().write(true).open(file.unwrap().path()).unwrap();
            let len = file.metadata().unwrap().len();
            file.set_len(len / 2).unwrap();
        }
        // the first day's drives before its import's
        let morning = (D0, D0 + 12 * H);
        assert_eq!(ask(&e, car, morning, None, true), ask(&e, car, morning, None, false));
        assert_eq!(dayparts::made(&e), 1, "the day was not tried as one part");
        for by_day in [true, false] {
            let period = Period::new(Some(D0), Some(D0 + DAY));
            assert!(drives::stats(&e, car, &period, None, D0 + 30 * DAY, by_day).is_err());
        }
    }
}
