//! A state written by many threads at once (the fleet: every car's summary, written several times a minute per car),
//! with group commit, and read without waiting for a write.
//!
//! A change is worked out from the state as it will be once everything taken in before it is written (the
//! *pending* state, under a short lock never held over a sync), applied to it, and queued with its encoded entry.
//! One caller at a time (the *leader*: whichever waiting caller finds no write going on) takes everything queued and
//! adds it to the journal with one write and one sync, then applies it to the *durable* state, which is what readers
//! read (under a read lock held only to copy out what was asked, never over a sync). A caller returns once its change
//! is on disk, or with its write's error, as with [`LoggedFile::commit`]; changes reach the journal, and readers, in
//! the order they were taken in. A caller whose decision was an error waits, the same way, for every change taken in
//! before it, so an error never stands on a change whose write then failed.
//!
//! Readers never see a change that isn't on disk yet, so a crash can't take back what a page has shown. A failed
//! write fails every change it carried and every change taken in behind it (each was worked out from a state that
//! held the failed ones); none of them is shown, and the pending state is put back to the durable one: memory stays
//! what the disk holds, as after a failed [`LoggedFile::commit`]. The journal cuts off whatever a failed write left
//! before its next write.
//!
//! The journal is folded into a new snapshot by the leader, from the durable state (exactly what the snapshot and
//! journal hold), with the journal still taken out: changes taken in meanwhile go to the new snapshot's journal, so
//! however busy the fleet is, a fold is never put off.
//!
//! A thread that panics with the lock held (deciding a change, folding) or while leading a write *breaks* the log:
//! the write it led and everything queued fails, nothing queued is written later, and every call from then on fails
//! with "restart Sentry Mate" (as a poisoned lock did before), so no caller waits for good on a write that never ends.

use crate::error::{Error, Result};
use crate::file::Ctx;
use crate::journal::Files;
use crate::logged::{Logged, LoggedFile, Tail};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, RwLockReadGuard};

/// Runs before each write of the journal, outside every lock (tests: parks, slows, fails or panics the write).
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
    /// The newest change taken in (maybe finished): what a caller whose decision was an error waits for.
    last: Option<Arc<Outcome>>,
    /// Callers of [`GroupLog::quiet`] holding new changes off until they are done.
    holding: usize,
    /// A thread panicked with the lock held or while leading: nothing is written any more.
    broken: bool,
}

impl<S: Logged> Writer<S> {
    /// Breaks the log: everything queued fails (and is never written), and so does every call from now on.
    fn break_off(&mut self) {
        if !self.broken {
            self.broken = true;
            let e = Arc::new(poisoned());
            for q in self.queue.drain(..) {
                let _ = q.done.set(Err(e.clone()));
            }
        }
    }

    /// Forgets the changes finished.
    fn tidy(&mut self) {
        self.newest.retain(|_, o| o.get().is_none());
        if self.last.as_ref().is_some_and(|o| o.get().is_some()) {
            self.last = None;
        }
    }
}

pub(crate) struct GroupLog<S: Logged> {
    writer: Mutex<Writer<S>>,
    /// Signalled when a write finished (or the log broke).
    turn: Condvar,
    durable: RwLock<S>,
    /// The state's files (they never move).
    files: Files,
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
        Error::Busy(car) => Error::Busy(*car),
    }
}

/// A leader's write in progress: the journal taken out, and the changes it carries. Dropped with the journal still
/// in hand, a panic cut the write short: the log breaks and every waiting caller is woken to its error.
struct Leading<'a, S: Logged> {
    log: &'a GroupLog<S>,
    tail: Option<Tail>,
    outcomes: Vec<Arc<Outcome>>,
}

impl<S: Logged> Drop for Leading<'_, S> {
    fn drop(&mut self) {
        let Some(tail) = self.tail.take() else { return };
        let mut w = self.log.writer.lock().unwrap_or_else(PoisonError::into_inner);
        w.lf.put_tail(tail);
        w.writing = false;
        w.break_off();
        // (failed with the lock held, in the step that breaks the log, as a failed write's are: a caller never finds
        // one failed and decides from a pending state still holding it; the changes may be on disk all the same, and
        // a restart replays whatever the journal holds)
        let e = Arc::new(poisoned());
        for o in &self.outcomes {
            let _ = o.set(Err(e.clone()));
        }
        w.tidy();
        self.log.turn.notify_all();
    }
}

impl<S: Logged + Clone> GroupLog<S>
where
    S::Op: Clone,
{
    pub(crate) fn new(lf: LoggedFile<S>) -> GroupLog<S> {
        GroupLog {
            durable: RwLock::new(lf.state.clone()),
            files: lf.files.clone(),
            weight: AtomicU64::new(lf.weight()),
            writer: Mutex::new(Writer {
                lf,
                queue: Vec::new(),
                writing: false,
                newest: HashMap::new(),
                last: None,
                holding: 0,
                broken: false,
            }),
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

    /// The writer's lock. Left by a thread that panicked with it held, it breaks the log (the same on every path,
    /// so a change is never written after its caller was told it failed).
    fn lock(&self) -> MutexGuard<'_, Writer<S>> {
        self.writer.lock().unwrap_or_else(|p| self.broke(p.into_inner()))
    }

    /// Waits for the next turn (see [`GroupLog::lock`]).
    fn sleep<'a>(&'a self, w: MutexGuard<'a, Writer<S>>) -> MutexGuard<'a, Writer<S>> {
        self.turn.wait(w).unwrap_or_else(|p| self.broke(p.into_inner()))
    }

    fn broke<'a>(&self, mut w: MutexGuard<'a, Writer<S>>) -> MutexGuard<'a, Writer<S>> {
        if !w.broken {
            w.break_off();
            self.turn.notify_all();
        }
        w
    }

    /// Works out a change from the pending state with `f` (`None`: nothing to change) and commits it, returning
    /// once it is on disk. `key` is what the change is about (a car; 0 for a new car): a caller that finds nothing
    /// to change still waits for the newest change of its key taken in before it, since it decided from that, and
    /// fails if that one's write did. An error from `f` is returned once every change taken in before it is on disk
    /// (it may stand on any of them); if one's write failed, that write's error is returned instead.
    pub(crate) fn write<R>(&self, ctx: &Ctx, key: u64, f: impl FnOnce(&S) -> Result<(Option<S::Op>, R)>) -> Result<R> {
        let mut w = self.lock();
        // (a backup or a shadow copy waiting for the queue to empty: nothing new is taken in until it is done)
        while w.holding > 0 && !w.broken {
            w = self.sleep(w);
        }
        if w.broken {
            return Err(poisoned());
        }
        let (op, r) = match f(&w.lf.state) {
            Ok(decided) => decided,
            Err(e) => {
                let Some(last) = w.last.clone().filter(|o| o.get().is_none()) else { return Err(e) };
                // (a fold this caller did that failed is not its error: its call failed anyway)
                let waited = self.wait(ctx, w, &last);
                return match last.get() {
                    Some(Err(failed)) => Err(share(failed)),
                    Some(Ok(())) => Err(e),
                    None => waited.and(Err(e)),
                };
            }
        };
        let done = match op {
            Some(op) => {
                let bytes = S::encode_op(ctx, &op)?;
                w.lf.state.apply(op.clone());
                let done = Arc::new(Outcome::new());
                w.queue.push(Queued { bytes, op, done: done.clone() });
                w.newest.insert(key, done.clone());
                w.last = Some(done.clone());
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
            if w.broken && !w.writing {
                // (never: breaking fails what is queued, and a write's changes are finished before it ends)
                return Err(poisoned());
            }
            if !w.writing && !w.queue.is_empty() {
                let (back, f) = self.lead(ctx, w, true);
                w = back;
                folded = folded.and(f);
                continue;
            }
            w = self.sleep(w);
        }
    }

    /// Writes everything queued with one write and one sync, then shows it to readers, and folds the journal if
    /// `fold` and it is due. Called with the lock, no write going on and something queued; returns with the lock
    /// again, and how folding went.
    fn lead<'a>(
        &'a self,
        ctx: &Ctx,
        mut w: MutexGuard<'a, Writer<S>>,
        fold: bool,
    ) -> (MutexGuard<'a, Writer<S>>, Result<()>) {
        let batch = std::mem::take(&mut w.queue);
        let mut lead = Leading { log: self, tail: Some(w.lf.take_tail()), outcomes: Vec::with_capacity(batch.len()) };
        w.writing = true;
        drop(w);
        self.syncs.fetch_add(1, Ordering::Relaxed);
        self.max_batch.fetch_max(batch.len() as u64, Ordering::Relaxed);
        let mut bytes = Vec::with_capacity(batch.len());
        let mut ops = Vec::with_capacity(batch.len());
        for q in batch {
            bytes.push(q.bytes);
            ops.push(q.op);
            lead.outcomes.push(q.done);
        }
        let hook = self.hook.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let written = hook.map_or(Ok(()), |h| h()).and_then(|()| match lead.tail.as_mut() {
            Some(t) => t.append_all(ctx, &self.files, &bytes),
            None => Err(poisoned()), // (never: the journal is in hand until put back)
        });
        if written.is_ok() {
            let mut d = self.durable.write().unwrap_or_else(PoisonError::into_inner);
            for op in ops {
                d.apply(op);
            }
        }
        let written = written.map_err(Arc::new);
        if written.is_ok() {
            for o in &lead.outcomes {
                let _ = o.set(Ok(()));
            }
        }
        // (a failed write's changes are failed below, with the lock held and the pending state put back: a caller
        // that finds one failed never decides from a state still holding them)
        let mut folded = Ok(());
        if fold && written.is_ok() && lead.tail.as_ref().is_some_and(|t| t.fold_due::<S>(ctx)) {
            // the callers of what was written go on meanwhile; changes taken in wait for the new journal
            {
                let _w = self.lock();
                self.turn.notify_all();
            }
            let d = self.durable.read().unwrap_or_else(PoisonError::into_inner);
            if let Some(t) = lead.tail.as_mut() {
                folded = t.fold_from(ctx, &self.files, &*d, S::FOLD);
            }
        }
        let mut w = self.lock();
        if let Some(t) = lead.tail.take() {
            w.lf.put_tail(t);
        }
        w.writing = false;
        self.turn.notify_all();
        if let Err(e) = &written {
            w.lf.state = self.durable.read().unwrap_or_else(PoisonError::into_inner).clone();
            for o in &lead.outcomes {
                let _ = o.set(Err(e.clone()));
            }
            for q in w.queue.drain(..) {
                let _ = q.done.set(Err(e.clone()));
            }
        }
        w.tidy();
        self.weight.store(w.lf.weight(), Ordering::Relaxed);
        (w, folded)
    }

    /// Runs `f` once nothing is being written or waits to be, with every write held off until it returns: the
    /// files then hold the pending state, which is the durable one (to copy them whole). Never folds: a copy needs
    /// no fold, so a fold that can't be written (a full disk) never fails one.
    /// New changes are held off from the start (see [`Holding`]), so the queue empties within a write or two
    /// however busy the fleet is.
    pub(crate) fn quiet<R>(&self, ctx: &Ctx, f: impl FnOnce(&LoggedFile<S>) -> Result<R>) -> Result<R> {
        self.held(ctx, |w| f(&w.lf))
    }

    /// Writes the state as a new snapshot and drops the journal, however short it is, with writes held off as for
    /// [`GroupLog::quiet`].
    pub(crate) fn fold(&self, ctx: &Ctx) -> Result<()> {
        self.held(ctx, |w| {
            let r = w.lf.fold(ctx, S::FOLD);
            self.weight.store(w.lf.weight(), Ordering::Relaxed);
            r
        })
    }

    fn held<R>(&self, ctx: &Ctx, f: impl FnOnce(&mut Writer<S>) -> Result<R>) -> Result<R> {
        let mut w = self.lock();
        if w.broken {
            return Err(poisoned());
        }
        w.holding += 1;
        let mut hold = Holding { log: self, w: Some(w) };
        loop {
            let Some(mut w) = hold.w.take() else { return Err(poisoned()) }; // (never: put back each turn)
            if w.broken {
                hold.w = Some(w);
                return Err(poisoned());
            }
            if w.writing {
                w = self.sleep(w);
            } else if !w.queue.is_empty() {
                w = self.lead(ctx, w, false).0;
            } else {
                let r = f(&mut w);
                hold.w = Some(w);
                return r;
            }
            hold.w = Some(w);
        }
    }
}

/// A [`GroupLog::quiet`] holding new changes off (with the writer's lock, or between turns without it). Dropped,
/// returned or panicked, it lets them go on.
struct Holding<'a, S: Logged + Clone>
where
    S::Op: Clone,
{
    log: &'a GroupLog<S>,
    w: Option<MutexGuard<'a, Writer<S>>>,
}

impl<S: Logged + Clone> Drop for Holding<'_, S>
where
    S::Op: Clone,
{
    fn drop(&mut self) {
        let mut w = match self.w.take() {
            Some(w) => w,
            None => self.log.lock(),
        };
        w.holding -= 1;
        self.log.turn.notify_all();
    }
}
