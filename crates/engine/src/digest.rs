//! The lists' digest of each car (`/cars`, `/fleet/attention`, `/fleet/summary`): the few records the lists read of
//! every car they show (its owner record, its meta record, its days' newest judged logs, its door placard's tyre
//! pressures), kept in memory as they are on disk, so a list over hundreds of cars reads nothing from the store once
//! a car's are known. [`crate::Options::list_digest`] turns it off: the lists then read the store as they always did.
//!
//! The disk stays the source of truth. The digest learns of every write of these keys from the store itself
//! ([`db::KvObserver`]), while the key's write lock is held, so it takes the writes of a key in the order the disk
//! did:
//! - a write that carries its writer's note ([`Note`], made before the write) sets the value;
//! - a write with no note (a writer that writes the store straight, one added later), a failed write, and anything
//!   else the digest cannot be sure of make the value unknown: the next list reads it from the store again;
//! - every write of a car's keys moves the car's number of changes. A value read from the store is kept only
//!   if that number has not moved since before the read, so a read that raced a write never puts back an older value.
//!
//! The digest holds what is written, never what a hold keeps in memory before its write ([`crate::records::Hold`]):
//! the lists show the stored records, a few moments behind a day of logs held. Writes to a shadow's store (a full
//! rebuild's) are not seen: a shadow's store is its own, with no observer.
//!
//! Lock order: the store's lock of the key's writes, then the digest's own lock ([`Digest`]'s `cars`), held only to
//! copy a pointer or set a value: nothing reads or writes the store, nor takes another lock, while it is held. A
//! poisoned lock forgets everything (the lists read the store again).
//!
//! Kept to the lists: a car's own pages, the live sends and whether a car is sold for the live inputs read the store as
//! before. The digest has a lookup by car only; no list ever goes over what it holds, so a list sees only the cars it
//! was given (the account's).

use crate::query::QResult;
use crate::query::fleet::{Judged, Owner, TyreRecommended};
use crate::records::CarMeta;
use crate::{CarHook, Engine};
use model::CarId;
use model::vehicle::TextBuild;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// What a writer says it wrote, for the digest ([`db::Kv::put_noted`]): made before the write, from the value written.
pub(crate) enum Note {
    /// The fleet's `car/{c}/owner`.
    Owner(Arc<Owner>),
    /// The engine's `car/{c}`.
    Meta(Arc<CarMeta>),
    /// The engine's `car/{c}/day/{d}`: its newest judged log.
    Day(Option<Judged>),
    /// The engine's `car/{c}/api_meta` (the Tesla API's): the build it names.
    Api(Arc<TextBuild>),
    /// The vehicle's `car/{c}/day/{d}` written again with the build readings it had (only the day's newest logs moved,
    /// which happens with every log): nothing the door placard is worked out of changed.
    BuildSame,
}

/// What the door placard's pressures are kept against besides the car's records: its VIN's facts and its DBC set, from
/// the fleet's record of the car (not in the store: compared when the placard is read).
pub(crate) type PlacardKey = (Option<model::VinInfo>, &'static str);

/// Record days of a car whose build readings the placard reads at most (the vehicle's `KEPT_LOOK_DAYS`): a meta
/// record whose newest days change moves the placard's inputs.
const PLACARD_DAYS: usize = 9;

/// Days of a car whose newest judged log is kept at most (the oldest go first).
const JUDGED_DAYS_KEPT: usize = 64;

#[derive(Default)]
enum Known<T> {
    #[default]
    Unknown,
    Is(T),
}

/// What the digest holds of one car.
#[derive(Default)]
struct CarDigest {
    /// Goes up with every write of the car's keys below: a value read from the store is kept only while it is the same.
    changes: u64,
    owner: Known<Arc<Owner>>,
    meta: Known<Arc<CarMeta>>,
    /// The newest judged log of each day read or written (`None`: the day has none); a day not here is unknown.
    judged: BTreeMap<u32, Option<Judged>>,
    /// The build the Tesla API's values name, as last written.
    api: Known<Arc<TextBuild>>,
    /// Goes up when anything the door placard is worked out of may have changed: the owner record, the vehicle's
    /// records of the car, the Tesla API's build, the meta record's newest days.
    build_changes: u64,
    /// The door placard's pressures, as worked out while `build_changes` was the first, for the car's VIN and DBC set.
    placard: Option<(u64, PlacardKey, Option<TyreRecommended>)>,
}

impl CarDigest {
    fn forget(&mut self) {
        self.changes += 1;
        self.build_changes += 1;
        self.owner = Known::Unknown;
        self.meta = Known::Unknown;
        self.judged.clear();
        self.api = Known::Unknown;
        self.placard = None;
    }

    fn keep_judged(&mut self, day: u32, j: Option<Judged>) {
        self.judged.insert(day, j);
        while self.judged.len() > JUDGED_DAYS_KEPT {
            self.judged.pop_first();
        }
    }
}

/// The key of a car's record the digest keeps something of.
enum Field {
    Owner,
    Meta,
    Day(u32),
    Api,
    /// One of the vehicle's records of the car (its build readings by day, its wheel code, its imported build).
    Build,
}

/// The car and the record a key of the store is, when the digest keeps something of it.
fn field_of(ns: &str, key: &str) -> Option<(CarId, Field)> {
    let rest = key.strip_prefix("car/")?;
    let (id, tail) = match rest.split_once('/') {
        Some((id, tail)) => (id, Some(tail)),
        None => (rest, None),
    };
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let car: CarId = id.parse().ok()?;
    let field = match (ns, tail) {
        (crate::query::fleet::NS, Some("owner")) => Field::Owner,
        (crate::records::NS, None) => Field::Meta,
        (crate::records::NS, Some("api_meta")) => Field::Api,
        (crate::records::NS, Some(t)) => {
            let d = t.strip_prefix("day/").filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))?;
            Field::Day(d.parse().ok()?)
        }
        (crate::query::vehicle::NS, Some(_)) => Field::Build,
        _ => return None,
    };
    Some((car, field))
}

/// The meta record's newest days the placard reads the build of (`None`: not known).
fn placard_days(m: &Known<Arc<CarMeta>>) -> Option<Vec<u32>> {
    match m {
        Known::Is(m) => Some(m.days.iter().rev().take(PLACARD_DAYS).copied().collect()),
        Known::Unknown => None,
    }
}

/// The digest's counts (the health's `engine.lists`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct DigestStats {
    /// Writes the digest took the value of from its writer's note.
    pub notes: u64,
    /// Writes with no note or that failed: the value is read from the store again.
    pub unsure: u64,
    /// Values a list read from the store (not known, or the placard's inputs changed).
    pub fallbacks: u64,
    /// Cars read in at start, and whether that is done.
    pub seeded: u64,
    pub seed_done: bool,
}

/// The lists' digest of every car (see the module).
pub(crate) struct Digest {
    cars: Mutex<HashMap<CarId, CarDigest>>,
    notes: AtomicU64,
    unsure: AtomicU64,
    fallbacks: AtomicU64,
    seeded: AtomicU64,
    seed_done: Mutex<bool>,
    seed_cv: Condvar,
    /// Whether a test set any of the hooks below (else they are not looked at).
    hooked: AtomicBool,
    /// Tests: called on every lookup of a car, with the car.
    lookup_hook: Mutex<Option<CarHook>>,
    /// Tests: called after a value was read from the store and before it is kept.
    install_hook: Mutex<Option<CarHook>>,
    /// Tests: called before each car is read in at start.
    seed_hook: Mutex<Option<CarHook>>,
}

/// What the digest holds of a car now (tests compare it with the store).
pub(crate) struct Snapshot {
    pub owner: Option<Arc<Owner>>,
    pub meta: Option<Arc<CarMeta>>,
    pub judged: Vec<(u32, Option<Judged>)>,
    /// The placard's pressures while its inputs are the ones it was worked out of, with the VIN and DBC set.
    pub placard: Option<(PlacardKey, Option<TyreRecommended>)>,
}

impl Default for Digest {
    fn default() -> Digest {
        Digest {
            cars: Mutex::default(),
            notes: AtomicU64::new(0),
            unsure: AtomicU64::new(0),
            fallbacks: AtomicU64::new(0),
            seeded: AtomicU64::new(0),
            seed_done: Mutex::new(false),
            seed_cv: Condvar::new(),
            hooked: AtomicBool::new(false),
            lookup_hook: Mutex::new(None),
            install_hook: Mutex::new(None),
            seed_hook: Mutex::new(None),
        }
    }
}

impl db::KvObserver for Digest {
    fn wrote(&self, ns: &str, key: &str, w: db::Wrote<'_>) {
        let Some((car, field)) = field_of(ns, key) else { return };
        let note = match &w {
            db::Wrote::Put(Some(n)) => n.downcast_ref::<Note>(),
            _ => None,
        };
        let deleted = matches!(w, db::Wrote::Deleted);
        let counter = if note.is_some() || deleted { &self.notes } else { &self.unsure };
        counter.fetch_add(1, Ordering::Relaxed);
        let mut cars = self.cars();
        let d = cars.entry(car).or_default();
        d.changes += 1;
        match field {
            Field::Owner => {
                d.owner = match note {
                    Some(Note::Owner(o)) => Known::Is(o.clone()),
                    _ if deleted => Known::Is(Arc::default()),
                    _ => Known::Unknown,
                };
                d.build_changes += 1;
            }
            Field::Meta => {
                let was = placard_days(&d.meta);
                d.meta = match note {
                    Some(Note::Meta(m)) => Known::Is(m.clone()),
                    _ if deleted => Known::Is(Arc::default()),
                    _ => Known::Unknown,
                };
                let now = placard_days(&d.meta);
                if was.is_none() || now.is_none() || was != now {
                    d.build_changes += 1;
                }
            }
            Field::Day(day) => match note {
                Some(Note::Day(j)) => d.keep_judged(day, j.clone()),
                _ if deleted => d.keep_judged(day, None),
                _ => {
                    d.judged.remove(&day);
                }
            },
            Field::Api => {
                let now = match note {
                    Some(Note::Api(b)) => Known::Is(b.clone()),
                    _ if deleted => Known::Is(Arc::default()),
                    _ => Known::Unknown,
                };
                let same = matches!((&d.api, &now), (Known::Is(a), Known::Is(b)) if a == b);
                if !same {
                    d.build_changes += 1;
                }
                d.api = now;
            }
            // (a day's build readings written again as they were leave the placard kept)
            Field::Build => {
                if !matches!(note, Some(Note::BuildSame)) {
                    d.build_changes += 1;
                }
            }
        }
    }
}

impl Digest {
    /// The cars' digests; a poisoned lock forgets everything (read from the store again), never a car's numbers of
    /// changes (a read under way never keeps what it read).
    fn cars(&self) -> MutexGuard<'_, HashMap<CarId, CarDigest>> {
        match self.cars.lock() {
            Ok(g) => g,
            Err(p) => {
                let mut g = p.into_inner();
                g.values_mut().for_each(CarDigest::forget);
                self.cars.clear_poison();
                g
            }
        }
    }

    fn hook(&self, which: &Mutex<Option<CarHook>>, car: CarId) {
        if self.hooked.load(Ordering::Relaxed) {
            let h = crate::lock(which).clone();
            if let Some(h) = h {
                h(car);
            }
        }
    }

    /// A value of the car: as known, else read from the store (`read`) and kept if no write of the car came meanwhile.
    fn known<T: Clone>(
        &self,
        car: CarId,
        field: fn(&mut CarDigest) -> &mut Known<T>,
        read: impl FnOnce() -> QResult<T>,
    ) -> QResult<T> {
        self.hook(&self.lookup_hook, car);
        let g = {
            let mut cars = self.cars();
            let d = cars.entry(car).or_default();
            if let Known::Is(v) = field(d) {
                return Ok(v.clone());
            }
            d.changes
        };
        let v = read()?;
        self.fallbacks.fetch_add(1, Ordering::Relaxed);
        self.hook(&self.install_hook, car);
        let mut cars = self.cars();
        let d = cars.entry(car).or_default();
        if d.changes == g {
            *field(d) = Known::Is(v.clone());
        }
        Ok(v)
    }

    /// The car's owner record (`read`: from the store, the defaults when there is none).
    pub(crate) fn owner(&self, car: CarId, read: impl FnOnce() -> QResult<Owner>) -> QResult<Arc<Owner>> {
        self.known(car, |d| &mut d.owner, || read().map(Arc::new))
    }

    /// The car's meta record as stored (`read`: from the store, never what a hold keeps).
    pub(crate) fn meta(&self, car: CarId, read: impl FnOnce() -> QResult<CarMeta>) -> QResult<Arc<CarMeta>> {
        self.known(car, |d| &mut d.meta, || read().map(Arc::new))
    }

    /// The car's newest judged log, of the newest of `meta`'s days that has one (`read`: a day's from the store).
    pub(crate) fn last_judged(
        &self,
        car: CarId,
        meta: &CarMeta,
        read: impl Fn(u32) -> QResult<Option<Judged>>,
    ) -> QResult<Option<Judged>> {
        self.hook(&self.lookup_hook, car);
        for &day in meta.days.iter().rev() {
            let (kept, g) = {
                let mut cars = self.cars();
                let d = cars.entry(car).or_default();
                (d.judged.get(&day).cloned(), d.changes)
            };
            let j = match kept {
                Some(j) => j,
                None => {
                    let j = read(day)?;
                    self.fallbacks.fetch_add(1, Ordering::Relaxed);
                    self.hook(&self.install_hook, car);
                    let mut cars = self.cars();
                    let d = cars.entry(car).or_default();
                    if d.changes == g {
                        d.keep_judged(day, j.clone());
                    }
                    j
                }
            };
            if j.is_some() {
                return Ok(j);
            }
        }
        Ok(None)
    }

    /// The car's door placard's pressures as kept while none of what they are worked out of changed, else worked out
    /// again (`compute`, whose reads must be the store's as it is now) and kept if nothing changed meanwhile and none
    /// of its reads gave what was kept or nothing ([`crate::live::live_reads`]).
    pub(crate) fn placard(
        &self,
        car: CarId,
        key: PlacardKey,
        compute: impl FnOnce() -> QResult<Option<TyreRecommended>>,
    ) -> QResult<Option<TyreRecommended>> {
        self.hook(&self.lookup_hook, car);
        let g = {
            let mut cars = self.cars();
            let d = cars.entry(car).or_default();
            if let Some((bg, k, v)) = &d.placard
                && *bg == d.build_changes
                && *k == key
            {
                return Ok(*v);
            }
            d.build_changes
        };
        let (v, kept, blanks) = crate::live::live_reads_blanks(compute);
        let v = v?;
        self.fallbacks.fetch_add(1, Ordering::Relaxed);
        self.hook(&self.install_hook, car);
        if !kept && blanks.is_empty() {
            let mut cars = self.cars();
            let d = cars.entry(car).or_default();
            if d.build_changes == g {
                d.placard = Some((g, key, v));
            }
        }
        Ok(v)
    }

    pub(crate) fn stats(&self) -> DigestStats {
        DigestStats {
            notes: self.notes.load(Ordering::Relaxed),
            unsure: self.unsure.load(Ordering::Relaxed),
            fallbacks: self.fallbacks.load(Ordering::Relaxed),
            seeded: self.seeded.load(Ordering::Relaxed),
            seed_done: *crate::lock(&self.seed_done),
        }
    }

    /// Forgets every car's values (the store changed under the digest's feet): each is read from the store again.
    pub(crate) fn forget_all(&self) {
        self.cars().values_mut().for_each(CarDigest::forget);
    }

    pub(crate) fn snapshot(&self, car: CarId) -> Snapshot {
        let mut cars = self.cars();
        let d = cars.entry(car).or_default();
        let known = |k: &Known<_>| match k {
            Known::Is(v) => Some(Arc::clone(v)),
            Known::Unknown => None,
        };
        Snapshot {
            owner: known(&d.owner),
            meta: match &d.meta {
                Known::Is(m) => Some(m.clone()),
                Known::Unknown => None,
            },
            judged: d.judged.iter().map(|(day, j)| (*day, j.clone())).collect(),
            placard: d.placard.clone().filter(|(bg, ..)| *bg == d.build_changes).map(|(_, k, v)| (k, v)),
        }
    }

    pub(crate) fn set_hook(&self, which: HookOf, hook: Option<CarHook>) {
        let at = match which {
            HookOf::Lookup => &self.lookup_hook,
            HookOf::Install => &self.install_hook,
            HookOf::Seed => &self.seed_hook,
        };
        *crate::lock(at) = hook;
        self.hooked.store(true, Ordering::Relaxed);
    }

    fn seed_finished(&self) {
        *crate::lock(&self.seed_done) = true;
        self.seed_cv.notify_all();
    }

    /// Waits until the cars were read in at start (at most `limit`); whether they were.
    pub(crate) fn wait_seeded(&self, limit: std::time::Duration) -> bool {
        let done = crate::lock(&self.seed_done);
        let (done, _) =
            self.seed_cv.wait_timeout_while(done, limit, |d| !*d).unwrap_or_else(std::sync::PoisonError::into_inner);
        *done
    }
}

/// The test hooks of the digest ([`Digest::set_hook`]).
pub(crate) enum HookOf {
    Lookup,
    Install,
    Seed,
}

/// Reads every car's list records into the digest on a thread of its own (`engine-digest-seed`), as a list would read
/// them: a car is listed from the store, at today's cost, until it is read in. Racing the writers is safe (a value is
/// kept only if no write of the car came while it was read).
pub(crate) fn seed_soon(e: &Engine) {
    let Some(d) = e.inner.digest.clone() else { return };
    let e = e.clone();
    let dd = d.clone();
    let started = std::thread::Builder::new().name("engine-digest-seed".into()).spawn(move || {
        // (the cars of the fleet's index; one that cannot be read is read from the store when listed)
        for car in e.db().car_ids().unwrap_or_default() {
            if e.is_stopping() {
                break;
            }
            dd.hook(&dd.seed_hook, car);
            if let Err(err) = crate::query::fleet::seed_listed(&e, car) {
                tracing::debug!(car, %err, "the lists' digest: a car not read in");
            }
            dd.seeded.fetch_add(1, Ordering::Relaxed);
        }
        dd.seed_finished();
    });
    if started.is_err() {
        d.seed_finished();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_read_as_the_records_the_lists_keep() {
        let f = |ns: &str, key: &str| field_of(ns, key).map(|(c, f)| (c, std::mem::discriminant(&f)));
        let d = |f: Field| std::mem::discriminant(&f);
        assert_eq!(f("fleet", "car/12/owner"), Some((12, d(Field::Owner))));
        assert_eq!(f("engine", "car/12"), Some((12, d(Field::Meta))));
        assert_eq!(f("engine", "car/12/api_meta"), Some((12, d(Field::Api))));
        assert_eq!(f("engine", "car/12/day/20454"), Some((12, d(Field::Day(0)))));
        assert_eq!(f("vehicle", "car/12/wheel-code"), Some((12, d(Field::Build))));
        assert_eq!(f("vehicle", "car/12/day/20454"), Some((12, d(Field::Build))));
        for (ns, key) in [
            ("engine", "car/12/day/20454/x"),
            ("engine", "car/12/now_at"),
            ("engine", "car/12/teslafi_api_meta"),
            ("fleet", "car/12/picture/abc"),
            ("fleet", "car/12"),
            ("engine", "car/x"),
            ("engine", "car/"),
            ("engine", "keys/waiting"),
            ("places", "car/12/owner"),
        ] {
            assert!(field_of(ns, key).is_none(), "{ns} {key}");
        }
    }

    /// A day's build readings written again as they were (a new log, the same build) keep the placard; written other,
    /// or with no note, they drop it.
    #[test]
    fn a_days_build_written_the_same_keeps_the_placard() {
        use db::KvObserver;
        let d = Digest::default();
        let changes = || d.cars().get(&12).map_or(0, |c| c.build_changes);
        let same: &(dyn std::any::Any + Send + Sync) = &Note::BuildSame;
        d.wrote("vehicle", "car/12/day/20454", db::Wrote::Put(None));
        let first = changes();
        d.wrote("vehicle", "car/12/day/20454", db::Wrote::Put(Some(same)));
        assert_eq!(changes(), first, "the same build moved the placard");
        d.wrote("vehicle", "car/12/day/20454", db::Wrote::Put(None));
        assert_eq!(changes(), first + 1);
    }
}
