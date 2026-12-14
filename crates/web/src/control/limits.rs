//! The command service's counters (docs/car-control.md, G.3, G.4, D.5): how many commands may go, the block after wrong
//! passwords and codes, and the requests seen. Memory only: none of it is kept over a restart.
//!
//! What only makes the car safer ([`first`]: lock and the stops) is never held back for what else was sent. All that
//! goes to a car together stays below what its Sentry USB takes in a minute, with room left for one of those.

use carlink::registry::{Group, Verb};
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

/// What goes to one car in [`SENT_MS`], Sentry Mate's own commands with it: its Sentry USB takes 10 a minute in all
/// (I.4). People's other commands end at 8, so a lock always fits.
pub const SENT: usize = 8;
const SENT_MS: u64 = MIN + 2000;
/// A command counts here from its press, and at the Sentry USB from when it came there.
const LATER_MS: u64 = 20_000;

/// Whether a command goes before all that wait, and is not counted with the others: a lock, and what stops something.
pub fn first(verb: &str, args: &Map<String, Value>) -> bool {
    match verb {
        "lock" | "trunk-stop" | "warmup-test-stop" => true,
        "tonneau" => args.get("action").and_then(Value::as_str) == Some("stop"),
        _ => false,
    }
}

/// Whose commands count together.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Car(String),
    /// What goes first ([`first`]): only so that nobody fills the history with it.
    First(String),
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
    /// What the Sentry USB itself takes of these in any so long (I.4), with a little more time: one may wait here before
    /// it goes out, and counts there from then. The evenly filled buckets alone would let more through.
    fn window(&self) -> Option<(usize, u64)> {
        match self {
            Key::Alert(_) => Some((4, 10 * MIN + LATER_MS)),
            Key::CarT2(_) => Some((6, HOUR + LATER_MS)),
            _ => None,
        }
    }

    /// So many in so long.
    fn limit(&self) -> (u32, u64) {
        match self {
            Key::Car(_) => (SENT as u32, MIN),
            Key::First(_) => (20, MIN),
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
pub fn keys(car: &str, actor: &str, scheduled: bool, verb: &Verb, args: &Map<String, Value>, tier: u8) -> Vec<Key> {
    let car = || car.to_string();
    if first(verb.name, args) {
        return vec![Key::First(car())];
    }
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

/// Token buckets: each starts full, and fills up again evenly. Beside them, what went to each car in the last minute,
/// and when those of a key with a [`Key::window`] went.
#[derive(Default)]
pub struct Buckets(HashMap<Key, (f64, u64)>, HashMap<String, VecDeque<u64>>, HashMap<Key, VecDeque<u64>>);

impl Buckets {
    /// Something went to a car.
    pub fn went(&mut self, car: &str, now: u64) {
        let all = self.1.entry(car.to_string()).or_default();
        all.retain(|t| now.saturating_sub(*t) < SENT_MS);
        all.push_back(now);
    }

    /// How many more may go to a car before the last of its Sentry USB's own minute are left to [`first`], and when
    /// the next may (now, while some may).
    pub fn room(&self, car: &str, now: u64) -> (usize, u64) {
        let lately: Vec<u64> =
            self.1.get(car).into_iter().flatten().copied().filter(|t| now.saturating_sub(*t) < SENT_MS).collect();
        match lately.len().checked_sub(SENT) {
            Some(over) => (0, lately[over] + SENT_MS),
            None => (SENT - lately.len(), now),
        }
    }

    /// How many more may go that count against all of `keys`, and when the next may (`None`: now).
    pub fn left(&self, keys: &[Key], now: u64) -> (u64, Option<u64>) {
        let of = |k: &Key| {
            let tokens = (self.tokens(k, now) + 1e-6) as u64;
            k.window().map_or(tokens, |(most, _)| tokens.min(most.saturating_sub(self.lately(k, now).len()) as u64))
        };
        let left = keys.iter().map(of).min().unwrap_or(u64::MAX);
        (left, self.check(keys, now).err().map(|s| now + s * 1000))
    }

    /// The server's clock was set back by `by`: what was counted stays as long ago as it was.
    pub fn set_back(&mut self, by: u64) {
        self.0.values_mut().for_each(|(_, at)| *at = at.saturating_sub(by));
        self.1.values_mut().chain(self.2.values_mut()).flatten().for_each(|at| *at = at.saturating_sub(by));
    }

    /// When those that still count in the window of a key went, the oldest first.
    fn lately(&self, key: &Key, now: u64) -> Vec<u64> {
        let Some((_, long)) = key.window() else { return Vec::new() };
        self.2.get(key).into_iter().flatten().copied().filter(|t| now.saturating_sub(*t) < long).collect()
    }

    /// One of before the last start of the server went at `at`: it still counts in the windows.
    pub fn went_before(&mut self, keys: &[Key], at: u64) {
        for k in keys.iter().filter(|k| k.window().is_some()) {
            self.2.entry(k.clone()).or_default().push_back(at);
        }
    }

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
            let evenly =
                (missing > 1e-6).then(|| (missing * window as f64 / f64::from(most) / 1000.0).ceil().max(1.0) as u64);
            let all = self.lately(k, now);
            let full = k.window().and_then(|(most, long)| {
                let first = all.get(all.len().checked_sub(most)?)?;
                Some((first + long).saturating_sub(now).div_ceil(1000).max(1))
            });
            evenly.max(full)
        };
        keys.iter().filter_map(wait).max().map_or(Ok(()), Err)
    }

    /// One that was taken did not go after all.
    pub fn give_back(&mut self, keys: &[Key], now: u64) {
        for k in keys {
            let left = (self.tokens(k, now) + 1.0).min(f64::from(k.limit().0));
            self.0.insert(k.clone(), (left, now));
            if let Some(all) = self.2.get_mut(k) {
                all.pop_back();
            }
        }
    }

    /// One went.
    pub fn take(&mut self, keys: &[Key], now: u64) {
        for k in keys {
            let left = (self.tokens(k, now) - 1.0).max(0.0);
            self.0.insert(k.clone(), (left, now));
            if let Some((_, long)) = k.window() {
                let all = self.2.entry(k.clone()).or_default();
                all.retain(|t| now.saturating_sub(*t) < long);
                all.push_back(now);
            }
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
    use carlink::registry::row;

    const NOW: u64 = 1_790_000_000_000;

    /// How many go at once, and the wait then.
    fn at_once(verb: &str, tier: u8, scheduled: bool) -> (u32, u64) {
        let mut b = Buckets::default();
        for n in 0..100 {
            // (its own actor and car beside the key looked at)
            let k = keys("c1", "u-1", scheduled, row(verb).unwrap(), &Map::new(), tier);
            if let Err(wait) = b.check(&k, NOW) {
                return (n, wait);
            }
            b.take(&k, NOW);
        }
        (100, 0)
    }

    #[test]
    fn each_limit_is_the_contracts() {
        assert_eq!(at_once("climate-on", 0, false), (8, 8));
        assert_eq!(at_once("lock", 0, false).0, 20, "a lock is not counted with the others");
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
        let none = Map::new();
        let keys = |who, scheduled, verb| keys("c1", who, scheduled, row(verb).unwrap(), &none, 0);
        assert!(keys("sched-1", true, "climate-on").contains(&Key::Scheduled(c())));
        assert!(keys("u-1", false, "warmup-set").contains(&Key::SchedEdit(c())));
        assert_eq!(keys("u-1", false, "warmup-test-stop"), [Key::First(c())]);
        let stop = Map::from_iter([("action".to_string(), "stop".into())]);
        assert!(first("tonneau", &stop) && !first("tonneau", &none) && first("trunk-stop", &none));
        assert!(!first("unlock", &none));
    }

    #[test]
    fn what_goes_to_a_car_stays_below_what_its_pi_takes() {
        let mut b = Buckets::default();
        for i in 0..SENT as u64 {
            assert_eq!(b.room("c1", NOW + i * 1000), (SENT - i as usize, NOW + i * 1000));
            b.went("c1", NOW + i * 1000);
        }
        // (the bucket refills evenly: alone it would let twelve through in this minute)
        assert_eq!(b.room("c1", NOW + 59_000), (0, NOW + SENT_MS));
        assert_eq!(b.room("c1", NOW + SENT_MS), (1, NOW + SENT_MS));
        assert_eq!(b.room("c2", NOW).0, SENT);
        // a lock that went too only moves it on
        b.went("c1", NOW + 8000);
        assert_eq!(b.room("c1", NOW + 8000), (0, NOW + 1000 + SENT_MS));
    }

    #[test]
    fn a_clock_set_back_holds_nothing_back_for_longer() {
        let mut b = Buckets::default();
        let k = [Key::Wake("c1".into())];
        b.take(&k, NOW);
        (0..SENT).for_each(|_| b.went("c1", NOW));
        let back = NOW - 3 * HOUR;
        b.set_back(3 * HOUR);
        assert_eq!(b.left(&k, back), (0, Some(back + MIN)));
        assert_eq!(b.left(&k, back + MIN), (1, None));
        assert_eq!(b.room("c1", back + SENT_MS).0, SENT);
    }

    #[test]
    fn no_more_go_in_any_window_than_the_pi_takes() {
        // (pressed as soon as the bucket lets one through, for two hours)
        for (key, most, long) in [(Key::Alert("c1".into()), 4, 10 * MIN), (Key::CarT2("c1".into()), 6, HOUR)] {
            let (mut b, k, mut went) = (Buckets::default(), [key], Vec::new());
            for now in (NOW..NOW + 2 * HOUR).step_by(1000) {
                let (left, next) = b.left(&k, now);
                assert_eq!(left == 0, next.is_some(), "what is said is what is done");
                if b.check(&k, now).is_ok() {
                    b.take(&k, now);
                    went.push(now);
                }
            }
            let in_any = went.iter().map(|t| went.iter().filter(|u| (*t..*t + long).contains(*u)).count()).max();
            assert_eq!(in_any, Some(most), "{k:?}");
        }
        // what went before a restart still counts, and one that did not go after all does not
        let (mut b, k) = (Buckets::default(), [Key::CarT2("c1".into())]);
        (0..5).for_each(|i| b.went_before(&k, NOW - HOUR / 2 + i));
        assert_eq!(b.left(&k, NOW), (1, None));
        b.take(&k, NOW);
        assert_eq!(b.left(&k, NOW), (0, Some(NOW + HOUR / 2 + LATER_MS)));
        b.give_back(&k, NOW);
        assert_eq!(b.left(&k, NOW), (1, None));
    }

    #[test]
    fn one_that_did_not_go_is_not_counted() {
        let mut b = Buckets::default();
        let k = [Key::CarT2("c1".into()), Key::ActorT2("u-1".into())];
        (0..3).for_each(|_| b.take(&k, NOW));
        assert_eq!(b.left(&k, NOW), (0, Some(NOW + 200_000)));
        b.give_back(&k, NOW);
        assert_eq!(b.left(&k, NOW), (1, None));
        b.give_back(&k, NOW);
        b.give_back(&k, NOW);
        b.give_back(&k, NOW);
        assert_eq!(b.left(&k, NOW), (3, None), "never more than there are");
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
