//! What was last sent for recently published cars on this connection, so a car's unchanged values (tire pressures,
//! odometer while parked) aren't sent again with every update. Bounded however many cars there are: two generations
//! of at most half the size each; when the newer fills, the older is dropped whole and the newer becomes the older,
//! so lookups and inserts stay O(1) and the cars used least recently fall out. Cars that take turns are all
//! remembered while there are at most half the size of them. A car that fell out costs only one full send of its
//! values (retained topics, so sending again is harmless).

use crate::render::Field;
use model::CarId;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Hashes of the payloads last sent to each topic of a car (0: nothing sent yet on this connection).
#[derive(Debug, Clone)]
pub(crate) struct Sent {
    /// Of the car's name and model, when its discovery configs were sent.
    pub discovery: u64,
    pub fields: [u64; Field::COUNT],
    /// The fields an earlier connection of this run left a value on (a bit by [`Field::index`]): one no longer known
    /// on this connection is cleared, as on the one that sent it, though nothing was sent on this one yet.
    pub left: u128,
    /// The fields this run ever sent anything on, a clear included (a bit each, as `left`): those the broker may hold
    /// a value of when it did not confirm what was sent last ([`SentCache::unconfirmed`]).
    pub touched: u128,
}

const _: () = assert!(Field::COUNT <= 128, "Sent::left and Sent::touched have a bit for each field");

impl Default for Sent {
    fn default() -> Sent {
        Sent { discovery: 0, fields: [0; Field::COUNT], left: 0, touched: 0 }
    }
}

impl Sent {
    /// Whether an earlier connection left a value on `field`'s topic.
    pub fn left_on(&self, field: Field) -> bool {
        self.left >> field.index() & 1 == 1
    }

    /// The record a new connection starts with: nothing sent on it, and the values the old ones left (what was sent
    /// last and not empty, and what was left before and not sent since).
    fn carried_over(&self) -> Sent {
        let empty = fingerprint(&"");
        let mut left = 0u128;
        for (i, &h) in self.fields.iter().enumerate() {
            let on = if h == 0 { self.left >> i & 1 == 1 } else { h != empty };
            left |= u128::from(on) << i;
        }
        Sent { left, touched: self.touched, ..Sent::default() }
    }
}

/// A stable 64-bit hash, never 0 (0 means "not sent").
pub(crate) fn fingerprint(v: &impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish().max(1)
}

#[derive(Debug)]
pub(crate) struct SentCache {
    hot: HashMap<CarId, Sent>,
    cold: HashMap<CarId, Sent>,
    half: usize,
}

impl SentCache {
    /// Holds at most `cap` cars (at least 2).
    pub fn new(cap: usize) -> SentCache {
        let half = (cap / 2).max(1);
        SentCache { hot: HashMap::new(), cold: HashMap::new(), half }
    }

    /// The car's record, made empty if it isn't remembered.
    pub fn entry(&mut self, car: CarId) -> &mut Sent {
        if !self.hot.contains_key(&car) {
            let sent = self.cold.remove(&car).unwrap_or_default();
            if self.hot.len() >= self.half {
                self.cold = std::mem::take(&mut self.hot);
            }
            self.hot.insert(car, sent);
        }
        self.hot.entry(car).or_default()
    }

    pub fn forget(&mut self, car: CarId) {
        self.hot.remove(&car);
        self.cold.remove(&car);
    }

    /// The connection dropped before the broker confirmed all it was sent of `car`: a clear among it may never have
    /// arrived (nor one sent before a round of everything again on that connection), so every field this run sent
    /// anything on counts as left with a value, and one unknown on the next connection is cleared there.
    pub fn unconfirmed(&mut self, car: CarId) {
        if let Some(s) = self.hot.get_mut(&car).or_else(|| self.cold.get_mut(&car)) {
            *s = Sent { left: s.left | s.touched, touched: s.touched, ..Sent::default() };
        }
    }

    /// A new connection (or a round of everything again): nothing counts as sent on it, so every value goes out again,
    /// but the cars keep which values the earlier ones left, so one that went unknown meanwhile (the link was down
    /// when the charge ended) is still cleared. A car that fell out of the cache has lost that too.
    pub fn clear(&mut self) {
        for s in self.hot.values_mut().chain(self.cold.values_mut()) {
            *s = s.carried_over();
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.hot.len() + self.cold.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_recent_cars() {
        let mut c = SentCache::new(4);
        c.entry(1).fields[0] = 11;
        c.entry(2).fields[0] = 22;
        // hot is full (2): car 3 moves 1 and 2 to cold
        c.entry(3).fields[0] = 33;
        assert_eq!(c.entry(1).fields[0], 11, "found in cold and brought back");
        assert_eq!(c.len(), 3);
        c.entry(4); // hot full again: the cold generation (car 2) is dropped
        c.entry(5);
        assert_eq!(c.entry(2).fields[0], 0, "fell out: sent in full again");
        c.forget(5);
        c.clear();
        assert_eq!(c.entry(1).fields[0], 0, "nothing sent on the new connection");
    }

    #[test]
    fn a_new_connection_keeps_what_the_old_ones_left() {
        let mut c = SentCache::new(4);
        let (soc, power, kind) = (Field::Soc.index(), Field::Power.index(), Field::ChargeKind.index());
        c.entry(1).fields[soc] = fingerprint(&"80");
        c.entry(1).fields[power] = fingerprint(&"");
        c.clear();
        let s = c.entry(1);
        assert_eq!(s.fields, [0; Field::COUNT]);
        assert!(s.left_on(Field::Soc), "a value was left");
        assert!(!s.left_on(Field::Power) && !s.left_on(Field::ChargeKind), "cleared, or never sent");
        // a connection that sends nothing of it keeps it, one that sends it empty clears it
        s.fields[kind] = fingerprint(&"dc");
        c.clear();
        let s = c.entry(1);
        assert!(s.left_on(Field::Soc) && s.left_on(Field::ChargeKind));
        s.fields[soc] = fingerprint(&"");
        c.clear();
        assert!(!c.entry(1).left_on(Field::Soc) && c.entry(1).left_on(Field::ChargeKind));
    }

    #[test]
    fn bounded_with_2000_cars() {
        let mut c = SentCache::new(256);
        for round in 0..3u64 {
            for car in 0..2_000 {
                c.entry(car).fields[1] = round + 1;
                assert!(c.len() <= 256, "{}", c.len());
            }
        }
        // the cars used last are still there
        assert_eq!(c.entry(1_999).fields[1], 3);
    }

    #[test]
    fn thousands_of_cars_taking_turns_stay_remembered_with_the_default_limit() {
        // cars update in turn (each every minute or so), so a car comes back only after every other active car: the
        // default has to hold a whole round of thousands of cars, or every update sends everything again (all values
        // and some 24 Home Assistant configs per car)
        let mut c = SentCache::new(crate::Limits::default().cache_cars);
        let cars = 10_000;
        for round in 1..=3u64 {
            let mut missed = 0;
            for car in 0..cars {
                let sent = c.entry(car);
                missed += usize::from(sent.fields[0] == 0);
                sent.fields[0] = round;
            }
            assert_eq!(missed, if round == 1 { cars as usize } else { 0 }, "round {round}");
        }
    }

    #[test]
    fn fingerprints() {
        assert_eq!(fingerprint(&"80.5"), fingerprint(&"80.5"));
        assert_ne!(fingerprint(&"80.5"), fingerprint(&"80.6"));
        assert_ne!(fingerprint(&""), 0);
    }
}
