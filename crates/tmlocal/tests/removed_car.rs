//! A car removed here is left out of the local TeslaMate, its catch-up marks gone: the others' stay. Made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use tmlocal::catchup::Cursor;
use tmlocal::{Config, DbConfig, LocalCar, Match, MqttConfig, Password, Store};

#[test]
fn a_removed_cars_match_and_marks_go_and_the_others_stay() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let st = Store::new(&data, Arc::new(v));
    assert!(!st.forget_car(1, &[]).unwrap());
    assert!(!data.join("teslamate-local").exists(), "not added: nothing written");
    // (TeslaMate's own ids are not the cars' here)
    let car = |id: &str, car: u32| LocalCar {
        teslamate_car: id.into(),
        display_name: None,
        vin_prefix: None,
        matched: Some(Match::Car { car }),
    };
    let cfg = Config {
        version: 0,
        added_ms: 0,
        paused: false,
        mqtt: MqttConfig { host: "192.0.2.10".into(), ..MqttConfig::default() },
        database: DbConfig::default(),
        cars: vec![
            car("1", 10),
            car("2", 1),
            LocalCar { matched: Some(Match::New), ..car("3", 0) },
            LocalCar { matched: Some(Match::New), ..car("4", 0) },
        ],
    };
    st.put(0, cfg, &Password::Keep, &Password::Keep, 1_800_000_000_000).unwrap();
    let mut cursor = Cursor::default();
    for id in [1, 2] {
        cursor.cars.insert(id, 1_800_000_000_000);
        cursor.ids.insert(id, [("positions".to_string(), 99)].into());
    }
    st.set_cursor(&cursor).unwrap();
    assert!(st.forget_car(1, &[]).unwrap());
    let c = st.get().unwrap();
    assert_eq!(c.cars[0].matched, Some(Match::Car { car: 10 }));
    assert_eq!(c.cars[1].matched, Some(Match::LeaveOut));
    let left = st.cursor().unwrap();
    assert_eq!(left.cars.keys().copied().collect::<Vec<_>>(), [1]);
    assert_eq!(left.ids.keys().copied().collect::<Vec<_>>(), [1]);
    assert!(!st.forget_car(1, &[]).unwrap(), "done before");
    // the car was made for TeslaMate's third, and the server stopped before that match was saved
    let ask = tesla::store::new_car_ask("tm", c.added_ms, "3");
    assert!(st.forget_car(1, &[ask]).unwrap());
    let of: Vec<_> = st.get().unwrap().cars.iter().map(|c| c.matched).collect();
    assert_eq!(of[2..], [Some(Match::LeaveOut), Some(Match::New)], "the other's new car is still to be made");
}
