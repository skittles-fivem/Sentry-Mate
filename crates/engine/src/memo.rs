//! Answers' parts kept in memory while the data they were worked out from stays the same: each is kept with the
//! car's [`db::Version`] it was made at (and a key of what else it rests on), and made again once that moved on. Lost
//! at a restart (the versions start again too). One made past damaged files is kept only while these stay as they are
//! ([`db::Db::damage_key`]): a good copy put back by hand moves no version on.

use crate::Engine;
use db::Version;
use model::CarId;
use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Entries kept at most; past it the oldest half goes.
const MAX: usize = 512;

/// Which parts of a car's version a kept value rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum On {
    /// Imported rows and points (and the car's record).
    Imported,
    /// Everything of the car, and the places and settings.
    All,
    /// The car's charges and charge points (and its record), and the places and settings: not its samples, drives
    /// or states, so a car streaming live keeps what rests on its charges alone.
    Charges,
    /// The car's rows of drives and charges and its imported rows and points (and its record), and the places and
    /// settings: not its live samples.
    Rows,
}

/// When a value was made: the car's version, and what its damaged files were ([`db::Db::damage_key`]).
type At = (u64, u64, u64, u64);

fn key_of(v: Version, on: On, damage: u64) -> At {
    match on {
        On::Imported => (0, v.imported, 0, damage),
        On::All => (v.live, v.imported, v.shared, damage),
        On::Charges => (v.charges, 0, v.shared, damage),
        On::Rows => (v.rows, v.imported, v.shared, damage),
    }
}

type Slot = (At, u64, Arc<dyn Any + Send + Sync>);

#[derive(Default)]
pub(crate) struct Memo {
    map: Mutex<HashMap<(CarId, &'static str, u64), Slot>>,
    tick: std::sync::atomic::AtomicU64,
    /// Parts kept by a stamp of what they rest on (a day's files) rather than by the car's version.
    stamped: Mutex<HashMap<(CarId, &'static str, u64), Slot>>,
    /// Many small parts of a car kept together under one name, each by its own stamp (a DC session's points), apart
    /// from [`Self::stamped`] so a car with years of them never pushes out the day parts.
    grouped: Mutex<Grouped>,
    /// Answers kept by the car's version and, once that moved on, by a stamp of what they were made from.
    answers: Mutex<Answers>,
}

/// The answers kept, and how many bytes they take in all (as each was told when kept).
#[derive(Default)]
struct Answers {
    map: HashMap<(CarId, &'static str, u64), Answer>,
    bytes: usize,
}

/// Stamped parts kept at most; past it the oldest half goes.
const MAX_STAMPED: usize = 8192;

/// Cars' groups of parts kept at most (one per car and name: room for eight names of 256 cars).
pub(crate) const MAX_GROUPS: usize = 2048;

/// Bytes the groups of parts may hold in all (about 1 MiB a car for 256 cars: some 400 DC sessions each, or 100,000
/// sessions over a few cars); past it the groups used longest ago go first, the one just used last.
const MAX_GROUPED_BYTES: usize = 256 << 20;

/// One car's parts under one name: each part's key, its stamp, the part and its size.
struct Group {
    tick: u64,
    bytes: usize,
    parts: HashMap<u64, (u64, Arc<dyn Any + Send + Sync>, usize)>,
}

#[derive(Default)]
struct Grouped {
    groups: HashMap<(CarId, &'static str), Group>,
    bytes: usize,
}

/// An answer kept: the car's version (and `extra`) it was made at, the stamp of what it was made from, when it was
/// last used, about how many bytes it takes, and the answer.
struct Answer {
    at: At,
    stamp: u64,
    tick: u64,
    bytes: usize,
    value: Arc<dyn Any + Send + Sync>,
}

/// Answers kept at most; past it the one used longest ago goes.
const MAX_ANSWERS: usize = 1024;

/// Bytes the answers kept may take in all (each as its maker counts it, parts it shares with other entries counted
/// in full); past it the answers used longest ago go first. An answer bigger than this alone is not kept.
pub(crate) const MAX_ANSWER_BYTES: usize = 48 << 20;

impl Memo {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(CarId, &'static str, u64), Slot>> {
        self.map.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Engine {
    /// `make()`'s value, kept while the car's data that `on` names (and `extra`, a key of anything else it rests on)
    /// stays the same. The version is read before `make` runs, so a change during it makes it again next time.
    pub(crate) fn memo<T, E>(
        &self,
        car: CarId,
        name: &'static str,
        on: On,
        extra: u64,
        make: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, E>
    where
        T: Send + Sync + 'static,
    {
        let db = &self.inner.db;
        let at = key_of(db.version(car), on, db.damage_key(car));
        let memo = &self.inner.memo;
        let k = (car, name, extra);
        if let Some((v, _, val)) = memo.lock().get(&k)
            && *v == at
            && let Ok(t) = val.clone().downcast::<T>()
        {
            return Ok(t);
        }
        let t = Arc::new(make()?);
        // (damage found just now, or a file mended meanwhile: not kept, it is made again next time)
        if db.damage_key(car) != at.3 {
            return Ok(t);
        }
        let tick = memo.tick.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut m = memo.lock();
        if m.len() >= MAX {
            let mut ticks: Vec<u64> = m.values().map(|s| s.1).collect();
            ticks.sort_unstable();
            let cut = ticks[ticks.len() / 2];
            m.retain(|_, s| s.1 > cut);
        }
        m.insert(k, (at, tick, t.clone()));
        Ok(t)
    }
}

impl Engine {
    /// The part kept under `(car, name, key)` if it was kept with `stamp` (a key of what it was made from, such as a
    /// day's files: [`db::Db::day_stamps`]).
    pub(crate) fn stamped<T: Send + Sync + 'static>(
        &self,
        car: CarId,
        name: &'static str,
        key: u64,
        stamp: u64,
    ) -> Option<Arc<T>> {
        let m = &self.inner.memo;
        let mut map = m.stamped.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = map.get_mut(&(car, name, key))?;
        if slot.0 != (stamp, 0, 0, 0) {
            return None;
        }
        slot.1 = m.tick.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        slot.2.clone().downcast::<T>().ok()
    }

    /// How many stamped parts named `name` are kept for `car` ([`Self::stamped`]; tests).
    #[doc(hidden)]
    pub fn stamped_kept_for_tests(&self, car: CarId, name: &str) -> usize {
        let map = self.inner.memo.stamped.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.keys().filter(|(c, n, _)| *c == car && *n == name).count()
    }

    /// How many parts are kept for `car` in the group `name` ([`Self::keep_grouped`]; tests).
    #[doc(hidden)]
    pub fn grouped_kept_for_tests(&self, car: CarId, name: &'static str) -> usize {
        let g = self.inner.memo.grouped.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        g.groups.get(&(car, name)).map_or(0, |x| x.parts.len())
    }

    /// [`Self::forget_stamped`] (tests outside the engine: as a restart would).
    #[doc(hidden)]
    pub fn forget_stamped_for_tests(&self) {
        self.forget_stamped();
    }

    /// Forgets every stamped part, group of parts and answer kept in memory (as a restart would).
    pub(crate) fn forget_stamped(&self) {
        let m = &self.inner.memo;
        m.stamped.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        *m.grouped.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Grouped::default();
        *m.answers.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Answers::default();
    }

    /// How many answers are kept and the bytes they take ([`MAX_ANSWER_BYTES`]).
    #[cfg(test)]
    pub(crate) fn answers_kept(&self) -> (usize, usize) {
        let a = self.inner.memo.answers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (a.map.len(), a.bytes)
    }

    /// Keeps `v` under `(car, name, key)` with `stamp` ([`Self::stamped`]).
    pub(crate) fn keep_stamped<T: Send + Sync + 'static>(
        &self,
        car: CarId,
        name: &'static str,
        key: u64,
        stamp: u64,
        v: Arc<T>,
    ) {
        let m = &self.inner.memo;
        let tick = m.tick.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut map = m.stamped.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.len() >= MAX_STAMPED {
            let mut ticks: Vec<u64> = map.values().map(|s| s.1).collect();
            ticks.sort_unstable();
            let cut = ticks[ticks.len() / 2];
            map.retain(|_, s| s.1 > cut);
        }
        map.insert((car, name, key), ((stamp, 0, 0, 0), tick, v));
    }
}

impl Engine {
    /// The part kept in the car's group `name` under `key` if it was kept with `stamp` ([`Self::keep_grouped`]).
    pub(crate) fn grouped<T: Send + Sync + 'static>(
        &self,
        car: CarId,
        name: &'static str,
        key: u64,
        stamp: u64,
    ) -> Option<Arc<T>> {
        let m = &self.inner.memo;
        let tick = m.tick.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut g = m.grouped.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let group = g.groups.get_mut(&(car, name))?;
        group.tick = tick;
        match group.parts.get(&key) {
            Some((st, v, _)) if *st == stamp => v.clone().downcast::<T>().ok(),
            _ => None,
        }
    }

    /// Keeps `v` (about `bytes` big) in the car's group `name` under `key` with `stamp`. All of a car's parts under
    /// one name are one entry, so however many it has they never push out other cars' groups or the stamped parts
    /// ([`Self::keep_stamped`]); past [`MAX_GROUPS`] groups or [`MAX_GROUPED_BYTES`] the groups used longest ago go.
    pub(crate) fn keep_grouped<T: Send + Sync + 'static>(
        &self,
        car: CarId,
        name: &'static str,
        key: u64,
        stamp: u64,
        v: Arc<T>,
        bytes: usize,
    ) {
        let m = &self.inner.memo;
        let tick = m.tick.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut guard = m.grouped.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let g = &mut *guard;
        let group = g.groups.entry((car, name)).or_insert_with(|| Group { tick, bytes: 0, parts: HashMap::new() });
        group.tick = tick;
        if let Some((_, _, old)) = group.parts.insert(key, (stamp, v, bytes)) {
            group.bytes -= old;
            g.bytes -= old;
        }
        group.bytes += bytes;
        g.bytes += bytes;
        while g.groups.len() > MAX_GROUPS || g.bytes > MAX_GROUPED_BYTES {
            let oldest =
                g.groups.iter().filter(|(k, _)| **k != (car, name)).min_by_key(|(_, gr)| gr.tick).map(|(k, _)| *k);
            match oldest.and_then(|k| g.groups.remove(&k)) {
                Some(gone) => g.bytes -= gone.bytes,
                None => {
                    // this group alone is past the bytes: it keeps only the new part
                    if let Some(group) = g.groups.get_mut(&(car, name)) {
                        group.parts.retain(|k, _| *k == key);
                        g.bytes -= group.bytes - bytes;
                        group.bytes = bytes;
                    }
                    break;
                }
            }
        }
    }

    /// An answer kept while the car's data that `on` names (and `extra`) stays the same, as [`Self::memo`]; once that
    /// moved on, `stamp()` works out a key of what the answer is made from (and what `make` needs), and the kept
    /// answer still serves while that key is the same. Else `make` makes it again from what `stamp` gave, with about
    /// how many bytes it takes: past [`MAX_ANSWERS`] answers or [`MAX_ANSWER_BYTES`] the ones used longest ago go.
    pub(crate) fn kept_answer<T, S, E>(
        &self,
        car: CarId,
        name: &'static str,
        on: On,
        extra: u64,
        stamp: impl FnOnce() -> Result<(u64, S), E>,
        make: impl FnOnce(S) -> Result<(T, usize), E>,
    ) -> Result<Arc<T>, E>
    where
        T: Send + Sync + 'static,
    {
        let db = &self.inner.db;
        let at = key_of(db.version(car), on, db.damage_key(car));
        let m = &self.inner.memo;
        let k = (car, name, extra);
        let lock = || m.answers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let tick = || m.tick.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(a) = lock().map.get_mut(&k)
            && a.at == at
            && let Ok(t) = a.value.clone().downcast::<T>()
        {
            a.tick = tick();
            return Ok(t);
        }
        let (st, s) = stamp()?;
        // (an answer made past damage serves only while the damaged files are as they were)
        let st = if at.3 == 0 { st } else { key(&(st, at.3)) };
        if let Some(a) = lock().map.get_mut(&k)
            && a.stamp == st
            && let Ok(t) = a.value.clone().downcast::<T>()
        {
            (a.at, a.tick) = (at, tick());
            return Ok(t);
        }
        let (t, bytes) = make(s)?;
        let t = Arc::new(t);
        if db.damage_key(car) != at.3 {
            return Ok(t);
        }
        let tick = tick();
        let mut guard = lock();
        let answers = &mut *guard;
        if let Some(old) = answers.map.remove(&k) {
            answers.bytes -= old.bytes;
        }
        if bytes > MAX_ANSWER_BYTES {
            return Ok(t);
        }
        while answers.map.len() >= MAX_ANSWERS || answers.bytes + bytes > MAX_ANSWER_BYTES {
            let Some(oldest) = answers.map.iter().min_by_key(|(_, a)| a.tick).map(|(k, _)| *k) else { break };
            if let Some(gone) = answers.map.remove(&oldest) {
                answers.bytes -= gone.bytes;
            }
        }
        answers.bytes += bytes;
        answers.map.insert(k, Answer { at, stamp: st, tick, bytes, value: t.clone() });
        Ok(t)
    }
}

/// A key of a value that can be serialized (what else a kept value rests on).
pub(crate) fn key<T: serde::Serialize>(v: &T) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_vec(v).unwrap_or_default().hash(&mut h);
    h.finish()
}
