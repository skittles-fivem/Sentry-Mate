//! Each car's lane of new logs: the logs the judge tells of, worked on in the order they came, one car at a time and
//! never behind another car's work.
//!
//! A log of a car the fleet knows goes to its car's lane ([`Engine::lane_push`]), not to the shared workers
//! ([`crate::Options::workers`]): a lane holds no worker's place, so a car whose lock a long job holds keeps only its
//! own logs waiting, and every other car's go on. One thread per car with logs waiting drains them: once it has the
//! car's lock (taken as live work: a long job of the car steps aside for it, [`crate::CarHold::should_yield`]) it
//! works on all the car's queued logs it can within [`crate::LOCK_BUDGET`], in the order they came, then rebuilds
//! the windows they change once ([`Engine::rebuild_span_if_short`], joined where they meet) and the pages hear of it
//! (`Event::Rows`). A log the live fast path read is not decoded again ([`crate::live::Live::take_reading`]).
//!
//! Logs a CAN import stores (`bulk`) wait behind the car's live ones: the lane takes its live logs first, and bulk
//! ones a few at a time, giving the rest of a few back once a live log waits.
//!
//! Live logs are taken [`LIVE_RUN`] at a time too, fresh ones first ([`is_fresh`]: newer than every log the lane
//! has taken, or from the last few minutes): a backlog (a logger's history uploaded at once, or streaming in while
//! the lane works) waits behind every fresh log, whether it came before or after the backlog was found, and a run
//! steps aside between two holds once a fresh log waits. A car's new log so waits at most for the hold under way
//! (about [`crate::LOCK_BUDGET`]) and goes first in the next run, never behind the backlog; and the backlog's logs
//! are counted done run by run.
//!
//! The lane is live work, but it takes the car's lock again right after it lets it go, run after run, for as long as
//! it has logs: so between its holds, and as soon as other work waits for the car as live work does (an input's new
//! data, a full rebuild's copy or switch: [`Engine::lock_live`]), it lets the car go and lets that work in first
//! ([`Engine::let_live_in`]). A backlog (a CAN import's months of logs) never keeps them waiting to its end.
//!
//! What a lane could not finish (a log it panicked on, a log whose car could not be read, windows whose rebuild
//! failed) and what a restart lost of it (the lanes are in memory) comes back to the lane, also while a full rebuild of
//! the car runs, whose switch would otherwise be the first to take it, hours later: a look at the car's logs
//! ([`Engine::lane_look`]) hands it the logs the history in use has no record of and has it rebuild the windows noted
//! left to rebuild, and a rebuild that failed is tried again by the lane a little later.

use crate::pipeline::{NotedBy, join_spans};
use crate::{Engine, Error, Result, lock, records};
use model::CarId;
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Bulk logs a lane takes at once (live logs that come meanwhile go before the next few).
const BULK_RUN: usize = 16;

/// Live logs a lane takes at once (fresh ones first, [`is_fresh`]).
const LIVE_RUN: usize = 64;

/// A live log whose start is this close to the clock is fresh whatever the lane took before ([`is_fresh`]).
const FRESH_WITHIN_MS: u64 = 5 * 60_000;

/// How long a lane waits before it tries again a rebuild of its windows that failed.
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

/// The longest wait before a look at a car is tried again while its failure lasts ([`Engine::reconcile_later`]: the
/// first after [`RETRY_AFTER`], each next one twice as long).
const LOOK_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Times a log may make its lane panic before a look at the car's logs hands it to the lane no more (it waits for a
/// restart or the next full rebuild).
const PANICS_MAX: u32 = 2;

/// A log waiting in its car's lane.
#[derive(Clone)]
struct Told {
    key: String,
    name: String,
    /// When the log began (from its name).
    start: Option<u64>,
    /// Its place in the order the logs came to the lanes ([`Lanes::pushed`]).
    seq: u64,
}

/// Whether a live log that began at `start` is fresh: the car's new log rather than its history uploaded late. It is
/// when it began after (or with) the newest log the lane took of the car (`newest`; none taken yet: every log is), or
/// within [`FRESH_WITHIN_MS`] of `now` (a logger whose clock ran ahead never hides the car's new logs).
fn is_fresh(start: Option<u64>, newest: Option<u64>, now: u64) -> bool {
    let Some(newest) = newest else { return true };
    start.is_some_and(|s| s >= newest || s.saturating_add(FRESH_WITHIN_MS) >= now)
}

#[derive(Default)]
struct Lane {
    /// The live logs waiting, in the order they came: the fresh ones ([`is_fresh`]) are taken first.
    live: VecDeque<Told>,
    bulk: VecDeque<Told>,
    /// The windows noted left to rebuild ([`records::dirty`]) are rebuilt once the lane has no live log waiting, in
    /// turn with runs of bulk ones.
    dirty: bool,
    /// The times running a piece of those windows was given up for live work ([`Engine::lane_dirty`]).
    dirty_gave_up: u32,
}

/// Which of the lane's queues a run of logs came from (and goes back to, given back).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Run {
    /// Fresh live logs ([`is_fresh`]), the newest first.
    Live,
    /// Live logs of a backlog, in the order they came.
    Later,
    Bulk,
}

impl Lane {
    /// Takes the next run of live logs, if any wait: up to [`LIVE_RUN`] of the fresh ones, the newest of them, worked
    /// on newest first (the car's new log goes before its history); or, none fresh, the first [`LIVE_RUN`] of the
    /// backlog in the order they came. `newest` (the newest log taken of the car) moves on to the run's.
    fn take_live(&mut self, newest: &mut Option<u64>, now: u64) -> Option<(Vec<Told>, Run)> {
        if self.live.is_empty() {
            return None;
        }
        let was = *newest;
        let mut fresh: Vec<usize> = (0..self.live.len()).filter(|&i| is_fresh(self.live[i].start, was, now)).collect();
        let (run, kind) = if fresh.is_empty() {
            let n = self.live.len().min(LIVE_RUN);
            (self.live.drain(..n).collect::<Vec<_>>(), Run::Later)
        } else {
            // (the newest fresh ones; of those begun at the same time, the first come)
            fresh.sort_by_key(|&i| std::cmp::Reverse(self.live[i].start));
            fresh.truncate(LIVE_RUN);
            let mut picked: Vec<Option<Told>> = vec![None; fresh.len()];
            let mut at: HashMap<usize, usize> = fresh.iter().enumerate().map(|(k, &i)| (i, k)).collect();
            let mut rest = VecDeque::with_capacity(self.live.len() - fresh.len());
            for (i, t) in self.live.drain(..).enumerate() {
                match at.remove(&i) {
                    Some(k) => picked[k] = Some(t),
                    None => rest.push_back(t),
                }
            }
            self.live = rest;
            (picked.into_iter().flatten().collect(), Run::Live)
        };
        if let Some(m) = run.iter().filter_map(|t| t.start).max() {
            *newest = Some(newest.map_or(m, |n| n.max(m)));
        }
        Some((run, kind))
    }

    /// Whether a fresh live log waits ([`is_fresh`]).
    fn has_fresh(&self, newest: Option<u64>, now: u64) -> bool {
        self.live.iter().any(|t| is_fresh(t.start, newest, now))
    }
}

impl Run {
    fn bulk(self) -> bool {
        self == Run::Bulk
    }
}

/// The cars' lanes ([`crate::Inner::lanes`]): a car is here while its lane's thread runs.
#[derive(Default)]
pub(crate) struct Lanes {
    map: Mutex<HashMap<CarId, Lane>>,
    /// The newest log each car's lane took of its live ones ([`is_fresh`]), kept when the lane's thread goes. Locked
    /// after [`Lanes::map`] when both are.
    newest: Mutex<HashMap<CarId, u64>>,
    /// How many logs were pushed to the lanes: the next one's [`Told::seq`].
    pushed: AtomicU64,
    /// The drives and charges each car's lane made while it worked on a log ahead of one that came before it
    /// ([`Unsettled`]).
    unsettled: Mutex<HashMap<CarId, Unsettled>>,
    /// The logs a lane panicked on, and how many times.
    panicked: Mutex<HashMap<String, u32>>,
    /// The cars whose look is tried again after a failure ([`Engine::reconcile_later`]): one waiting at most, and the
    /// wait of the next one asked for.
    look_retries: Mutex<HashMap<CarId, LookRetry>>,
}

/// The drives and charges a car's lane made out of the order its logs came in, while a log that came before them
/// still waits.
///
/// A drive or charge keeps the id of the piece of it that was there first ([`crate::pipeline::carry_ids`]), so the
/// ids follow the order the logs are worked on in. The lane works on its fresh logs newest first ([`Lane::take_live`])
/// and rebuilds the windows of each hold of the car before the next: where the hold ends (its time is up) before the
/// older logs of the run, a drive across them would get the id of its newest piece, and which piece that is would
/// depend on how fast the logs were worked on. So a row a hold makes while a log that came before one it worked on
/// still waits is noted with the last come of the hold's logs, and the windows a later hold of the lane rebuilds keep
/// no id of a row made by a log that came after its own first log where they move the row's start: the ids come out as
/// the logs worked on in the order they came give them (crates/engine/tests/tesla_input.rs,
/// `logs_worked_newest_first_*`). A row is no longer noted once no log that came before its own waits.
#[derive(Debug, Default)]
struct Unsettled {
    /// The lane's hold whose windows are rebuilt now.
    hold: Option<HoldLogs>,
    /// The drives and charges made ahead, by id: the last come of the logs of the hold that made them.
    drives: HashMap<u64, u64>,
    charges: HashMap<u64, u64>,
}

/// The logs of a lane's hold ([`Unsettled::hold`]), by the order they came in ([`Told::seq`]).
#[derive(Debug, Clone, Copy)]
struct HoldLogs {
    first: u64,
    last: u64,
    /// A live log that came before the last waits still.
    ahead: bool,
}

/// Takes a hold's logs off the car's [`Unsettled`] once its windows are rebuilt (or their rebuild panicked).
struct HoldIdsDone<'a> {
    e: &'a Engine,
    car: CarId,
    /// The first come of the live logs waiting ([`Engine::lane_first_waiting`]).
    waiting: Option<u64>,
}

impl Drop for HoldIdsDone<'_> {
    fn drop(&mut self) {
        self.e.lane_hold_ids(self.car, None, self.waiting);
    }
}

/// What a window rebuilt now by the car's lane does with its unsettled ids ([`Unsettled`]).
#[derive(Debug, Default)]
pub(crate) struct IdsAhead {
    /// The drive and charge ids no row keeps where it moves their start: made by a log that came after the hold's
    /// first.
    pub(crate) drives: HashSet<u64>,
    pub(crate) charges: HashSet<u64>,
    /// The rows made now are noted under this (a log that came before it waits).
    pub(crate) made_by: Option<u64>,
}

/// A car's look tried again after a failure ([`Lanes::look_retries`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LookRetry {
    /// One waits now.
    waiting: bool,
    /// How long the next one asked for waits.
    after: std::time::Duration,
}

impl Lanes {
    /// A look at `car` tried again is asked for: how long it waits, or `None` when one waits already (it does the
    /// same). Each one asked for while the failure lasts waits twice as long as the last, at most [`LOOK_RETRY_MAX`].
    fn look_retry_ask(&self, car: CarId) -> Option<std::time::Duration> {
        let mut m = lock(&self.look_retries);
        let r = m.entry(car).or_insert(LookRetry { waiting: false, after: RETRY_AFTER });
        if r.waiting {
            return None;
        }
        r.waiting = true;
        let wait = r.after;
        r.after = r.after.saturating_mul(2).min(LOOK_RETRY_MAX);
        Some(wait)
    }

    /// The look at `car` that waited is under way: the next failure may ask for another.
    fn look_retry_went(&self, car: CarId) {
        if let Some(r) = lock(&self.look_retries).get_mut(&car) {
            r.waiting = false;
        }
    }

    /// A look at `car` went through: the next failure waits [`RETRY_AFTER`] again (one waiting still does its look).
    fn look_retry_done(&self, car: CarId) {
        let mut m = lock(&self.look_retries);
        match m.get(&car).map(|r| r.waiting) {
            Some(true) => {
                if let Some(r) = m.get_mut(&car) {
                    r.after = RETRY_AFTER;
                }
            }
            Some(false) => {
                m.remove(&car);
            }
            None => {}
        }
    }

    /// Whether a look at `car` tried again waits, and how long the next one asked for would wait (tests).
    pub(crate) fn look_retry_of(&self, car: CarId) -> Option<(bool, std::time::Duration)> {
        lock(&self.look_retries).get(&car).map(|r| (r.waiting, r.after))
    }
}

impl Engine {
    /// A log told for `car` (its key the car's): queued in the car's lane, behind the car's live logs when `bulk`, and
    /// the lane's thread started unless one runs. The log was counted as work sent ([`Engine::queued`]); the lane
    /// counts it done.
    pub(crate) fn lane_push(&self, car: CarId, key: String, name: String, bulk: bool) {
        if let Some(order) = lock(&self.inner.lane_order).as_mut() {
            order.push(name.clone());
        }
        self.inner.counters.queued.fetch_add(1, Ordering::Relaxed);
        self.lane_with(car, |lane| {
            let start = records::name_start_ms(&name);
            let seq = self.inner.lanes.pushed.fetch_add(1, Ordering::SeqCst);
            let told = Told { key, name, start, seq };
            if bulk {
                lane.bulk.push_back(told);
            } else {
                lane.live.push_back(told);
            }
        });
    }

    /// Changes the car's lane with `f`, and starts its thread unless one runs.
    fn lane_with(&self, car: CarId, f: impl FnOnce(&mut Lane)) {
        let start = {
            let mut m = lock(&self.inner.lanes.map);
            let start = !m.contains_key(&car);
            f(m.entry(car).or_default());
            start
        };
        if !start {
            return;
        }
        // (the lane writes the data folder by itself: none starts once the engine is stopping, and a stop waits for
        // one under way, [`Engine::stop_writers`])
        let Some(writer) = self.writer() else {
            self.lane_let_go(car);
            return;
        };
        let e = self.clone();
        // the engine stopping ends the lane before its next log, and stops a decoding of a stored log under way
        let run = move || {
            crate::query::decoding::with_cancel(e.inner.stopping.clone(), || e.lane_run(car));
        };
        match self.handle() {
            Ok(rt) => Engine::background(&rt, "engine-lane", writer, run),
            // (no runtime: the engine is not started; worked on here, the writer held meanwhile)
            Err(_) => {
                let _writer = writer;
                run();
            }
        }
    }

    /// The engine is stopping: the car's lane, and the logs waiting in it, are let go (counted done) and its thread,
    /// if one runs, ends. Those logs are in the store and the judge's book with no record in the car's history yet
    /// (a log is recorded only once worked on to its end), and the windows noted left to rebuild stay noted: the next
    /// start's look at every car ([`Engine::reconcile`], [`Engine::lane_look`]) hands them all to the lane again.
    fn lane_let_go(&self, car: CarId) {
        let Some(lane) = lock(&self.inner.lanes.map).remove(&car) else { return };
        let logs = (lane.live.len() + lane.bulk.len()) as u64;
        self.inner.counters.queued.fetch_sub(logs, Ordering::Relaxed);
        self.inner.outstanding.fetch_sub(logs + u64::from(lane.dirty), Ordering::SeqCst);
    }

    /// Has the car's lane rebuild the windows noted left to rebuild, once it has no live log waiting (in turn with a
    /// CAN import's runs of bulk logs, never behind all of them); counted as work sent
    /// until it is done (once however many times it is asked for before).
    pub(crate) fn lane_dirty_soon(&self, car: CarId) {
        self.lane_with(car, |lane| {
            if !lane.dirty {
                lane.dirty = true;
                self.inner.outstanding.fetch_add(1, Ordering::SeqCst);
            }
        });
    }

    /// [`Engine::lane_dirty_soon`] after [`RETRY_AFTER`]: a rebuild of the car's windows that failed, tried again.
    fn lane_retry_later(&self, car: CarId) {
        let Ok(rt) = self.handle() else { return };
        let e = self.clone();
        // (counted meanwhile, as the work it is)
        self.inner.outstanding.fetch_add(1, Ordering::SeqCst);
        // (it waits, then asks the lane for the rebuild, which takes its own writer: it writes nothing itself)
        Engine::background_no_writes(&rt, "engine-lane-retry", move || {
            std::thread::sleep(RETRY_AFTER);
            e.lane_dirty_soon(car);
            e.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
        });
    }

    /// A look at the car after a failure that left work on it ([`Engine::reconcile`]), a little later: a CAN key's
    /// taking out from the car stopped part way by an error ([`Engine::finish_dropped_keys`] carries it on). One per
    /// car waits at most, however many failures ask for it (each look that fails asks again: one chain of looks per
    /// car, never one more per failure); the first [`RETRY_AFTER`] from now, each next one, while the failure lasts,
    /// twice as long as the last, at most [`LOOK_RETRY_MAX`]; a look that goes through starts again from
    /// [`RETRY_AFTER`]. Not once the server is stopping (the next start's look does it): the wait ends then.
    pub(crate) fn reconcile_later(&self, car: CarId) {
        let Ok(rt) = self.handle() else { return };
        let Some(wait) = self.inner.lanes.look_retry_ask(car) else { return };
        let e = self.clone();
        // (counted meanwhile, as the work it is)
        self.inner.outstanding.fetch_add(1, Ordering::SeqCst);
        // (it waits, then sends a look at the car, which takes its own writer: it writes nothing itself)
        Engine::background_no_writes(&rt, "engine-look-retry", move || {
            let end = std::time::Instant::now() + wait;
            while !e.is_stopping() {
                let left = end.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                std::thread::sleep(left.min(std::time::Duration::from_millis(100)));
            }
            e.inner.lanes.look_retry_went(car);
            if !e.is_stopping() {
                e.reconcile(Some(car));
            }
            e.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
        });
    }

    /// A look at the car carried on the CAN keys taken from it ([`Engine::finish_dropped_keys`]): a failure after it
    /// asks for a look [`RETRY_AFTER`] later again ([`Engine::reconcile_later`]).
    pub(crate) fn look_retry_ok(&self, car: CarId) {
        self.inner.lanes.look_retry_done(car);
    }

    /// A look at the car's logs while a full rebuild of it runs ([`Engine::reconcile_car`] leaves the rest of its look
    /// to the switch): the logs of the car's keys the judge holds (not waiting for their sidecar) that the history in
    /// use has no record of go to the car's lane, behind its live logs, and the lane rebuilds the windows noted left
    /// to rebuild. What a restart lost of the lanes, a log the lane panicked on, one whose car could not be read and
    /// windows whose rebuild failed are in the history in use then, not only after the switch. Logs whose record is
    /// stale are left to the full rebuild, which makes them again. CAN keys taken from the car that a restart or an
    /// error stopped part way are carried on first ([`Engine::finish_dropped_keys`], the car's lock taken as live work
    /// takes it): their entries and samples taken out now, and the windows that notes left to the lane, so the keys'
    /// drives, charges and positions are not shown until the switch (another owner's car's, maybe). A failure there is
    /// tried again a little later ([`Engine::reconcile_later`]); the rest of the look goes on.
    pub(crate) fn lane_look(&self, car: CarId) -> Result<()> {
        let db = &self.inner.db;
        match self.finish_dropped_keys(car, true) {
            Ok(()) => self.look_retry_ok(car),
            Err(err) => {
                self.failed(&err);
                self.reconcile_later(car);
            }
        }
        let Some(c) = db.car(car)? else { return Ok(()) };
        // (those waiting in the lane now are not handed to it twice)
        let waiting: HashSet<String> = lock(&self.inner.lanes.map)
            .get(&car)
            .map(|l| l.live.iter().chain(l.bulk.iter()).map(|t| t.name.clone()).collect())
            .unwrap_or_default();
        let mut todo: Vec<(u64, String, String)> = Vec::new();
        for key in &c.vehicle_keys {
            let book = self.inner.judge.book_here(key);
            for (name, r) in book.logs {
                if r.status == ingest::judge::Status::Waiting || waiting.contains(&name) {
                    continue;
                }
                let Some(start) = records::name_start_ms(&name) else { continue };
                todo.push((start, key.clone(), name));
            }
        }
        todo.sort();
        let mut day: Option<(u32, std::sync::Arc<records::DayRec>)> = None;
        let mut handed = 0;
        for (start, key, name) in todo {
            let d = records::day_of(start);
            if day.as_ref().is_none_or(|(x, _)| *x != d) {
                day = Some((d, records::day_shared(db, car, d)?));
            }
            if day.as_ref().is_some_and(|(_, rec)| rec.logs.contains_key(&name)) {
                continue;
            }
            if lock(&self.inner.lanes.panicked).get(&name).is_some_and(|&n| n >= PANICS_MAX) {
                continue;
            }
            // (counted as work sent, as a log told is)
            self.inner.outstanding.fetch_add(1, Ordering::SeqCst);
            self.lane_push(car, key, name, true);
            handed += 1;
        }
        if handed > 0 {
            tracing::info!("car {car}: {handed} logs not in its history yet, to its lane while its full rebuild runs");
        }
        if !records::dirty(db, car)?.is_empty() {
            self.lane_dirty_soon(car);
        }
        Ok(())
    }

    /// The lane's thread: takes the car's waiting logs (live first) until none is left, the windows noted left to
    /// rebuild when asked to (after the live logs, in turn with the bulk ones), then goes.
    fn lane_run(&self, car: CarId) {
        let _working = crate::WorkingGuard::named(self, "the car's new logs".into(), Some(car));
        // (the last run rebuilt noted windows: a run of bulk logs, when some wait, goes before the next)
        let mut after_dirty = false;
        loop {
            // (the engine stopping: the logs left, given back to the lane, are the next start's)
            if self.is_stopping() {
                self.lane_let_go(car);
                return;
            }
            let (batch, run) = {
                let mut m = lock(&self.inner.lanes.map);
                let Some(lane) = m.get_mut(&car) else { return };
                // Live logs first, a run at a time, the fresh ones before the rest of a backlog; then the noted
                // windows and a CAN import's bulk logs in turn, so windows a taken key's logs were in (its drives and
                // positions shown until they are rebuilt) never wait for a backlog's end, nor the backlog for theirs.
                let dirty_now = lane.dirty && !(after_dirty && !lane.bulk.is_empty());
                let live = {
                    let mut newest = lock(&self.inner.lanes.newest);
                    let mut n = newest.get(&car).copied();
                    let live = lane.take_live(&mut n, crate::now_ms());
                    if let Some(n) = n {
                        newest.insert(car, n);
                    }
                    live
                };
                if let Some(live) = live {
                    after_dirty = false;
                    live
                } else if dirty_now {
                    lane.dirty = false;
                    after_dirty = true;
                    (Vec::new(), Run::Live)
                } else if !lane.bulk.is_empty() {
                    after_dirty = false;
                    let n = lane.bulk.len().min(BULK_RUN);
                    (lane.bulk.drain(..n).collect(), Run::Bulk)
                } else {
                    // (gone while the map is held: a log pushed after this starts a new thread)
                    m.remove(&car);
                    return;
                }
            };
            if batch.is_empty() {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.lane_dirty(car)));
                match r {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        self.failed(&err);
                        self.lane_retry_later(car);
                    }
                    Err(_) => {
                        self.failed(&Error::Other(format!("car {car}: its lane's rebuild of its windows panicked")))
                    }
                }
                self.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
                continue;
            }
            let started = Cell::new(0);
            let r =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.lane_batch(car, &batch, run, &started)));
            let mut batch = batch;
            match r {
                // (the logs it gave back to the lane still counted: worked on in a later run)
                Ok(Ok(took)) => batch.truncate(took),
                Ok(Err(err)) => self.failed(&err),
                Err(_) => {
                    self.failed(&Error::Other(format!("car {car}: its lane of new logs panicked")));
                    // the logs of the run not begun yet, back at the head of the lane, still counted; the one it
                    // panicked on, and the windows of those done before it, left for a look at the car's logs, which
                    // hands that one to the lane again (a log it panicked on [`PANICS_MAX`] times no more)
                    let at = started.get().min(batch.len());
                    if let Some(t) = at.checked_sub(1).and_then(|i| batch.get(i)) {
                        *lock(&self.inner.lanes.panicked).entry(t.name.clone()).or_default() += 1;
                    }
                    let rest = batch.split_off(at);
                    self.lane_unshift(car, rest, run);
                    self.send(crate::Work::Reconcile { car: Some(car) });
                }
            }
            let n = batch.len() as u64;
            self.inner.counters.queued.fetch_sub(n, Ordering::Relaxed);
            self.inner.outstanding.fetch_sub(n, Ordering::SeqCst);
        }
    }

    /// Rebuilds the windows noted for the car left to rebuild ([`records::dirty`]) as [`Engine::rebuild_noted`] does,
    /// a piece at a time (a long window in slices that end at settled points), as the car's lane
    /// ([`crate::pipeline::NotedBy::Lane`]): the car's lock taken as live work, for about [`crate::LOCK_BUDGET`] (from
    /// once a long window is planned, a stretch at a time, the car let go between them), also while a full rebuild of
    /// the car runs: its logs are in the history in use as they come, and their windows too.
    /// What is left then is asked for again ([`Engine::lane_dirty_soon`]): the lane takes the car's logs that came
    /// meanwhile first, so a backlog of windows never keeps a new log waiting longer than that. Also once other work
    /// waits for the car as live work does: the car is let go after the piece under way, and that work has it before
    /// the next hold ([`Engine::let_live_in`]).
    ///
    /// A piece is given up unwritten, its windows still noted and asked for again, as soon as a full rebuild's copy or
    /// switch waits for the car ([`Engine::full_waits_for_car`]: not merely while the full rebuild makes the car, hours
    /// of decoding, or a taken key's drives and positions would stay until its switch), or live work does (an input's
    /// new data, a log come to the lane): what waits goes in, then the piece is begun again. A piece given up so for
    /// live work [`crate::pipeline::NOTED_LIVE_TRIES`] times running (counted in the lane, across its turns) is built
    /// to its end the next time (else a car whose logs come faster than the piece would never have it done); for a
    /// full rebuild's wait always (its switch makes the car again).
    fn lane_dirty(&self, car: CarId) -> Result<()> {
        let _hot = crate::hot::Keep::new(self, car);
        self.rebuild_noted_by(car, crate::pipeline::Noted::Logs, NotedBy::Lane)?;
        if !records::dirty(&self.inner.db, car)?.is_empty() {
            self.lane_dirty_soon(car);
        }
        Ok(())
    }

    /// Puts `logs` back at the head of the car's lane queue they came from (`run`), in their order (its thread runs:
    /// the car is in the map).
    fn lane_unshift(&self, car: CarId, logs: Vec<Told>, run: Run) {
        let mut m = lock(&self.inner.lanes.map);
        let lane = m.entry(car).or_default();
        let q = match run {
            Run::Live | Run::Later => &mut lane.live,
            Run::Bulk => &mut lane.bulk,
        };
        for t in logs.into_iter().rev() {
            q.push_front(t);
        }
    }

    /// Works on a run of the car's logs: as many as fit in [`crate::LOCK_BUDGET`] per hold of the car's lock, then the
    /// windows they change, once. The hold ends sooner once other work waits for the car as live work does, and before
    /// each hold that work has the car first ([`Engine::let_live_in`]): the lane never keeps a full rebuild's switch or
    /// an input's new data waiting for its backlog. A run of bulk logs gives the rest back to the head of the lane
    /// between two holds once a live log waits in it, so that goes first, as a run of live logs does once a fresh one
    /// waits ([`is_fresh`]): a new log waits for one hold at most. A log whose key moved to another car
    /// meanwhile goes to that car's lane. `started`: how many of the run's logs it began on (the rest go back to the
    /// lane should it panic). How many of the run's logs it took: the rest are back in the lane, still counted.
    fn lane_batch(&self, car: CarId, batch: &[Told], run: Run, started: &Cell<usize>) -> Result<usize> {
        let db = &self.inner.db;
        let bulk = run.bulk();
        let l = self.car_lock(car);
        let mut i = 0;
        // (a log whose car could not be read: left for a look at the car's logs, once the run is done)
        let mut look = false;
        // (windows noted and not rebuilt, a log's work or their rebuild failing: the lane tries them again later)
        let mut retry = false;
        while i < batch.len() {
            // (tests: no more bulk logs let through for now; waited for with the car let go)
            while bulk && self.inner.lane_bulk_permits.load(Ordering::SeqCst) == 0 && !self.is_stopping() {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            // (a live log came meanwhile: before the rest of these bulk ones; a fresh one: before the rest of these;
            // the engine stopping: the rest given back, for the next start)
            let yields = match run {
                Run::Bulk => self.lane_has_live(car),
                Run::Live | Run::Later => self.lane_has_fresh(car),
            };
            if self.is_stopping() || (i > 0 && yields) {
                self.lane_unshift(car, batch[i..].to_vec(), run);
                break;
            }
            // (what waits for the car as live work does, in first: the lane takes the lock again at once otherwise)
            self.let_live_in(car);
            // (counted as live work waiting: a long job of the car lets it in between its steps)
            let held = self.lock_live(car, &l);
            let _by = self.held_by(car, if bulk { "a CAN import's logs" } else { "its new logs" });
            let _hot = crate::hot::Keep::new(self, car);
            // (the car's last activity from its samples' writes: one commit of the fleet per hold)
            let bumps = db.hold_bumps(car);
            let since = std::time::Instant::now();
            let mut spans = Vec::new();
            // (the first and the last come of the logs this hold worked on)
            let mut hold_seq: Option<(u64, u64)> = None;
            while let Some(t) = batch.get(i) {
                // (the engine stopping: no further log begun, the one under way worked on to its end; one not begun has
                // no record in the car's history, and the next start's look hands it to the lane again)
                if self.is_stopping() {
                    break;
                }
                // (tests: a bulk log not let through yet: the car let go while the lane waits for it)
                if bulk && !self.lane_bulk_permit() {
                    break;
                }
                i += 1;
                started.set(i);
                match db.car_for_key(&t.key) {
                    Ok(Some(c)) if c == car => {}
                    // (an admin gave the key to another car meanwhile: that car's lane works on it, counted again)
                    Ok(Some(c)) => {
                        self.inner.outstanding.fetch_add(1, Ordering::SeqCst);
                        self.lane_push(c, t.key.clone(), t.name.clone(), bulk);
                        continue;
                    }
                    Ok(None) => {
                        self.take_told(&t.key, &t.name);
                        continue;
                    }
                    Err(err) => {
                        self.failed(&err.into());
                        self.take_told(&t.key, &t.name);
                        look = true;
                        continue;
                    }
                }
                self.take_told(&t.key, &t.name);
                // (tests: a log whose decoding panics, once)
                let panic_here = {
                    let mut p = lock(&self.inner.lane_panic_on);
                    p.as_deref() == Some(t.name.as_str()) && p.take().is_some()
                };
                if panic_here {
                    #[allow(clippy::panic)]
                    {
                        panic!("a test's panic on the log {}", t.name);
                    }
                }
                // (the live fast path's reading of the log, when it made one: not decoded again)
                let read = self.inner.live.take_reading(&t.name);
                hold_seq = Some(hold_seq.map_or((t.seq, t.seq), |(a, b)| (a.min(t.seq), b.max(t.seq))));
                match self.log_read_noted(car, &t.key, &t.name, false, false, read) {
                    Ok(Some(s)) => spans.push(s),
                    Ok(None) => {}
                    Err(err) => {
                        self.failed(&err);
                        retry = true;
                    }
                }
                // (tests: a decoding that takes a while, the car held)
                let pause = self.inner.lane_log_pause_ms.load(Ordering::SeqCst);
                if pause > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(pause));
                }
                if since.elapsed() >= crate::LOCK_BUDGET || self.live_waiting(car) {
                    break;
                }
            }
            // (the engine stopping: their windows stay noted left to rebuild, the next start's look rebuilds them)
            if !spans.is_empty() && !self.is_stopping() {
                // (the ids of rows made out of the order the logs came in, [`Unsettled`]: the hold's logs told for the
                // rebuild, and taken off after it, a panic in it too)
                let _ids = match (bulk, hold_seq) {
                    (false, Some((first, last))) => {
                        let waiting = self.lane_first_waiting(car, &batch[i..]);
                        let ahead = waiting.is_some_and(|w| w < last);
                        self.lane_hold_ids(car, Some(HoldLogs { first, last, ahead }), waiting);
                        Some(HoldIdsDone { e: self, car, waiting })
                    }
                    _ => None,
                };
                if let Err(err) = self.lane_rebuild(car, &spans) {
                    // (their windows stay noted dirty: the lane rebuilds them a little later)
                    self.failed(&err);
                    retry = true;
                }
            }
            if let Err(err) = bumps.write() {
                self.failed(&err.into());
            }
            drop(bumps);
            drop(held);
        }
        if look {
            self.send(crate::Work::Reconcile { car: Some(car) });
        }
        if retry {
            self.lane_retry_later(car);
        }
        Ok(i)
    }

    /// Takes the leave for one more bulk log ([`Engine::lane_bulk_permits_for_tests`]): false when none is left.
    fn lane_bulk_permit(&self) -> bool {
        let permits = &self.inner.lane_bulk_permits;
        let mut n = permits.load(Ordering::SeqCst);
        loop {
            match n {
                u64::MAX => return true,
                0 => return false,
                _ => match permits.compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(_) => return true,
                    Err(now) => n = now,
                },
            }
        }
    }

    /// Whether live logs wait in the car's lane (a backlog's too).
    pub(crate) fn lane_has_live(&self, car: CarId) -> bool {
        lock(&self.inner.lanes.map).get(&car).is_some_and(|l| !l.live.is_empty())
    }

    /// Whether a fresh live log ([`is_fresh`]) waits in the car's lane.
    fn lane_has_fresh(&self, car: CarId) -> bool {
        let m = lock(&self.inner.lanes.map);
        let Some(lane) = m.get(&car).filter(|l| !l.live.is_empty()) else { return false };
        let newest = lock(&self.inner.lanes.newest).get(&car).copied();
        lane.has_fresh(newest, crate::now_ms())
    }

    /// The first come ([`Told::seq`]) of the live logs waiting for the car's lane: the rest of its run (`rest`) and
    /// those in the lane.
    fn lane_first_waiting(&self, car: CarId, rest: &[Told]) -> Option<u64> {
        let m = lock(&self.inner.lanes.map);
        let lane = m.get(&car).map(|l| l.live.iter()).into_iter().flatten();
        rest.iter().chain(lane).map(|t| t.seq).min()
    }

    /// The car's lane is about to rebuild the windows of a hold that worked on `hold`, or (`None`) rebuilt them
    /// ([`Unsettled`]); `waiting`: the first come of the live logs that wait ([`Engine::lane_first_waiting`]). A row
    /// no log that came before its own waits for is no longer noted.
    fn lane_hold_ids(&self, car: CarId, hold: Option<HoldLogs>, waiting: Option<u64>) {
        let mut m = lock(&self.inner.lanes.unsettled);
        match hold {
            Some(h) if h.ahead => m.entry(car).or_default().hold = Some(h),
            Some(h) => {
                if let Some(u) = m.get_mut(&car) {
                    u.hold = Some(h);
                }
            }
            None => {
                let Some(u) = m.get_mut(&car) else { return };
                u.hold = None;
                let keep = |made: &u64| waiting.is_some_and(|w| w < *made);
                u.drives.retain(|_, made| keep(made));
                u.charges.retain(|_, made| keep(made));
                if u.drives.is_empty() && u.charges.is_empty() {
                    m.remove(&car);
                }
            }
        }
    }

    /// What the windows the car's lane rebuilds now do with the ids it made out of the order its logs came in
    /// ([`Unsettled`]): `None` where it rebuilds none (or none of those is noted and its hold worked on none ahead).
    pub(crate) fn ids_ahead(&self, car: CarId) -> Option<IdsAhead> {
        let m = lock(&self.inner.lanes.unsettled);
        let u = m.get(&car)?;
        let h = u.hold?;
        let after =
            |ids: &HashMap<u64, u64>| ids.iter().filter(|(_, made)| **made > h.first).map(|(id, _)| *id).collect();
        Some(IdsAhead { drives: after(&u.drives), charges: after(&u.charges), made_by: h.ahead.then_some(h.last) })
    }

    /// Notes the drives and charges a window of the car's lane made while a log that came before `made_by` (the last
    /// come of its hold's logs) waits ([`Unsettled`]).
    pub(crate) fn ids_made_ahead(&self, car: CarId, made_by: u64, drives: &[u64], charges: &[u64]) {
        if drives.is_empty() && charges.is_empty() {
            return;
        }
        let mut m = lock(&self.inner.lanes.unsettled);
        let u = m.entry(car).or_default();
        u.drives.extend(drives.iter().map(|id| (*id, made_by)));
        u.charges.extend(charges.iter().map(|id| (*id, made_by)));
    }

    /// The times running a piece of the windows the car's lane rebuilds was given up for live work.
    pub(crate) fn lane_gave_up(&self, car: CarId) -> u32 {
        lock(&self.inner.lanes.map).get(&car).map_or(0, |l| l.dirty_gave_up)
    }

    /// Sets [`Engine::lane_gave_up`] (the lane's thread runs: the car is in the map).
    pub(crate) fn set_lane_gave_up(&self, car: CarId, n: u32) {
        if let Some(lane) = lock(&self.inner.lanes.map).get_mut(&car) {
            lane.dirty_gave_up = n;
        }
    }

    /// The windows the lane's logs (`spans`, as each noted it dirty) change, rebuilt once, joined where they meet;
    /// then the logs' notes crossed off. A window longer than a slice ([`Engine::rebuild_span_if_short`]) keeps its
    /// logs' notes: the lane's next turns build it in slices, its new logs and the car's live work let in between
    /// them, never held up for all of it under this hold.
    fn lane_rebuild(&self, car: CarId, spans: &[(u64, u64)]) -> Result<()> {
        let db = &self.inner.db;
        let mut meta = records::meta(db, car)?;
        let mut long = Vec::new();
        for (a, b) in join_spans(spans.to_vec()) {
            if !self.rebuild_span_if_short(car, &mut meta, a, b)?.1 {
                long.push((a, b));
            }
        }
        let mut dirty = records::dirty(db, car)?;
        for s in spans {
            if long.iter().any(|&(a, b)| a <= s.0 && s.1 <= b) {
                continue;
            }
            if let Some(i) = dirty.iter().position(|d| d == s) {
                dirty.remove(i);
            }
        }
        records::put_dirty(db, car, &dirty)?;
        if !long.is_empty() {
            tracing::info!("car {car}: {} long window(s) of its new logs left to its lane's slices", long.len());
            self.lane_dirty_soon(car);
        }
        Ok(())
    }

    /// Keeps the names of the logs handed to the cars' lanes, in order, from now on (`true`), or stops (tests).
    #[doc(hidden)]
    pub fn lane_order_keep_for_tests(&self, keep: bool) {
        *lock(&self.inner.lane_order) = keep.then(Vec::new);
    }

    /// The names of the logs handed to the cars' lanes since [`Engine::lane_order_keep_for_tests`], in order.
    #[doc(hidden)]
    pub fn lane_order_for_tests(&self) -> Vec<String> {
        lock(&self.inner.lane_order).clone().unwrap_or_default()
    }

    /// Makes the lane panic on the log named `name`, the first time it works on it (tests).
    #[doc(hidden)]
    pub fn lane_panic_on_for_tests(&self, name: Option<String>) {
        *lock(&self.inner.lane_panic_on) = name;
    }

    /// Whether the car's lane has logs waiting or under way (tests).
    #[doc(hidden)]
    pub fn lane_busy_for_tests(&self, car: CarId) -> bool {
        lock(&self.inner.lanes.map).contains_key(&car)
    }
}

#[cfg(test)]
mod tests {
    use super::{FRESH_WITHIN_MS, LIVE_RUN, LOOK_RETRY_MAX, Lane, Lanes, RETRY_AFTER, Run, Told};
    use std::time::Duration;

    fn told(start: u64) -> Told {
        Told { key: "k".into(), name: format!("log{start}"), start: Some(start), seq: start }
    }

    fn starts(run: &[Told]) -> Vec<u64> {
        run.iter().filter_map(|t| t.start).collect()
    }

    /// A backlog streaming in, the car's new log in the middle of it: whatever waits, the new log is in the next run,
    /// alone before the backlog, and the backlog left goes in the order it came once nothing fresh waits.
    #[test]
    fn a_new_log_goes_first_in_the_next_run_whatever_backlog_streams_in() {
        let now = 1_000_000_000_000;
        let old = now - 86_400_000;
        let mut lane = Lane::default();
        let mut newest = None;
        // the lane's first take: the history so far (200 minutes), the newest of it first
        lane.live.extend((0..200).map(|i| told(old + i * 60_000)));
        let (run, kind) = lane.take_live(&mut newest, now).unwrap();
        assert_eq!(kind, Run::Live);
        assert_eq!(run.len(), LIVE_RUN);
        assert_eq!(starts(&run)[0], old + 199 * 60_000);
        assert_eq!(newest, Some(old + 199 * 60_000));
        // more history streams in (older than what was taken), the car's new log among it, then more history
        lane.live.extend((0..100).map(|i| told(old - 1_000_000 + i)));
        let new_at = old + 300 * 60_000;
        lane.live.push_back(told(new_at));
        lane.live.extend((0..100).map(|i| told(old - 500_000 + i)));
        assert!(lane.has_fresh(newest, now), "the new log is fresh");
        let (run, kind) = lane.take_live(&mut newest, now).unwrap();
        assert_eq!(kind, Run::Live);
        assert_eq!(starts(&run), vec![new_at], "the new log alone, before all the backlog");
        assert!(!lane.has_fresh(newest, now), "the backlog is not fresh");
        // then the backlog in the order it came
        let (run, kind) = lane.take_live(&mut newest, now).unwrap();
        assert_eq!(kind, Run::Later);
        assert_eq!(starts(&run), (0..LIVE_RUN as u64).map(|i| old + i * 60_000).collect::<Vec<_>>());
        // a log from the last few minutes is fresh even when the lane took a newer one (a clock ahead)
        newest = Some(now + 3_600_000);
        lane.live.push_back(told(now - FRESH_WITHIN_MS / 2));
        let (run, kind) = lane.take_live(&mut newest, now).unwrap();
        assert_eq!(kind, Run::Live);
        assert_eq!(starts(&run), vec![now - FRESH_WITHIN_MS / 2]);
    }

    /// One look per car waits at most however many failures ask for it; each next one, while the failure lasts, waits
    /// twice as long, at most [`LOOK_RETRY_MAX`]; one that goes through starts again from [`RETRY_AFTER`].
    #[test]
    fn a_car_has_one_look_tried_again_waiting_and_each_waits_twice_as_long() {
        let l = Lanes::default();
        assert_eq!(l.look_retry_ask(7), Some(RETRY_AFTER));
        for _ in 0..5 {
            assert_eq!(l.look_retry_ask(7), None, "a second look waits beside the first");
        }
        // (another car's own)
        assert_eq!(l.look_retry_ask(8), Some(RETRY_AFTER));
        let mut want = RETRY_AFTER;
        for _ in 0..12 {
            l.look_retry_went(7);
            want = (want * 2).min(LOOK_RETRY_MAX);
            assert_eq!(l.look_retry_ask(7), Some(want));
            assert_eq!(l.look_retry_ask(7), None);
        }
        assert_eq!(want, LOOK_RETRY_MAX);
        assert_eq!(LOOK_RETRY_MAX, Duration::from_secs(300));
        // a look that goes through while one waits: that one still goes, the next failure waits RETRY_AFTER again
        l.look_retry_done(7);
        assert_eq!(l.look_retry_of(7), Some((true, RETRY_AFTER)));
        assert_eq!(l.look_retry_ask(7), None);
        l.look_retry_went(7);
        l.look_retry_done(7);
        assert_eq!(l.look_retry_of(7), None);
        assert_eq!(l.look_retry_ask(7), Some(RETRY_AFTER));
        assert_eq!(l.look_retry_of(8), Some((true, RETRY_AFTER * 2)));
    }
}
