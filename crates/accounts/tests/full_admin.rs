#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! One admin who sees every car always stays (an admin of some cars can give nobody every car), a server that lost
//! its last one before that was so gets one back, and an id asked for before it is an account's changes nothing.

mod common;

use accounts::{CarAccess, Error, NewAccount, Role, SignedIn};
use common::*;

const SECOND_PASSWORD: &str = "another long passphrase";

/// A second admin, "second", of `cars` (`None`: every car).
fn second(env: &Env, owner: &SignedIn, cars: Option<Vec<u32>>) -> accounts::AccountView {
    let n = NewAccount { name: "second", password: SECOND_PASSWORD, role: Role::Admin, cars };
    env.acc.create_account(owner, OWNER_PASSWORD, n).unwrap()
}

/// Limits an account to car 1 behind the server's back, as only an older version could: its cars file alone (the
/// index line still says every car, what a crash in between leaves).
fn limit_by_file(env: &Env, id: u64) {
    let path = env.data.join(format!("accounts/cars-{id}.sealed"));
    env.vault.write_file(&path, &format!("accounts/{id}/cars"), b"[1]").unwrap();
}

fn car_changes(env: &Env) -> Vec<accounts::Entry> {
    let all = env.audit.list(100, None).unwrap().entries;
    all.into_iter().filter(|e| e.action == "cars-changed").collect()
}

#[test]
fn an_admin_who_sees_every_car_always_stays() {
    let mut env = Env::new();
    let (_, owner) = env.owner();
    let me = owner.account.id;
    // the only admin can't limit themselves
    assert!(matches!(env.acc.set_cars(&owner, OWNER_PASSWORD, me, Some(vec![1])), Err(Error::LastFullAdmin)));
    assert_eq!(env.acc.car_access(me).unwrap(), CarAccess::All, "nothing was saved");
    // nor with a second admin who sees only some cars: no limit, no demotion, no removal
    let b = second(&env, &owner, Some(vec![1])).id;
    assert!(matches!(env.acc.set_cars(&owner, OWNER_PASSWORD, me, Some(vec![1])), Err(Error::LastFullAdmin)));
    assert!(matches!(env.acc.set_role(&owner, OWNER_PASSWORD, me, Role::WatchOnly), Err(Error::LastFullAdmin)));
    assert!(matches!(env.acc.remove_account(&owner, OWNER_PASSWORD, me), Err(Error::LastFullAdmin)));
    assert!(matches!(env.acc.may_become(me, Role::WatchOnly, false), Err(Error::LastFullAdmin)));
    env.acc.may_become(me, Role::Admin, true).unwrap();
    // one whose index line a crash left saying "every car" is not counted as one after a restart
    env.acc.set_cars(&owner, OWNER_PASSWORD, b, None).unwrap();
    limit_by_file(&env, b);
    env.reopen();
    assert_eq!(env.acc.account(b).unwrap().cars, Some(1), "as its own file says");
    let (_, owner) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    assert!(matches!(env.acc.set_cars(&owner, OWNER_PASSWORD, me, Some(vec![1])), Err(Error::LastFullAdmin)));
    // with a second admin of every car, each of them is theirs to change
    env.acc.set_cars(&owner, OWNER_PASSWORD, b, None).unwrap();
    env.acc.set_cars(&owner, OWNER_PASSWORD, me, Some(vec![1])).unwrap();
    assert_eq!(env.acc.account(me).unwrap().cars, Some(1));
    env.acc.remove_account(&owner, OWNER_PASSWORD, me).unwrap();
}

#[test]
fn a_server_with_no_admin_of_every_car_gets_one_back_when_it_starts() {
    let mut env = Env::new();
    let (_, owner) = env.owner();
    let me = owner.account.id;
    let b = second(&env, &owner, Some(vec![1])).id;
    let kid = NewAccount { name: "kid", password: SECOND_PASSWORD, role: Role::WatchOnly, cars: None };
    env.acc.create_account(&owner, OWNER_PASSWORD, kid).unwrap();
    limit_by_file(&env, me);
    env.reopen();
    // (the log names nobody who had every car: the first admin made; the second stays limited, whatever a watch-only
    // account sees)
    assert_eq!(env.acc.car_access(me).unwrap(), CarAccess::All);
    assert_eq!((env.acc.account(me).unwrap().cars, env.acc.account(b).unwrap().cars), (None, Some(1)));
    let said = car_changes(&env);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!((&said[0].account, &said[0].address), (&None, &None), "the server did it");
    let want = format!("[account:a{me}] No admin saw every car any more: owner now sees every car.");
    assert_eq!(said[0].details, want);
    // once: the next start has nothing to do
    env.reopen();
    assert_eq!(car_changes(&env).len(), 1);
    let (_, owner) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    assert!(owner.sees(u32::MAX));
}

#[test]
fn the_admin_who_had_every_car_last_is_the_one_who_gets_it_back() {
    let mut env = Env::new();
    let (_, owner) = env.owner();
    let me = owner.account.id;
    let b = second(&env, &owner, None).id;
    // the owner limited first, the second admin last
    env.acc.set_cars(&owner, OWNER_PASSWORD, me, Some(vec![1])).unwrap();
    let said = format!("[account:a{b}] Changed which cars second sees: c1 (was all cars).");
    env.advance(1000);
    env.audit.record(Some("second"), None, "cars-changed", &said).unwrap();
    limit_by_file(&env, b);
    env.reopen();
    assert_eq!((env.acc.account(me).unwrap().cars, env.acc.account(b).unwrap().cars), (Some(1), None));
    assert_eq!(env.acc.car_access(b).unwrap(), CarAccess::All);
}

#[test]
fn a_server_in_order_or_not_set_up_is_left_as_it_is() {
    let mut env = Env::new();
    env.reopen();
    assert!(env.audit.list(10, None).unwrap().entries.is_empty(), "nobody set it up: nothing is written");
    assert!(env.acc.needs_setup());
    let (_, owner) = env.owner();
    let b = second(&env, &owner, Some(vec![1])).id;
    let index = env.data.join("accounts/index.journal");
    let (before, log) = (std::fs::read(&index).unwrap(), env.audit.list(100, None).unwrap());
    env.reopen();
    assert_eq!(std::fs::read(&index).unwrap(), before);
    assert_eq!(env.audit.list(100, None).unwrap(), log);
    assert_eq!(env.acc.car_access(b).unwrap().to_list(), Some(vec![1]));
    // an admin whose cars can't be read is not known to be limited: nobody is given anything
    limit_by_file(&env, owner.account.id);
    std::fs::write(env.data.join(format!("accounts/cars-{b}.sealed")), b"damaged").unwrap();
    env.reopen();
    assert!(car_changes(&env).is_empty());
    assert_eq!(env.acc.car_access(owner.account.id).unwrap().to_list(), Some(vec![1]));
}

#[test]
fn the_admin_of_a_restore_without_secrets_sees_every_car() {
    let mut env = Env::new();
    let (_, owner) = env.owner();
    let b = second(&env, &owner, Some(vec![1])).id;
    let phc = env.acc.hash_new_password("second", "a password of the restore").unwrap();
    let dir = env.data.join("accounts");
    let done = accounts::restore_without_secrets(&dir, env.vault.clone(), "second", &phc, env.now()).unwrap();
    assert!(done.admin_was_there && done.admin.0 == b, "{done:?}");
    env.reopen();
    let (_, me) = env.sign_in("second", "a password of the restore", HOME);
    assert_eq!((me.account.cars, me.sees(u32::MAX)), (None, true));
    // the owner sees every car too, but has no password yet: the one who can sign in stays
    assert!(env.acc.account(owner.account.id).unwrap().password_needed);
    let r = env.acc.set_cars(&me, "a password of the restore", b, Some(vec![1]));
    assert!(matches!(r, Err(Error::LastFullAdmin)));
}

/// What a restore without secrets left before it gave its admin every car: the only admin of every car has no password,
/// and the one who can sign in is not told of that account.
#[test]
fn an_admin_of_every_car_who_has_no_password_does_not_keep_the_server_locked() {
    let mut env = Env::new();
    let (_, owner) = env.owner();
    let b = second(&env, &owner, Some(vec![1])).id;
    let phc = env.acc.hash_new_password("second", "a password of the restore").unwrap();
    let dir = env.data.join("accounts");
    accounts::restore_without_secrets(&dir, env.vault.clone(), "second", &phc, env.now()).unwrap();
    limit_by_file(&env, b);
    env.reopen();
    let o = env.acc.account(owner.account.id).unwrap();
    assert_eq!((o.cars, o.password_needed), (None, true));
    assert_eq!(car_changes(&env).len(), 1);
    let (_, me) = env.sign_in("second", "a password of the restore", HOME);
    assert!(me.sees(u32::MAX));
    // and they can let the owner in again
    env.acc.set_password(&me, "a password of the restore", owner.account.id, "a third long passphrase").unwrap();
    env.sign_in("owner", "a third long passphrase", HOME);
}

#[test]
fn an_id_asked_for_before_it_is_an_accounts_does_not_break_that_account() {
    let env = Env::new();
    let (_, owner) = env.owner();
    let next = owner.account.id + 1;
    assert!(matches!(env.acc.car_access(next), Err(Error::NoSuchAccount)));
    let b = second(&env, &owner, Some(vec![1]));
    assert_eq!(b.id, next);
    assert_eq!(env.acc.car_access(b.id).unwrap().to_list(), Some(vec![1]));
    let (_, me) = env.sign_in("second", SECOND_PASSWORD, HOME);
    assert!(me.sees(1) && !me.sees(2));
}

#[test]
fn an_admin_whose_list_of_cars_is_missing_is_no_admin_of_every_car() {
    let mut env = Env::new();
    let (_, owner) = env.owner();
    let b = second(&env, &owner, Some(vec![1])).id;
    std::fs::remove_file(env.data.join(format!("accounts/cars-{b}.sealed"))).unwrap();
    env.reopen();
    assert_eq!(env.acc.account(b).unwrap().cars, Some(1));
    let (_, me) = env.sign_in("second", SECOND_PASSWORD, HOME);
    assert!(!me.sees(1) && !me.sees(2));
    assert!(car_changes(&env).is_empty());
    // so the owner is still the only one who sees every car
    let (_, owner) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    let r = env.acc.set_cars(&owner, OWNER_PASSWORD, owner.account.id, Some(vec![1]));
    assert!(matches!(r, Err(Error::LastFullAdmin)));
}
