//! "Pull now" of a TeslaFi account through the poller, on its own clock with a scripted TeslaFi: the read made due
//! at once but never within 10 s of the last request, asks joined, the last outcome given again within 15 s, and
//! TeslaFi's wait never cut short. Made-up data only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{MemSink, TOKEN, VIN, vault};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tesla::{PullOutcome, PullState, Ticket};
use teslafi::api::Poll;
use teslafi::{Account, AccountState, Cadence, Feed, FeedError, Match, Poller, Read, Secret, Store};
use tokio::sync::oneshot;

const NOW: u64 = 1_800_000_000_000;

#[derive(Clone, Default)]
struct Script {
    answers: Arc<Mutex<VecDeque<Result<Value, FeedError>>>>,
    asked: Arc<Mutex<Vec<Read>>>,
}

impl Script {
    fn push(&self, a: Result<Value, FeedError>) {
        self.answers.lock().unwrap().push_back(a);
    }
    fn asked(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

impl Feed for Script {
    async fn read(&self, token: &Secret, what: Read) -> Result<Poll, FeedError> {
        assert_eq!(token.expose(), TOKEN);
        self.asked.lock().unwrap().push(what);
        match self.answers.lock().unwrap().pop_front() {
            Some(Ok(Value::Object(o))) => Ok(o),
            Some(Ok(_)) => Err(FeedError::NotData),
            Some(Err(e)) => Err(e),
            None => Err(FeedError::Server(500)),
        }
    }
}

fn poll(id: u64, date: &str) -> Value {
    json!({"data_id": id.to_string(), "Date": date, "carState": "Sleeping", "state": "asleep", "vin": VIN})
}

fn setup() -> (tempfile::TempDir, Script, Poller<Script, MemSink>) {
    let (t, data, v) = vault();
    let store = Store::new(&data, v);
    let car = teslafi::AccountCar {
        vehicle: "fv1".into(),
        vin_prefix: Some("5YJ3E1EA0PF".into()),
        vin_tag: Some(store.vin_tag(&tesla::FullVin::new(VIN))),
        model: Some('3'),
        year: Some(2023),
        display_name: None,
        matched: Some(Match::Car { car: 7 }),
    };
    let a = Account {
        id: String::new(),
        label: "Made-up".into(),
        added_ms: NOW,
        version: 0,
        paused: false,
        time_zone: Some("UTC".into()),
        state: AccountState::Ok,
        last_ok_ms: None,
        last_error: None,
        cars: vec![car],
    };
    let id = store.add(a, &Secret::new(TOKEN)).unwrap().id;
    let script = Script::default();
    let sink = Arc::new(MemSink::default());
    let p = Poller::new(store, &id, script.clone(), sink, Cadence::default(), chrono_tz::Tz::UTC).unwrap();
    (t, script, p)
}

fn waiting(t: Ticket) -> oneshot::Receiver<PullOutcome> {
    match t {
        Ticket::Waiting(rx) => rx,
        Ticket::Done(o) => panic!("answered at once: {o:?}"),
    }
}

#[tokio::test]
async fn a_pull_reads_now_but_never_within_the_gap() {
    let (_t, script, mut p) = setup();
    script.push(Ok(poll(1, "2027-01-15 08:00:00")));
    let next = p.tick(NOW).await.unwrap();
    assert!(next >= NOW + 600_000, "asleep: ten minutes");
    let asked = script.asked();

    // two asks 2 s later: one read, not before 10 s after the last request
    let desk = p.pulls();
    let mut a = waiting(desk.ask(teslafi::poller::PULL_KEY, false, NOW + 2_000));
    let mut b = waiting(desk.ask(teslafi::poller::PULL_KEY, false, NOW + 2_000));
    let t = p.tick(NOW + 2_000).await.unwrap();
    assert_eq!(t, NOW + 10_000, "the 10 s gap holds");
    assert_eq!(script.asked(), asked, "nothing asked within the gap");
    script.push(Ok(poll(2, "2027-01-15 08:05:00")));
    p.tick(t).await.unwrap();
    assert_eq!(script.asked(), asked + 1, "the asks joined: one read");
    let (oa, ob) = (a.try_recv().unwrap(), b.try_recv().unwrap());
    assert_eq!(oa, ob);
    assert_eq!(oa.state, PullState::Read);
    assert_eq!(oa.code.as_deref(), Some("new_poll"));
    assert_eq!(oa.data_ms, Some(NOW + 300_000), "TeslaFi's own poll time (UTC)");
    assert!(!oa.wake);

    // within 15 s: that outcome again, nothing asked
    let Ticket::Done(again) = desk.ask(teslafi::poller::PULL_KEY, false, t + 5_000) else { panic!("asked again") };
    assert!(again.repeated);
    assert_eq!(script.asked(), asked + 1);

    // later, the same poll again: read, but TeslaFi had nothing newer
    let mut c = waiting(desk.ask(teslafi::poller::PULL_KEY, false, t + 20_000));
    script.push(Ok(poll(2, "2027-01-15 08:05:00")));
    p.tick(t + 20_000).await.unwrap();
    let oc = c.try_recv().unwrap();
    assert_eq!((oc.state, oc.code.as_deref()), (PullState::Read, Some("same_poll")));
}

#[tokio::test]
async fn a_pull_never_cuts_teslafis_wait_short() {
    let (_t, script, mut p) = setup();
    script.push(Err(FeedError::RateLimited { retry_after_s: Some(900) }));
    let next = p.tick(NOW).await.unwrap();
    assert!(next >= NOW + 900_000);
    let asked = script.asked();
    let mut rx = waiting(p.pulls().ask(teslafi::poller::PULL_KEY, false, NOW + 1_000));
    assert_eq!(p.tick(NOW + 1_000).await.unwrap(), next);
    let o = rx.try_recv().unwrap();
    assert_eq!(o.state, PullState::RateLimited, "{o:?}");
    assert!(o.until_ms.is_some_and(|t| t >= NOW + 900_000), "{o:?}");
    assert_eq!(script.asked(), asked, "nothing asked during TeslaFi's wait");
}
