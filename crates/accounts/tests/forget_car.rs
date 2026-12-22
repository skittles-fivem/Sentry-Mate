//! A car that is being removed goes out of every account's list of cars, while the server is starting: the other cars
//! stay in it, and an account left with none sees no car, never every car.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use accounts::{CarId, NewAccount, Role, forget_car};
use common::*;

const PASSWORD: &str = "young ones passphrase";

/// The owner, and an account for each list of cars, in that order. Their ids.
fn with_lists(env: &Env, lists: &[Option<Vec<CarId>>]) -> Vec<accounts::AccountId> {
    let (_, owner) = env.owner();
    let mut ids = Vec::new();
    for (i, cars) in lists.iter().enumerate() {
        let name = format!("kid{i}");
        let n = NewAccount { name: &name, password: PASSWORD, role: Role::WatchOnly, cars: cars.clone() };
        ids.push(env.acc.create_account(&owner, OWNER_PASSWORD, n).unwrap().id);
    }
    ids
}

#[test]
fn a_car_goes_out_of_every_list_and_an_empty_list_stays_empty() {
    let mut env = Env::new();
    let ids = with_lists(&env, &[Some(vec![1]), Some(vec![1, 10, 11]), None, Some(vec![10]), Some(vec![])]);
    let dir = env.data.join("accounts");
    assert_eq!(forget_car(&dir, &env.vault, 1).unwrap(), 2);
    // done again: nothing more to do, and nothing is written
    let mut before = all_files(&dir);
    before.sort();
    assert_eq!(forget_car(&dir, &env.vault, 1).unwrap(), 0);
    let mut after = all_files(&dir);
    after.sort();
    assert!(before == after, "the second time wrote something");
    env.reopen();
    assert!(env.acc.mended().is_empty(), "{:?}", env.acc.mended());
    let want: [Option<Vec<CarId>>; 5] = [Some(vec![]), Some(vec![10, 11]), None, Some(vec![10]), Some(vec![])];
    for (id, cars) in ids.iter().zip(want) {
        assert_eq!(env.acc.car_access(*id).unwrap().to_list(), cars);
        assert_eq!(env.acc.account(*id).unwrap().cars, cars.map(|c| c.len() as u64), "the index says the same");
    }
    let (_, me) = env.sign_in("kid0", PASSWORD, HOME);
    assert!(!me.sees(1) && !me.sees(10), "an account that saw only that car sees no car");
}

#[test]
fn a_list_that_is_gone_or_does_not_read_is_left_alone() {
    let mut env = Env::new();
    let ids = with_lists(&env, &[Some(vec![1, 2]), Some(vec![1, 2]), Some(vec![1, 2])]);
    let dir = env.data.join("accounts");
    std::fs::remove_file(dir.join(format!("cars-{}.sealed", ids[0]))).unwrap();
    let damaged = dir.join(format!("cars-{}.sealed", ids[1]));
    let mut bytes = std::fs::read(&damaged).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    std::fs::write(&damaged, &bytes).unwrap();
    assert_eq!(forget_car(&dir, &env.vault, 1).unwrap(), 1);
    assert!(!dir.join(format!("cars-{}.sealed", ids[0])).exists());
    assert_eq!(std::fs::read(&damaged).unwrap(), bytes);
    env.reopen();
    assert_eq!(env.acc.cars_known(ids[0]).unwrap(), None, "still limited, and its cars not known");
    assert_eq!(env.acc.car_access(ids[2]).unwrap().to_list(), Some(vec![2]));
}

#[test]
fn a_damaged_list_of_accounts_is_refused_and_a_new_server_gets_no_file() {
    let env = Env::new();
    with_lists(&env, &[Some(vec![1]), Some(vec![1, 2])]);
    let dir = env.data.join("accounts");
    let index = dir.join("index.journal");
    let mut bytes = std::fs::read(&index).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    std::fs::write(&index, &bytes).unwrap();
    let mut before = all_files(&dir);
    before.sort();
    let e = forget_car(&dir, &env.vault, 1).unwrap_err().to_string();
    assert!(e.contains("index.journal"), "{e}");
    let mut after = all_files(&dir);
    after.sort();
    assert!(before == after, "a refused change wrote something");

    let nobody = env.tmp.path().join("nobody");
    assert_eq!(forget_car(&nobody, &env.vault, 1).unwrap(), 0);
    assert!(!nobody.exists());
}
