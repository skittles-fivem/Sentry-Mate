//! The pack's own readings of the days ([`super::battery`]'s day readings), worked out ahead in the background so a
//! battery answer finds them done and decodes no log while it answers.
//!
//! - **A fill** ([`start`]) works out every record day of a car whose reading is missing or stale (its newest logs
//!   changed), newest day first, on all cores, as an answer would (and kept as an answer keeps it). It runs once the
//!   engine is idle after a start, again every [`PASS_EVERY`] when idle, and whenever an answer needed a day not done.
//! - **The logs' own readings** are kept too ([`NS`], per record day, the newest few logs of the day): a day whose
//!   newest log changed, but whose reading comes from a log read before, is worked out without decoding.
//! - **An answer** first runs as one that may not decode ([`light`]): when every day it needs is done, it answers so,
//!   without waiting for a turn; else it asks for a fill, waits for it (a while), and tries once more; only past that
//!   does it decode what it needs itself, in its turn (the web side's `heavy`).

use super::battery::PackReading;
use crate::{Engine, Result, lock, records};
use model::CarId;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// The key/value namespace of the logs' pack readings, per record day.
pub const NS: &str = "battery-logs";
/// Logs of a day whose readings are kept (the newest; the battery pages look at the newest 3).
const KEEP: usize = 6;
/// How often an idle engine looks for days to work out (the logs of a day change as they arrive).
pub const PASS_EVERY: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DayLogs {
    logs: BTreeMap<String, LogPack>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LogPack {
    /// The log's record when it was decoded (`LogEntry::done_ms`).
    done_ms: u64,
    /// The DBC set it was decoded with.
    profile: String,
    /// Where its data ends (to keep the newest).
    end_ms: u64,
    reading: PackReading,
}

fn key(car: CarId, day: u32) -> String {
    format!("car/{car}/day/{day}")
}

/// A day's kept log readings.
pub(crate) struct Kept(DayLogs);

impl Kept {
    pub(crate) fn read(e: &Engine, car: CarId, day: u32) -> Result<Kept> {
        Ok(Kept(records::kept::<DayLogs>(e.db(), NS, &key(car, day))?.unwrap_or_default()))
    }

    /// The reading of log `name` as recorded at `done_ms`, decoded with the DBC set `profile`.
    pub(crate) fn get(&self, name: &str, done_ms: u64, profile: &str) -> Option<PackReading> {
        self.0.logs.get(name).filter(|l| l.done_ms == done_ms && l.profile == profile).map(|l| l.reading.clone())
    }
}

/// Keeps log `name`'s reading on record day `day` (the newest [`KEEP`] of the day are kept).
#[allow(clippy::too_many_arguments)]
pub(crate) fn keep(
    e: &Engine,
    car: CarId,
    day: u32,
    name: &str,
    done_ms: u64,
    profile: &str,
    end_ms: u64,
    reading: PackReading,
) -> Result<()> {
    let k = key(car, day);
    let mut d = records::kept::<DayLogs>(e.db(), NS, &k)?.unwrap_or_default();
    d.logs.insert(name.to_string(), LogPack { done_ms, profile: profile.to_string(), end_ms, reading });
    if d.logs.len() > KEEP {
        let mut by: Vec<(u64, String)> = d.logs.iter().map(|(n, l)| (l.end_ms, n.clone())).collect();
        by.sort_unstable_by(|a, b| b.cmp(a));
        let gone: Vec<String> = by.into_iter().skip(KEEP).map(|(_, n)| n).collect();
        if gone.iter().any(|n| n == name) {
            // older than the day's newest: never looked at
            return Ok(());
        }
        for n in gone {
            d.logs.remove(&n);
        }
    }
    records::put(e.db(), NS, &k, &d)
}

// ---------------------------------------------------------------- answers that may not decode

thread_local! {
    /// `None`: decoding allowed; `Some(needed)`: not, and whether something needed it.
    static LIGHT: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Runs `f` (a battery answer, on this thread) so that it decodes no log: a day it would decode ends it with an
/// error instead. Also answers whether that happened (then `f`'s answer is not one to give).
pub fn light<R>(f: impl FnOnce() -> R) -> (R, bool) {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            LIGHT.with(|l| l.set(self.0));
        }
    }
    let restore = Restore(LIGHT.with(|l| l.replace(Some(false))));
    let r = f();
    let needed = LIGHT.with(|l| l.get()).unwrap_or(false);
    drop(restore);
    (r, needed)
}

/// Whether the query on this thread may decode a log now (else it is noted that it needed to).
pub(crate) fn may_decode() -> bool {
    LIGHT.with(|l| match l.get() {
        None => true,
        Some(_) => {
            l.set(Some(true));
            false
        }
    })
}

/// The error a query that may not decode ends with when it needed to.
pub(crate) fn not_done() -> super::QueryError {
    super::QueryError::Engine(crate::Error::Store("the pack's readings of a day are not worked out yet".into()))
}

// ---------------------------------------------------------------- the fill

/// The cars whose fill is asked for: one fill thread works them out one car at a time, in the order asked (a car asked
/// for again while it waits goes first: an answer waits for it).
#[derive(Default)]
pub(crate) struct Fills {
    state: Mutex<FillState>,
    done: Condvar,
    /// Rounds of [`passes`] that asked for every car's fill.
    passes: std::sync::atomic::AtomicU64,
    /// Days whose working out a fill began (tests).
    days_begun: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct FillState {
    /// The cars waiting or being worked out, and whether another fill was asked for while one ran.
    running: HashMap<CarId, bool>,
    /// The cars waiting, in order.
    queue: VecDeque<CarId>,
    /// Whether the fill thread runs.
    worker: bool,
    /// The fill thread waits before its next car (tests: a stop while cars wait), and whether it waits now.
    held: bool,
    parked: bool,
    /// The working out of this car's record day panics (tests).
    panic_at: Option<(CarId, u32)>,
    /// Each day's working out waits once begun, until let go or the engine is stopping (tests: a stop meanwhile).
    hold_day: bool,
}

/// Starts working out `car`'s days in the background; one already running for it runs once more after. The work is
/// done on a thread of its own ([`Engine::background`]), never on the engine runtime's blocking threads: it reads
/// stored logs, which a lane holding a car reads too, and must never wait for threads it would hold itself. Nothing
/// starts once the engine is stopping, and the fill thread ends at its next day then, the cars waiting let go
/// ([`Engine::stop_writers`] waits for it): the data folder may change once the engine stopped.
pub fn start(e: &Engine, car: CarId) {
    let Ok(handle) = e.handle() else { return };
    let writer = {
        let mut st = lock(&e.inner.packs.state);
        if e.is_stopping() {
            return;
        }
        if st.running.contains_key(&car) {
            if let Some(i) = st.queue.iter().position(|&c| c == car) {
                // waiting still: asked again (an answer waits for it), it goes first
                st.queue.remove(i);
                st.queue.push_front(car);
            } else {
                // being worked out: once more after
                st.running.insert(car, true);
            }
            return;
        }
        st.running.insert(car, false);
        st.queue.push_back(car);
        if st.worker {
            return;
        }
        let Some(writer) = e.writer() else {
            // (stopping meanwhile)
            let_go(&mut st, &e.inner.packs.done);
            return;
        };
        st.worker = true;
        writer
    };
    let e = e.clone();
    Engine::background(&handle, "pack-fill", move || fills(&e, writer));
}

/// No car waits or is worked out any longer (the engine is stopping): whoever waits for one is let go.
fn let_go(st: &mut FillState, done: &Condvar) {
    st.queue.clear();
    st.running.clear();
    st.worker = false;
    done.notify_all();
}

/// The fill thread: works out the cars asked for, one at a time, until none waits, or the engine is stopping.
fn fills(e: &Engine, _writer: crate::Writer) {
    loop {
        let car = {
            let mut st = lock(&e.inner.packs.state);
            while st.held && !e.is_stopping() {
                st.parked = true;
                st =
                    e.inner.packs.done.wait_timeout(st, HELD_LOOK).unwrap_or_else(std::sync::PoisonError::into_inner).0;
            }
            st.parked = false;
            if e.is_stopping() {
                let_go(&mut st, &e.inner.packs.done);
                return;
            }
            match st.queue.pop_front() {
                Some(car) => car,
                None => {
                    st.worker = false;
                    return;
                }
            }
        };
        loop {
            // (a car whose fill panics is that car's failure alone: the thread goes on with the cars waiting)
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fill(e, car))) {
                Ok(Err(_)) if e.is_stopping() => {}
                Ok(Err(err)) => tracing::warn!("car {car}: the pack's readings: {err}"),
                Ok(Ok(())) => {}
                Err(p) => tracing::error!("car {car}: the pack's readings: {}", panic_words(p.as_ref())),
            }
            let mut st = lock(&e.inner.packs.state);
            if st.running.get(&car) == Some(&true) && !e.is_stopping() {
                st.running.insert(car, false);
                continue;
            }
            st.running.remove(&car);
            e.inner.packs.done.notify_all();
            break;
        }
    }
}

/// What a panic said.
pub(crate) fn panic_words(p: &(dyn std::any::Any + Send)) -> String {
    let msg = p.downcast_ref::<&str>().map(|s| (*s).to_string()).or_else(|| p.downcast_ref::<String>().cloned());
    format!("panicked: {}", msg.as_deref().unwrap_or("no message"))
}

/// How often a held fill thread looks whether it is let go.
const HELD_LOOK: Duration = Duration::from_millis(20);

/// Holds the fill thread before its next car, or lets it go on (tests: a stop while cars wait).
#[doc(hidden)]
pub fn hold(e: &Engine, held: bool) {
    lock(&e.inner.packs.state).held = held;
    e.inner.packs.done.notify_all();
}

/// Rounds of [`passes`] that asked for every car's fill since the start (tests: none asks again for a while after one).
#[doc(hidden)]
pub fn passes_done(e: &Engine) -> u64 {
    e.inner.packs.passes.load(std::sync::atomic::Ordering::SeqCst)
}

/// Whether the fill thread runs, and whether it is held now (tests).
#[doc(hidden)]
pub fn filling(e: &Engine) -> (bool, bool) {
    let st = lock(&e.inner.packs.state);
    (st.worker, st.parked)
}

/// A fill began working out `car`'s record day `d` (tests: counted, made to panic or held there).
#[allow(clippy::panic)]
fn day_begun(e: &Engine, car: CarId, d: u32) {
    e.inner.packs.days_begun.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let (panics, mut held) = {
        let st = lock(&e.inner.packs.state);
        (st.panic_at == Some((car, d)), st.hold_day)
    };
    if panics {
        panic!("a made-up failure working out car {car}'s record day {d}");
    }
    while held && !e.is_stopping() {
        std::thread::sleep(HELD_LOOK);
        held = lock(&e.inner.packs.state).hold_day;
    }
}

/// Makes the working out of `car`'s record day panic (`None`: none), as a malformed log might (tests).
#[doc(hidden)]
pub fn panic_at(e: &Engine, at: Option<(CarId, u32)>) {
    lock(&e.inner.packs.state).panic_at = at;
}

/// Holds each day's working out once begun, or lets it go on (tests: a stop while a day is worked out).
#[doc(hidden)]
pub fn hold_day(e: &Engine, held: bool) {
    lock(&e.inner.packs.state).hold_day = held;
}

/// Days whose working out a fill began since the start (tests).
#[doc(hidden)]
pub fn days_begun(e: &Engine) -> u64 {
    e.inner.packs.days_begun.load(std::sync::atomic::Ordering::SeqCst)
}

/// Waits up to `wait` for `car`'s fill to end (at once when none runs): whether it ended.
pub fn wait(e: &Engine, car: CarId, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    let mut st = lock(&e.inner.packs.state);
    while st.running.contains_key(&car) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        st = e.inner.packs.done.wait_timeout(st, left).unwrap_or_else(std::sync::PoisonError::into_inner).0;
    }
    true
}

/// Fills every car once the engine is idle after a start, then again every [`PASS_EVERY`] when idle.
pub(crate) async fn passes(e: Engine) {
    loop {
        e.idle().await;
        if let Ok(cars) = super::all_cars(&e) {
            for car in cars {
                start(&e, car);
            }
        }
        e.inner.packs.passes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(PASS_EVERY).await;
    }
}

/// At most this many threads work out one car's days at once (besides the engine's workers: a fill is background
/// work, and every one of its threads reads stored logs).
const FILL_THREADS: usize = 4;

/// Every record day's pack reading of `car`, newest day first, on a few threads: each worked out (and kept) as an
/// answer would; a day done already costs reading its record.
fn fill(e: &Engine, car: CarId) -> Result<()> {
    let Some(c) = e.db().car(car)? else { return Ok(()) };
    let days: Vec<u32> = records::meta(e.db(), car)?.days.into_iter().rev().collect();
    let cap = e.inner.opts.workers.clamp(1, FILL_THREADS);
    let threads =
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get).min(cap).min(days.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed: Mutex<Option<String>> = Mutex::new(None);
    let work = || {
        loop {
            // (the engine stopping: no further day; the one being decoded stops too, keeping nothing)
            if e.is_stopping() {
                return;
            }
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(&d) = days.get(i) else { return };
            // (a day that fails, a log of it not read or its working out panicking, is that day's failure alone:
            // nothing is kept for it, the next fill tries it again, and the other days are worked out still)
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::decoding::with_cancel(e.inner.stopping.clone(), || {
                    day_begun(e, car, d);
                    super::battery::day_pack_all_read(e, &c, d)
                })
            }));
            match r {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => *lock(&failed) = Some(format!("record day {d}: {err}")),
                Err(p) => *lock(&failed) = Some(format!("record day {d}: {}", panic_words(p.as_ref()))),
            }
        }
    };
    std::thread::scope(|sc| {
        // (a thread the system will not start is one fewer: with none, this thread works the days out)
        let started = (0..threads)
            .filter(|_| std::thread::Builder::new().name("pack-fill-day".into()).spawn_scoped(sc, work).is_ok())
            .count();
        if started == 0 {
            work();
        }
    });
    match lock(&failed).take() {
        Some(err) => Err(crate::Error::Store(err)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_light_query_notes_the_decoding_it_needed_and_decodes_nothing() {
        assert!(may_decode(), "outside, a query decodes");
        let ((), needed) = light(|| ());
        assert!(!needed);
        let (may, needed) = light(may_decode);
        assert!(!may && needed);
        // nested: the outer one sees the inner one's need only through its own calls
        let ((inner, may), outer) = light(|| (light(may_decode).1, may_decode()));
        assert!(inner && !may && outer);
        assert!(may_decode(), "restored after");
    }
}
