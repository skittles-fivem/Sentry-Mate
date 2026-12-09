//! "Pull now": an admin's ask to read a car right away, or to wake it and read it ("Wake and read"), handed to its
//! account's poller ([`crate::Poller`]), which does it between its own requests: still one request at a time per
//! account, never while Tesla's 429 wait (or the back-off after errors) runs, and never a second time for an ask
//! already under way.
//!
//! - A read ([`PullDesk::ask`] with `wake: false`) never wakes the car: when the list does not say it is online, the
//!   product list is asked once (it never wakes a car) and an asleep or offline car is answered as such.
//! - "Wake and read" sends Tesla's wake-up once, then looks at the product list after 2 s, 4 s, 8 s and every 16 s
//!   until the car is online (then reads it) or [`WAKE_WAIT_MS`] have gone by (then answers `waking`: the regular
//!   reads take it up once the car is online).
//! - An ask for a car that is being pulled now joins that pull (a read joins a wake too: the wake ends in a read). A
//!   new ask for a car pulled less than [`MIN_PULL_GAP_MS`] ago is answered with that pull's outcome (`repeated`),
//!   but for "Wake and read" after a plain read (it is another request).
//!
//! Nothing here is stored: the asks and the last outcome of each car live in memory only.

use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

/// A car is pulled at most this often (ms): an ask sooner is answered with the last pull's outcome.
pub const MIN_PULL_GAP_MS: u64 = 15_000;
/// How long "Wake and read" waits for the car to come online after the wake-up (ms).
pub const WAKE_WAIT_MS: u64 = 90_000;
/// The first look at the list after the wake-up (ms); each next one waits twice as long, up to [`WAKE_LOOK_MAX_MS`].
pub const WAKE_LOOK_FIRST_MS: u64 = 2_000;
pub const WAKE_LOOK_MAX_MS: u64 = 16_000;

/// How a pull went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    /// The car was read now (`data_ms`).
    Read,
    /// The car is asleep or offline: not read (a plain pull never wakes it).
    Asleep,
    /// The wake-up was sent, and the car was not online within [`WAKE_WAIT_MS`] (or is still waking).
    Waking,
    /// Not now: waiting after errors, or another pull of the car is under way.
    Busy,
    /// Tesla limits the account's requests (it answered 429): nothing is asked before `until_ms`.
    RateLimited,
    /// It failed (`code`, `message`).
    Failed,
}

impl PullState {
    pub fn word(self) -> &'static str {
        match self {
            PullState::Read => "read",
            PullState::Asleep => "asleep",
            PullState::Waking => "waking",
            PullState::Busy => "busy",
            PullState::RateLimited => "rate_limited",
            PullState::Failed => "failed",
        }
    }
}

/// What a pull answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullOutcome {
    pub state: PullState,
    /// When it was answered (the server's clock).
    pub at_ms: u64,
    /// "Wake and read" (the wake-up was asked for).
    pub wake: bool,
    /// What Tesla says the car is doing (`online`, `asleep`, `offline`, `unknown`), when known.
    pub car_state: Option<String>,
    /// The time of the data read (`read` only).
    pub data_ms: Option<u64>,
    /// Not asked again before this (`rate_limited`, `busy`).
    pub until_ms: Option<u64>,
    pub code: Option<String>,
    pub message: Option<String>,
    /// The outcome of a pull of this car less than [`MIN_PULL_GAP_MS`] ago, given again (nothing was asked).
    pub repeated: bool,
}

impl PullOutcome {
    pub fn new(state: PullState, at_ms: u64, wake: bool) -> PullOutcome {
        PullOutcome {
            state,
            at_ms,
            wake,
            car_state: None,
            data_ms: None,
            until_ms: None,
            code: None,
            message: None,
            repeated: false,
        }
    }

    /// With a code and plain words.
    pub fn said(mut self, code: &str, message: impl Into<String>) -> PullOutcome {
        self.code = Some(code.to_string());
        self.message = Some(message.into());
        self
    }
}

/// Where an ask is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    /// Not started.
    New,
    /// The car is online: `vehicle_data` next.
    Read,
    /// The wake-up was sent at `since_ms`; the list is looked at again at `next_ms`.
    Woken { since_ms: u64, next_ms: u64, step: u32 },
}

struct Ask {
    vehicle: String,
    wake: bool,
    phase: Phase,
    replies: Vec<oneshot::Sender<PullOutcome>>,
}

#[derive(Default)]
struct Desk {
    asks: Vec<Ask>,
    /// The last outcome of each vehicle.
    last: HashMap<String, PullOutcome>,
}

/// The asks of one account, shared by the service (which takes them) and the account's poller (which does them).
#[derive(Clone, Default)]
pub struct PullDesk(Arc<Mutex<Desk>>);

/// What an ask gets: the answer now, or one to wait for.
#[derive(Debug)]
pub enum Ticket {
    Done(PullOutcome),
    Waiting(oneshot::Receiver<PullOutcome>),
}

impl PullDesk {
    fn lock(&self) -> std::sync::MutexGuard<'_, Desk> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// An admin asks for `vehicle` (`tv1`) to be read now (`wake`: woken first when it sleeps). Joins a pull of it
    /// under way; within [`MIN_PULL_GAP_MS`] of the last one, that one's outcome.
    pub fn ask(&self, vehicle: &str, wake: bool, now_ms: u64) -> Ticket {
        self.ask_started(vehicle, wake, now_ms).0
    }

    /// [`PullDesk::ask`], and whether this ask started something: a new pull, or a read not started yet turned into
    /// a wake. False when it only joined a pull already asked for (or was answered at once), so that a wake asked
    /// again while it runs is not told (audited) twice.
    pub fn ask_started(&self, vehicle: &str, wake: bool, now_ms: u64) -> (Ticket, bool) {
        let mut d = self.lock();
        if let Some(a) = d.asks.iter_mut().find(|a| a.vehicle == vehicle) {
            let mut started = false;
            if wake && !a.wake {
                if a.phase != Phase::New {
                    let mut o = PullOutcome::new(PullState::Busy, now_ms, wake)
                        .said("pull_under_way", "A read of this car is under way: ask again in a moment.");
                    o.until_ms = Some(now_ms + MIN_PULL_GAP_MS);
                    return (Ticket::Done(o), false);
                }
                // not started yet: it becomes the wake (which ends in a read)
                a.wake = true;
                started = true;
            }
            let (tx, rx) = oneshot::channel();
            a.replies.push(tx);
            return (Ticket::Waiting(rx), started);
        }
        if let Some(last) = d.last.get(vehicle)
            && now_ms < last.at_ms.saturating_add(MIN_PULL_GAP_MS)
            && now_ms >= last.at_ms
            && (last.wake || !wake)
        {
            let mut o = last.clone();
            o.repeated = true;
            return (Ticket::Done(o), false);
        }
        let (tx, rx) = oneshot::channel();
        d.asks.push(Ask { vehicle: vehicle.to_string(), wake, phase: Phase::New, replies: vec![tx] });
        (Ticket::Waiting(rx), true)
    }

    /// Whether an ask waits.
    pub fn pending(&self) -> bool {
        !self.lock().asks.is_empty()
    }

    /// The first ask to do now: its vehicle, whether it wakes, and where it is.
    pub(crate) fn due(&self, now_ms: u64) -> Option<(String, bool, Phase)> {
        let d = self.lock();
        d.asks
            .iter()
            .find(|a| match a.phase {
                Phase::New | Phase::Read => true,
                Phase::Woken { next_ms, .. } => next_ms <= now_ms,
            })
            .map(|a| (a.vehicle.clone(), a.wake, a.phase))
    }

    /// When an ask is due next (none waits: `None`).
    pub(crate) fn next_ms(&self, now_ms: u64) -> Option<u64> {
        let d = self.lock();
        d.asks
            .iter()
            .map(|a| match a.phase {
                Phase::New | Phase::Read => now_ms,
                Phase::Woken { next_ms, .. } => next_ms,
            })
            .min()
    }

    pub(crate) fn set_phase(&self, vehicle: &str, phase: Phase) {
        if let Some(a) = self.lock().asks.iter_mut().find(|a| a.vehicle == vehicle) {
            a.phase = phase;
        }
    }

    /// The ask of `vehicle` is done: everyone who asked gets `outcome`, kept as the vehicle's last.
    pub fn finish(&self, vehicle: &str, mut outcome: PullOutcome) {
        let mut d = self.lock();
        let Some(i) = d.asks.iter().position(|a| a.vehicle == vehicle) else { return };
        let a = d.asks.swap_remove(i);
        outcome.wake = a.wake;
        for r in a.replies {
            let _ = r.send(outcome.clone());
        }
        d.last.insert(vehicle.to_string(), outcome);
    }

    /// Every ask is done with what `outcome` gives for its vehicle and wake (the account is not read now, or waits).
    pub fn finish_all(&self, outcome: impl Fn(&str, bool) -> PullOutcome) {
        let waiting: Vec<(String, bool)> = self.lock().asks.iter().map(|a| (a.vehicle.clone(), a.wake)).collect();
        for (v, wake) in waiting {
            self.finish(&v, outcome(&v, wake));
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const T: u64 = 1_800_000_000_000;

    fn waiting(t: Ticket) -> oneshot::Receiver<PullOutcome> {
        match t {
            Ticket::Waiting(rx) => rx,
            Ticket::Done(o) => panic!("answered at once: {o:?}"),
        }
    }

    fn done(t: Ticket) -> PullOutcome {
        match t {
            Ticket::Done(o) => o,
            Ticket::Waiting(_) => panic!("waits"),
        }
    }

    #[test]
    fn an_ask_under_way_is_joined_and_a_new_one_within_the_gap_gets_the_last_outcome() {
        let d = PullDesk::default();
        let mut a = waiting(d.ask("tv1", false, T));
        let mut b = waiting(d.ask("tv1", false, T + 1_000));
        assert_eq!(d.due(T + 1_000).map(|x| (x.0, x.1)), Some(("tv1".to_string(), false)));
        let mut o = PullOutcome::new(PullState::Read, T + 2_000, false);
        o.data_ms = Some(T + 2_000);
        d.finish("tv1", o.clone());
        assert_eq!(a.try_recv().unwrap(), o);
        assert_eq!(b.try_recv().unwrap(), o);
        assert!(!d.pending());
        // within the gap: the same outcome, said to be repeated; after it: a new pull
        let again = done(d.ask("tv1", false, T + 10_000));
        assert!(again.repeated);
        assert_eq!(again.data_ms, Some(T + 2_000));
        let _c = waiting(d.ask("tv1", false, T + 2_000 + MIN_PULL_GAP_MS));
    }

    #[test]
    fn wake_and_read_after_a_plain_read_is_a_new_ask_and_takes_over_one_not_started() {
        let d = PullDesk::default();
        let _a = waiting(d.ask("tv1", false, T));
        d.finish("tv1", PullOutcome::new(PullState::Asleep, T + 500, false));
        // a plain read within the gap: repeated; a wake: asked
        assert_eq!(done(d.ask("tv1", false, T + 1_000)).state, PullState::Asleep);
        let _w = waiting(d.ask("tv1", true, T + 1_000));
        assert_eq!(d.due(T + 1_000).map(|x| x.1), Some(true));
        // another car is its own ask
        let _x = waiting(d.ask("tv2", false, T + 1_000));
        // a read not started that a wake joins becomes the wake
        let d = PullDesk::default();
        let _r = waiting(d.ask("tv1", false, T));
        let _w = waiting(d.ask("tv1", true, T));
        assert_eq!(d.due(T).map(|x| x.1), Some(true));
        // one under way is not changed: the wake is told it is busy
        d.set_phase("tv1", Phase::Read);
        let d2 = PullDesk::default();
        let _r = waiting(d2.ask("tv1", false, T));
        d2.set_phase("tv1", Phase::Read);
        let b = done(d2.ask("tv1", true, T));
        assert_eq!(b.state, PullState::Busy);
        assert_eq!(b.until_ms, Some(T + MIN_PULL_GAP_MS));
    }

    #[test]
    fn only_an_ask_that_starts_or_turns_a_pull_into_a_wake_says_it_started() {
        let d = PullDesk::default();
        let (_w, started) = d.ask_started("tv1", true, T);
        assert!(started);
        // the same wake asked again (another admin, or the page asking again while it runs): joined
        let (_again, started) = d.ask_started("tv1", true, T + 25_000);
        assert!(!started);
        let (_read, started) = d.ask_started("tv1", false, T + 26_000);
        assert!(!started);
        // a read not started that a wake joins becomes the wake: that started it
        let d = PullDesk::default();
        let (_r, started) = d.ask_started("tv1", false, T);
        assert!(started);
        let (_w, started) = d.ask_started("tv1", true, T);
        assert!(started);
        // answered at once (within the gap): nothing started
        d.finish("tv1", PullOutcome::new(PullState::Waking, T + 1_000, true));
        let (t, started) = d.ask_started("tv1", true, T + 2_000);
        assert!(done(t).repeated);
        assert!(!started);
    }

    #[test]
    fn a_woken_ask_is_due_at_its_next_look() {
        let d = PullDesk::default();
        let _w = waiting(d.ask("tv1", true, T));
        d.set_phase("tv1", Phase::Woken { since_ms: T, next_ms: T + 2_000, step: 0 });
        assert!(d.due(T + 1_000).is_none());
        assert_eq!(d.next_ms(T + 1_000), Some(T + 2_000));
        assert!(d.due(T + 2_000).is_some());
        d.finish_all(|_, wake| PullOutcome::new(PullState::RateLimited, T + 2_000, wake));
        assert!(!d.pending());
        assert_eq!(d.next_ms(T + 3_000), None);
    }
}
