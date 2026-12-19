//! An account whose adding was cut off: the caller gone while Tesla answers (a browser tab closed), or the server
//! stopped in the middle, against a fake Tesla on this machine. Everything is made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Fake, MemSink, vault};
use std::sync::Arc;
use std::time::Duration;
use tesla::{Account, AccountState, Credentials, Options, Secret, Service};
use tokio::sync::Semaphore;

const NOW: u64 = 1_800_000_000_000;

fn service(f: &Fake, data: &std::path::Path, v: Arc<vault::Vault>) -> Service<MemSink> {
    Service::new(data, v, Arc::new(MemSink::default()), Options::default().with_endpoints(f.endpoints()))
}

async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..1000 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

/// An account as a server that stopped before its vehicles were read left it.
fn half_added(s: &Service<MemSink>, f: &Fake) -> String {
    f.state.lock().unwrap().access.push("made-up-access".into());
    let account = Account {
        id: String::new(),
        label: "Family".into(),
        region: tesla::Region::Global,
        redirect: tesla::Redirect::App,
        added_ms: NOW,
        version: 0,
        paused: false,
        location: tesla::Location::default(),
        state: AccountState::Checking,
        last_ok_ms: None,
        last_error: None,
        cars: Vec::new(),
    };
    let creds = Credentials {
        refresh: Secret::new("made-up-refresh-9"),
        access: Some(Secret::new("made-up-access")),
        access_expires_ms: u64::MAX,
    };
    s.store().add(account, &creds).unwrap().id
}

#[tokio::test]
async fn an_account_is_added_to_the_end_when_the_caller_goes_away() {
    // gone while the token answer is out (the pasted token is spent then), or while the vehicle list is
    for (path, tokens) in [("/oauth2/v3/token", true), ("/api/1/products", false)] {
        let f = Fake::start(true).await;
        f.add_refresh("made-up-refresh-0");
        let hold = Arc::new(Semaphore::new(0));
        {
            let mut st = f.state.lock().unwrap();
            let held = if tokens { &mut st.hold_tokens } else { &mut st.hold_products };
            *held = Some(hold.clone());
        }
        let (_t, data, v) = vault();
        let s = service(&f, &data, v);
        let s2 = s.clone();
        let caller = tokio::spawn(async move {
            let token = Secret::new("made-up-refresh-0");
            s2.add_with_refresh_token("Family", tesla::Region::Global, token, NOW).await
        });
        until("Tesla asked", || f.seen().iter().any(|x| x.path == path)).await;
        caller.abort();
        assert!(caller.await.is_err(), "the caller was not cut off");
        hold.add_permits(100);
        until("the account's poller runs", || s.running("ta1")).await;
        let a = s.account("ta1").unwrap();
        assert_eq!((a.state, a.cars.len()), (AccountState::Ok, 2));
        assert_eq!(s.store().credentials("ta1").unwrap().refresh.expose(), "fake-refresh-1");
        // the same account signed in again is told it is here
        f.add_refresh("made-up-refresh-x");
        let token = Secret::new("made-up-refresh-x");
        let e = s.add_with_refresh_token("Again", tesla::Region::Global, token, NOW).await.unwrap_err();
        assert_eq!(e.code(), "account_exists");
        s.stop();
    }
}

#[tokio::test]
async fn a_half_added_account_is_completed_at_the_next_start() {
    let f = Fake::start(true).await;
    let (_t, data, v) = vault();
    let s = service(&f, &data, v);
    let id = half_added(&s, &f);
    s.start();
    until("its vehicles read", || s.account(&id).is_ok_and(|a| a.state == AccountState::Ok)).await;
    assert_eq!(s.account(&id).unwrap().cars.len(), 2);
    s.stop();
}

#[tokio::test]
async fn a_half_added_account_whose_cars_are_on_another_one_goes_at_the_next_start() {
    let f = Fake::start(true).await;
    f.add_refresh("made-up-refresh-0");
    let (_t, data, v) = vault();
    let s = service(&f, &data, v);
    let half = half_added(&s, &f);
    // the admin signed in again: that account is complete
    let token = Secret::new("made-up-refresh-0");
    let whole = s.add_with_refresh_token("Family", tesla::Region::Global, token, NOW).await.unwrap();
    assert_eq!((half.as_str(), whole.id.as_str()), ("ta1", "ta2"));
    s.start();
    until("the half one removed", || s.store().ids() == ["ta2"]).await;
    let a = s.account("ta2").unwrap();
    assert_eq!((a.state, a.cars.len()), (AccountState::Ok, 2));
    s.stop();
}
