//! The command service's counters (docs/car-control.md, G.3, G.4, D.5): what went to a car whose Sentry USB still has
//! fixed limits, the block after wrong passwords and codes, and the requests seen. Memory only: none of it is kept over
//! a restart.
//!
//! Sentry Mate limits no command by itself. A limit is one the owner set on the Sentry USB, which then refuses.

use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};

const MIN: u64 = 60_000;
const HOUR: u64 = 60 * MIN;

/// This many wrong T2 step checks of an account within [`FAIL_WINDOW_MS`] block its T2 commands for [`LOCK_MS`].
pub const MAX_FAILURES: usize = 5;
pub const FAIL_WINDOW_MS: u64 = HOUR;
pub const LOCK_MS: u64 = HOUR;
/// A request's `Idempotency-Key` is known this long.
pub const KEY_MS: u64 = 10 * MIN;

/// What goes in [`SENT_MS`] to a car whose Sentry USB still has fixed limits, Sentry Mate's own commands with it: that one
/// takes 10 a minute in all and counts a lock too (I.4). The others end at 8, so a lock always fits.
pub const SENT: usize = 8;
const SENT_MS: u64 = MIN + 2000;

/// Whether a command goes before all that wait, and is held back by nothing: a lock, and what stops something.
pub fn first(verb: &str, args: &Map<String, Value>) -> bool {
    match verb {
        "lock" | "trunk-stop" | "warmup-test-stop" => true,
        "tonneau" => args.get("action").and_then(Value::as_str) == Some("stop"),
        _ => false,
    }
}

/// What went to each car in the last minute.
#[derive(Default)]
pub struct Went(HashMap<String, VecDeque<u64>>);

impl Went {
    /// Something went to a car.
    pub fn went(&mut self, car: &str, now: u64) {
        let all = self.0.entry(car.to_string()).or_default();
        all.retain(|t| now.saturating_sub(*t) < SENT_MS);
        all.push_back(now);
    }

    /// How many more may go to a car before the last of its Sentry USB's own minute are left to [`first`], and when
    /// the next may (now, while some may).
    pub fn room(&self, car: &str, now: u64) -> (usize, u64) {
        let lately: Vec<u64> =
            self.0.get(car).into_iter().flatten().copied().filter(|t| now.saturating_sub(*t) < SENT_MS).collect();
        match lately.len().checked_sub(SENT) {
            Some(over) => (0, lately[over] + SENT_MS),
            None => (SENT - lately.len(), now),
        }
    }

    /// The server's clock was set back by `by`: what went stays as long ago as it was.
    pub fn set_back(&mut self, by: u64) {
        self.0.values_mut().flatten().for_each(|at| *at = at.saturating_sub(by));
    }
}

/// The wrong passwords and codes given with risky commands, by account.
#[derive(Default)]
pub struct StepFailures(HashMap<u64, (Vec<u64>, Option<u64>)>);

impl StepFailures {
    /// Until when the account's risky commands are blocked.
    pub fn locked(&self, account: u64, now: u64) -> Option<u64> {
        self.0.get(&account).and_then(|(_, until)| *until).filter(|u| *u > now)
    }

    /// One more: how many are left before the account is blocked, and until when it is when there is none.
    pub fn failed(&mut self, account: u64, now: u64) -> (usize, Option<u64>) {
        self.0.retain(|_, (at, until)| {
            at.last().is_some_and(|t| now.saturating_sub(*t) < FAIL_WINDOW_MS) || until.is_some_and(|u| u > now)
        });
        let (at, until) = self.0.entry(account).or_default();
        at.retain(|t| now.saturating_sub(*t) < FAIL_WINDOW_MS);
        at.push(now);
        if at.len() < MAX_FAILURES {
            return (MAX_FAILURES - at.len(), None);
        }
        at.clear();
        *until = Some(now + LOCK_MS);
        (0, *until)
    }

    /// The accounts blocked now, and until when.
    pub fn all_locked(&self, now: u64) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> =
            self.0.iter().filter_map(|(a, (_, u))| Some((*a, u.filter(|u| *u > now)?))).collect();
        out.sort_unstable();
        out
    }
}

/// The answers to the requests of the last [`KEY_MS`], by what account, car and `Idempotency-Key` make together
/// ([`carlink::keys::idem`]).
pub struct Keys<T>(HashMap<String, (T, u64)>);

impl<T> Default for Keys<T> {
    fn default() -> Keys<T> {
        Keys(HashMap::new())
    }
}

impl<T: Clone> Keys<T> {
    pub fn get(&self, of: &str, now: u64) -> Option<T> {
        self.0.get(of).filter(|s| now.saturating_sub(s.1) < KEY_MS).map(|s| s.0.clone())
    }

    /// `at_ms`: when it was answered (earlier than `now` for one read back after a restart).
    pub fn put(&mut self, of: String, answer: T, at_ms: u64, now: u64) {
        self.0.retain(|_, s| now.saturating_sub(s.1) < KEY_MS);
        self.0.insert(of, (answer, at_ms));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const NOW: u64 = 1_790_000_000_000;

    #[test]
    fn a_lock_and_the_stops_go_first() {
        let none = Map::new();
        let stop = Map::from_iter([("action".to_string(), "stop".into())]);
        assert!(["lock", "trunk-stop", "warmup-test-stop"].iter().all(|v| first(v, &none)) && first("tonneau", &stop));
        assert!(["unlock", "tonneau", "warmup-test-start", "wake"].iter().all(|v| !first(v, &none)));
    }

    #[test]
    fn what_goes_to_a_car_stays_below_the_fixed_limit_of_an_older_pi() {
        let mut b = Went::default();
        for i in 0..SENT as u64 {
            assert_eq!(b.room("c1", NOW + i * 1000), (SENT - i as usize, NOW + i * 1000));
            b.went("c1", NOW + i * 1000);
        }
        assert_eq!(b.room("c1", NOW + 59_000), (0, NOW + SENT_MS));
        assert_eq!(b.room("c1", NOW + SENT_MS), (1, NOW + SENT_MS));
        assert_eq!(b.room("c2", NOW).0, SENT);
        // a lock that went too only moves it on
        b.went("c1", NOW + 8000);
        assert_eq!(b.room("c1", NOW + 8000), (0, NOW + 1000 + SENT_MS));
    }

    #[test]
    fn a_clock_set_back_holds_nothing_back_for_longer() {
        let mut b = Went::default();
        (0..SENT).for_each(|_| b.went("c1", NOW));
        let back = NOW - 3 * HOUR;
        b.set_back(3 * HOUR);
        assert_eq!(b.room("c1", back + SENT_MS).0, SENT);
    }

    #[test]
    fn five_wrong_steps_in_an_hour_block_for_an_hour() {
        let mut f = StepFailures::default();
        assert_eq!((0..4).map(|i| f.failed(7, NOW + i)).collect::<Vec<_>>(), [4, 3, 2, 1].map(|n| (n, None)));
        assert!(f.failed(8, NOW).1.is_none() && f.locked(7, NOW).is_none());
        // (the first four are too long ago)
        assert!(f.failed(7, NOW + HOUR + 10).1.is_none());
        assert!((1..4).all(|i| f.failed(7, NOW + HOUR + 10 + i).1.is_none()));
        assert_eq!(f.failed(7, NOW + HOUR + 20), (0, Some(NOW + 2 * HOUR + 20)));
        assert_eq!(f.all_locked(NOW + HOUR + 20), [(7, NOW + 2 * HOUR + 20)]);
        assert!(f.locked(7, NOW + 2 * HOUR + 19).is_some() && f.locked(7, NOW + 2 * HOUR + 20).is_none());
        assert!(f.failed(7, NOW + 2 * HOUR + 21) == (4, None), "counted from nothing again");
    }

    #[test]
    fn a_request_is_known_for_ten_minutes() {
        let mut k = Keys::default();
        k.put("a".into(), "x", NOW, NOW);
        assert_eq!(k.get("a", NOW + KEY_MS - 1), Some("x"));
        assert!(k.get("a", NOW + KEY_MS).is_none() && k.get("b", NOW).is_none());
    }
}
