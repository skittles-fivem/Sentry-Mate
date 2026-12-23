//! Each car's lane of new logs: the logs the judge tells of, worked on in the order they came, one car at a time and
//! never behind another car's work.
//!
//! A log of a car the fleet knows goes to its car's lane ([`Engine::lane_push`]), not to the shared workers
//! ([`crate::Options::workers`]): a lane holds no worker's place, so a car whose lock a long job holds keeps only its
//! own logs waiting, and every other car's go on. One thread per car with logs waiting drains them: once it has the
//! car's lock (taken as live work: a long job of the car steps aside for it, [`crate::CarHold::should_yield`]) it
//! works on all the car's queued logs it can within [`crate::LOCK_BUDGET`], in the order they came, then rebuilds
//! the windows they change once ([`Engine::rebuild_spans`], joined where they meet) and the pages hear of it
//! (`Event::Rows`). A log the live fast path read is not decoded again ([`crate::live::Live::take_reading`]).
//!
//! The lanes take turns: a run of a lane (a run of its logs, or of its noted windows) holds one of a few places
//! ([`LaneSlots`]: [`crate::Options::lane_runs`], half the machine's cores by default, while the fast path merges or
//! sends a Now; up to the cores while it does not) while it goes, the others waiting first come, first served, with
//! their logs still in their lanes and nothing of their cars held (a stop meanwhile lets them go as below: the next
//! start hands them to the lanes again). A lane with nothing left goes without waiting its turn. And before it waits
//! for its place, a lane lets its car's live merge or send under way go first ([`Engine::lane_lets_live_go_first`], up
//! to [`LIVE_FIRST_MAX`]), and waits for long work holding its car to let it go, as live work
//! ([`Engine::lane_waits_out_long_work`]); once it has its place, and between its holds of the car, it lets a send of
//! the car's Now under way end first ([`Engine::lane_yields_to_send`], up to [`LIVE_YIELD_MAX`]), and a hold ends
//! early once one begins. With every car's log coming at the top of each minute, the lanes so never all hold their
//! cars' stores at once while the cars' live sends wait on them. A place is not held idle while the lane waits for
//! these before its run; within a run it may be, for a send of the car under way (at most [`LIVE_YIELD_MAX`] each
//! time), for long work that took the car again, and while a send's own slow read of the car's store holds it.
//! `/system/health`'s `engine.lanes` shows the places in use and the waits.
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
//! left to rebuild, and a rebuild that failed is tried again by the lane a little later. A start first hands every
//! car's lane the new logs a stop took out of it ([`Engine::lane_hand_fresh`]: begun in the last few minutes, no
//! record yet), at once and with no car's lock, and only then looks at the cars one at a time: a car's new log never
//! waits minutes for the look to come to its car.

use crate::pipeline::{NotedBy, join_spans};
use crate::{Engine, Error, Result, lock, records};
use model::CarId;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::Ordering;

/// Bulk logs a lane takes at once (live logs that come meanwhile go before the next few).
const BULK_RUN: usize = 16;

/// Live logs a lane takes at once (fresh ones first, [`is_fresh`]).
const LIVE_RUN: usize = 64;

/// A live log whose start is this close to the clock is fresh whatever the lane took before ([`is_fresh`]).
const FRESH_WITHIN_MS: u64 = 5 * 60_000;

/// The most threads the start's sends of the cars' stored Nows take at once ([`start_now_threads`]).
const START_NOW_THREADS_MAX: usize = 8;

/// How many threads the start's sends of the cars' stored Nows take at once ([`Engine::send_nows_kept_at_start`]):
/// half the cores, two at least and [`START_NOW_THREADS_MAX`] at most (256 cars at a few hundred ms each under load
/// take a few seconds; the other half of the cores is the live work's and the start's other work's).
pub(crate) fn start_now_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get);
    (cores / 2).clamp(2, START_NOW_THREADS_MAX)
}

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
    /// The logs of the run of live logs under way not worked on yet (their names and starts): they wait as those in
    /// [`Lane::live`] do ([`Engine::ids_waits_for`]).
    rest: Vec<(String, Option<u64>)>,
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
    /// Held around each change of a car's [`Unsettled`] record (read, changed, written back).
    unsettled: Mutex<()>,
    /// The logs each look at a car under way will work on and has not yet, by look ([`Engine::look_waits`]): their
    /// starts and names. They wait as the lane's live logs do ([`Engine::ids_waits_for`]).
    looks: Mutex<HashMap<u64, (CarId, LookLogs)>>,
    /// The look ([`Lanes::looks`]) each car's older logs a stop left wait under from the start's quick hand-off of its
    /// new ones until a look at the car ends ([`Engine::lane_fresh_of`], [`Engine::start_waits_done`]).
    start_waits: Mutex<HashMap<CarId, u64>>,
    /// The logs a lane panicked on, and how many times.
    panicked: Mutex<HashMap<String, u32>>,
    /// The cars whose look is tried again after a failure ([`Engine::reconcile_later`]): one waiting at most, and the
    /// wait of the next one asked for.
    look_retries: Mutex<HashMap<CarId, LookRetry>>,
    /// The runs of the lanes going at once ([`LaneSlots`]).
    slots: LaneSlots,
    /// Tests: told of each run of a lane once it has its place among those going at once, before it begins.
    slot_hook: Mutex<Option<crate::CarHook>>,
    /// The cars whose build readings wait to be brought up to date ([`Engine::build_fresh_soon`]), and whether the
    /// thread that does it runs.
    build_fresh: Mutex<BuildFresh>,
    /// The Nows sent because a car's build changed when it was brought up to date ([`Engine::build_fresh_car`]).
    build_fresh_sent: std::sync::atomic::AtomicU64,
}

/// [`Lanes::build_fresh`]: each car once however many times it is asked for before its turn.
#[derive(Default)]
struct BuildFresh {
    cars: BTreeSet<CarId>,
    /// The cars whose build readings another reader brought up to date and changed ([`Engine::build_fresh_owed`]):
    /// their Now is sent at their turn even though the build is then the one kept.
    owed: BTreeSet<CarId>,
    running: bool,
}

/// The turn of [`Engine::build_fresh_soon`]'s thread, counted as work sent ([`Engine::idle`]) until it is dropped:
/// however the turn ends (all cars done, a panic, its job dropped unrun) the count is given back, and a turn that did
/// not end by itself lets the next ask start one again (nothing left marked as running).
struct BuildFreshTurn {
    e: Engine,
    done: bool,
}

impl Drop for BuildFreshTurn {
    fn drop(&mut self) {
        if !self.done {
            let mut q = lock(&self.e.inner.lanes.build_fresh);
            q.running = false;
            if self.e.is_stopping() {
                q.cars.clear();
                q.owed.clear();
            }
        }
        self.e.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Lanes {
    /// Places for `runs` runs of lanes at once while the fast path has a merge or send under way (`live_active`), up
    /// to the machine's cores while it has none, and a quarter of `runs` while it is in a burst (`burst`)
    /// ([`LaneSlots`]).
    pub(crate) fn with_runs(
        runs: usize,
        live_active: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        burst: std::sync::Arc<crate::live::Burst>,
    ) -> Lanes {
        Lanes { slots: LaneSlots::with_runs(runs, live_active, burst), ..Lanes::default() }
    }
}

/// How long a lane waits at most, before each of its runs (its place not taken yet), for the car's live merge or send
/// waiting on its store or Now lock ([`Engine::lane_lets_live_go_first`]): they go first, and a lane is never kept
/// waiting long by a car whose data keeps coming.
const LIVE_FIRST_MAX: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a lane with its place waits at most, before each hold of its car, for a send of the car's Now under way to
/// end ([`Engine::lane_yields_to_send`]): about a send's deadline for held stores ([`crate::live::SEND_DEADLINE`]) and
/// a little more.
const LIVE_YIELD_MAX: std::time::Duration = std::time::Duration::from_millis(500);

/// A lane waiting for its place among those going at once ([`LaneSlots::take`]) looks this often whether a place is
/// free for it (more are while the fast path has nothing under way, which wakes no one) and whether the engine is
/// stopping (which wakes every one, [`LaneSlots::wake_all`]).
const SLOT_LOOK_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// The places of the runs of the cars' lanes going at once: at most [`LaneSlots::limit`]
/// ([`crate::Options::lane_runs`]: half the machine's cores by default, 2 at least, while the fast path merges or
/// sends a Now; the cores, or that when more, while it does not), the others waiting their turn in the order they
/// came (first come, first served). A run holds its place from before it takes its logs until it ends, and gives it
/// back between runs, so a car with a backlog takes its turn again behind the others waiting. A lane waits for its
/// place holding nothing of its car (neither its lock nor its store): every car's lane taking its turn at once at the
/// top of a minute never has them all decoding and rebuilding together, each holding its car's store for seconds while
/// the live sends wait on it; and between those bursts a backlog has the machine's cores. Only the first in line is
/// woken when a place may be free (each waiting run has a wake of its own). While the fast path is in a burst
/// ([`crate::live::Burst`]) the places are a quarter of [`crate::Options::lane_runs`], 2 at least, and the runs that
/// took theirs before it and are now over give them back at their next hold or piece ([`LaneSlots::give_back_if_over`]).
#[derive(Default)]
pub(crate) struct LaneSlots {
    state: Mutex<SlotState>,
    /// Places at most while the fast path has work under way (`0`: 2), and while it has none (at least that).
    limit: std::sync::atomic::AtomicU64,
    idle_limit: std::sync::atomic::AtomicU64,
    /// The fast path's merges and sends under way ([`crate::live::Live::active`]).
    live_active: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Whether the fast path is in a burst ([`crate::live::Live::burst`]).
    burst: std::sync::Arc<crate::live::Burst>,
}

#[derive(Default)]
struct SlotState {
    /// Runs going now.
    running: usize,
    /// The runs waiting, by their tickets, in the order they came, each with its wake.
    queue: VecDeque<(u64, std::sync::Arc<std::sync::Condvar>)>,
    next: u64,
    max_running: usize,
    /// Places given back by runs over the places in a burst ([`LaneSlots::give_back_if_over`]).
    given_back: u64,
    /// Runs that waited for a place, and how long.
    slot_wait: crate::live::Spent,
    /// Runs that waited for their car's live merge or send to end first ([`LIVE_FIRST_MAX`]).
    live_first_wait: crate::live::Spent,
    /// Runs that waited for long work holding their car to let it go ([`Engine::lane_waits_out_long_work`]).
    long_work_wait: crate::live::Spent,
    /// Holds of a car by its lane (its place taken) that waited for a send of the car's Now to end first
    /// ([`LIVE_YIELD_MAX`]).
    send_yield: crate::live::Spent,
}

/// A place among the runs going at once ([`LaneSlots::take`]): given back as it drops (a panic's too), unless the
/// run gave it back already ([`LaneSlots::give_back_if_over`]).
pub(crate) struct LaneSlot<'a> {
    slots: &'a LaneSlots,
    given_back: Cell<bool>,
}

impl Drop for LaneSlot<'_> {
    fn drop(&mut self) {
        // (given back already: not counted off twice)
        if self.given_back.get() {
            return;
        }
        let mut s = lock(&self.slots.state);
        s.running = s.running.saturating_sub(1);
        self.slots.wake_first(&s);
    }
}

/// Tests: places among the runs of the lanes going at once, held until it drops ([`Engine::lane_places_held_for_tests`]).
#[doc(hidden)]
pub struct LanePlacesHeld<'a> {
    _held: Vec<LaneSlot<'a>>,
}

/// How the cars' lanes take turns ([`Engine::lane_stats`]; `/system/health`'s `engine.lanes`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LaneStats {
    /// Runs going at once at most while the fast path merges or sends a Now, and while it does not; going now,
    /// waiting for a place now, and the most going at once since the start.
    pub limit: u64,
    pub idle_limit: u64,
    pub running: u64,
    pub waiting: u64,
    pub max_running: u64,
    /// Whether the fast path is in a burst now, the bursts since the start, and the places then
    /// ([`crate::live::Burst`]).
    pub burst: bool,
    pub bursts: u64,
    pub burst_limit: u64,
    /// The places given back since the start by runs over the places in a burst.
    pub given_back: u64,
    /// How long background work (compaction, a full rebuild's decoding ahead) waited out bursts, ms in all.
    pub burst_held_ms: u64,
    /// The runs that waited for a place since the start, and how long (µs).
    pub slot_wait: crate::live::Spent,
    /// The runs of a car that waited for its live merge or send to end first, and how long (µs).
    pub live_first_wait: crate::live::Spent,
    /// The runs of a car that waited for long work holding it to let it go, and how long (µs).
    pub long_work_wait: crate::live::Spent,
    /// The holds of a car by its lane, its place taken, that waited for a send of the car's Now to end first, and how
    /// long (µs).
    pub send_yield: crate::live::Spent,
}

impl LaneSlots {
    /// Places for `runs` runs at once (2 at least) while the fast path has work under way (`live_active`), up to the
    /// machine's cores while it has none.
    fn with_runs(
        runs: usize,
        live_active: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        burst: std::sync::Arc<crate::live::Burst>,
    ) -> LaneSlots {
        let s = LaneSlots { live_active, burst, ..LaneSlots::default() };
        let runs = runs.max(2);
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        s.limit.store(runs as u64, Ordering::SeqCst);
        s.idle_limit.store(runs.max(cores) as u64, Ordering::SeqCst);
        s
    }

    /// The runs going at once at most now ([`crate::Options::lane_runs`] while the fast path has a merge or send under
    /// way, a quarter of that, 2 at least, while it is in a burst, else the cores; tests may set another).
    fn limit(&self) -> usize {
        let cap = self.cap();
        if self.burst.is_on() {
            return (cap / 4).max(2);
        }
        if self.live_active.load(Ordering::Relaxed) > 0 {
            return cap;
        }
        cap.max(usize::try_from(self.idle_limit.load(Ordering::Relaxed)).unwrap_or(usize::MAX))
    }

    /// The places while the fast path has a merge or send under way ([`crate::Options::lane_runs`], 2 at least).
    fn cap(&self) -> usize {
        match self.limit.load(Ordering::Relaxed) {
            0 => 2,
            n => usize::try_from(n).unwrap_or(usize::MAX),
        }
    }

    /// The places the runs going keep while the fast path is in a burst (`None`: not in one, every run keeps its own).
    /// Outside a burst the places move with each merge or send of the fast path's ([`LaneSlots::limit`]), many times a
    /// second with the API's trickle: a run going never gives its place back nor ends its hold early for that, only
    /// fewer are let in meanwhile.
    fn burst_places(&self) -> Option<usize> {
        self.burst.is_on().then(|| (self.cap() / 4).max(2))
    }

    /// Wakes every run waiting for a place: the engine is stopping.
    pub(crate) fn wake_all(&self) {
        for (_, wake) in &lock(&self.state).queue {
            wake.notify_one();
        }
    }

    /// Wakes the first run in line, when a place is free for it.
    fn wake_first(&self, s: &SlotState) {
        if s.running < self.limit()
            && let Some((_, wake)) = s.queue.front()
        {
            wake.notify_one();
        }
    }

    /// A place for a run, waited for in turn (first come, first served) while all are taken; `None` once `stopping`
    /// says so (woken for it, [`LaneSlots::wake_all`], and looked at every [`SLOT_LOOK_EVERY`] while it waits): the
    /// run's logs stay in its lane for the stop.
    pub(crate) fn take(&self, stopping: impl Fn() -> bool) -> Option<LaneSlot<'_>> {
        let mut s = lock(&self.state);
        let me = s.next;
        s.next += 1;
        let wake = std::sync::Arc::new(std::sync::Condvar::new());
        s.queue.push_back((me, wake.clone()));
        let asked = std::time::Instant::now();
        let mut waited = false;
        loop {
            if stopping() {
                s.queue.retain(|(t, _)| *t != me);
                // (the one behind may be first now)
                self.wake_first(&s);
                return None;
            }
            if s.queue.front().is_some_and(|(t, _)| *t == me) && s.running < self.limit() {
                break;
            }
            waited = true;
            s = wake.wait_timeout(s, SLOT_LOOK_EVERY).unwrap_or_else(std::sync::PoisonError::into_inner).0;
        }
        s.queue.pop_front();
        s.running += 1;
        s.max_running = s.max_running.max(s.running);
        if waited {
            s.slot_wait.add(crate::live::us_since(asked));
        }
        // (the next in line may go too)
        self.wake_first(&s);
        Some(LaneSlot { slots: self, given_back: Cell::new(false) })
    }

    /// A run gives its place back when the fast path is in a burst and more go than its places
    /// ([`LaneSlots::burst_places`]): only as many as are over, each once (its place not given back again as it
    /// drops). Whether it gave it back (now or before): the run then ends as on its budget, what it did not begin
    /// left in its lane, still counted, and it waits its turn again behind those waiting.
    pub(crate) fn give_back_if_over(&self, slot: &LaneSlot<'_>) -> bool {
        if slot.given_back.get() {
            return true;
        }
        let Some(places) = self.burst_places() else { return false };
        let mut s = lock(&self.state);
        if s.running <= places {
            return false;
        }
        s.running -= 1;
        s.given_back += 1;
        slot.given_back.set(true);
        self.wake_first(&s);
        true
    }

    /// Whether more runs go now than the places of a burst of the fast path's allow (it went into one since they took
    /// theirs); never outside a burst ([`LaneSlots::burst_places`]).
    fn over(&self) -> bool {
        self.burst_places().is_some_and(|places| lock(&self.state).running > places)
    }

    fn note_live_first(&self, us: u64) {
        lock(&self.state).live_first_wait.add(us);
    }

    fn note_long_work(&self, us: u64) {
        lock(&self.state).long_work_wait.add(us);
    }

    fn note_send_yield(&self, us: u64) {
        lock(&self.state).send_yield.add(us);
    }

    fn stats(&self) -> LaneStats {
        let s = lock(&self.state);
        let cap = match self.limit.load(Ordering::Relaxed) {
            0 => 2,
            n => n,
        };
        LaneStats {
            limit: cap,
            idle_limit: cap.max(self.idle_limit.load(Ordering::Relaxed)),
            running: s.running as u64,
            waiting: s.queue.len() as u64,
            max_running: s.max_running as u64,
            burst: self.burst.is_on(),
            bursts: self.burst.entered(),
            burst_limit: (cap / 4).max(2),
            given_back: s.given_back,
            burst_held_ms: self.burst.held_ms(),
            slot_wait: s.slot_wait,
            live_first_wait: s.live_first_wait,
            long_work_wait: s.long_work_wait,
            send_yield: s.send_yield,
        }
    }
}

/// The drives and charges of a car made while live logs that may move their start still waited, stored beside the
/// car's windows noted dirty (`car/{car}/unsettled` in the engine's records), so a stop or a restart keeps them.
///
/// A drive or charge keeps the id of the piece of it that was there first ([`crate::pipeline::carry_ids`]), and a
/// row made whole gets the id of its start. The lane works on its fresh logs newest first ([`Lane::take_live`]) and
/// rebuilds the windows of each hold of the car before the next; where the hold ends (its time is up) before the
/// older logs of the run, a drive across them would keep the id of its newest piece, and which piece that is would
/// depend on how fast the logs were worked on and how they were cut into holds. The same where a stop leaves a hold's
/// windows noted: the next start's look rebuilds them before it works on the logs not begun. So a row made (not
/// carried) while logs that may move its start wait ([`Engine::ids_waits_for`]: live ones for the lane, and those a
/// look will work on), whatever their order of coming, is noted with their names; once one of them is worked on
/// ([`Engine::ids_log_worked`]), wherever (the lane, the look of a later start, a hold after a failed rebuild), its
/// window is noted against the row, and while that window is noted dirty a window rebuilt keeps no id of the row
/// whose start now lies at or before that window's end (the log may have moved it; one whose start lies after it
/// keeps its id: the log did not, [`carry_unsettled`]): a run of holds of one log each gives the ids one hold of them
/// all gives (crates/engine/tests/tesla_input.rs, `logs_worked_newest_first_*`, `logs_that_come_*`,
/// `a_charge_an_older_waiting_log_*`). A log that comes once the row is made (late) leaves the row its id, as does a
/// row noted for no log, also when it is worked on beside a log the row waited for that does not move it
/// (`a_late_log_worked_beside_an_older_waiting_one_*`).
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Unsettled {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    drives: BTreeMap<u64, IdNote>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    charges: BTreeMap<u64, IdNote>,
}

/// What an unsettled row ([`Unsettled`]) waits for.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct IdNote {
    /// The names of the logs that waited when it was made and may move its start, not worked on yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    waits: Vec<String>,
    /// The spans of those worked on since (as each noted it dirty): while one is still noted dirty, a window rebuilt
    /// keeps no id of the row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    due: Vec<(u64, u64)>,
}

impl Unsettled {
    fn is_empty(&self) -> bool {
        self.drives.is_empty() && self.charges.is_empty()
    }

    fn notes_mut(&mut self) -> impl Iterator<Item = &mut IdNote> {
        self.drives.values_mut().chain(self.charges.values_mut())
    }

    /// Notes that wait for nothing any more go.
    fn tidy(&mut self) {
        let waits = |n: &IdNote| !n.waits.is_empty() || !n.due.is_empty();
        self.drives.retain(|_, n| waits(n));
        self.charges.retain(|_, n| waits(n));
    }
}

/// Whether two spans overlap (an empty one as its first millisecond).
fn overlaps((a, b): (u64, u64), (x, y): (u64, u64)) -> bool {
    a < y.max(x + 1) && x < b.max(a + 1)
}

/// The drive and charge ids a window rebuilt may keep for no row ([`Unsettled`]): each with the latest end of the
/// spans of the logs it waited for that were worked on and are still noted dirty ([`carry_unsettled`]).
#[derive(Debug, Default)]
pub(crate) struct IdsGivingWay {
    pub(crate) drives: HashMap<u64, u64>,
    pub(crate) charges: HashMap<u64, u64>,
}

/// The ids of a window's new rows (`new_ids`, over `new`), carried from the rows `stored` in it
/// ([`crate::pipeline::carry_ids`]), except a row giving way (`way`, [`IdsGivingWay`]) where the new row it carries to
/// starts at or before the end of the logs it gave way for: those logs may have moved its start, and it gets the id
/// one hold of them all gives. One that starts after it keeps its id: those logs lie before its reach (a log of the
/// day before the row waited for, worked on beside a late log of its start), and it waits again for the logs still
/// waiting ([`Engine::ids_written`]).
pub(crate) fn carry_unsettled(
    stored: &[(u64, u64, u64)],
    way: &HashMap<u64, u64>,
    new_ids: &[u64],
    new: &[(u64, u64)],
) -> Carried {
    let all = crate::pipeline::carry_ids(stored, new_ids, new);
    let mut waits_again: HashSet<u64> =
        all.iter().zip(new).filter(|(id, (a, _))| way.get(id).is_some_and(|end| a > end)).map(|(id, _)| *id).collect();
    let kept_from: Vec<(u64, u64, u64)> =
        stored.iter().copied().filter(|r| !way.contains_key(&r.0) || waits_again.contains(&r.0)).collect();
    let ids = crate::pipeline::carry_ids(&kept_from, new_ids, new);
    waits_again.retain(|id| ids.contains(id));
    Carried { ids, kept_from, waits_again }
}

/// What [`carry_unsettled`] gives.
#[derive(Debug)]
pub(crate) struct Carried {
    /// The new rows' ids.
    pub(crate) ids: Vec<u64>,
    /// The stored rows they could keep ids from.
    pub(crate) kept_from: Vec<(u64, u64, u64)>,
    /// Those of them that kept theirs though giving way.
    pub(crate) waits_again: HashSet<u64>,
}

/// The rows of one kind (drives or charges) of a window just built ([`Engine::ids_written`]): `(id, start, end)`.
pub(crate) struct WindowRows<'a> {
    /// Charges (a charge may be carried back hours, [`Engine::ids_waits_for`]).
    pub(crate) charges: bool,
    /// Those stored in the window before it.
    pub(crate) stored: &'a [(u64, u64, u64)],
    /// How the new rows' ids were carried from them ([`carry_unsettled`]): those that kept their id though giving way
    /// are noted again.
    pub(crate) carried: Carried,
    /// The new rows, their ids as written.
    pub(crate) now: Vec<(u64, u64, u64)>,
}

/// The logs a look at a car will work on and has not yet ([`Lanes::looks`]): their starts and names.
type LookLogs = BTreeSet<(u64, String)>;

/// The logs a look at a car will work on, waiting while it runs ([`Engine::look_waits`]): they wait no more once it
/// ends.
pub(crate) struct LookWaits<'a> {
    e: &'a Engine,
    look: u64,
}

impl Drop for LookWaits<'_> {
    fn drop(&mut self) {
        lock(&self.e.inner.lanes.looks).remove(&self.look);
    }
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
            let told = Told { key, name, start };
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
    /// start hands the new ones (begun within [`FRESH_WITHIN_MS`]) to the lane again at once
    /// ([`Engine::lane_hand_fresh`]), and its look at every car ([`Engine::reconcile`], [`Engine::lane_look`]) the rest.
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
        // (counted meanwhile, as the work it is)
        self.look_later(car, true);
    }

    /// [`Engine::reconcile_later`] where `err` left a rebuild of the car to do ([`Engine::rebuild_owed`]): the time a
    /// rebuild cleared, or a layout or order of inputs not followed yet, never waits for a restart. The wait is not
    /// counted as work: a failure that lasts (a damaged file) is tried again every few minutes for as long as it does.
    pub(crate) fn rebuild_owed_later(&self, car: CarId, err: &Error) {
        crate::lock(&self.inner.look_failed).insert(car);
        // (tests: stopped as by a crash, the next start's to do)
        if !crate::full::left_for_restart(err) && self.rebuild_owed(car) {
            self.look_later(car, false);
        }
    }

    /// Sends a look at the car once its wait is over (`counted`: as work outstanding meanwhile).
    fn look_later(&self, car: CarId, counted: bool) {
        let Ok(rt) = self.handle() else { return };
        let Some(wait) = self.inner.lanes.look_retry_ask(car) else { return };
        let e = self.clone();
        let count = u64::from(counted);
        self.inner.outstanding.fetch_add(count, Ordering::SeqCst);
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
            e.inner.outstanding.fetch_sub(count, Ordering::SeqCst);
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
    /// windows whose rebuild failed are in the history in use then, not only after the switch; so is a log the server
    /// had lost that is back ([`Engine::log_to_redo`]). Logs whose record is stale are left to the full rebuild, which
    /// makes them again. CAN keys taken from the car that a restart or an error stopped part way are carried on first
    /// ([`Engine::finish_dropped_keys`], the car's lock taken as live work takes it): their entries and samples taken
    /// out now, and the windows that notes left to the lane, so the keys' drives, charges and positions are not shown
    /// until the switch (another owner's car's, maybe). A failure there is tried again a little later
    /// ([`Engine::reconcile_later`]); the rest of the look goes on.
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
        let mut todo: Vec<(u64, String, String, ingest::judge::Record)> = Vec::new();
        for key in &c.vehicle_keys {
            let book = self.inner.judge.book_here(key);
            for (name, r) in book.logs {
                if r.status == ingest::judge::Status::Waiting || waiting.contains(&name) {
                    continue;
                }
                let Some(start) = records::name_start_ms(&name) else { continue };
                todo.push((start, key.clone(), name, r));
            }
        }
        todo.sort_by(|x, y| (x.0, &x.1, &x.2).cmp(&(y.0, &y.1, &y.2)));
        let mut day: Option<(u32, std::sync::Arc<records::DayRec>)> = None;
        let mut handed = 0;
        for (start, key, name, r) in todo {
            let d = records::day_of(start);
            if day.as_ref().is_none_or(|(x, _)| *x != d) {
                day = Some((d, records::day_shared(db, car, d)?));
            }
            let made = day.as_ref().and_then(|(_, rec)| rec.logs.get(&name));
            if made.is_some_and(|e| !self.log_to_redo(&name, e, &r)) {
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
        // (the unsettled rows wait only for logs that still come: a log handed again after a restart is one)
        self.ids_prune(car, &self.lane_waiting_names(car))?;
        if !records::dirty(db, car)?.is_empty() {
            self.lane_dirty_soon(car);
        }
        Ok(())
    }

    /// The quick hand-off at start, first of all its work ([`Engine::work_reconcile`]: over the cars the fleet holds,
    /// before its look at the stored keys no car claims and its listing of the fleet, which take seconds with many
    /// cars, then over the cars that look gave keys no car claimed, made for them or already there; and before the look at every car, which takes seconds a car, the cars
    /// one at a time): the logs a stop or a crash took out of the cars' lanes (they are in memory) that
    /// began within [`FRESH_WITHIN_MS`] go back to their car's lane as live logs, so a car's new log uploaded and acked
    /// just before the stop shows within a turn of its lane after the start, not once the look comes to its car
    /// (minutes into the start with many cars) nor at the car's next upload. Handed: the logs of the car's keys the
    /// judge holds (not waiting for their sidecar), not waiting in the lane now, with no record in their day's history
    /// (one read of the day's records a car, two across midnight).
    ///
    /// Older logs a stop left wait for the look at their car, as do a CAN key's taking out from the car that a stop
    /// cut short and the windows noted left to rebuild ([`Engine::reconcile_car`], [`Engine::lane_look`]): those take
    /// the car's lock and seconds, this takes neither. A log handed here that the look finds too is worked on once:
    /// each works on it under the car's lock and passes over a log recorded the same way already
    /// ([`Engine::log_read_noted`]). The lane does with these what it does with a log just uploaded, a car held for a
    /// full rebuild or with a rebuild under way alike: it gives way to the full rebuild's copy and switch and to live
    /// work, and takes no lock here. A car handed some has its older logs the stop left (no record) noted waiting
    /// first, as a look notes the logs it will work on, until the look at the car ends ([`Engine::start_waits_done`]):
    /// a row the lane makes from the new ones before then waits for those that may move its start (one read of the
    /// car's logs and of their days' records more, only for a car with new logs a stop left).
    ///
    /// Beside it, from its first moment, each car's stored Now goes to the live stream once, a few cars at once
    /// ([`Engine::send_nows_kept_at_start`]): a Now the stop kept from going out reaches the pages that are open by
    /// then, and is kept for those that open later. Never after the hand-off: with many new logs a stop left it takes
    /// seconds a car under the start's load (its reads of each car's records wait for the same store as the lanes'
    /// work it starts), and a stream that opened right after the start waited out its hold for Nows that waited only
    /// for its turn. A Now needs none of the new logs (it reads the car's build as kept, and the car's lane sends the
    /// car's again once it worked on them). Once the sends end, the reading of the stored Nows goes on with the cars
    /// they left ([`crate::Inner::fresh_sent`], [`Engine::seed_latest_nows`]), the hand-off done or not; this returns
    /// once both are.
    pub(crate) fn lane_hand_fresh(&self, cars: &[CarId]) {
        // (made and kept even before anyone listens: the server's forwarding listens only once its web side is up,
        // and the streams that open are sent it, [`Engine::latest_nows`])
        let send = || {
            self.send_nows_kept_at_start(cars);
            self.inner.fresh_sent.store(true, Ordering::SeqCst);
        };
        std::thread::scope(|s| {
            let spawned = std::thread::Builder::new().name("engine-start-nows".into()).spawn_scoped(s, || {
                // (as on the shared worker: the engine stopping stops any decoding under the Nows' reads)
                crate::query::decoding::with_cancel(self.inner.stopping.clone(), send);
            });
            self.hand_fresh_logs(cars);
            // (no thread: sent here, after the hand-off)
            if spawned.is_err() {
                send();
            }
        });
    }

    /// [`Engine::lane_hand_fresh`]'s hand-off of the new logs a stop left, a car after another.
    fn hand_fresh_logs(&self, cars: &[CarId]) {
        let since = crate::now_ms().saturating_sub(FRESH_WITHIN_MS);
        let mut handed = 0;
        for &car in cars {
            // (the engine stopping: the next start hands them)
            if self.is_stopping() {
                return;
            }
            match self.lane_fresh_of(car, since) {
                Ok(n) => {
                    handed += n;
                    // (tests: the hand-off held after a car it handed some to, its lane under way)
                    while n > 0 && self.inner.hand_back_held.load(Ordering::SeqCst) && !self.is_stopping() {
                        self.inner.hand_back_waiting.store(true, Ordering::SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    self.inner.hand_back_waiting.store(false, Ordering::SeqCst);
                }
                Err(err) => self.failed(&err),
            }
        }
        if handed > 0 {
            tracing::info!("{handed} new logs a stop left in the cars' lanes, back to their lanes");
        }
    }

    /// The start's sends of each car's stored Now ([`Engine::send_now_kept`]), on a few threads at once
    /// ([`start_now_threads`], this one among them): a Now takes a while to build under the start's load (its reads
    /// of the car's store wait as a live send's do), and one car after another kept a stream that opened meanwhile
    /// short of most cars' Nows for many seconds with many cars. Each thread takes the next car not taken yet, and
    /// none takes another once the engine is stopping; all have ended when this returns (a stop's wait for the
    /// start's work holds for them too). The threads are made by this one and run as low as it does (the shared
    /// workers' nice, [`Engine::background`]): live work goes first. A server whose data moved away builds none.
    /// Each Now reads the car's build as kept ([`crate::query::vehicle::BuildRead::Kept`]): none decodes or writes it,
    /// nor waits for the thread that brings it up to date ([`Engine::build_fresh_soon`], which the start's look at
    /// every car asks for, one car at a time on a thread of its own, and which sends a car's Now again once its build changed).
    pub(crate) fn send_nows_kept_at_start(&self, cars: &[CarId]) {
        if cars.is_empty() || self.is_moved_away() {
            return;
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let work = || {
            loop {
                if self.is_stopping() {
                    return;
                }
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(&car) = cars.get(i) else { return };
                let running = self.inner.start_nows_running.fetch_add(1, Ordering::SeqCst) + 1;
                self.inner.start_nows_peak.fetch_max(running, Ordering::SeqCst);
                while self.inner.start_nows_held.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                let pause = self.inner.start_now_pause_ms.load(Ordering::Relaxed);
                if pause > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(pause));
                }
                self.send_now_kept(car);
                self.inner.start_nows_running.fetch_sub(1, Ordering::SeqCst);
            }
        };
        let threads = start_now_threads().min(cars.len());
        std::thread::scope(|s| {
            for _ in 1..threads {
                let spawned = std::thread::Builder::new().name("engine-start-nows".into()).spawn_scoped(s, || {
                    // (as on the shared worker: the engine stopping stops any decoding under the Now's reads)
                    crate::query::decoding::with_cancel(self.inner.stopping.clone(), work);
                });
                // (no thread: the others, this one among them, take its cars)
                if spawned.is_err() {
                    break;
                }
            }
            work();
        });
    }

    /// [`Engine::lane_hand_fresh`] for one car: its logs that began at or after `since` it hands to the car's lane,
    /// and how many.
    fn lane_fresh_of(&self, car: CarId, since: u64) -> Result<usize> {
        let db = &self.inner.db;
        let Some(c) = db.car(car)? else { return Ok(0) };
        // (those waiting in the lane now are not handed to it twice)
        let waiting: HashSet<String> = lock(&self.inner.lanes.map)
            .get(&car)
            .map(|l| l.live.iter().chain(l.bulk.iter()).map(|t| t.name.clone()).collect())
            .unwrap_or_default();
        let mut todo: Vec<(u64, String, String)> = Vec::new();
        for key in &c.vehicle_keys {
            // (a log judged before it began is none: those judged since are all that can have begun since)
            for (name, r) in self.inner.judge.judged_since_here(key, since) {
                if r.status == ingest::judge::Status::Waiting || waiting.contains(&name) {
                    continue;
                }
                let Some(start) = records::name_start_ms(&name).filter(|&s| s >= since) else { continue };
                todo.push((start, key.clone(), name));
            }
        }
        let hand = self.unrecorded(car, todo)?;
        if hand.is_empty() {
            return Ok(0);
        }
        // The car's older logs the stop left (no record either) wait, as a look's do, until the look at the car ends:
        // the lane builds rows from the new ones before that look comes to the car and notes them waiting
        // ([`Engine::look_waits`]), so a row made now is noted against those that may move its start
        // ([`Engine::ids_waits_for`], [`Unsettled`]), and a row noted before the stop that gives way to a new one keeps
        // waiting for them: a drive or charge gets the id it has with no stop, wherever the line of the new ones falls.
        // Noted before the new ones are handed (the lane's thread starts on them at once).
        let mut older: Vec<(u64, String, String)> = Vec::new();
        for key in &c.vehicle_keys {
            for (name, r) in self.inner.judge.book_here(key).logs {
                if r.status == ingest::judge::Status::Waiting || waiting.contains(&name) {
                    continue;
                }
                let Some(start) = records::name_start_ms(&name).filter(|&s| s < since) else { continue };
                older.push((start, key.clone(), name));
            }
        }
        older.sort();
        let older = self.unrecorded(car, older)?;
        self.start_waits_done(car);
        if !older.is_empty() {
            let look = self.looks_add(car, older.iter().map(|(_, n)| n));
            lock(&self.inner.lanes.start_waits).insert(car, look);
        }
        let handed = hand.len();
        for (key, name) in hand {
            // (counted as work sent, as a log told is)
            self.inner.outstanding.fetch_add(1, Ordering::SeqCst);
            self.lane_push(car, key, name, false);
        }
        Ok(handed)
    }

    /// The car's logs of `todo` (their starts, keys and names, in time order) with no record in their day's history,
    /// and not panicked on too often: their keys and names (one read of the day's records a day).
    fn unrecorded(&self, car: CarId, todo: Vec<(u64, String, String)>) -> Result<Vec<(String, String)>> {
        let db = &self.inner.db;
        let mut day: Option<(u32, std::sync::Arc<records::DayRec>)> = None;
        let mut out = Vec::new();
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
            out.push((key, name));
        }
        Ok(out)
    }

    /// The lane's thread: takes the car's waiting logs (live first) until none is left, the windows noted left to
    /// rebuild when asked to (after the live logs, in turn with the bulk ones), then goes.
    fn lane_run(&self, car: CarId) {
        // (the last run rebuilt noted windows: a run of bulk logs, when some wait, goes before the next)
        let mut after_dirty = false;
        loop {
            // (the engine stopping: the logs left, given back to the lane, are the next start's)
            if self.is_stopping() {
                self.lane_let_go(car);
                return;
            }
            // (nothing left: gone at once, not after a turn in line; gone while the map is held, so a log pushed after
            // this starts a new thread)
            {
                let mut m = lock(&self.inner.lanes.map);
                let Some(lane) = m.get(&car) else { return };
                if lane.live.is_empty() && lane.bulk.is_empty() && !lane.dirty {
                    m.remove(&car);
                    return;
                }
            }
            // the car's live merge or send under way first, and long work holding the car, then a place among the
            // runs going at once, in turn, waited for with the car's logs still in its lane and nothing of the car
            // held: the engine stopping meanwhile lets them go as above (in the store and the judge's book, no record
            // yet: the next start's)
            self.lane_lets_live_go_first(car);
            self.lane_waits_out_long_work(car);
            let Some(slot) = self.inner.lanes.slots.take(|| self.is_stopping()) else {
                self.lane_let_go(car);
                return;
            };
            // (shown as work running once it runs, not while it waits its turn)
            let _working = crate::WorkingGuard::named(self, "the car's new logs".into(), Some(car));
            let hook = lock(&self.inner.lanes.slot_hook).clone();
            if let Some(h) = hook {
                h(car);
            }
            // (a send of the car's Now that began while the lane waited its turn ends first)
            self.lane_yields_to_send(car);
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
                    lane.rest = live.0.iter().map(|t| (t.name.clone(), t.start)).collect();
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
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.lane_dirty(car, &slot)));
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
            let (started, changed) = (Cell::new(0), Cell::new(false));
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.lane_batch(car, &batch, run, &started, &changed, &slot)
            }));
            self.lane_rest(car, &[]);
            // (a day of the car's changed: its build brought up to date on a thread of its own, never in a send of its
            // Now nor in the lane's place, [`Engine::build_fresh_soon`])
            if changed.get() {
                self.build_fresh_soon(car);
            }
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
    /// Its turn ends too between two pieces once the run is over the places in a burst of the fast path's: its place
    /// given back ([`LaneSlots::give_back_if_over`]), the rest asked for again.
    fn lane_dirty(&self, car: CarId, slot: &LaneSlot<'_>) -> Result<()> {
        let _hot = crate::hot::Keep::new(self, car);
        let give_back = || self.inner.lanes.slots.give_back_if_over(slot);
        self.rebuild_noted_by(car, crate::pipeline::Noted::Logs, NotedBy::Lane, &give_back)?;
        self.ids_settle(car)?;
        if !records::dirty(&self.inner.db, car)?.is_empty() {
            self.lane_dirty_soon(car);
        }
        Ok(())
    }

    /// Has the car's build readings brought up to date soon ([`Engine::build_fresh_car`]) on a thread of their own
    /// below the server's other threads, one car after another: after a lane run that changed a day of the car's,
    /// and after a look at the car ([`Engine::reconcile_car`]: every car at the start, so a car whose days' readings
    /// were never kept, a car from before the Now read them as kept or logs a stop left, has its placard then). So a
    /// send of the car's Now, which reads the build as kept ([`crate::query::vehicle::BuildRead::Kept`]), never
    /// decodes a log nor waits on a write, and the lane's place among those going at once is never held for it. A
    /// car asked for again before its turn is done once (a CAN import's runs of bulk logs: once per turn, not per
    /// run). Counted as work sent until the thread ends ([`Engine::idle`]). Nothing while the engine stops, nor on
    /// an engine whose data moved away ([`Engine::is_moved_away`]: nothing of its own writes there).
    pub(crate) fn build_fresh_soon(&self, car: CarId) {
        if self.is_stopping() || self.is_moved_away() {
            return;
        }
        {
            let mut q = lock(&self.inner.lanes.build_fresh);
            q.cars.insert(car);
            if q.running {
                return;
            }
            q.running = true;
        }
        self.inner.outstanding.fetch_add(1, Ordering::SeqCst);
        let turn = BuildFreshTurn { e: self.clone(), done: false };
        let e = self.clone();
        // (the engine stopping stops a decoding under way, and the thread at its next car)
        let run = move || {
            let mut turn = turn;
            crate::query::decoding::with_cancel(e.inner.stopping.clone(), || e.build_fresh_run(&mut turn));
        };
        // (it writes the data folder by itself: none starts once the engine is stopping, and a stop waits for one
        // under way, [`Engine::stop_writers`])
        match (self.writer(), self.handle()) {
            (Some(writer), Ok(rt)) => Engine::background(&rt, "engine-build-fresh", writer, run),
            // (no runtime: the engine is not started; done here, the writer held meanwhile)
            (Some(writer), Err(_)) => {
                let _writer = writer;
                run();
            }
            // (the turn dropped unrun: the engine is stopping, nothing left asked for)
            (None, _) => drop(run),
        }
    }

    /// [`Engine::build_fresh_soon`] for a car whose build readings another reader brought up to date and changed (a
    /// car's own pages, MQTT: [`crate::query::vehicle::can_build`]), which leaves the thread nothing to change: the
    /// car's Now is sent at its turn all the same, so the stream never keeps a Now with the build from before while
    /// `/now` shows the new one. Only on a started engine (one not started has no stream).
    pub(crate) fn build_fresh_owed(&self, car: CarId) {
        if self.is_stopping() || self.is_moved_away() || self.handle().is_err() {
            return;
        }
        lock(&self.inner.lanes.build_fresh).owed.insert(car);
        self.build_fresh_soon(car);
    }

    /// The thread of [`Engine::build_fresh_soon`]: the cars asked for, one at a time, until none is left (a car's
    /// panic caught, the next one done all the same); `turn` marked as ended by itself as the thread stops running.
    fn build_fresh_run(&self, turn: &mut BuildFreshTurn) {
        loop {
            let car = {
                let mut q = lock(&self.inner.lanes.build_fresh);
                let next = if self.is_stopping() { None } else { q.cars.pop_first() };
                let Some(car) = next else {
                    q.cars.clear();
                    q.owed.clear();
                    q.running = false;
                    turn.done = true;
                    break;
                };
                car
            };
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.build_fresh_car(car))).is_err() {
                tracing::warn!("car {car}: bringing its build up to date or sending its Now panicked");
            }
        }
    }

    /// The car's build readings brought up to date ([`crate::query::vehicle::can_build_days`]: a day whose logs
    /// changed decoded again and its readings kept; the wheel setting's record and its look-back left to the car's
    /// own pages), the car let go. When the build changed, or another reader changed it since the car's last Now
    /// ([`Engine::build_fresh_owed`]), the car's Now is sent ([`Engine::send_now_kept`]), so a new car's tyre placard
    /// shows within one lane run. Nothing while the engine stops, nor on an engine whose data moved away (looked at
    /// here, just before the days are read and written); a failure is logged and left for the next time it is asked
    /// for (or the car's own pages).
    fn build_fresh_car(&self, car: CarId) {
        if self.is_stopping() || self.is_moved_away() {
            return;
        }
        // (taken before the build is read: another reader's change after it asks for the car again)
        let owed = lock(&self.inner.lanes.build_fresh).owed.remove(&car);
        let fresh = || -> crate::query::QResult<bool> {
            let Some(c) = self.inner.db.car(car)? else { return Ok(false) };
            let before = crate::query::vehicle::can_build_kept(self, &c)?;
            let after = crate::query::vehicle::can_build_days(self, &c)?;
            Ok(after != before)
        };
        let changed = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(fresh)) {
            Ok(Ok(changed)) => changed,
            Ok(Err(err)) => {
                tracing::warn!("car {car}: its build not brought up to date: {err}");
                false
            }
            Err(_) => {
                tracing::warn!("car {car}: bringing its build up to date panicked");
                false
            }
        };
        if (changed || owed) && !self.is_stopping() {
            self.inner.lanes.build_fresh_sent.fetch_add(1, Ordering::Relaxed);
            self.send_now_kept(car);
        }
    }

    /// Tests: how many Nows were sent because a car's build changed when it was brought up to date (each one apart
    /// from those its logs and windows send).
    #[doc(hidden)]
    pub fn build_fresh_sent_for_tests(&self) -> u64 {
        self.inner.lanes.build_fresh_sent.load(Ordering::Relaxed)
    }

    /// Tests: [`Engine::build_fresh_car`] for `car` on this thread, and how many of the build's day records it wrote
    /// (counted as a live send counts them, [`crate::live::counting_build`]; none on an engine whose data moved away).
    #[doc(hidden)]
    pub fn build_fresh_for_tests(&self, car: CarId) -> u64 {
        crate::live::counting_build(|| self.build_fresh_car(car)).1.1
    }

    /// Puts `logs` back at the head of the car's lane queue they came from (`run`), in their order (its thread runs:
    /// the car is in the map).
    fn lane_unshift(&self, car: CarId, logs: Vec<Told>, run: Run) {
        let mut m = lock(&self.inner.lanes.map);
        let lane = m.entry(car).or_default();
        lane.rest.clear();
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
    /// lane should it panic). `changed`: set once a log of the run was recorded in its day. How many of the run's logs
    /// it took: the rest are back in the lane, still counted. Once the fast path is in a burst and more runs go than its
    /// places, the hold ends after the log under way and the run gives its place (`slot`) back before the next hold
    /// ([`LaneSlots::give_back_if_over`]), the rest back in the lane as on a stop.
    fn lane_batch(
        &self,
        car: CarId,
        batch: &[Told],
        run: Run,
        started: &Cell<usize>,
        changed: &Cell<bool>,
        slot: &LaneSlot<'_>,
    ) -> Result<usize> {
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
            // the engine stopping: the rest given back, for the next start; the run over the places of a burst of the
            // fast path's: the rest given back, still counted, and its place too)
            let yields = match run {
                Run::Bulk => self.lane_has_live(car),
                Run::Live | Run::Later => self.lane_has_fresh(car),
            };
            if self.is_stopping() || (i > 0 && (yields || self.inner.lanes.slots.give_back_if_over(slot))) {
                self.lane_unshift(car, batch[i..].to_vec(), run);
                break;
            }
            // (what waits for the car as live work does, in first: the lane takes the lock again at once otherwise; and
            // a send of the car's Now under way, between two holds, [`Engine::lane_yields_to_send`])
            if i > 0 {
                self.lane_yields_to_send(car);
            }
            self.let_live_in(car);
            // (counted as live work waiting: a long job of the car lets it in between its steps)
            let held = self.lock_live(car, &l);
            let _by = self.held_by(car, if bulk { "a CAN import's logs" } else { "its new logs" });
            let _hot = crate::hot::Keep::new(self, car);
            // (the car's last activity from its samples' writes: one commit of the fleet per hold)
            let bumps = db.hold_bumps(car);
            let since = std::time::Instant::now();
            // (tests may set another budget)
            let budget = match self.inner.lane_hold_budget_ms.load(Ordering::SeqCst) {
                0 => crate::LOCK_BUDGET,
                ms => std::time::Duration::from_millis(ms),
            };
            let mut spans = Vec::new();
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
                        self.lane_log_gone(car, &t.name);
                        continue;
                    }
                    Ok(None) => {
                        self.take_told(&t.key, &t.name);
                        self.lane_log_gone(car, &t.name);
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
                match self.log_read_noted(car, &t.key, &t.name, false, false, read) {
                    Ok(Some(s)) => {
                        changed.set(true);
                        spans.push(s);
                    }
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
                // (tests: told of the log, the car held, before the hold's windows are rebuilt)
                let log_hook = lock(&self.inner.lane_log_hook).clone();
                if let Some(h) = log_hook {
                    h(car);
                }
                // (the hold ends early for live work waiting for the car's lock, or a live merge or send of the car
                // under way: it may wait for the car's store or Now lock, which the hold has; and once more runs go
                // than the places of a burst of the fast path's: one of them is this one's to give back)
                if since.elapsed() >= budget
                    || self.live_waiting(car)
                    || self.inner.live.is_busy(car)
                    || self.inner.lanes.slots.over()
                {
                    break;
                }
            }
            // (the engine stopping: their windows stay noted left to rebuild, the next start's look rebuilds them)
            if !spans.is_empty() && !self.is_stopping() {
                // (the run's logs not worked on yet wait still: a row their logs may move the start of is noted
                // against them, [`Unsettled`])
                if !bulk {
                    self.lane_rest(car, &batch[i..]);
                }
                if let Err(err) = self.lane_rebuild(car, &spans) {
                    // (their windows stay noted dirty: the lane rebuilds them a little later, the unsettled rows'
                    // ids giving way there as here)
                    self.failed(&err);
                    retry = true;
                }
            }
            // (tests: the hold's windows rebuilt, before the next)
            let hook = lock(&self.inner.lane_hold_hook).clone();
            if let Some(h) = hook {
                h(car);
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

    /// Before a run of the car's lane, before it takes its place among the runs going at once (so holding none):
    /// waits (up to [`LIVE_FIRST_MAX`], the engine not stopping) while a live merge or send of the car's Now waits for
    /// (or reads) the car's store or waits for its Now lock ([`crate::live::Live::wait_not_busy`]), or other work
    /// waits for the car as live work does ([`Engine::live_waiting`]: the hold already ends early for it). Woken as
    /// the car's live work ends (its own wake), not looking again and again. The lane so begins no run of the car
    /// while its live merge or send waits on what the run would take; within a run, a hold ends early once one is under
    /// way, and a send under way ends before the next hold ([`Engine::lane_yields_to_send`]).
    fn lane_lets_live_go_first(&self, car: CarId) {
        let began = std::time::Instant::now();
        let waited = self.inner.live.wait_not_busy(
            car,
            began + LIVE_FIRST_MAX,
            || self.live_waiting(car),
            || self.is_stopping(),
        );
        if waited {
            self.inner.lanes.slots.note_live_first(crate::live::us_since(began));
        }
    }

    /// Before a run of the car's lane takes its place: while long work holds the car's lock, waits for it as live
    /// work does ([`Engine::lock_live`]: the long work lets it in between its steps) and lets it go at once, so the
    /// run's place is not taken only to wait for that work; counted ([`LaneStats::long_work_wait`]). (Long work may
    /// take the car again meanwhile: the run then waits for one of its steps, place held, and the long work steps aside
    /// for it once more. It must wait as live work: long work that never steps aside for other waits would keep a new
    /// log of the car from showing until all of it is done.)
    fn lane_waits_out_long_work(&self, car: CarId) {
        let l = self.car_lock(car);
        if l.try_lock().is_ok() {
            return;
        }
        let began = std::time::Instant::now();
        // (the engine stopping: no longer waited for)
        drop(self.lock_live_with(car, &l, || !self.is_stopping()));
        self.inner.lanes.slots.note_long_work(crate::live::us_since(began));
    }

    /// Before a hold of the car by its lane (its place taken): while a send of the car's Now is under way
    /// ([`crate::live::Live::is_busy`]: counted whole, all its reads, from before its first wait for the car's store),
    /// waits for it to end, up to [`LIVE_YIELD_MAX`] (the engine not stopping), so the hold never keeps the send's
    /// reads waiting: the send is short unless the store is held by other work or a read of it is slow itself.
    fn lane_yields_to_send(&self, car: CarId) {
        if !self.inner.live.is_busy(car) {
            return;
        }
        let began = std::time::Instant::now();
        let waited = self.inner.live.wait_not_busy(car, began + LIVE_YIELD_MAX, || false, || self.is_stopping());
        if waited {
            self.inner.lanes.slots.note_send_yield(crate::live::us_since(began));
        }
    }

    /// The engine is stopping: every lane waiting its turn, or for its car's live work, looks at once
    /// ([`Engine::stopping`]).
    pub(crate) fn lanes_wake_all(&self) {
        self.inner.lanes.slots.wake_all();
        self.inner.live.wake_lanes();
    }

    /// How the cars' lanes take turns ([`LaneSlots`]).
    pub fn lane_stats(&self) -> LaneStats {
        self.inner.lanes.slots.stats()
    }

    /// Tests: the runs of the cars' lanes going at once at most (2 at least), whether the fast path has work under way
    /// or not.
    #[doc(hidden)]
    pub fn lane_slots_for_tests(&self, limit: u64) {
        let slots = &self.inner.lanes.slots;
        slots.limit.store(limit.max(2), Ordering::SeqCst);
        slots.idle_limit.store(limit.max(2), Ordering::SeqCst);
        slots.wake_first(&lock(&slots.state));
    }

    /// Tests: `n` places among the runs of the lanes going at once, each waited for in turn, held until it drops.
    #[doc(hidden)]
    pub fn lane_places_held_for_tests(&self, n: usize) -> LanePlacesHeld<'_> {
        LanePlacesHeld { _held: (0..n).filter_map(|_| self.inner.lanes.slots.take(|| false)).collect() }
    }

    /// Tests: `hook` is told of each run of a car's lane once it has its place, before it begins (on the lane's
    /// thread: it may hold the run).
    #[doc(hidden)]
    pub fn lane_slot_hook_for_tests(&self, hook: Option<crate::CarHook>) {
        *lock(&self.inner.lanes.slot_hook) = hook;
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

    /// Notes `rest` as the logs of the car's run of live logs not worked on yet ([`Lane::rest`]; none: the run ended).
    fn lane_rest(&self, car: CarId, rest: &[Told]) {
        if let Some(lane) = lock(&self.inner.lanes.map).get_mut(&car) {
            lane.rest = rest.iter().map(|t| (t.name.clone(), t.start)).collect();
        }
    }

    /// The car's logs `names`, which a look at the car will work on, wait while it runs (until the guard goes): a row
    /// made before they are worked on (in the windows a stop left noted, which the look rebuilds first) is noted
    /// against those that may move its start, as against the lane's live logs ([`Unsettled`]). A log worked on waits
    /// no more ([`Engine::ids_log_worked`]).
    pub(crate) fn look_waits<'a>(&self, car: CarId, names: impl Iterator<Item = &'a String>) -> LookWaits<'_> {
        LookWaits { e: self, look: self.looks_add(car, names) }
    }

    /// Notes the car's logs `names` as waiting for a look ([`Lanes::looks`]), under a new look's number, returned.
    fn looks_add<'a>(&self, car: CarId, names: impl Iterator<Item = &'a String>) -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let look = NEXT.fetch_add(1, Ordering::SeqCst);
        let logs: LookLogs = names.filter_map(|n| Some((records::name_start_ms(n)?, n.clone()))).collect();
        if !logs.is_empty() {
            lock(&self.inner.lanes.looks).insert(look, (car, logs));
        }
        look
    }

    /// A look at the car ended ([`Engine::reconcile_car`]): the older logs a stop left, which waited for it since the
    /// start's hand-off of the car's new ones ([`Engine::lane_fresh_of`]), wait no more: the look worked on them (or
    /// failed, and asks for another), as with the logs of its own [`Engine::look_waits`].
    pub(crate) fn start_waits_done(&self, car: CarId) {
        let Some(look) = lock(&self.inner.lanes.start_waits).remove(&car) else { return };
        lock(&self.inner.lanes.looks).remove(&look);
    }

    /// The names of the logs waiting that may move the start of a row of the car from `start` to `end` ([`Unsettled`]):
    /// the live ones for the car's lane (the rest of its run under way included) and those a look at the car will work
    /// on ([`Engine::look_waits`]) that begin before its end, and from [`Engine::ids_reach_ms`] before its start (a
    /// drive takes in only what comes within the parking gap before it). For a charge (`charge`), from the nearest
    /// before its start when that is earlier: a sign of charging carries a charge across a quiet gap of hours (as long
    /// as the car's time to full says), so no fixed reach covers every log that may move a charge's start; one older
    /// than the nearest moves it only across that one, and the row is noted against it in turn: made again once the
    /// nearest is worked on and moved it (it gives way then), or else waiting again ([`carry_unsettled`]), or, the
    /// older one worked on first, still waiting for the nearest. A log the charge waited for that does not move it
    /// (one of the day before, the car parked since) leaves it its id ([`carry_unsettled`]).
    pub(crate) fn ids_waits_for(&self, car: CarId, charge: bool, start: u64, end: u64) -> Vec<String> {
        let end = end.max(start + 1);
        let m = lock(&self.inner.lanes.map);
        let looks = lock(&self.inner.lanes.looks);
        let lane: Vec<(u64, &String)> = m.get(&car).map_or_else(Vec::new, |l| {
            let live = l.live.iter().map(|t| (t.start, &t.name));
            live.chain(l.rest.iter().map(|(n, s)| (*s, n))).filter_map(|(s, n)| Some((s?, n))).collect()
        });
        let sets: Vec<&LookLogs> = looks.values().filter(|(c, _)| *c == car).map(|(_, s)| s).collect();
        let before = |set: &LookLogs| set.range(..(start, String::new())).next_back().map(|x| x.0);
        let nearest =
            || lane.iter().map(|x| x.0).filter(|&s| s < start).chain(sets.iter().filter_map(|s| before(s))).max();
        let reach = start.saturating_sub(self.ids_reach_ms());
        let from = if charge { nearest().map_or(reach, |n| n.min(reach)) } else { reach };
        let mut waits: Vec<String> =
            lane.iter().filter(|(s, _)| (from..end).contains(s)).map(|(_, n)| (*n).clone()).collect();
        for set in sets {
            waits.extend(set.range((from, String::new())..(end, String::new())).map(|(_, n)| n.clone()));
        }
        waits.sort();
        waits.dedup();
        waits
    }

    /// The names of every log waiting for the car's lane (live, the rest of the run under way, and bulk) or for a look
    /// at the car under way ([`Engine::look_waits`]).
    pub(crate) fn lane_waiting_names(&self, car: CarId) -> HashSet<String> {
        let mut names = HashSet::new();
        if let Some(lane) = lock(&self.inner.lanes.map).get(&car) {
            let queued = lane.live.iter().chain(lane.bulk.iter()).map(|t| t.name.clone());
            names.extend(queued.chain(lane.rest.iter().map(|(n, _)| n.clone())));
        }
        for (c, set) in lock(&self.inner.lanes.looks).values() {
            if *c == car {
                names.extend(set.iter().map(|(_, n)| n.clone()));
            }
        }
        names
    }

    /// How long before a row's start a waiting log may begin and be noted for it ([`Engine::ids_waits_for`]): a log is
    /// about a minute long, and a drive or charge takes in what comes within the parking or charging gap before it
    /// ([`crate::pipeline::TAIL_MARGIN_MS`]; a charge also the nearest log before it, wherever that is).
    pub(crate) fn ids_reach_ms(&self) -> u64 {
        let p = &self.inner.opts.params;
        crate::pipeline::TAIL_MARGIN_MS.max(p.park_ms).max(p.charge_gap_ms)
    }

    fn unsettled_key(car: CarId) -> String {
        format!("car/{car}/unsettled")
    }

    /// Changes the car's [`Unsettled`] record with `f` (stored again only when it changed, taken away once empty).
    fn ids_edit(&self, car: CarId, f: impl FnOnce(&mut Unsettled) -> Result<()>) -> Result<()> {
        let db = &self.inner.db;
        let key = Self::unsettled_key(car);
        let _edit = lock(&self.inner.lanes.unsettled);
        // (a record that no longer reads is as if none was kept: the rows keep their ids, as late logs leave them)
        let was: Unsettled = records::kept(db, records::NS, &key)?.unwrap_or_default();
        let mut now = was.clone();
        f(&mut now)?;
        now.tidy();
        if now == was {
            return Ok(());
        }
        if now.is_empty() {
            db.kv().delete(records::NS, &key)?;
            Ok(())
        } else {
            records::put(db, records::NS, &key, &now)
        }
    }

    /// The car's log `name` was worked on and noted `span` dirty: the rows that waited for it give way in the windows
    /// rebuilt while that span is noted ([`Unsettled`]). `None`: it changed nothing (already worked on the same way,
    /// or not the car's): they wait for it no more.
    pub(crate) fn ids_log_worked(&self, car: CarId, name: &str, span: Option<(u64, u64)>) -> Result<()> {
        // (a look that was to work on it waits for it no more, [`Engine::look_waits`])
        if let Some(s) = records::name_start_ms(name) {
            let key = (s, name.to_string());
            for (_, set) in lock(&self.inner.lanes.looks).values_mut().filter(|(c, _)| *c == car) {
                set.remove(&key);
            }
        }
        self.ids_edit(car, |u| {
            for n in u.notes_mut() {
                if let Some(i) = n.waits.iter().position(|w| w == name) {
                    n.waits.remove(i);
                    if let Some(s) = span
                        && !n.due.contains(&s)
                    {
                        n.due.push(s);
                    }
                }
            }
            Ok(())
        })
    }

    /// [`Engine::ids_log_worked`] of a log the car's lane leaves to no window of the car (its key another car's, or
    /// no car's), a failure only told.
    fn lane_log_gone(&self, car: CarId, name: &str) {
        if let Err(err) = self.ids_log_worked(car, name, None) {
            self.failed(&err);
        }
    }

    /// The car's windows noted dirty were rebuilt (some or all): what the unsettled rows waited for in those is done
    /// ([`Unsettled`]).
    pub(crate) fn ids_settle(&self, car: CarId) -> Result<()> {
        let db = &self.inner.db;
        self.ids_edit(car, |u| {
            if u.notes_mut().all(|n| n.due.is_empty()) {
                return Ok(());
            }
            let dirty = records::dirty(db, car)?;
            for n in u.notes_mut() {
                n.due.retain(|&s| dirty.iter().any(|&d| overlaps(s, d)));
            }
            Ok(())
        })
    }

    /// The unsettled rows wait no more for logs that will not come (`coming`: those that will, [`Unsettled`]).
    pub(crate) fn ids_prune(&self, car: CarId, coming: &HashSet<String>) -> Result<()> {
        self.ids_edit(car, |u| {
            for n in u.notes_mut() {
                n.waits.retain(|w| coming.contains(w));
            }
            Ok(())
        })
    }

    /// The drive and charge ids a window of the car rebuilt may keep for no row: those of rows a log they waited
    /// for was worked on for, its span still noted dirty, each with the latest end of those spans ([`Unsettled`],
    /// [`carry_unsettled`]).
    pub(crate) fn ids_giving_way(&self, car: CarId) -> Result<IdsGivingWay> {
        let db = &self.inner.db;
        let Some(u) = records::kept::<Unsettled>(db, records::NS, &Self::unsettled_key(car))? else {
            return Ok(IdsGivingWay::default());
        };
        if u.drives.values().chain(u.charges.values()).all(|n| n.due.is_empty()) {
            return Ok(IdsGivingWay::default());
        }
        let dirty = records::dirty(db, car)?;
        let due = |m: &BTreeMap<u64, IdNote>| -> HashMap<u64, u64> {
            m.iter()
                .filter_map(|(id, n)| {
                    let noted = n.due.iter().filter(|&&s| dirty.iter().any(|&d| overlaps(s, d)));
                    Some((*id, noted.map(|s| s.1).max()?))
                })
                .collect()
        };
        Ok(IdsGivingWay { drives: due(&u.drives), charges: due(&u.charges) })
    }

    /// A window of the car was built and its rows are about to be written ([`Unsettled`]): the notes of the rows it
    /// takes out go, and a row it makes (its id kept from no stored row) is noted against the logs waiting that may
    /// move its start ([`Engine::ids_waits_for`]), or noted for none. A row that kept its id though giving way
    /// ([`carry_unsettled`]) waits for those too.
    pub(crate) fn ids_written(&self, car: CarId, drives: WindowRows<'_>, charges: WindowRows<'_>) -> Result<()> {
        let note = |m: &mut BTreeMap<u64, IdNote>, rows: &WindowRows<'_>| {
            let now: HashSet<u64> = rows.now.iter().map(|r| r.0).collect();
            for (id, _, _) in rows.stored {
                if !now.contains(id) {
                    m.remove(id);
                }
            }
            for &(id, start, end) in &rows.now {
                if rows.carried.kept_from.iter().any(|o| o.0 == id) {
                    if rows.carried.waits_again.contains(&id) {
                        let n = m.entry(id).or_default();
                        for w in self.ids_waits_for(car, rows.charges, start, end) {
                            if !n.waits.contains(&w) {
                                n.waits.push(w);
                            }
                        }
                    }
                    continue;
                }
                let waits = self.ids_waits_for(car, rows.charges, start, end);
                if waits.is_empty() {
                    m.remove(&id);
                } else {
                    m.insert(id, IdNote { waits, due: Vec::new() });
                }
            }
        };
        self.ids_edit(car, |u| {
            note(&mut u.drives, &drives);
            note(&mut u.charges, &charges);
            Ok(())
        })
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

    /// The windows the lane's logs (`spans`, as each noted it dirty) change, all worked out first and those that
    /// overlap built as one, each reaching over the windows of other logs noted dirty whose data lies in it as far as
    /// it stays short ([`Engine::rebuild_spans`]); then the logs' notes crossed off. A window longer than a slice, or
    /// one that a noted span reaching on past its end would make longer, keeps its logs' notes: the lane's next turns
    /// build it in slices (with that span), its new logs and the car's live work let in between them, never held up
    /// for all of it under this hold, nor built alone and cut where that span's data reaches on.
    fn lane_rebuild(&self, car: CarId, spans: &[(u64, u64)]) -> Result<()> {
        let db = &self.inner.db;
        // (tests: a rebuild that fails once, as a damaged record would)
        if self.inner.lane_rebuild_fail.swap(false, Ordering::SeqCst) {
            return Err(Error::Other(format!("a test's failure rebuilding the windows of car {car}'s lane")));
        }
        let mut meta = records::meta(db, car)?;
        let long = self.rebuild_spans(car, &mut meta, &join_spans(spans.to_vec()))?;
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
        self.ids_settle(car)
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

    /// Sets what is called after each hold of a car's lane, its windows rebuilt, the car still held (tests).
    #[doc(hidden)]
    pub fn lane_hold_hook_for_tests(&self, hook: Option<crate::CarHook>) {
        *lock(&self.inner.lane_hold_hook) = hook;
    }

    /// Sets what is called after each log a car's lane works on (after [`Engine::lane_log_pause_for_tests`]'s wait),
    /// the car still held, before the hold's windows are rebuilt (tests: what comes there told by the order of the
    /// work, not by how fast the machine is).
    #[doc(hidden)]
    pub fn lane_log_hook_for_tests(&self, hook: Option<crate::CarHook>) {
        *lock(&self.inner.lane_log_hook) = hook;
    }

    /// Makes the next rebuild of a lane's hold's windows fail, as a damaged record would (tests).
    #[doc(hidden)]
    pub fn lane_rebuild_fail_once_for_tests(&self) {
        self.inner.lane_rebuild_fail.store(true, Ordering::SeqCst);
    }

    /// The drives and charges of the car noted unsettled ([`Unsettled`]): their ids and the names of the logs each
    /// waits for (tests).
    #[doc(hidden)]
    pub fn unsettled_for_tests(&self, car: CarId) -> Result<Vec<(u64, Vec<String>)>> {
        let u: Unsettled = records::kept(&self.inner.db, records::NS, &Self::unsettled_key(car))?.unwrap_or_default();
        Ok(u.drives.iter().chain(u.charges.iter()).map(|(id, n)| (*id, n.waits.clone())).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FRESH_WITHIN_MS, LIVE_RUN, LOOK_RETRY_MAX, Lane, LaneSlots, Lanes, RETRY_AFTER, Run, Told, carry_unsettled,
    };
    use model::CarId;
    use std::collections::{HashMap, HashSet};
    use std::time::Duration;

    fn told(start: u64) -> Told {
        Told { key: "k".into(), name: format!("log{start}"), start: Some(start) }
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

    /// A row giving way gets the id of its start where it starts at or before the end of the logs it gave way for,
    /// and keeps its own where it starts after it (those logs did not move it); one not giving way keeps its own.
    #[test]
    fn a_row_gives_way_only_to_logs_that_reach_its_start() {
        let h = 3_600_000;
        let stored = [(11, 10 * h, 11 * h), (22, 20 * h, 21 * h)];
        let made = [9 * h, 19 * h];
        let spans = [(9 * h, 11 * h), (19 * h, 21 * h)];
        // nothing giving way: both carried
        let c = carry_unsettled(&stored, &HashMap::new(), &made, &spans);
        assert_eq!((c.ids, c.kept_from.len(), c.waits_again.len()), (vec![11, 22], 2, 0));
        // 11 gave way for a log ending after its start now: the id of its start; 22 for one hours before it: its own
        let way = HashMap::from([(11, 9 * h + 60_000), (22, h)]);
        let c = carry_unsettled(&stored, &way, &made, &spans);
        assert_eq!(c.ids, vec![9 * h, 22]);
        assert_eq!(c.kept_from, vec![(22, 20 * h, 21 * h)]);
        assert_eq!(c.waits_again, HashSet::from([22]));
    }

    /// Waits up to 20 s for `f`.
    fn within(f: impl Fn() -> bool) -> bool {
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while !f() {
            if std::time::Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }

    /// The places of the lanes' runs go in the order they were asked for, one at a time with one place; a run
    /// waiting as the engine stops gets none and leaves the line, and the next one asked for still gets one.
    #[test]
    fn lane_places_go_first_come_first_served_and_a_stop_ends_the_wait() {
        let slots = LaneSlots::default();
        slots.limit.store(1, std::sync::atomic::Ordering::SeqCst);
        let order = std::sync::Mutex::new(Vec::new());
        let stop = std::sync::atomic::AtomicBool::new(false);
        let (slots, order, stop) = (&slots, &order, &stop);
        std::thread::scope(|s| {
            let held = slots.take(|| false).expect("a place free");
            let mut runs = Vec::new();
            for i in 0..3 {
                runs.push(s.spawn(move || {
                    let _p = slots.take(|| false).expect("its turn");
                    order.lock().unwrap().push(i);
                    std::thread::sleep(Duration::from_millis(5));
                }));
                // (each in line before the next asks)
                assert!(within(|| slots.stats().waiting == i + 1), "{:?}", slots.stats());
            }
            assert_eq!(slots.stats().running, 1);
            drop(held);
            for r in runs {
                r.join().unwrap();
            }
            assert_eq!(*order.lock().unwrap(), vec![0, 1, 2], "in the order they asked");
            // a run waiting as the engine stops: none, and out of the line
            let held = slots.take(|| false).expect("a place free");
            let waiting = s.spawn(move || slots.take(|| stop.load(std::sync::atomic::Ordering::SeqCst)).is_none());
            assert!(within(|| slots.stats().waiting == 1));
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(waiting.join().unwrap(), "a stop ends the wait with no place");
            assert_eq!(slots.stats().waiting, 0);
            drop(held);
        });
        assert!(slots.take(|| false).is_some());
        let st = slots.stats();
        assert_eq!((st.running, st.max_running, st.limit), (0, 1, 1));
        assert!(st.slot_wait.n >= 3, "{st:?}");
    }

    /// Outside a burst the places drop to the fast path's while it merges or sends, many times a second: the runs
    /// going keep theirs, and none ends its hold early for it.
    #[test]
    fn lane_runs_keep_their_place_when_the_fast_path_merges_outside_a_burst() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let active = Arc::new(AtomicUsize::new(0));
        let burst = Arc::new(crate::live::Burst::default());
        let slots = LaneSlots::with_runs(4, active.clone(), burst);
        slots.idle_limit.store(8, Ordering::SeqCst);
        let held: Vec<_> = (0..8).map(|_| slots.take(|| false).expect("a place")).collect();
        active.store(1, Ordering::SeqCst);
        assert_eq!(slots.limit(), 4);
        assert!(!slots.over(), "over with no burst");
        assert!(held.iter().all(|p| !slots.give_back_if_over(p)), "given back with no burst");
        assert_eq!((slots.stats().running, slots.stats().given_back), (8, 0));
    }

    /// Once the fast path is in a burst the runs going over its places give theirs back as they look: only as many as
    /// are over, each once; a place given back is not counted off again as its run ends, and a run asked for meanwhile
    /// waits for one of those still going.
    #[test]
    fn lane_runs_over_the_burst_limit_give_back_their_place() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let burst = Arc::new(crate::live::Burst::default());
        let slots = LaneSlots::with_runs(8, Arc::new(AtomicUsize::new(0)), burst.clone());
        slots.idle_limit.store(8, Ordering::SeqCst);
        let held: Vec<_> = (0..8).map(|_| slots.take(|| false).expect("a place")).collect();
        assert!(held.iter().all(|p| !slots.give_back_if_over(p)), "given back with no burst");
        burst.at.store(4, Ordering::SeqCst);
        burst.note(4);
        assert_eq!(slots.limit(), 2);
        assert_eq!(held.iter().filter(|p| slots.give_back_if_over(p)).count(), 6);
        // (asked again: those that gave theirs back say so, the two others go on)
        assert_eq!(held.iter().filter(|p| slots.give_back_if_over(p)).count(), 6);
        let st = slots.stats();
        assert_eq!((st.running, st.given_back, st.burst, st.burst_limit), (2, 6, true, 2), "{st:?}");
        let (gave, kept): (Vec<_>, Vec<_>) = held.into_iter().partition(|p| p.given_back.get());
        let slots = &slots;
        std::thread::scope(|s| {
            let waiter = s.spawn(move || slots.take(|| false).is_some());
            assert!(within(|| slots.stats().waiting == 1));
            // the runs that gave their place back end: nothing counted off twice, no place freed
            drop(gave);
            std::thread::sleep(Duration::from_millis(100));
            let st = slots.stats();
            assert_eq!((st.running, st.waiting), (2, 1), "{st:?}");
            // one of the two still going ends: the run waiting has its place
            let mut kept = kept;
            drop(kept.pop());
            assert!(waiter.join().unwrap());
            drop(kept);
        });
        assert_eq!(slots.stats().running, 0);
    }

    /// An engine with `n` cars, its background work on a runtime of its own (not started: the lanes alone run).
    fn cars_kit(n: usize) -> (tempfile::TempDir, crate::Engine, Vec<CarId>, tokio::runtime::Runtime) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = std::sync::Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let cars = (0..n)
            .map(|i| {
                db.create_car(model::Car {
                    id: 0,
                    name: format!("Car {i}"),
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
                .id
            })
            .collect();
        let e = crate::Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default());
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        *crate::lock(&e.inner.handle) = Some(rt.handle().clone());
        (dir, e, cars, rt)
    }

    /// Three times as many cars' lanes as the places for them, all asked for at once: never more than the places run
    /// at once, the others wait their turn, and every lane ends with its work done.
    #[test]
    fn no_more_lanes_than_their_places_run_at_once_and_every_one_ends() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (_dir, e, cars, _rt) = cars_kit(6);
        let cap = 2;
        e.lane_slots_for_tests(cap);
        let (now, most, runs) =
            (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        {
            let (now, most, runs) = (now.clone(), most.clone(), runs.clone());
            e.lane_slot_hook_for_tests(Some(Arc::new(move |_| {
                let n = now.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(n, Ordering::SeqCst);
                runs.fetch_add(1, Ordering::SeqCst);
                // (each run holds its place a while: the others are asked for meanwhile)
                std::thread::sleep(Duration::from_millis(150));
                now.fetch_sub(1, Ordering::SeqCst);
            })));
        }
        for &car in &cars {
            e.lane_dirty_soon(car);
        }
        assert!(within(|| cars.iter().all(|&c| !e.lane_busy_for_tests(c))), "every lane ends");
        e.lane_slot_hook_for_tests(None);
        assert_eq!(most.load(Ordering::SeqCst), cap as usize, "never more than the places at once");
        // (each car's run of its windows, then the look that finds nothing more)
        assert!(runs.load(Ordering::SeqCst) >= cars.len(), "{runs:?}");
        assert_eq!(e.inner.outstanding.load(Ordering::SeqCst), 0, "every lane's work counted done");
        let st = e.lane_stats();
        assert_eq!((st.limit, st.running, st.waiting, st.max_running), (cap, 0, 0, cap), "{st:?}");
        assert!(st.slot_wait.n >= 1, "the others waited their turn: {st:?}");
    }

    /// A car's lane begins no run while a live merge or send of the car waits for its store (or reads it): it goes
    /// once that is done, and the wait is counted.
    #[test]
    fn a_lane_lets_its_cars_live_send_waiting_on_the_store_go_first() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let (_dir, e, cars, _rt) = cars_kit(1);
        let car = cars[0];
        let began = Arc::new(AtomicBool::new(false));
        {
            let began = began.clone();
            e.lane_slot_hook_for_tests(Some(Arc::new(move |_| began.store(true, Ordering::SeqCst))));
        }
        let waiting = e.inner.live.waiting_on_car(car);
        e.lane_dirty_soon(car);
        // (once the lane waits for it, however long its thread took to start)
        assert!(within(|| e.inner.live.lanes_waiting.load(Ordering::SeqCst) > 0), "the lane never waited");
        std::thread::sleep(Duration::from_millis(300));
        assert!(!began.load(Ordering::SeqCst), "the lane began while the car's live send waited on its store");
        assert_eq!(e.lane_stats().running, 0, "the lane took a place while it waited");
        drop(waiting);
        assert!(within(|| !e.lane_busy_for_tests(car)), "the lane ends");
        assert!(began.load(Ordering::SeqCst));
        e.lane_slot_hook_for_tests(None);
        let st = e.lane_stats();
        assert!(st.live_first_wait.n >= 1 && st.live_first_wait.max_us >= 300_000, "{st:?}");
    }

    /// While the fast path has no merge or send under way, the lanes take up to their places while idle; once it has
    /// one, no more than their places for then: a run asked for then waits until one of those ends.
    #[test]
    fn the_lanes_take_more_places_while_the_fast_path_has_nothing_under_way() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let active = Arc::new(AtomicUsize::new(0));
        let slots = LaneSlots::with_runs(2, active.clone(), Arc::default());
        slots.idle_limit.store(3, Ordering::SeqCst);
        let held: Vec<_> = (0..3).map(|_| slots.take(|| false).expect("a place while idle")).collect();
        assert_eq!(slots.stats().running, 3);
        active.fetch_add(1, Ordering::SeqCst);
        let slots = &slots;
        std::thread::scope(|s| {
            let got = s.spawn(move || slots.take(|| false).is_some());
            assert!(within(|| slots.stats().waiting == 1));
            let mut held = held;
            // (3 going, 2 the places with the fast path busy: one ending leaves none free)
            drop(held.pop());
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(slots.stats().waiting, 1, "{:?}", slots.stats());
            drop(held.pop());
            assert!(got.join().unwrap());
            drop(held);
        });
        let st = slots.stats();
        assert_eq!((st.limit, st.idle_limit, st.running, st.max_running), (2, 3, 0, 3), "{st:?}");
    }

    /// A lane that has its place while a send of its car's Now is under way waits for the send to end before it
    /// holds the car, and the wait is counted.
    #[test]
    fn a_lane_with_its_place_lets_its_cars_send_under_way_end_first() {
        use std::sync::Arc;
        let (_dir, e, cars, _rt) = cars_kit(1);
        let car = cars[0];
        {
            let e2 = e.clone();
            e.lane_slot_hook_for_tests(Some(Arc::new(move |car| {
                // (a send begun as the lane took its place: under way 200 ms)
                let (tx, rx) = std::sync::mpsc::channel();
                let e3 = e2.clone();
                std::thread::spawn(move || {
                    let w = e3.inner.live.waiting_on_car(car);
                    let _ = tx.send(());
                    std::thread::sleep(Duration::from_millis(200));
                    drop(w);
                });
                let _ = rx.recv();
            })));
        }
        e.lane_dirty_soon(car);
        assert!(within(|| !e.lane_busy_for_tests(car)), "the lane ends");
        e.lane_slot_hook_for_tests(None);
        let st = e.lane_stats();
        assert!(st.send_yield.n >= 1 && st.send_yield.max_us >= 150_000, "{st:?}");
    }

    /// A lane with nothing left goes at once without waiting its turn: with every place held, a lane whose work was
    /// taken already never queues for one.
    #[test]
    fn a_lane_with_nothing_left_goes_without_waiting_for_a_place() {
        let (_dir, e, cars, _rt) = cars_kit(1);
        let car = cars[0];
        e.lane_slots_for_tests(2);
        let slots = &e.inner.lanes.slots;
        let held = (slots.take(|| false).unwrap(), slots.take(|| false).unwrap());
        // (a lane in the map with nothing in it, as one whose last run took the rest; run on a thread of its own, so a
        // lane that waits for a place fails the test rather than hang it)
        crate::lock(&e.inner.lanes.map).insert(car, super::Lane::default());
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        {
            let e = e.clone();
            std::thread::spawn(move || {
                e.lane_run(car);
                let _ = done_tx.send(());
            });
        }
        let went = done_rx.recv_timeout(Duration::from_secs(10)).is_ok();
        // (a lane left waiting goes once the engine stops)
        if !went {
            e.stopping();
        }
        assert!(went, "the lane waited for a place: {:?}", e.lane_stats());
        assert!(!e.lane_busy_for_tests(car), "the lane did not go");
        let st = e.lane_stats();
        assert_eq!((st.waiting, st.slot_wait.n), (0, 0), "the lane waited for a place: {st:?}");
        drop(held);
    }
}
