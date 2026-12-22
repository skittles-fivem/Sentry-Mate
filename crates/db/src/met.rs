//! The damage the reads of each car met since the db was opened: whether a piece of work met some
//! ([`crate::Db::damage_met`]: what it made is then not kept as if whole), and what the damaged files are now
//! ([`crate::Db::damage_key`]: what was made past them is not taken for whole once one of them reads again).

use crate::Error;
use model::CarId;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The most files followed per car.
const FILES: usize = 200;

/// What was made past damage is made again this often while a damaged file is as it was found: a read may have failed
/// for the disk's reasons rather than the file's.
const AGAIN_SECS: u64 = 600;

/// What a file is ([`now_of`]).
type Is = Option<[i128; 4]>;

#[derive(Default)]
struct OfCar {
    times: u64,
    /// The damaged files, by their path under the data folder, each with what it was when it was last found so.
    files: BTreeMap<String, Is>,
    /// Damage in a file not among `files` (more than [`FILES`], or one the error did not name).
    more: bool,
}

#[derive(Default)]
pub(crate) struct Met {
    /// Whether any was met (almost never: then no lock is taken).
    any: AtomicBool,
    cars: Mutex<HashMap<CarId, OfCar>>,
}

impl Met {
    fn lock(&self) -> MutexGuard<'_, HashMap<CarId, OfCar>> {
        self.cars.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes `err` when it is damage, of a file under the data folder `data`; `read`: a read met it (else a listing
    /// went past it, which whoever keeps something by the days listed sees in them).
    pub(crate) fn note(&self, car: CarId, err: &Error, read: bool, data: &Path) {
        if !err.is_damage() {
            return;
        }
        // (the disk is never waited for under the lock)
        let file = match err {
            Error::Damaged { file, .. } | Error::Version { file, .. } => Some((file, now_of(&data.join(file)))),
            _ => None,
        };
        let mut cars = self.lock();
        let c = cars.entry(car).or_default();
        c.times += u64::from(read);
        match file {
            Some((file, is)) if c.files.len() < FILES || c.files.contains_key(file) => {
                c.files.insert(file.clone(), is);
            }
            _ => c.more = true,
        }
        self.any.store(true, Ordering::SeqCst);
    }

    pub(crate) fn times(&self, car: CarId) -> u64 {
        if !self.any.load(Ordering::SeqCst) {
            return 0;
        }
        self.lock().get(&car).map_or(0, |c| c.times)
    }

    /// 0: none was met. Else a key of what the damaged files are now, under the data folder `data`.
    pub(crate) fn key(&self, car: CarId, data: &Path) -> u64 {
        if !self.any.load(Ordering::SeqCst) {
            return 0;
        }
        let (files, more) = match self.lock().get(&car) {
            Some(c) => (c.files.clone(), c.more.then_some(c.times)),
            None => return 0,
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let mut damaged = more.is_some();
        for (file, was) in &files {
            let is = now_of(&data.join(file));
            damaged |= is.is_some() && is == *was;
            (file, is).hash(&mut h);
        }
        more.hash(&mut h);
        // (once every one of them was written again, put back or removed, what is kept stays)
        if damaged {
            let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs());
            (secs / AGAIN_SECS).hash(&mut h);
        }
        h.finish() | 1
    }
}

/// What a file is now, the time of its last change in any way too: a good copy put back over it by hand may keep its
/// size and the time it was written. `None`: it is gone.
fn now_of(file: &Path) -> Is {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(file).ok()?;
    let ns = |s: i64, ns: i64| i128::from(s) * 1_000_000_000 + i128::from(ns);
    Some([m.ino().into(), m.len().into(), ns(m.mtime(), m.mtime_nsec()), ns(m.ctime(), m.ctime_nsec())])
}
