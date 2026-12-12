//! The command service's counters (docs/car-control.md, G.3, G.4, D.5): how many commands may go, the block after wrong
//! passwords and codes, and the requests seen. Memory only: none of it is kept over a restart.

use carlink::registry::{Group, Verb};
use std::collections::HashMap;

const MIN: u64 = 60_000;
const HOUR: u64 = 60 * MIN;

/// This many wrong T2 step checks of an account within [`FAIL_WINDOW_MS`] block its T2 commands for [`LOCK_MS`].
pub const MAX_FAILURES: usize = 5;
pub const FAIL_WINDOW_MS: u64 = HOUR;
pub const LOCK_MS: u64 = HOUR;
/// A request's `Idempotency-Key` is known this long.
pub const KEY_MS: u64 = 10 * MIN;

/// Whose commands count together.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Car(String),
    Wake(String),
    /// `honk` and `flash`.
    Alert(String),
    CarT2(String),
    Actor(String),
    ActorT2(String),
    /// Scheduled commands of a car.
    Scheduled(String),
    /// `sched-*` and `warmup-set`.
    SchedEdit(String),
    TestStart(String),
}

impl Key {
    /// So many in so long.
    fn limit(&self) -> (u32, u64) {
        match self {
            Key::Car(_) => (6, MIN),
            Key::Wake(_) => (1, MIN),
            Key::Alert(_) => (2, MIN),
            Key::CarT2(_) => (3, 10 * MIN),
            Key::Actor(_) => (10, MIN),
            Key::ActorT2(_) => (5, HOUR),
            Key::Scheduled(_) => (12, HOUR),
            Key::SchedEdit(_) => (20, HOUR),
            Key::TestStart(_) => (4, HOUR),
        }
    }
}

/// What a command counts against. `actor`: as its envelope names who asked.
pub fn keys(car: &str, actor: &str, scheduled: bool, verb: &Verb, tier: u8) -> Vec<Key> {
    let car = || car.to_string();
    let mut out = vec![Key::Car(car()), Key::Actor(actor.to_string())];
    match verb.name {
        "wake" => out.push(Key::Wake(car())),
        "honk" | "flash" => out.push(Key::Alert(car())),
        "warmup-test-start" => out.push(Key::TestStart(car())),
        _ => {}
    }
    if verb.group == Group::Schedules {
        out.push(Key::SchedEdit(car()));
    }
    if tier >= 2 {
        out.extend([Key::CarT2(car()), Key::ActorT2(actor.to_string())]);
    }
    if scheduled {
        out.push(Key::Scheduled(car()));
    }
    out
}

/// Token buckets: each starts full, and fills up again evenly.
#[derive(Default)]
pub struct Buckets(HashMap<Key, (f64, u64)>);

impl Buckets {
    /// The tokens of a key now.
    fn tokens(&self, key: &Key, now: u64) -> f64 {
        let (most, window) = key.limit();
        let most = f64::from(most);
        match self.0.get(key) {
            None => most,
            Some((left, at)) => (left + now.saturating_sub(*at) as f64 * most / window as f64).min(most),
        }
    }

    /// Whether one more may go; else in how many seconds. Takes nothing.
    pub fn check(&self, keys: &[Key], now: u64) -> Result<(), u64> {
        let wait = |k: &Key| {
            let (most, window) = k.limit();
            let missing = 1.0 - self.tokens(k, now);
            // (a hair under a whole token is one: they fill by fractions)
            (missing > 1e-6).then(|| (missing * window as f64 / f64::from(most) / 1000.0).ceil().max(1.0) as u64)
        };
        keys.iter().filter_map(wait).max().map_or(Ok(()), Err)
    }

    /// One went.
    pub fn take(&mut self, keys: &[Key], now: u64) {
        for k in keys {
            let left = (self.tokens(k, now) - 1.0).max(0.0);
            self.0.insert(k.clone(), (left, now));
        }
        if self.0.len() > 1000 {
            let full: Vec<Key> =
                self.0.keys().filter(|k| self.tokens(k, now) >= f64::from(k.limit().0)).cloned().collect();
            full.iter().for_each(|k| {
                self.0.remove(k);
            });
        }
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

    /// One more; whether that blocks the account now.
    pub fn failed(&mut self, account: u64, now: u64) -> bool {
        self.0.retain(|_, (at, until)| {
            at.last().is_some_and(|t| now.saturating_sub(*t) < FAIL_WINDOW_MS) || until.is_some_and(|u| u > now)
        });
        let (at, until) = self.0.entry(account).or_default();
        at.retain(|t| now.saturating_sub(*t) < FAIL_WINDOW_MS);
        at.push(now);
        if at.len() < MAX_FAILURES {
            return false;
        }
        at.clear();
        *until = Some(now + LOCK_MS);
        true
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
    use carlink::registry::row;

    const NOW: u64 = 1_790_000_000_000;

    /// How many go at once, and the wait then.
    fn at_once(verb: &str, tier: u8, scheduled: bool) -> (u32, u64) {
        let mut b = Buckets::default();
        for n in 0..100 {
            // (its own actor and car beside the key looked at)
            let k = keys("c1", "u-1", scheduled, row(verb).unwrap(), tier);
            if let Err(wait) = b.check(&k, NOW) {
                return (n, wait);
            }
            b.take(&k, NOW);
        }
        (100, 0)
    }

    #[test]
    fn each_limit_is_the_contracts() {
        assert_eq!(at_once("climate-on", 0, false), (6, 10));
        assert_eq!(at_once("wake", 0, false), (1, 60));
        assert_eq!(at_once("honk", 1, false), (2, 30));
        assert_eq!(at_once("unlock", 2, false), (3, 200));
        assert_eq!(at_once("warmup-test-start", 0, false), (4, 900));
        let only = |k: Key| {
            let mut b = Buckets::default();
            let one = [k];
            (0..100).find(|_| b.check(&one, NOW).is_err() || (b.take(&one, NOW), false).1).unwrap()
        };
        let c = || "c1".to_string();
        assert_eq!(only(Key::Actor(c())), 10);
        assert_eq!(only(Key::ActorT2(c())), 5);
        assert_eq!(only(Key::Scheduled(c())), 12);
        assert_eq!(only(Key::SchedEdit(c())), 20);
        assert!(keys("c1", "sched-1", true, row("lock").unwrap(), 0).contains(&Key::Scheduled(c())));
        assert!(keys("c1", "u-1", false, row("warmup-set").unwrap(), 0).contains(&Key::SchedEdit(c())));
        assert!(!keys("c1", "u-1", false, row("warmup-test-stop").unwrap(), 0).contains(&Key::SchedEdit(c())));
    }

    #[test]
    fn a_token_comes_back_after_the_wait_that_was_said() {
        let mut b = Buckets::default();
        let k = [Key::Alert("c1".into())];
        b.take(&k, NOW);
        b.take(&k, NOW);
        let wait = b.check(&k, NOW).unwrap_err();
        assert!(b.check(&k, NOW + wait * 1000 - 1000).is_err());
        assert_eq!(b.check(&k, NOW + wait * 1000), Ok(()));
        assert_eq!(b.check(&[Key::Alert("c2".into())], NOW), Ok(()), "another car's are its own");
    }

    #[test]
    fn five_wrong_steps_in_an_hour_block_for_an_hour() {
        let mut f = StepFailures::default();
        assert!((0..4).all(|i| !f.failed(7, NOW + i)));
        assert!(!f.failed(8, NOW) && f.locked(7, NOW).is_none());
        // (the first four are too long ago)
        assert!(!f.failed(7, NOW + HOUR + 10));
        assert!((1..4).all(|i| !f.failed(7, NOW + HOUR + 10 + i)));
        assert!(f.failed(7, NOW + HOUR + 20));
        assert_eq!(f.all_locked(NOW + HOUR + 20), [(7, NOW + 2 * HOUR + 20)]);
        assert!(f.locked(7, NOW + 2 * HOUR + 19).is_some() && f.locked(7, NOW + 2 * HOUR + 20).is_none());
        assert!(!f.failed(7, NOW + 2 * HOUR + 21), "counted from nothing again");
    }

    #[test]
    fn a_request_is_known_for_ten_minutes() {
        let mut k = Keys::default();
        k.put("a".into(), "x", NOW, NOW);
        assert_eq!(k.get("a", NOW + KEY_MS - 1), Some("x"));
        assert!(k.get("a", NOW + KEY_MS).is_none() && k.get("b", NOW).is_none());
    }
}
