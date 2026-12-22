//! Compaction: packing what is no longer written as small as it goes, without changing a value (docs/plans/storage.md).
//! A pass has three steps of its own, then those other parts of the server registered:
//!
//! - **logs**: the uploaded logs and sidecars of finished days go into one sealed pack per car and day, byte for byte
//!   ([`ingest::Store::pack_finished`]), one trimmed before as it is then ([`crate::trim`]);
//! - **series**: journals of finished days are folded into their snapshots at the cold level, the finished months'
//!   days packed into one file a month, the tables' journals folded ([`db::Db::compact_series`]);
//! - **records**: the key/value store's small records go into bundles ([`db::Kv::compact`]);
//! - **steps of other parts of the server** ([`Step`], [`Engine::compact_step`]): what the engine doesn't own but
//!   wants packed in the same pass, under the same rules. The web side's is `imports`: the uploaded backups of
//!   finished imports, packed by the `kept` crate.
//!
//! Each step writes the new file, reads it back and compares it with what it took in before anything is removed, so
//! a pass stopped anywhere (a crash, a restart) leaves every value readable, and the next pass carries on.
//!
//! It runs by itself when the server is idle ([`Engine::compact_automatically`]): on a thread of its own at the
//! lowest priority, one small unit at a time with a pause after each, giving way as soon as logs wait to be decoded.
//! "Compact now" ([`Engine::compact_start`]) runs the same pass without the pauses. Every unit holds a pass of the
//! data folder's write gate, so an export's snapshot or a move sees one moment. Either way a hold of a car's store
//! lasts about [`TURN_TIME`] (and one day's work) at most, a month's days packed together being compressed with the
//! store let go, and the car's other uses that waited for it go first after each.

use crate::{Engine, Result, lock, now_ms, records};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Days that ended this long ago are packed (a day still receiving uploads keeps its journal).
pub const FINISHED_AFTER_MS: u64 = 36 * 3_600_000;
/// The first automatic pass comes this long after the start, the next ones this long after the last.
pub const AUTO_FIRST: Duration = Duration::from_secs(10 * 60);
pub const AUTO_EVERY: Duration = Duration::from_secs(6 * 3600);
/// A pass that gave way to other work is tried again after this long.
pub const AUTO_RETRY: Duration = Duration::from_secs(10 * 60);
/// Days of a car's series worked on per hold of its lock.
const DAYS_A_TURN: usize = 16;
/// A hold of a car's store by the series step ends after the day it is on once it has lasted this long (a month
/// packed whole is one piece and may go past it): the car's other uses, its new data stored among them, wait for
/// one hold at most.
const TURN_TIME: Duration = Duration::from_millis(200);
#[cfg(test)]
thread_local! {
    /// Tests: how long a hold of a car's tables settled lasts on this thread (none: [`TURN_TIME`]; zero: a table
    /// a turn).
    static SETTLE_TURN: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    /// Tests: how long a hold of a car's series lasts on this thread (none: [`TURN_TIME`]; zero: a piece of work a
    /// turn, a day folded, a month packed or its days written again).
    static SERIES_TURN: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// How long a hold of a car's store settling its tables lasts ([`TURN_TIME`]).
fn settle_turn() -> Duration {
    #[cfg(test)]
    if let Some(t) = SETTLE_TURN.with(std::cell::Cell::get) {
        return t;
    }
    TURN_TIME
}

/// How long a hold of a car's store compacting its series lasts ([`TURN_TIME`]).
fn series_turn() -> Duration {
    #[cfg(test)]
    if let Some(t) = SERIES_TURN.with(std::cell::Cell::get) {
        return t;
    }
    TURN_TIME
}
/// After each hold, uses of the car that waited for it have it first, for this long at most: the store's lock is
/// not fair, so the pass taking it again at once could keep them waiting turn after turn.
const GIVE_WAY: Duration = Duration::from_millis(250);
/// ... until the store has been neither waited for nor held this long: a sample stored makes a few uses one after
/// the other, and each would wait a whole hold again were the pass to take the store back between two of them.
const GIVE_WAY_QUIET: Duration = Duration::from_millis(5);
/// How long a unit waits for the write gate (an export's snapshot holds it for a moment).
const GATE_WAIT: Duration = Duration::from_secs(30);
/// The wait for the write gate goes in steps this long, a stop looked at after each: a stop that paused the gate
/// itself (the server's, a restart's) ends the pass at once rather than after [`GATE_WAIT`].
const GATE_STEP: Duration = Duration::from_millis(100);
/// A pass that finished no unit for this long says it is stalled (a unit is seconds; the gate waits 30 s at most).
pub const STALL_AFTER: Duration = Duration::from_secs(120);
/// The steps of a pass, in order.
pub const STEPS: [&str; 3] = ["logs", "series", "records"];
const KEY: &str = "compaction";

/// What a pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Compacted {
    /// Files of uploaded logs and sidecars taken into packs.
    pub log_files: u64,
    /// Days of time series folded or packed.
    pub days: u64,
    /// Kept records and answers taken into bundles.
    pub records: u64,
    /// What the steps of other parts of the server packed (uploaded backups of finished imports).
    pub others: u64,
    /// What a step found wrong and left as it was, each with the file's name.
    pub problems: Vec<String>,
    /// Bytes on disk before and after, of what the pass looked at.
    pub before_bytes: u64,
    pub after_bytes: u64,
    /// Stopped early (asked to, or the server got busy): the next pass carries on.
    pub stopped: bool,
}

impl Compacted {
    pub fn saved_bytes(&self) -> u64 {
        self.before_bytes.saturating_sub(self.after_bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Idle,
    Running,
    Failed,
}

/// A step of the pass that another part of the server owns: it knows what of its files is no longer written, the
/// engine gives it the pass's turns. It works under the pass's rules: the new file written, read back and compared
/// before anything is removed, so it can be stopped after any unit and carried on by the next pass.
pub trait Step: Send + Sync {
    /// The word the Storage panel shows while it runs (`imports`).
    fn name(&self) -> &'static str;
    /// The folder it works in, for the bytes on disk before and after.
    fn dir(&self) -> std::path::PathBuf;
    /// How many units wait (files to pack).
    fn pending(&self) -> u64;
    /// Does the work. `next` is called between two units (a unit: seconds of work at most): it lets go of the write
    /// gate, pauses and takes the gate again, and says whether to stop. `done` is told each unit finished.
    fn run(&self, next: &dyn Fn() -> bool, done: &dyn Fn()) -> StepDone;
}

/// What a [`Step`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepDone {
    pub units: u64,
    pub stopped: bool,
    /// What it found wrong and left as it was, each with the file's name.
    pub problems: Vec<String>,
}

/// Compaction as it is now, for the Storage panel.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Compaction {
    pub status: Status,
    /// It runs by itself when the server is idle.
    pub automatic: bool,
    /// The pass under way, else the last one.
    pub started_ms: Option<u64>,
    pub finished_ms: Option<u64>,
    /// While running: `logs`, `series`, `records` or a registered step (`imports`), and how far it is.
    pub step: Option<&'static str>,
    pub done: u64,
    pub total: u64,
    /// While running: `counting` (what the step has to do; `total` is 0 until it knows) or `packing`.
    pub phase: Option<&'static str>,
    /// While running: the step's place, 1 to the number of steps, and how many steps a pass has ([`STEPS`], then
    /// the steps other parts of the server registered).
    pub step_number: Option<u8>,
    pub steps: u8,
    /// While running: what `done` and `total` count, `days` (logs and series), `records`, or `files` (a registered
    /// step's).
    pub unit: Option<&'static str>,
    /// While running: what the pass freed on disk so far.
    pub pass_saved_bytes: Option<u64>,
    /// While running: units a second in this step (null before its first unit), and the time it still needs.
    pub rate_per_s: Option<f64>,
    pub eta_ms: Option<u64>,
    /// While running: when the last unit finished, or the step began.
    pub progress_ms: Option<u64>,
    /// Running, and no unit finished for [`STALL_AFTER`].
    pub stalled: bool,
    /// Units of this pass (the last one's, when none runs) that could not be packed and were left exactly as they
    /// were, and why the last of them could not.
    pub unit_errors: u64,
    pub last_unit_error: Option<String>,
    /// What the last finished pass freed, and all passes together.
    pub last_saved_bytes: Option<u64>,
    pub saved_bytes: u64,
    pub error: Option<String>,
}

/// What is kept of the passes so far (`engine compaction` in the key/value store).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    started_ms: Option<u64>,
    finished_ms: Option<u64>,
    last_saved_bytes: Option<u64>,
    saved_bytes: u64,
    error: Option<String>,
    #[serde(default)]
    unit_errors: u64,
    #[serde(default)]
    last_unit_error: Option<String>,
}

/// The pass under way, in memory.
#[derive(Default)]
pub(crate) struct Running {
    running: bool,
    automatic: bool,
    started_ms: u64,
    step: Option<&'static str>,
    done: u64,
    total: u64,
    counting: bool,
    /// When the step began, and when its last unit finished (or it began).
    step_began: Option<Instant>,
    progressed: Option<Instant>,
    progressed_ms: u64,
    /// Freed on disk so far by the steps finished, plus the step under way.
    saved_before_step: u64,
    saved_in_step: u64,
    unit_errors: u64,
    last_unit_error: Option<String>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// When the last pass of this run ended, and whether it gave way before its end (or failed).
    finished: Option<Instant>,
    gave_way: bool,
    /// How the last pass went while that is not written down ([`Engine::keep_compaction`]).
    unwritten: Option<Kept>,
}

/// Bytes on disk of everything under `dir`.
fn tree_disk(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for f in rd.flatten() {
        let Ok(t) = f.file_type() else { continue };
        if t.is_dir() {
            n += tree_disk(&f.path());
        } else if t.is_file() {
            n += f.metadata().map_or(0, |m| db::allocated(&m));
        }
    }
    n
}

/// Units a second and the time left, from `done` of `total` in `elapsed` (none before the first unit).
fn rate_and_eta(done: u64, total: u64, elapsed: Option<Duration>) -> (Option<f64>, Option<u64>) {
    let Some(elapsed) = elapsed else { return (None, None) };
    let secs = elapsed.as_secs_f64();
    if done == 0 || secs <= 0.0 {
        return (None, None);
    }
    let rate = done as f64 / secs;
    let left = total.saturating_sub(done) as f64 / rate;
    (Some((rate * 1000.0).round() / 1000.0), Some((left * 1000.0).round() as u64))
}

/// Between two units of a pass: lets go of the write gate, pauses (an automatic pass), and takes the gate again.
struct Turns<'a> {
    e: &'a Engine,
    gate: Option<gate::Gate>,
    pass: RefCell<Option<gate::Pass>>,
    worked_since: RefCell<Instant>,
    /// An automatic pass: pauses, and gives way to logs waiting.
    polite: bool,
    stop: &'a dyn Fn() -> bool,
    /// The burst of the fast path's last waited out before a unit, and how long ([`crate::live::Burst::wait_out`]).
    burst_held: RefCell<(u64, Duration)>,
}

impl Turns<'_> {
    /// Whether a stop was asked for (the caller's, [`Engine::compact_stop`], or the engine stopping).
    fn stop_asked(&self) -> bool {
        (self.stop)() || self.e.inner.compact_stop.load(Ordering::SeqCst) || self.e.is_stopping()
    }

    /// Whether to stop. Otherwise the gate is held again when this returns.
    fn next(&self) -> bool {
        *self.pass.borrow_mut() = None;
        if self.stop_asked() {
            return true;
        }
        // (the fast path in a burst: no unit started until it ends, [`crate::live::BURST_COMPACT_MAX`] at most, the
        // gate not held meanwhile; a stop asked for ends the wait)
        let waited =
            self.e
                .inner
                .live
                .burst
                .wait_out(&mut self.burst_held.borrow_mut(), crate::live::BURST_COMPACT_MAX, || self.stop_asked());
        if waited && self.stop_asked() {
            return true;
        }
        if self.polite {
            if self.e.queued() > 0 {
                return true;
            }
            // twice the time worked, so a pass takes a third of a core and of the disk at most
            let worked = self.worked_since.borrow().elapsed();
            std::thread::sleep((worked * 2).min(Duration::from_secs(2)));
        }
        *self.worked_since.borrow_mut() = Instant::now();
        let Some(g) = &self.gate else { return false };
        // in short steps, a stop looked at after each: the server's stop pauses the gate before it stops the pass
        let until = Instant::now() + GATE_WAIT;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match g.enter(left.min(GATE_STEP)) {
                Ok(p) => {
                    *self.pass.borrow_mut() = Some(p);
                    return false;
                }
                // a pause still on: looked at again, until it lasted the whole wait
                Err(gate::Refused::Busy) if !left.is_zero() && !self.stop_asked() => {}
                // a pause that lasts, a stop, or the folder is closed to writes: another time
                Err(gate::Refused::Busy | gate::Refused::Closed(_) | gate::Refused::Io(_)) => return true,
            }
        }
    }
}

impl Engine {
    fn kept_compaction(&self) -> Kept {
        let stored: Option<Kept> = records::kept(self.db(), records::NS, KEY).ok().flatten();
        stored.or_else(|| lock(&self.inner.compaction).unwritten.clone()).unwrap_or_default()
    }

    /// Keeps how a pass went (`packed`: it packed something): written down once the server has a car, had something
    /// to pack or wrote one down before, else in memory only. A server nobody set up writes nothing of its own: a
    /// record here would make it one with data, and an import or a move into it would be refused.
    fn keep_compaction(&self, kept: Kept, packed: bool) {
        let write = packed
            || self.db().car_ids().is_ok_and(|c| !c.is_empty())
            || matches!(self.db().kv().get(records::NS, KEY), Ok(Some(_)));
        if !write {
            lock(&self.inner.compaction).unwritten = Some(kept);
            return;
        }
        match records::put(self.db(), records::NS, KEY, &kept) {
            Ok(()) => lock(&self.inner.compaction).unwritten = None,
            Err(e) => tracing::warn!("compaction: its result was not written down: {e}"),
        }
    }

    /// Compaction as it is now.
    pub fn compaction(&self) -> Compaction {
        let kept = self.kept_compaction();
        // the engine's own steps, then those other parts of the server registered
        let names: Vec<&'static str> =
            STEPS.iter().copied().chain(lock(&self.inner.compact_steps).iter().map(|s| s.name())).collect();
        let r = lock(&self.inner.compaction);
        let live = r.running && r.step.is_some();
        let (rate_per_s, eta_ms) = if live && !r.counting {
            rate_and_eta(r.done, r.total, r.step_began.map(|t| t.elapsed()))
        } else {
            (None, None)
        };
        Compaction {
            status: match (r.running, &kept.error) {
                (true, _) => Status::Running,
                (false, Some(_)) => Status::Failed,
                (false, None) => Status::Idle,
            },
            automatic: self.inner.compact_auto.load(Ordering::SeqCst),
            started_ms: if r.running { Some(r.started_ms) } else { kept.started_ms },
            finished_ms: if r.running { None } else { kept.finished_ms },
            step: r.step.filter(|_| r.running),
            done: if r.running { r.done } else { 0 },
            total: if r.running { r.total } else { 0 },
            phase: live.then_some(if r.counting { "counting" } else { "packing" }),
            step_number: r.step.filter(|_| live).and_then(|s| names.iter().position(|x| *x == s)).map(|i| i as u8 + 1),
            steps: names.len() as u8,
            unit: r.step.filter(|_| live).map(|s| match s {
                "records" => "records",
                "logs" | "series" => "days",
                _ => "files",
            }),
            pass_saved_bytes: r.running.then_some(r.saved_before_step + r.saved_in_step),
            rate_per_s,
            eta_ms,
            progress_ms: live.then_some(r.progressed_ms),
            stalled: live && r.progressed.is_some_and(|t| t.elapsed() >= STALL_AFTER),
            unit_errors: if r.running { r.unit_errors } else { kept.unit_errors },
            last_unit_error: if r.running { r.last_unit_error.clone() } else { kept.last_unit_error },
            last_saved_bytes: kept.last_saved_bytes,
            saved_bytes: kept.saved_bytes,
            error: if r.running { None } else { kept.error },
        }
    }

    /// Whether a pass runs now.
    pub(crate) fn compact_running(&self) -> bool {
        lock(&self.inner.compaction).running
    }

    /// A step begins: counting what it has to do.
    fn step_counting(&self, step: &'static str) {
        let mut r = lock(&self.inner.compaction);
        r.saved_before_step += std::mem::take(&mut r.saved_in_step);
        (r.step, r.done, r.total, r.counting) = (Some(step), 0, 0, true);
        let now = Instant::now();
        (r.step_began, r.progressed, r.progressed_ms) = (Some(now), Some(now), now_ms());
    }

    /// How far the step is: `done` of `total` units, and what it freed on disk so far. The rate is measured from
    /// the moment it knew its total.
    fn progress(&self, step: &'static str, done: u64, total: u64, saved_in_step: u64) {
        let mut r = lock(&self.inner.compaction);
        if r.step != Some(step) {
            r.saved_before_step += std::mem::take(&mut r.saved_in_step);
            r.step_began = Some(Instant::now());
        }
        if r.counting || r.step != Some(step) {
            r.step_began = Some(Instant::now());
        }
        let moved = r.step != Some(step) || r.counting || done != r.done;
        r.step = Some(step);
        r.counting = false;
        r.done = done;
        r.total = total.max(done);
        r.saved_in_step = saved_in_step;
        if moved {
            r.progressed = Some(Instant::now());
            r.progressed_ms = now_ms();
        }
    }

    /// A unit that could not be packed (left exactly as it was).
    fn unit_failed(&self, failed: u64, why: Option<String>) {
        let mut r = lock(&self.inner.compaction);
        r.unit_errors = failed;
        if why.is_some() {
            r.last_unit_error = why;
        }
    }

    /// One pass, here and now (the caller's thread). `stop` is asked between units; `polite` pauses after each and
    /// gives way to logs waiting to be decoded.
    pub fn compact(&self, stop: &dyn Fn() -> bool, polite: bool) -> Result<Compacted> {
        let data = self.store().dir().parent().map(Path::to_path_buf);
        let gate = match &data {
            Some(d) => Some(gate::Gate::open(d).map_err(|e| crate::Error::Store(format!("the write gate: {e}")))?),
            None => None,
        };
        let turns = Turns {
            e: self,
            gate,
            pass: RefCell::new(None),
            worked_since: RefCell::new(Instant::now()),
            polite,
            stop,
            burst_held: RefCell::new((0, Duration::ZERO)),
        };
        let mut out = Compacted::default();
        let before_ms = now_ms().saturating_sub(FINISHED_AFTER_MS);
        if turns.next() {
            out.stopped = true;
            return Ok(out);
        }
        // the uploaded logs and sidecars of finished days
        self.step_counting("logs");
        let can = self.store().dir().to_path_buf();
        out.before_bytes += tree_disk(&can);
        let packed = self.store().pack_finished_with_progress(before_ms, &|| turns.next(), &|p| {
            self.progress("logs", p.days_done as u64, p.days_total as u64, p.saved_bytes);
            if p.failed > 0 {
                self.unit_failed(p.failed as u64, p.last_error.clone());
            }
        });
        out.after_bytes += tree_disk(&can);
        // what the step freed as it lies on disk (whole blocks), now that it is over
        {
            let mut r = lock(&self.inner.compaction);
            r.saved_in_step = out.before_bytes.saturating_sub(out.after_bytes);
        }
        if packed.failed > 0 {
            tracing::warn!(
                "compaction: {} day(s) of logs could not be packed and were left exactly as they were",
                packed.failed
            );
        }
        out.log_files = packed.files as u64;
        out.stopped = packed.stopped;
        // a damaged file is left as it is and counted, with its name, and the pass goes on past it: it would end every
        // pass at the same place otherwise, and nothing after it would ever be packed
        let failed = std::cell::Cell::new(packed.failed as u64);
        let left = |why: String| {
            tracing::warn!("compaction: {why} (left as it was)");
            failed.set(failed.get() + 1);
            self.unit_failed(failed.get(), Some(why));
        };
        // the time series and tables, car by car
        let cars = crate::query::all_cars(self).map_err(|e| crate::Error::Store(e.to_string()))?;
        let cars_dir = data.as_deref().map(|d| d.join("db").join("cars"));
        if !out.stopped {
            self.step_counting("series");
            let mut total = 0;
            for &car in &cars {
                total += match self.db().series_pending(car, before_ms) {
                    // (what damage keeps from being counted is said when the pass gets to the car)
                    Err(e) if e.is_damage() => 0,
                    n => n? as u64,
                };
            }
            self.progress("series", 0, total, 0);
            let mut saved = 0u64;
            'cars: for &car in &cars {
                let dir = cars_dir.as_ref().map(|d| d.join(car.to_string()));
                let car_before = dir.as_deref().map_or(0, tree_disk);
                out.before_bytes += car_before;
                // the damaged files met in this car's folder: each left as it is, the rest of the car packed
                let mut skipped = db::Skipped::default();
                let mut told = 0usize;
                let mut tell = |skipped: &db::Skipped| {
                    for e in &skipped.errors()[told..] {
                        left(e.to_string());
                    }
                    told = skipped.errors().len();
                };
                loop {
                    let turn = Some(series_turn());
                    let done = self.db().compact_series_past(car, before_ms, DAYS_A_TURN, turn, &mut skipped);
                    self.give_way(car);
                    tell(&skipped);
                    let done = match done {
                        Ok(d) => d,
                        // a car removed meanwhile
                        Err(db::Error::NoSuchCar(_)) => break,
                        // what the whole car needs is damaged (its meta): the next car
                        Err(e) if e.is_damage() => {
                            left(e.to_string());
                            break;
                        }
                        Err(e) => return Err(e.into()),
                    };
                    out.days += (done.days_folded + done.days_packed + done.days_recoded) as u64;
                    self.progress("series", out.days, total, saved);
                    if turns.next() {
                        out.stopped = true;
                        out.after_bytes += dir.as_deref().map_or(0, tree_disk);
                        break 'cars;
                    }
                    if !done.more {
                        // its days are done: the tables' journals folded into their snapshots (and days written
                        // meanwhile, an import into old days: a turn at a time, as the days above)
                        loop {
                            let settled = self.db().settle_past(car, before_ms, Some(settle_turn()), &mut skipped);
                            self.give_way(car);
                            tell(&skipped);
                            match settled {
                                Ok(s) if s.more => {}
                                Ok(_) | Err(db::Error::NoSuchCar(_)) => break,
                                Err(e) if e.is_damage() => {
                                    left(e.to_string());
                                    break;
                                }
                                Err(e) => return Err(e.into()),
                            }
                            if turns.next() {
                                out.stopped = true;
                                out.after_bytes += dir.as_deref().map_or(0, tree_disk);
                                break 'cars;
                            }
                        }
                        break;
                    }
                }
                let car_after = dir.as_deref().map_or(0, tree_disk);
                out.after_bytes += car_after;
                saved += car_before.saturating_sub(car_after);
                self.progress("series", out.days, total, saved);
            }
        }
        // the key/value store's records
        if !out.stopped {
            let kv_dir = data.as_deref().map(|d| d.join("db").join("kv"));
            self.step_counting("records");
            let pending = self.db().kv().pending()?;
            self.progress("records", 0, pending, 0);
            let kv_before = kv_dir.as_deref().map_or(0, tree_disk);
            out.before_bytes += kv_before;
            let kv = self.db().kv().compact(&|| turns.next())?;
            for why in kv.damaged {
                left(why);
            }
            let kv_after = kv_dir.as_deref().map_or(0, tree_disk);
            out.after_bytes += kv_after;
            out.records = kv.records;
            out.stopped = kv.stopped;
            self.progress("records", kv.records, pending, kv_before.saturating_sub(kv_after));
        }
        // what other parts of the server registered
        let steps: Vec<std::sync::Arc<dyn Step>> = lock(&self.inner.compact_steps).clone();
        for step in steps {
            if out.stopped {
                break;
            }
            let (name, dir) = (step.name(), step.dir());
            self.step_counting(name);
            let total = step.pending();
            let before = tree_disk(&dir);
            self.progress(name, 0, total, 0);
            out.before_bytes += before;
            let units = std::cell::Cell::new(0u64);
            let done = step.run(&|| turns.next(), &|| {
                units.set(units.get() + 1);
                self.progress(name, units.get(), total, before.saturating_sub(tree_disk(&dir)));
            });
            let after = tree_disk(&dir);
            out.after_bytes += after;
            lock(&self.inner.compaction).saved_in_step = before.saturating_sub(after);
            out.others += done.units;
            out.stopped = done.stopped;
            out.problems.extend(done.problems);
        }
        Ok(out)
    }

    /// After a hold of a car's store: when other uses of it wait, lets them have it first, and the uses that come
    /// right after theirs, until it has been left alone for [`GIVE_WAY_QUIET`] ([`GIVE_WAY`] at most). Holds no lock
    /// meanwhile, the gate's pass aside.
    fn give_way(&self, car: model::CarId) {
        // (nobody waited for the hold: nobody is in the middle of uses it held up)
        if !self.db().car_store_wanted(car) {
            return;
        }
        let began = Instant::now();
        let mut alone_since: Option<Instant> = None;
        while began.elapsed() < GIVE_WAY {
            std::thread::sleep(Duration::from_millis(1));
            if self.db().car_store_wanted(car) {
                alone_since = None;
            } else if alone_since.get_or_insert_with(Instant::now).elapsed() >= GIVE_WAY_QUIET {
                return;
            }
        }
    }

    /// Adds a step of another part of the server to every pass from now on (the web side's kept uploads).
    pub fn compact_step(&self, step: std::sync::Arc<dyn Step>) {
        lock(&self.inner.compact_steps).push(step);
    }

    /// Runs a pass and writes down how it went.
    fn compact_and_keep(&self, polite: bool) -> Option<Compacted> {
        let started = lock(&self.inner.compaction).started_ms;
        let r = self.compact(&|| false, polite);
        let mut kept = self.kept_compaction();
        kept.started_ms = Some(started);
        kept.finished_ms = Some(now_ms());
        {
            let run = lock(&self.inner.compaction);
            (kept.unit_errors, kept.last_unit_error) = (run.unit_errors, run.last_unit_error.clone());
        }
        match &r {
            Ok(c) => {
                // a file a step could not pack or open is said, with its name; the rest of the pass counts
                kept.error = (!c.problems.is_empty()).then(|| c.problems.join("; "));
                for p in &c.problems {
                    tracing::warn!("compaction: {p} (left as it was)");
                }
                kept.last_saved_bytes = Some(c.saved_bytes());
                kept.saved_bytes = kept.saved_bytes.saturating_add(c.saved_bytes());
                tracing::info!(
                    "compaction: {} log files, {} days, {} records, {} uploads packed; {} bytes freed{}",
                    c.log_files,
                    c.days,
                    c.records,
                    c.others,
                    c.saved_bytes(),
                    if c.stopped { " (gave way: the rest another time)" } else { "" }
                );
            }
            Err(e) => {
                tracing::warn!("compaction stopped: {e} (nothing was lost: what it had not packed stays as it was)");
                kept.error = Some(e.to_string());
            }
        }
        self.keep_compaction(kept, r.as_ref().is_ok_and(|c| c.log_files + c.days + c.records + c.others > 0));
        r.ok()
    }

    /// Starts a pass in the background unless one runs (`polite`: an automatic one). The answer is the compaction as
    /// it is right after.
    pub fn compact_start(&self, polite: bool) -> Result<Compaction> {
        // a server whose engine doesn't run (its data moved away) doesn't change its data
        self.handle()?;
        {
            let mut r = lock(&self.inner.compaction);
            if !r.running {
                if let Some(t) = r.thread.take() {
                    let _ = t.join();
                }
                // (it rewrites the data folder's files: none starts once the engine is stopping, and a stop waits for
                // one under way, which ends at its next unit, [`Engine::stop_writers`])
                let Some(writer) = self.writer() else {
                    return Err(crate::Error::Other(crate::STOPPED_HERE.into()));
                };
                r.running = true;
                r.automatic = polite;
                r.started_ms = now_ms();
                (r.step, r.done, r.total, r.counting) = (None, 0, 0, false);
                (r.step_began, r.progressed, r.progressed_ms) = (None, None, 0);
                (r.saved_before_step, r.saved_in_step) = (0, 0);
                (r.unit_errors, r.last_unit_error) = (0, None);
                self.inner.compact_stop.store(false, Ordering::SeqCst);
                let e = self.clone();
                let spawned = std::thread::Builder::new().name("compaction".into()).spawn(move || {
                    let _writer = writer;
                    // the lowest priority (this thread's only): the system gives its disk work the lowest too
                    #[cfg(unix)]
                    let _ = rustix::process::nice(19);
                    let done = e.compact_and_keep(polite);
                    let mut r = lock(&e.inner.compaction);
                    r.running = false;
                    r.gave_way = done.is_none_or(|c| c.stopped);
                    r.finished = Some(Instant::now());
                });
                match spawned {
                    Ok(t) => r.thread = Some(t),
                    Err(e) => {
                        r.running = false;
                        return Err(crate::Error::Store(format!("starting compaction: {e}")));
                    }
                }
            }
        }
        Ok(self.compaction())
    }

    /// Starts the automatic passes (call once, inside the engine's runtime): the first [`AUTO_FIRST`] after the
    /// start, then one every [`AUTO_EVERY`], each only while no log waits to be decoded and no rebuild runs.
    pub fn compact_automatically(&self) {
        let Ok(rt) = self.handle() else { return };
        self.inner.compact_auto.store(true, Ordering::SeqCst);
        let e = self.clone();
        rt.spawn(async move {
            tokio::time::sleep(AUTO_FIRST).await;
            loop {
                let due = {
                    let r = lock(&e.inner.compaction);
                    !r.running
                        && r.finished.is_none_or(|t| t.elapsed() >= if r.gave_way { AUTO_RETRY } else { AUTO_EVERY })
                };
                let busy = e.queued() > 0 || e.jobs().iter().any(|j| j.status == crate::jobs::JobStatus::Running);
                if due
                    && !busy
                    && let Err(err) = e.compact_start(true)
                {
                    tracing::debug!("compaction not started: {err}");
                }
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    /// Tells a pass under way to stop at its next unit, without waiting for it: its thread holds a writer, so a stop
    /// that waits for the engine's writers ([`Engine::stop_writers`]) waits for it, and says when it still ran.
    pub fn compact_stop_soon(&self) {
        self.inner.compact_stop.store(true, Ordering::SeqCst);
    }

    /// Stops a pass under way (at its next unit) and waits for it: before the data folder is switched or the server
    /// stops.
    pub fn compact_stop(&self) {
        self.compact_stop_soon();
        let t = lock(&self.inner.compaction).thread.take();
        if let Some(t) = t {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use model::{CarId, ChargePoint, Sample, Source};
    use std::cell::Cell;
    use std::sync::Arc;

    const DAY: u64 = 86_400_000;

    fn open(data: &Path, v: &Arc<vault::Vault>) -> Engine {
        let store = ingest::Store::new(data.join("can"), v.clone());
        let db = db::Db::open(data, v.clone(), db::Options::default()).unwrap();
        Engine::new(db, store, crate::Options::default())
    }

    /// Everything read back, to compare before and after: every point of both series, and every record.
    #[derive(Debug, PartialEq)]
    struct Read {
        samples: Vec<Sample>,
        live: Vec<Sample>,
        curve: Vec<ChargePoint>,
        records: Vec<(String, Option<Vec<u8>>)>,
    }

    fn read(e: &Engine, car: CarId) -> Read {
        let db = e.db();
        let mut records = Vec::new();
        for ns in ["engine", "day-parts"] {
            for k in db.kv().keys(ns).unwrap() {
                // the pass's own note of how it went is not what it packs, and that the car's stored records were
                // looked at is noted beside it whenever that is done
                if k != KEY && !k.ends_with("/stream_checked") {
                    records.push((format!("{ns} {k}"), db.kv().get(ns, &k).unwrap()));
                }
            }
        }
        Read {
            samples: db.read_points(car, Source::Teslamate, 0, u64::MAX).unwrap(),
            live: db.read_points(car, Source::Live, 0, u64::MAX).unwrap(),
            curve: db.read_points(car, Source::Teslamate, 0, u64::MAX).unwrap(),
            records,
        }
    }

    /// A made-up car with 70 days of an import (whole days), live windows that left journals, charge curves, and
    /// small records; all of it long over.
    fn made_up(e: &Engine) -> CarId {
        let car = e
            .db()
            .create_car(model::Car {
                id: 0,
                name: "Made-up Car".into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 0,
                inputs: Default::default(),
            })
            .unwrap()
            .id;
        let day0 = (now_ms() / DAY - 100) * DAY;
        for d in 0..70u64 {
            let start = day0 + d * DAY;
            let pts: Vec<Sample> = (0..300u64)
                .map(|i| Sample {
                    t_ms: start + i * 60_000,
                    soc: Some(40.0 + ((i + d) % 50) as f64),
                    speed_kmh: Some(((i * 7 + d) % 130) as f64),
                    odometer_km: Some(12_000.0 + (d * 300 + i) as f64 * 0.137),
                    outside_temp_c: Some(((i + d) % 300) as f64 / 10.0),
                    ..Sample::default()
                })
                .collect();
            e.db().write_points(car, Source::Teslamate, start, start + DAY, &pts).unwrap();
            // live windows of a few minutes each: journals
            for w in 0..3u64 {
                let a = start + w * 3_600_000;
                let pts: Vec<Sample> = (0..120u64)
                    .map(|i| Sample {
                        t_ms: a + i * 1000,
                        soc: Some(55.5),
                        speed_kmh: Some(i as f64),
                        ..Sample::default()
                    })
                    .collect();
                e.db().write_points(car, Source::Live, a, a + 120_000, &pts).unwrap();
            }
            if d % 3 == 0 {
                let pts: Vec<ChargePoint> = (0..40u64)
                    .map(|i| ChargePoint {
                        t_ms: start + i * 15_000,
                        power_kw: Some(7.0),
                        soc: Some(50.0 + i as f64),
                        ..ChargePoint::default()
                    })
                    .collect();
                e.db().write_points(car, Source::Teslamate, start, start + DAY, &pts).unwrap();
            }
            e.db()
                .kv()
                .put("engine", &format!("car/{car}/day/{d}"), format!("{{\"logs\":{d}}}").repeat(20).as_bytes())
                .unwrap();
            e.db().kv().put("day-parts", &format!("car/{car}/series-day/{d}"), &[d as u8; 300]).unwrap();
        }
        car
    }

    /// A pass asked for while the fast path is in a burst starts no unit until the burst ends, then runs whole.
    #[test]
    fn a_pass_waits_out_a_burst_and_runs_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let e = open(&data, &v);
        let car = made_up(&e);
        let want = read(&e, car);
        e.live_burst_for_tests(Some(true));
        let held = e.lane_stats().burst_held_ms;
        std::thread::scope(|s| {
            let pass = s.spawn(|| e.compact(&|| false, false));
            // (it waits: the bursts' waits count up)
            let until = Instant::now() + Duration::from_secs(20);
            while e.lane_stats().burst_held_ms < held + 300 {
                assert!(Instant::now() < until, "the pass never waited");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!pass.is_finished(), "the pass ran in the burst");
            assert_eq!(lock(&e.inner.compaction).step, None, "a step began in the burst");
            e.live_burst_for_tests(None);
            let done = pass.join().unwrap().unwrap();
            assert!(!done.stopped && done.days > 0, "{done:?}");
        });
        assert_eq!(read(&e, car), want);
    }

    #[test]
    fn a_pass_stopped_anywhere_and_a_restart_leave_every_value_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let mut e = open(&data, &v);
        let car = made_up(&e);
        let want = read(&e, car);
        assert_eq!(want.samples.len(), 70 * 300);
        let before = crate::query::storage::categories(&e).unwrap().iter().map(|c| c.disk_bytes).sum::<u64>();
        // stopped after 1, 2, 3 ... units, each time followed by a restart: nothing reads differently
        let mut passes = 0;
        loop {
            let asked = Cell::new(0u32);
            let stop_after = passes + 1;
            let done = e.compact(&|| asked.replace(asked.get() + 1) >= stop_after, false).unwrap();
            drop(e);
            e = open(&data, &v);
            assert_eq!(read(&e, car), want, "after a pass stopped at its unit {stop_after}");
            passes += 1;
            if !done.stopped {
                break;
            }
            assert!(passes < 200, "the pass never ends");
        }
        assert!(passes > 3, "the pass was stopped at several points: {passes}");
        // a whole pass now has nothing left to do, and the data folder is smaller
        let again = e.compact(&|| false, false).unwrap();
        assert_eq!((again.days, again.records, again.log_files, again.stopped), (0, 0, 0, false), "{again:?}");
        assert_eq!(read(&e, car), want);
        let after = crate::query::storage::categories(&e).unwrap().iter().map(|c| c.disk_bytes).sum::<u64>();
        assert!(after * 2 < before, "{before} -> {after} bytes on disk");
        // writes after packing: read back with the rest, and packed by the next pass
        let day0 = (now_ms() / DAY - 100) * DAY;
        let late: Vec<Sample> = (0..60u64)
            .map(|i| Sample { t_ms: day0 + 50_000_000 + i * 1000, soc: Some(1.5), ..Sample::default() })
            .collect();
        e.db().write_points(car, Source::Teslamate, day0 + 50_000_000, day0 + 50_060_000, &late).unwrap();
        e.db().kv().put("engine", &format!("car/{car}/day/3"), b"changed").unwrap();
        let want2 = read(&e, car);
        assert_eq!(want2.samples.len(), want.samples.len() + 60);
        let third = e.compact(&|| false, false).unwrap();
        assert!(third.days >= 1 && third.records == 1, "{third:?}");
        drop(e);
        let e = open(&data, &v);
        assert_eq!(read(&e, car), want2);
    }

    /// "Compact now" on a car whose store other work uses a little at a time meanwhile (its new data stored: a few
    /// uses one after the other): a use that waits for the store as a hold of the pass ends has had it, and let it
    /// go, before the pass goes on to its next turn; and it has it before a fourth hold of the pass begins. After a
    /// hold the pass gives way to every use that waits for the store or holds it, and takes it again without giving
    /// way only within a step of its series (the days it has to do counted, a turn of days, a month's days packed
    /// together written: a month is compressed with the store let go); the store's lock is not fair, so each of
    /// those may begin before a waiting use has it, but no more. Seen in order, not timed: from the pass's side
    /// between two turns, and per use from when it counts as waiting to when it has the store, so neither how long
    /// a hold lasts (the machine's, the test below) nor when the user's thread runs counts, as long as a use let in
    /// is done within the pass's longest wait for it ([`GIVE_WAY`]). (How many holds a whole round of uses goes on
    /// across is not looked at: the pass waits only [`GIVE_WAY_QUIET`] for the next use of a round, which a loaded
    /// machine may not run as soon.)
    #[test]
    fn a_pass_lets_short_uses_of_the_car_in_between_its_holds() {
        use std::sync::atomic::{AtomicBool, AtomicU64};
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let store = ingest::Store::new(data.join("can"), v.clone());
        let e = Engine::new(db::Db::open(&data, v, db::Options::default()).unwrap(), store, crate::Options::default());
        let car = made_up(&e);
        let today = now_ms() / DAY * DAY;
        let done = AtomicBool::new(false);
        // a use that began to wait while a hold of the pass was under way, and is not done with the store yet
        let held_up = AtomicBool::new(false);
        // turns of the pass that went on while such a use was not done
        let passed_by = AtomicU64::new(0);
        // the pass's holds of the car counted from here on
        e.db().compaction_holds_for_tests();
        let (most, waited, rounds) = std::thread::scope(|s| {
            let pass = s.spawn(|| {
                // (between two turns: after the pass gave way, holding nothing)
                let between = || {
                    if held_up.load(Ordering::SeqCst) {
                        passed_by.fetch_add(1, Ordering::SeqCst);
                    }
                    false
                };
                let r = e.compact(&between, false);
                done.store(true, Ordering::SeqCst);
                r
            });
            let (mut most, mut waited, mut rounds) = (0u64, 0u64, 0u64);
            while !done.load(Ordering::SeqCst) {
                // a use that holds the store a little (as a read of a big day would), counting as waiting from the
                // first: the pass's holds under way, and begun, by then; and begun by the time it has the store
                let mut at_wait = (0, 0);
                let began = e.db().with_car_store_waited_for_tests(
                    car,
                    || {
                        at_wait = e.db().compaction_holds_for_tests();
                        // (a hold under way: it ends, and the pass gives way, with this use waiting)
                        if at_wait.0 > at_wait.1 {
                            held_up.store(true, Ordering::SeqCst);
                        }
                    },
                    || {
                        let began = e.db().compaction_holds_for_tests().0;
                        std::thread::sleep(Duration::from_millis(10));
                        // (still holding the store: the pass gives way until it is let go)
                        held_up.store(false, Ordering::SeqCst);
                        began
                    },
                );
                waited += u64::from(at_wait.0 > at_wait.1);
                most = most.max(began - at_wait.0);
                // as a sample is stored: the days looked up, the day read, the points written, the days again
                let at = today + (rounds % 1000) * 1000;
                e.db().days::<Sample>(car, Source::Live).unwrap();
                e.db().read_points::<Sample>(car, Source::Live, at, at + 1000).unwrap();
                let pt = Sample { t_ms: at, soc: Some(60.0), ..Sample::default() };
                e.db().write_points(car, Source::Live, at, at + 1000, &[pt]).unwrap();
                e.db().days::<Sample>(car, Source::Live).unwrap();
                rounds += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            let c = pass.join().unwrap().unwrap();
            assert!(c.days > 0 && !c.stopped, "{c:?}");
            (most, waited, rounds)
        });
        assert!(rounds >= 10, "the pass was over before the uses began: {rounds}");
        assert!(e.db().compaction_holds_for_tests().0 > 0, "the pass never held the car");
        assert!(waited > 0, "no use waited for a hold of the pass ({rounds} rounds)");
        let passed_by = passed_by.load(Ordering::SeqCst);
        assert_eq!(passed_by, 0, "the pass went on {passed_by} times past a use it held up ({waited} held up)");
        assert!(most <= 3, "a use of the car waited while {most} holds of the pass began");
        // every month packed together by the pass: a second one has nothing left of the series
        let again = e.compact(&|| false, false).unwrap();
        assert_eq!(again.days, 0, "{again:?}");
    }

    /// A hold of a car's series ends after the piece of work it is on once its turn is over: with no time a turn,
    /// a step does one piece (a day folded) and says there is more, however fast the machine; a pass so carries on
    /// a piece a turn to the end, every value as it was.
    #[test]
    fn a_hold_of_a_cars_series_ends_after_one_piece_once_its_turn_is_over() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let e = open(&data, &Arc::new(v));
        let car = made_up(&e);
        let want = read(&e, car);
        let before_ms = now_ms().saturating_sub(FINISHED_AFTER_MS);
        // the db's step by itself: the oldest day to fold, and more to do
        let one = e.db().compact_series_for(car, before_ms, DAYS_A_TURN, Some(Duration::ZERO)).unwrap();
        assert_eq!((one.days_folded, one.days_packed, one.days_recoded, one.more), (1, 0, 0, true), "{one:?}");
        // a pass with no time a turn: its first turn of the series step is one piece too, then the stop
        SERIES_TURN.with(|t| t.set(Some(Duration::ZERO)));
        let first = e.compact(&|| lock(&e.inner.compaction).step == Some("series"), false).unwrap();
        assert_eq!((first.days, first.stopped), (1, true), "{first:?}");
        // a piece a turn to the end
        let rest = e.compact(&|| false, false).unwrap();
        assert!(rest.days > 1 && !rest.stopped, "{rest:?}");
        SERIES_TURN.with(|t| t.set(None));
        let again = e.compact(&|| false, false).unwrap();
        assert_eq!(again.days, 0, "{again:?}");
        assert_eq!(read(&e, car), want);
    }

    /// A car's tables settled in several turns (here a table a turn): a stop asked between two turns ends the pass
    /// there, as between two turns of its days (an import writing old days meanwhile would keep the step going);
    /// the next pass settles the rest.
    #[test]
    fn a_stop_asked_between_two_turns_of_settling_a_car_ends_the_pass_there() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let e = open(&data, &Arc::new(v));
        let car = e
            .db()
            .create_car(model::Car {
                id: 0,
                name: "Made-up Car".into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 0,
                inputs: Default::default(),
            })
            .unwrap()
            .id;
        let day0 = (now_ms() / DAY - 100) * DAY;
        // two of its tables with a journal each
        let span = model::StateSpan {
            car,
            state: model::State::Asleep,
            start_ms: day0,
            end_ms: day0 + 3_600_000,
            buses: vec!["can0".into()],
            source: Source::Live,
            inputs: model::Inputs::NONE,
        };
        e.db().upsert(car, &[db::StateRow { id: 1, span }]).unwrap();
        let update = model::Update {
            car,
            start_ms: day0,
            end_ms: None,
            version: "2026.1.1".into(),
            source: Source::Live,
            inputs: model::Inputs::NONE,
        };
        e.db().upsert(car, &[db::UpdateRow { id: 2, update }]).unwrap();
        let car_dir = data.join("db").join("cars").join(car.to_string());
        let journals = || ["states.log", "updates.log"].map(|f| car_dir.join(f).exists());
        assert_eq!(journals(), [true, true]);
        SETTLE_TURN.with(|t| t.set(Some(Duration::ZERO)));
        // stopped at the series step's second turn: the first follows its days, the second its tables' first turn
        let series_turns = Cell::new(0u32);
        let stop = || {
            let in_series = lock(&e.inner.compaction).step == Some("series");
            in_series && series_turns.replace(series_turns.get() + 1) >= 1
        };
        let first = e.compact(&stop, false).unwrap();
        assert!(first.stopped, "{first:?}");
        assert_eq!(series_turns.get(), 2);
        assert_eq!(journals(), [false, true], "one table settled, then the stop");
        SETTLE_TURN.with(|t| t.set(None));
        let rest = e.compact(&|| false, false).unwrap();
        assert!(!rest.stopped, "{rest:?}");
        assert_eq!(journals(), [false, false]);
    }

    #[test]
    fn rate_and_estimate_come_from_the_units_done() {
        assert_eq!(rate_and_eta(0, 40, Some(Duration::from_secs(10))), (None, None), "no unit yet");
        assert_eq!(rate_and_eta(5, 40, None), (None, None));
        assert_eq!(rate_and_eta(10, 40, Some(Duration::from_secs(20))), (Some(0.5), Some(60_000)));
        assert_eq!(rate_and_eta(40, 40, Some(Duration::from_secs(20))), (Some(2.0), Some(0)));
    }

    #[test]
    fn a_pass_tells_its_step_units_bytes_and_last_progress_as_it_goes() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let e = open(&data, &Arc::new(v));
        made_up(&e);
        // as compact_start does, without its thread: every unit's end is seen through compaction()
        {
            let mut r = lock(&e.inner.compaction);
            (r.running, r.started_ms) = (true, now_ms());
        }
        let seen = RefCell::new(Vec::<Compaction>::new());
        let t0 = now_ms();
        let done = e
            .compact(
                &|| {
                    seen.borrow_mut().push(e.compaction());
                    false
                },
                false,
            )
            .unwrap();
        // the first ask comes before the first step; the made-up car has no uploaded logs, so the logs step has no
        // unit to ask between (its progress is tested with the store's packing)
        let seen: Vec<Compaction> = seen.into_inner().into_iter().filter(|c| c.step.is_some()).collect();
        assert!(done.days > 0 && done.records > 0, "{done:?}");
        let steps: Vec<&str> = seen.iter().filter_map(|c| c.step).collect();
        let mut order = steps.clone();
        order.dedup();
        assert_eq!(order, ["series", "records"], "{steps:?}");
        let mut saved = 0;
        for c in &seen {
            let step = c.step.unwrap();
            assert_eq!(c.status, Status::Running);
            assert_eq!(c.step_number, Some(STEPS.iter().position(|s| *s == step).unwrap() as u8 + 1));
            assert_eq!(c.steps, 3);
            assert_eq!(c.unit, Some(if step == "records" { "records" } else { "days" }));
            assert!(c.done <= c.total, "{c:?}");
            assert!(c.progress_ms.unwrap() >= t0 && c.progress_ms.unwrap() <= now_ms(), "{c:?}");
            assert!(!c.stalled);
            let pass_saved = c.pass_saved_bytes.unwrap();
            assert!(pass_saved >= saved, "what the pass freed only grows: {saved} -> {c:?}");
            saved = pass_saved;
            if c.phase == Some("packing") && c.done > 0 {
                assert!(c.rate_per_s.is_some_and(|r| r > 0.0) && c.eta_ms.is_some(), "{c:?}");
            }
        }
        let series: Vec<&Compaction> = seen.iter().filter(|c| c.step == Some("series")).collect();
        assert!(series.iter().all(|c| c.phase == Some("packing") && c.total > 0), "counted before the first unit");
        assert!(series.windows(2).all(|w| w[0].done <= w[1].done), "the days done only grow");
        assert!(series.last().unwrap().done > series[0].done);
        let end = e.compaction();
        assert!(end.pass_saved_bytes.unwrap() > 0 && end.pass_saved_bytes.unwrap() >= saved, "{end:?}");
        assert_eq!(
            (end.step, end.phase, end.done, end.total),
            (Some("records"), Some("packing"), end.total, end.total)
        );
        // a unit that finished nothing for a while: stalled
        {
            let mut r = lock(&e.inner.compaction);
            r.progressed = Instant::now().checked_sub(STALL_AFTER + Duration::from_secs(1));
        }
        assert!(e.compaction().stalled);
        // not running: no progress fields
        lock(&e.inner.compaction).running = false;
        let idle = e.compaction();
        assert_eq!(
            (idle.phase, idle.step_number, idle.unit, idle.pass_saved_bytes, idle.rate_per_s, idle.eta_ms),
            (None, None, None, None, None, None)
        );
        assert_eq!((idle.progress_ms, idle.stalled, idle.steps), (None, false, 3));
    }

    #[test]
    fn units_left_as_they_were_are_told_and_kept_with_the_pass() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let e = open(&data, &Arc::new(v));
        lock(&e.inner.compaction).running = true;
        e.unit_failed(2, Some("the logs of 2026-01-02 of a car: damaged".into()));
        let c = e.compaction();
        assert_eq!(
            (c.unit_errors, c.last_unit_error.as_deref()),
            (2, Some("the logs of 2026-01-02 of a car: damaged"))
        );
        e.compact_and_keep(false);
        lock(&e.inner.compaction).running = false;
        let c = e.compaction();
        assert_eq!(
            (c.unit_errors, c.last_unit_error.as_deref()),
            (2, Some("the logs of 2026-01-02 of a car: damaged"))
        );
        assert_eq!(c.status, Status::Idle, "a pass with units left as they were did not fail: {c:?}");
    }

    /// A pass on a server with no car and nothing to pack writes nothing (a server nobody set up stays a new one,
    /// which takes an import or a move), and still says how it went; with a car it is written down.
    #[test]
    fn a_pass_with_nothing_to_pack_and_no_car_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let e = open(&data, &Arc::new(v));
        lock(&e.inner.compaction).started_ms = 5;
        for _ in 0..2 {
            assert!(e.compact_and_keep(true).is_some());
            assert!(files_of(&data.join("db"), ".kv").is_empty(), "a pass with nothing to do wrote a record");
            assert!(files_of(&data.join("db"), ".kvb").is_empty());
        }
        let c = e.compaction();
        assert_eq!((c.status, c.started_ms, c.last_saved_bytes), (Status::Idle, Some(5), Some(0)), "{c:?}");
        assert!(c.finished_ms.is_some(), "{c:?}");
        made_up(&e);
        assert!(e.compact_and_keep(false).is_some());
        assert!(e.db().kv().get(records::NS, KEY).unwrap().is_some(), "written down once there is a car");
        assert!(lock(&e.inner.compaction).unwritten.is_none());
    }

    /// A step of another part of the server: files `f0`, `f1` ... in a folder, each "packed" by cutting it short.
    struct Halves {
        dir: std::path::PathBuf,
        bad: bool,
    }

    impl Step for Halves {
        fn name(&self) -> &'static str {
            "halves"
        }

        fn dir(&self) -> std::path::PathBuf {
            self.dir.clone()
        }

        fn pending(&self) -> u64 {
            std::fs::read_dir(&self.dir)
                .unwrap()
                .filter(|f| f.as_ref().unwrap().metadata().unwrap().len() > 50_000)
                .count() as u64
        }

        fn run(&self, next: &dyn Fn() -> bool, done: &dyn Fn()) -> StepDone {
            let mut out = StepDone::default();
            for f in std::fs::read_dir(&self.dir).unwrap() {
                let path = f.unwrap().path();
                if std::fs::metadata(&path).unwrap().len() > 50_000 {
                    std::fs::write(&path, vec![1u8; 50_000]).unwrap();
                    out.units += 1;
                    done();
                    if next() {
                        out.stopped = true;
                        return out;
                    }
                }
            }
            if self.bad {
                out.problems.push("web/imports/im1/backup.pack: block 3 doesn't open".into());
            }
            out
        }
    }

    #[test]
    fn a_step_of_another_part_runs_in_every_pass_under_its_turns_and_its_problems_are_said() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        let theirs = data.join("web").join("imports");
        std::fs::create_dir_all(&theirs).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let e = open(&data, &Arc::new(v));
        for i in 0..3 {
            std::fs::write(theirs.join(format!("f{i}")), vec![0u8; 100_000]).unwrap();
        }
        e.compact_step(Arc::new(Halves { dir: theirs.clone(), bad: false }));
        // stopped after its first unit: the next pass does the rest
        let asked = Cell::new(0u32);
        let first = e.compact(&|| asked.replace(asked.get() + 1) >= 1, false).unwrap();
        assert_eq!((first.others, first.stopped), (1, true), "{first:?}");
        assert!(first.saved_bytes() >= 40_000 && first.saved_bytes() < 100_000, "{first:?}");
        let rest = e.compact(&|| false, false).unwrap();
        assert_eq!((rest.others, rest.stopped, rest.problems.len()), (2, false, 0), "{rest:?}");
        assert!(rest.saved_bytes() >= 90_000, "{rest:?}");
        assert_eq!(e.compact(&|| false, false).unwrap().others, 0);
        // what a step could not open is kept as the pass's error, by name, and what it saved still counts
        e.compact_step(Arc::new(Halves { dir: theirs, bad: true }));
        lock(&e.inner.compaction).started_ms = 5;
        let kept = e.compact_and_keep(false).unwrap();
        assert_eq!(kept.problems, ["web/imports/im1/backup.pack: block 3 doesn't open"]);
        let c = e.compaction();
        assert_eq!(c.status, Status::Failed);
        assert_eq!(c.error.as_deref(), Some("web/imports/im1/backup.pack: block 3 doesn't open"));
        assert_eq!(c.last_saved_bytes, Some(0));
    }

    /// The files under `dir` with this ending, in order.
    fn files_of(dir: &Path, ending: &str) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for f in std::fs::read_dir(dir).unwrap() {
            let path = f.unwrap().path();
            if path.is_dir() {
                out.extend(files_of(&path, ending));
            } else if path.to_string_lossy().ends_with(ending) {
                out.push(path);
            }
        }
        out.sort();
        out
    }

    /// One damaged file ends no pass: a day of the first car's import, then its month's pack, then a record. Each time
    /// it is left as it was and named, and the other car, the other records and the registered step are packed.
    #[test]
    fn a_damaged_file_keeps_nothing_after_it_from_being_packed() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        let theirs = data.join("web").join("imports");
        std::fs::create_dir_all(&theirs).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let mut e = open(&data, &v);
        let cars = [1, 2].map(|n| {
            let car = model::Car {
                id: 0,
                name: format!("Made-up Car {n}"),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 0,
                inputs: Default::default(),
            };
            e.db().create_car(car).unwrap().id
        });
        // whole days of an import, in months long over
        let day0 = (now_ms() / DAY - 100) * DAY;
        let day = |e: &Engine, car: CarId, d: u64| {
            let start = day0 + d * DAY;
            let pts: Vec<Sample> = (0..60u64)
                .map(|i| Sample { t_ms: start + i * 60_000, soc: Some((i + d) as f64), ..Sample::default() })
                .collect();
            e.db().write_points(car, Source::Teslamate, start, start + DAY, &pts).unwrap();
        };
        let seg = cars.map(|car| data.join("db").join("cars").join(car.to_string()).join("seg"));
        let kv = data.join("db").join("kv");
        day(&e, cars[0], 0);
        day(&e, cars[1], 0);
        for (round, ending) in [".snap", ".pack", ".kv"].into_iter().enumerate() {
            let bad = match ending {
                ".kv" => {
                    let had = files_of(&kv, ".kv");
                    e.db().kv().put("odd", "one", b"a record").unwrap();
                    files_of(&kv, ".kv").into_iter().find(|f| !had.contains(f)).unwrap()
                }
                _ => files_of(&seg[0], ending).remove(0),
            };
            // what comes after it: a day of the other car, a record beside it and one elsewhere, an upload
            day(&e, cars[1], round as u64 + 1);
            e.db().kv().put("odd", "two", &[round as u8; 50]).unwrap();
            e.db().kv().put("engine", "another", &[round as u8; 50]).unwrap();
            std::fs::write(theirs.join("f0"), vec![0u8; 100_000]).unwrap();
            drop(e);
            let good = std::fs::read(&bad).unwrap();
            let mut spoilt = good.clone();
            let last = spoilt.len() - 1;
            spoilt[last] ^= 1;
            std::fs::write(&bad, &spoilt).unwrap();
            e = open(&data, &v);
            e.compact_step(Arc::new(Halves { dir: theirs.clone(), bad: false }));

            let done = e.compact_and_keep(false).expect("the pass goes to its end");
            assert!(!done.stopped && done.days > 0 && done.records > 0, "{ending}: {done:?}");
            assert_eq!(done.others, 1, "{ending}: the registered step");
            assert!(files_of(&seg[1], ".snap").is_empty(), "{ending}: the other car's days are packed");
            // (the note of the pass itself is written after it)
            let left = 1 + u64::from(ending == ".kv");
            assert_eq!(e.db().kv().pending().unwrap(), left, "{ending}: the other records are packed");
            assert_eq!(std::fs::read(&bad).unwrap(), spoilt, "{ending}: left as it was");
            let c = e.compaction();
            assert_eq!((c.status, c.unit_errors), (Status::Idle, 1), "{ending}: {c:?}");
            let name = bad.file_name().unwrap().to_string_lossy().into_owned();
            assert!(c.last_unit_error.as_ref().is_some_and(|w| w.contains(&name)), "{name}: {c:?}");

            // put back: the next pass packs it
            std::fs::write(&bad, &good).unwrap();
            drop(e);
            e = open(&data, &v);
            let done = e.compact(&|| false, false).unwrap();
            assert!(done.days + done.records > 0, "{ending}: {done:?}");
            assert!(files_of(&seg[0], ".snap").is_empty() && files_of(&kv, ".kv").is_empty(), "{ending}");
        }
        for (car, days) in [(cars[0], 1), (cars[1], 4)] {
            let pts = e.db().read_points::<Sample>(car, Source::Teslamate, 0, u64::MAX).unwrap();
            assert_eq!(pts.len(), days * 60);
        }
        assert_eq!(e.db().kv().get("odd", "one").unwrap().as_deref(), Some(&b"a record"[..]));
    }

    /// A step of another part of the server that parks in its first unit until let go, then asks for its next turn
    /// and says what the turn answered.
    struct Parked {
        dir: std::path::PathBuf,
        parked: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
        go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        answered: std::sync::Mutex<std::sync::mpsc::Sender<bool>>,
    }

    impl Step for Parked {
        fn name(&self) -> &'static str {
            "parked"
        }

        fn dir(&self) -> std::path::PathBuf {
            self.dir.clone()
        }

        fn pending(&self) -> u64 {
            1
        }

        fn run(&self, next: &dyn Fn() -> bool, done: &dyn Fn()) -> StepDone {
            self.parked.lock().unwrap().send(()).unwrap();
            let _ = self.go.lock().unwrap().recv();
            done();
            let stop = next();
            let _ = self.answered.lock().unwrap().send(stop);
            StepDone { units: 1, stopped: stop, problems: Vec::new() }
        }
    }

    /// The server's stop pauses the data folder's write gate, then stops the pass: a pass waiting for the gate at its
    /// next unit sees the stop within a step of its wait, rather than once the whole wait for the gate is over.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_ends_a_pass_waiting_for_a_write_gate_the_stop_paused() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        let theirs = data.join("web").join("parked");
        std::fs::create_dir_all(&theirs).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let e = open(&data, &Arc::new(v));
        let (parked_tx, parked) = std::sync::mpsc::channel();
        let (go, go_rx) = std::sync::mpsc::channel();
        let (answered_tx, answered) = std::sync::mpsc::channel();
        e.compact_step(Arc::new(Parked {
            dir: theirs,
            parked: std::sync::Mutex::new(parked_tx),
            go: std::sync::Mutex::new(go_rx),
            answered: std::sync::Mutex::new(answered_tx),
        }));
        e.start().unwrap();
        e.compact_start(false).unwrap();
        parked.recv_timeout(Duration::from_secs(60)).expect("the step never ran");
        // the gate paused with handles of its own, as the server's stop does: it waits for the step's unit to let go
        let (paused_tx, paused) = std::sync::mpsc::channel();
        let (unpause, unpause_rx) = std::sync::mpsc::channel::<()>();
        let d = data.clone();
        let pauser = std::thread::spawn(move || {
            let pause = gate::Gate::open(&d).unwrap().pause(Duration::from_secs(10)).unwrap();
            paused_tx.send(()).unwrap();
            let _ = unpause_rx.recv();
            drop(pause);
        });
        // the step let go only once the pause keeps new writers out (as the server's stop's pause does before it
        // waits for the unit): let go sooner, the step's next turn could take the gate before the pause began, and
        // its turn rightly say go on (a writer of another handle, as the pause's own, waits once it is so)
        let probe = gate::Gate::open(&data).unwrap();
        let t = Instant::now();
        while probe.try_enter().unwrap().is_some() {
            assert!(t.elapsed() < Duration::from_secs(10), "the pause never kept new writers out");
            std::thread::sleep(Duration::from_millis(5));
        }
        go.send(()).unwrap();
        paused.recv_timeout(Duration::from_secs(10)).expect("the gate never paused");
        // the step's next turn now waits for the paused gate
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        let e2 = e.clone();
        tokio::task::spawn_blocking(move || e2.compact_stop()).await.unwrap();
        let took = t.elapsed();
        unpause.send(()).unwrap();
        pauser.join().unwrap();
        assert!(took < Duration::from_secs(2), "the stop waited {took:?} for the pass");
        assert_eq!(answered.recv_timeout(Duration::from_secs(1)), Ok(true), "the turn didn't say stop");
        assert_ne!(e.compaction().status, Status::Running);
        assert!(lock(&e.inner.compaction).gave_way, "the pass didn't say it stopped");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compact_now_runs_in_the_background_and_keeps_what_it_saved() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let e = open(&data, &v);
        assert!(e.compact_start(false).is_err(), "not on an engine that doesn't run");
        let car = made_up(&e);
        let want = read(&e, car);
        e.start().unwrap();
        let c = e.compaction();
        assert_eq!((c.status, c.started_ms, c.saved_bytes, c.automatic), (Status::Idle, None, 0, false));
        let c = e.compact_start(false).unwrap();
        assert_eq!(c.status, Status::Running);
        assert_eq!(e.compact_start(false).unwrap().started_ms, c.started_ms, "no second pass");
        // up to 5 minutes: a shared CI machine can take well over a minute for this pass
        for _ in 0..6000 {
            if e.compaction().status != Status::Running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let c = e.compaction();
        assert_eq!((c.status, c.step, c.error.clone()), (Status::Idle, None, None), "{c:?}");
        assert!(c.finished_ms.is_some() && c.saved_bytes > 0 && c.last_saved_bytes == Some(c.saved_bytes), "{c:?}");
        assert_eq!(read(&e, car), want);
        // a stop asked for ends a pass at once and waits for it; what was saved so far is kept across a restart
        e.compact_start(true).unwrap();
        e.compact_stop();
        assert_ne!(e.compaction().status, Status::Running);
        drop(e);
        let e = open(&data, &v);
        assert_eq!(e.compaction().saved_bytes, c.saved_bytes);
        assert_eq!(read(&e, car), want);
    }
}
