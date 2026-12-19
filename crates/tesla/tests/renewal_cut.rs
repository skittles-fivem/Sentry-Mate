//! A poller stopped while its token refresh is out (a settings change, a shutdown), against a fake Tesla on this
//! machine that takes each refresh token once: what Tesla answers is stored all the same. Everything is made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Fake, MemSink, vault};
use std::sync::Arc;
use std::time::Duration;
use tesla::{AccountState, Cadence, Match, Options, Secret, Service};
use tokio::sync::Semaphore;

const NOW: u64 = 1_800_000_000_000;

struct Rig {
    _t: tempfile::TempDir,
    fake: Fake,
    service: Service<MemSink>,
    sink: Arc<MemSink>,
    /// A permit lets one answer of the token endpoint go.
    hold: Arc<Semaphore>,
}

impl Rig {
    /// Refresh tokens sent to Tesla so far (the one the account was added with included).
    fn refreshes(&self) -> usize {
        self.fake.seen().iter().filter(|s| s.path == "/oauth2/v3/token").count()
    }

    fn stored(&self) -> String {
        self.service.store().credentials("ta1").unwrap().refresh.expose().to_string()
    }
}

/// An account whose poller has just sent its refresh token: Tesla gave it new tokens, and holds the answer.
async fn refresh_out() -> Rig {
    let fake = Fake::start(true).await;
    fake.add_refresh("made-up-refresh-0");
    let (t, data, v) = vault();
    let sink = Arc::new(MemSink::default());
    let service = Service::new(&data, v, sink.clone(), Options::default().with_endpoints(fake.endpoints()));
    let token = Secret::new("made-up-refresh-0");
    service.add_with_refresh_token("Family", tesla::Region::Global, token, NOW).await.unwrap();
    let hold = Arc::new(Semaphore::new(0));
    fake.state.lock().unwrap().hold_tokens = Some(hold.clone());
    let (a, ()) = service.store().update("ta1", None, |_, c| c.access_expires_ms = 0).unwrap();
    service.set_matches("ta1", a.version, &[("tv1".into(), Some(Match::Car { car: 7 }))]).unwrap();
    let r = Rig { _t: t, fake, service, sink, hold };
    for _ in 0..1000 {
        if r.refreshes() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(r.refreshes(), 2, "the poller never refreshed its token");
    assert_eq!(r.stored(), "fake-refresh-1");
    r
}

#[tokio::test]
async fn a_settings_change_while_a_refresh_is_out_keeps_the_new_token() {
    let r = refresh_out().await;
    r.service.reconfigure(None, Cadence { list_ms: 45_000, ..Cadence::default() });
    r.hold.add_permits(10);
    for _ in 0..1000 {
        if r.service.status().iter().flat_map(|s| &s.cars).any(|c| c.last_data_ms.is_some()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let st = r.service.status();
    assert!(st[0].cars[0].last_data_ms.is_some(), "the new poller reads nothing: {st:?}");
    assert_eq!(r.refreshes(), 2, "the spent refresh token was sent again");
    assert_eq!(r.stored(), "fake-refresh-2");
    assert!(!r.sink.changed.lock().unwrap().contains(&AccountState::SignInNeeded));
    r.service.stop();
}

#[tokio::test]
async fn a_stop_waits_for_a_refresh_that_is_out() {
    let r = refresh_out().await;
    let release = async { r.hold.add_permits(10) };
    let (settled, ()) = tokio::join!(r.service.stop_and_settle(Duration::from_secs(60)), release);
    assert!(settled);
    assert_eq!(r.stored(), "fake-refresh-2");
    assert!(!r.service.running("ta1"));
}

#[tokio::test]
async fn a_stop_waits_no_longer_than_it_is_told() {
    let r = refresh_out().await;
    assert!(!r.service.stop_and_settle(Duration::from_millis(50)).await);
    // the answer is stored all the same when it comes while the process still runs
    r.hold.add_permits(10);
    assert!(r.service.stop_and_settle(Duration::from_secs(60)).await);
    assert_eq!(r.stored(), "fake-refresh-2");
}
