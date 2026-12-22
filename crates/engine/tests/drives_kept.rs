#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The drives' tracks (`/tracks`) and speed bands (`/drive-stats`) kept in memory: read again from memory while nothing
//! changed, and worked out anew once the samples they were read from, the drive, or the order its inputs win in
//! changes. Every answer is held against the one worked out with nothing kept. Made-up rows on the open sea.

use engine::query::{self, Period, drives::DriveStats, travel::Tracks};
use engine::{Engine, Options};
use model::{Car, CarId, Drive, Input, Inputs, Sample, Source, Stream};
use std::sync::Arc;

const DAY: u64 = 86_400_000;
const DAY0: u64 = 1_780_000_000_000 / DAY * DAY;
const H: u64 = 3_600_000;

fn drive(car: CarId, day: u64, inputs: Inputs) -> Drive {
    let start_ms = DAY0 + day * DAY + 8 * H;
    Drive {
        id: timeline::drive_id(car, start_ms),
        car,
        start_ms,
        end_ms: start_ms + 600_000,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: None,
        end_odometer_km: None,
        distance_km: Some(5.0),
        speed_max_kmh: Some(60.0),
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
        source: Source::Live,
        inputs,
        rules_version: timeline::RULES_VERSION,
    }
}

/// A sample every `step_s` over the ten minutes of the day's drive, at this speed.
fn samples(day: u64, step_s: u64, kmh: f64) -> Vec<Sample> {
    let start = DAY0 + day * DAY + 8 * H;
    (0..=600 / step_s)
        .map(|i| {
            let s = i * step_s;
            let lat = Some(40.0 + s as f64 * kmh / 3600.0 / 111.0);
            Sample { t_ms: start + s * 1000, lat, lon: Some(-20.0), speed_kmh: Some(kmh), ..Sample::default() }
        })
        .collect()
}

struct Kit {
    _dir: tempfile::TempDir,
    e: Engine,
    car: CarId,
}

impl Kit {
    fn new() -> Kit {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let car = db
            .create_car(Car {
                id: 0,
                name: "Made-up".into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: DAY0 - 10 * DAY,
                inputs: Default::default(),
            })
            .unwrap()
            .id;
        // (never started: only its answers are looked at, and nothing of it works on the made-up rows)
        let e = Engine::new(db, ingest::Store::new(data.join("can"), v), Options::default());
        Kit { _dir: dir, e, car }
    }

    fn write(&self, stream: impl Into<Stream>, day: u64, pts: &[Sample]) {
        let from = DAY0 + day * DAY;
        self.e.db().write_points(self.car, stream, from, from + DAY, pts).unwrap();
    }

    fn asked(&self) -> (Tracks, DriveStats) {
        let period = Period::new(Some(DAY0), Some(DAY0 + 30 * DAY));
        let tracks = query::travel::tracks(&self.e, &[self.car], &period, None).unwrap();
        let stats = query::drives::drive_stats(&self.e, self.car, &period, None, DAY0 + 30 * DAY).unwrap();
        (tracks, stats.body)
    }

    /// The answers with what is kept, the same as with nothing kept.
    fn answers(&self) -> (Tracks, DriveStats) {
        let kept = self.asked();
        assert_eq!(self.asked(), kept);
        self.e.forget_stamped_for_tests();
        assert_eq!(self.asked(), kept, "what was kept is what is worked out anew");
        for name in ["map-tracks", "drive-bands"] {
            assert_eq!(self.e.grouped_kept_for_tests(self.car, name), kept.0.drives.len(), "{name}");
        }
        kept
    }
}

#[test]
fn tracks_and_speed_bands_kept_are_made_again_once_what_they_rest_on_changes() {
    let k = Kit::new();
    k.write(Source::Live, 0, &samples(0, 1, 45.0));
    k.write(Source::Live, 1, &samples(1, 1, 55.0));
    k.e.db().upsert(k.car, &[drive(k.car, 0, Inputs::SMO), drive(k.car, 1, Inputs::BOTH)]).unwrap();
    let first = k.answers();
    assert_eq!(first.0.drives.len(), 2);
    assert!(first.0.drives.iter().all(|d| d.t_ms.len() > 100), "{:?}", first.0.drives);
    let bands = |s: &DriveStats| s.speed_bands.iter().map(|b| (b.from_kph as u64, b.seconds)).collect::<Vec<_>>();
    assert_eq!(bands(&first.1), [(40, 600), (50, 600)]);

    // the first drive's samples written again (a log read again): its track and bands follow, the other's stay
    k.write(Source::Live, 0, &samples(0, 1, 35.0));
    let second = k.answers();
    assert_eq!(bands(&second.1), [(30, 600), (50, 600)]);
    assert_ne!(second.0.drives[0], first.0.drives[0]);
    assert_eq!(second.0.drives[1], first.0.drives[1]);

    // another input's samples of the second drive's day
    k.write(Input::TeslaApi, 1, &samples(1, 10, 75.0));
    k.answers();
    // the order the inputs win in
    let version = query::fleet::car_settings(&k.e, k.car).unwrap().body.version;
    let order = ["tesla_api", "smo", "teslafi_api", "teslamate_local"];
    let body = serde_json::json!({ "version": version, "source_order": order });
    query::fleet::patch_settings(&k.e, k.car, body.as_object().unwrap()).unwrap();
    let api_first = k.answers();
    assert_ne!(bands(&api_first.1), bands(&second.1), "the API's speeds win now");

    // the drive itself, shorter now
    let mut short = drive(k.car, 0, Inputs::SMO);
    short.end_ms -= 300_000;
    k.e.db().upsert(k.car, &[short]).unwrap();
    let last = k.answers();
    assert!(last.0.drives[0].t_ms.last() < api_first.0.drives[0].t_ms.last());
}

/// The drives of finished days are read a day at a time, each day once however the period cuts it, and again only once
/// one of its drives or what they are read from changed.
#[test]
fn a_finished_days_speed_bands_are_made_once_and_serve_every_period() {
    let k = Kit::new();
    // (the newest day is ten days on: the first four are finished)
    for day in [0, 1, 2, 3, 10] {
        k.write(Source::Live, day, &samples(day, 1, 45.0 + 10.0 * day as f64));
        k.e.db().upsert(k.car, &[drive(k.car, day, Inputs::SMO)]).unwrap();
    }
    let asked = |from: u64, to: u64| {
        let period = Period::new(Some(from), Some(to));
        let stats = query::drives::drive_stats(&k.e, k.car, &period, None, DAY0 + 30 * DAY).unwrap().body;
        stats.speed_bands.iter().map(|b| (b.from_kph as u64, b.seconds)).collect::<Vec<_>>()
    };
    let all = [(40, 600), (50, 600), (60, 600), (70, 600), (140, 600)];
    assert_eq!(asked(DAY0, DAY0 + 30 * DAY), all);
    assert_eq!(k.e.day_parts_made_for_tests(), 4);
    // from inside the second day to inside the third, and from just after the second's drive began
    assert_eq!(asked(DAY0 + DAY + 7 * H, DAY0 + 2 * DAY + 9 * H), all[1..3]);
    assert_eq!(asked(DAY0 + DAY + 8 * H + 1, DAY0 + 30 * DAY), all[2..]);
    assert_eq!(k.e.day_parts_made_for_tests(), 4);

    // the first drive's samples written again: the days read as far as that (the first three) are made again
    k.write(Source::Live, 0, &samples(0, 1, 35.0));
    let last = asked(DAY0, DAY0 + 30 * DAY);
    assert_eq!(last[..2], [(30, 600), (50, 600)]);
    assert_eq!(k.e.day_parts_made_for_tests(), 7);

    // after a restart too: they are on disk
    k.e.forget_stamped_for_tests();
    assert_eq!(asked(DAY0, DAY0 + 30 * DAY), last);
    assert_eq!(k.e.day_parts_made_for_tests(), 7);
}

/// The map's tracks, read a run of drives at a time with only the part of each day around them kept decoded, are the
/// drives' own tracks, each read by itself: with holes an import fills, other inputs beside, and a drive over midnight.
#[test]
fn the_maps_tracks_are_the_drives_own_whatever_part_of_their_days_is_read() {
    let k = Kit::new();
    let mut drives = Vec::new();
    for day in 0..6 {
        let start = DAY0 + day * DAY + 8 * H;
        // the car's own data stops for 200 s in the drive; the import has the way whole, and the parked night before it
        let mut own = samples(day, 1, 45.0);
        own.retain(|s| !(start + 200_000..start + 400_000).contains(&s.t_ms));
        k.write(Source::Live, day, &own);
        let night = (0..48).map(|i| Sample {
            t_ms: start - 8 * H + i * 600_000,
            lat: Some(40.0),
            lon: Some(-20.0),
            ..Sample::default()
        });
        k.write(Source::Teslamate, day, &night.chain(samples(day, 5, 45.0)).collect::<Vec<_>>());
        // every other day the local TeslaMate too, whose battery % is looked for before the drive as well
        if day % 2 == 1 {
            let mut local = samples(day, 30, 45.0);
            for s in &mut local {
                s.soc = Some(80.0 - day as f64);
            }
            k.write(Input::TeslamateLocal, day, &local);
        }
        drives.push(drive(k.car, day, Inputs::BOTH));
    }
    // a drive from five minutes before midnight on
    let later = 15 * H + 55 * 60_000;
    let mut late = drive(k.car, 6, Inputs::SMO);
    (late.start_ms, late.end_ms) = (late.start_ms + later, late.end_ms + later);
    late.id = timeline::drive_id(k.car, late.start_ms);
    let mut own = samples(6, 1, 55.0);
    for s in &mut own {
        s.t_ms += later;
    }
    k.e.db().write_points(k.car, Source::Live, late.start_ms, late.end_ms + 1, &own).unwrap();
    drives.push(late);
    k.e.db().upsert(k.car, &drives).unwrap();

    let period = Period::new(Some(DAY0), Some(DAY0 + 30 * DAY));
    let tracks = query::travel::tracks(&k.e, &[k.car], &period, Some(200_000)).unwrap();
    assert_eq!(tracks.drives.len(), 7);
    let mut imported = 0;
    for t in &tracks.drives {
        let alone = query::drives::track(&k.e, k.car, t.drive.parse().unwrap()).unwrap().stretches.concat();
        assert!(alone.len() > 400, "{} points", alone.len());
        assert_eq!(t.t_ms, alone.iter().map(|p| p.t_ms).collect::<Vec<_>>());
        for (i, p) in alone.iter().enumerate() {
            assert!((t.lat[i] - p.lat).abs() < 1e-6 && (t.lon[i] - p.lon).abs() < 1e-6, "{p:?}");
        }
        imported += alone.iter().filter(|p| !p.imported.is_empty()).count();
    }
    assert!(imported > 0, "the import's points are in the holes");
}
