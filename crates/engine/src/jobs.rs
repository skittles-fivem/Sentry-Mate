//! Rebuilding a car (or every car) from its raw logs: everything worked out from CAN logs in the period is taken out,
//! then each log is worked on again in time order, as if it had just arrived. Imported TeslaMate rows are never taken
//! out. A job runs in the background, counts its progress, and can be cancelled; a restart carries on with it (the car
//! keeps a mark until its logs are all done again, and [`Engine::reconcile`] picks the rest up).
//!
//! **One rebuild per car at a time, asks joined.** A job not started yet takes in every later ask for its car (or,
//! one of every car, for any car): its period widened, its work and causes added. A rebuild a saved setting asks for
//! waits [`crate::Options::rebuild_settle_ms`] first (each later ask moves that on), so a few saves in a row are one
//! rebuild; one asked for while the car's job runs waits for it to end, and the asks meanwhile are one job after it.
//! An admin's plain ask brings no change of its own: a whole rebuild under way that holds its period does it, whatever
//! asked for that one, and one a look at the car carries on after a restart goes on where it is
//! ([`Engine::goes_on_with`]), what it made kept.
//!
//! **Only what changed.** A job does the least that gives the same history ([`What`]): a car's GPS layout changed,
//! only its logs whose positions came from the Screenmate's own GPS frames are decoded again (the rest read the same
//! whatever the layout); a car's source order changed, its windows are built again from what is stored (the order
//! only says which input wins when they are joined), nothing decoded again. Each is noted on the car before its job
//! starts and cleared once done, so a restart in between does it then ([`records::Redo`]). A whole rebuild asked for is
//! noted on its cars the same way ([`records::rebuild_asked`]) until its job puts the car's mark.

use crate::history::Run;
use crate::records::{self, Outcome, RebuildMark, Redo};
use crate::versions::Cause;
use crate::{Engine, Event, Result, lock, now_ms};
use model::CarId;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Held from the note of a whole rebuild asked for to its job being listed, and by whoever takes notes away
/// ([`records::rebuild_asked`]), so a note is never taken for one no job is there for, nor taken away unseen. Lock
/// order: a car's lock, then this, then the jobs' locks.
static ASKS: Mutex<()> = Mutex::new(());

/// Whether the period `a` holds all of `b`.
fn holds_all(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 <= b.0 && b.1 <= a.1
}

/// The days at most that are looked at for whether a car's history follows its preferred CAN key
/// ([`Engine::follows_another_key`]), the other key's logs decoded in each at most, and the seconds that show it.
const FOLLOW_DAYS: usize = 16;
const FOLLOW_LOGS: usize = 8;
const FOLLOW_SECONDS: usize = 3;

/// The spans of the samples of the day's decoded logs, by their start, with their names: those of the CAN key `key`
/// (`of_it`), or those of every other.
fn sample_spans<'a>(rec: &'a records::DayRec, key: &str, of_it: bool) -> Vec<((u64, u64), &'a str)> {
    let mut out = Vec::new();
    for (name, e) in &rec.logs {
        if let Outcome::Decoded { samples_from_ms: Some(a), samples_to_ms: Some(b), .. } = &e.outcome
            && (e.key == key) == of_it
        {
            out.push(((*a, *b), name.as_str()));
        }
    }
    out.sort_unstable();
    out
}

/// How long the span shares with the last of `others` (by their start) that begins before it ends.
fn shared_ms((a, b): (u64, u64), others: &[((u64, u64), &str)]) -> u64 {
    let before = others.partition_point(|o| o.0.0 < b);
    others[..before].last().map_or(0, |o| o.0.1.min(b).saturating_sub(o.0.0.max(a)))
}

/// What to rebuild: a car or every car, over a period (both ends open by default: the whole history).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Scope {
    pub car: Option<CarId>,
    pub from_ms: Option<u64>,
    pub to_ms: Option<u64>,
}

impl Scope {
    pub fn car(car: CarId) -> Scope {
        Scope { car: Some(car), ..Scope::default() }
    }
    pub fn all() -> Scope {
        Scope::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Running,
    Done,
    Cancelled,
    Failed,
}

/// A rebuild job as it is now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Job {
    pub id: u64,
    pub car: Option<CarId>,
    pub status: JobStatus,
    /// Logs worked on, and to work on (grows as each car's logs are counted).
    pub done: u64,
    pub total: u64,
    /// Of the logs worked on, those that could not be (their stored file could not be read, mostly).
    pub failed: u64,
    /// Logs the job passed over, each said (the first few): a GPS layout change's logs that are not stored or do not
    /// read, whose positions stay as they were decoded. Not failures.
    pub passed_over: Vec<String>,
    pub from_ms: u64,
    pub to_ms: u64,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub took_ms: Option<u64>,
    pub error: Option<String>,
    /// What it does: `car` (the history made again from the logs), else `positions` and/or `inputs` ([`What`]).
    pub kind: String,
    /// Why it runs (every ask it took in).
    pub causes: Vec<Cause>,
    /// Not started yet: it waits for asks to settle, or for the car's job under way to end.
    pub waiting: bool,
}

/// What a job does for its cars.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct What {
    /// Everything worked out from the logs in the period, made again (covers the rest).
    pub whole: bool,
    /// Only the logs whose positions came from the Screenmate's own GPS frames, decoded again.
    pub positions: bool,
    /// The windows built again from what is stored (the inputs joined again), nothing decoded again.
    pub inputs: bool,
}

impl What {
    pub const WHOLE: What = What { whole: true, positions: false, inputs: false };
    pub const POSITIONS: What = What { whole: false, positions: true, inputs: false };

    pub const INPUTS: What = What { whole: false, positions: false, inputs: true };

    fn join(self, o: What) -> What {
        What { whole: self.whole || o.whole, positions: self.positions || o.positions, inputs: self.inputs || o.inputs }
    }

    pub fn word(self) -> String {
        if self.whole {
            return "car".into();
        }
        let mut v = Vec::new();
        if self.positions {
            v.push("positions");
        }
        if self.inputs {
            v.push("inputs");
        }
        v.join("+")
    }
}

pub(crate) struct JobState {
    id: u64,
    car: Option<CarId>,
    from_ms: AtomicU64,
    to_ms: AtomicU64,
    started_ms: AtomicU64,
    /// When it was last logged as running long ([`Engine::log_long_jobs`]).
    logged_ms: AtomicU64,
    what: Mutex<What>,
    causes: Mutex<Vec<Cause>>,
    /// Started (no longer takes in later asks).
    started: AtomicBool,
    /// It does not start before this (ms).
    settle_until: AtomicU64,
    done: AtomicU64,
    total: AtomicU64,
    /// (shared with a full rebuild's catch-up of the days it finds final: a pause or cancel stops that mid-day)
    cancel: Arc<AtomicBool>,
    status: Mutex<JobStatus>,
    finished_ms: Mutex<Option<u64>>,
    error: Mutex<Option<String>>,
    /// Bytes of the logs worked on, and to work on (their stored length).
    pub(crate) bytes_done: AtomicU64,
    pub(crate) bytes_total: AtomicU64,
    /// When the last log was done (ms).
    pub(crate) last_step_ms: AtomicU64,
    /// The logs that could not be worked on, and what went wrong (the first few).
    pub(crate) log_errors: Mutex<Vec<(String, String)>>,
    /// Every log that could not be worked on (their names): they count as worked on, never as made again.
    pub(crate) failed_logs: Mutex<Vec<String>>,
    /// The logs passed over and why (the first [`MAX_LOG_ERRORS`]): kept apart from the failed ones, so they never
    /// take a failure's place or reason.
    pub(crate) passed_over: Mutex<Vec<(String, String)>>,
    /// A full rebuild's: its progress is noted as it goes ([`crate::full`]).
    pub(crate) full: bool,
    /// A full rebuild's: the engine whose rebuild it is. The decoding itself runs on a second engine over the
    /// shadow, which has no record of the rebuild: the progress is noted on this one.
    owner: Option<Engine>,
    /// Tests: stop as by a crash once this many logs are done (0: never).
    crash_after: AtomicU64,
    /// A full rebuild's: the days of the car (as the shadow has them) whose logs were all decoded in this pass and
    /// whose pack readings were worked out ([`Engine::full_days_final`]): in memory only, counted again on each start.
    pub(crate) days_final: AtomicU64,
    /// A full rebuild's: the car's logs that need no work (decoded by this rebuild before a restart), and their bytes,
    /// once the car's logs are counted ([`JobState::counted`]); `None` until then, the totals not known yet.
    before: Mutex<Option<(u64, u64)>>,
    /// The cars a whole rebuild put its mark on (done since, or the mark left for the next start): a stop leaves a
    /// mark on the others ([`Engine::rebuild_left_for_next_start`]).
    marked: Mutex<BTreeSet<CarId>>,
}

/// Where a full rebuild's car under way stands, the logs decoded before a restart counted in
/// ([`JobState::full_counts`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FullCounts {
    pub(crate) days: u64,
    pub(crate) logs_done: u64,
    pub(crate) logs_total: u64,
    pub(crate) bytes_done: u64,
    pub(crate) bytes_total: u64,
    /// The logs and bytes of them decoded before a restart: the speed is of the rest.
    pub(crate) logs_before: u64,
    pub(crate) bytes_before: u64,
}

/// How a job's wait to start ended ([`Engine::job_wait`]).
enum Wait {
    Start,
    /// Cancelled before it started.
    Cancelled,
    /// The engine is stopping: it never starts ([`Engine::rebuild_left_for_next_start`]).
    Stopped,
}

/// A job's log errors kept at most (as many as a full rebuild's record keeps).
pub(crate) const MAX_LOG_ERRORS: usize = 50;

impl JobState {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub(crate) fn add_total(&self, n: u64, bytes: u64) {
        self.total.fetch_add(n, Ordering::SeqCst);
        self.bytes_total.fetch_add(bytes, Ordering::SeqCst);
    }

    pub(crate) fn step(&self, e: &Engine, car: Option<CarId>, bytes: u64) {
        self.bytes_done.fetch_add(bytes, Ordering::SeqCst);
        self.last_step_ms.store(now_ms(), Ordering::SeqCst);
        let done = self.done.fetch_add(1, Ordering::SeqCst) + 1;
        let total = self.total.load(Ordering::SeqCst);
        if self.full {
            if let Some(o) = &self.owner {
                o.full_noted();
                // (tests: a decoding that takes a while; cut short once the test sets the pause to 0, so a long one
                // lasts until the test lets it go)
                let pause = std::time::Duration::from_millis(o.inner.full_log_pause_ms.load(Ordering::SeqCst));
                let began = std::time::Instant::now();
                while o.inner.full_hold_after_logs.load(Ordering::SeqCst) == done {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                while began.elapsed() < pause && o.inner.full_log_pause_ms.load(Ordering::SeqCst) > 0 {
                    std::thread::sleep(pause.saturating_sub(began.elapsed()).min(std::time::Duration::from_millis(5)));
                }
            }
        } else {
            if done.is_multiple_of(50) || done == total {
                e.emit(Event::Job { job: self.id, car, status: JobStatus::Running, done, total });
            }
            // (tests: a decoding that takes a while)
            let pause = e.inner.job_log_pause_ms.load(Ordering::SeqCst);
            if pause > 0 {
                std::thread::sleep(std::time::Duration::from_millis(pause));
            }
        }
    }

    /// Tests: whether the worker stops here as by a crash (once).
    /// Whether the server of a full rebuild's job is stopping ([`Engine::stopping`]): its worker goes no further.
    pub(crate) fn stopping(&self) -> bool {
        self.owner.as_ref().is_some_and(|o| o.full_not_stopping().is_err())
    }

    pub(crate) fn crash_now(&self) -> bool {
        let n = self.crash_after.load(Ordering::SeqCst);
        n > 0 && self.done.load(Ordering::SeqCst) >= n && self.crash_after.swap(0, Ordering::SeqCst) > 0
    }

    /// A log that could not be worked on: counted, and what went wrong kept for the job's status (the first
    /// [`MAX_LOG_ERRORS`]). A log the store can't give is said so (the store's own words are for an uploader).
    pub(crate) fn log_failed(&self, name: &str, why: &crate::Error) {
        let said = match why {
            crate::Error::Store(_) => "could not be read: its stored file (or the day's pack it is in) is damaged or \
                                       cut short; the server's log names the file"
                .to_string(),
            e => format!("could not be decoded: {e}"),
        };
        lock(&self.failed_logs).push(name.to_string());
        let mut v = lock(&self.log_errors);
        if v.len() < MAX_LOG_ERRORS {
            v.push((name.to_string(), said));
        }
    }

    /// A log the job passes over, said in the job's status beside the failed ones (the first [`MAX_LOG_ERRORS`]) and
    /// counted as worked on, not as failed: nothing in it could be done, and nothing went wrong.
    pub(crate) fn log_passed_over(&self, name: &str, said: &str) {
        let mut v = lock(&self.passed_over);
        if v.len() < MAX_LOG_ERRORS {
            v.push((name.to_string(), said.to_string()));
        }
    }

    /// The logs that could not be worked on.
    pub(crate) fn failed(&self) -> Vec<String> {
        lock(&self.failed_logs).clone()
    }

    /// A full rebuild's: the logs of the car that need no work (decoded by this rebuild before a restart), told
    /// to the rebuild's own engine once they are counted (after [`JobState::add_total`]: the totals are known now).
    pub(crate) fn counted(&self, skipped: u64, skipped_bytes: u64) {
        *lock(&self.before) = Some((skipped, skipped_bytes));
        if let Some(o) = &self.owner {
            o.full_counted(skipped, skipped_bytes);
        }
    }

    /// A full rebuild's: the shadow's days in `range` (record days) are final, every log of them decoded in this
    /// pass: their pack readings are worked out now and counted ([`Engine::full_days_final`]). Nothing for any other
    /// job.
    pub(crate) fn mark_days_final(&self, se: &Engine, car: CarId, range: impl std::ops::RangeBounds<u32>) {
        if !self.full {
            return;
        }
        if let Some(o) = &self.owner {
            let n = o.full_days_final(se, car, range, &self.cancel);
            self.days_final.fetch_add(n, Ordering::SeqCst);
        }
    }

    pub(crate) fn cancel_now(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// A full rebuild's: where its car stands, `None` until the car's logs are counted. The days are read first: a day
    /// is counted after its logs, so a look never has more days than its logs allow.
    pub(crate) fn full_counts(&self) -> Option<FullCounts> {
        let days = self.days_final.load(Ordering::SeqCst);
        let (logs, bytes) = (*lock(&self.before))?;
        let (done, total, bytes_done, bytes_total) = self.counts();
        Some(FullCounts {
            days,
            logs_done: logs + done,
            logs_total: logs + total,
            bytes_done: bytes + bytes_done,
            bytes_total: bytes + bytes_total,
            logs_before: logs,
            bytes_before: bytes,
        })
    }

    pub(crate) fn counts(&self) -> (u64, u64, u64, u64) {
        (
            self.done.load(Ordering::SeqCst),
            self.total.load(Ordering::SeqCst),
            self.bytes_done.load(Ordering::SeqCst),
            self.bytes_total.load(Ordering::SeqCst),
        )
    }

    /// A job state of a full rebuild's car (never listed with [`Engine::jobs`]).
    pub(crate) fn for_full(car: CarId, owner: &Engine, crash_after: Option<u64>) -> JobState {
        let mut s = JobState::new(0, Some(car), 0, u64::MAX);
        s.full = true;
        s.owner = Some(owner.clone());
        s.crash_after.store(crash_after.unwrap_or(0), Ordering::SeqCst);
        s.started.store(true, Ordering::SeqCst);
        s
    }

    fn new(id: u64, car: Option<CarId>, from_ms: u64, to_ms: u64) -> JobState {
        JobState {
            id,
            car,
            from_ms: AtomicU64::new(from_ms),
            to_ms: AtomicU64::new(to_ms),
            started_ms: AtomicU64::new(now_ms()),
            logged_ms: AtomicU64::new(0),
            what: Mutex::new(What::WHOLE),
            causes: Mutex::new(Vec::new()),
            started: AtomicBool::new(false),
            settle_until: AtomicU64::new(0),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            cancel: Arc::new(AtomicBool::new(false)),
            status: Mutex::new(JobStatus::Running),
            finished_ms: Mutex::new(None),
            error: Mutex::new(None),
            bytes_done: AtomicU64::new(0),
            bytes_total: AtomicU64::new(0),
            last_step_ms: AtomicU64::new(now_ms()),
            log_errors: Mutex::new(Vec::new()),
            passed_over: Mutex::new(Vec::new()),
            failed_logs: Mutex::new(Vec::new()),
            full: false,
            owner: None,
            days_final: AtomicU64::new(0),
            before: Mutex::new(None),
            crash_after: AtomicU64::new(0),
            marked: Mutex::new(BTreeSet::new()),
        }
    }

    fn period(&self) -> (u64, u64) {
        (self.from_ms.load(Ordering::SeqCst), self.to_ms.load(Ordering::SeqCst))
    }

    fn view(&self) -> Job {
        let finished_ms = *lock(&self.finished_ms);
        let (from_ms, to_ms) = self.period();
        let started_ms = self.started_ms.load(Ordering::SeqCst);
        Job {
            id: self.id,
            car: self.car,
            status: *lock(&self.status),
            done: self.done.load(Ordering::SeqCst),
            total: self.total.load(Ordering::SeqCst),
            failed: lock(&self.failed_logs).len() as u64,
            passed_over: lock(&self.passed_over).iter().map(|(log, why)| format!("The log {log} was {why}.")).collect(),
            from_ms,
            to_ms,
            started_ms,
            finished_ms,
            took_ms: finished_ms.map(|f| f.saturating_sub(started_ms)),
            error: lock(&self.error).clone(),
            kind: lock(&self.what).word(),
            causes: lock(&self.causes).clone(),
            waiting: !self.started.load(Ordering::SeqCst),
        }
    }

    /// A later ask taken in (not started yet): its period, work and cause added; `settle`: the start moved on.
    fn take_in(&self, from_ms: u64, to_ms: u64, what: What, cause: Cause, settle_until: u64) {
        self.from_ms.fetch_min(from_ms, Ordering::SeqCst);
        self.to_ms.fetch_max(to_ms, Ordering::SeqCst);
        {
            let mut w = lock(&self.what);
            *w = w.join(what);
        }
        Cause::add(&mut lock(&self.causes), cause);
        self.settle_until.fetch_max(settle_until, Ordering::SeqCst);
    }
}

/// Counts the rebuild jobs running at once (tests: the most there were at once).
struct RunningGuard<'a>(&'a crate::Inner);

impl<'a> RunningGuard<'a> {
    fn new(inner: &'a crate::Inner) -> Self {
        let now = inner.rebuilds_running.fetch_add(1, Ordering::SeqCst) + 1;
        inner.rebuilds_overlap.fetch_max(now, Ordering::SeqCst);
        RunningGuard(inner)
    }
}

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        self.0.rebuilds_running.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Engine {
    /// Tests: makes the rebuild jobs that wait to start meet at `barrier` once, each, when they are free to start.
    #[doc(hidden)]
    pub fn job_start_hook_set(&self, barrier: Option<Arc<std::sync::Barrier>>) {
        *lock(&self.inner.job_start_hook) = barrier;
    }

    /// Tests: the most rebuild jobs that ran at once since the engine started.
    #[doc(hidden)]
    pub fn rebuilds_overlap_max(&self) -> u64 {
        self.inner.rebuilds_overlap.load(Ordering::SeqCst)
    }

    /// Makes the next rebuild job stop as by a crash once it worked on `logs` logs (tests: the mark it kept is
    /// what a restart carries on from).
    #[doc(hidden)]
    pub fn rebuild_crash_after_logs(&self, logs: Option<u64>) {
        *lock(&self.inner.job_crash_logs) = logs;
    }

    /// Starts a rebuild in the background and returns at once (an admin's: the history of the period made again).
    pub fn rebuild(&self, scope: Scope) -> Result<Job> {
        self.rebuild_because(scope, What::WHOLE, Cause::owner(None), false)
    }

    /// Asks for a rebuild of `what` over `scope`, for `cause`: a job of the car (or of every car) that has not
    /// started yet takes it in; else a new one starts once the car's job under way ended (and, with `settle`, once
    /// [`crate::Options::rebuild_settle_ms`] passed with no later ask). Returns the job that will do it.
    ///
    /// Once the engine is stopping none is started (an error): the job writes the data folder by itself, and a stop
    /// waits for the job under way ([`Engine::stop_writers`]), which ends at its next safe step, what it did not do left
    /// marked for the next start ([`Engine::rebuild_left_for_next_start`]).
    ///
    /// A whole rebuild is noted on its cars before its job is listed ([`records::rebuild_asked`]), until the job has
    /// put its mark there: a server killed while it waits asks for it again at its next start ([`Engine::ask_again`]).
    pub fn rebuild_because(&self, scope: Scope, what: What, cause: Cause, settle: bool) -> Result<Job> {
        let handle = self.handle()?;
        let (from_ms, to_ms) =
            (scope.from_ms.unwrap_or(0), scope.to_ms.unwrap_or(u64::MAX).max(scope.from_ms.unwrap_or(0)));
        // (taken before the job is listed: one that never starts is never listed as waiting)
        let Some(writer) = self.writer() else {
            // the change that asks for a whole rebuild is already stored (a preferred key, logs moved to the car): its
            // mark is put here and now, so the next start makes the period again; a narrow rebuild's note was put
            // before it was asked for ([`Engine::note_redo`]). Only by a caller that holds a writer (a request's, a
            // repair's, a job's): a stop that ended its wait for the writers sees nothing written after; one asked for
            // with none is refused unmarked
            if what.whole {
                let Some(held) = self.writer_while_held() else {
                    tracing::warn!(
                        "a whole rebuild asked for after the engine's stop ended is not marked: nothing writes the data \
                         folder then"
                    );
                    return Err(crate::Error::Other(crate::STOPPED_HERE.into()));
                };
                for car in self.rebuild_cars(scope.car)? {
                    self.mark_rebuild_left(&held, car, (from_ms, to_ms), std::slice::from_ref(&cause))?;
                }
            }
            return Err(crate::Error::Other(crate::STOPPED_HERE.into()));
        };
        // (an admin's ask the car's mark covers: the mark is what a restart carries on from, no note besides, which the
        // next start would make the whole of again)
        let covered = |c| self.goes_on_with(c, (from_ms, to_ms), std::slice::from_ref(&cause)).is_some();
        let marked = what.whole && scope.car.is_some_and(covered);
        let settle_until = if settle { now_ms().saturating_add(self.inner.opts.rebuild_settle_ms) } else { 0 };
        let st = {
            let _asks = lock(&ASKS);
            // (asked again while it runs, a page that gave up waiting say: the one under way does it)
            if let Some(st) = self.owners_job_running(scope.car, (from_ms, to_ms), what, &cause) {
                return Ok(st.view());
            }
            if what.whole && !marked {
                self.note_asked(scope.car, (from_ms, to_ms))?;
            }
            let mut pending = lock(&self.inner.pending_jobs);
            let waiting = pending.get(&scope.car).or_else(|| scope.car.and(pending.get(&None))).cloned();
            // (never one cancelled that has not noticed yet: it does nothing any more)
            if let Some(st) = waiting.filter(|st| !st.cancelled()) {
                st.take_in(from_ms, to_ms, what, cause, settle_until);
                return Ok(st.view());
            }
            let id = self.inner.next_job.fetch_add(1, Ordering::SeqCst);
            let st = Arc::new(JobState::new(id, scope.car, from_ms, to_ms));
            st.crash_after.store(lock(&self.inner.job_crash_logs).take().unwrap_or(0), Ordering::SeqCst);
            *lock(&st.what) = what;
            lock(&st.causes).push(cause);
            st.settle_until.store(settle_until, Ordering::SeqCst);
            pending.insert(scope.car, st.clone());
            lock(&self.inner.jobs).insert(id, st.clone());
            st
        };
        let e = self.clone();
        self.inner.outstanding_add();
        let job = st.clone();
        Engine::background(&handle, "engine-rebuild", writer, move || {
            // (the engine stopping ends it at its next safe step, and stops a decoding of a stored log under way)
            // (a panic ends the job as failed: one still said to run would keep every later rebuild of the car waiting)
            let run = std::panic::AssertUnwindSafe(|| {
                crate::query::decoding::with_cancel(e.inner.stopping.clone(), || match e.job_wait(&st) {
                    Wait::Start => e.run_rebuild(&st),
                    Wait::Cancelled => Ok(()),
                    Wait::Stopped => Err(crate::Error::Other(crate::STOPPED_HERE.into())),
                })
            });
            let r = std::panic::catch_unwind(run)
                .unwrap_or_else(|_| Err(crate::Error::Other("the rebuild stopped on an error of the server's".into())));
            // ended by the stop: what it did not do is left marked for the next start (no failure)
            let stopped = r.as_ref().is_err_and(Engine::stopped_here);
            let r = if stopped { e.rebuild_left_for_next_start(&st) } else { r };
            // (cancelled: what it had not begun is not wanted any more)
            if !stopped
                && st.cancelled()
                && let Err(x) = e.asked_cancelled(&st)
            {
                tracing::warn!("a cancelled rebuild is still noted as asked for: {x}");
            }
            let status = match &r {
                Ok(()) if stopped => {
                    *lock(&st.error) = Some(crate::STOPPED_HERE.into());
                    JobStatus::Cancelled
                }
                Err(err) => {
                    *lock(&st.error) = Some(err.to_string());
                    e.failed(err);
                    JobStatus::Failed
                }
                Ok(()) if st.cancelled() => JobStatus::Cancelled,
                Ok(()) => JobStatus::Done,
            };
            let finished = now_ms();
            // (the rebuilds' history first: a job seen as ended is in it)
            let v = st.view();
            e.note_rebuild(Run {
                kind: v.kind.clone(),
                cars: v.car.into_iter().collect(),
                all: v.car.is_none(),
                causes: v.causes.clone(),
                state: match status {
                    JobStatus::Failed => "failed",
                    JobStatus::Cancelled => "cancelled",
                    _ => "done",
                }
                .into(),
                started_ms: v.started_ms,
                finished_ms: finished,
                logs: v.done,
                parts: Vec::new(),
            });
            *lock(&st.status) = status;
            *lock(&st.finished_ms) = Some(finished);
            e.emit(Event::Job { job: v.id, car: v.car, status, done: v.done, total: v.total });
            // (failed part way: what it cleared, or was noted for it, is made by a look a little later)
            if let Err(err) = &r {
                for car in e.rebuild_cars(st.car).unwrap_or_default() {
                    e.rebuild_owed_later(car, err);
                }
            }
            e.inner.outstanding_sub();
        });
        Ok(job.view())
    }

    /// The rebuild under way that an ask by the owner (a whole one of `span`, of the same car or of every car) is
    /// covered by: a whole one holding all of the span, whatever it was asked for. `None` for any other ask: a change
    /// stored since the job began (a preferred key, rows moved) is not in what it has made already.
    fn owners_job_running(
        &self,
        car: Option<CarId>,
        span: (u64, u64),
        what: What,
        cause: &Cause,
    ) -> Option<Arc<JobState>> {
        if !what.whole || cause.code != "owner" {
            return None;
        }
        lock(&self.inner.jobs)
            .values()
            .find(|j| {
                j.car == car
                    && j.started.load(Ordering::SeqCst)
                    && *lock(&j.status) == JobStatus::Running
                    && !j.cancelled()
                    && lock(&j.what).whole
                    && holds_all(j.period(), span)
            })
            .cloned()
    }

    /// The car's rebuild mark that a whole rebuild of `span` asked for by `causes` goes on with, never clearing the
    /// car again over what was made since: an admin's plain ask alone (it brings no change of its own), the mark holding
    /// all of the span. `None` where the car must be made from the start: a change asks (a preferred key, times dated
    /// again), or one asked for is not begun yet; the drives table was repaired and is not whole; the last look at the
    /// car or its last rebuild failed, as on stored data that only a clearing mends; a full rebuild for a new version
    /// is owed, until which logs made with older rules are passed over.
    fn goes_on_with(&self, car: CarId, span: (u64, u64), causes: &[Cause]) -> Option<RebuildMark> {
        let db = &self.inner.db;
        if causes.is_empty() || causes.iter().any(|c| c.code != "owner") {
            return None;
        }
        let mark = records::rebuild_mark(db, car).ok()?.filter(|m| holds_all((m.from_ms, m.to_ms), span))?;
        let repair = self.repair_report(car).ok()?;
        let whole = !records::rebuild_asked(db, car).ok()?.is_empty()
            || self.repair_running(car)
            || repair.is_some_and(|r| r.running() || r.cut_off())
            || self.version_held(car)
            || lock(&self.inner.look_failed).contains(&car);
        (!whole).then_some(mark)
    }

    /// Whether a rebuild of the car is left to do: its mark there, a narrow one noted, or a whole one asked for.
    pub(crate) fn rebuild_owed(&self, car: CarId) -> bool {
        let db = &self.inner.db;
        records::rebuild_mark(db, car).ok().flatten().is_some()
            || records::redo(db, car, Redo::Positions).unwrap_or(None).is_some()
            || records::redo(db, car, Redo::Inputs).unwrap_or(None).is_some()
            || !records::rebuild_asked(db, car).unwrap_or_default().is_empty()
    }

    /// Waits until the job may start (its settle time passed, no job of its cars under way), then takes it out of
    /// the jobs that take in later asks. Not when it was cancelled before it started, nor once the engine is stopping
    /// (then once no other job of its cars runs: that one ends at its next safe step, and leaves its own marks).
    fn job_wait(&self, st: &Arc<JobState>) -> Wait {
        let mut hooked = false;
        loop {
            let stopping = self.is_stopping();
            if st.cancelled() || stopping && !self.job_busy(st) {
                let mut pending = lock(&self.inner.pending_jobs);
                if pending.get(&st.car).is_some_and(|p| Arc::ptr_eq(p, st)) {
                    pending.remove(&st.car);
                }
                return if st.cancelled() { Wait::Cancelled } else { Wait::Stopped };
            }
            if stopping {
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            let now = now_ms();
            let until = st.settle_until.load(Ordering::SeqCst);
            if now < until {
                std::thread::sleep(std::time::Duration::from_millis((until - now).min(100)));
                continue;
            }
            // tests: both jobs of a pair are here, free to start, before either takes the lock
            if !std::mem::replace(&mut hooked, true) {
                let barrier = lock(&self.inner.job_start_hook).clone();
                if let Some(b) = barrier {
                    b.wait();
                }
            }
            // (the check and the start are one step under the lock the waiting jobs are kept in: two jobs of the
            // same car never both find it free. Lock order: `pending_jobs`, then `jobs`)
            let mut pending = lock(&self.inner.pending_jobs);
            if self.job_busy(st) {
                drop(pending);
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            // (an ask taken in just now moved the start on)
            if st.settle_until.load(Ordering::SeqCst) > now_ms() {
                continue;
            }
            if pending.get(&st.car).is_some_and(|p| Arc::ptr_eq(p, st)) {
                pending.remove(&st.car);
            }
            st.started_ms.store(now_ms(), Ordering::SeqCst);
            st.started.store(true, Ordering::SeqCst);
            return Wait::Start;
        }
    }

    /// A job the engine stopping ended (at a safe step, or before it started): what it did not do is left marked for
    /// the next start, never half done. A narrow rebuild's note stays on its car until it is done (put before it was
    /// asked for: [`Engine::note_redo`]), so the next start's look at the car does it; a whole rebuild leaves its mark
    /// on each car of it it did not put one on yet (merged with a mark there: the next start clears the whole of both,
    /// the same every time, then works on the logs), and the mark it put stays as it stands; so does one an admin's
    /// plain ask goes on with ([`Engine::goes_on_with`]).
    pub(crate) fn rebuild_left_for_next_start(&self, st: &JobState) -> Result<()> {
        if !lock(&st.what).whole {
            return Ok(());
        }
        let span = st.period();
        let causes = lock(&st.causes).clone();
        // (the job's own writer is held while it runs: one is always held here)
        let Some(held) = self.writer_while_held() else {
            return Err(crate::Error::Other("a rebuild's mark is put only while a writer is held".into()));
        };
        for car in self.rebuild_cars(st.car)? {
            if lock(&st.marked).contains(&car) {
                continue;
            }
            if self.mark_rebuild_left(&held, car, span, &causes)? {
                lock(&st.marked).insert(car);
            }
        }
        Ok(())
    }

    /// Notes a whole rebuild of `span` as asked for on `car` (`None`: on every car). The caller holds [`ASKS`].
    fn note_asked(&self, car: Option<CarId>, span: (u64, u64)) -> Result<()> {
        let db = &self.inner.db;
        for car in self.rebuild_cars(car)? {
            if db.car(car)?.is_none() {
                continue;
            }
            // (a full rebuild's copy made before now may lack what this one is for: its switch leaves the note)
            lock(&self.inner.asked_here).insert(car);
            if !records::asked_copied(db, car)?.is_empty() {
                records::put_asked_copied(db, car, &[])?;
            }
            let mut asked = records::rebuild_asked(db, car)?;
            if asked.iter().any(|&a| holds_all(a, span)) {
                continue;
            }
            asked.retain(|&a| !holds_all(span, a));
            asked.push(span);
            records::put_rebuild_asked(db, car, &asked)?;
        }
        Ok(())
    }

    /// Notes that the whole history of `car` is to be made again, before the change that asks for it is stored: the
    /// caller asks for it right after ([`Engine::rebuild_because`]), and the next start does should the server be
    /// killed in between ([`Engine::ask_again`]). Nothing on an engine not running.
    pub(crate) fn note_whole_asked(&self, car: CarId) -> Result<()> {
        if self.handle().is_err() {
            return Ok(());
        }
        let _asks = lock(&ASKS);
        self.note_asked(Some(car), (0, u64::MAX))
    }

    /// The car's rebuild mark over `span` is put: the whole rebuilds asked for that it covers are its work now.
    fn asked_marked(&self, car: CarId, span: (u64, u64)) -> Result<()> {
        let _asks = lock(&ASKS);
        let mut asked = records::rebuild_asked(&self.inner.db, car)?;
        let before = asked.len();
        asked.retain(|&a| !holds_all(span, a));
        if asked.len() != before {
            records::put_rebuild_asked(&self.inner.db, car, &asked)?;
        }
        Ok(())
    }

    /// The job was cancelled: the notes of what it was asked for go from the cars it did not begin, all but those
    /// another job is there for.
    fn asked_cancelled(&self, st: &JobState) -> Result<()> {
        if !lock(&st.what).whole {
            return Ok(());
        }
        let db = &self.inner.db;
        let span = st.period();
        let _asks = lock(&ASKS);
        for car in self.rebuild_cars(st.car)? {
            if lock(&st.marked).contains(&car) {
                continue;
            }
            let mut asked = records::rebuild_asked(db, car)?;
            let before = asked.len();
            asked.retain(|&a| !holds_all(span, a) || self.job_there_for(car, a, false));
            if asked.len() != before {
                records::put_rebuild_asked(db, car, &asked)?;
            }
        }
        Ok(())
    }

    /// Whether a whole rebuild of `span` of the car is some job's to do still: one waiting, or under way and not at
    /// the car yet. One cancelled that has not ended counts with `ending`: the note is its to take away.
    fn job_there_for(&self, car: CarId, span: (u64, u64), ending: bool) -> bool {
        lock(&self.inner.jobs).values().any(|j| {
            (j.car.is_none() || j.car == Some(car))
                && *lock(&j.status) == JobStatus::Running
                && (ending || !j.cancelled())
                && lock(&j.what).whole
                && holds_all(j.period(), span)
                && !lock(&j.marked).contains(&car)
        })
    }

    /// Asks again for the whole rebuilds of the car that were asked for and that no job is there for: the server was
    /// killed before their job began, or it failed before it did. After a look at the car ([`Engine::reconcile_car`]).
    /// Not while a full rebuild comes first ([`Engine::full_comes_first`]): it decodes every log beside the history in
    /// use, and one in place would empty that for hours to the same end. Its switch takes the notes it settled away
    /// ([`Engine::asked_switched`]) and asks for a look, as its end without a switch does. What waits for such a rebuild
    /// asks too, so it never waits for one nobody does.
    pub fn ask_again(&self, car: CarId) -> Result<()> {
        if self.is_stopping() || self.handle().is_err() || self.full_comes_first(car) {
            return Ok(());
        }
        let left: Vec<(u64, u64)> = {
            let _asks = lock(&ASKS);
            let mut asked = records::rebuild_asked(&self.inner.db, car)?;
            asked.retain(|&a| !self.job_there_for(car, a, true));
            asked
        };
        for (from_ms, to_ms) in left {
            let scope = Scope { car: Some(car), from_ms: Some(from_ms), to_ms: Some(to_ms) };
            let cause = Cause::new("asked_before_stop", "Asked for before the server stopped, and not begun then");
            self.rebuild_because(scope, What::WHOLE, cause, false)?;
        }
        Ok(())
    }

    /// A full rebuild is about to copy the car: the whole rebuilds asked for whose change is in that copy are noted
    /// beside it, for its switch ([`Engine::asked_switched`]). Those of a server before this start alone: what one
    /// asked for since is for may not be stored yet (a note is put before its change).
    pub(crate) fn asked_copied(&self, car: CarId) -> Result<()> {
        let db = &self.inner.db;
        let _asks = lock(&ASKS);
        let here = lock(&self.inner.asked_here).contains(&car);
        let asked = if here { Vec::new() } else { records::rebuild_asked(db, car)? };
        records::put_asked_copied(db, car, &asked)
    }

    /// The car was switched to the history a full rebuild made of its copy: the whole rebuilds asked for before that
    /// copy are done with it, all but those asked for again since ([`Engine::note_asked`]).
    pub(crate) fn asked_switched(&self, car: CarId) -> Result<()> {
        let db = &self.inner.db;
        let _asks = lock(&ASKS);
        let copied = records::asked_copied(db, car)?;
        if copied.is_empty() {
            return Ok(());
        }
        let mut asked = records::rebuild_asked(db, car)?;
        asked.retain(|a| !copied.contains(a));
        records::put_rebuild_asked(db, car, &asked)?;
        records::put_asked_copied(db, car, &[])
    }

    /// Whether the car's drives and charges since `since_ms` are all there as far as rebuilds in place go: none of
    /// that time is under way or about to be, carried on from before a restart too, nor is a repair of the car's drives
    /// table. A rebuild left to a full rebuild is neither: that one is made beside the history in use.
    pub fn history_settled(&self, car: CarId, since_ms: u64) -> Result<bool> {
        let db = &self.inner.db;
        if self.repair_running(car) || self.repair_report(car)?.is_some_and(|r| r.running() || r.cut_off()) {
            return Ok(false);
        }
        // (the notes before the mark: a job puts its mark before it takes its note away)
        let asked = records::rebuild_asked(db, car)?;
        let mut asked = asked.into_iter().filter(|a| a.1 > since_ms);
        if asked.any(|a| self.job_there_for(car, a, true) || !self.full_comes_first(car)) {
            return Ok(false);
        }
        Ok(records::rebuild_mark(db, car)?.is_none_or(|m| m.to_ms <= since_ms))
    }

    /// Whether the car's history is being made again in place, or is about to be: its logged drives and charges may be
    /// away meanwhile. So may those of a drives table repaired and not whole yet. One left to a full rebuild is not
    /// (as in [`Engine::history_settled`]).
    pub(crate) fn remade_in_place(&self, car: CarId) -> Result<bool> {
        let db = &self.inner.db;
        if self.repair_running(car) || self.repair_report(car)?.is_some_and(|r| r.running() || r.cut_off()) {
            return Ok(true);
        }
        // (the notes before the mark: a job puts its mark before it takes its note away)
        let asked = records::rebuild_asked(db, car)?;
        if asked.into_iter().any(|a| self.job_there_for(car, a, true) || !self.full_comes_first(car)) {
            return Ok(true);
        }
        Ok(records::rebuild_mark(db, car)?.is_some())
    }

    /// A server before kept a rebuild asked for in memory alone: killed before it began, a preferred key was stored and
    /// the history never followed it, and nothing tells so. Looked at once for each car with two CAN keys and a
    /// preferred one set by such a server: its history is made again only where its stored seconds show that they come
    /// from another key ([`Engine::follows_another_key`]), never where that can't be told.
    pub(crate) fn preferred_key_followed(&self, car: CarId) -> Result<()> {
        let db = &self.inner.db;
        let Some(c) = db.car(car)? else { return Ok(()) };
        let chosen = c.vehicle_keys.len() > 1 && c.preferred_key.as_ref().is_some_and(|k| c.vehicle_keys.contains(k));
        if !chosen || self.is_stopping() || self.handle().is_err() || records::preferred_asked(db, car)? {
            return Ok(());
        }
        // (made again with the preferred key soon, or made with another decoding, which no log decoded now can be
        // compared with: looked at once it is made)
        if self.full_comes_first(car) || self.version_held(car) {
            return Ok(());
        }
        // (never told by the rebuilds kept: one done for a key chosen before this one says nothing of it)
        match self.follows_another_key(&c) {
            Ok(true) => self.note_whole_asked(car)?,
            Ok(false) => {}
            Err(e) if self.is_stopping() => return Err(e),
            Err(e) => {
                tracing::warn!("car {car}: whether its history follows its preferred CAN key can't be told: {e}");
                return Ok(());
            }
        }
        // (a log that could not be read as the engine is stopping tells nothing: looked at again at the next start)
        self.stop_point()?;
        records::put_preferred_asked(db, car)
    }

    /// Whether the car's stored seconds show that its history was not made with its preferred CAN key: where a log of
    /// that key and one of another shared the time, the preferred key's has it ([`Engine::write_samples`]), so seconds
    /// stored there that are the other log's to the last value, and not the preferred one's, were written before it
    /// was chosen. Looked for in [`FOLLOW_DAYS`] days at most, from the car's oldest to its newest (the logs that came
    /// after the choice follow it, whatever the older ones do).
    fn follows_another_key(&self, c: &model::Car) -> Result<bool> {
        let Some(preferred) = c.preferred_key.as_deref() else { return Ok(false) };
        let db = &self.inner.db;
        // the days two keys shared, each with the preferred key's log that shares the most of one other log's time
        let mut days: Vec<(u32, String, (u64, u64))> = Vec::new();
        for d in records::meta(db, c.id)?.days {
            self.stop_point()?;
            let rec = records::day(db, c.id, d)?;
            let others = sample_spans(&rec, preferred, false);
            if others.is_empty() {
                continue;
            }
            let mine = sample_spans(&rec, preferred, true);
            if let Some((span, name)) = mine.into_iter().max_by_key(|m| shared_ms(m.0, &others))
                && shared_ms(span, &others) > 0
            {
                days.push((d, name.to_string(), span));
            }
        }
        let Some(last) = days.len().checked_sub(1) else { return Ok(false) };
        let picked: BTreeSet<usize> = (0..FOLLOW_DAYS).map(|i| i * last / (FOLLOW_DAYS - 1)).collect();
        for i in picked {
            self.stop_point()?;
            let (d, name, (a, b)) = &days[i];
            let Some(mine) = self.samples_as_stored(c, name) else { continue };
            let mine: BTreeMap<u64, model::Sample> = mine.into_iter().map(|p| (p.t_ms, p)).collect();
            let stored = self.smo_points(c.id, *a, *b)?;
            let rec = records::day(db, c.id, *d)?;
            let others = sample_spans(&rec, preferred, false);
            for (_, other) in others.into_iter().filter(|o| o.0.0 < *b && o.0.1 > *a).take(FOLLOW_LOGS) {
                let Some(theirs) = self.samples_as_stored(c, other) else { continue };
                let theirs: BTreeMap<u64, model::Sample> = theirs.into_iter().map(|p| (p.t_ms, p)).collect();
                let only_theirs = |p: &model::Sample| theirs.get(&p.t_ms) == Some(p) && mine.get(&p.t_ms) != Some(p);
                if stored.iter().filter(|&p| only_theirs(p)).count() >= FOLLOW_SECONDS {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// The cars a rebuild of `car` (`None`: of every car) is of.
    fn rebuild_cars(&self, car: Option<CarId>) -> Result<Vec<CarId>> {
        Ok(match car {
            Some(c) => vec![c],
            None => crate::query::all_cars(self).map_err(|e| crate::Error::Other(e.to_string()))?,
        })
    }

    /// A whole rebuild of `car` over `from_ms..to_ms` left for the next start: its mark put (merged with a mark there:
    /// the next start clears the whole of both, the same every time, then works on the logs), unless `causes` go on with
    /// the mark there ([`Engine::goes_on_with`]), left as it stands then. False: no such car.
    ///
    /// Under the car's clearing gate, then its lock, as a rebuild job puts its mark: a look at the car that clears an
    /// old mark meanwhile never deletes this one. Whoever holds the gate ends at its next step, the engine stopping.
    ///
    /// `_held`: a writer ([`Engine::writer_while_held`]), so a stop waits for the mark ([`Engine::stop_writers`]) and
    /// no caller without one writes it once the stop ended.
    fn mark_rebuild_left(
        &self,
        _held: &crate::Writer,
        car: CarId,
        (from_ms, to_ms): (u64, u64),
        causes: &[Cause],
    ) -> Result<bool> {
        let db = &self.inner.db;
        if db.car(car)?.is_none() {
            return Ok(false);
        }
        let gate = self.clear_gate(car);
        let _clearing = self.hold_clear_gate(car, &gate);
        let l = self.car_lock(car);
        let _held = lock(&l);
        let _by = self.held_by(car, "a rebuild the stop left marking the time the next start makes again");
        if self.goes_on_with(car, (from_ms, to_ms), causes).is_some() {
            return Ok(true);
        }
        let (from_ms, to_ms) = match records::rebuild_mark(db, car)? {
            Some(m) => (m.from_ms.min(from_ms), m.to_ms.max(to_ms)),
            None => (from_ms, to_ms),
        };
        let cut_from_ms = if to_ms == u64::MAX { None } else { self.cut_from(car, to_ms)? };
        let end_clear = to_ms == u64::MAX || cut_from_ms.is_none();
        let started_ms = now_ms();
        let mark = RebuildMark { from_ms, to_ms, started_ms, cleared: false, end_clear, cut_from_ms, cleared_ms: None };
        records::put_rebuild_mark(db, car, Some(&mark))?;
        self.asked_marked(car, (from_ms, to_ms))?;
        Ok(true)
    }

    /// Tests: the generation of the car's positions' rebuild noted (`None`: none).
    #[doc(hidden)]
    pub fn positions_redo_for_tests(&self, car: CarId) -> Option<u64> {
        records::redo(&self.inner.db, car, Redo::Positions).ok().flatten()
    }

    /// Tests: what a positions' job that began with generation `generation` does when it ends.
    #[doc(hidden)]
    pub fn positions_redo_done_for_tests(&self, car: CarId, generation: u64) -> Result<()> {
        self.clear_redo_if(car, Redo::Positions, generation)
    }

    /// Whether a job that redoes the car's positions (a GPS layout's, or the whole history's) is pending or runs.
    pub(crate) fn positions_job_live(&self, car: CarId) -> bool {
        lock(&self.inner.jobs).values().any(|j| {
            let w = *lock(&j.what);
            let (from_ms, to_ms) = j.period();
            // (a whole job redoes the positions only over the full period: a narrow one, or one cancelled, leaves them)
            (j.car.is_none() || j.car == Some(car))
                && *lock(&j.status) == JobStatus::Running
                && !j.cancelled()
                && if w.whole { from_ms == 0 && to_ms == u64::MAX } else { w.positions }
        })
    }

    /// Logs (INFO) each rebuild job running longer than [`crate::LONG_WORK_MS`], every so often while it runs.
    pub(crate) fn log_long_jobs(&self, now: u64) {
        let jobs = lock(&self.inner.jobs);
        for j in jobs.values() {
            let since = j.started_ms.load(Ordering::SeqCst);
            if !j.started.load(Ordering::SeqCst) || *lock(&j.status) != JobStatus::Running || since == 0 {
                continue;
            }
            let ran = now.saturating_sub(since);
            let logged = j.logged_ms.load(Ordering::SeqCst);
            if ran >= crate::LONG_WORK_MS && now.saturating_sub(logged) >= crate::LONG_WORK_MS {
                j.logged_ms.store(now, Ordering::SeqCst);
                let v = j.view();
                let car = v.car.map_or_else(|| "every car".to_string(), |c| format!("car {c}"));
                tracing::info!(
                    "engine: long work still running: rebuild job {} ({}, {car}) running for {}: {} of {} logs",
                    v.id,
                    v.kind,
                    crate::long_for(ran),
                    v.done,
                    v.total
                );
            }
        }
    }

    /// What holds the car's lock while a full rebuild's switch waits for it, in words: a rebuild job of the car (or
    /// of every car) under way, else the car's live work.
    pub(crate) fn car_lock_holder(&self, car: CarId) -> String {
        if let Some((what, at)) = self.car_holder(car) {
            return format!("{what}, holding it for {}", crate::long_for(now_ms().saturating_sub(at)));
        }
        let jobs = lock(&self.inner.jobs);
        let job = jobs.values().find(|j| {
            (j.car.is_none() || j.car == Some(car))
                && j.started.load(Ordering::SeqCst)
                && *lock(&j.status) == JobStatus::Running
        });
        match job {
            Some(j) => {
                let v = j.view();
                format!("rebuild job {} ({}, {} of {} logs)", v.id, v.kind, v.done, v.total)
            }
            // (none said it holds it: the work under way on the car, the likeliest)
            None => match self.work_of(car).first() {
                Some(w) => {
                    format!("probably {}, running for {}", w.what, crate::long_for(now_ms().saturating_sub(w.since_ms)))
                }
                None => "its live work (new logs or an input's data)".into(),
            },
        }
    }

    /// Whether another job of the same car (or of every car) has started and runs.
    fn job_busy(&self, st: &JobState) -> bool {
        lock(&self.inner.jobs).values().any(|j| {
            j.id != st.id
                && j.started.load(Ordering::SeqCst)
                && *lock(&j.status) == JobStatus::Running
                && (j.car.is_none() || st.car.is_none() || j.car == st.car)
        })
    }

    /// Whether any job has started and runs (one waiting to start takes nothing yet): what [`Engine::jobs`] would say
    /// as `status: Running` and `!waiting`, from each job's status alone, without a view made of every job since the
    /// engine started (a GPS layout fit asks it often, [`Engine::rebuild_running`]).
    pub(crate) fn job_running(&self) -> bool {
        lock(&self.inner.jobs)
            .values()
            .any(|j| j.started.load(Ordering::SeqCst) && *lock(&j.status) == JobStatus::Running)
    }

    fn run_rebuild(&self, st: &JobState) -> Result<()> {
        let _running = RunningGuard::new(&self.inner);
        let db = &self.inner.db;
        let cars: Vec<CarId> = match st.car {
            Some(c) => vec![c],
            None => crate::query::all_cars(self).map_err(|e| crate::Error::Other(e.to_string()))?,
        };
        let what = *lock(&st.what);
        let causes = lock(&st.causes).clone();
        let (from_ms, to_ms) = st.period();
        let started_ms = st.started_ms.load(Ordering::SeqCst);
        for car in cars {
            if st.cancelled() {
                break;
            }
            // (the engine stopping ends it before each car, and at the safe steps below: what it did not do is left
            // marked for the next start, [`Engine::rebuild_left_for_next_start`])
            self.stop_point()?;
            // (the live stream gets the car's newest values at most once a second until this car is done)
            let _rebuilding = self.rebuilding(car);
            if !what.whole {
                if what.positions {
                    self.redo_positions(car, Some(st))?;
                }
                if what.inputs && !st.cancelled() {
                    self.redo_inputs(car, Some(st))?;
                }
                continue;
            }
            // (the narrow rebuilds asked for up to now are done by this one; one asked for meanwhile is not)
            let (gen_p, gen_i) = (records::redo(db, car, Redo::Positions)?, records::redo(db, car, Redo::Inputs)?);
            // (the car's clearing is this job's from its mark on until it says cleared: a look at the car that comes
            // meanwhile leaves it to the job, never clears it again over what the job has made again)
            let gate = self.clear_gate(car);
            let clearing = self.hold_clear_gate(car, &gate);
            // (an admin's plain ask of what a look at the car carries on after a restart: it goes on there, the look
            // passing over the logs this job works on and the job those of the look)
            let on = self.goes_on_with(car, (from_ms, to_ms), &causes).filter(|m| m.cleared);
            let (window, cleared_ms) = if let Some(m) = &on {
                lock(&st.marked).insert(car);
                ((m.from_ms, m.to_ms), m.cleared_ms.unwrap_or(m.started_ms))
            } else {
                // (`all`: the time the mark is of; `part`: what is cleared of it; `older`: the mark there before)
                let (all, part, older) = {
                    // (one quick hold: the mark put; the clearing goes a part at a time below)
                    let l = self.car_lock(car);
                    let _held = lock(&l);
                    let _by = self.held_by(car, "a rebuild job marking the time it makes again");
                    // (a rebuild cut off that reaches past this job's period and is not finished yet: the mark is of
                    // both from now on, or nothing would know of the rest of that one any more. Its clearing not
                    // done, all of both is cleared; done, this job's period alone: what was made since stays)
                    let own = (from_ms, to_ms);
                    let (all, part, older) = match records::rebuild_mark(db, car)? {
                        Some(m) if !holds_all(own, (m.from_ms, m.to_ms)) => {
                            let both = (m.from_ms.min(from_ms), m.to_ms.max(to_ms));
                            if m.cleared { (both, own, Some(m)) } else { (both, both, None) }
                        }
                        _ => (own, own, None),
                    };
                    // (before the clearing: it takes the row away that tells; worked out again as the part that ends
                    // at the period's end is cleared, should a log worked on meanwhile have made a drive or charge
                    // across it. Not told where only a part is cleared: a window per log then)
                    let cut_from_ms =
                        if all.1 == u64::MAX || older.is_some() { None } else { self.cut_from(car, all.1)? };
                    let end_clear = older.is_none() && cut_from_ms.is_none();
                    let mark = RebuildMark {
                        from_ms: all.0,
                        to_ms: all.1,
                        started_ms,
                        cleared: false,
                        end_clear,
                        cut_from_ms,
                        cleared_ms: None,
                    };
                    records::put_rebuild_mark(db, car, Some(&mark))?;
                    // (from here on the mark is what a restart carries on from; taken away before the clearing, so a
                    // change asked for from now on keeps a note of its own)
                    self.asked_marked(car, own)?;
                    lock(&st.marked).insert(car);
                    (all, part, older)
                };
                // (a part at a time, the car let go between them: the whole history's clearing held it for long)
                if !self.clear_in_parts(car, part.0, part.1, started_ms)? {
                    // a full rebuild switched the car meanwhile (its mark went with its history): it made all of it
                    // again
                    tracing::info!(
                        "car {car}: switched by its full rebuild while its rebuild cleared it; left to that"
                    );
                    continue;
                }
                {
                    let l = self.car_lock(car);
                    let _held = lock(&l);
                    let _by = self.held_by(car, "a rebuild job taking up its mark again");
                    // (the mark as it is now: gone or another's, a full rebuild switched the car after the last part;
                    // its window grown over a damaged file, or its end's drive worked out again by the clearing)
                    let Some(mut mark) = records::rebuild_mark(db, car)?.filter(|m| m.started_ms == started_ms) else {
                        continue;
                    };
                    // (a window grown over a damaged file: its end is another)
                    if (mark.from_ms, mark.to_ms) != all {
                        mark.end_clear = false;
                        mark.cut_from_ms = None;
                    }
                    let now = now_ms();
                    mark.cleared = true;
                    // (what was cleared is cleared by now: a repair that came before this is covered by it; of the
                    // time of an older mark cleared before, only as of then)
                    mark.cleared_ms = Some(older.as_ref().map_or(now, |m| m.cleared_ms.unwrap_or(m.started_ms)));
                    records::put_rebuild_mark(db, car, Some(&mark))?;
                    (if older.is_some() { part } else { (mark.from_ms, mark.to_ms) }, now)
                }
            };
            // (the job's look at the car below reads it afresh, but is the job's: a look left to the job meanwhile is
            // one of no job, which also does what only such a look does, as the narrow rebuilds noted; asked for
            // again after the job's look, whatever its end)
            // (one gone on with too: it began before this job, so a narrow rebuild noted since is not in what it made)
            let owed = clearing.then_look() || on.is_some();
            let looked = self.reconcile_car(car, Some(st));
            // (cancelled: the car's window is cleared, the logs this job did not reach are worked on now, in the
            // background; only those, what it redid is kept)
            if owed || looked.is_ok() && st.cancelled() {
                self.reconcile(Some(car));
            }
            looked?;
            if st.cancelled() {
                break;
            }
            // (a drives table repaired meanwhile: the owner's purposes go back on the drives made again)
            self.repair_after_rebuild(car, cleared_ms, window.0, window.1)?;
            // (the whole history made again: the narrow rebuilds noted are done with it)
            if on.is_none() && from_ms == 0 && to_ms == u64::MAX {
                self.job_clear_hook();
                for (what, generation) in [(Redo::Positions, gen_p), (Redo::Inputs, gen_i)] {
                    if let Some(generation) = generation {
                        self.clear_redo_if(car, what, generation)?;
                    }
                }
            }
        }
        // logs that could not be worked on: what they held was cleared and is not made again, so the job did not
        // do what it was asked for, and says so
        let failed = st.failed();
        if let Some(first) = failed.first() {
            // (the reason of that very log: never another's)
            let why = lock(&st.log_errors).iter().find(|(n, _)| n == first).map(|(_, w)| w.clone()).unwrap_or_default();
            let total = st.total.load(Ordering::SeqCst);
            let more = match failed.len() - 1 {
                0 => String::new(),
                n => format!(", and {n} more"),
            };
            let so = if what.whole { ", so the history was made again without what they held" } else { "" };
            return Err(crate::Error::Other(format!(
                "{} of {total} stored logs could not be worked on{so}: {first} {why}{more}",
                failed.len()
            )));
        }
        Ok(())
    }

    /// Where the earliest drive or charge worked out from logs that goes on across `t` (begun before it, ended
    /// after it) began; `None` where none does.
    pub(crate) fn cut_from(&self, car: CarId, t: u64) -> Result<Option<u64>> {
        fn cut<T: db::Item>(db: &db::Db, car: CarId, t: u64) -> Result<Option<u64>> {
            let q = db::Query {
                limit: 10,
                source: Some(model::Source::Live),
                ..db::Query::between(t, t.saturating_add(1))
            };
            Ok(db.list::<T>(car, &q)?.items.iter().map(|r| r.start_ms()).filter(|&s| s < t).min())
        }
        let db = &self.inner.db;
        Ok(match (cut::<model::Drive>(db, car, t)?, cut::<model::Charge>(db, car, t)?) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        })
    }

    /// The narrow rebuild of a GPS layout's change, when one is noted on the car: its logs whose positions came from
    /// the Screenmate's own GPS frames decoded again (each rebuilding the window it changes, as a log that arrives
    /// does); the rest read the same whatever the layout and are left. A log decoded before that was noted is read
    /// once (nothing written) to tell.
    pub(crate) fn redo_positions(&self, car: CarId, job: Option<&JobState>) -> Result<()> {
        let db = &self.inner.db;
        let Some(generation) = records::redo(db, car, Redo::Positions)? else { return Ok(()) };
        let Some(c) = db.car(car)? else { return Ok(()) };
        let mut wanted = Vec::new();
        let mut unreadable = Vec::new();
        let mut bytes = 0;
        for d in records::meta(db, car)?.days {
            // (the engine stopping ends it before each day: a day's logs read whole to learn which use the GPS frame
            // took long, and what was learned is stored a day at a time; the change stays noted for the next start)
            self.stop_point()?;
            let rec = records::day(db, car, d)?;
            let mut learned = Vec::new();
            for (name, e) in &rec.logs {
                if !matches!(e.outcome, Outcome::Decoded { .. }) {
                    continue;
                }
                let uses = match e.internal_gps {
                    Some(u) => u,
                    None => match self.log_uses_internal_gps(&c, name)? {
                        LogGps::Uses(u) => {
                            learned.push((name.clone(), u));
                            u
                        }
                        // a log that cannot be read now is not noted as one without the Screenmate's GPS: its
                        // positions stay as they were decoded, and the job says so (the next change looks again,
                        // in case the file was put back)
                        why => {
                            unreadable.push((name.clone(), why));
                            false
                        }
                    },
                };
                if uses {
                    wanted.push((e.key.clone(), name.clone()));
                }
            }
            if !learned.is_empty() {
                let l = self.car_lock(car);
                let _held = lock(&l);
                let _by = self.held_by(car, "the rebuild of its positions (noting which logs use the GPS frame)");
                let mut rec = records::day(db, car, d)?;
                for (name, u) in learned {
                    if let Some(e) = rec.logs.get_mut(&name) {
                        e.internal_gps = Some(u);
                    }
                }
                records::put_day(db, car, d, &rec)?;
            }
        }
        if !unreadable.is_empty() {
            tracing::warn!(
                car,
                logs = unreadable.len(),
                first = %unreadable[0].0,
                "GPS layout change: stored logs that cannot be read keep the positions they were decoded with"
            );
        }
        if let Some(j) = job {
            for (key, name) in &wanted {
                bytes += self.inner.judge.record_here(key, name).and_then(|r| r.length).unwrap_or(0);
            }
            // the logs passed over are counted too, and said: not failures (the change could not touch them)
            j.add_total((wanted.len() + unreadable.len()) as u64, bytes);
            for (name, why) in &unreadable {
                j.log_passed_over(name, why.said());
                j.step(self, Some(car), 0);
            }
        }
        // A day of logs at a time ([`crate::Options::positions_by_day`]): the car's lock held over the day's logs,
        // their records, samples, Now and firmware notes held in memory (the car's only) and written before the lock
        // is let go, as the day's last log would leave them, then the windows the day's logs change rebuilt once.
        // Nothing else writes the car's records without its lock, so nothing is held but the day's logs' own. A
        // kill in the middle of a day leaves the day as it was and the change noted: it is done again from the start.
        let by_day = self.inner.opts.positions_by_day;
        let mut days: Vec<Vec<(String, String)>> = Vec::new();
        let mut last_day = None;
        for (key, name) in wanted {
            let day = records::name_start_ms(&name).map(records::day_of);
            if !by_day || days.is_empty() || last_day != day {
                days.push(Vec::new());
            }
            last_day = day;
            if let Some(d) = days.last_mut() {
                d.push((key, name));
            }
        }
        for logs in days {
            if job.is_some_and(JobState::cancelled) {
                return Ok(());
            }
            // a log or an input's data of the car that came meanwhile goes first: it waits a short hold at most
            // ([`crate::LOCK_BUDGET`]), what is held of the day so far written before the car is let go (the day's
            // windows are rebuilt once after its last log, as before)
            // (the engine stopping ends it after the log under way, as a yield does, the change still noted: the next
            // start's look at the car does it again from the start, the windows of the logs done kept noted)
            let mut i = 0;
            while i < logs.len() {
                self.stop_point()?;
                self.let_live_in(car);
                let l = self.car_lock(car);
                let hold = self.car_hold(car, &l, "the rebuild of its positions (a GPS layout change)");
                let holds = if by_day { DayHolds::new(self, car) } else { None };
                while let Some((key, name)) = logs.get(i) {
                    i += 1;
                    let r = self.log_locked(car, key, name, true, !by_day);
                    if let Err(e) = r {
                        if let Some(j) = job {
                            j.log_failed(name, &e);
                        }
                        self.failed(&e);
                    }
                    if let Some(j) = job {
                        j.step(self, Some(car), 0);
                    }
                    if hold.should_yield() || self.is_stopping() {
                        break;
                    }
                }
                if let Some(h) = &holds {
                    h.write()?;
                }
                drop(holds);
                drop(hold);
            }
            self.stop_point()?;
            if by_day {
                self.let_live_in(car);
                self.rebuild_dirty(car)?;
            }
        }
        self.job_clear_hook();
        self.clear_redo_if(car, Redo::Positions, generation)
    }

    /// Whether a stored log's positions come from the Screenmate's own GPS frames (read, nothing written), or why it
    /// cannot be told (the log is not stored, or does not read): never noted as `false`, which would leave its
    /// positions as they were decoded through every later layout change.
    fn log_uses_internal_gps(&self, c: &model::Car, name: &str) -> Result<LogGps> {
        let read = |n: &str| self.inner.store.read_here(n);
        let Ok(Some(bytes)) = read(name) else {
            return Ok(match read(name) {
                Ok(None) => LogGps::NotStored,
                _ => LogGps::Unreadable,
            });
        };
        let side: serde_json::Value = read(&format!("{name}.json"))
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let profile = dbc::Profile::from_name(c.profile().dbc_name());
        Ok(match timeline::read_log(&bytes, &side, profile, self.inner.opts.sample) {
            Ok(r) => LogGps::Uses(r.internal_gps),
            Err(_) => LogGps::Unreadable,
        })
    }

    /// The narrow rebuild of a source order's change, when one is noted on the car: every window of its history
    /// built again from what is stored, in time order (the order says which input wins where they are joined; the
    /// samples each input stored stay as they are), nothing decoded again.
    pub(crate) fn redo_inputs(&self, car: CarId, job: Option<&JobState>) -> Result<()> {
        let db = &self.inner.db;
        let Some(generation) = records::redo(db, car, Redo::Inputs)? else { return Ok(()) };
        let meta = records::meta(db, car)?;
        let api = self.api_span(car)?;
        let first = [meta.first_ms, api.map(|a| a.0)].into_iter().flatten().min();
        // the newest data of any input (an API's days reach to their end: its newest reading)
        let newest = model::Input::apis().map(|i| meta.api_times(i).0).fold(meta.newest_ms, Option::max);
        if let (Some(a), Some(b)) = (first, newest) {
            let mut at = a;
            // (windows longer than a slice noted for the car's lane)
            let mut long = false;
            while at <= b {
                if job.is_some_and(JobState::cancelled) {
                    break;
                }
                // (the engine stopping ends it between two windows, the change still noted: the next start's look at
                // the car builds every window again, the same from what is stored however often it is done; and the
                // windows noted, as every start builds those)
                self.stop_point()?;
                // (the car's lock per window: logs that arrive meanwhile wait one window at most)
                self.let_live_in(car);
                let l = self.car_lock(car);
                let _held = lock(&l);
                let _by = self.held_by(car, "the rebuild of its windows in a new order of its inputs");
                let mut meta = records::meta(db, car)?;
                // a UTC day at a time (its window reaches on to the settled points around it, as a log's does)
                let end = (at / records::DAY_MS + 1) * records::DAY_MS;
                let span = (at, end.min(b.saturating_add(1)));
                // A window longer than a slice (no settled point or cut point near it: a car's whole history, as one
                // with no cut points has) is never built whole under this hold, as the lane's are not: each day's
                // window would reach back over all of it again. Noted, the car's lane builds it in slices, its new logs
                // and live work let in between them; the days it reaches over are skipped here.
                let ((_, to), built) = self.rebuild_span_if_short(car, &mut meta, span.0, span.1)?;
                if !built {
                    let mut dirty = records::dirty(db, car)?;
                    dirty.push(span);
                    records::put_dirty(db, car, &dirty)?;
                    long = true;
                }
                at = to.max(end);
            }
            if long {
                tracing::info!("car {car}: the long windows of its new order of inputs left to its lane's slices");
                self.lane_dirty_soon(car);
            }
            if job.is_some_and(JobState::cancelled) {
                return Ok(());
            }
        }
        self.job_clear_hook();
        self.clear_redo_if(car, Redo::Inputs, generation)
    }

    /// Notes a narrow rebuild asked for (a later generation of its note), under the car's lock.
    pub(crate) fn note_redo(&self, car: CarId, what: Redo) -> Result<()> {
        let l = self.car_lock(car);
        let _held = lock(&l);
        let _by = self.held_by(car, "a narrow rebuild noted");
        records::bump_redo(&self.inner.db, car, what).map(|_| ())
    }

    /// Takes a narrow rebuild's note away once done, unless it was asked for again since the generation `generation` the
    /// job began with: that ask has its own job, which finds the note.
    pub(crate) fn clear_redo_if(&self, car: CarId, what: Redo, generation: u64) -> Result<()> {
        let l = self.car_lock(car);
        let _held = lock(&l);
        let _by = self.held_by(car, "a narrow rebuild's note taken away");
        records::clear_redo_if(&self.inner.db, car, what, generation)
    }

    /// Tests: called by a job just before it takes its narrow rebuilds' notes away.
    fn job_clear_hook(&self) {
        let hook = lock(&self.inner.job_clear_hook).clone();
        if let Some(h) = hook {
            h();
        }
    }

    /// Tests: calls `hook` in a job just before it clears the notes of the narrow rebuilds it did.
    #[doc(hidden)]
    pub fn job_clear_hook_set(&self, hook: Option<crate::full::ExitHook>) {
        *lock(&self.inner.job_clear_hook) = hook;
    }

    /// A job as it is now (kept until the engine stops).
    pub fn job(&self, id: u64) -> Option<Job> {
        lock(&self.inner.jobs).get(&id).map(|s| s.view())
    }

    /// Every job since the engine started, newest first.
    pub fn jobs(&self) -> Vec<Job> {
        let mut v: Vec<Job> = lock(&self.inner.jobs).values().map(|s| s.view()).collect();
        v.sort_by_key(|j| std::cmp::Reverse(j.id));
        v
    }

    /// Asks a running job to stop after the log it is on. The car it was on gets the logs it did not reach worked on
    /// at once, as a comparison does (never cleared again); cars it did not start on are left as they were. Whether there was such a job running.
    pub fn cancel(&self, id: u64) -> bool {
        match lock(&self.inner.jobs).get(&id) {
            Some(s) if *lock(&s.status) == JobStatus::Running => {
                s.cancel.store(true, Ordering::SeqCst);
                true
            }
            _ => false,
        }
    }

    /// Rebuilds a car's history after a change to the order its live inputs win in (its `source_order`): noted
    /// on the car at once (a restart before the job carries it out does it then), then its windows built again in
    /// the background ([`Engine::redo_inputs`]); saves in a row are one rebuild.
    pub(crate) fn rebuild_for_order(&self, car: CarId) -> Result<()> {
        self.note_redo(car, Redo::Inputs)?;
        if self.handle().is_ok() {
            self.rebuild_because(Scope::car(car), What::INPUTS, Cause::source_order(), true)?;
        }
        Ok(())
    }

    /// Whether a car has a rebuild under way (or one asked for, or one a restart cut off).
    pub fn rebuild_pending(&self, car: CarId) -> bool {
        self.rebuild_owed(car)
            || !records::dirty(&self.inner.db, car).unwrap_or_default().is_empty()
            || lock(&self.inner.pending_jobs).keys().any(|k| k.is_none() || *k == Some(car))
    }
}

/// The holds of a GPS layout change's day of logs in place ([`Engine::redo_positions`]): one car's records
/// ([`records::Hold::of`]), samples, Now and firmware notes held while its lock is held; turned off when dropped,
/// what was not written dropped with them (as a kill would). One car at a time: `None` when another holds.
pub(crate) struct DayHolds<'e> {
    e: &'e Engine,
    car: CarId,
    /// (`None` once let go: as these drop)
    records: Option<records::Hold>,
    _one: std::sync::MutexGuard<'e, ()>,
}

impl<'e> DayHolds<'e> {
    pub(crate) fn new(e: &'e Engine, car: CarId) -> Option<DayHolds<'e>> {
        let one = e.inner.day_holding.try_lock().ok()?;
        // (a full rebuild's shadow holds on its own engine; this engine holds nothing else meanwhile)
        e.hold_car(Some(car));
        let records = records::Hold::of(&e.inner.db, Some(car));
        e.smo_hold(true);
        e.now_hold(true);
        e.fw_hold(true);
        Some(DayHolds { e, car, records: Some(records), _one: one })
    }

    /// Writes what is held, in the order a log writes it (its samples, its Now, its firmware notes, its records).
    pub(crate) fn write(&self) -> Result<()> {
        self.e.smo_write_held()?;
        self.e.now_write_held()?;
        self.e.fw_write_held()?;
        self.records.as_ref().map_or(Ok(()), records::Hold::write)
    }
}

impl Drop for DayHolds<'_> {
    fn drop(&mut self) {
        self.e.smo_hold(false);
        {
            // the Now and its values' times let go as one: a day left unwritten (the engine stopping) goes back to the
            // stored Now with the stored times, and no read or live merge pairs one's values with the other's times
            let l = self.e.now_lock(self.car);
            let _now = lock(&l);
            let _writing = self.e.now_writing(self.car).ok();
            self.e.now_hold(false);
            self.records = None;
        }
        self.e.fw_hold(false);
        self.e.hold_car(None);
    }
}

/// What a GPS layout change learns of a stored log decoded before it noted whether its positions came from the
/// Screenmate's own GPS frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogGps {
    Uses(bool),
    /// The store has no such file (it was never kept, or was removed).
    NotStored,
    /// The file is there but does not read or decode.
    Unreadable,
}

impl LogGps {
    /// What the job's status says of a log passed over.
    fn said(self) -> &'static str {
        match self {
            LogGps::NotStored => {
                "passed over: the log is not stored, so its positions stay as they were decoded (the GPS layout \
                 change cannot read it again)"
            }
            _ => {
                "passed over: the stored log does not read, so its positions stay as they were decoded (put the \
                 file back from a backup and change the layout again)"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_a_gps_layout_change_passes_over_is_counted_and_said_not_failed() {
        let j = JobState::new(1, Some(1), 0, u64::MAX);
        j.add_total(2, 0);
        j.log_passed_over("a.log", LogGps::NotStored.said());
        j.log_passed_over("b.log", LogGps::Unreadable.said());
        assert!(j.failed().is_empty(), "passed over, not failed");
        let said = lock(&j.passed_over).clone();
        assert!(said[0].1.contains("not stored") && said[1].1.contains("does not read"), "{said:?}");
        assert!(said.iter().all(|(_, s)| !s.contains("damaged or cut short")), "{said:?}");
        assert_eq!(j.counts().1, 2, "counted in the total");
        // kept apart from the failures: a failed log after them is named with its own reason
        j.log_failed("c.log", &crate::Error::Store("gone".into()));
        assert_eq!(lock(&j.log_errors).len(), 1);
        assert!(lock(&j.log_errors)[0].0 == "c.log" && lock(&j.log_errors)[0].1.contains("damaged or cut short"));
        let v = j.view();
        assert_eq!((v.failed, v.passed_over.len()), (1, 2), "{v:?}");
        assert!(v.passed_over[0].starts_with("The log a.log was passed over: the log is not stored"), "{v:?}");
    }
}
