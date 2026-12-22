//! The local TeslaMate database catch-up stored as a TeslaMate import: the dump [`tmlocal::catchup::dump`] wrote
//! (pg_dump-style `COPY` blocks, sealed) goes through the same import as TeslaMate's own backup ([`DbSink`]), so its
//! rows are [`model::Source::Teslamate`] (origin `import:teslamate`) with the same ids as a backup's, and each car's
//! [`import::ImportState`] makes the next catch-up (or a later backup) add only what is new. Only the matched cars
//! take rows; every other car of the dump is left out, never made.

use crate::importer::{self, DbSink, Match};
use crate::records::{self, NS};
use crate::{Engine, Error, Result, rehome};
use import::{AddressRow, Batch, CarReport, ImportState, PlaceRow, SeenCost, SinkError, Table, Target, TmCar};
use model::CarId;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use tmlocal::catchup::Counts;

/// Leaves out every TeslaMate car that isn't matched; the rest goes to [`DbSink`].
struct Matched<'a> {
    db: &'a db::Db,
    inner: DbSink<'a>,
    counts: Counts,
}

impl import::Sink for Matched<'_> {
    fn car(&mut self, car: &TmCar) -> Result<Option<Target>, SinkError> {
        if !self.inner.matches.contains_key(&car.tm_id) {
            return Ok(None);
        }
        // (the dump has zeros for the VIN's serial: taken for a whole VIN, it would mark the car as another than the
        // one of its real VIN, and a later backup of it would not be matched to it. The admin said which car it is)
        let car = TmCar { full_vin: None, ..car.clone() };
        let target = self.inner.car(&car)?;
        if let (Some(t), Some(v)) = (&target, &car.vin) {
            drop_made_up_tag(self.db, t.car, &v.vin_prefix).map_err(|e| SinkError::from(e.to_string()))?;
        }
        Ok(target)
    }

    fn batch(&mut self, car: CarId, batch: Batch) -> Result<(), SinkError> {
        self.inner.batch(car, batch)
    }

    fn places(&mut self, rows: Vec<PlaceRow>) -> Result<(), SinkError> {
        self.inner.places(rows)
    }

    fn addresses(&mut self, rows: Vec<AddressRow>) -> Result<(), SinkError> {
        self.inner.addresses(rows)
    }

    fn car_done(&mut self, report: CarReport, state: Option<ImportState>) -> Result<(), SinkError> {
        if report.car.is_some() {
            self.counts.drives += report.table(Table::Drives).imported;
            self.counts.charges += report.table(Table::ChargingProcesses).imported;
            self.counts.positions += report.table(Table::Positions).imported;
        }
        self.inner.car_done(report, state)
    }

    fn charge_costs(&mut self, rows: Vec<SeenCost>) -> Result<(), SinkError> {
        self.inner.charge_costs(rows)
    }

    fn time_zone(&mut self, car: CarId) -> Option<String> {
        self.inner.time_zone(car)
    }
}

/// Takes the tag of a made-up whole VIN (`prefix` and a serial of zeros, which earlier catch-ups took for the car's)
/// off `car`; its other tags stay. Whether it had it.
fn drop_made_up_tag(db: &db::Db, car: CarId, prefix: &str) -> Result<bool> {
    let mut tags = rehome::vin_tags(db, car)?;
    if tags.is_empty() || !tags.remove(&rehome::vin_tag(db, &import::FullVin::new(&format!("{prefix}000000")))) {
        return Ok(false);
    }
    let key = format!("car/{car}/vin_tags");
    if tags.is_empty() {
        db.kv().delete(NS, &key)?;
    } else {
        records::put(db, NS, &key, &tags)?;
    }
    Ok(true)
}

impl Engine {
    /// Repairs what the catch-ups of earlier versions stored: the tag of a made-up whole VIN (a serial of zeros) goes
    /// from every car that has one, so an import of the car's real VIN finds it again. Run at each start (a few small
    /// reads per car; nothing is written once done); a catch-up does the same for its own cars. How many had one.
    pub fn drop_made_up_vin_tags(&self) -> Result<usize> {
        let Some(_writer) = self.writer() else { return Err(Error::Other(crate::STOPPED_HERE.into())) };
        let db = &self.inner.db;
        let mut n = 0;
        for c in rehome::all_cars(db)? {
            if let Some(v) = &c.vin
                && drop_made_up_tag(db, c.id, &v.vin_prefix)?
            {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Repairs what the catch-ups of earlier versions stored: a car's TeslaMate charges that came with a cost and no
    /// currency get it in the one the car's others have, as an import of the car was told it (a catch-up does the same
    /// for its own cars; this is for a server whose local TeslaMate is off since). Run at each start, by a caller that
    /// holds a writer; nothing is written once done. How many got theirs.
    pub fn price_caught_up_charges(&self) -> Result<u64> {
        let price = |car: CarId| -> Result<u64> {
            let x = importer::without_currency(self, car)?;
            match x.known.filter(|_| x.charges > 0) {
                Some(currency) => importer::price_teslamate_charges(self, car, &currency),
                None => Ok(0),
            }
        };
        let mut n = 0;
        for c in rehome::all_cars(&self.inner.db)? {
            self.stop_point()?;
            match price(c.id) {
                Ok(got) => n += got,
                Err(x) if self.is_stopping() => return Err(x),
                // (the other cars all the same; the next start looks at this one again)
                Err(x) => tracing::warn!(car = c.id, "the costs of its TeslaMate charges: {x}"),
            }
        }
        Ok(n)
    }

    /// The currency of the costs of the matched cars' TeslaMate (it keeps none), as an import of theirs was told it:
    /// none when no import was, or two cars' were told different ones (a cost then stays with its charge, not shown).
    /// With one known, the charges earlier catch-ups brought without their cost get it.
    fn teslamate_currency(&self, cars: &[(i64, CarId)]) -> Result<Option<String>> {
        let (mut told, mut waiting) = (BTreeSet::new(), Vec::new());
        for car in cars.iter().map(|&(_, car)| car).collect::<BTreeSet<_>>() {
            let x = importer::without_currency(self, car)?;
            told.extend(x.known);
            if x.charges > 0 {
                waiting.push(car);
            }
        }
        let mut told = told.into_iter();
        let (Some(currency), None) = (told.next(), told.next()) else { return Ok(None) };
        for car in waiting {
            importer::price_teslamate_charges(self, car, &currency)?;
        }
        Ok(Some(currency))
    }

    /// Stores a local TeslaMate catch-up dump for the matched cars (`(TeslaMate car id, car here)`), as a TeslaMate
    /// import: what earlier catch-ups or backups took is passed over. The file is sealed with this server's vault
    /// ([`tmlocal::catchup::open_dump`]); a plain one is refused. Blocking (reads the file twice and writes the
    /// db): call it off the async threads. A car matched to no car here is not in `cars` and is left out.
    ///
    /// It writes the db by itself, on a thread the engine's stop does not end: none starts once the engine is stopping
    /// (an error, [`crate::STOPPED_HERE`]), and a stop waits for one under way ([`Engine::stop_writers`]), which ends
    /// before its next batch of rows. A catch-up cut there is done again from its cursor, which only moves once it
    /// was stored, each row stored under its own id (none twice).
    pub fn teslamate_local_catch_up(&self, dump: &Path, cars: &[(i64, CarId)]) -> Result<Counts> {
        if cars.is_empty() {
            return Ok(Counts::default());
        }
        let Some(_writer) = self.writer() else { return Err(Error::Other(crate::STOPPED_HERE.into())) };
        // (never beside the repair of TeslaFi times an older server read as UTC: a car's import state read at the
        // dump's start and written back at its end would put back the stretches as they were before it. With a car's
        // repair stored the catch-up is refused whole, its cursor not moved: the next one, once the repair is done,
        // takes the same rows)
        let _times = self.teslafi_utc_wait();
        if cars.iter().any(|&(_, c)| self.teslafi_utc_pending(c)) {
            return Err(Error::Other(crate::import_rezone::TESLAFI_UTC_BUSY.into()));
        }
        let mut sink = Matched { db: &self.inner.db, inner: DbSink::new(self), counts: Counts::default() };
        sink.inner.matches = cars.iter().map(|&(tm, car)| (tm, Match::Car(car))).collect::<HashMap<_, _>>();
        sink.inner.stop = Some(self.inner.stopping.clone());
        // (costs that can't be read hold up no catch-up: the rows come in, and a later one gives them their cost)
        sink.inner.currency = match self.teslamate_currency(cars) {
            Ok(currency) => currency,
            Err(x) if self.is_stopping() => return Err(x),
            Err(x) => {
                tracing::warn!("local TeslaMate catch-up: the currency of its costs: {x}");
                None
            }
        };
        let vault = self.store().vault();
        let r = import::import(|| tmlocal::catchup::open_dump(vault, dump), &mut sink, &import::Options::default());
        sink.inner.finish();
        match r {
            Ok(_) => Ok(sink.counts),
            Err(import::Error::Io(e)) => Err(Error::Io(e)),
            Err(e) => Err(Error::Io(std::io::Error::other(format!("local TeslaMate catch-up: {e}")))),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    /// [`DUMP`] as a catch-up writes it: sealed.
    fn sealed_dump(e: &Engine, path: &Path) {
        e.store().vault().write_file(path, tmlocal::catchup::DUMP_LABEL, DUMP.as_bytes()).unwrap();
    }

    /// A catch-up file of one car: its row, a closed drive with its two positions.
    const DUMP: &str = "-- Sentry Mate catch-up (made-up rows)\n\
COPY public.cars (id, vin, name, model, efficiency) FROM stdin;\n\
1\t5YJ3E1EA0KF000000\tMade-up Car\t3\t0.153\n\
2\t7SAYGDEE0PF000000\tOther Car\tY\t0.160\n\
\\.\n\
COPY public.drives (id, car_id, start_date, end_date, start_km, end_km, distance, start_position_id, end_position_id) FROM stdin;\n\
1\t1\t2024-03-01 08:00:00\t2024-03-01 08:10:00\t1000.0\t1005.0\t5.0\t1\t2\n\
2\t2\t2024-03-01 09:00:00\t2024-03-01 09:10:00\t50.0\t52.0\t2.0\t3\t3\n\
\\.\n\
COPY public.positions (id, car_id, drive_id, date, latitude, longitude, odometer, battery_level) FROM stdin;\n\
1\t1\t1\t2024-03-01 08:00:00\t12.300000\t-45.600000\t1000.0\t80\n\
2\t1\t1\t2024-03-01 08:10:00\t12.310000\t-45.610000\t1005.0\t79\n\
3\t2\t2\t2024-03-01 09:00:00\t12.350000\t-45.650000\t50.0\t60\n\
\\.\n\
-- PostgreSQL database dump complete\n";

    #[test]
    fn a_catch_up_stores_only_the_matched_cars_once() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = std::sync::Arc::new(v);
        let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
        let db = db::Db::open(&data, v, db::Options::default()).unwrap();
        let e = Engine::new(db, store, crate::Options::default());
        let car = e
            .inner
            .db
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
        let path = dir.path().join("catch-up.sql");
        // (a plain one, as an older version wrote it, is not read)
        std::fs::write(&path, DUMP).unwrap();
        assert!(e.teslamate_local_catch_up(&path, &[(1, car)]).is_err());
        sealed_dump(&e, &path);
        let before = e.inner.db.fleet(&db::FleetQuery { search: None, limit: 50, after: None }).unwrap().cars.len();
        let n = e.teslamate_local_catch_up(&path, &[(1, car)]).unwrap();
        assert_eq!(n, Counts { drives: 1, charges: 0, positions: 2 });
        let after = e.inner.db.fleet(&db::FleetQuery { search: None, limit: 50, after: None }).unwrap().cars.len();
        assert_eq!(before, after, "the unmatched car is left out, not made");
        assert_eq!(e.teslamate_local_catch_up(&path, &[(1, car)]).unwrap(), Counts::default(), "nothing new");
        assert_eq!(e.teslamate_local_catch_up(&path, &[]).unwrap(), Counts::default());
    }

    /// A catch-up's file of car 1's charges, each as (its id, its day of March 2024, its cost).
    fn charges_dump(e: &Engine, path: &Path, charges: &[(i64, u8, f64)]) {
        let rows: String = charges
            .iter()
            .map(|(id, day, cost)| {
                format!("{id}\t1\t2024-03-{day:02} 20:00:00\t2024-03-{day:02} 21:00:00\t10.0\t{cost}\n")
            })
            .collect();
        let text = format!(
            "-- Sentry Mate catch-up (made-up rows)\n\
             COPY public.cars (id, vin, name) FROM stdin;\n1\t5YJ3E1EA0KF000000\tMade-up Car\n\\.\n\
             COPY public.charging_processes (id, car_id, start_date, end_date, charge_energy_added, cost) FROM stdin;\n\
             {rows}\\.\n\
             -- PostgreSQL database dump complete\n"
        );
        e.store().vault().write_file(path, tmlocal::catchup::DUMP_LABEL, text.as_bytes()).unwrap();
    }

    /// TeslaMate keeps no currency: a catch-up's costs are in the one an import of the car was told, and the charges
    /// earlier catch-ups brought without theirs get it too. With none told a cost is never given one.
    #[test]
    fn a_catch_ups_costs_are_in_the_currency_the_cars_import_was_told() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = std::sync::Arc::new(v);
        let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
        let db = db::Db::open(&data, v, db::Options::default()).unwrap();
        let e = Engine::new(db, store, crate::Options::default());
        let car = model::Car {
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
        };
        let car = e.inner.db.create_car(car).unwrap().id;
        let path = dir.path().join("catch-up.sql");
        let costs = || -> Vec<(f64, Option<(f64, String)>)> {
            let db = &e.inner.db;
            crate::pipeline::all_rows::<model::Charge>(db, car, 0, u64::MAX, Some(model::Source::Teslamate))
                .unwrap()
                .iter()
                .map(|c| {
                    let kept = records::cost(db, car, c.id, c.start_ms).unwrap();
                    (c.cost.unwrap(), kept.map(|k| (k.amount, k.currency)))
                })
                .collect()
        };
        let eur = |amount: f64| (amount, Some((amount, "EUR".to_string())));
        // (a catch-up of an older server: the costs it brings stay without a currency)
        let old_catch_up = |charge: (i64, u8, f64)| {
            charges_dump(&e, &path, &[charge]);
            let mut old = Matched { db: &e.inner.db, inner: DbSink::new(&e), counts: Counts::default() };
            old.inner.matches = [(1, Match::Car(car))].into();
            let vault = e.store().vault();
            import::import(|| tmlocal::catchup::open_dump(vault, &path), &mut old, &import::Options::default())
                .unwrap();
        };

        charges_dump(&e, &path, &[(1, 1, 5.5)]);
        assert_eq!(e.teslamate_local_catch_up(&path, &[(1, car)]).unwrap().charges, 1);
        assert_eq!(costs(), [(5.5, None)], "no import told a currency");
        assert_eq!(e.price_caught_up_charges().unwrap(), 0, "nor does the start guess one");
        assert_eq!(costs(), [(5.5, None)]);
        // an import of the car is told its currency; an older server then brought a charge without it
        assert_eq!(importer::price_teslamate_charges(&e, car, "EUR").unwrap(), 1);
        old_catch_up((2, 2, 6.25));
        assert_eq!(costs(), [eur(5.5), (6.25, None)]);
        charges_dump(&e, &path, &[(3, 3, 7.0)]);
        assert_eq!(e.teslamate_local_catch_up(&path, &[(1, car)]).unwrap().charges, 1);
        assert_eq!(costs(), [eur(5.5), eur(6.25), eur(7.0)]);
        // with no catch-up after it (the local TeslaMate is off since), the server's start does it
        old_catch_up((4, 4, 8.5));
        assert_eq!(costs(), [eur(5.5), eur(6.25), eur(7.0), (8.5, None)]);
        assert_eq!(e.price_caught_up_charges().unwrap(), 1);
        assert_eq!(costs(), [eur(5.5), eur(6.25), eur(7.0), eur(8.5)]);
        assert_eq!(e.price_caught_up_charges().unwrap(), 0, "once");
    }

    /// A catch-up asked for once the engine is stopping stores nothing (the data folder may change under it): it is
    /// refused, and the next engine on the same folder stores all of it.
    #[test]
    fn a_catch_up_once_the_engine_is_stopping_stores_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = std::sync::Arc::new(v);
        let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
        let db = db::Db::open(&data, v, db::Options::default()).unwrap();
        let e = Engine::new(db.clone(), store.clone(), crate::Options::default());
        let car = e
            .inner
            .db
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
        let path = dir.path().join("catch-up.sql");
        sealed_dump(&e, &path);
        e.stopping();
        let r = e.teslamate_local_catch_up(&path, &[(1, car)]);
        assert!(r.as_ref().is_err_and(Engine::stopped_here), "{r:?}");
        assert_eq!(e.writers_running(), 0);
        let again = Engine::new(db, store, crate::Options::default());
        let n = again.teslamate_local_catch_up(&path, &[(1, car)]).unwrap();
        assert_eq!(n, Counts { drives: 1, charges: 0, positions: 2 }, "rows were stored once the engine was stopping");
    }
}
