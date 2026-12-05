//! A state written by many threads at once (the fleet: every car's summary, written several times a minute per car),
//! with group commit, and read without waiting for a write.
//!
//! A change is worked out from the state as it will be once everything taken in before it is written (the
//! *pending* state, under a short lock never held over a sync), applied to it, and queued with its encoded entry.
//! One caller at a time (the *leader*: whichever waiting caller finds no write going on) takes everything queued and
//! adds it to the journal with one write and one sync, then applies it to the *durable* state, which is what readers
//! read (under a read lock held only to copy out what was asked, never over a sync). A caller returns once its change
//! is on disk, or with its write's error, as with [`LoggedFile::commit`]; changes reach the journal, and readers, in
//! the order they were taken in.
//!
//! Readers never see a change that isn't on disk yet, so a crash can't take back what a page has shown. A failed
//! write fails every change it carried and every change taken in behind it (each was worked out from a state that
//! held the failed ones); none of them is shown, and the pending state is put back to the durable one: memory stays
//! what the disk holds, as after a failed [`LoggedFile::commit`]. The journal cuts off whatever a failed write left
//! before its next write.

use crate::error::{Error, Result};
use crate::file::Ctx;
use crate::journal::Journal;
use crate::logged::{Logged, LoggedFile};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, RwLockReadGuard};

/// Runs before each write of the journal, outside every lock (tests: parks, slows or fails the write).
pub type SyncHook = Arc<dyn Fn() -> Result<()> + Send + Sync>;

/// How a change ended: written, or its write's error (shared by every change that write carried).
type Outcome = OnceLock<std::result::Result<(), Arc<Error>>>;

struct Queued<Op> {
    bytes: Vec<u8>,
    op: Op,
    done: Arc<Outcome>,
}

struct Writer<S: Logged> {
    /// Its state is the pending one.
    lf: LoggedFile<S>,
    /// Changes applied to the pending state and not yet written, in order.
    queue: Vec<Queued<S::Op>>,
    /// A leader is writing (the journal is taken out of `lf` meanwhile).
    writing: bool,
    /// Per key (a car), its newest change not yet finished: what a caller that finds nothing to change waits for.
    newest: HashMap<u64, Arc<Outcome>>,
}

pub(crate) struct GroupLog<S: Logged> {
    writer: Mutex<Writer<S>>,
    /// Signalled when a write finished.
    turn: Condvar,
    durable: RwLock<S>,
    hook: Mutex<Option<SyncHook>>,
    /// The state's size as stored plus the journal's ([`LoggedFile::weight`]).
    weight: AtomicU64,
    commits: AtomicU64,
    syncs: AtomicU64,
    max_batch: AtomicU64,
}

/// What a [`GroupLog`] has done since it was opened.
pub(crate) struct GroupStats {
    /// Changes taken in.
    pub commits: u64,
    /// Writes of the journal (one sync each), failed ones included.
    pub syncs: u64,
    /// The most changes one write carried.
    pub max_batch: u64,
    pub weight: u64,
}

fn poisoned() -> Error {
    Error::invalid("a lock was left by a crashed thread; restart Sentry Mate")
}

/// The error of a failed write, for each caller it fails (an [`Error`] can't be cloned).
fn share(e: &Error) -> Error {
    let io = |e: &std::io::Error| std::io::Error::new(e.kind(), e.to_string());
    match e {
        Error::Io(e) => Error::Io(io(e)),
        Error::Damaged { file, why } => Error::Damaged { file: file.clone(), why: why.clone() },
        Error::Version { file, found, supported } => {
            Error::Version { file: file.clone(), found: *found, supported: *supported }
        }
        Error::NoSuchCar(car) => Error::NoSuchCar(*car),
        Error::KeyTaken { key, car } => Error::KeyTaken { key: key.clone(), car: *car },
        Error::Invalid(why) => Error::Invalid(why.clone()),
        Error::Vault(vault::Error::Io(e)) => Error::Vault(vault::Error::Io(io(e))),
        Error::Vault(vault::Error::Damaged) => Error::Vault(vault::Error::Damaged),
        Error::Vault(vault::Error::NotSealed) => Error::Vault(vault::Error::NotSealed),
        Error::Vault(e) => Error::Io(std::io::Error::other(e.to_string())),
        Error::Corrupt(why) => Error::Corrupt(why.clone()),
        Error::Crashed(at) => Error::Crashed(*at),
    }
}

impl<S: Logged + Clone> GroupLog<S>
where
    S::Op: Clone,
{
    pub(crate) fn new(lf: LoggedFile<S>) -> GroupLog<S> {
        GroupLog {
            durable: RwLock::new(lf.state.clone()),
            weight: AtomicU64::new(lf.weight()),
            writer: Mutex::new(Writer { lf, queue: Vec::new(), writing: false, newest: HashMap::new() }),
            turn: Condvar::new(),
            hook: Mutex::new(None),
            commits: AtomicU64::new(0),
            syncs: AtomicU64::new(0),
            max_batch: AtomicU64::new(0),
        }
    }

    /// The state as the disk holds it, to read. Never waits for a write of the disk (only, for a moment, for a
    /// write just done to be applied to it).
    pub(crate) fn read(&self) -> Result<RwLockReadGuard<'_, S>> {
        self.durable.read().map_err(|_| poisoned())
    }

    pub(crate) fn set_hook(&self, hook: Option<SyncHook>) {
        *self.hook.lock().unwrap_or_else(PoisonError::into_inner) = hook;
    }

    pub(crate) fn stats(&self) -> GroupStats {
        GroupStats {
            commits: self.commits.load(Ordering::Relaxed),
            syncs: self.syncs.load(Ordering::Relaxed),
            max_batch: self.max_batch.load(Ordering::Relaxed),
            weight: self.weight.load(Ordering::Relaxed),
        }
    }

    /// Works out a change from the pending state with `f` (`None`: nothing to change) and commits it, returning
    /// once it is on disk. `key` is what the change is about (a car; 0 for a new car): a caller that finds nothing
    /// to change still waits for the newest change of its key taken in before it, since it decided from that, and
    /// fails if that one's write did.
    pub(crate) fn write<R>(&self, ctx: &Ctx, key: u64, f: impl FnOnce(&S) -> Result<(Option<S::Op>, R)>) -> Result<R> {
        let mut w = self.writer.lock().map_err(|_| poisoned())?;
        let (op, r) = f(&w.lf.state)?;
        let done = match op {
            Some(op) => {
                let bytes = S::encode_op(ctx, &op)?;
                w.lf.state.apply(op.clone());
                let done = Arc::new(Outcome::new());
                w.queue.push(Queued { bytes, op, done: done.clone() });
                w.newest.insert(key, done.clone());
                self.commits.fetch_add(1, Ordering::Relaxed);
                done
            }
            None => match w.newest.get(&key) {
                Some(d) => d.clone(),
                None => return Ok(r),
            },
        };
        self.wait(ctx, w, &done)?;
        Ok(r)
    }

    /// Waits until `done` is finished, leading writes while none is going on. A fold of the journal this caller did
    /// that failed is its error (the changes are on disk all the same, as with [`LoggedFile::commit`]).
    fn wait<'a>(&'a self, ctx: &Ctx, mut w: MutexGuard<'a, Writer<S>>, done: &Outcome) -> Result<()> {
        let mut folded = Ok(());
        loop {
            if let Some(out) = done.get() {
                return match out {
                    Err(e) => Err(share(e)),
                    Ok(()) => folded,
                };
            }
            if !w.writing && !w.queue.is_empty() {
                let (back, f) = self.lead(ctx, w);
                w = back;
                folded = folded.and(f);
                continue;
            }
            w = self.turn.wait(w).map_err(|_| poisoned())?;
        }
    }

    /// Writes everything queued with one write and one sync, then shows it to readers. Called with the lock, no
    /// write going on and something queued; returns with the lock again, and how folding the journal went (when it
    /// was due).
    fn lead<'a>(&'a self, ctx: &Ctx, mut w: MutexGuard<'a, Writer<S>>) -> (MutexGuard<'a, Writer<S>>, Result<()>) {
        let batch = std::mem::take(&mut w.queue);
        let (mut journal, log, generation) = w.lf.take_journal();
        w.writing = true;
        drop(w);
        self.syncs.fetch_add(1, Ordering::Relaxed);
        self.max_batch.fetch_max(batch.len() as u64, Ordering::Relaxed);
        let mut bytes = Vec::with_capacity(batch.len());
        let mut ops = Vec::with_capacity(batch.len());
        for q in batch {
            bytes.push(q.bytes);
            ops.push((q.op, q.done));
        }
        let hook = self.hook.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let written = hook.map_or(Ok(()), |h| h()).and_then(|()| {
            let j = match &mut journal {
                Some(j) => j,
                None => journal.insert(Journal::create(ctx, &log, generation)?),
            };
            j.append_all(&bytes)
        });
        let mut done = Vec::with_capacity(ops.len());
        if written.is_ok() {
            let mut d = self.durable.write().unwrap_or_else(PoisonError::into_inner);
            for (op, o) in ops {
                d.apply(op);
                done.push(o);
            }
        } else {
            done.extend(ops.into_iter().map(|(_, o)| o));
        }
        let mut w = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        w.lf.put_journal(journal);
        w.writing = false;
        let mut folded = Ok(());
        match written {
            Ok(()) => {
                for o in done {
                    let _ = o.set(Ok(()));
                }
                // (only with nothing queued: the pending state is then what the journal holds)
                if w.queue.is_empty() {
                    folded = w.lf.fold_if_due(ctx);
                }
            }
            Err(e) => {
                let e = Arc::new(e);
                for o in done.iter().chain(w.queue.iter().map(|q| &q.done)) {
                    let _ = o.set(Err(e.clone()));
                }
                w.queue.clear();
                w.lf.state = self.durable.read().unwrap_or_else(PoisonError::into_inner).clone();
            }
        }
        w.newest.retain(|_, o| o.get().is_none());
        self.weight.store(w.lf.weight(), Ordering::Relaxed);
        self.turn.notify_all();
        (w, folded)
    }

    /// Runs `f` once nothing is being written or waits to be, with every write held off until it returns: the
    /// files then hold the pending state, which is the durable one (to copy them whole).
    pub(crate) fn quiet<R>(&self, ctx: &Ctx, f: impl FnOnce(&LoggedFile<S>) -> Result<R>) -> Result<R> {
        let mut w = self.writer.lock().map_err(|_| poisoned())?;
        while w.writing || !w.queue.is_empty() {
            if w.writing {
                w = self.turn.wait(w).map_err(|_| poisoned())?;
            } else {
                let (back, folded) = self.lead(ctx, w);
                w = back;
                folded?;
            }
        }
        f(&w.lf)
    }
}
