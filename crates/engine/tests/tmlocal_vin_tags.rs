#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A local TeslaMate catch-up reads a VIN without its serial (zeros in its place): it marks no car with that made-up
//! whole VIN, and the marks earlier versions left go, so an import of the car's real VIN still finds it. Made-up VINs
//! and names.

use engine::query::imports::suggest;
use engine::{Engine, Options, rehome};
use import::FullVin;
use model::{Car, CarId};
use std::path::PathBuf;
use std::sync::Arc;

const PREFIX: &str = "5YJ3E1EA0KF";

struct Kit {
    dir: tempfile::TempDir,
    engine: Engine,
    db: db::Db,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = ingest::Store::new(data.join("can"), v.clone());
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
    Kit { dir, engine, db }
}

impl Kit {
    fn car(&self, name: &str) -> CarId {
        self.db
            .create_car(Car {
                id: 0,
                name: name.into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: import::vin_info(&format!("{PREFIX}000009")),
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 1_700_000_000_000,
                inputs: Default::default(),
            })
            .unwrap()
            .id
    }

    /// The keyed hash of the whole VIN with this serial.
    fn tag(&self, serial: &str) -> String {
        rehome::vin_tag(&self.db, &FullVin::new(&format!("{PREFIX}{serial}")))
    }

    /// A catch-up's file of TeslaMate car 1 (sealed, as the server writes it).
    fn dump(&self) -> PathBuf {
        let path = self.dir.path().join("catch-up.sql");
        let text = format!(
            "-- Sentry Mate catch-up (made-up rows)\n\
             COPY public.cars (id, vin, name) FROM stdin;\n1\t{PREFIX}000000\tMade-up Car\n\\.\n\
             COPY public.drives (id, car_id, start_date, end_date) FROM stdin;\n\\.\n\
             COPY public.positions (id, car_id, date, latitude, longitude) FROM stdin;\n\\.\n\
             -- PostgreSQL database dump complete\n"
        );
        let vault = self.engine.store().vault();
        vault.write_file(&path, tmlocal::catchup::DUMP_LABEL, text.as_bytes()).unwrap();
        path
    }
}

#[test]
fn a_catch_up_leaves_the_cars_whole_vin_unknown() {
    let k = kit();
    let car = k.car("Made-up Car");
    let dump = k.dump();
    k.engine.teslamate_local_catch_up(&dump, &[(1, car)]).unwrap();
    assert!(rehome::vin_tags(&k.db, car).unwrap().is_empty(), "marked with a made-up VIN");
    // a later backup of the car, with its whole VIN, is matched to it
    let real = k.tag("000012");
    assert_eq!(suggest(&k.engine, Some(PREFIX), Some(&real)).unwrap(), Some(car));
    // with another car of the prefix here, neither is guessed (never the one not caught up)
    k.car("Made-up Other");
    assert_eq!(suggest(&k.engine, Some(PREFIX), Some(&real)).unwrap(), None);
}

#[test]
fn the_made_up_vins_of_earlier_catch_ups_go_and_real_ones_stay() {
    let k = kit();
    let (a, b) = (k.car("Made-up Car"), k.car("Made-up Other"));
    let (made_up, real) = (k.tag("000000"), k.tag("000012"));
    rehome::add_vin_tag(&k.db, a, &made_up).unwrap();
    rehome::add_vin_tag(&k.db, b, &made_up).unwrap();
    rehome::add_vin_tag(&k.db, b, &real).unwrap();
    assert_eq!(k.engine.drop_made_up_vin_tags().unwrap(), 2);
    assert!(rehome::vin_tags(&k.db, a).unwrap().is_empty());
    assert_eq!(rehome::vin_tags(&k.db, b).unwrap(), [real].into());
    assert_eq!(k.engine.drop_made_up_vin_tags().unwrap(), 0, "once");
    // a catch-up does it for its own car too
    rehome::add_vin_tag(&k.db, a, &made_up).unwrap();
    let dump = k.dump();
    k.engine.teslamate_local_catch_up(&dump, &[(1, a)]).unwrap();
    assert!(rehome::vin_tags(&k.db, a).unwrap().is_empty());
}
