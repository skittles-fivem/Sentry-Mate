//! "Pull now" and "Wake and read" through the poller, on a virtual clock against a fake Tesla with no network: a
//! plain pull never wakes the car (an asleep one is told so), a wake is sent only when asked and then looked at with
//! growing gaps up to 90 s, a pull under way is joined, a pull within 15 s of the last gets its outcome again, and
//! Tesla's 429 wait is never cut short. Everything is made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{MemSink, parked_data, vault};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tesla::stream::{StreamHandle, Streamer};
use tesla::{
    Account, AccountCar, AccountState, ApiError, AuthError, CarState, Credentials, FullVin, Match, Poller,
    PullOutcome, PullState, Secret, Store, Tesla, Ticket, Tokens, Vehicle,
};
use tokio::sync::oneshot;

const T0: u64 = 1_800_000_000_000;

#[derive(Default)]
struct World {
    calls: Vec<(u64, String)>,
    now: u64,
    state: Option<CarState>,
    /// After a wake-up, the car is online from this many list looks on.
    online_after_looks: Option<u32>,
    looks_since_wake: u32,
    woken: bool,
    list_errors: Vec<ApiError>,
}

#[derive(Clone, Default)]
struct FakeTesla(Arc<Mutex<World>>);

impl FakeTesla {
    fn calls(&self, what: &str) -> Vec<u64> {
        self.0.lock().unwrap().calls.iter().filter(|(_, w)| w == what).map(|(t, _)| *t).collect()
    }
    fn set(&self, f: impl FnOnce(&mut World)) {
        f(&mut self.0.lock().unwrap());
    }
}

impl Tesla for FakeTesla {
    async fn products(&self, _access: &Secret) -> Result<Vec<Vehicle>, ApiError> {
        let mut w = self.0.lock().unwrap();
        let now = w.now;
        w.calls.push((now, "list".into()));
        if !w.list_errors.is_empty() {
            return Err(w.list_errors.remove(0));
        }
        if w.woken {
            w.looks_since_wake += 1;
            if w.online_after_looks.is_some_and(|n| w.looks_since_wake >= n) {
                w.state = Some(CarState::Online);
            }
        }
        Ok(vec![Vehicle {
            id: "1001".into(),
            vehicle_id: Some("501".into()),
            vin: Some(FullVin::new(common::VIN_A)),
            display_name: Some("Made-up three".into()),
            state: w.state.unwrap_or(CarState::Asleep),
        }])
    }

    async fn vehicle_data(&self, _access: &Secret, id: &str, location: bool) -> Result<Value, ApiError> {
        let mut w = self.0.lock().unwrap();
        let now = w.now;
        w.calls.push((now, if location { "data+location".into() } else { "data".into() }));
        assert_eq!(id, "1001");
        // never asked of a car that is not online: that would be a wake-up attempt
        assert_eq!(w.state, Some(CarState::Online), "vehicle_data asked of a car that is not online");
        let mut d = parked_data();
        d["drive_state"]["timestamp"] = json!(now);
        Ok(d)
    }

    async fn refresh(&self, _refresh: &Secret) -> Result<Tokens, AuthError> {
        self.0.lock().unwrap().calls.push((0, "refresh".into()));
        Err(AuthError::Refused)
    }

    async fn wake_up(&self, _access: &Secret, id: &str) -> Result<CarState, ApiError> {
        let mut w = self.0.lock().unwrap();
        let now = w.now;
        w.calls.push((now, "wake_up".into()));
        assert_eq!(id, "1001");
        w.woken = true;
        w.looks_since_wake = 0;
        Ok(CarState::Unknown)
    }
}

struct NoStreams;

impl Streamer for NoStreams {
    fn open(&self, _tag: &str, _access: &Secret) -> Option<StreamHandle> {
        None
    }
}

struct Rig {
    _t: tempfile::TempDir,
    tesla: FakeTesla,
    p: Poller<FakeTesla, MemSink, NoStreams>,
    now: u64,
}

fn rig(state: CarState) -> Rig {
    let (t, data, v) = vault();
    let store = Store::new(&data, v);
    let account = Account {
        id: String::new(),
        label: "Test".into(),
        region: tesla::Region::Global,
        redirect: tesla::Redirect::App,
        added_ms: T0,
        version: 0,
        paused: false,
        location: tesla::Location::default(),
        state: AccountState::Ok,
        last_ok_ms: None,
        last_error: None,
        cars: vec![AccountCar {
            vehicle: "tv1".into(),
            tesla_id: "1001".into(),
            tesla_vehicle_id: Some("501".into()),
            vin_prefix: Some("5YJ3E1EA0PF".into()),
            vin_tag: None,
            model: Some('3'),
            year: Some(2023),
            display_name: Some("Made-up three".into()),
            matched: Some(Match::Car { car: 7 }),
        }],
    };
    let creds = Credentials {
        refresh: Secret::new("rt-0"),
        access: Some(Secret::new("at-0")),
        access_expires_ms: T0 + 8 * 3_600_000,
    };
    store.add(account, &creds).unwrap();
    let tesla = FakeTesla::default();
    tesla.set(|w| {
        w.state = Some(state);
        w.now = T0;
    });
    let sink = Arc::new(MemSink::default());
    let p = Poller::new(store, "ta1", tesla.clone(), sink, NoStreams, tesla::Cadence::default()).unwrap();
    Rig { _t: t, tesla, p, now: T0 }
}

impl Rig {
    async fn run(&mut self, until: u64) {
        let end = T0 + until;
        while self.now < end {
            self.tesla.set(|w| w.now = self.now);
            let next = self.p.tick(self.now).await.expect("account still there");
            assert!(next > self.now, "the poller must move on");
            self.now = next.min(end);
        }
    }

    /// Asks at the rig's time now; the receiver to wait on.
    fn ask(&self, wake: bool) -> oneshot::Receiver<PullOutcome> {
        match self.p.pulls().ask("tv1", wake, self.now) {
            Ticket::Waiting(rx) => rx,
            Ticket::Done(o) => panic!("answered at once: {o:?}"),
        }
    }
}

#[tokio::test]
async fn a_plain_pull_of_an_asleep_car_asks_the_list_only_and_says_it_sleeps() {
    let mut r = rig(CarState::Asleep);
    r.run(1_000).await;
    let lists_before = r.tesla.calls("list").len();
    let mut rx = r.ask(false);
    r.run(2_000).await;
    let o = rx.try_recv().unwrap();
    assert_eq!(o.state, PullState::Asleep);
    assert_eq!(o.car_state.as_deref(), Some("asleep"));
    assert!(!o.wake);
    assert_eq!(r.tesla.calls("list").len(), lists_before + 1, "one look at the list for the pull");
    assert!(r.tesla.calls("wake_up").is_empty(), "a plain pull never wakes the car");
    assert!(r.tesla.calls("data").is_empty() && r.tesla.calls("data+location").is_empty());
    // within 15 s: the same answer again, nothing asked
    let again = r.p.pulls().ask("tv1", false, r.now);
    let Ticket::Done(o2) = again else { panic!("asked again within the gap") };
    assert!(o2.repeated);
    assert_eq!(o2.state, PullState::Asleep);
}

#[tokio::test]
async fn a_plain_pull_of_an_online_car_reads_it_now() {
    let mut r = rig(CarState::Online);
    // the first look reads it; then it is idle (next read a minute later)
    r.run(5_000).await;
    let reads = r.tesla.calls("data").len() + r.tesla.calls("data+location").len();
    let mut rx = r.ask(false);
    let asked = r.now;
    r.run(6_000).await;
    let o = rx.try_recv().unwrap();
    assert_eq!(o.state, PullState::Read);
    assert_eq!(o.data_ms, Some(asked));
    assert_eq!(r.tesla.calls("data").len() + r.tesla.calls("data+location").len(), reads + 1);
}

#[tokio::test]
async fn wake_and_read_wakes_once_looks_with_growing_gaps_and_reads() {
    let mut r = rig(CarState::Asleep);
    r.tesla.set(|w| w.online_after_looks = Some(3));
    r.run(1_000).await;
    let mut rx = r.ask(true);
    let asked = r.now;
    r.run(60_000).await;
    let o = rx.try_recv().unwrap();
    assert_eq!(o.state, PullState::Read, "{o:?}");
    assert!(o.wake);
    let wakes = r.tesla.calls("wake_up");
    assert_eq!(wakes, vec![asked], "one wake-up, when asked");
    // the looks after the wake: 2 s, then 4 s, then 8 s later (the cadence's own list every 30 s may come between)
    let looks: Vec<u64> = r.tesla.calls("list").into_iter().filter(|t| *t > asked).take(3).collect();
    assert_eq!(looks.first().copied(), Some(asked + 2_000), "{looks:?}");
    assert!(looks.windows(2).all(|w| w[1] > w[0]));
    assert!(o.data_ms.is_some_and(|t| t >= asked + 2_000 + 4_000));
}

#[tokio::test]
async fn wake_and_read_gives_up_waiting_after_90_seconds() {
    let mut r = rig(CarState::Asleep);
    r.run(1_000).await;
    let mut rx = r.ask(true);
    let asked = r.now;
    r.run(1_000 + 120_000).await;
    let o = rx.try_recv().unwrap();
    assert_eq!(o.state, PullState::Waking, "{o:?}");
    assert!(o.at_ms >= asked + 90_000 && o.at_ms <= asked + 90_000 + 16_000, "{o:?}");
    assert_eq!(r.tesla.calls("wake_up").len(), 1, "the wake-up is sent once");
    assert!(r.tesla.calls("data").is_empty() && r.tesla.calls("data+location").is_empty());
}

#[tokio::test]
async fn two_asks_make_one_pull_and_a_wake_after_a_read_is_its_own() {
    let mut r = rig(CarState::Asleep);
    r.run(1_000).await;
    let mut a = r.ask(false);
    let mut b = r.ask(false);
    let lists = r.tesla.calls("list").len();
    r.run(2_000).await;
    let (oa, ob) = (a.try_recv().unwrap(), b.try_recv().unwrap());
    assert_eq!(oa, ob);
    assert_eq!(r.tesla.calls("list").len(), lists + 1, "joined, not asked twice");
    // "Wake and read" right after: not the read's answer, a wake
    let _w = r.ask(true);
    r.run(3_000).await;
    assert_eq!(r.tesla.calls("wake_up").len(), 1);
}

#[tokio::test]
async fn a_pull_never_cuts_teslas_wait_short() {
    let mut r = rig(CarState::Asleep);
    r.tesla.set(|w| w.list_errors.push(ApiError::RateLimited { retry_after_s: Some(600) }));
    r.run(1_000).await;
    let calls = r.tesla.0.lock().unwrap().calls.len();
    let mut rx = r.ask(true);
    r.run(2_000).await;
    let o = rx.try_recv().unwrap();
    assert_eq!(o.state, PullState::RateLimited, "{o:?}");
    assert!(o.until_ms.is_some_and(|t| t >= T0 + 600_000), "{o:?}");
    assert_eq!(r.tesla.0.lock().unwrap().calls.len(), calls, "nothing asked during Tesla's wait");
    assert!(r.tesla.calls("wake_up").is_empty());
}
