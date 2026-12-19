//! A TeslaMate import (a local catch-up's, or a backup's) and a TeslaFi import into the same car, one beginning and
//! ending while the other runs: each keeps what it imported in the car's import state and leaves the other's part as
//! stored, so the next TeslaFi month still joins on and the next TeslaMate import adds only what is new. Made-up
//! data, the open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "../../import/tests/tf/mod.rs"]
mod tf;

use engine::importer::{DbSink, Match, import_state};
use engine::query::imports::{Matches, TeslafiSettings, teslafi_run};
use engine::{Engine, Options};
use import::{AddressRow, Batch, CarReport, ImportState, PlaceRow, Sink, SinkError, Table, Target, TmCar};
use model::{CarId, Drive, Source};
use std::sync::Arc;
use tf::{Doing, Gen, VIN1, local};

/// A backup of one car: a drive with its two positions.
const DUMP: &str = "-- made-up rows\n\
COPY public.cars (id, vin, name, model, efficiency) FROM stdin;\n\
1\t5YJ3E1EA1PF000001\tMade-up Car\t3\t0.153\n\
\\.\n\
COPY public.drives (id, car_id, start_date, end_date, start_km, end_km, distance, start_position_id, end_position_id) FROM stdin;\n\
1\t1\t2022-03-01 08:00:00\t2022-03-01 08:10:00\t1000.0\t1005.0\t5.0\t1\t2\n\
\\.\n\
COPY public.positions (id, car_id, drive_id, date, latitude, longitude, odometer, battery_level) FROM stdin;\n\
1\t1\t1\t2022-03-01 08:00:00\t-30.300000\t-140.600000\t1000.0\t80\n\
2\t1\t1\t2022-03-01 08:10:00\t-30.310000\t-140.610000\t1005.0\t79\n\
\\.\n\
-- PostgreSQL database dump complete\n";

struct Kit {
    _dir: tempfile::TempDir,
    engine: Engine,
    db: db::Db,
    car: CarId,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
    let car = db
        .create_car(model::Car {
            id: 0,
            name: "Made-up Car".into(),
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
    Kit { _dir: dir, engine, db, car }
}

/// The car's sink, with `beside` run whole once the import has read the car's state and hands over its first rows.
struct Beside<'a> {
    inner: DbSink<'a>,
    beside: Option<Box<dyn FnOnce() + 'a>>,
}

impl<'a> Beside<'a> {
    fn new(mut inner: DbSink<'a>, car: CarId, beside: impl FnOnce() + 'a) -> Beside<'a> {
        inner.matches.insert(1, Match::Car(car));
        Beside { inner, beside: Some(Box::new(beside)) }
    }
}

impl Sink for Beside<'_> {
    fn car(&mut self, car: &TmCar) -> Result<Option<Target>, SinkError> {
        self.inner.car(car)
    }
    fn batch(&mut self, car: CarId, batch: Batch) -> Result<(), SinkError> {
        if let Some(f) = self.beside.take() {
            f();
        }
        self.inner.batch(car, batch)
    }
    fn places(&mut self, rows: Vec<PlaceRow>) -> Result<(), SinkError> {
        self.inner.places(rows)
    }
    fn addresses(&mut self, rows: Vec<AddressRow>) -> Result<(), SinkError> {
        self.inner.addresses(rows)
    }
    fn car_done(&mut self, report: CarReport, state: Option<ImportState>) -> Result<(), SinkError> {
        assert!(self.beside.is_none(), "the other import never ran beside this one");
        self.inner.car_done(report, state)
    }
    fn time_zone(&mut self, car: CarId) -> Option<String> {
        self.inner.time_zone(car)
    }
}

fn teslamate(sink: &mut dyn Sink) {
    import::import(|| Ok(DUMP.as_bytes()), sink, &import::Options::default()).unwrap();
}

fn teslafi(k: &Kit, csv: &str) {
    let mut m = Matches::default();
    m.to.insert(1, Some(k.car));
    teslafi_run(&k.engine, csv.as_bytes(), &m, &TeslafiSettings::default()).unwrap();
}

/// March and April: a drive over the month's end, and another software version from April on.
fn months() -> (String, String) {
    let mut g = Gen::new(VIN1);
    g.poll(local("2023-03-31 23:00:00"), Doing::Parked);
    for m in 50..60 {
        g.poll(local(&format!("2023-03-31 23:{m}:00")), Doing::Drive(30.0));
    }
    let march = g.take_csv();
    g.version = "2023.6.9 9f3e2d1b".into();
    for m in 0..10 {
        g.poll(local(&format!("2023-04-01 00:{m:02}:00")), Doing::Drive(30.0));
    }
    g.poll(local("2023-04-01 00:15:00"), Doing::Parked);
    (march, g.take_csv())
}

/// April imported after both: one drive over the month's end, the update between the two files listed, and the
/// TeslaMate marks still there.
fn april_joins_on(k: &Kit, april: &str) {
    let s = import_state(&k.db, k.car).unwrap().unwrap();
    assert_eq!(s.teslafi.as_ref().map(|t| t.pieces.len()), Some(1), "March is no longer remembered");
    assert_eq!(s.tables.get(&Table::Drives).map(|m| m.high_id), Some(1), "the TeslaMate marks are gone");
    teslafi(k, april);
    let q = db::Query::default().limit(100);
    let drives = k.db.list::<Drive>(k.car, &q).unwrap().items;
    let n = drives.iter().filter(|d| d.source == Source::Teslafi).count();
    assert_eq!(n, 1, "the drive over the month's end is in two: {drives:?}");
    let updates = k.db.list::<db::UpdateRow>(k.car, &q).unwrap().items;
    assert_eq!(updates.len(), 1, "the update between the files is missing");
    let s = import_state(&k.db, k.car).unwrap().unwrap();
    assert_eq!(s.teslafi.map(|t| t.pieces.len()), Some(2));
    assert_eq!(s.tables.get(&Table::Drives).map(|m| m.high_id), Some(1));
}

#[test]
fn a_teslafi_import_inside_a_teslamate_one_is_remembered() {
    let k = kit();
    let (march, april) = months();
    teslamate(&mut Beside::new(DbSink::new(&k.engine), k.car, || teslafi(&k, &march)));
    april_joins_on(&k, &april);
}

#[test]
fn a_teslamate_import_inside_a_teslafi_one_is_remembered() {
    let k = kit();
    let (march, april) = months();
    let inside = || {
        let mut sink = DbSink::new(&k.engine);
        sink.matches.insert(1, Match::Car(k.car));
        teslamate(&mut sink);
    };
    let mut sink = Beside::new(DbSink::teslafi(&k.engine), k.car, inside);
    import::teslafi::import(march.as_bytes(), &mut sink, &import::teslafi::Options::default()).unwrap();
    april_joins_on(&k, &april);
}
