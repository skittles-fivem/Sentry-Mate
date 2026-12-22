//! A car removed here is left out on every account that had a vehicle matched to it: no other vehicle's match
//! changes, and nothing is written when none was. Made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::vault;
use serde_json::json;
use tesla::{Account, Credentials, Match, Secret, Store};

fn account(cars: &[(&str, Option<u32>)]) -> Account {
    let matched = |m: &Option<u32>| m.map(|car| json!({ "kind": "car", "car": car }));
    let cars: Vec<_> =
        cars.iter().map(|(v, m)| json!({ "vehicle": v, "tesla_id": v, "matched": matched(m) })).collect();
    let mut a = json!({ "id": "", "label": "Made-up", "added_ms": 1, "version": 0, "cars": cars });
    a["region"] = serde_json::to_value(tesla::Region::Global).unwrap();
    serde_json::from_value(a).unwrap()
}

#[test]
fn a_removed_cars_vehicles_are_left_out_and_the_others_stay() {
    let (_t, data, v) = vault();
    let st = Store::new(&data, v);
    assert!(!st.forget_car(1, &[]).unwrap(), "no account");
    let creds = Credentials { refresh: Secret::new("rt-0"), access: None, access_expires_ms: 0 };
    let a = st.add(account(&[("tv1", Some(1)), ("tv2", Some(10)), ("tv3", None)]), &creds).unwrap().id;
    let b = st.add(account(&[("tv1", Some(10))]), &creds).unwrap().id;
    let of = |id: &str| st.get(id).unwrap().cars.iter().map(|c| c.matched).collect::<Vec<_>>();
    let before = st.get(&b).unwrap();
    assert!(st.forget_car(1, &[]).unwrap());
    assert_eq!(of(&a), [Some(Match::LeaveOut), Some(Match::Car { car: 10 }), None]);
    assert_eq!(st.get(&b).unwrap(), before);
    assert_eq!(st.credentials(&a).unwrap().refresh.expose(), "rt-0");
    assert!(!st.forget_car(1, &[]).unwrap(), "done before");
    // a file that can't be read is told, once the others are done
    assert!(st.forget_car(3, &[]).is_ok());
    std::fs::write(data.join("tesla/accounts").join(format!("{a}.json")), b"damaged").unwrap();
    assert!(st.forget_car(10, &[]).unwrap_err().is_damage());
    assert_eq!(of(&b), [Some(Match::LeaveOut)]);
}

/// The car was made for a vehicle, and the server stopped before its match was saved: the vehicle makes no other car.
#[test]
fn a_vehicle_the_removed_car_was_made_for_makes_it_no_second_time() {
    let (_t, data, v) = vault();
    let st = Store::new(&data, v);
    let creds = Credentials { refresh: Secret::new("rt-0"), access: None, access_expires_ms: 0 };
    let mut a = account(&[("tv1", None), ("tv2", None)]);
    for c in &mut a.cars {
        c.matched = Some(Match::New);
    }
    let a = st.add(a, &creds).unwrap();
    let ask = tesla::store::new_car_ask(&a.id, a.added_ms, "tv1");
    assert!(!st.forget_car(1, &[]).unwrap());
    assert!(st.forget_car(1, &[ask]).unwrap());
    let of: Vec<_> = st.get(&a.id).unwrap().cars.iter().map(|c| c.matched).collect();
    assert_eq!(of, [Some(Match::LeaveOut), Some(Match::New)], "the other vehicle's new car is still to be made");
}
