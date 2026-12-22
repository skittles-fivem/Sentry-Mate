//! A car removed here is left out on every TeslaFi account that had one matched to it: no other car's match changes.
//! Made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{TOKEN, vault};
use serde_json::json;
use teslafi::{Account, Match, Secret, Store};

fn account(cars: &[(&str, Option<u32>)]) -> Account {
    let cars: Vec<_> = cars
        .iter()
        .map(|(v, m)| json!({ "vehicle": v, "matched": m.map(|car| json!({ "kind": "car", "car": car })) }))
        .collect();
    serde_json::from_value(json!({ "id": "", "label": "Made-up", "added_ms": 1, "version": 0, "cars": cars })).unwrap()
}

#[test]
fn a_removed_cars_matches_are_left_out_and_the_others_stay() {
    let (_t, data, v) = vault();
    let st = Store::new(&data, v);
    assert!(!st.forget_car(1, &[]).unwrap(), "no account");
    let a = st.add(account(&[("fv1", Some(1)), ("fv2", Some(10))]), &Secret::new(TOKEN)).unwrap().id;
    let b = st.add(account(&[("fv1", Some(10))]), &Secret::new(TOKEN)).unwrap().id;
    let before = st.get(&b).unwrap();
    assert!(st.forget_car(1, &[]).unwrap());
    let of = |id: &str| st.get(id).unwrap().cars.iter().map(|c| c.matched).collect::<Vec<_>>();
    assert_eq!(of(&a), [Some(Match::LeaveOut), Some(Match::Car { car: 10 })]);
    assert_eq!(st.get(&b).unwrap(), before);
    assert_eq!(st.token(&a).unwrap().expose(), TOKEN);
    assert!(!st.forget_car(1, &[]).unwrap(), "done before");
}

/// The car was made for a car of the account, and the server stopped before its match was saved: it makes no other.
#[test]
fn a_car_the_removed_one_was_made_for_makes_it_no_second_time() {
    let (_t, data, v) = vault();
    let st = Store::new(&data, v);
    let mut a = account(&[("fv1", None), ("fv2", None)]);
    for c in &mut a.cars {
        c.matched = Some(Match::New);
    }
    let a = st.add(a, &Secret::new(TOKEN)).unwrap();
    let ask = tesla::store::new_car_ask(&a.id, a.added_ms, "fv1");
    assert!(st.forget_car(1, &[ask]).unwrap());
    let of: Vec<_> = st.get(&a.id).unwrap().cars.iter().map(|c| c.matched).collect();
    assert_eq!(of, [Some(Match::LeaveOut), Some(Match::New)], "the other's new car is still to be made");
}
