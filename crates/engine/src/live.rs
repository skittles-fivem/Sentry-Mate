//! The live fast path: a car's Now brought up to date the moment new data arrives, without waiting for the car's
//! history.
//!
//! The history pipeline works on a car one piece at a time under the car's lock (a log, an input's data, a build of
//! the stored API data, a rebuild, a comparison of the stored logs), and heavy work (a long build, a rebuild) can
//! hold that lock for a long time. What the car's Now needs from new data does not depend on that history: the
//! newest values of an uploaded log (its frames decoded), an API input's newest samples, TeslaFi's or local
//! TeslaMate's values. So each is also handed here as it arrives, and a thread of its own (not one of the background
//! threads, which run below the server's others) merges it into the car's Now under the car's small Now lock only
//! ([`Engine::now_lock`], never the car's lock) and sends the Now on the live stream at once.
//!
//! The merge is the one the pipeline makes ([`Engine::note_now_from`]: each value keeps when it was recorded and
//! the newest wins), so the pipeline's slower pass over the same data later changes nothing, and an older log it
//! works on afterwards cannot move a value back. The log's reading is kept for the pipeline, which then does not
//! decode the log again ([`Live::take_reading`]).
//!
//! Only the newest log told of each CAN key waits here: a backlog uploaded at once is read once, newest first, and
//! a log older than the car's Now by more than [`OLD_LOG_MS`] is not read at all (its values cannot be the newest).
//!
//! No car waits for another: each car's data is merged by a thread of the car's own, in the order it came, and its
//! Now sent by another thread of the car's own (sends of a car that come while one is under way are one), so a car
//! whose Now lock or store long work holds keeps only its own Now waiting, and a slow send never holds back a merge.
//! A thread runs only while its car has something to do. And the Now sent ([`query::now::shown_view_live`]) never
//! waits long for the car's store either: a read of it that long work keeps waiting past [`LIVE_STORE_WAIT`] gives
//! what that read last gave for the same question, or nothing ([`Engine::live_read`]), and the Now is sent again
//! once the store may answer. A send's reads share one deadline for their waits ([`SEND_DEADLINE`],
//! [`live_reads_until`]): past it a read takes the store only when it is free at once, and gives what it gave before
//! only when other work holds it, so a send waits out held stores 300 ms in all, not a wait for each read. A free
//! store is never refused: reads that are slow themselves (a big day read whole) are all made, the send takes as long
//! as they do, and it is not sent again for them. The merge itself reads the car's store only before it takes the car's
//! Now lock, never under it ([`Engine::note_now_from`]), and no other holder of that lock reads or writes the car's
//! store under it: so long work that holds the store keeps no Now lock waiting.
//!
//! Threads: a car has at most two of the fast path's at once, one merging its data and one sending its Now, each
//! started by the first piece of data (or send) of a burst. Once the car has nothing more for it, a thread waits
//! [`LINGER`] for more (woken by it at once) before it goes, so a car whose data comes every second or so keeps the
//! same two threads, never one started and ended per piece. So at most twice as many as the cars with live data in
//! the last few seconds (512 with 256 cars sending, a few hundred KB each, nearly all of it never touched, all asleep
//! between pieces), and none a few seconds after no car sends anything. The logs those threads decode take turns, at
//! most the machine's cores at once ([`Live::decode_slot`]), so a burst of every car's logs never has a minute's
//! frames and samples of each in memory at once. A waiting thread holds neither the engine nor
//! a place among its writers: a stop never waits for it, and it goes within [`LOOK_EVERY`] of one. One thread drains
//! the logs told to their cars, and the Overview's tick ([`crate::live_tick`]) is one more.
//!
//! Background work that sends a car's Now itself (an input's values kept, a rebuild's end) makes it with the same
//! reads that do not wait long ([`Engine::emit_now`]), and has the car's sending thread send it again once the store
//! may answer: it never waits a long hold out on one of the few background threads, nor sends a Now made before the
//! hold after the newer ones sent meanwhile.
//!
//! [`query::now::shown_view_live`]: crate::query::now::shown_view_live

use crate::records;
use crate::{Engine, Inner, Result, lock};
use model::{CarId, Input, Sample};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// How long a car's merging or sending thread waits for more once the car has nothing for it, before it goes.
const LINGER: Duration = Duration::from_secs(3);
/// A thread waiting for more looks this often whether the engine is stopping or gone.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// A lane waiting for its car's live merge or send to go first ([`Live::wait_not_busy`]) looks this often at what
/// does not wake it (other work waiting for the car as live work does, the engine stopping).
const LANE_LOOK_EVERY: Duration = Duration::from_millis(50);

/// How long a read of a car's store for its Now on the live stream or a page waits for other work that holds the
/// store (a long build writing or reading it): past it, what the read last gave is used, or nothing
/// ([`Engine::live_read`]), and the store counts as held for [`KEPT_SENT_AGAIN`].
pub(crate) const LIVE_STORE_WAIT: Duration = Duration::from_millis(200);
/// While a car's store counts as held (a read waited all of [`LIVE_STORE_WAIT`] for it a moment ago), a read for the
/// car's Now waits this long at most: the few ms a log's write or a page's read holds it are waited out, long work
/// is not. A miss with this wait never makes the store count as held any longer.
const LIVE_STORE_TRY: Duration = Duration::from_millis(20);
/// The Overview's live tick sends every car's Now in turn on one thread ([`crate::live_tick`]): its reads of a car's
/// store wait this long at most (and not at all while the store counts as held), so a car whose store long work holds
/// costs the other cars' Nows of the tick no more than this.
const TICK_STORE_WAIT: Duration = Duration::from_millis(20);
/// The gap that joins two seconds of a drive or charge the newest values show into one going on ([`Live::activity`]);
/// past it, the next is another.
pub(crate) const JOIN_GAP_MS: u64 = 120_000;
/// As [`JOIN_GAP_MS`] for two readings of an API input, while the car charges and while it drives: it reads the car as
/// often as an admin set it to, down to once in half an hour while the car charges and in ten minutes while it drives,
/// and any reading of it in between would have shown another state.
const API_JOIN_GAP_MS: (u64, u64) = (timeline::API_HOLD_MOST_MS, 15 * 60_000);
/// A Now sent with what reads of the car's store last gave (the store was held) is sent again this long after.
const KEPT_SENT_AGAIN: Duration = Duration::from_secs(1);
/// One send of a car's Now ([`Engine::live_emit`], [`Engine::emit_now`]) gives all its reads of the car's store this
/// long together to wait for it ([`live_reads_until`]), not [`LIVE_STORE_WAIT`] each: past it a read of a store
/// other work holds gives what it last gave (or nothing) at once, and the Now is sent again [`KEPT_SENT_AGAIN`] later
/// (a free store is still read). Its values are the durable Now's
/// (stored before the send: never stale); only what its history says (spans, a drive or charge going on) may lag.
pub(crate) const SEND_DEADLINE: Duration = Duration::from_millis(300);
/// Once a read of the Overview's tick waited all of [`TICK_STORE_WAIT`] for a car's store (a miss without waiting
/// never renews it), the tick reads that store without waiting at all for this long ([`Live::tick_held`]): with many cars'
/// stores held at once (the logs compared at a start, a rebuild of every car) the tick pays each its wait once, not on
/// every tick.
const TICK_HELD: Duration = Duration::from_secs(5);
/// A value kept from a read made for one moment stands in for a read made for another only this close to it (ms).
const KEPT_AT_SLACK_MS: u64 = 5 * 60_000;

/// Who makes a car's Now, as its reads of the car's store wait ([`live_reads`], [`Engine::live_read`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Maker {
    /// The fast path (a merge, a send) or a page: waits up to [`LIVE_STORE_WAIT`] (up to [`LIVE_STORE_TRY`] while the
    /// store counts as held).
    Now,
    /// The Overview's live tick: up to [`TICK_STORE_WAIT`] (not at all while the store counts as held).
    Tick,
}

impl Maker {
    /// The wait of a read: while the store does not count as held, and while it does.
    fn waits(self) -> (Duration, Duration) {
        match self {
            Maker::Now => (LIVE_STORE_WAIT, LIVE_STORE_TRY),
            Maker::Tick => (TICK_STORE_WAIT, Duration::ZERO),
        }
    }
}

thread_local! {
    /// This thread makes a car's Now for the live stream or a page: its reads of the car's store wait only so long
    /// ([`live_reads`]).
    static LIVE_READS: std::cell::Cell<Option<Maker>> = const { std::cell::Cell::new(None) };
    /// A read on this thread did not wait for the store and gave what it last gave, or nothing, since
    /// [`live_reads`] began.
    static KEPT_USED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The reads on this thread that gave nothing (nothing kept answered them) since [`live_reads`] began, by name.
    static BLANKS: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
    /// While a send of a car's Now is measured on this thread ([`Engine::live_emit`]): how long each of its reads
    /// ([`Engine::live_read`]) held the car's store, by name (µs).
    static READS_HELD: std::cell::RefCell<Option<BTreeMap<&'static str, u64>>> =
        const { std::cell::RefCell::new(None) };
    /// The deadline of the send of a car's Now made on this thread ([`live_reads_until`]).
    static DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    /// While a send of cars' Nows runs on this thread ([`tails_after`]): the cars whose read of when their state word
    /// changes next waits for its end.
    static TAILS: std::cell::RefCell<Option<Vec<CarId>>> = const { std::cell::RefCell::new(None) };
    /// While a send of a car's Now is measured on this thread ([`Engine::live_emit`]): the logs it decoded for the
    /// car's build, and the build's day records it wrote ([`SendSpent::build_decoded`]).
    static BUILD_IN_SEND: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
}

/// A log decoded for the car's build ([`crate::query::vehicle`]): counted when it is done inside a send of a car's Now
/// ([`SendSpent::build_decoded`]), else nothing.
pub(crate) fn note_build_decoded() {
    BUILD_IN_SEND.with(|c| {
        if let Some((d, w)) = c.get() {
            c.set(Some((d + 1, w)));
        }
    });
}

/// A build's day record written ([`crate::query::vehicle`]): counted when it is done inside a send of a car's Now
/// ([`SendSpent::build_written`]), else nothing.
pub(crate) fn note_build_written() {
    BUILD_IN_SEND.with(|c| {
        if let Some((d, w)) = c.get() {
            c.set(Some((d, w + 1)));
        }
    });
}

/// `f`, counting the build's decodes and writes it makes on this thread ([`note_build_decoded`],
/// [`note_build_written`]): what it gave, and those counts. The thread's count from before is put back even when `f`
/// panics (a piece's panic is caught and its thread goes on: [`run_piece`]). Also the tests' count of what bringing a
/// car's build up to date wrote ([`Engine::build_fresh_for_tests`]).
pub(crate) fn counting_build<R>(f: impl FnOnce() -> R) -> (R, (u64, u64)) {
    struct Back(Option<(u64, u64)>);
    impl Drop for Back {
        fn drop(&mut self) {
            let counts = BUILD_IN_SEND.replace(self.0).unwrap_or_default();
            if let Some((d, w)) = self.0 {
                BUILD_IN_SEND.set(Some((d + counts.0, w + counts.1)));
            }
        }
    }
    let back = Back(BUILD_IN_SEND.replace(Some((0, 0))));
    let r = f();
    let counts = BUILD_IN_SEND.get().unwrap_or_default();
    drop(back);
    (r, counts)
}

/// The CPU time this thread has used (µs; `None` where the system does not say).
pub(crate) fn thread_cpu_us() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        let us = u64::try_from(t.tv_sec).ok()?.saturating_mul(1_000_000) + u64::try_from(t.tv_nsec).ok()? / 1_000;
        Some(us)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// When a log told reached each step of the fast path ([`LogStages`]): carried with it from the upload judge to the
/// send that puts its values on the live stream.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LogMark {
    /// When it arrived (ms), and when the upload judge told the fast path of it (ms, and the same moment as an
    /// instant: the steps after are timed from it).
    arrived_ms: u64,
    told_ms: u64,
    told: Instant,
    drained: Option<Instant>,
    merge_started: Option<Instant>,
    decode_started: Option<Instant>,
    decoded: Option<Instant>,
    merged: Option<Instant>,
}

impl LogMark {
    fn told(arrived_ms: u64) -> LogMark {
        LogMark {
            arrived_ms,
            told_ms: crate::now_ms(),
            told: Instant::now(),
            drained: None,
            merge_started: None,
            decode_started: None,
            decoded: None,
            merged: None,
        }
    }
}

/// The logs a car's merged values came from, waiting for the next send of its Now at most: past it the oldest is not
/// timed ([`LiveStats::log_stages`]).
const MARKS_KEPT: usize = 16;

/// [`live_reads`] for one send of a car's Now: all its reads' waits for the car's store (held by other work) end by
/// `deadline` together. A read waits for the store only until then; once it has passed, a read takes the store only
/// when it is free at once, and gives what it last gave (or nothing) only when other work holds it
/// ([`db::waiting_at_most_by`]). A free store is never refused: a send whose reads are slow themselves (a big day
/// read whole) makes every read all the same, takes as long as they do, and is not sent again for it.
pub(crate) fn live_reads_until<R>(deadline: Instant, f: impl FnOnce() -> R) -> (R, bool) {
    struct Back(Option<Instant>);
    impl Drop for Back {
        fn drop(&mut self) {
            DEADLINE.set(self.0);
        }
    }
    let outer = DEADLINE.get();
    let _back = Back(outer);
    DEADLINE.set(Some(outer.map_or(deadline, |o| o.min(deadline))));
    live_reads(f)
}

/// How long a read of the car's store for a Now may wait for it (`wait`: its maker's), cut to what is left of the
/// send's deadline ([`live_reads_until`]; none once that has passed: the store taken only when free at once), and
/// whether the wait was cut (a miss with a cut wait never makes the store count as held: it did not wait all of its
/// maker's wait).
fn wait_left(wait: Duration) -> (Duration, bool) {
    let Some(d) = DEADLINE.get() else { return (wait, false) };
    let left = d.saturating_duration_since(Instant::now());
    (wait.min(left), left < wait)
}

/// Whether the deadline of the send made on this thread has passed ([`live_reads_until`]).
fn deadline_past() -> bool {
    DEADLINE.get().is_some_and(|d| Instant::now() >= d)
}

/// Runs `f`, a send of cars' Nows: the reads of when each car's state word changes next that its stored Nows' sends
/// ask for ([`Engine::emit`]) are kept back, and the cars returned, to be read once the send is done
/// ([`Engine::state_timers`]): not in the send's time, its deadline nor its waits.
pub(crate) fn tails_after<R>(f: impl FnOnce() -> R) -> (R, Vec<CarId>) {
    struct Back(Option<Vec<CarId>>);
    impl Drop for Back {
        fn drop(&mut self) {
            TAILS.set(self.0.take());
        }
    }
    let mut back = Back(TAILS.replace(Some(Vec::new())));
    let r = f();
    let cars = TAILS.replace(back.0.take()).unwrap_or_default();
    (r, cars)
}

/// Within [`tails_after`]: the car's read of when its state word changes next kept back for after the send (true),
/// else false (to be made now).
pub(crate) fn defer_tail(car: CarId) -> bool {
    TAILS.with_borrow_mut(|t| match t {
        Some(cars) => {
            if !cars.contains(&car) {
                cars.push(car);
            }
            true
        }
        None => false,
    })
}

/// Runs `f` with no send's deadline on this thread ([`live_reads_until`]): its reads wait as their maker's do.
pub(crate) fn without_deadline<R>(f: impl FnOnce() -> R) -> R {
    struct Back(Option<Instant>);
    impl Drop for Back {
        fn drop(&mut self) {
            DEADLINE.set(self.0);
        }
    }
    let _back = Back(DEADLINE.replace(None));
    f()
}

/// Runs `f` as the maker of a car's Now for the live stream or a page: its reads of a car's store go through
/// [`Engine::live_read`] without waiting long. Returns what `f` returned and whether any read did not wait for the
/// store (held by other work) and gave what it gave before, or nothing.
pub(crate) fn live_reads<R>(f: impl FnOnce() -> R) -> (R, bool) {
    live_reads_as(Maker::Now, f)
}

/// Whether this thread makes a car's Now for the live stream or a page now ([`live_reads`]).
pub(crate) fn in_live_reads() -> bool {
    LIVE_READS.get().is_some()
}

/// [`live_reads`] for `maker`.
pub(crate) fn live_reads_as<R>(maker: Maker, f: impl FnOnce() -> R) -> (R, bool) {
    struct Back(Option<Maker>, bool, Vec<&'static str>);
    impl Drop for Back {
        fn drop(&mut self) {
            LIVE_READS.set(self.0);
            KEPT_USED.set(self.1);
            BLANKS.set(std::mem::take(&mut self.2));
        }
    }
    let back = Back(LIVE_READS.replace(Some(maker)), KEPT_USED.replace(false), BLANKS.take());
    let r = f();
    let kept = KEPT_USED.get();
    // (an outer maker learns of it too; past the outermost nothing is left on the thread: a thread that lives long,
    // as the Overview's tick's, never gathers the names of its blank reads)
    let outer = (back.0.is_some(), back.1);
    let blanks = BLANKS.take();
    drop(back);
    if outer.0 {
        KEPT_USED.set(outer.1 || kept);
        BLANKS.with_borrow_mut(|b| b.extend(blanks));
    }
    (r, kept)
}

/// [`live_reads`], also with the names of the reads that gave nothing (the store held, nothing kept that answers
/// them: [`Engine::live_read_or_blank`]).
pub(crate) fn live_reads_blanks<R>(f: impl FnOnce() -> R) -> (R, bool, Vec<&'static str>) {
    let ((r, blanks), kept) = live_reads(|| {
        let r = f();
        (r, BLANKS.with_borrow(Clone::clone))
    });
    (r, kept, blanks)
}

/// Notes, for the [`live_reads`] this thread is in (none: nothing to note), what reads made for it on another thread
/// gave ([`live_reads_blanks`] there): whether one gave what was kept, and the names of those that gave nothing, as
/// if they had been made here.
pub(crate) fn reads_made_for_this_thread(kept: bool, blanks: Vec<&'static str>) {
    if LIVE_READS.get().is_none() {
        return;
    }
    if kept {
        KEPT_USED.set(true);
    }
    BLANKS.with_borrow_mut(|b| b.extend(blanks));
}

/// What a read of a car's store for its Now is made for besides the car ([`Engine::live_read`]): a value kept from a
/// read made for something else never stands in for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ReadFor {
    /// What must be the same (the charge going on).
    pub(crate) same: Option<u64>,
    /// The moment it is read for: within [`KEPT_AT_SLACK_MS`].
    pub(crate) at_ms: Option<u64>,
}

impl ReadFor {
    /// Whether a value kept from a read made for `self` answers one made for `other`.
    fn answers(&self, other: &ReadFor) -> bool {
        self.same == other.same
            && match (self.at_ms, other.at_ms) {
                (None, None) => true,
                (Some(a), Some(b)) => a.abs_diff(b) <= KEPT_AT_SLACK_MS,
                _ => false,
            }
    }
}

/// A log that starts this much before the car's Now is not read for it (a backlog arriving: the pipeline has it).
pub(crate) const OLD_LOG_MS: u64 = 10 * 60_000;
/// Readings kept for the pipeline at most: twice the machine's cores, 64 at least, so the lanes that work on a burst
/// of every car's logs after the fast path find its readings rather than decode each log again (a minute's log is
/// about a megabyte packed); and never more than [`READINGS_BYTES_MAX`] of them, the oldest let go first.
fn readings_kept() -> usize {
    (2 * cores()).max(64)
}

/// The machine's cores, looked up once: on Linux each lookup reads the process's cgroup files, and the burst's mark
/// and the readings kept are asked for with the live queue's or the readings' lock held.
fn cores() -> usize {
    static CORES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get))
}
/// The readings kept for the pipeline hold this many bytes at most ([`readings_kept`]).
const READINGS_BYTES_MAX: usize = 128 << 20;

/// About the memory a reading kept holds: its stored bytes and its samples.
fn reading_bytes(read: &crate::ahead::Read) -> usize {
    let stored = match &read.stored {
        Ok(Some((bytes, _))) => bytes.len(),
        _ => 0,
    };
    let samples = match &read.decoded {
        Some(Ok(r)) => std::mem::size_of_val(r.samples.as_slice()),
        _ => 0,
    };
    stored + samples + 256
}

/// The logs read by the fast path kept for the pipeline ([`Live::take_reading`]): oldest first, each with its size
/// ([`reading_bytes`]), and the sizes' sum.
#[derive(Default)]
struct Readings {
    kept: VecDeque<(String, crate::ahead::Read, usize)>,
    bytes: usize,
}

/// The live pieces ready or running at once from which the fast path is in a burst ([`Burst`]): a quarter of the
/// machine's cores, 8 at least, so the API inputs' steady trickle of data never makes one.
fn burst_at() -> usize {
    (cores() / 4).max(8)
}
/// A burst ends once the live pieces stayed at a quarter of [`burst_at`] or fewer this long.
const BURST_LEAVE: Duration = Duration::from_millis(250);
/// Background work waiting out a burst looks again this often ([`Burst::wait_out`]).
const BURST_STEP: Duration = Duration::from_millis(20);
/// The full rebuild's decoding ahead waits out one burst this long at most ([`crate::ahead`]).
pub(crate) const BURST_HOLD_MAX: Duration = Duration::from_secs(2);
/// Compaction waits out one burst this long at most before a unit ([`crate::compact`]): a burst that seems never to
/// end (live pieces that never get few) never stops it for good.
pub(crate) const BURST_COMPACT_MAX: Duration = Duration::from_secs(60);

/// Milliseconds on a clock that never goes back, from its first use (never 0).
fn mono_ms() -> u64 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    u64::try_from(EPOCH.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX).saturating_add(1)
}

fn ms_of(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Whether the fast path is in a burst: every car's logs of the minute at once, its live pieces ready or running
/// ([`Live::note_pieces`]) at [`burst_at`] or more. Entered at once, left once they stayed at a quarter of that or
/// fewer for [`BURST_LEAVE`]. Meanwhile the cars' lanes run fewer at once, and those over give their place back
/// ([`crate::lane::LaneSlots`]), compaction starts no unit and the full rebuild's decoding ahead waits
/// ([`Burst::wait_out`]): every background write makes every live sync slower.
#[derive(Default)]
pub(crate) struct Burst {
    on: AtomicBool,
    /// Since when the live pieces are few ([`mono_ms`]; `0`: not few now).
    few_since: AtomicU64,
    /// The bursts entered since the start.
    entered: AtomicU64,
    /// How long background work waited out bursts, ms in all.
    held_ms: AtomicU64,
    /// Tests: the live pieces from which it is a burst (`0`: [`burst_at`]).
    pub(crate) at: AtomicU64,
    /// Tests: a burst whatever the pieces (`1`), none (`2`), or as they say (`0`).
    forced: AtomicU64,
}

impl Burst {
    fn at(&self) -> usize {
        match self.at.load(Ordering::SeqCst) {
            0 => burst_at(),
            n => usize::try_from(n).unwrap_or(usize::MAX),
        }
    }

    /// The live pieces ready or running now: a burst entered once they reach [`Burst::at`], and whether they are few.
    pub(crate) fn note(&self, pieces: usize) {
        let at = self.at();
        if pieces <= at / 4 {
            // (few since the first time they were seen few, not since the last)
            let _ = self.few_since.compare_exchange(0, mono_ms(), Ordering::SeqCst, Ordering::SeqCst);
        } else {
            self.few_since.store(0, Ordering::SeqCst);
        }
        // (on only once the few of before are forgotten: a look meanwhile, [`Burst::is_on`], which takes no lock, never
        // sees the burst on with the old few and leaves it at once)
        if pieces >= at && !self.on.swap(true, Ordering::SeqCst) {
            self.entered.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Whether the fast path is in a burst now (left here once the pieces stayed few for [`BURST_LEAVE`]).
    pub(crate) fn is_on(&self) -> bool {
        match self.forced.load(Ordering::SeqCst) {
            1 => return true,
            2 => return false,
            _ => {}
        }
        if !self.on.load(Ordering::SeqCst) {
            return false;
        }
        let few = self.few_since.load(Ordering::SeqCst);
        if few != 0 && mono_ms().saturating_sub(few) >= ms_of(BURST_LEAVE) {
            self.on.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// The bursts entered since the start.
    pub(crate) fn entered(&self) -> u64 {
        self.entered.load(Ordering::SeqCst)
    }

    /// How long background work waited out bursts, ms in all.
    pub(crate) fn held_ms(&self) -> u64 {
        self.held_ms.load(Ordering::Relaxed)
    }

    /// Background work's wait before its next step while the fast path is in a burst: in [`BURST_STEP`] steps, until
    /// the burst ends, `stop()` says so, or the caller waited this burst out `most` in all (`held`: the caller's own,
    /// the burst it last waited for and how long, so a burst that goes on past it is not waited for again). Whether
    /// it waited.
    pub(crate) fn wait_out(&self, held: &mut (u64, Duration), most: Duration, stop: impl Fn() -> bool) -> bool {
        let mut waited = false;
        while self.is_on() && !stop() {
            let id = self.entered();
            if held.0 != id {
                *held = (id, Duration::ZERO);
            }
            if held.1 >= most {
                break;
            }
            std::thread::sleep(BURST_STEP);
            held.1 += BURST_STEP;
            self.held_ms.fetch_add(ms_of(BURST_STEP), Ordering::Relaxed);
            waited = true;
        }
        waited
    }

    /// Tests: a burst (`Some(true)`, entered as a new one), none (`Some(false)`), or as the live pieces say (`None`).
    pub(crate) fn force(&self, on: Option<bool>) {
        if on == Some(true) {
            self.entered.fetch_add(1, Ordering::SeqCst);
        }
        let v = match on {
            None => 0,
            Some(true) => 1,
            Some(false) => 2,
        };
        self.forced.store(v, Ordering::SeqCst);
    }
}
/// Logs a lane decoded kept for the fast path at most: their samples alone (a minute's are tens of KB).
const LANE_READS_KEPT: usize = 32;

/// What the car's lane decoded of a log, for the fast path behind it ([`Engine::live_keep_lane_read`]).
struct LaneRead {
    name: String,
    /// The DBC set and GPS layout it was decoded with.
    profile: String,
    gps: Option<model::gps::GpsLayout>,
    vin: Option<model::VinInfo>,
    samples: Vec<Sample>,
}
/// An API input's newest samples merged at most: the Now wants the newest values only. (The car's gate sees all that
/// came at once, in their order: the older ones judged after the newest would be judged by what came after them, and
/// not counted when left out.)
const API_SAMPLES: usize = 600;
/// The inputs' pieces of data waiting at most: past it the oldest is left to the pipeline (it brings the Now only
/// older values than those queued after it).
pub(crate) const ITEMS_KEPT: usize = 256;

/// One piece of data for the fast path.
#[derive(Clone)]
enum Item {
    /// An API input's samples (the Tesla API's, TeslaFi's, local TeslaMate's).
    Points { input: Input, car: CarId, samples: Vec<Sample> },
    /// An input's values no CAN message carries, from its reading at `at_ms`.
    OffCan { input: Input, car: CarId, at_ms: u64, values: Box<model::OffCan> },
    /// An API input's values beside its samples.
    Meta { input: Input, car: CarId, meta: Box<tesla::ApiMeta> },
}

impl Item {
    fn car(&self) -> CarId {
        match self {
            Item::Points { car, .. } | Item::OffCan { car, .. } | Item::Meta { car, .. } => *car,
        }
    }

    /// Whether the two are value sets of the same kind from the same input of the same car (each one all the input's
    /// values of that kind then, kept whole: [`queue_item`]). Samples never are: their merge is no set kept whole.
    fn same_set(&self, other: &Item) -> bool {
        match (self, other) {
            (Item::OffCan { input: a, car: x, .. }, Item::OffCan { input: b, car: y, .. })
            | (Item::Meta { input: a, car: x, .. }, Item::Meta { input: b, car: y, .. }) => a == b && x == y,
            _ => false,
        }
    }

    /// When the set was read (`0`: samples).
    fn at_ms(&self) -> u64 {
        match self {
            Item::OffCan { at_ms, .. } => *at_ms,
            Item::Meta { meta, .. } => meta.at_ms,
            Item::Points { .. } => 0,
        }
    }

    /// The software version values no CAN message carries name (noted when they are kept).
    fn version(&self) -> Option<&str> {
        match self {
            Item::OffCan { values, .. } => values.version.as_deref(),
            Item::Points { .. } | Item::Meta { .. } => None,
        }
    }
}

/// Queues an input's piece of data for its car (oldest first), passing over the value sets whose merge makes no
/// difference once the newer ones waiting are merged: how many pieces were passed over (the new one, or some
/// waiting). Each set is kept whole by its merge, so of one input's sets the newest stands:
///
/// - values beside an API's samples ([`Engine::put_api_meta_values`]: kept when read later than those kept, else
///   left): only the one read last waits; of two read at the same time, the first, as its merge keeps it;
/// - values no CAN message carries ([`Engine::put_off_can`]: kept unless read before those kept, or the very same,
///   the software version they name noted when they are kept): as the pipeline's queue keeps them
///   ([`crate::tesla_in::wait_values`]), the first and the last of a run naming the same version wait, a set naming
///   none only while it is the newest, and one read before the newest waiting is passed over.
///
/// An input's samples are always queued: their merge is no newest set winning (an input that sends one value at a
/// time, as local TeslaMate does, has each value in one piece only; and what the Now does is worked out after each
/// merge). The sets kept stay in the places of those waiting before (the one added last at the end): they are merged
/// no later than the sets they stand for would have been.
fn queue_item(items: &mut VecDeque<Item>, item: Item) -> usize {
    let at: Vec<usize> = items.iter().enumerate().filter(|(_, i)| i.same_set(&item)).map(|(n, _)| n).collect();
    let Some(&last) = at.last() else {
        items.push_back(item);
        return 0;
    };
    if let Item::Meta { .. } = item {
        if item.at_ms() > items[last].at_ms() {
            items[last] = item;
        }
        return 1;
    }
    let mut sets: Vec<Item> = at.iter().rev().filter_map(|&n| items.remove(n)).collect();
    sets.reverse();
    let before = sets.len() + 1;
    crate::tesla_in::wait_values(&mut sets, item, Item::at_ms, Item::version);
    let passed = before - sets.len();
    for (k, s) in sets.into_iter().enumerate() {
        match at.get(k) {
            Some(&n) => items.insert(n, s),
            None => items.push_back(s),
        }
    }
    passed
}

/// Logs waiting, the newest per CAN key, given on in the order their keys came ([`Queue::logs`], [`CarQueue::logs`]):
/// a newer log of a key already waiting takes the older one's name and keeps its place in line, so no key waits
/// behind keys that sort before it, nor goes to the back for a newer log.
#[derive(Default)]
struct Told {
    /// Per CAN key, its ticket (its place in line), the newest log's name and when it arrived (and reached each step
    /// so far).
    logs: HashMap<String, (u64, String, LogMark)>,
    /// The keys waiting, oldest first, each with its ticket.
    order: VecDeque<(u64, String)>,
    /// The next key's ticket.
    ticket: u64,
}

/// What became of a log told ([`Told::tell`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Telling {
    /// The key's first waiting: in line at the back.
    New,
    /// It took the place of the key's older log waiting (that one counts as skipped).
    Replaced,
    /// The key's log waiting is newer: this one is not kept.
    Older,
}

impl Told {
    /// The key's newest log: at the back of the line if none of the key's waits, else in the place of the one that
    /// does, unless that one is the newer.
    fn tell(&mut self, key: &str, name: String, mark: LogMark) -> Telling {
        if let Some((_, waiting, at)) = self.logs.get_mut(key) {
            if records::name_start_ms(waiting) > records::name_start_ms(&name) {
                return Telling::Older;
            }
            *waiting = name;
            *at = mark;
            return Telling::Replaced;
        }
        let ticket = self.ticket;
        self.ticket += 1;
        self.logs.insert(key.to_string(), (ticket, name, mark));
        self.order.push_back((ticket, key.to_string()));
        Telling::New
    }

    /// The log first in line: its key, name and mark.
    fn pop(&mut self) -> Option<(String, String, LogMark)> {
        while let Some((ticket, key)) = self.order.pop_front() {
            // (a place in line whose key no longer waits with that ticket is passed over)
            if self.logs.get(&key).is_some_and(|w| w.0 == ticket)
                && let Some((_, name, mark)) = self.logs.remove(&key)
            {
                return Some((key, name, mark));
            }
        }
        None
    }

    fn len(&self) -> usize {
        self.logs.len()
    }

    fn is_empty(&self) -> bool {
        self.logs.is_empty()
    }

    fn clear(&mut self) {
        self.logs.clear();
        self.order.clear();
    }
}

/// The samples of the pieces of the same input waiting right behind `first` (taken off the car's queue), to merge
/// with it in one: up to [`API_SAMPLES`] in all, and never past a piece of another input or another kind (those keep
/// their places between the pieces before and after them). The same as merging each piece in turn: the merge takes
/// each value from the newest second that has it, and of the same input and second the one that came last
/// ([`crate::rank::takes`]), so the pieces' samples in time order, those of one second in the order they came
/// ([`joined`]), leave each value as the merges one after another would.
fn points_behind(items: &mut VecDeque<Item>, first: &Item) -> Vec<Vec<Sample>> {
    let Item::Points { input, car, samples } = first else { return Vec::new() };
    let mut n = samples.len();
    let mut more = Vec::new();
    loop {
        match items.front() {
            Some(Item::Points { input: i, car: c, samples: s })
                if i == input && c == car && n + s.len() <= API_SAMPLES =>
            {
                n += s.len();
            }
            _ => return more,
        }
        if let Some(Item::Points { samples, .. }) = items.pop_front() {
            more.push(samples);
        }
    }
}

/// Pieces of one input's samples as one merge takes them ([`points_behind`]): each piece's seconds as its own merge
/// would have them ([`crate::tesla_in::normalized`]: one sample a second, the piece's last of it), then all in time
/// order, those of the same second in the order the pieces came. Pieces are never made one sample a second together:
/// an input that sends one value at a time (local TeslaMate) has two values of one second in two pieces, and both
/// stay.
fn joined(input: Input, parts: Vec<Vec<Sample>>) -> Vec<Sample> {
    let mut out: Vec<Sample> = parts.into_iter().flat_map(|p| crate::tesla_in::normalized(input, p)).collect();
    // (a stable sort: of one second, the piece that came later after the one before)
    out.sort_by_key(|s| s.t_ms);
    out
}

#[derive(Default)]
struct Queue {
    /// The newest log told of each CAN key, not given to its car yet, in the order the keys came.
    logs: Told,
    /// A thread gives the logs told to their cars now.
    draining: bool,
    /// Per car, what waits for its Now, and the car's threads.
    cars: HashMap<CarId, CarQueue>,
    /// The inputs' pieces of data waiting, of every car.
    items: usize,
}

/// What waits for one car's Now ([`Queue::cars`]).
#[derive(Default)]
struct CarQueue {
    /// The newest log of each of the car's CAN keys, not read yet, in the order the keys came.
    logs: Told,
    /// The logs whose values were merged into the car's Now since its last send began: timed to the end of the next
    /// ([`LiveStats::log_stages`]; [`MARKS_KEPT`] at most).
    marks: Vec<LogMark>,
    items: VecDeque<Item>,
    /// A thread of the car's merges its data now; since when it works on a piece (`None` between pieces).
    merging: bool,
    merge_since: Option<u64>,
    /// The car's Now is to be sent; a thread of the car's sends it now; since when it sends one.
    send: bool,
    sending: bool,
    send_since: Option<u64>,
    /// The sends asked for so far ([`Engine::live_send`]): a send none was asked for since the last is the car's
    /// thread's own, of the same Now again ([`car_sends`]).
    asked: u64,
    /// The same Now to be sent again then, none asked for ([`Engine::live_send_again_ask`]): taken by the car's
    /// sending thread.
    again_at: Option<Instant>,
    /// The car's threads wait on it for more (with the queue's lock); told of each piece of data and send.
    wake: Arc<Condvar>,
}

impl CarQueue {
    fn idle(&self) -> bool {
        !self.merging
            && !self.sending
            && !self.send
            && self.again_at.is_none()
            && self.logs.is_empty()
            && self.items.is_empty()
    }
}

impl Queue {
    /// The live pieces waiting: the logs told not given to their car yet, and each car's logs and data waiting.
    fn waiting(&self) -> usize {
        self.logs.len() + self.items + self.cars.values().map(|c| c.logs.len()).sum::<usize>()
    }

    /// Forgets the car's queue once nothing of it waits or runs.
    fn tidy(&mut self, car: CarId) {
        if self.cars.get(&car).is_some_and(CarQueue::idle) {
            self.cars.remove(&car);
        }
    }

    /// The car's data waiting let go, no thread merging it: how many pieces (to count done).
    fn let_go_merging(&mut self, car: CarId) -> u64 {
        let Some(c) = self.cars.get_mut(&car) else { return 0 };
        c.merging = false;
        c.merge_since = None;
        let n = c.logs.len() + c.items.len();
        self.items = self.items.saturating_sub(c.items.len());
        c.logs.clear();
        c.items.clear();
        self.tidy(car);
        n as u64
    }
}

/// The longest piece of work under way on the fast path ([`LiveStats::busy`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LiveBusy {
    pub car: CarId,
    /// "merge" (the car's new data into its Now) or "send" (its Now to the live stream).
    pub stage: &'static str,
    pub since_ms: u64,
}

/// How quickly new data reached the live stream ([`Engine::live_stats`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct LiveStats {
    /// Pieces of data the fast path sent on (logs, API samples, values).
    pub sent: u64,
    /// Logs whose merge into the car's Now by the pipeline (the car's lane, or a worker) changed what is stored and
    /// that are newer than every value SMO's logs put in the Now before, sent at once by the car's sending thread, not only after the log's window was rebuilt
    /// ([`Engine::live_send_ask`]).
    pub sent_by_log: u64,
    /// Logs read (decoded) by the fast path, and those it left to the pipeline (older than the car's Now, a newer
    /// one of the same key came first, the car unknown yet).
    pub logs_read: u64,
    pub logs_skipped: u64,
    /// Logs the car's lane decoded before the fast path read them: what the lane read was merged, the log not decoded
    /// again ([`Engine::live_keep_lane_read`]).
    pub logs_reused: u64,
    /// Inputs' pieces of data left to the pipeline because the queue was full ([`ITEMS_KEPT`]).
    pub items_dropped: u64,
    /// Inputs' value sets passed over in the queue: a newer set of the same input waiting made their merge no
    /// difference ([`queue_item`]).
    pub items_passed_over: u64,
    /// Inputs' pieces of samples merged in one with the piece of the same input waiting right before them, each
    /// piece joined counted ([`points_behind`]): one merge (one write of the Now's times, one of the Now) for them all.
    pub items_batched: u64,
    /// Pieces of data whose work failed or panicked (the fast path goes on with the next).
    pub failed: u64,
    /// From a log's arrival to its Now on the live stream (ms): the last, and the most since the server started. Timed
    /// to the end of the send that put the log's values on the stream (its Now made and emitted), as
    /// [`LogStages::total`] is.
    pub last_log_ms: Option<u64>,
    pub max_log_ms: u64,
    /// Logs merged into a car's Now whose time to the live stream was not taken: the send after them put no Now out
    /// (no page watching the stream, or the Now could not be made), or more than [`MARKS_KEPT`] of the car's logs were
    /// merged before its next send began (the oldest let go). Not in [`LogStages`] nor `last_log_ms` / `max_log_ms`.
    pub logs_untimed: u64,
    /// From an API input's data handed over to its Now on the live stream (ms): the last.
    pub last_api_ms: Option<u64>,
    /// The piece of work under way longest now (`None`: none): which car, what, since when.
    pub busy: Option<LiveBusy>,
    /// The longest a piece of data's merge into a car's Now, and a Now's send, took since the server started (ms).
    pub max_merge_ms: u64,
    pub max_send_ms: u64,
    /// Pieces of data waiting now (logs and inputs' data, of every car).
    pub waiting: u64,
    /// Reads of a car's store for its Now that did not wait for the long work holding it and gave what they last
    /// gave for the same question ([`Engine::live_read`]), and those that had nothing kept for it and gave nothing
    /// (no spans, no drive or charge going on: the Now is sent again once the store may answer).
    pub kept_reads: u64,
    pub blank_reads: u64,
    /// Reads of a car's store by a send of its Now that missed the store (other work holding it) with their wait cut
    /// by the send's deadline ([`SEND_DEADLINE`]): each also a kept or blank read, or a zone last found standing in.
    pub past_deadline: u64,
    /// Merges that could not read the API's newest fix, long work holding the car's store: the newest one an API sent
    /// as known here was used ([`Live::api_fix`]), else the Now's own where an API sent it, else the position step was
    /// left out (the Now keeps the position it had; [`Engine::note_now_from`]).
    pub fix_skipped: u64,
    /// The fast path's threads of the cars running now: merging a car's data, sending a car's Now (at most one of
    /// each per car), working or waiting a moment for more ([`LINGER`]).
    pub threads: u64,
    /// Those threads started since the server started (a car whose data keeps coming keeps its threads).
    pub threads_started: u64,
    /// The most logs decoded at once since the server started (never past the machine's cores: [`Live::decode_slot`]),
    /// and the decodes that waited for one of those to end first.
    pub max_decoding: u64,
    pub decode_waits: u64,
    /// Decodes waiting for one of those under way to end, now.
    pub decodes_waiting: u64,
    /// Reads of a car's store by the Overview's tick that did not wait at all, a read of the tick having waited for
    /// the store a moment before ([`TICK_HELD`]).
    pub tick_unwaited: u64,
    /// Where the time of the fast path's merges into the cars' Nows went since the server started.
    pub merge: MergeSpent,
    /// Where the time of the fast path's sends of the cars' Nows went since the server started.
    pub send: SendSpent,
    /// How long the logs the fast path put on the live stream took from each step to the next since the server
    /// started, each log counted once in each step it went through.
    pub log_stages: LogStages,
    /// The CPU time the fast path's threads used for each piece of work (a merge of a piece of data, a send of a Now),
    /// and the wall time each took (µs): CPU near the wall time is work that waits for the processor, far below it work
    /// that waits for the disk or a lock. No CPU time is counted where the system does not tell it.
    pub turn_cpu_us: TurnSpent,
    pub turn_wall_us: TurnSpent,
    /// Readings of logs the fast path kept for the pipeline that were let go, [`READINGS_KEPT`] newer ones kept,
    /// before the pipeline took them ([`Live::take_reading`]): the pipeline decodes each of those logs again.
    pub readings_evicted_unused: u64,
}

/// The fast path's pieces of work ([`LiveStats::turn_cpu_us`], [`LiveStats::turn_wall_us`]): merges of the cars' data
/// into their Nows, and sends of their Nows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct TurnSpent {
    pub merge: Spent,
    pub send: Spent,
}

/// From each step of a log on the fast path to the next ([`LiveStats::log_stages`]), for the logs whose values went
/// out on the live stream: told by the upload judge after it arrived, given to its car, taken by the car's merging
/// thread, its decode begun (a place among the decodes taken) and done, merged into the car's Now (stored), the send
/// that carried it begun, the Now made, emitted. A log whose decode the car's lane made ([`LiveStats::logs_reused`])
/// has no decode steps: its merge is timed from when it was taken. `total` is from its arrival to the emit.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct LogStages {
    pub told: Stage,
    pub drained: Stage,
    pub merge_started: Stage,
    pub decode_started: Stage,
    pub decoded: Stage,
    pub merged: Stage,
    pub send_started: Stage,
    pub view: Stage,
    pub emitted: Stage,
    pub total: Stage,
}

/// Places of [`Stage::hist`].
pub const STAGE_BUCKETS: usize = 16;

/// A step's times ([`LogStages`]): how many, in all and at most (µs), and how many took each length: the first place
/// under 1 ms, place `k` from 2^(k-1) up to 2^k ms, the last 2^14 ms (about 16 s) and more.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Stage {
    pub n: u64,
    pub total_us: u64,
    pub max_us: u64,
    pub hist: [u64; STAGE_BUCKETS],
}

impl Stage {
    pub(crate) fn add(&mut self, us: u64) {
        self.n += 1;
        self.total_us = self.total_us.saturating_add(us);
        self.max_us = self.max_us.max(us);
        let ms = us / 1_000;
        let k = if ms == 0 { 0 } else { (u64::BITS - ms.leading_zeros()) as usize };
        self.hist[k.min(STAGE_BUCKETS - 1)] += 1;
    }
}

impl LogStages {
    /// The steps of a log whose values went out on the live stream in a send begun at `send_started`, its Now made at
    /// `view` and emitted at `emitted`, each step it went through: its total, from its arrival to the emit (µs).
    fn add(&mut self, m: &LogMark, send_started: Instant, view: Instant, emitted: Instant) -> u64 {
        let us = |a: Instant, b: Instant| u64::try_from(b.saturating_duration_since(a).as_micros()).unwrap_or(u64::MAX);
        let told_us = m.told_ms.saturating_sub(m.arrived_ms).saturating_mul(1_000);
        self.told.add(told_us);
        let mut last = m.told;
        let mut step = |s: &mut Stage, at: Option<Instant>| {
            if let Some(at) = at {
                s.add(us(last, at));
                last = at;
            }
        };
        step(&mut self.drained, m.drained);
        step(&mut self.merge_started, m.merge_started);
        step(&mut self.decode_started, m.decode_started);
        step(&mut self.decoded, m.decoded);
        step(&mut self.merged, m.merged);
        step(&mut self.send_started, Some(send_started));
        step(&mut self.view, Some(view));
        step(&mut self.emitted, Some(emitted));
        let total = told_us.saturating_add(us(m.told, emitted));
        self.total.add(total);
        total
    }
}

/// Where the time of the fast path's sends of the cars' Nows went ([`LiveStats::send`]), each send counted once in
/// each part: what keeps a Now merged from reaching the live stream.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct SendSpent {
    /// Waiting for the car's store (other work holding it), all the send's reads together.
    pub store_wait: Spent,
    /// Holding the car's store (the reads themselves), all the send's reads together.
    pub store_held: Spent,
    /// Of `store_held`, per read of the car's store for its Now ([`Engine::live_read`]'s names): each send that made
    /// the read counted once.
    pub store_held_by_read: BTreeMap<&'static str, Spent>,
    /// Making the Now sent ([`crate::query::now::shown_view`]: the store's waits and holds included).
    pub view: Spent,
    /// Putting it on the live stream (when the car's state word changes next is read after the send, in none of
    /// these: [`Engine::state_timers`]).
    pub emit: Spent,
    /// Logs decoded for the car's build while making the Now sent, and the build's day records written then
    /// ([`crate::query::vehicle`]): none, as a send reads the car's build as kept
    /// ([`crate::query::vehicle::BuildRead::Kept`]) and a thread of its own brings it up to date
    /// ([`crate::Engine::build_fresh_soon`]); more than none says a send did that work again.
    pub build_decoded: u64,
    pub build_written: u64,
}

/// Where the time of the fast path's merges into the cars' Nows went ([`LiveStats::merge`]), each part counted on its
/// own: what keeps a car's live values from moving when the merges fall behind.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct MergeSpent {
    /// Waiting for the car's Now lock, each time a merge took it (another merge, a window's rebuild setting the car's
    /// state, an input's values kept hold it).
    pub lock_wait: Spent,
    /// Writing when and from where the Now's values came (the car's lock not held: written to the store at once),
    /// under the Now lock.
    pub now_times: Spent,
    /// Of `now_times`, the waits for locks: those records' own (a full rebuild's write of the same record, or a write
    /// of another car's record that shares the lock) and the store's around their writes (a compaction taking records
    /// into a bundle, a write of a key that shares its stripe). The rest is the look at what is stored and the writes.
    pub through_wait: Spent,
    /// Storing the Now (a commit of the fleet's journal, which every car shares), under the Now lock.
    pub set_now: Spent,
    /// Keeping an input's values no CAN message carries, under the Now lock (the fast path's and the pipeline's).
    pub off_can: Spent,
}

/// How many times something was done, and the time it took in all and at most (µs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Spent {
    pub n: u64,
    pub total_us: u64,
    pub max_us: u64,
}

impl Spent {
    pub(crate) fn add(&mut self, us: u64) {
        self.n += 1;
        self.total_us = self.total_us.saturating_add(us);
        self.max_us = self.max_us.max(us);
    }
}

/// A part of a merge's time ([`MergeSpent`]).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Spend {
    LockWait,
    NowTimes,
    ThroughWait,
    SetNow,
    OffCan,
}

/// The µs since `t`.
pub(crate) fn us_since(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// A piece of the fast path's work on this thread, timed in CPU and wall time ([`LiveStats::turn_cpu_us`]).
struct Turn {
    cpu_us: Option<u64>,
    wall: Instant,
}

impl Turn {
    fn begin() -> Turn {
        Turn { cpu_us: thread_cpu_us(), wall: Instant::now() }
    }

    /// The CPU time this thread used since it began (`None`: not told), and the wall time (µs).
    fn took(&self) -> (Option<u64>, u64) {
        let cpu = self.cpu_us.zip(thread_cpu_us()).map(|(a, b)| b.saturating_sub(a));
        (cpu, us_since(self.wall))
    }
}

/// The fast path's state ([`Inner::live`]).
#[derive(Default)]
pub(crate) struct Live {
    /// (shared with the cars' threads, which hold only it and no engine while they wait for more)
    queue: Arc<Mutex<Queue>>,
    /// Tests: how long a car's thread waits for more before it goes, ms (`0`: [`LINGER`]).
    linger_ms: AtomicU64,
    /// Per car, the newest fix an API input sent as known here (read from the store, stored, or merged): what a merge
    /// that cannot read the store's uses ([`Engine::note_now_from`]).
    api_fix: Mutex<HashMap<CarId, ApiFixKnown>>,
    /// Per car, how many times the API fix known here was changed by the store (a fix stored, a read of the store's
    /// put in place, the input's data re-dated): a read of the store's made before a change never replaces what the
    /// change left ([`Live::api_fix_read`]). Taken with [`Live::api_fix`]'s lock held.
    api_fix_changes: Mutex<HashMap<CarId, u64>>,
    /// Per car, the writes of its Now with its values' times: the Now from before the one under way is what a read
    /// that waits no longer for it gives ([`Engine::now_read`]). Held for a moment only, nothing locked or read under
    /// it.
    now_writes: Mutex<HashMap<CarId, NowWrites>>,
    /// Per car and input, when its newest data arrived as the fast path saw it (the pipeline's records note it
    /// later): the Now's `received_ms` and its inputs' times.
    arrived: Mutex<HashMap<(CarId, Input), u64>>,
    /// Logs read here, for the pipeline ([`Live::take_reading`]).
    readings: Mutex<Readings>,
    /// Logs the cars' lanes decoded before the fast path read them, for it ([`Engine::live_keep_lane_read`]).
    lane_reads: Mutex<VecDeque<LaneRead>>,
    stats: Mutex<LiveStats>,
    /// Per car, the drive or charge its newest values show going on ([`Live::activity`]).
    activity: Mutex<HashMap<CarId, Activity>>,
    /// Per car, the newest drive or charge its newest values showed that ended (a second after it showed neither,
    /// the other, or the same after a gap): kept past its end, so a parked car's since when, its store held, is
    /// never from before it ([`Live::doing_last`]). Taken with [`Live::activity`]'s lock held.
    ended: Mutex<HashMap<CarId, Activity>>,
    /// Tests: the work of this many next pieces of data panics.
    pub(crate) panic_next: std::sync::atomic::AtomicU64,
    /// Tests: told just before the pipeline or a re-dating writes a car's Now or when its values were recorded
    /// outside the merge ([`Engine::now_written`]).
    pub(crate) now_write_hook: Mutex<Option<NowWriteHook>>,
    /// Tests: told just before the fast path sends a car's Now (it may hold the send).
    pub(crate) send_hook: Mutex<Option<NowWriteHook>>,
    /// Tests: told twice as an API input's data is stored ([`Engine::api_store`]): once its points are written and
    /// the input's newest time not yet put in the car's small records (`false`), and once both are, the fix stored
    /// noted, before its merge into the car's Now (`true`).
    pub(crate) api_stored_hook: Mutex<Option<ApiStoredHook>>,
    /// Per car and read, what a read of the car's store for its Now last gave, and what it was made for
    /// ([`Engine::live_read`]).
    kept: Mutex<KeptReads>,
    /// Per car, the short stretches nothing is known of (from, to) that were looked at, and whether the car stood
    /// still through each ([`Live::stood`]).
    stood: Mutex<HashMap<CarId, Stood>>,
    /// Per car, until when its store counts as held by long work (a read for its Now waited all of
    /// [`LIVE_STORE_WAIT`] for it): reads for its Now wait only [`LIVE_STORE_TRY`] until then ([`Engine::live_read`]).
    store_held: Mutex<HashMap<CarId, std::time::Instant>>,
    /// Per car, until when the Overview's tick reads its store without waiting at all (a read of the tick waited all of
    /// [`TICK_STORE_WAIT`] for it): [`TICK_HELD`]. The tick's own: the car's other Now reads still wait as before.
    tick_held: Mutex<HashMap<CarId, std::time::Instant>>,
    /// Logs being decoded now by the cars' threads, those waiting for a place among them, and their wake once one ends
    /// ([`Live::decode_slot`]).
    decoding: Mutex<(usize, usize)>,
    decode_ended: Condvar,
    /// Tests: logs decoded at once at most (`0`: the machine's cores), and how long each decode is held (ms).
    pub(crate) decode_limit: AtomicU64,
    pub(crate) decode_pause_ms: AtomicU64,
    /// Per car, the live merges and sends of its Now (and pages' reads of it) under way that wait for its store or
    /// its Now lock or read the store (a send counted whole, all its reads), and the car's lane waiting for them to end
    /// ([`Live::waiting_on_car`]): the car's lane begins no run meanwhile ([`Live::wait_not_busy`]), each car with a
    /// wake of its own, so the end of one car's live work wakes that car's lane alone.
    waiting_on: Mutex<HashMap<CarId, CarBusy>>,
    /// The cars' lanes waiting now for their car's live merge or send to go first ([`Live::wait_not_busy`]).
    pub(crate) lanes_waiting: std::sync::atomic::AtomicUsize,
    /// The fast path's merges and sends under way now, of every car ([`Live::active`]): while none is, the cars'
    /// lanes may take more places ([`crate::lane::LaneSlots`]).
    pub(crate) active: Arc<std::sync::atomic::AtomicUsize>,
    /// Whether the fast path is in a burst ([`Burst`]): shared with the cars' lanes.
    pub(crate) burst: Arc<Burst>,
}

/// One car's live work under way ([`Live::waiting_on`]): how many, the car's lanes waiting for it to end, their wake.
#[derive(Default)]
struct CarBusy {
    n: usize,
    lanes: usize,
    wake: Arc<Condvar>,
}

/// A live merge's or send's wait for (or read of) the car's store or Now lock, counted while it lasts
/// ([`Live::waiting_on_car`]).
pub(crate) struct WaitingOn<'a>(&'a Live, CarId);

impl Drop for WaitingOn<'_> {
    fn drop(&mut self) {
        let mut m = lock(&self.0.waiting_on);
        if let Some(b) = m.get_mut(&self.1) {
            b.n = b.n.saturating_sub(1);
            if b.n == 0 {
                if b.lanes > 0 {
                    // (the car's lane alone, under the lock it looks under)
                    b.wake.notify_all();
                } else {
                    m.remove(&self.1);
                }
            }
        }
    }
}

/// A merge or send of the fast path under way, counted in [`Live::active`] while it lasts.
pub(crate) struct Active(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A place among the logs decoded at once ([`Live::decode_slot`]): let go when it drops (a panic's too).
pub(crate) struct DecodeSlot<'a>(&'a Live);

/// Tests: a place among the logs the fast path decodes at once, held by the test until it drops
/// ([`Engine::live_decode_held_for_tests`]).
#[doc(hidden)]
pub struct DecodeHeldForTests<'a> {
    _slot: DecodeSlot<'a>,
}

impl Drop for DecodeSlot<'_> {
    fn drop(&mut self) {
        let mut n = lock(&self.0.decoding);
        n.0 = n.0.saturating_sub(1);
        drop(n);
        self.0.decode_ended.notify_one();
    }
}

/// An API's fix of a car known here ([`Live::api_fix`]).
struct ApiFixKnown {
    fix: (Sample, Input),
    /// Stored, or read from the store (`false`: merged into the Now, not stored yet).
    stored: bool,
}

/// A car's stored Now with when each of its values was recorded and which input sent it ([`Engine::now_read`]).
#[derive(Clone)]
pub(crate) struct NowRead {
    pub(crate) now: Option<model::Now>,
    pub(crate) at: BTreeMap<String, u64>,
    pub(crate) from: BTreeMap<String, Input>,
}

/// The writes of a car's Now with its values' times ([`Live::now_writes`]).
#[derive(Default)]
struct NowWrites {
    /// How many began since the start: a read made beside the writes tells by it whether one came in between.
    begun: u64,
    /// The whole Now as it was before the one under way (`None`: none is).
    before: Option<Arc<NowRead>>,
}

/// A write of a car's Now and its values' times under way, until it drops ([`Engine::now_writing`]).
pub(crate) struct NowWriting<'a> {
    live: &'a Live,
    car: CarId,
}

impl Drop for NowWriting<'_> {
    fn drop(&mut self) {
        // (let go once the lock is)
        let before = lock(&self.live.now_writes).get_mut(&self.car).and_then(|w| w.before.take());
        drop(before);
    }
}

/// How long a read of a car's Now with its values' times waits for a merge writing them ([`Engine::now_read`]): a few
/// small records, a few ms.
const NOW_READ_WAIT: Duration = Duration::from_millis(100);

/// [`Live::now_write_hook`].
pub type NowWriteHook = Arc<dyn Fn(&Engine, CarId) + Send + Sync>;

/// What [`Live::api_stored_hook`] calls: the engine, the car, and whether the input's newest time is put down yet.
pub(crate) type ApiStoredHook = Arc<dyn Fn(&Engine, CarId, bool) + Send + Sync>;

/// What a read of a car's store for its Now gave ([`Live::kept`]).
type Kept = Arc<dyn std::any::Any + Send + Sync>;

/// The short stretches nothing is known of a car (from, to), and whether it stood still through each ([`Live::stood`]).
type Stood = BTreeMap<(u64, u64), bool>;

/// Per car and read, what the read was made for and what it gave ([`Live::kept`]).
type KeptReads = HashMap<(CarId, &'static str), (ReadFor, Kept)>;

/// What a car does now by its newest values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Doing {
    Driving,
    Charging,
}

/// A drive or a charge going on now, as the car's newest values show it ([`Live::activity`]): what the car's Now
/// shows until the history has the drive or charge (its row is made once the car's work gets to the logs).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Activity {
    pub(crate) doing: Doing,
    pub(crate) start_ms: u64,
    /// The newest second that showed it.
    pub(crate) last_ms: u64,
    pub(crate) start_odometer_km: Option<f64>,
    /// The inputs whose values showed it (where a row made from it says its data came from).
    pub(crate) inputs: model::Inputs,
}

impl Activity {
    /// How long after its newest second one of `input` showing the same still goes on from it.
    fn join_gap_ms(&self, input: Input) -> u64 {
        if input == Input::Smo || !self.inputs.contains(input) {
            return JOIN_GAP_MS;
        }
        match self.doing {
            Doing::Charging => API_JOIN_GAP_MS.0,
            Doing::Driving => API_JOIN_GAP_MS.1,
        }
    }
}

/// Whether the car drives by its gear, speed and charging: in D, R or N; with no gear known, clearly moving
/// (over [`crate::pipeline::MOVING_KMH`]: the GPS of a parked car reads a km/h or two, at times three)
/// while not charging. A car in P, or charging (plugged in) with no gear out of P, stands still whatever speed it
/// shows: a speed of a km/h or two then is an input's last reading carried with a new time, or noise.
pub(crate) fn drives(gear: Option<model::Gear>, speed_kmh: Option<f64>, charging: Option<bool>) -> bool {
    match gear {
        Some(model::Gear::D | model::Gear::R | model::Gear::N) => true,
        Some(model::Gear::P) => false,
        None => charging != Some(true) && speed_kmh.is_some_and(|v| v.abs() > crate::pipeline::MOVING_KMH),
    }
}

/// What a second shows the car doing: driving ([`drives`]), charging, neither, or nothing said (no gear, speed or
/// charge). A gear or charge the second does not say is the car's (`gear`, `charging`: its Now's, past a P or a
/// charge a speed overruled), so an input's speed of a km/h or two alone does not make a car charging (or in P) a
/// driving one.
fn doing_of(s: &Sample, gear: Option<model::Gear>, charging: Option<bool>) -> Option<Option<Doing>> {
    if s.gear.is_none() && s.speed_kmh.is_none() && s.charging.is_none() {
        return None;
    }
    let (gear, charging) = (s.gear.or(gear), s.charging.or(charging));
    if drives(gear, s.speed_kmh, charging) {
        Some(Some(Doing::Driving))
    } else if charging == Some(true) {
        Some(Some(Doing::Charging))
    } else {
        Some(None)
    }
}

impl Live {
    /// Notes that a write of the car's Now and its values' times begins, `before` the whole Now it replaces, until the
    /// guard drops. Called with the car's Now lock held, before the first of its records is written; dropped with that
    /// lock still held, once the last is.
    pub(crate) fn now_writing_over(&self, car: CarId, before: NowRead) -> NowWriting<'_> {
        let before = Some(Arc::new(before));
        {
            let mut writes = lock(&self.now_writes);
            let w = writes.entry(car).or_default();
            w.begun += 1;
            w.before = before;
        }
        NowWriting { live: self, car }
    }

    /// The writes of the car's Now begun so far, and the whole Now from before the one under way.
    fn now_writes_of(&self, car: CarId) -> (u64, Option<Arc<NowRead>>) {
        lock(&self.now_writes).get(&car).map_or((0, None), |w| (w.begun, w.before.clone()))
    }

    /// Counts a live merge's or send's wait for (or read of) the car's store or Now lock until the guard drops
    /// ([`Live::waiting_on`]).
    pub(crate) fn waiting_on_car(&self, car: CarId) -> WaitingOn<'_> {
        lock(&self.waiting_on).entry(car).or_default().n += 1;
        WaitingOn(self, car)
    }

    /// Whether a live merge or send of the car (or a page's read of its Now) waits for its store or Now lock, or reads
    /// the store, now ([`Live::waiting_on`]).
    pub(crate) fn is_busy(&self, car: CarId) -> bool {
        lock(&self.waiting_on).get(&car).is_some_and(|b| b.n > 0)
    }

    /// The live pieces waiting (`q`, the queue's lock held) and running now, for the burst ([`Burst::note`]).
    fn note_pieces(&self, q: &Queue) {
        self.burst.note(q.waiting() + self.active.load(Ordering::SeqCst));
    }

    /// [`Live::note_pieces`], the queue's lock taken here: a piece counted running ended outside the car's own threads
    /// ([`Engine::emit_now`]), and the burst may be ending on it.
    pub(crate) fn note_pieces_now(&self) {
        self.note_pieces(&lock(&self.queue));
    }

    /// Counts a merge or send of the fast path under way until the guard drops ([`Live::active`]).
    pub(crate) fn active_piece(&self) -> Active {
        self.active.fetch_add(1, Ordering::SeqCst);
        Active(self.active.clone())
    }

    /// Wakes every lane waiting for its car's live work ([`Live::wait_not_busy`]): the engine is stopping.
    pub(crate) fn wake_lanes(&self) {
        for b in lock(&self.waiting_on).values() {
            b.wake.notify_all();
        }
    }

    /// Waits until no live merge or send of the car (nor a page's read of its Now) waits for its store or Now lock
    /// ([`Live::waiting_on`]), nor `also()` says to wait, or until `until` passes or `stop()` says so: woken at once as
    /// the last of the car's such waits ends (the car's own wake: other cars' never wake it) or the engine stops
    /// ([`Live::wake_lanes`]), `also` looked at every [`LANE_LOOK_EVERY`] (outside the lock live reads take). Whether
    /// it waited at all.
    pub(crate) fn wait_not_busy(
        &self,
        car: CarId,
        until: Instant,
        also: impl Fn() -> bool,
        stop: impl Fn() -> bool,
    ) -> bool {
        // (counted, and the car's entry kept with its wake, while it waits)
        struct Counted<'a>(&'a Live, CarId);
        impl Drop for Counted<'_> {
            fn drop(&mut self) {
                self.0.lanes_waiting.fetch_sub(1, Ordering::SeqCst);
                let mut m = lock(&self.0.waiting_on);
                if let Some(b) = m.get_mut(&self.1) {
                    b.lanes = b.lanes.saturating_sub(1);
                    if b.n == 0 && b.lanes == 0 {
                        m.remove(&self.1);
                    }
                }
            }
        }
        self.lanes_waiting.fetch_add(1, Ordering::SeqCst);
        let wake = {
            let mut m = lock(&self.waiting_on);
            let b = m.entry(car).or_default();
            b.lanes += 1;
            b.wake.clone()
        };
        let _counted = Counted(self, car);
        let mut waited = false;
        loop {
            // (looked at before the lock: it takes another, and is not woken for)
            let also_now = also();
            let m = lock(&self.waiting_on);
            let busy = m.get(&car).is_some_and(|b| b.n > 0);
            if !busy && !also_now {
                return waited;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || stop() {
                return waited;
            }
            waited = true;
            drop(wake.wait_timeout(m, left.min(LANE_LOOK_EVERY)).unwrap_or_else(std::sync::PoisonError::into_inner));
        }
    }

    /// A read of the car's store (`f`) made outside [`Engine::live_read`], with nothing kept of it: on a thread that
    /// makes a Now or a page that must not wait long ([`live_reads`]), it waits for other work that holds the store as
    /// such a read does ([`Maker`]; the store then counting as held as there), and is `None` when that work holds it
    /// past the wait (the caller stands in for it with what it has: [`crate::Inner::car_zone`]'s zone last found).
    /// Elsewhere `f` as it is.
    pub(crate) fn read_unless_held<T>(&self, car: CarId, f: impl FnOnce() -> T) -> Option<T> {
        let Some(maker) = LIVE_READS.get() else { return Some(f()) };
        let now = std::time::Instant::now();
        let tick_held = maker == Maker::Tick && lock(&self.tick_held).get(&car).is_some_and(|u| *u > now);
        let held = KEPT_USED.get() || tick_held || lock(&self.store_held).get(&car).is_some_and(|u| *u > now);
        let (full, short) = maker.waits();
        // (the wait cut to what is left of a send's deadline, [`live_reads_until`])
        let (wait, cut) = wait_left(if held { short } else { full });
        let waiting = (maker == Maker::Now).then(|| self.waiting_on_car(car));
        let (r, busy) = db::waiting_at_most_by(wait, DEADLINE.get(), f);
        drop(waiting);
        if !busy {
            return Some(r);
        }
        let cut = cut || deadline_past();
        if cut {
            lock(&self.stats).past_deadline += 1;
        }
        match maker {
            Maker::Now if !held && !cut => {
                lock(&self.store_held).insert(car, std::time::Instant::now() + KEPT_SENT_AGAIN);
            }
            Maker::Tick if !held => {
                lock(&self.tick_held).insert(car, std::time::Instant::now() + TICK_HELD);
            }
            Maker::Now | Maker::Tick => {}
        }
        KEPT_USED.set(true);
        None
    }

    /// What the car's lane decoded of the log, when it was decoded with this DBC set and GPS layout
    /// ([`Engine::live_keep_lane_read`]).
    fn take_lane_read(&self, name: &str, profile: &str, gps: Option<&model::gps::GpsLayout>) -> Option<LaneRead> {
        let mut kept = lock(&self.lane_reads);
        let i = kept.iter().position(|k| k.name == name)?;
        kept.remove(i).filter(|k| k.profile == profile && k.gps.as_ref() == gps)
    }

    /// The reading of a log the fast path made, when it has one (taken: the pipeline uses it once).
    pub(crate) fn take_reading(&self, name: &str) -> Option<crate::ahead::Read> {
        let mut r = lock(&self.readings);
        let i = r.kept.iter().position(|(n, _, _)| n == name)?;
        let (_, read, bytes) = r.kept.remove(i)?;
        r.bytes = r.bytes.saturating_sub(bytes);
        Some(read)
    }

    fn keep_reading(&self, name: &str, read: crate::ahead::Read) {
        let bytes = reading_bytes(&read);
        let mut r = lock(&self.readings);
        if let Some(i) = r.kept.iter().position(|(n, _, _)| n == name)
            && let Some((_, _, b)) = r.kept.remove(i)
        {
            r.bytes = r.bytes.saturating_sub(b);
        }
        r.kept.push_back((name.to_string(), read, bytes));
        r.bytes += bytes;
        // (the oldest let go first, past the count or the bytes kept at most; the newest is kept whatever its size)
        let (most, mut evicted) = (readings_kept(), 0);
        while r.kept.len() > most || (r.bytes > READINGS_BYTES_MAX && r.kept.len() > 1) {
            let Some((_, _, b)) = r.kept.pop_front() else { break };
            r.bytes = r.bytes.saturating_sub(b);
            evicted += 1;
        }
        drop(r);
        if evicted > 0 {
            lock(&self.stats).readings_evicted_unused += evicted;
        }
    }

    /// When the car's newest data of `input` arrived as the fast path saw it (`None`: none seen yet).
    pub(crate) fn arrived_of(&self, car: CarId, input: Input) -> Option<u64> {
        lock(&self.arrived).get(&(car, input)).copied()
    }

    /// The drive or charge the car's newest values show going on (`None`: neither, or no values for two minutes
    /// before `at_ms`, the car's Now).
    pub(crate) fn activity(&self, car: CarId, at_ms: u64) -> Option<Activity> {
        lock(&self.activity).get(&car).filter(|a| a.last_ms.saturating_add(JOIN_GAP_MS) >= at_ms).cloned()
    }

    /// Whether the car stood still through a stretch nothing is known of, as last worked out (`None`: not yet;
    /// [`crate::query::now`]'s parked since).
    pub(crate) fn stood(&self, car: CarId, gap: (u64, u64)) -> Option<bool> {
        lock(&self.stood).get(&car)?.get(&gap).copied()
    }

    /// Keeps what [`Live::stood`] answers (a car's newest few hundred stretches).
    pub(crate) fn note_stood(&self, car: CarId, gap: (u64, u64), stood: bool) {
        const MOST: usize = 512;
        let mut m = lock(&self.stood);
        let of = m.entry(car).or_default();
        of.insert(gap, stood);
        if of.len() > MOST {
            of.pop_first();
        }
    }

    /// The newest drive or charge the car's newest values showed up to `at_ms` (the car's Now), going on or ended
    /// since ([`Live::ended`]): a state that is neither, at `at_ms`, began no earlier than its start (its since when
    /// is never from before it, whatever kept reads or the small records say; [`crate::query::now::state_now`]).
    pub(crate) fn doing_last(&self, car: CarId, at_ms: u64) -> Option<Activity> {
        let m = lock(&self.activity);
        let going = m.get(&car).cloned();
        let ended = lock(&self.ended).get(&car).cloned();
        drop(m);
        [going, ended].into_iter().flatten().filter(|a| a.last_ms <= at_ms).max_by_key(|a| a.last_ms)
    }

    /// Follows what the car does from its newest seconds (`samples` of `input`, oldest first; those before what was
    /// seen, or more than [`OLD_LOG_MS`] before the car's Now `at_ms`, say nothing new), with the gear and charge of
    /// the car's Now (`gear`, `charging`, as [`drives`] judges it) where a second says none. The second that is the
    /// car's Now (at `at_ms`) shows what the Now itself does (`now_doing`: its driving, else its stored charge), not
    /// its own gear, speed or charge: those the merge did not take (another input's gear winning for a minute, a P or
    /// a charge a speed or gear overruled) must not end a drive or a charge every reader still shows.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn note_activity(
        &self,
        car: CarId,
        input: Input,
        samples: &[Sample],
        at_ms: u64,
        gear: Option<model::Gear>,
        charging: Option<bool>,
        now_doing: Option<Doing>,
    ) {
        let mut m = lock(&self.activity);
        let mut a = m.remove(&car);
        let mut kept_ended = lock(&self.ended);
        let ended_ms = kept_ended.get(&car).map_or(0, |d| d.last_ms);
        // (seconds up to the newest of what was seen going on and what was seen end say nothing new: once a drive
        // ended, a late log of another input from before its end, replayed, never makes an older drive or charge again)
        let seen = a.as_ref().map_or(0, |a| a.last_ms).max(ended_ms);
        // (the newest drive or charge a second here ended: one showing neither, another, or the same after a gap)
        let mut ended: Option<Activity> = None;
        for s in samples.iter().filter(|s| s.t_ms > seen && s.t_ms.saturating_add(OLD_LOG_MS) >= at_ms) {
            let Some(doing) = doing_of(s, gear, charging) else {
                if let Some(a) = a.as_mut() {
                    a.start_odometer_km = a.start_odometer_km.or(s.odometer_km);
                }
                continue;
            };
            let doing = if s.t_ms >= at_ms { now_doing } else { doing };
            a = match (a, doing) {
                (Some(mut a), Some(d)) if a.doing == d && s.t_ms <= a.last_ms.saturating_add(a.join_gap_ms(input)) => {
                    a.last_ms = s.t_ms;
                    a.start_odometer_km = a.start_odometer_km.or(s.odometer_km);
                    a.inputs.insert(input);
                    Some(a)
                }
                (prev, Some(d)) => {
                    ended = prev.or(ended);
                    let mut inputs = model::Inputs::NONE;
                    inputs.insert(input);
                    Some(Activity {
                        doing: d,
                        start_ms: s.t_ms,
                        last_ms: s.t_ms,
                        start_odometer_km: s.odometer_km,
                        inputs,
                    })
                }
                (prev, None) => {
                    ended = prev.or(ended);
                    None
                }
            };
        }
        // (only a newer one replaces the one kept: never one that ended before it)
        if let Some(done) = ended.filter(|d| d.last_ms > ended_ms) {
            kept_ended.insert(car, done);
        }
        drop(kept_ended);
        if let Some(a) = a {
            m.insert(car, a);
        }
    }

    /// A merge could not read the API's newest fix ([`LiveStats::fix_skipped`]).
    pub(crate) fn note_fix_skipped(&self) {
        lock(&self.stats).fix_skipped += 1;
    }

    pub(crate) fn note_sent_by_log(&self) {
        lock(&self.stats).sent_by_log += 1;
    }

    /// A part of a merge took `us` µs since `t` ([`LiveStats::merge`]).
    pub(crate) fn note_spent(&self, what: Spend, t: Instant) {
        self.note_us(what, us_since(t));
    }

    /// A part of a merge took `took` ([`LiveStats::merge`]).
    pub(crate) fn note_waited(&self, what: Spend, took: std::time::Duration) {
        self.note_us(what, u64::try_from(took.as_micros()).unwrap_or(u64::MAX));
    }

    fn note_us(&self, what: Spend, us: u64) {
        let mut s = lock(&self.stats);
        let m = &mut s.merge;
        match what {
            Spend::LockWait => m.lock_wait.add(us),
            Spend::NowTimes => m.now_times.add(us),
            Spend::ThroughWait => m.through_wait.add(us),
            Spend::SetNow => m.set_now.add(us),
            Spend::OffCan => m.off_can.add(us),
        }
    }

    /// The newest fix an API input sent for the car as known here ([`Live::api_fix`]).
    pub(crate) fn api_fix(&self, car: CarId) -> Option<(Sample, Input)> {
        lock(&self.api_fix).get(&car).map(|f| f.fix.clone())
    }

    /// Notes an API input's fix of the car, merged into its Now (`stored`: `false`, not in the store yet) or just
    /// stored (`true`): kept when it is newer than the one known.
    pub(crate) fn note_api_fix(&self, car: CarId, fix: Option<(Sample, Input)>, stored: bool) {
        let Some(fix) = fix else { return };
        let mut m = lock(&self.api_fix);
        // (a fix stored: a read of the store's made before it may not have it, and never replaces what is known now)
        if stored {
            self.api_fix_changed(car);
        }
        // (the same fix merged and stored: stored)
        let t = fix.0.t_ms;
        if m.get(&car).is_none_or(|k| k.fix.0.t_ms < t || (k.fix.0.t_ms == t && (stored || !k.stored))) {
            m.insert(car, ApiFixKnown { fix, stored });
        }
    }

    /// Where the changes of the car's API fix known here stand: taken just before a read of the store's newest fix,
    /// and given with it to [`Live::api_fix_read`].
    pub(crate) fn api_fix_mark(&self, car: CarId) -> u64 {
        let _m = lock(&self.api_fix);
        lock(&self.api_fix_changes).get(&car).copied().unwrap_or(0)
    }

    /// Counts a change of the car's API fix known here by the store ([`Live::api_fix_changes`]); with
    /// [`Live::api_fix`]'s lock held.
    fn api_fix_changed(&self, car: CarId) {
        *lock(&self.api_fix_changes).entry(car).or_default() += 1;
    }

    /// The API's newest fix as the car's store gave it just now (`None`: none stored), read after `mark`
    /// ([`Live::api_fix_mark`]): what is known here from then on, whatever was known before, even a newer one (the
    /// store's data re-dated to another time zone, or rewritten, since it was noted). Only a fix merged into the Now
    /// and not stored yet stays when it is newer: the store has not got it. A read the store changed after (a fix
    /// stored, another read put in place, the data re-dated, all since `mark`) is not put in place: it may be older
    /// than what the change left.
    pub(crate) fn api_fix_read(&self, car: CarId, fix: Option<(Sample, Input)>, mark: u64) {
        let mut m = lock(&self.api_fix);
        if lock(&self.api_fix_changes).get(&car).copied().unwrap_or(0) != mark {
            return;
        }
        let merged_newer =
            m.get(&car).is_some_and(|k| !k.stored && fix.as_ref().is_none_or(|(s, _)| s.t_ms < k.fix.0.t_ms));
        if merged_newer {
            return;
        }
        self.api_fix_changed(car);
        match fix {
            Some(fix) => m.insert(car, ApiFixKnown { fix, stored: true }),
            None => m.remove(&car),
        };
    }

    /// A place among the logs the cars' threads decode at once, waited for while the machine's cores (or a test's
    /// limit) all decode one: with 256 cars sending at once, the decodes (each a few ms, a minute's frames and samples
    /// in memory) take turns, never all at once. Held for the decode alone: a car that then waits for its Now lock or
    /// its store keeps no other car's decode waiting.
    pub(crate) fn decode_slot(&self) -> DecodeSlot<'_> {
        let limit = match self.decode_limit.load(Ordering::SeqCst) {
            0 => std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get),
            n => usize::try_from(n).unwrap_or(usize::MAX),
        };
        let mut n = lock(&self.decoding);
        let mut waited = false;
        while n.0 >= limit {
            if !waited {
                n.1 += 1;
            }
            waited = true;
            n = self.decode_ended.wait(n).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        n.0 += 1;
        n.1 -= usize::from(waited);
        let now = n.0 as u64;
        drop(n);
        let mut s = lock(&self.stats);
        s.max_decoding = s.max_decoding.max(now);
        s.decode_waits += u64::from(waited);
        DecodeSlot(self)
    }

    /// Forgets the API fix known of the car (its API data re-dated or rewritten): the next merge reads the store's.
    pub(crate) fn forget_api_fix(&self, car: CarId) {
        let mut m = lock(&self.api_fix);
        // (a read made before the data moved, half moved, is not put in place after)
        self.api_fix_changed(car);
        m.remove(&car);
    }

    /// Forgets what is kept of a car that is gone (its store's reads kept, its API fix, its activity).
    fn forget_car(&self, car: CarId) {
        lock(&self.kept).retain(|(c, _), _| *c != car);
        lock(&self.store_held).remove(&car);
        lock(&self.tick_held).remove(&car);
        self.forget_api_fix(car);
        let mut m = lock(&self.activity);
        m.remove(&car);
        lock(&self.ended).remove(&car);
        drop(m);
        lock(&self.arrived).retain(|(c, _), _| *c != car);
    }

    fn note_arrived(&self, car: CarId, input: Input, at: u64) {
        let mut m = lock(&self.arrived);
        let t = m.entry((car, input)).or_default();
        *t = (*t).max(at);
    }
}

/// A log told by the upload judge ([`Engine::listener`]): queued for the fast path. Quick, never waits.
pub(crate) fn log_told(inner: &Weak<Inner>, key: &str, name: &str, arrived_ms: u64) {
    let Some(inner) = inner.upgrade() else { return };
    if !inner.opts.live_now {
        return;
    }
    let e = Engine { inner, view_zone: None };
    // (a newer log of a key waiting keeps the key's place in line)
    let told = {
        let mut q = lock(&e.inner.live.queue);
        let told = q.logs.tell(key, name.to_string(), LogMark::told(arrived_ms));
        e.inner.live.note_pieces(&q);
        told
    };
    match told {
        Telling::Older => return,
        Telling::Replaced => lock(&e.inner.live.stats).logs_skipped += 1,
        Telling::New => {
            e.inner.outstanding.fetch_add(1, Ordering::SeqCst);
        }
    }
    e.live_drain();
}

impl Engine {
    /// The lock around a change to the car's Now (its values and when each was recorded, read, merged and written
    /// back): the fast path ([`live`](crate::live)) takes it alone, the pipeline inside the car's lock. Never held
    /// while taking the car's lock.
    pub(crate) fn now_lock(&self, car: CarId) -> Arc<Mutex<()>> {
        lock(&self.inner.now_locks).entry(car).or_default().clone()
    }

    /// The car's stored Now, its values' times and their inputs, all of one writing: a merge writes the times and the
    /// inputs first and the Now after them, so read in between, a value would be shown with the time or the input of
    /// the one that replaces it (an API's newer place with the time of SMO's last log's). Waits [`NOW_READ_WAIT`] at
    /// most for whoever writes them, then gives the whole Now from before that write, never half of it. While a
    /// rebuild's day holds the car's Now ([`Engine::now_hold`]), the held one: the times held are its values'.
    pub(crate) fn now_read(&self, car: CarId) -> Result<NowRead> {
        self.now_read_within(car, NOW_READ_WAIT)
    }

    /// [`Engine::now_read`], waiting for no write: the Now from before the one under way.
    pub(crate) fn now_read_at_once(&self, car: CarId) -> Result<NowRead> {
        self.now_read_within(car, Duration::ZERO)
    }

    /// [`Engine::now_read`], waiting `most` at most.
    fn now_read_within(&self, car: CarId, most: Duration) -> Result<NowRead> {
        let l = self.now_lock(car);
        let until = Instant::now() + most;
        let held = loop {
            match l.try_lock() {
                Ok(held) => break Some(held),
                Err(std::sync::TryLockError::Poisoned(held)) => break Some(held.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(std::sync::TryLockError::WouldBlock) => break None,
            }
        };
        let mut read = if held.is_some() { self.now_read_kept(car)? } else { self.now_read_beside(car)? };
        drop(held);
        if let Some(n) = &mut read.now {
            crate::query::possible::clean_now(n);
        }
        Ok(read)
    }

    /// The car's Now with its values' times as they are kept now ([`Engine::now_kept`]), its values as stored: whole
    /// only under the car's Now lock.
    fn now_read_kept(&self, car: CarId) -> Result<NowRead> {
        let db = &self.inner.db;
        Ok(NowRead { now: self.now_kept(car)?, at: records::now_at(db, car)?, from: records::now_from(db, car)? })
    }

    /// [`Engine::now_read_kept`] without the car's Now lock, whoever holds it: the whole Now from before the write
    /// under way, or as it is kept while none is. Read again only when a whole write came and went during the read.
    fn now_read_beside(&self, car: CarId) -> Result<NowRead> {
        let (mut begun, mut before) = self.inner.live.now_writes_of(car);
        loop {
            if let Some(b) = before {
                return Ok(NowRead::clone(&b));
            }
            let read = self.now_read_kept(car);
            let after = self.inner.live.now_writes_of(car);
            if after.0 == begun {
                return read;
            }
            (begun, before) = after;
        }
    }

    /// [`Live::now_writing_over`] the car's Now as it is kept now. Under the car's Now lock.
    pub(crate) fn now_writing(&self, car: CarId) -> Result<NowWriting<'_>> {
        let before = self.now_read_kept(car)?;
        Ok(self.inner.live.now_writing_over(car, before))
    }

    /// Tells the test's hook ([`Live::now_write_hook`]) that the car's Now is about to be written (its Now lock held).
    pub(crate) fn now_written(&self, car: CarId) {
        let hook = lock(&self.inner.live.now_write_hook).clone();
        if let Some(h) = hook {
            h(self, car);
        }
    }

    /// Tests: `hook` is told just before the pipeline or a re-dating writes a car's Now outside the merge.
    #[doc(hidden)]
    pub fn now_write_hook_set(&self, hook: Option<NowWriteHook>) {
        *lock(&self.inner.live.now_write_hook) = hook;
    }

    /// Tests: whether the car's Now lock is held now (by any thread).
    #[doc(hidden)]
    pub fn now_lock_held_for_tests(&self, car: CarId) -> bool {
        matches!(self.now_lock(car).try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }

    /// Tests: `hook` is told just before the fast path sends a car's Now (on the car's sending thread: it may hold
    /// the send).
    #[doc(hidden)]
    pub fn live_send_hook_set(&self, hook: Option<NowWriteHook>) {
        *lock(&self.inner.live.send_hook) = hook;
    }

    /// Tests: the fast path decodes at most `limit` logs at once (`0`: the machine's cores), each held `pause_ms`.
    #[doc(hidden)]
    pub fn live_decodes_for_tests(&self, limit: u64, pause_ms: u64) {
        self.inner.live.decode_limit.store(limit, Ordering::SeqCst);
        self.inner.live.decode_pause_ms.store(pause_ms, Ordering::SeqCst);
    }

    /// Tests: the most logs decoded at once ([`LiveStats::max_decoding`]) counted again from those decoding now (the
    /// test's own places let go: the cars' decodes alone).
    #[doc(hidden)]
    pub fn live_max_decoding_reset_for_tests(&self) {
        let now = lock(&self.inner.live.decoding).0 as u64;
        lock(&self.inner.live.stats).max_decoding = now;
    }

    /// Tests: a place among the logs the fast path decodes at once, held until it drops (waiting for one first).
    #[doc(hidden)]
    pub fn live_decode_held_for_tests(&self) -> DecodeHeldForTests<'_> {
        DecodeHeldForTests { _slot: self.inner.live.decode_slot() }
    }

    /// Tests: the fast path in a burst (`Some(true)`, a new one), in none (`Some(false)`), or as its live pieces say
    /// (`None`) ([`Burst`]).
    #[doc(hidden)]
    pub fn live_burst_for_tests(&self, on: Option<bool>) {
        self.inner.live.burst.force(on);
    }

    /// How quickly new data reached the live stream.
    pub fn live_stats(&self) -> LiveStats {
        let (busy, waiting, threads) = {
            let q = lock(&self.inner.live.queue);
            let busy = q
                .cars
                .iter()
                .flat_map(|(car, c)| {
                    [("merge", c.merge_since), ("send", c.send_since)]
                        .into_iter()
                        .filter_map(move |(stage, since)| since.map(|since_ms| LiveBusy { car: *car, stage, since_ms }))
                })
                .min_by_key(|b| b.since_ms);
            let waiting = q.logs.len() + q.cars.values().map(|c| c.logs.len() + c.items.len()).sum::<usize>();
            let threads = q.cars.values().map(|c| usize::from(c.merging) + usize::from(c.sending)).sum::<usize>();
            (busy, waiting as u64, threads as u64)
        };
        let decodes_waiting = lock(&self.inner.live.decoding).1 as u64;
        LiveStats { busy, waiting, threads, decodes_waiting, ..lock(&self.inner.live.stats).clone() }
    }

    /// A read of the car's store for its Now (`what` names it, `read_for` says what it is made for besides the car,
    /// `f` makes it): on a thread that makes a Now for the live stream or a page ([`live_reads`]), it waits no longer
    /// than its maker's wait ([`Maker`]) for other work that holds the store. Past it, it gives what the same read made
    /// for the same thing gave last ([`ReadFor::answers`]), else nothing (`T::default()`: no spans, no drive or charge
    /// going on), and the Now is sent again a moment later: the Now is a moment behind in what its history says, never
    /// in its values. Elsewhere, `f` as it is.
    ///
    /// The store counts as held for [`KEPT_SENT_AGAIN`] only once a read waited all of [`LIVE_STORE_WAIT`] for it;
    /// meanwhile the car's reads wait [`LIVE_STORE_TRY`], and a miss with that wait does not make it count any longer.
    /// So the few ms a log's write or a page's read holds the store never keep a car's Nows on what was kept.
    pub(crate) fn live_read<T, E>(
        &self,
        car: CarId,
        what: &'static str,
        read_for: ReadFor,
        f: impl Fn() -> Result<T, E>,
    ) -> Result<T, E>
    where
        T: Clone + Default + Send + Sync + 'static,
    {
        Ok(self.live_read_or_blank(car, what, read_for, f)?.unwrap_or_default())
    }

    /// [`Engine::live_read`], `None` where it gives nothing (nothing kept that answers it): the caller may know better
    /// than nothing (since when the car is in its state, kept in its small records).
    pub(crate) fn live_read_or_blank<T, E>(
        &self,
        car: CarId,
        what: &'static str,
        read_for: ReadFor,
        f: impl Fn() -> Result<T, E>,
    ) -> Result<Option<T>, E>
    where
        T: Clone + Default + Send + Sync + 'static,
    {
        let Some(maker) = LIVE_READS.get() else { return f().map(Some) };
        let live = &self.inner.live;
        let now = std::time::Instant::now();
        // (a Now waits once: a read of it that did not wait for the store already, or of the car's Nows while its
        // store counts as held, waits only a moment; the tick's not at all while the store counts as held for it)
        let tick_held = maker == Maker::Tick && lock(&live.tick_held).get(&car).is_some_and(|u| *u > now);
        let held = KEPT_USED.get() || tick_held || lock(&live.store_held).get(&car).is_some_and(|u| *u > now);
        if tick_held {
            lock(&live.stats).tick_unwaited += 1;
        }
        let (full, short) = maker.waits();
        // (the send's deadline: the wait cut to what is left of it, and past it the store taken only when free at
        // once, [`live_reads_until`])
        let (wait, cut) = wait_left(if held { short } else { full });
        let waiting = (maker == Maker::Now).then(|| live.waiting_on_car(car));
        let ((r, busy), spent) = db::store_time(|| db::waiting_at_most_by(wait, DEADLINE.get(), &f));
        drop(waiting);
        READS_HELD.with_borrow_mut(|m| {
            if let Some(m) = m {
                let h = m.entry(what).or_default();
                *h = h.saturating_add(spent.held_us);
            }
        });
        if !busy {
            if let Ok(v) = &r {
                lock(&live.kept).insert((car, what), (read_for, Arc::new(v.clone())));
            }
            return r.map(Some);
        }
        let cut = cut || deadline_past();
        if cut {
            lock(&live.stats).past_deadline += 1;
        }
        match maker {
            // (a wait cut by the send's deadline is no sign of long work holding the store)
            Maker::Now if !held && !cut => {
                lock(&live.store_held).insert(car, std::time::Instant::now() + KEPT_SENT_AGAIN);
            }
            // (the tick's miss that waited all of its wait: while long work holds the store, the tick never waits for
            // it again, whatever number of cars' stores are held at once; the car's other Now reads are not changed by
            // it. A miss without waiting renews nothing: it may be a moment's write, so once the mark runs out the
            // tick waits again)
            Maker::Tick if !held => {
                lock(&live.tick_held).insert(car, std::time::Instant::now() + TICK_HELD);
            }
            Maker::Now | Maker::Tick => {}
        }
        KEPT_USED.set(true);
        let kept = lock(&live.kept)
            .get(&(car, what))
            .filter(|(made_for, _)| made_for.answers(&read_for))
            .and_then(|(_, v)| v.downcast_ref::<T>().cloned());
        let mut s = lock(&live.stats);
        match kept {
            Some(v) => {
                s.kept_reads += 1;
                Ok(Some(v))
            }
            None => {
                s.blank_reads += 1;
                drop(s);
                BLANKS.with_borrow_mut(|b| b.push(what));
                Ok(None)
            }
        }
    }

    /// A read of the car's store the fast path's merge needs (`f`), made before the car's Now lock is taken: waiting
    /// as a Now's reads do ([`Engine::live_read`], the store then counting as held as there), `None` when other work
    /// holds the store past it. Nothing is kept: the merge leaves out what needs it rather than use an old answer.
    pub(crate) fn live_try_read<T>(&self, car: CarId, f: impl FnOnce() -> Result<T>) -> Result<Option<T>> {
        let live = &self.inner.live;
        let held = lock(&live.store_held).get(&car).is_some_and(|u| *u > std::time::Instant::now());
        let (full, short) = Maker::Now.waits();
        let _waiting = live.waiting_on_car(car);
        match db::waiting_at_most(if held { short } else { full }, f) {
            (r, false) => r.map(Some),
            (_, true) => {
                if !held {
                    lock(&live.store_held).insert(car, std::time::Instant::now() + KEPT_SENT_AGAIN);
                }
                Ok(None)
            }
        }
    }

    /// An API input's samples for the fast path (before they are stored, in the background).
    pub(crate) fn live_points(&self, input: Input, car: CarId, samples: &[Sample]) {
        if samples.is_empty() {
            return;
        }
        self.live_push(Item::Points { input, car, samples: samples.to_vec() });
    }

    pub(crate) fn live_off_can(&self, input: Input, car: CarId, at_ms: u64, values: &model::OffCan) {
        self.live_push(Item::OffCan { input, car, at_ms, values: Box::new(values.clone()) });
    }

    pub(crate) fn live_meta(&self, input: Input, car: CarId, meta: &tesla::ApiMeta) {
        self.live_push(Item::Meta { input, car, meta: Box::new(meta.clone()) });
    }

    fn live_push(&self, item: Item) {
        if !self.inner.opts.live_now {
            return;
        }
        self.inner.outstanding.fetch_add(1, Ordering::SeqCst);
        let car = item.car();
        let (dropped, passed) = {
            let mut g = lock(&self.inner.live.queue);
            let q = &mut *g;
            // (a value set whose merge a newer one waiting makes no difference to: passed over, [`queue_item`])
            let passed = queue_item(&mut q.cars.entry(car).or_default().items, item);
            q.items = (q.items + 1).saturating_sub(passed);
            // past [`ITEMS_KEPT`] of every car's, the oldest of the car with the most waiting goes to the pipeline
            let mut dropped = 0;
            while q.items > ITEMS_KEPT {
                let Some(c) = q.cars.values_mut().max_by_key(|c| c.items.len()) else { break };
                if c.items.pop_front().is_none() {
                    break;
                }
                q.items -= 1;
                dropped += 1;
            }
            self.inner.live.note_pieces(q);
            (dropped, passed as u64)
        };
        if dropped + passed > 0 {
            self.inner.outstanding.fetch_sub(dropped + passed, Ordering::SeqCst);
            let mut s = lock(&self.inner.live.stats);
            s.items_dropped += dropped;
            s.items_passed_over += passed;
        }
        self.live_car_start(car);
    }

    /// Starts the car's thread that merges its data waiting into its Now, unless one runs (it is woken: it may be
    /// waiting for more). It goes a moment after none waits ([`LINGER`]).
    fn live_car_start(&self, car: CarId) {
        {
            let mut q = lock(&self.inner.live.queue);
            let c = q.cars.entry(car).or_default();
            if c.merging {
                c.wake.notify_all();
                return;
            }
            c.merging = true;
        }
        // (it writes the car's Now: none starts once the engine is stopping, and a stop waits for a piece under way,
        // [`car_merges`])
        if self.is_stopping() {
            self.live_car_let_go(car);
            return;
        }
        let (weak, queue, stopping) =
            (Arc::downgrade(&self.inner), self.inner.live.queue.clone(), self.inner.stopping.clone());
        let linger = self.live_linger();
        let spawned = std::thread::Builder::new()
            .name("engine-live-car".into())
            .spawn(move || car_merges(&weak, &queue, &stopping, car, linger));
        if spawned.is_err() {
            self.live_car_let_go(car);
        } else {
            lock(&self.inner.live.stats).threads_started += 1;
        }
    }

    /// How long a car's thread waits for more before it goes ([`LINGER`]; tests may set another).
    fn live_linger(&self) -> Duration {
        match self.inner.live.linger_ms.load(Ordering::SeqCst) {
            0 => LINGER,
            ms => Duration::from_millis(ms),
        }
    }

    /// The car's data waiting let go (counted done), no thread merging it: the pipeline's pass brings its Now up to
    /// date as before.
    fn live_car_let_go(&self, car: CarId) {
        let n = {
            let mut q = lock(&self.inner.live.queue);
            let n = q.let_go_merging(car);
            // (the pieces let go are live pieces fewer: the burst may be ending)
            self.inner.live.note_pieces(&q);
            n
        };
        self.inner.outstanding.fetch_sub(n, Ordering::SeqCst);
    }

    /// A log told of a CAN key given to the key's car (by the thread draining the logs told): one waiting of the
    /// same key that is older goes (counted skipped), or this one if it is the older.
    fn live_give_log(&self, car: CarId, key: String, name: String, mut mark: LogMark) {
        mark.drained = Some(Instant::now());
        let skipped = {
            let mut q = lock(&self.inner.live.queue);
            let skipped = q.cars.entry(car).or_default().logs.tell(&key, name, mark) != Telling::New;
            // (one skipped is one live piece fewer: the burst may end on it)
            self.inner.live.note_pieces(&q);
            skipped
        };
        if skipped {
            lock(&self.inner.live.stats).logs_skipped += 1;
            self.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
        }
        self.live_car_start(car);
    }

    /// Starts the thread that gives the logs told to their cars, unless one runs. It goes when none waits.
    fn live_drain(&self) {
        {
            let mut q = lock(&self.inner.live.queue);
            if q.draining {
                return;
            }
            q.draining = true;
        }
        // (it writes the car's Now and the inputs' values: none starts once the engine is stopping, and a stop waits for
        // one under way, which lets the rest go at its next piece, [`Engine::stop_writers`])
        let Some(writer) = self.writer() else {
            self.live_let_go();
            return;
        };
        let weak = Arc::downgrade(&self.inner);
        let spawned = std::thread::Builder::new().name("engine-live".into()).spawn(move || {
            let _writer = writer;
            drain(&weak);
        });
        if spawned.is_err() {
            // (no thread: the pipeline's pass brings the Now up to date as before)
            self.live_let_go();
        }
    }

    /// The fast path's queue let go (counted done), no thread draining it: the pipeline's pass brings the Now up to
    /// date as before (at the next start, once the engine stopped).
    fn live_let_go(&self) {
        let mut q = lock(&self.inner.live.queue);
        q.draining = false;
        let n = q.logs.len();
        q.logs.clear();
        self.inner.live.note_pieces(&q);
        self.inner.outstanding.fetch_sub(n as u64, Ordering::SeqCst);
    }

    /// A log's newest values into the car's Now and the Now on the live stream.
    fn live_log(&self, car: CarId, name: &str, mut mark: LogMark) -> Result<()> {
        let db = &self.inner.db;
        let skip = || lock(&self.inner.live.stats).logs_skipped += 1;
        let Some(c) = db.car(car)? else {
            self.inner.live.forget_car(car);
            return Ok(());
        };
        if crate::query::fleet::is_sold(self, car) {
            skip();
            return Ok(());
        }
        let start = records::name_start_ms(name).unwrap_or(0);
        let kept_at = db.entry(car)?.and_then(|x| x.summary.now).map(|n| n.at_ms);
        if kept_at.is_some_and(|k| start.saturating_add(OLD_LOG_MS) < k) {
            skip();
            return Ok(());
        }
        let profile = c.profile().dbc_name().to_string();
        let gps = self.gps_layout(car)?;
        // (the car's lane decoded it already, the fast path behind: what it read is merged, the log not decoded again,
        // before a turn to decode is waited for and once it came)
        let lane_read = || self.inner.live.take_lane_read(name, &profile, gps.as_ref());
        let mut reused = lane_read();
        // (the log read and decoded taking turns with the other cars' at most the machine's cores at once)
        let mut read = None;
        if reused.is_none() {
            let _slot = self.inner.live.decode_slot();
            let pause = self.inner.live.decode_pause_ms.load(Ordering::SeqCst);
            if pause > 0 {
                std::thread::sleep(Duration::from_millis(pause));
            }
            reused = lane_read();
            if reused.is_none() {
                mark.decode_started = Some(Instant::now());
                let stored = self.read_stored(name)?;
                let Some((bytes, side)) = &stored else { return Ok(()) };
                let decoded = timeline::read_log_with(
                    bytes,
                    side,
                    dbc::Profile::from_name(&profile),
                    self.inner.opts.sample,
                    gps,
                );
                mark.decoded = Some(Instant::now());
                read = Some((stored, decoded));
            }
        }
        if let Some(r) = reused {
            lock(&self.inner.live.stats).logs_reused += 1;
            if !crate::pipeline::other_vin(&c, r.vin.as_ref()) && !r.samples.is_empty() {
                self.live_log_merge(car, &r.samples, mark)?;
            }
            // (the lane is done with the log: nothing kept for it)
            return Ok(());
        }
        let Some((stored, decoded)) = read else { return Ok(()) };
        lock(&self.inner.live.stats).logs_read += 1;
        let usable = match &decoded {
            Ok(r) => !crate::pipeline::other_vin(&c, r.vin.as_ref()) && !r.samples.is_empty(),
            Err(_) => false,
        };
        if usable && let Ok(r) = &decoded {
            self.live_log_merge(car, &r.samples, mark)?;
        }
        self.inner
            .live
            .keep_reading(name, crate::ahead::Read { stored: Ok(stored), profile, gps, decoded: Some(decoded) });
        Ok(())
    }

    /// A log's samples into the car's Now, and the Now on the live stream.
    /// The log's time to the live stream is noted once the send that carries its values has emitted the Now
    /// ([`Engine::live_emit`]).
    fn live_log_merge(&self, car: CarId, samples: &[Sample], mut mark: LogMark) -> Result<()> {
        self.note_now_live(car, &self.guarded(car, samples, Input::Smo)?, Input::Smo)?;
        self.inner.live.note_arrived(car, Input::Smo, mark.arrived_ms);
        mark.merged = Some(Instant::now());
        let dropped = {
            // (before the send is asked for: the send that takes it began after the merge, its Now has the values)
            let mut q = lock(&self.inner.live.queue);
            let marks = &mut q.cars.entry(car).or_default().marks;
            marks.push(mark);
            let dropped = marks.len() > MARKS_KEPT;
            if dropped {
                marks.remove(0);
            }
            dropped
        };
        if dropped {
            // (the queue's lock let go first)
            lock(&self.inner.live.stats).logs_untimed += 1;
        }
        self.live_send(car);
        Ok(())
    }

    /// What the car's lane decoded of a log the fast path had not read yet (it was behind), kept for it so it does
    /// not decode the log again ([`Engine::live_log`]): only for a log it would read (newer than [`OLD_LOG_MS`]
    /// before the car's Now), and only with the fast path on.
    pub(crate) fn live_keep_lane_read(
        &self,
        car: CarId,
        name: &str,
        profile: &str,
        gps: Option<model::gps::GpsLayout>,
        read: &timeline::LogRead,
    ) -> Result<()> {
        // (an engine never started, a full rebuild's shadow: no fast path reads its logs)
        if !self.inner.opts.live_now || lock(&self.inner.rx).is_some() {
            return Ok(());
        }
        let start = records::name_start_ms(name).unwrap_or(0);
        let kept_at = self.inner.db.entry(car)?.and_then(|x| x.summary.now).map(|n| n.at_ms);
        if kept_at.is_some_and(|k| start.saturating_add(OLD_LOG_MS) < k) {
            return Ok(());
        }
        let r = LaneRead {
            name: name.to_string(),
            profile: profile.to_string(),
            gps,
            vin: read.vin.clone(),
            samples: read.samples.clone(),
        };
        let mut kept = lock(&self.inner.live.lane_reads);
        kept.retain(|k| k.name != name);
        kept.push_back(r);
        while kept.len() > LANE_READS_KEPT {
            kept.pop_front();
        }
        Ok(())
    }

    /// Merges a piece of an input's data into its car's Now, with `more`: the samples of the pieces of the same input
    /// waiting right behind a piece of samples, merged with it in one ([`points_behind`]).
    fn live_item(&self, item: Item, more: Vec<Vec<Sample>>) -> Result<()> {
        let began = crate::now_ms();
        let car = match item {
            Item::Points { input, car, samples } => {
                if self.db().car(car)?.is_none() {
                    // (a car removed: what is kept of it goes)
                    self.inner.live.forget_car(car);
                    return Ok(());
                }
                let batched = more.len() as u64;
                let samples = joined(input, std::iter::once(samples).chain(more).collect());
                if samples.is_empty() {
                    return Ok(());
                }
                let told = self.guarded(car, &samples, input)?;
                self.note_now_live(car, &told[told.len().saturating_sub(API_SAMPLES)..], input)?;
                self.inner.live.note_arrived(car, input, began);
                // (each piece joined sent on with the first: [`LiveStats::sent`] counts pieces)
                lock(&self.inner.live.stats).sent += batched;
                car
            }
            Item::OffCan { input, car, at_ms, values } => {
                if !self.put_off_can(input, car, at_ms, *values)? {
                    return Ok(());
                }
                self.inner.live.note_arrived(car, input, began);
                car
            }
            Item::Meta { input, car, meta } => {
                if !self.put_api_meta_values(input, car, *meta)? {
                    return Ok(());
                }
                car
            }
        };
        self.live_send(car);
        lock(&self.inner.live.stats).last_api_ms = Some(crate::now_ms().saturating_sub(began));
        Ok(())
    }

    /// The car's Now on the live stream at once, whatever rebuild runs, for a piece of the fast path's data
    /// ([`Engine::live_send_ask`]).
    fn live_send(&self, car: CarId) {
        lock(&self.inner.live.stats).sent += 1;
        self.live_send_ask(car);
    }

    /// The car's Now on the live stream at once: by the car's sending thread, started unless one runs (woken: it may
    /// be waiting for more), its reads of the car's store not waiting long. A send asked for while one is under way is
    /// one more, however many are asked for.
    pub(crate) fn live_send_ask(&self, car: CarId) {
        self.live_send_ask_as(car, false);
    }

    /// [`Engine::live_send_ask`]; `again_only`: no send asked for, the same Now sent again [`KEPT_SENT_AGAIN`] from
    /// now ([`Engine::live_send_again_ask`]).
    fn live_send_ask_as(&self, car: CarId, again_only: bool) {
        {
            let mut q = lock(&self.inner.live.queue);
            let c = q.cars.entry(car).or_default();
            if again_only {
                let at = Instant::now() + KEPT_SENT_AGAIN;
                c.again_at = Some(c.again_at.map_or(at, |t| t.min(at)));
            } else {
                c.send = true;
                c.asked = c.asked.wrapping_add(1);
            }
            if c.sending {
                c.wake.notify_all();
                return;
            }
            c.sending = true;
        }
        let (weak, queue, stopping) =
            (Arc::downgrade(&self.inner), self.inner.live.queue.clone(), self.inner.stopping.clone());
        let linger = self.live_linger();
        let spawned = std::thread::Builder::new()
            .name("engine-live-send".into())
            .spawn(move || car_sends(&weak, &queue, &stopping, car, linger));
        if spawned.is_err() {
            let mut q = lock(&self.inner.live.queue);
            if let Some(c) = q.cars.get_mut(&car) {
                c.send = false;
                c.sending = false;
                c.again_at = None;
            }
            q.tidy(car);
        } else {
            lock(&self.inner.live.stats).threads_started += 1;
        }
    }

    /// Sends the car's Now on the live stream (it counts as the throttle's last send), its reads of the car's store
    /// not waiting long ([`live_reads`]): whether a read gave what it gave before (the store held by other work).
    ///
    /// `again`: no send was asked for since the last, this one is only that Now again, made once the store may
    /// answer. Made with what reads of the held store gave before all the same, nothing stored changed since the
    /// last: it goes out as such ([`crate::Event::Now`]'s `again`), so MQTT does not publish it again (its own reads
    /// of the store would wait for the hold too) nor is a new time the car's state word changes at worked out from
    /// the old spans.
    ///
    /// `marks`: the logs whose values were merged before this send (begun at `began`) was taken, timed to its emit
    /// ([`LiveStats::log_stages`]).
    fn live_emit(&self, car: CarId, again: bool, marks: &[LogMark], began: Instant) -> bool {
        if self.inner.events.receiver_count() == 0 {
            // (no Now goes out: the logs it would have carried have no time to the stream)
            lock(&self.inner.live.stats).logs_untimed += marks.len() as u64;
            return false;
        }
        if let Some(n) = lock(&self.inner.now_sent).get_mut(&car) {
            n.last_ms = Some((self.inner.opts.clock)());
            n.held = false;
        }
        // (each part timed: [`LiveStats::send`])
        let (mut view_us, mut emit_us) = (0, None);
        let mut emitted_at = None;
        let mut build = (0, 0);
        let outer = READS_HELD.replace(Some(BTreeMap::new()));
        // (all its reads of the car's store within one deadline: [`SEND_DEADLINE`]; the send counted whole as the
        // car's live work under way, its lane beginning no run between two of its reads, [`Live::wait_not_busy`])
        let deadline = Instant::now() + SEND_DEADLINE;
        let waiting = self.inner.live.waiting_on_car(car);
        let ((((), kept), store), tails) = tails_after(|| {
            db::store_time(|| {
                live_reads_until(deadline, || {
                    let t = Instant::now();
                    // (nothing decoded for the car's build nor its day records written meanwhile: the car's build as
                    // kept, [`crate::query::vehicle::BuildRead::Kept`]; counted, [`SendSpent::build_decoded`])
                    let view;
                    (view, build) = counting_build(|| crate::query::now::shown_view(self, car));
                    let viewed = Instant::now();
                    view_us = us_since(t);
                    if let Ok(now) = view {
                        let again = again && KEPT_USED.get();
                        let t = Instant::now();
                        self.emit(crate::Event::Now { car, now: Arc::new(now), shown_only: false, again, seq: 0 });
                        emit_us = Some(us_since(t));
                        emitted_at = Some((viewed, Instant::now()));
                    }
                })
            })
        });
        let reads = READS_HELD.replace(outer).unwrap_or_default();
        // (when the car's state word changes next, read once the Now is out: not in the send's time nor its deadline,
        // but still as the car's live work, so its lane, woken by the end of it, does not take the store first)
        self.state_timers(tails, kept);
        drop(waiting);
        let mut s = lock(&self.inner.live.stats);
        let send = &mut s.send;
        send.store_wait.add(store.waited_us);
        send.store_held.add(store.held_us);
        for (what, us) in reads {
            send.store_held_by_read.entry(what).or_default().add(us);
        }
        send.view.add(view_us);
        if let Some(us) = emit_us {
            send.emit.add(us);
        }
        send.build_decoded += build.0;
        send.build_written += build.1;
        if let Some((viewed, emitted)) = emitted_at {
            for m in marks {
                let took = s.log_stages.add(m, began, viewed, emitted) / 1_000;
                s.last_log_ms = Some(took);
                s.max_log_ms = s.max_log_ms.max(took);
            }
        } else {
            s.logs_untimed += marks.len() as u64;
        }
        kept
    }

    /// After a send of the cars' Nows ([`tails_after`]): when each one's state word changes next
    /// ([`Engine::now_again_when_it_changes`]), its read of the car's store waiting [`LIVE_STORE_TRY`] at most for
    /// other work holding it, not at all when the send's own reads found it held (`kept`: the Now is sent again a
    /// second later, and this read with it). A miss gives what the read gave before, as the send's reads do; it never
    /// has the Now sent again by itself, nor keeps the car's next send waiting long.
    pub(crate) fn state_timers(&self, cars: Vec<CarId>, kept: bool) {
        for car in cars {
            let wait = if kept { Duration::ZERO } else { LIVE_STORE_TRY };
            live_reads_until(Instant::now() + wait, || self.now_again_when_it_changes(car));
        }
    }

    /// Waits at most `wait` until no car's Now send is asked for or under way (the cars' sending threads, [`car_sends`]):
    /// whether none is. A stop's first step ([`Engine::stopping`], then the wait for the writers, whose merges ask for
    /// the sends) calls it while the live stream still reaches the pages, so a Now stored before the stop is sent
    /// before the stream closes; a sending thread makes the send asked for and goes once the engine is stopping.
    pub fn live_sends_end(&self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        loop {
            let busy = lock(&self.inner.live.queue).cars.values().any(|c| c.send || c.send_since.is_some());
            if !busy {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// [`Engine::emit_now`] made its Now with what reads of the held store gave before: the car's sending thread sends
    /// it again [`KEPT_SENT_AGAIN`] later as it does after a send of its own: no send is asked for, so that one goes as
    /// the same Now again ([`crate::Event::Now`]'s `again`, while it too reads what was kept, and no send was asked
    /// for meanwhile) and MQTT does not publish it twice.
    pub(crate) fn live_send_again_ask(&self, car: CarId) {
        self.live_send_ask_as(car, true);
    }
}

/// The work of one of the fast path's threads, run so that a panic counts as failed and the thread goes on.
fn run_piece(e: &Engine, f: impl FnOnce() -> Result<()>) {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let p = &e.inner.live.panic_next;
        let n = p.load(Ordering::SeqCst);
        if n > 0 && p.compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            std::panic::resume_unwind(Box::new("a test's panic"));
        }
        f()
    }));
    let failed = match r {
        Ok(Ok(())) => None,
        Ok(Err(err)) => Some(err.to_string()),
        Err(p) => {
            let why =
                p.downcast_ref::<&str>().map(|s| (*s).to_string()).or_else(|| p.downcast_ref::<String>().cloned());
            Some(format!("panicked: {}", why.unwrap_or_default()))
        }
    };
    if let Some(why) = failed {
        tracing::warn!("live fast path: {why}");
        lock(&e.inner.live.stats).failed += 1;
    }
}

/// Waits on the car's threads' wake (the queue's lock `g` held) at most until `until`, looking at least every
/// [`LOOK_EVERY`] (the engine stopping or gone).
fn wait_for_more<'a>(
    g: std::sync::MutexGuard<'a, Queue>,
    wake: &Condvar,
    until: Instant,
) -> std::sync::MutexGuard<'a, Queue> {
    let d = until.saturating_duration_since(Instant::now()).min(LOOK_EVERY);
    wake.wait_timeout(g, d).unwrap_or_else(std::sync::PoisonError::into_inner).0
}

/// Merges one car's data waiting into its Now, one piece at a time in the order it came (its newest log of each key
/// first; an input's pieces of samples waiting one right behind another in one merge, [`points_behind`]), and asks
/// for its Now to be sent after each. Once none waits it waits [`LINGER`] for more, holding neither
/// the engine nor a writer's place, then goes; the engine stopping, what waits is let go (counted done) and it goes.
fn car_merges(weak: &Weak<Inner>, queue: &Mutex<Queue>, stopping: &AtomicBool, car: CarId, linger: Duration) {
    // (should the thread end by a panic all the same, the car's next piece of data starts another)
    struct Merging<'a>(&'a Mutex<Queue>, CarId);
    impl Drop for Merging<'_> {
        fn drop(&mut self) {
            if std::thread::panicking()
                && let Some(c) = lock(self.0).cars.get_mut(&self.1)
            {
                c.merging = false;
                c.merge_since = None;
            }
        }
    }
    let _merging = Merging(queue, car);
    loop {
        // (`pieces`: how many pieces of data the merge takes, each counted done once it ends)
        let ((log, item), began, pieces) = {
            let mut g = lock(queue);
            let idle_until = Instant::now() + linger;
            loop {
                let q = &mut *g;
                let Some(c) = q.cars.get_mut(&car) else { return };
                if stopping.load(Ordering::SeqCst) || weak.strong_count() == 0 {
                    let n = q.let_go_merging(car);
                    // (the pieces let go are live pieces fewer: the burst may be ending)
                    let inner = weak.upgrade();
                    if let Some(inner) = &inner {
                        inner.live.note_pieces(q);
                    }
                    drop(g);
                    if let Some(inner) = inner {
                        inner.outstanding.fetch_sub(n, Ordering::SeqCst);
                    }
                    return;
                }
                // (the car's logs in the order their keys came, then the inputs' pieces)
                let next = if let Some((_, name, mut mark)) = c.logs.pop() {
                    mark.merge_started = Some(Instant::now());
                    Some((Some((name, mark)), None))
                } else {
                    c.items.pop_front().map(|item| {
                        let more = points_behind(&mut c.items, &item);
                        (None, Some((item, more)))
                    })
                };
                if let Some(next) = next {
                    let began = crate::now_ms();
                    c.merge_since = Some(began);
                    let pieces = next.1.as_ref().map_or(1, |(_, more)| 1 + more.len());
                    if next.1.is_some() {
                        q.items = q.items.saturating_sub(pieces);
                    }
                    break (next, began, pieces as u64);
                }
                if Instant::now() >= idle_until {
                    // (let go under this one hold of the queue: a piece after it starts another thread)
                    c.merging = false;
                    c.merge_since = None;
                    q.tidy(car);
                    return;
                }
                let wake = c.wake.clone();
                g = wait_for_more(g, &wake, idle_until);
            }
        };
        let Some(inner) = weak.upgrade() else { return };
        let e = Engine { inner, view_zone: None };
        // (it writes the car's Now: none once the engine is stopping, and a stop waits for the piece under way)
        let Some(writer) = e.writer() else {
            e.inner.outstanding.fetch_sub(pieces, Ordering::SeqCst);
            e.live_car_let_go(car);
            return;
        };
        let active = e.inner.live.active_piece();
        let turn = Turn::begin();
        run_piece(&e, || {
            // (its reads of the car's store wait for long work only so long: [`Engine::live_read`])
            live_reads(|| match (log, item) {
                (Some((name, mark)), _) => e.live_log(car, &name, mark),
                (None, Some((item, more))) => e.live_item(item, more),
                (None, None) => Ok(()),
            })
            .0
        });
        drop(active);
        let (cpu, wall) = turn.took();
        let took = crate::now_ms().saturating_sub(began);
        {
            let mut s = lock(&e.inner.live.stats);
            s.max_merge_ms = s.max_merge_ms.max(took);
            s.items_batched += pieces - 1;
            if let Some(us) = cpu {
                s.turn_cpu_us.merge.add(us);
            }
            s.turn_wall_us.merge.add(wall);
        }
        {
            let mut q = lock(queue);
            if let Some(c) = q.cars.get_mut(&car) {
                c.merge_since = None;
            }
            // (the piece done: the burst may be ending)
            e.inner.live.note_pieces(&q);
        }
        e.inner.outstanding.fetch_sub(pieces, Ordering::SeqCst);
        drop(writer);
    }
}

/// Sends one car's Now while a send is asked for (all asked for meanwhile are one), and once more a moment later
/// when a read of its store gave what it gave before. Once none is asked for it waits [`LINGER`] for one, holding
/// nothing of the engine, then goes; once the engine is stopping it makes the send asked for, if any, and goes.
fn car_sends(weak: &Weak<Inner>, queue: &Mutex<Queue>, stopping: &AtomicBool, car: CarId, linger: Duration) {
    // (should the thread end by a panic all the same, the car's next send starts another; it lets go itself
    // otherwise, under the hold of the queue that saw nothing more to send)
    struct Sending<'a>(&'a Mutex<Queue>, CarId);
    impl Drop for Sending<'_> {
        fn drop(&mut self) {
            if std::thread::panicking()
                && let Some(c) = lock(self.0).cars.get_mut(&self.1)
            {
                c.send = false;
                c.sending = false;
                c.send_since = None;
            }
        }
    }
    let _sending = Sending(queue, car);
    // (the sends asked for as of the last one made: none asked for since, the next is the same Now again; a thread
    // started for the same Now again alone, [`Engine::live_send_again_ask`], counts those asked for so far as sent)
    let mut asked = lock(queue).cars.get(&car).filter(|c| !c.send).map(|c| c.asked);
    // (the store was held at the last send: the same Now again then, unless a newer send comes first)
    let mut again_at: Option<Instant> = None;
    loop {
        let (again, began, marks) = {
            let mut g = lock(queue);
            let idle_until = Instant::now() + linger;
            loop {
                let q = &mut *g;
                let Some(c) = q.cars.get_mut(&car) else { return };
                if let Some(t) = c.again_at.take() {
                    again_at = Some(again_at.map_or(t, |a| a.min(t)));
                }
                let stop = stopping.load(Ordering::SeqCst);
                if stop {
                    // (the same Now again is not sent once the engine is stopping: it holds nothing new)
                    again_at = None;
                }
                let now = Instant::now();
                if again_at.is_some_and(|t| now >= t) {
                    c.send = true;
                }
                let idle = !c.send && again_at.is_none() && now >= idle_until;
                // the engine stopping, a send asked for is still made (its Now was stored before it was asked for:
                // [`Engine::live_sends_end`] waits for it while the live stream still reaches the pages), then it goes
                if idle || (stop && !c.send) || weak.strong_count() == 0 {
                    // (let go under this one hold of the queue: a send asked for after it starts another thread)
                    c.send = false;
                    c.sending = false;
                    c.send_since = None;
                    q.tidy(car);
                    return;
                }
                if c.send {
                    again_at = None;
                    c.send = false;
                    let began = crate::now_ms();
                    c.send_since = Some(began);
                    // (the logs merged so far: this send's Now has their values)
                    let marks = std::mem::take(&mut c.marks);
                    break (asked.replace(c.asked) == Some(c.asked), began, marks);
                }
                let wake = c.wake.clone();
                g = wait_for_more(g, &wake, again_at.unwrap_or(idle_until));
            }
        };
        let Some(inner) = weak.upgrade() else { return };
        let e = Engine { inner, view_zone: None };
        let mut kept = false;
        let active = e.inner.live.active_piece();
        let turn = Turn::begin();
        run_piece(&e, || {
            let hook = lock(&e.inner.live.send_hook).clone();
            if let Some(h) = hook {
                h(&e, car);
            }
            kept = e.live_emit(car, again, &marks, turn.wall);
            Ok(())
        });
        drop(active);
        // (the send done: the burst may be ending)
        e.inner.live.note_pieces(&lock(queue));
        let (cpu, wall) = turn.took();
        let took = crate::now_ms().saturating_sub(began);
        {
            let mut s = lock(&e.inner.live.stats);
            s.max_send_ms = s.max_send_ms.max(took);
            if let Some(us) = cpu {
                s.turn_cpu_us.send.add(us);
            }
            s.turn_wall_us.send.add(wall);
        }
        if let Some(c) = lock(queue).cars.get_mut(&car) {
            c.send_since = None;
        }
        if kept {
            again_at = Some(Instant::now() + KEPT_SENT_AGAIN);
        }
    }
}

/// Gives the logs told to their cars (a car's own thread reads each: [`car_merges`]) in the order their keys came,
/// looking up only which car each key's is. The queue is never left marked as drained by a thread that is gone.
fn drain(weak: &Weak<Inner>) {
    // (should the thread end by a panic all the same, the next piece of data starts another)
    struct Draining<'a>(&'a Weak<Inner>);
    impl Drop for Draining<'_> {
        fn drop(&mut self) {
            if std::thread::panicking()
                && let Some(inner) = self.0.upgrade()
            {
                lock(&inner.live.queue).draining = false;
            }
        }
    }
    let _draining = Draining(weak);
    loop {
        let Some(inner) = weak.upgrade() else { return };
        let e = Engine { inner, view_zone: None };
        // (the engine stopping: what waits is let go, the thread ends)
        if e.is_stopping() {
            e.live_let_go();
            return;
        }
        let next = {
            let mut q = lock(&e.inner.live.queue);
            // (in the order the keys came, not the order they sort in)
            let next = q.logs.pop();
            if next.is_none() {
                q.draining = false;
            }
            next
        };
        let Some((key, name, at)) = next else { return };
        // (a new key's car is made by the pipeline: it has the claim)
        match e.inner.db.car_for_key(&key) {
            Ok(Some(car)) => e.live_give_log(car, key, name, at),
            other => {
                if let Err(err) = other {
                    tracing::warn!("live fast path: {err}");
                    lock(&e.inner.live.stats).failed += 1;
                } else {
                    lock(&e.inner.live.stats).logs_skipped += 1;
                }
                // (a log let go with no car to give it to is one live piece fewer: told to the burst, which would
                // otherwise stay on with nothing live left until some later piece)
                e.inner.live.note_pieces(&lock(&e.inner.live.queue));
                e.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// An API read only every ten minutes (a poll set slower): the charge it sees going on keeps when it began.
    #[test]
    fn a_charge_read_every_ten_minutes_keeps_its_start() {
        let live = Live::default();
        let t = 1_767_225_600_000;
        let read = |i: u64, on: bool| {
            let s = Sample { t_ms: t + i * 600_000, charging: Some(on), ..Sample::default() };
            let doing = on.then_some(Doing::Charging);
            live.note_activity(1, Input::TeslaApi, std::slice::from_ref(&s), s.t_ms, None, Some(on), doing);
            live.activity(1, s.t_ms).map(|a| (a.start_ms, a.last_ms))
        };
        for i in 0..4 {
            assert_eq!(read(i, true), Some((t, t + i * 600_000)));
        }
        assert_eq!(read(4, false), None);
        assert_eq!(read(5, true), Some((t + 3_000_000, t + 3_000_000)), "a reading said it was over");
    }

    #[test]
    fn a_car_in_park_or_charging_is_not_driving_by_a_small_speed_and_one_with_no_gear_and_no_charge_is() {
        use model::Gear::{D, N, P, R};
        // the gear out of P drives, whatever else
        for g in [D, R, N] {
            assert!(drives(Some(g), Some(0.0), Some(true)), "{g:?}");
        }
        // in P, or charging with no gear known: standing still, though an input says 1 mph
        assert!(!drives(Some(P), Some(1.6), None));
        assert!(!drives(Some(P), Some(1.6), Some(true)));
        assert!(!drives(None, Some(1.6), Some(true)));
        // no gear, no charge: the speed tells
        assert!(drives(None, Some(6.0), None));
        assert!(drives(None, Some(30.0), Some(false)));
        assert!(!drives(None, Some(3.2), None), "a parked car's GPS says 2 mph");
        assert!(!drives(None, None, None));
        // a second's doing the same way: charging, not driving
        let s = |gear, speed_kmh, charging| Sample { gear, speed_kmh, charging, ..Sample::default() };
        assert_eq!(doing_of(&s(Some(P), Some(1.6), Some(true)), None, None), Some(Some(Doing::Charging)));
        assert_eq!(doing_of(&s(None, Some(1.6), Some(true)), None, None), Some(Some(Doing::Charging)));
        assert_eq!(doing_of(&s(None, Some(1.6), None), None, None), Some(None));
        assert_eq!(doing_of(&s(None, Some(30.0), None), None, None), Some(Some(Doing::Driving)));
        assert_eq!(doing_of(&s(Some(D), None, Some(true)), None, None), Some(Some(Doing::Driving)));
        // a speed alone, of a car whose Now says charging or P: the car's
        assert_eq!(doing_of(&s(None, Some(1.6), None), None, Some(true)), Some(Some(Doing::Charging)));
        assert_eq!(doing_of(&s(None, Some(1.6), None), Some(P), None), Some(None));
        assert_eq!(doing_of(&s(None, None, None), Some(D), Some(true)), None);
    }

    fn kit() -> (tempfile::TempDir, Engine, CarId) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let car = db
            .create_car(model::Car {
                id: 0,
                name: "Fast".into(),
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
        let e = Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default());
        // (the car's threads go soon after their last piece: the tests see the car's queue let go)
        e.inner.live.linger_ms.store(20, Ordering::SeqCst);
        (dir, e, car)
    }

    /// A made-up log's name: the key's, started at the minute `m` of a fixed day.
    fn log_name(key: &str, m: u32) -> String {
        format!("{key}_20261108T14{m:02}00Z_1.log.xz")
    }

    #[test]
    fn drain_is_fifo_and_a_newer_log_keeps_its_key_s_place() {
        let mark = || LogMark::told(0);
        let mut t = Told::default();
        // keys in the order they come, not the order they sort in
        for key in ["c", "a", "b"] {
            assert_eq!(t.tell(key, log_name(key, 10), mark()), Telling::New);
        }
        // a newer log of a waiting key takes the older one's name and keeps the key's place; an older one is not kept
        assert_eq!(t.tell("a", log_name("a", 20), mark()), Telling::Replaced);
        assert_eq!(t.tell("c", log_name("c", 5), mark()), Telling::Older);
        assert_eq!(t.tell("b", log_name("b", 10), mark()), Telling::Replaced);
        assert_eq!(t.len(), 3);
        let first = t.pop().map(|(k, n, _)| (k, n));
        assert_eq!(first, Some(("c".to_string(), log_name("c", 10))));
        // a key given on and told again goes to the back of the line
        assert_eq!(t.tell("c", log_name("c", 30), mark()), Telling::New);
        let rest: Vec<_> = std::iter::from_fn(|| t.pop()).map(|(k, n, _)| (k, n)).collect();
        assert_eq!(
            rest,
            vec![
                ("a".to_string(), log_name("a", 20)),
                ("b".to_string(), log_name("b", 10)),
                ("c".to_string(), log_name("c", 30))
            ]
        );
        assert!(t.is_empty() && t.pop().is_none());
        assert_eq!(t.tell("d", log_name("d", 1), mark()), Telling::New);
        t.clear();
        assert!(t.is_empty() && t.pop().is_none());
    }

    /// 8 cars whose keys sort the other way round from the order their logs are told, all told while the drain is held
    /// and every car's merge held (so each log stays where the drain put it): the drain gives them to their cars in the
    /// order told, and the pieces counted waiting are those let go.
    #[test]
    fn logs_of_cars_whose_keys_sort_backwards_reach_their_cars_in_the_order_told() {
        let (_dir, e, _) = kit();
        // (made-up loggers, a car each; told 0007 first, 0000 last)
        let keys: Vec<String> = (0..8u32).map(|i| format!("cafe0000{:04}", 7 - i)).collect();
        assert!(keys.windows(2).all(|w| w[0] > w[1]));
        let cars: Vec<CarId> = keys
            .iter()
            .map(|key| {
                e.db()
                    .create_car(model::Car {
                        id: 0,
                        name: format!("Car {key}"),
                        vehicle_keys: vec![key.clone()],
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
        let before = e.inner.outstanding.load(Ordering::SeqCst);
        {
            let mut q = lock(&e.inner.live.queue);
            q.draining = true;
            for &car in &cars {
                q.cars.entry(car).or_default().merging = true;
            }
        }
        let weak = Arc::downgrade(&e.inner);
        for key in &keys {
            log_told(&weak, key, &log_name(key, 10), crate::now_ms());
        }
        assert_eq!(lock(&e.inner.live.queue).logs.len(), keys.len());
        lock(&e.inner.live.queue).draining = false;
        e.live_drain();
        let given = || {
            let q = lock(&e.inner.live.queue);
            cars.iter().all(|car| q.cars.get(car).is_some_and(|c| c.logs.len() == 1)) && !q.draining
        };
        assert!(within(std::time::Duration::from_secs(10), given), "the logs never reached their cars");
        let mut drained: Vec<(Instant, CarId)> = {
            let q = lock(&e.inner.live.queue);
            cars.iter()
                .map(|car| {
                    let c = &q.cars[car];
                    let (_, _, mark) = c.logs.logs.values().next().unwrap();
                    (mark.drained.unwrap(), *car)
                })
                .collect()
        };
        drained.sort_by_key(|&(at, _)| at);
        assert_eq!(drained.iter().map(|&(_, car)| car).collect::<Vec<_>>(), cars, "given in key order");
        assert_eq!(e.inner.outstanding.load(Ordering::SeqCst), before + keys.len() as u64);
        for &car in &cars {
            e.live_car_let_go(car);
        }
        assert_eq!(e.inner.outstanding.load(Ordering::SeqCst), before);
        assert!(lock(&e.inner.live.queue).cars.is_empty());
    }

    fn reading(t_ms: u64, outside: f64) -> Sample {
        Sample { t_ms, outside_temp_c: Some(outside), ..Sample::default() }
    }

    /// Waits (a few seconds at most) for the fast path to have no piece of data left; whether it got there.
    fn drained(e: &Engine) -> bool {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while e.inner.outstanding.load(Ordering::SeqCst) > 0 {
            if std::time::Instant::now() > until {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    fn now_at(e: &Engine, car: CarId) -> Option<u64> {
        e.db().entry(car).unwrap().and_then(|x| x.summary.now).map(|n| n.at_ms)
    }

    #[test]
    fn a_piece_of_data_whose_work_panics_leaves_the_fast_path_running_for_the_next() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.inner.live.panic_next.store(1, Ordering::SeqCst);
        e.live_points(Input::TeslaApi, car, &[reading(t - 1_000, 1.0)]);
        // (the next piece after that one's work ended: pieces of one input waiting one behind another are merged in
        // one, [`points_behind`], and fail together)
        assert!(drained(&e));
        e.live_points(Input::TeslaApi, car, &[reading(t, 2.0)]);
        assert!(drained(&e), "the fast path stopped: {} pieces wait", e.inner.outstanding.load(Ordering::SeqCst));
        // the thread counts its last piece done before it finds the queue empty and lets go of it: a moment later
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while lock(&e.inner.live.queue).cars.contains_key(&car) && std::time::Instant::now() < until {
            std::thread::yield_now();
        }
        assert!(!lock(&e.inner.live.queue).cars.contains_key(&car), "the car's queue is left marked as merged");
        assert_eq!(now_at(&e, car), Some(t));
        assert_eq!(e.live_stats().failed, 1);
        // and later data still goes through
        e.live_points(Input::TeslaApi, car, &[reading(t + 1_000, 3.0)]);
        assert!(drained(&e));
        assert_eq!(now_at(&e, car), Some(t + 1_000));
    }

    #[test]
    fn the_queue_of_an_input_s_data_stays_bounded_while_the_now_is_held() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 600_000;
        let n = ITEMS_KEPT as u64 + 50;
        {
            // the car's Now held (its merge waits): the data piles up
            let l = e.now_lock(car);
            let _held = lock(&l);
            // (the first piece taken by the car's merge, waiting for the Now, before the rest come)
            e.live_points(Input::TeslaApi, car, &[reading(t, 0.0)]);
            merge_waits(&e, car);
            for i in 1..n {
                e.live_points(Input::TeslaApi, car, &[reading(t + i * 1_000, i as f64)]);
            }
            assert!(lock(&e.inner.live.queue).items <= ITEMS_KEPT);
            assert!(e.inner.outstanding.load(Ordering::SeqCst) <= ITEMS_KEPT as u64 + 1);
            assert_eq!(e.live_stats().items_dropped, n - 1 - ITEMS_KEPT as u64, "{:?}", e.live_stats());
        }
        assert!(drained(&e));
        // the newest data is kept
        assert_eq!(now_at(&e, car), Some(t + (n - 1) * 1_000));
        // and each piece was merged on its own, joined to the piece before it, or left to the pipeline: the pieces
        // kept waiting are joined (one input's), never dropped for it
        let s = e.live_stats();
        assert_eq!(s.merge.now_times.n + s.items_batched + s.items_dropped, n, "{s:?}");
        assert_eq!((s.merge.now_times.n, s.items_batched), (2, ITEMS_KEPT as u64 - 1), "{s:?}");
    }

    /// Waits until the car's merge waits for its held Now lock (it took the piece first queued off the queue).
    fn merge_waits(e: &Engine, car: CarId) {
        assert!(within(std::time::Duration::from_secs(20), || e.inner.live.is_busy(car)), "no merge waits");
    }

    /// An input's pieces of samples waiting one behind another are merged once: one write of the Now's times and one
    /// Now, holding each newest value, as merging each in turn would (two values of one second in two pieces both
    /// kept, as local TeslaMate sends them).
    #[test]
    fn points_waiting_of_one_input_merge_once() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 600_000;
        {
            let l = e.now_lock(car);
            let _held = lock(&l);
            // (a first piece taken by the car's merge, waiting for the Now: the rest wait behind it)
            e.live_points(Input::TeslaApi, car, &[reading(t, 0.0)]);
            merge_waits(&e, car);
            for i in 1..=4 {
                e.live_points(Input::TeslaApi, car, &[reading(t + i * 1_000, i as f64)]);
            }
            let inside = Sample { t_ms: t + 4_000, inside_temp_c: Some(20.0), ..Sample::default() };
            e.live_points(Input::TeslaApi, car, &[inside]);
            assert_eq!(lock(&e.inner.live.queue).items, 5);
        }
        assert!(drained(&e));
        let s = e.live_stats();
        // (the first piece's merge, then one for the five behind it)
        assert_eq!((s.merge.now_times.n, s.merge.set_now.n, s.items_batched), (2, 2, 4), "{s:?}");
        assert_eq!(s.sent, 6, "{s:?}");
        let now = e.db().entry(car).unwrap().unwrap().summary.now.unwrap();
        assert_eq!(now.at_ms, t + 4_000);
        assert_eq!((now.sample.outside_temp_c, now.sample.inside_temp_c), (Some(4.0), Some(20.0)));
        assert_eq!(e.inner.outstanding.load(Ordering::SeqCst), 0);
    }

    /// Pieces of different inputs are never joined, even waiting one behind another: only a run of one input's is.
    #[test]
    fn points_waiting_of_mixed_inputs_are_not_joined() {
        use Input::{TeslaApi as T, TeslafiApi as F};
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 600_000;
        {
            let l = e.now_lock(car);
            let _held = lock(&l);
            e.live_points(T, car, &[reading(t, 0.0)]);
            merge_waits(&e, car);
            for (i, input) in [T, F, T, F, F].into_iter().enumerate() {
                e.live_points(input, car, &[reading(t + (i as u64 + 1) * 1_000, i as f64 + 1.0)]);
            }
        }
        assert!(drained(&e));
        let s = e.live_stats();
        // (the first piece; T, F, T each alone; the two of F last joined)
        assert_eq!((s.merge.now_times.n, s.items_batched), (5, 1), "{s:?}");
        assert_eq!(now_at(&e, car), Some(t + 5_000));
    }

    /// The pieces joined stop at another input's, another kind of piece, and [`API_SAMPLES`] in all; each piece's
    /// own seconds stay as its merge alone would have them.
    #[test]
    fn points_behind_stop_at_another_input_or_kind_and_at_api_samples() {
        use Input::{TeslaApi as T, TeslafiApi as F};
        let piece = |input, t: u64, n: usize| Item::Points {
            input,
            car: 1,
            samples: (0..n as u64).map(|k| reading(t + k * 1_000, 1.0)).collect(),
        };
        let mut q: VecDeque<Item> =
            [piece(T, 1_000, 1), piece(T, 2_000, 1), piece(F, 3_000, 1), piece(T, 4_000, 1)].into();
        let first = q.pop_front().unwrap();
        assert_eq!(points_behind(&mut q, &first).len(), 1);
        assert_eq!(queued(&q), vec![('p', F, 3_000), ('p', T, 4_000)]);
        let mut q: VecDeque<Item> = [piece(T, 1_000, 1), off(T, 1, 5, None, true), piece(T, 2_000, 1)].into();
        let first = q.pop_front().unwrap();
        assert!(points_behind(&mut q, &first).is_empty());
        assert_eq!(q.len(), 2);
        let half = API_SAMPLES / 2;
        let mut q: VecDeque<Item> = [piece(T, 0, half), piece(T, 1_000_000, half), piece(T, 2_000_000, 1)].into();
        let first = q.pop_front().unwrap();
        let more = points_behind(&mut q, &first);
        assert_eq!((more.len(), q.len()), (1, 1));
        let Item::Points { samples, .. } = first else { unreachable!() };
        assert_eq!(joined(T, std::iter::once(samples).chain(more).collect()).len(), API_SAMPLES);
        // (one piece's two samples of one second are one, the later; two pieces' are both kept, in the order they came)
        let a = vec![reading(5_000, 1.0), reading(5_400, 2.0)];
        let b = vec![Sample { t_ms: 5_200, inside_temp_c: Some(20.0), ..Sample::default() }];
        let j = joined(T, vec![a, b]);
        assert_eq!(j.len(), 2);
        assert_eq!((j[0].outside_temp_c, j[1].inside_temp_c, j[1].t_ms), (Some(2.0), Some(20.0), 5_000));
    }

    /// A second car of the kit's engine.
    fn other_car(e: &Engine, of: CarId) -> CarId {
        let mut c = e.db().car(of).unwrap().unwrap();
        c.id = 0;
        c.name = "Other".into();
        e.db().create_car(c).unwrap().id
    }

    /// Waits up to `within` for `ok`; whether it came.
    fn within(within: std::time::Duration, ok: impl Fn() -> bool) -> bool {
        let until = std::time::Instant::now() + within;
        while !ok() {
            if std::time::Instant::now() > until {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        true
    }

    /// Each part of a fast path's merge is counted with its time: the Now lock's wait, the Now's times written (and of
    /// that, the wait for their records' locks), the Now stored; and an input's off-CAN values kept under that lock.
    /// The pipeline's own merges are not counted.
    #[test]
    fn the_fast_path_s_merges_count_where_their_time_went() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.note_now_from(car, &[reading(t - 1_000, 1.0)], Input::TeslaApi).unwrap();
        assert_eq!(e.live_stats().merge, MergeSpent::default());
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        e.note_now_live(car, &[reading(t + 1_000, 2.0)], Input::TeslaApi).unwrap();
        let m = e.live_stats().merge;
        assert_eq!((m.lock_wait.n, m.now_times.n, m.set_now.n, m.off_can.n), (2, 2, 2, 0), "{m:?}");
        for s in [m.lock_wait, m.now_times, m.set_now, m.through_wait] {
            assert!(s.max_us <= s.total_us, "{m:?}");
        }
        // (the wait for the Now times' records' locks, counted with each merge's write of them, is part of it)
        assert_eq!(m.through_wait.n, 2, "{m:?}");
        assert!(m.through_wait.total_us <= m.now_times.total_us, "{m:?}");
        let off = model::OffCan { locked: Some(true), ..model::OffCan::default() };
        assert!(e.put_off_can(Input::TeslafiApi, car, t, off.clone()).unwrap());
        // (the very same reading again: not kept, its time under the lock counted all the same)
        assert!(!e.put_off_can(Input::TeslafiApi, car, t, off).unwrap());
        assert_eq!(e.live_stats().merge.off_can.n, 2);
    }

    /// Many cars' fast-path merges at once on a slow disk: each car's merge writes its Now's times waiting for no other
    /// car's write (one lock for all had each merge wait for every other car's syncs, the merges falling behind with
    /// every car added).
    #[test]
    fn many_cars_fast_path_merges_on_a_slow_disk_run_at_once() {
        const CARS: u32 = 32;
        let (_dir, e, first) = kit();
        let mut cars = vec![first];
        while cars.len() < CARS as usize {
            cars.push(other_car(&e, first));
        }
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        // (the store's names key, written at its first use: once a store, before its disk is slowed)
        assert!(e.db().kv().get(records::NS, "car/0/now_at").unwrap().is_none());
        let slow = Duration::from_millis(100);
        e.db().pause_writes(slow);
        let start = Instant::now();
        std::thread::scope(|s| {
            for &car in &cars {
                let e = &e;
                s.spawn(move || e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap());
            }
        });
        let took = start.elapsed();
        e.db().pause_writes(Duration::ZERO);
        let m = e.live_stats().merge;
        assert_eq!((m.now_times.n, m.through_wait.n), (u64::from(CARS), u64::from(CARS)), "{m:?}");
        // what the merges waited for their times' records' locks, not the time they took (which a busy machine
        // stretches): one lock for all, the k-th merge to take it waits for the k - 1 slow writes before its own
        // ((CARS - 1) / 2 × slow at least, 1.55 s, on average); at once, only the few cars whose records share a lock
        // wait, for a write or two
        let mean = Duration::from_micros(m.through_wait.total_us / m.through_wait.n);
        assert!(mean < slow * CARS / 4, "{mean:?} waited on average for {CARS} cars, {slow:?} a write: {m:?}");
        // (and the time all took, loosely: merges kept one after the other by a lock the waits above do not count
        // take CARS × slow at least, 3.2 s; at once, a few writes' time, far under this even on a busy machine)
        assert!(took < slow * CARS * 3 / 4, "{took:?} for {CARS} cars, {slow:?} a write: {m:?}");
        for &car in &cars {
            assert_eq!(now_at(&e, car), Some(t));
        }
    }

    fn off(input: Input, car: CarId, at_ms: u64, version: Option<&str>, locked: bool) -> Item {
        let values = model::OffCan { version: version.map(str::to_string), locked: Some(locked), ..Default::default() };
        Item::OffCan { input, car, at_ms, values: Box::new(values) }
    }

    fn meta(input: Input, car: CarId, at_ms: u64, name: &str) -> Item {
        let meta = tesla::ApiMeta { at_ms, display_name: Some(name.into()), ..Default::default() };
        Item::Meta { input, car, meta: Box::new(meta) }
    }

    /// What the queue holds, in order: each piece's kind, input and time.
    fn queued(items: &VecDeque<Item>) -> Vec<(char, Input, u64)> {
        items
            .iter()
            .map(|i| match i {
                Item::Points { input, samples, .. } => ('p', *input, samples[0].t_ms),
                Item::OffCan { input, at_ms, .. } => ('o', *input, *at_ms),
                Item::Meta { input, meta, .. } => ('m', *input, meta.at_ms),
            })
            .collect()
    }

    /// Of one input's value sets waiting, those whose merge a newer one makes no difference to are passed over (the
    /// sets kept in the places of those waiting before); samples, and another input's sets, never are.
    #[test]
    fn a_value_set_a_newer_one_waiting_stands_for_is_passed_over() {
        use Input::{TeslaApi as T, TeslafiApi as F};
        let mut q = VecDeque::new();
        let points = |t| Item::Points { input: T, car: 1, samples: vec![reading(t, 1.0)] };
        assert_eq!(queue_item(&mut q, points(1)), 0);
        assert_eq!(queue_item(&mut q, off(F, 1, 10, None, true)), 0);
        assert_eq!(queue_item(&mut q, meta(T, 1, 10, "a")), 0);
        assert_eq!(queue_item(&mut q, points(2)), 0);
        // (no version named: the newer set takes the older one's place)
        assert_eq!(queue_item(&mut q, off(F, 1, 20, None, false)), 1);
        assert_eq!(queue_item(&mut q, meta(T, 1, 20, "b")), 1);
        // (another input's: queued)
        assert_eq!(queue_item(&mut q, off(T, 1, 15, None, true)), 0);
        assert_eq!(queued(&q), vec![('p', T, 1), ('o', F, 20), ('m', T, 20), ('p', T, 2), ('o', T, 15)]);
        // read before the newest waiting, or (values beside the samples) at the same time: passed over
        assert_eq!(queue_item(&mut q, off(F, 1, 19, Some("v1"), true)), 1);
        assert_eq!(queue_item(&mut q, meta(T, 1, 20, "c")), 1);
        assert_eq!(queue_item(&mut q, meta(T, 1, 5, "d")), 1);
        assert!(matches!(&q[2], Item::Meta { meta, .. } if meta.display_name.as_deref() == Some("b")));
        // a version named: the first and the last set of a run naming it wait
        assert_eq!(queue_item(&mut q, off(F, 1, 30, Some("v1"), true)), 1);
        assert_eq!(queue_item(&mut q, off(F, 1, 40, Some("v1"), false)), 0);
        assert_eq!(queue_item(&mut q, off(F, 1, 50, Some("v1"), true)), 1);
        assert_eq!(queue_item(&mut q, off(F, 1, 60, Some("v2"), true)), 0);
        assert_eq!(
            queued(&q),
            vec![('p', T, 1), ('o', F, 30), ('m', T, 20), ('p', T, 2), ('o', T, 15), ('o', F, 50), ('o', F, 60)]
        );
    }

    /// Value sets passed over in the queue leave what their merges store as it would be with every set merged in
    /// turn: the values kept, and when each software version named was first and last seen.
    #[test]
    fn value_sets_passed_over_store_what_merging_each_would() {
        use Input::TeslafiApi as F;
        let (_d1, every, car) = kit();
        let (_d2, passed, car_b) = kit();
        assert_eq!(car, car_b);
        let t = crate::now_ms() / 1_000 * 1_000 - 600_000;
        let sets = vec![
            off(F, car, t, Some("v1"), true),
            off(F, car, t + 10_000, None, false),
            off(F, car, t + 20_000, Some("v1"), true),
            off(F, car, t + 30_000, Some("v1"), false),
            off(F, car, t + 25_000, Some("v0"), true),
            off(F, car, t + 40_000, Some("v1"), true),
            off(F, car, t + 40_000, Some("v1"), false),
            off(F, car, t + 50_000, Some("v2"), true),
            off(F, car, t + 60_000, None, true),
            off(F, car, t + 70_000, Some("v2"), false),
            off(F, car, t + 80_000, Some("v1"), true),
            meta(Input::TeslaApi, car, t, "a"),
            meta(Input::TeslaApi, car, t + 10_000, "b"),
            meta(Input::TeslaApi, car, t + 10_000, "c"),
            meta(Input::TeslaApi, car, t + 5_000, "d"),
        ];
        let merge = |e: &Engine, i: Item| match i {
            Item::OffCan { input, car, at_ms, values } => e.put_off_can(input, car, at_ms, *values).map(drop),
            Item::Meta { input, car, meta } => e.put_api_meta_values(input, car, *meta).map(drop),
            Item::Points { .. } => Ok(()),
        };
        let mut q = VecDeque::new();
        let mut n = 0;
        for i in sets {
            n += queue_item(&mut q, i.clone());
            merge(&every, i).unwrap();
        }
        assert!(n >= 6, "{n} passed over");
        for i in q {
            merge(&passed, i).unwrap();
        }
        let stored = |e: &Engine| {
            let db = &e.inner.db;
            (
                records::off_can_of(db, car, F).unwrap(),
                records::input_versions(db, car).unwrap(),
                records::api_meta(db, car, Input::TeslaApi).unwrap(),
            )
        };
        assert_eq!(stored(&passed), stored(&every));
        assert_eq!(stored(&every).2.meta.display_name.as_deref(), Some("b"));
    }

    /// The same data merged again (the pipeline's merge of a log the fast path merged first, an input's data sent
    /// twice) changes nothing stored, and writes nothing: no commit of the fleet, the Now as it was.
    #[test]
    fn a_merge_that_changes_nothing_writes_nothing() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        let (now, commits) = (e.db().entry(car).unwrap().unwrap().summary.now, e.db().stats().fleet_commits);
        assert!(now.is_some());
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        e.note_now_from(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        assert_eq!(e.db().stats().fleet_commits, commits, "the very Now was written again");
        assert_eq!(e.db().entry(car).unwrap().unwrap().summary.now, now);
        // (newer data: written)
        e.note_now_live(car, &[reading(t + 1_000, 1.0)], Input::TeslaApi).unwrap();
        assert_eq!(e.db().stats().fleet_commits, commits + 1);
        assert_eq!(now_at(&e, car), Some(t + 1_000));
    }

    #[test]
    fn a_car_whose_now_is_held_does_not_hold_another_car_s_now() {
        let (_dir, e, a) = kit();
        let b = other_car(&e, a);
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        // (A's Now is held until the test lets it go: B's Now, should it wait for A's, would never come, however long
        // it is given; a busy machine's slow merges never fail it)
        let long = std::time::Duration::from_secs(20);
        {
            // car A's Now held (long work merging into it, its store held under it): its data waits
            let l = e.now_lock(a);
            let _held = lock(&l);
            e.live_points(Input::TeslaApi, a, &[reading(t, 1.0)]);
            e.live_points(Input::TeslaApi, b, &[reading(t, 2.0)]);
            assert!(within(long, || now_at(&e, b) == Some(t)), "car B's Now waited for car A's");
            // and B's next data too
            e.live_points(Input::TeslaApi, b, &[reading(t + 1_000, 3.0)]);
            assert!(within(long, || now_at(&e, b) == Some(t + 1_000)), "car B's next Now waited for car A's");
            assert_eq!(now_at(&e, a), None);
        }
        // A let go: its own Now follows
        assert!(within(long, || now_at(&e, a) == Some(t)), "car A's Now did not follow its hold");
        assert!(drained(&e));
        let s = e.live_stats();
        assert_eq!((s.items_dropped, s.failed), (0, 0), "{s:?}");
    }

    #[test]
    fn a_slow_send_never_delays_a_now() {
        let (_dir, e, a) = kit();
        let b = other_car(&e, a);
        // (sent only while someone listens)
        let _rx = e.subscribe();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        // (A's send is held until the test lets it go: a Now that waited for it would never come, however long it is
        // given; a busy machine's slow merges never fail it)
        let long = std::time::Duration::from_secs(20);
        let sends = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        {
            let sends = sends.clone();
            // car A's first send held until the test lets it go (or fails: its unwinding lets it go too)
            e.live_send_hook_set(Some(Arc::new(move |_: &Engine, car: CarId| {
                if car == a && sends.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = lock(&wait).recv();
                }
            })));
        }
        e.live_points(Input::TeslaApi, a, &[reading(t, 1.0)]);
        assert!(within(long, || sends.load(Ordering::SeqCst) == 1), "car A's send never began");
        // A's send held: A's next data and B's are in their Nows at once all the same
        for i in 1..=5 {
            e.live_points(Input::TeslaApi, a, &[reading(t + i * 1_000, i as f64)]);
        }
        e.live_points(Input::TeslaApi, b, &[reading(t, 2.0)]);
        assert!(within(long, || now_at(&e, a) == Some(t + 5_000)), "car A's Now waited for its send");
        assert!(within(long, || now_at(&e, b) == Some(t)), "car B's Now waited for car A's send");
        // (every merge done, so every send it asked for asked, before A's first send is let go: one more, never two)
        assert!(drained(&e));
        drop(go);
        assert!(within(long, || !lock(&e.inner.live.queue).cars.contains_key(&a)), "car A's send never ended");
        // the sends A's data asked for while one was under way are one
        assert_eq!(sends.load(Ordering::SeqCst), 2);
        e.live_send_hook_set(None);
    }

    /// A Now merged and stored before the engine is told it is stopping, its send asked for while the car's previous
    /// send was still under way, is sent all the same, and [`Engine::live_sends_end`] waits for it: a stop's first
    /// step keeps the live stream up until then, so the Now never goes to a stream already closed. Told by the order
    /// of the work (the first send held until the stop is told), not by how fast the machine is.
    #[test]
    fn a_send_asked_for_before_a_stop_is_still_made() {
        let (_dir, e, car) = kit();
        let mut rx = e.subscribe();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        let long = std::time::Duration::from_secs(20);
        let sends = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        {
            let sends = sends.clone();
            // the car's first send held until the test lets it go (or fails: its unwinding lets it go too)
            e.live_send_hook_set(Some(Arc::new(move |_: &Engine, c: CarId| {
                if c == car && sends.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = lock(&wait).recv();
                }
            })));
        }
        e.live_points(Input::TeslaApi, car, &[reading(t, 1.0)]);
        assert!(within(long, || sends.load(Ordering::SeqCst) == 1), "the car's first send never began");
        // newer data merged and stored while that send is held: its send is asked for, not made yet
        e.live_points(Input::TeslaApi, car, &[reading(t + 1_000, 2.0)]);
        assert!(drained(&e));
        assert_eq!(now_at(&e, car), Some(t + 1_000));
        // the stop is told, then the held send let go
        e.stopping();
        assert!(!e.live_sends_end(Duration::ZERO), "no send was waiting");
        drop(go);
        assert!(e.live_sends_end(long), "the send asked for before the stop was never made");
        assert_eq!(sends.load(Ordering::SeqCst), 2, "the send asked for before the stop was dropped");
        let mut nows = 0;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, crate::Event::Now { car: c, .. } if c == car) {
                nows += 1;
            }
        }
        assert_eq!(nows, 2, "both Nows went out");
        // and the car's sending thread goes, sending nothing more
        assert!(within(long, || !lock(&e.inner.live.queue).cars.contains_key(&car)), "the car's send never ended");
        assert_eq!(sends.load(Ordering::SeqCst), 2);
        e.live_send_hook_set(None);
    }

    /// The car's store held by a thread of its own (as long work's write or read of it holds it) until the sender
    /// returned goes; returns once it is held.
    fn hold_store(e: &Engine, car: CarId) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (held, is_held) = std::sync::mpsc::channel::<()>();
        let db = e.db().clone();
        let thread = std::thread::spawn(move || {
            db.with_car_store_held_for_tests(car, move || {
                held.send(()).unwrap();
                let _ = wait.recv();
            });
        });
        is_held.recv().expect("the car's store was never held");
        (go, thread)
    }

    /// `f` on a thread of its own, its result within `within` (`None`: not by then).
    fn on_thread<R: Send + 'static>(within: Duration, f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(within).ok()
    }

    fn fix(t_ms: u64, lat: f64, lon: f64) -> Sample {
        // (with an accuracy, which no record of Tesla's stream has: an answer of the API)
        Sample { t_ms, lat: Some(lat), lon: Some(lon), gps_accuracy_m: Some(5.0), ..Sample::default() }
    }

    /// A page's read of the car's Now while SMO's log takes the place over from an API: never the API's place with the
    /// time of SMO's.
    #[test]
    fn a_value_is_never_read_with_the_time_of_the_one_that_replaces_it() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 60_000;
        e.note_now_from(car, &[fix(t, 10.5, -30.5)], Input::TeslaApi).unwrap();
        let old = e.now_read(car).unwrap();
        assert_eq!((old.at.get("lat"), old.from.get("lat")), (Some(&t), Some(&Input::TeslaApi)));
        let mut next = old.now.unwrap();
        next.sample.lat = Some(10.4);
        let l = e.now_lock(car);
        let held = lock(&l);
        // half way through the merge: the times are written, the Now is not
        let at = BTreeMap::from([("lat".to_string(), t - 20_000), ("lon".to_string(), t - 20_000)]);
        records::put_now_times_through(e.db(), car, &at, &BTreeMap::new()).unwrap();
        let page = {
            let e = e.clone();
            std::thread::spawn(move || e.now_read_within(car, Duration::from_secs(20)).unwrap())
        };
        std::thread::sleep(Duration::from_millis(5));
        e.db().set_now(next).unwrap();
        drop(held);
        let read = page.join().unwrap();
        assert_eq!((read.now.unwrap().sample.lat, read.at.get("lat")), (Some(10.4), Some(&(t - 20_000))));
        assert!(read.from.is_empty());
    }

    /// A read of the car's Now that waits no longer for the write under way gives the whole Now from before it: its
    /// place with its own time and input, never with those of the one being written.
    #[test]
    fn a_read_that_gives_up_waiting_gives_the_whole_now_from_before_the_write() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 60_000;
        // (a made-up place)
        e.note_now_from(car, &[fix(t, 10.5, -30.5)], Input::TeslaApi).unwrap();
        let mut next = e.now_read(car).unwrap().now.unwrap();
        next.sample.lat = Some(10.4);
        let lat = |e: &Engine| {
            let r = e.now_read_at_once(car).unwrap();
            (r.now.unwrap().sample.lat, r.at.get("lat").copied(), r.from.get("lat").copied())
        };
        let old = (Some(10.5), Some(t), Some(Input::TeslaApi));
        let new = (Some(10.4), Some(t + 20_000), None);
        let l = e.now_lock(car);
        let held = lock(&l);
        // (the lock held with nothing being written: the Now as it is)
        assert_eq!(lat(&e), old);
        let writing = e.now_writing(car).unwrap();
        let at = BTreeMap::from([("lat".to_string(), t + 20_000), ("lon".to_string(), t + 20_000)]);
        records::put_now_times_through(e.db(), car, &at, &BTreeMap::new()).unwrap();
        assert_eq!(lat(&e), old, "half way through the write");
        e.db().set_now(next).unwrap();
        assert_eq!(lat(&e), old, "the write not said to be done");
        drop(writing);
        assert_eq!(lat(&e), new, "written, the lock still held");
        drop(held);
        assert_eq!(lat(&e), new);
        assert!(e.inner.live.now_writes_of(car).1.is_none(), "the old Now is let go");
    }

    /// While a rebuild's day holds the car's Now, a log merged into it alone moves its values' times where every
    /// reader sees them: a read gives the held Now they are of, not the stored one, and each value goes with its own
    /// time all through the hold's end, written or not.
    #[test]
    fn a_now_held_by_a_rebuild_s_day_is_read_with_its_own_times() {
        for written in [true, false] {
            let (_dir, e, car) = kit();
            let t = crate::now_ms() / 1_000 * 1_000 - 60_000;
            // (made-up places)
            e.note_now_from(car, &[fix(t, 10.5, -30.5)], Input::Smo).unwrap();
            let lat = || {
                let r = e.now_read(car).unwrap();
                (r.now.unwrap().sample.lat, r.at.get("lat").copied())
            };
            assert_eq!(lat(), (Some(10.5), Some(t)));
            let holds = crate::jobs::DayHolds::new(&e, car).expect("the day's holds");
            e.note_now_from(car, &[fix(t + 10_000, 10.5001, -30.5001)], Input::Smo).unwrap();
            let stored = e.db().entry(car).unwrap().and_then(|x| x.summary.now).unwrap();
            assert_eq!(stored.sample.lat, Some(10.5), "the new Now is held, not stored");
            let new = (Some(10.5001), Some(t + 10_000));
            assert_eq!(lat(), new, "held");
            let listed = crate::query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
            let place = listed.location.and_then(|l| l.lat).unwrap();
            assert_eq!((place.value, place.at_ms), (10.5001, t + 10_000), "as the page shows it");
            if written {
                holds.write().unwrap();
                assert_eq!(lat(), new, "written, still held");
            }
            drop(holds);
            assert_eq!(lat(), if written { new } else { (Some(10.5), Some(t)) }, "the hold ended ({written})");
        }
    }

    /// A held Now that could not be stored stays held beside its times: a read never gives the stored Now with them,
    /// and both go back to the stored ones when the hold ends.
    #[test]
    fn a_held_now_that_could_not_be_stored_stays_with_its_times() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 60_000;
        // (made-up places)
        e.note_now_from(car, &[fix(t, 10.5, -30.5)], Input::Smo).unwrap();
        let lat = || {
            let r = e.now_read(car).unwrap();
            (r.now.unwrap().sample.lat, r.at.get("lat").copied())
        };
        let holds = crate::jobs::DayHolds::new(&e, car).expect("the day's holds");
        e.note_now_from(car, &[fix(t + 10_000, 10.5001, -30.5001)], Input::Smo).unwrap();
        // (a number the store refuses, so its write fails)
        lock(&e.inner.now_held).as_mut().unwrap().get_mut(&car).unwrap().sample.speed_kmh = Some(f64::INFINITY);
        assert!(holds.write().is_err(), "the store refused the held Now");
        assert_eq!(lat(), (Some(10.5001), Some(t + 10_000)), "still held, with its own time");
        drop(holds);
        assert_eq!(lat(), (Some(10.5), Some(t)), "the hold ended unwritten");
    }

    /// Background work that holds a car's Now lock (an input's data stored and merged into the Now, an API's position
    /// put in place of SMO's, an input's version noted) reads and writes the car's store with that lock let go: while
    /// long work holds the store, the car's live data is in its Now all the same, its position left as it was where
    /// the API's newest fix is needed, and once the store is let go the background work ends as it did.
    #[test]
    fn work_waiting_for_the_car_s_store_keeps_no_now_lock_waiting() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 60_000;
        // (the store is held until the test lets it go: live data that waited for it, or for a Now lock work waiting
        // for it holds, would never be in the Now, however long it is given)
        let long = Duration::from_secs(20);
        // (made-up places) an API's fix stored, so the merges read the newest one from the store, then SMO's position
        // in the Now
        e.api_store_for_tests(Input::TeslaApi, car, vec![fix(t - 30_000, 10.0, -30.0)], Vec::new()).unwrap();
        e.note_now_live(car, &[fix(t, 10.0001, -30.0001)], Input::Smo).unwrap();
        assert!(!records::now_from(e.db(), car).unwrap().contains_key("lat"), "the Now's position is not SMO's");
        let (go, store) = hold_store(&e, car);
        let background: Vec<std::thread::JoinHandle<Result<()>>> = vec![
            {
                let e = e.clone();
                std::thread::spawn(move || e.note_now_from(car, &[reading(t + 1_000, 1.0)], Input::TeslaApi))
            },
            {
                let e = e.clone();
                std::thread::spawn(move || e.now_position_from_apis(car))
            },
            {
                let e = e.clone();
                let meta =
                    tesla::ApiMeta { at_ms: t + 1_000, car_version: Some("2026.44.1".into()), ..Default::default() };
                std::thread::spawn(move || e.work_api_meta_for_tests(Input::TeslaApi, car, meta))
            },
        ];
        // (each at its read or write of the store by now)
        std::thread::sleep(Duration::from_millis(300));
        // an API's data: in the Now at once
        e.live_points(Input::TeslaApi, car, &[reading(t + 2_000, 2.0)]);
        assert!(
            within(long, || now_at(&e, car) == Some(t + 2_000)),
            "the car's live Now waited for work that waits for its store"
        );
        // SMO's: its position needs the API's newest fix, which is not waited for: judged against the one known here
        // (far from it, about the same time), it is left out and the API's put in its place, as a merge that read the
        // store's would
        let smo = {
            let e = e.clone();
            on_thread(long, move || e.note_now_live(car, &[fix(t + 3_000, 11.0, -31.0)], Input::Smo))
        };
        assert!(smo.is_some_and(|r| r.is_ok()), "SMO's live merge waited for the car's store");
        let n = e.db().entry(car).unwrap().and_then(|x| x.summary.now).unwrap();
        assert_eq!((n.at_ms, n.sample.lat, n.sample.lon), (t + 3_000, Some(10.0), Some(-30.0)));
        assert!(e.live_stats().fix_skipped >= 2, "{:?}", e.live_stats());
        drop(go);
        store.join().unwrap();
        for b in background {
            b.join().unwrap().unwrap();
        }
        // the background work done as before: the version the API named is the car's update, and noted
        let rec = records::api_meta(e.db(), car, Input::TeslaApi).unwrap();
        assert_eq!((rec.version.as_deref(), rec.meta.at_ms), (Some("2026.44.1"), t + 1_000));
        let updates = e.db().list::<db::UpdateRow>(car, &db::Query::default().limit(5)).unwrap().items;
        assert_eq!(updates.iter().map(|u| u.update.version.as_str()).collect::<Vec<_>>(), ["2026.44.1"]);
        assert!(drained(&e));
        assert_eq!(e.live_stats().failed, 0, "{:?}", e.live_stats());
    }

    /// A Now read while long work holds the car's store, nothing kept of its reads yet (the first after a start): it
    /// answers at once, with no spans, no drive or charge, never waiting for the hold, the Overview's tick's as well.
    #[test]
    fn a_now_read_with_nothing_kept_answers_at_once_while_the_store_is_held() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        let (go, store) = hold_store(&e, car);
        for maker in [Maker::Now, Maker::Tick] {
            let e = e.clone();
            let began = std::time::Instant::now();
            // (the store is held until the test lets it go: a read that waited for the hold would never answer)
            let read = on_thread(Duration::from_secs(20), move || {
                live_reads_as(maker, || crate::query::now::shown_view(&e, car).map(|n| n.at_ms))
            });
            let took = began.elapsed();
            let (at, kept) = read.unwrap_or_else(|| panic!("{maker:?}'s Now waited for the car's store"));
            assert_eq!((at.unwrap(), kept), (Some(t), true), "{maker:?}");
            // (a few of its short waits, LIVE_STORE_WAIT at most each, however busy the machine: not a long one)
            assert!(took < Duration::from_secs(10), "{maker:?}'s Now took {took:?}");
        }
        let s = e.live_stats();
        assert!(s.blank_reads > 0 && s.kept_reads == 0, "{s:?}");
        drop(go);
        store.join().unwrap();
    }

    /// The list of cars while long work holds a car's store, the car's Now with no position (its zone is then its
    /// newest drive's, a read of the store): it waits a Now's short wait at most, and the zone last found for the car
    /// stands in. Once the store is let go, the drive is read (none here): the server's default zone.
    #[test]
    fn the_list_of_cars_waits_only_briefly_for_a_held_store_and_keeps_the_zone_last_found() {
        let (_dir, e, car) = kit();
        let list = move |e: &Engine| {
            let page = crate::query::fleet::cars(e, &[car], &Default::default(), &Default::default()).unwrap();
            let i = page.items.into_iter().next().expect("the car in the list");
            (i.time_zone, i.time_zone_source)
        };
        // the car's zone follows its position (none typed)
        let mut c = e.db().entry(car).unwrap().unwrap().car;
        c.time_zone_typed = Some(false);
        e.db().update_car(c).unwrap();
        // (a made-up position whose zone is not the server's default)
        let zone = crate::tz::zone_at(52.0, 5.0).expect("a zone at the made-up position");
        assert_ne!(zone, e.inner.default_zone());
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        // (its fast path done: nothing left to write the Now again under the test)
        assert!(drained(&e));
        let mut n = e.db().entry(car).unwrap().and_then(|x| x.summary.now).unwrap();
        n.sample.lat = Some(52.0);
        n.sample.lon = Some(5.0);
        e.db().set_now(n.clone()).unwrap();
        assert_eq!(list(&e), (zone.to_string(), "position"));
        // a newer Now with no position: the zone is the newest drive's, and the store is held
        n.at_ms = t + 1_000;
        n.sample.lat = None;
        n.sample.lon = None;
        e.db().set_now(n).unwrap();
        let (go, store) = hold_store(&e, car);
        let began = std::time::Instant::now();
        // (the store is held until the test lets it go: a list that waited for the hold would never answer)
        let held = {
            let e = e.clone();
            on_thread(Duration::from_secs(20), move || list(&e))
        };
        let took = began.elapsed();
        let got = held.unwrap_or_else(|| panic!("the list of cars waited for the car's store"));
        assert_eq!(got, (zone.to_string(), "position"), "the zone last found stands in");
        // (a few of its short waits, LIVE_STORE_WAIT at most each, however busy the machine: not a long one)
        assert!(took < Duration::from_secs(10), "the list of cars took {took:?}");
        drop(go);
        store.join().unwrap();
        // the store let go: no drive, no position, the server's default
        assert_eq!(list(&e), (e.inner.default_zone(), "default"));
    }

    /// A read for the car's Now made in a live maker: `v` from the store (a list of the car's updates read to get it).
    fn read_v(e: &Engine, car: CarId, read_for: ReadFor, v: u64) -> (u64, bool) {
        let (r, kept) = live_reads(|| {
            e.live_read(car, "a test's read", read_for, || {
                e.db().list::<db::UpdateRow>(car, &db::Query::default().limit(1)).map(|_| v)
            })
        });
        (r.unwrap(), kept)
    }

    /// A few ms of another use of the store (a log's write) are waited out, and only a read that waited all of
    /// [`LIVE_STORE_WAIT`] makes the store count as held: a read's short try that misses meanwhile never makes it
    /// count any longer.
    #[test]
    fn only_a_long_hold_makes_the_store_count_as_held() {
        let (_dir, e, car) = kit();
        assert_eq!(read_v(&e, car, ReadFor::default(), 7), (7, false));
        // a moment's hold: waited out (let go once the read waits for it, a moment after its first try missed: not on
        // a clock that started before the read, which a busy machine can run past the read's whole wait)
        let (go, store) = hold_store(&e, car);
        let db = e.db().clone();
        let let_go = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(20);
            while !db.car_store_waiting_for_tests(car) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(2));
            drop(go);
        });
        assert_eq!(read_v(&e, car, ReadFor::default(), 8), (8, false), "a moment's hold was not waited out");
        let_go.join().unwrap();
        store.join().unwrap();
        assert!(!lock(&e.inner.live.store_held).contains_key(&car));
        // a long one: past the wait, what was kept, and the store counts as held for a while
        let (go, store) = hold_store(&e, car);
        assert_eq!(read_v(&e, car, ReadFor::default(), 9), (8, true));
        let until = lock(&e.inner.live.store_held).get(&car).copied();
        assert!(until.is_some());
        // the next read only tries; its miss does not make the store count as held any longer
        let began = std::time::Instant::now();
        assert_eq!(read_v(&e, car, ReadFor::default(), 9), (8, true));
        assert!(began.elapsed() < LIVE_STORE_WAIT, "a read waited long while the store counts as held");
        assert_eq!(lock(&e.inner.live.store_held).get(&car).copied(), until);
        drop(go);
        store.join().unwrap();
        assert_eq!(read_v(&e, car, ReadFor::default(), 10), (10, false));
    }

    /// A value kept answers only a read made for the same thing (the same charge, a moment close by), never another:
    /// that gets nothing.
    #[test]
    fn a_value_kept_answers_only_the_same_question() {
        let (_dir, e, car) = kit();
        let t = 1_000_000_000;
        let charge = |id: u64, at_ms: u64| ReadFor { same: Some(id), at_ms: Some(at_ms) };
        assert_eq!(read_v(&e, car, charge(1, t), 7), (7, false));
        let (go, store) = hold_store(&e, car);
        assert_eq!(read_v(&e, car, charge(1, t), 8), (7, true));
        assert_eq!(read_v(&e, car, charge(1, t + KEPT_AT_SLACK_MS), 8), (7, true));
        assert_eq!(read_v(&e, car, charge(2, t), 8), (0, true), "a value kept for another charge");
        assert_eq!(read_v(&e, car, charge(1, t + KEPT_AT_SLACK_MS + 1), 8), (0, true), "kept for another moment");
        assert_eq!(read_v(&e, car, ReadFor { same: Some(1), at_ms: None }, 8), (0, true));
        drop(go);
        store.join().unwrap();
        let s = e.live_stats();
        assert_eq!((s.kept_reads, s.blank_reads), (2, 3), "{s:?}");
    }

    /// The car's Now sent by background work (an input's values kept, a rebuild's end) while long work holds the
    /// car's store: it goes out at once with what the store's reads gave before, never waiting the hold out on a
    /// background thread, and the car's sending thread sends it again a moment later while the store is held.
    #[test]
    fn a_now_sent_by_background_work_never_waits_for_the_held_store() {
        let (_dir, e, car) = kit();
        let mut rx = e.subscribe();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        // (a first Now, the store's reads kept)
        e.emit_now(car);
        while rx.try_recv().is_ok() {}
        let (go, store) = hold_store(&e, car);
        // (the store is held until the test lets it go: a send that waited for the hold would never end)
        let sent = {
            let e = e.clone();
            on_thread(Duration::from_secs(20), move || e.emit_now(car))
        };
        assert!(sent.is_some(), "the Now waited for the car's store");
        // (the Now sent, then again by the car's sending thread)
        let mut nows = || {
            let mut n = 0;
            while let Ok(ev) = rx.try_recv() {
                n += usize::from(matches!(ev, crate::Event::Now { car: c, .. } if c == car));
            }
            n
        };
        let mut seen = nows();
        assert!(seen >= 1, "no Now sent");
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while seen < 2 && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
            seen += nows();
        }
        assert!(seen >= 2, "the car's Now was not sent again while its store was held");
        assert!(e.live_stats().kept_reads > 0, "{:?}", e.live_stats());
        drop(go);
        store.join().unwrap();
    }

    /// The next Now of `car` on `rx` made at `at_ms` (its `again`, and when it came), within 20 s.
    fn next_now_at(
        rx: &mut tokio::sync::broadcast::Receiver<crate::Event>,
        car: CarId,
        at_ms: u64,
    ) -> Option<(bool, Instant)> {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            match rx.try_recv() {
                Ok(crate::Event::Now { car: c, now, again, .. }) if c == car && now.at_ms == Some(at_ms) => {
                    return Some((again, Instant::now()));
                }
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        None
    }

    /// A new piece of data's Now while the car's store is held: all the send's waits for the store end by one deadline
    /// ([`SEND_DEADLINE`]), not a wait each, and the Now reaches the stream then with its new values (the durable
    /// Now's `at_ms`), the history what reads gave before; a second later it is sent again, every read made. And while
    /// every read of the send is slow itself (the store free, a big day read whole each time), the deadline refuses
    /// none of them: the Now goes out once with every read made, and is not sent again for it.
    #[test]
    fn a_send_gives_all_its_reads_one_deadline_and_sends_the_history_again_after() {
        let (_dir, e, car) = kit();
        let mut rx = e.subscribe();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        // (a first Now, the store's reads kept)
        e.emit_now(car);
        assert!(drained(&e));
        while rx.try_recv().is_ok() {}
        // (the reads that did not have the store, so far)
        let misses = |e: &Engine| {
            let s = e.live_stats();
            s.kept_reads + s.blank_reads + s.past_deadline
        };
        // (each send of the car's sending thread: when it began, and the reads that had not asked the store by then;
        // its Now is the next on the stream, the sends one after another)
        let sends = Arc::new(Mutex::new(Vec::new()));
        {
            let sends = sends.clone();
            e.live_send_hook_set(Some(Arc::new(move |e, _| {
                let m = misses(e);
                lock(&sends).push((Instant::now(), m));
            })));
        }
        // the Nows of the car on the stream until a send began at or after `from` and then none for a while (the
        // sends again included: one under way at `from` may send again a second later)
        let quiet = |rx: &mut tokio::sync::broadcast::Receiver<crate::Event>, from: Instant| {
            let mut got = Vec::new();
            let mut last = Instant::now();
            let until = last + Duration::from_secs(20);
            let begun = || lock(&sends).last().is_some_and(|(b, _)| *b >= from);
            while (!begun() || last.elapsed() < Duration::from_millis(1_500)) && Instant::now() < until {
                match rx.try_recv() {
                    Ok(crate::Event::Now { car: c, now, .. }) if c == car => {
                        got.push(now.at_ms);
                        last = Instant::now();
                    }
                    Ok(_) => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
            got
        };
        // the store held by long work: a new piece of data's Now within the deadline, its at_ms the new one, the
        // history what the reads gave before
        let (go, store) = hold_store(&e, car);
        e.live_points(Input::TeslaApi, car, &[reading(t + 1_000, 2.0)]);
        let (_, came) = next_now_at(&mut rx, car, t + 1_000).expect("the new Now was never sent");
        let (began, before) = lock(&sends)[0];
        // (the hold lasts until the test lets it go: a send that waited it out would never have come; a generous
        // bound for a loaded machine)
        let took = came - began;
        assert!(took < Duration::from_secs(5), "the send took {took:?}");
        assert!(misses(&e) > before, "the send's reads asked the held store: {:?}", e.live_stats());
        // (the waits of a send for the held store, all its reads together: its first read's wait at least, the
        // deadline at most, with room for a loaded machine)
        // (a send notes its times once its Now is on the stream: a moment after it came here, on a loaded machine)
        let until = Instant::now() + Duration::from_secs(5);
        while e.live_stats().send.store_wait.n == 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let spent = e.live_stats().send;
        let most = u64::try_from((SEND_DEADLINE + Duration::from_millis(700)).as_micros()).unwrap();
        assert!(spent.store_wait.max_us >= 190_000 && spent.store_wait.max_us < most, "{spent:?}");
        // the store let go: the same Now sent again a second later, every read made
        drop(go);
        store.join().unwrap();
        let released = Instant::now();
        let again = quiet(&mut rx, released);
        assert!(!again.is_empty() && again.iter().all(|a| *a == Some(t + 1_000)), "{again:?}");
        let (_, before) = *lock(&sends).last().unwrap();
        assert_eq!(lock(&sends).len(), 1 + again.len(), "a Now for each send");
        assert_eq!(misses(&e), before, "the send again did not make every read: {:?}", e.live_stats());
        assert!(drained(&e));
        // every read of the send slow itself (the store free): every read made, none past the deadline refused, the
        // Now sent once and not again
        let slow = Duration::from_millis(150);
        e.db().slow_deadline_uses_for_tests(car, slow, u32::MAX);
        let (past, before) = (e.live_stats().past_deadline, misses(&e));
        let n = lock(&sends).len();
        e.live_points(Input::TeslaApi, car, &[reading(t + 2_000, 3.0)]);
        next_now_at(&mut rx, car, t + 2_000).expect("the new Now was never sent");
        // (a send again would begin a second after the Now: looked for well after that)
        std::thread::sleep(KEPT_SENT_AGAIN + Duration::from_millis(1_500));
        e.db().slow_deadline_uses_for_tests(car, Duration::ZERO, 0);
        assert_eq!(lock(&sends).len(), n + 1, "the Now was sent again: its reads were refused");
        assert_eq!(misses(&e), before, "a read of the free store was not made: {:?}", e.live_stats());
        assert_eq!(e.live_stats().past_deadline, past, "{:?}", e.live_stats());
        while let Ok(ev) = rx.try_recv() {
            assert!(!matches!(ev, crate::Event::Now { car: c, .. } if c == car), "the Now was sent again");
        }
        // (the sends' time measured, each part)
        let spent = e.live_stats().send;
        assert!(spent.view.n >= 3 && spent.emit.n >= 3, "{spent:?}");
        assert!(spent.store_held.max_us >= 150_000, "{spent:?}");
        assert!(!spent.store_held_by_read.is_empty(), "{spent:?}");
        e.live_send_hook_set(None);
    }

    /// An SMO log's position while long work holds the car's store, the API's newest fix not read: judged against the
    /// newest an API sent as known here, else the Now's own (an API's, as after a restart with the car's API history
    /// stored before), it moves the Now's map at once; with neither, it is left out.
    #[test]
    fn an_smo_log_s_position_moves_the_now_while_the_store_is_held() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 60_000;
        // (the store is held until the test lets it go: a merge that waited for the hold would never end, however long
        // it is given)
        let long = Duration::from_secs(20);
        // (made-up places) the API's fix stored: the Now's position is the API's
        e.api_store_for_tests(Input::TeslaApi, car, vec![fix(t - 30_000, 10.0, -30.0)], Vec::new()).unwrap();
        let position = |e: &Engine| {
            let n = e.db().entry(car).unwrap().and_then(|x| x.summary.now).unwrap();
            (n.sample.lat, n.sample.lon)
        };
        assert_eq!(position(&e), (Some(10.0), Some(-30.0)));
        let smo = |e: &Engine, at: u64, lat: f64, lon: f64| {
            let e = e.clone();
            let r = on_thread(long, move || e.note_now_live(car, &[fix(at, lat, lon)], Input::Smo));
            assert!(r.is_some_and(|r| r.is_ok()), "SMO's live merge waited for the car's store");
        };
        // as after a restart: no API fix known but the Now's own
        lock(&e.inner.live.api_fix).clear();
        let (go, store) = hold_store(&e, car);
        smo(&e, t + 1_000, 10.0001, -30.0001);
        assert_eq!(position(&e), (Some(10.0001), Some(-30.0001)), "SMO's position left out");
        // the Now's position SMO's now, the API's newest fix known here
        e.inner.live.note_api_fix(car, Some((fix(t - 20_000, 10.0, -30.0), Input::TeslaApi)), true);
        smo(&e, t + 2_000, 10.0002, -30.0002);
        assert_eq!(position(&e), (Some(10.0002), Some(-30.0002)), "SMO's position left out");
        // none known: left out, the Now keeps its position
        lock(&e.inner.live.api_fix).clear();
        smo(&e, t + 3_000, 10.0003, -30.0003);
        assert_eq!(position(&e), (Some(10.0002), Some(-30.0002)));
        assert!(e.live_stats().fix_skipped >= 3, "{:?}", e.live_stats());
        drop(go);
        store.join().unwrap();
    }

    /// After a start, nothing kept of the car's store's reads yet, while long work holds it: since when the car is in
    /// its state is what the car's small records last said, never a blank (the Overview's Now, MQTT's).
    #[test]
    fn since_when_the_car_is_in_its_state_is_never_blank_while_its_store_is_held_after_a_start() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        // (made up: what the history said when it was last built, of the state the car is in now)
        let since = t - 3_600_000;
        let word = state_word_now(&e, car);
        let (view, published) = since_while_held(&e, car, since, word);
        assert_eq!(view, Some(since), "the Now's since when went blank");
        assert_eq!(published, (Some(since), true, false));
        assert!(e.live_stats().blank_reads > 0, "{:?}", e.live_stats());
    }

    /// The same, but the car's small records say since when it was in another state (it was driving when its history
    /// was last built, and parked since): that time is not the Now's, which says it does not know since when.
    #[test]
    fn since_when_kept_of_another_state_is_never_the_now_s_while_its_store_is_held_after_a_start() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        let other = if state_word_now(&e, car) == "driving" { "parked" } else { "driving" };
        let (view, published) = since_while_held(&e, car, t - 3_600_000, other);
        assert_eq!(view, None, "the Now took since when of another state");
        assert_eq!(published, (None, true, true));
    }

    /// A parked car, its store held, drives and parks again: since when it is parked is never from before the drive,
    /// though the spans kept from before it say it parked an hour ago.
    #[test]
    fn since_when_parked_after_a_drive_is_never_from_before_it_with_spans_kept() {
        let (drive_end, view, published) = since_parked_after_a_drive(true, 3_360_000);
        assert!(view.is_some_and(|s| s >= drive_end), "the shown Now's since when is before the drive: {view:?}");
        assert!(
            published.is_some_and(|s| s >= drive_end),
            "the published since when is before the drive: {published:?}"
        );
    }

    /// The same after a start, nothing kept, the car's small records saying it parked an hour ago.
    #[test]
    fn since_when_parked_after_a_drive_is_never_from_before_it_after_a_start() {
        let (drive_end, view, published) = since_parked_after_a_drive(false, 3_360_000);
        assert!(view.is_some_and(|s| s >= drive_end), "the shown Now's since when is before the drive: {view:?}");
        assert!(
            published.is_some_and(|s| s >= drive_end),
            "the published since when is before the drive: {published:?}"
        );
    }

    /// The span kept is from a read made while the car drove (its start a change of the buses awake mid-drive, well
    /// after the drive began and well before it ended): since when it is parked is not from during the drive either.
    /// One that starts within the gap that joins a drive (a minute before the fast path's last second of it: the
    /// history's own end of the drive) stands.
    #[test]
    fn since_when_parked_after_a_drive_is_never_from_during_it_with_a_span_kept_mid_drive() {
        let (drive_end, view, published) = since_parked_after_a_drive(true, 160_000);
        assert!(view.is_some_and(|s| s >= drive_end), "the shown Now's since when is from during the drive: {view:?}");
        assert!(
            published.is_some_and(|s| s >= drive_end),
            "the published since when is from during the drive: {published:?}"
        );
        let (drive_end, view, published) = since_parked_after_a_drive(true, 60_000);
        assert_eq!(view, Some(drive_end - 60_000), "a since when within the drive's join gap was replaced");
        assert_eq!(published, Some(drive_end - 60_000));
    }

    /// Two drives while the store is held, then a late log of another input (TeslaFi behind the Tesla API) with the
    /// first drive's seconds and the park after it: the fast path does not take the first drive up again as the last
    /// one ended, and the parked car's since when stays at or after the second drive's end.
    #[test]
    fn since_when_parked_after_two_drives_is_never_from_the_first_sent_again_late() {
        let (_dir, e, car) = kit();
        let now = crate::now_ms() / 1_000 * 1_000;
        let park = |t_ms| Sample { t_ms, gear: Some(model::Gear::P), speed_kmh: Some(0.0), ..Sample::default() };
        let drive = |t_ms| Sample { t_ms, gear: Some(model::Gear::D), speed_kmh: Some(40.0), ..Sample::default() };
        e.note_now_live(car, &[park(now - 590_000)], Input::TeslaApi).unwrap();
        keep_parked_span(&e, car, now - 3_600_000, now - 590_000);
        let (go, store) = hold_store(&e, car);
        // the first drive, the park after it, the second drive and the car parked since
        let first: Vec<Sample> = (0..4).map(|i| drive(now - 560_000 + i * 30_000)).collect();
        for s in &first {
            e.note_now_live(car, std::slice::from_ref(s), Input::TeslaApi).unwrap();
        }
        e.note_now_live(car, &[park(now - 440_000)], Input::TeslaApi).unwrap();
        let second_end = now - 300_000;
        let mut t = now - 400_000;
        while t <= second_end {
            e.note_now_live(car, &[drive(t)], Input::TeslaApi).unwrap();
            t += 25_000;
        }
        for t in [now - 270_000, now - 200_000, now - 130_000, now - 60_000] {
            e.note_now_live(car, &[park(t)], Input::TeslaApi).unwrap();
        }
        // the other input's late log of the first drive, then the car's next second
        let mut late = first.clone();
        late.push(park(now - 440_000));
        e.note_now_live(car, &late, Input::TeslafiApi).unwrap();
        e.note_now_live(car, &[park(now - 30_000)], Input::TeslaApi).unwrap();
        assert_eq!(e.inner.live.doing_last(car, now).map(|a| a.last_ms), Some(second_end), "the last drive known");
        let (view, published) = since_now_and_published(&e, car);
        assert_eq!(state_word_now(&e, car), "parked");
        drop(go);
        store.join().unwrap();
        assert!(view.is_some_and(|s| s >= second_end), "the shown Now's since when is before the last drive: {view:?}");
        assert!(
            published.is_some_and(|s| s >= second_end),
            "the published since when is before the last drive: {published:?}"
        );
    }

    /// The car's awake span is known and its drives are not (the store held since): parked since when its small records
    /// last said so, never since the span's start, which is from before its last drive.
    #[test]
    fn a_parked_since_with_its_last_drive_unread_is_the_small_records() {
        let (_dir, e, car) = kit();
        let now = crate::now_ms() / 1_000 * 1_000;
        let park = Sample { t_ms: now - 60_000, gear: Some(model::Gear::P), speed_kmh: Some(0.0), ..Sample::default() };
        e.note_now_live(car, &[park], Input::TeslaApi).unwrap();
        keep_parked_span(&e, car, now - 3_600_000, now - 60_000);
        let mut meta = records::meta(e.db(), car).unwrap();
        meta.state_since_ms = Some(now - 1_800_000);
        meta.state_since_word = Some("parked".to_string());
        records::put_meta(e.db(), car, &meta).unwrap();
        let (go, store) = hold_store(&e, car);
        let since = since_now_and_published(&e, car);
        drop(go);
        store.join().unwrap();
        assert_eq!(since, (Some(now - 1_800_000), Some(now - 1_800_000)));
    }

    /// A span of the car's history read before its store was held, kept as the newest spans' read: parked
    /// (`Online`) over `[start, end)` (made up).
    fn keep_parked_span(e: &Engine, car: CarId, start_ms: u64, end_ms: u64) {
        let span = model::StateSpan {
            car,
            state: model::State::Online,
            start_ms,
            end_ms,
            buses: Vec::new(),
            source: model::Source::Live,
            inputs: model::Inputs::NONE,
        };
        lock(&e.inner.live.kept).insert((car, "newest spans"), (ReadFor::default(), Arc::new(vec![span])));
    }

    /// Since when the shown Now and the published Now say the car is in its state, read on a thread of its own (the
    /// store held: within a few seconds).
    fn since_now_and_published(e: &Engine, car: CarId) -> (Option<u64>, Option<u64>) {
        let e = e.clone();
        on_thread(Duration::from_secs(5), move || {
            let view = crate::query::now::shown_view_live(&e, car).unwrap();
            let (n, _) = crate::query::now::published_now_live(&e, car).unwrap();
            (view.since_ms, n.and_then(|n| n.since_ms))
        })
        .expect("a Now waited for the car's store")
    }

    /// Parked, the store held, a drive and parked again; returns the drive's end (its last second) and since when the
    /// shown Now and the published Now say the car is parked. `kept`: a parked span kept as read before (its start
    /// `before_end` before the drive's end); else the small records say the car was parked since then.
    fn since_parked_after_a_drive(kept: bool, before_end: u64) -> (u64, Option<u64>, Option<u64>) {
        let (_dir, e, car) = kit();
        let now = crate::now_ms() / 1_000 * 1_000;
        let drive_end = now - 240_000;
        let parked_since = drive_end - before_end;
        let park = |t_ms| Sample { t_ms, gear: Some(model::Gear::P), speed_kmh: Some(0.0), ..Sample::default() };
        let drive = |t_ms| Sample { t_ms, gear: Some(model::Gear::D), speed_kmh: Some(40.0), ..Sample::default() };
        e.note_now_live(car, &[park(now - 900_000)], Input::TeslaApi).unwrap();
        if kept {
            keep_parked_span(&e, car, parked_since, now - 60_000);
        } else {
            let mut meta = records::meta(e.db(), car).unwrap();
            meta.state_since_ms = Some(parked_since);
            meta.state_since_word = Some("parked".to_string());
            records::put_meta(e.db(), car, &meta).unwrap();
        }
        let (go, store) = hold_store(&e, car);
        let mut t = now - 480_000;
        while t <= drive_end {
            e.note_now_live(car, &[drive(t)], Input::TeslaApi).unwrap();
            t += 30_000;
        }
        for t in [now - 180_000, now - 120_000, now - 60_000] {
            e.note_now_live(car, &[park(t)], Input::TeslaApi).unwrap();
        }
        let (view, published) = since_now_and_published(&e, car);
        assert_eq!(state_word_now(&e, car), "parked");
        drop(go);
        store.join().unwrap();
        (drive_end, view, published)
    }

    /// The car's state word as its Now says it with no history read (the store held, nothing kept).
    fn state_word_now(e: &Engine, car: CarId) -> &'static str {
        let now = e.db().entry(car).unwrap().and_then(|x| x.summary.now);
        crate::query::now::state_word_with(now.as_ref(), &[])
    }

    /// Since when the car is in its state as its shown Now and its published Now say it (with whether the published
    /// one used kept reads, and whether it says since when is unread), its small records saying `since` of `word`,
    /// its store held by long work after a start (nothing kept of its reads).
    fn since_while_held(e: &Engine, car: CarId, since: u64, word: &str) -> (Option<u64>, (Option<u64>, bool, bool)) {
        let mut meta = records::meta(e.db(), car).unwrap();
        meta.state_since_ms = Some(since);
        meta.state_since_word = Some(word.to_string());
        records::put_meta(e.db(), car, &meta).unwrap();
        let (go, store) = hold_store(e, car);
        let got = {
            let e = e.clone();
            on_thread(Duration::from_secs(5), move || {
                let view = crate::query::now::shown_view_live(&e, car).unwrap();
                let (n, reads) = crate::query::now::published_now_live(&e, car).unwrap();
                (view.since_ms, (n.and_then(|n| n.since_ms), reads.kept, reads.since_unread))
            })
            .expect("a Now waited for the car's store")
        };
        drop(go);
        store.join().unwrap();
        got
    }

    /// MQTT is told which figures the held store's reads could not give: the range estimate only where its read was
    /// made and gave nothing, never where it is none for a reason of its own (no energy figure: no read at all).
    #[test]
    fn a_now_published_while_the_store_is_held_says_which_figures_its_reads_could_not_give() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        let (go, store) = hold_store(&e, car);
        let published = |e: &Engine| {
            let e = e.clone();
            on_thread(Duration::from_secs(5), move || {
                let (n, reads) = crate::query::now::published_now_live(&e, car).unwrap();
                let version = (n.as_ref().and_then(|n| n.software.clone()), reads.version_unread);
                ((n.and_then(|n| n.range_estimated_km), reads.kept, reads.range_unread), version)
            })
            .expect("a Now waited for the car's store")
        };
        // no energy figure: no range estimate whatever the store, and none unread; the newest update's read gave
        // nothing either: no version, said to be unread (MQTT keeps the one it last published), never the API
        // input's alone
        assert_eq!(published(&e), ((None, true, false), (None, true)));
        // the energy left known: its estimate needs the drives' consumption, unread
        let energy = Sample { t_ms: t + 1_000, energy_remaining_kwh: Some(50.0), ..Sample::default() };
        e.note_now_live(car, &[energy], Input::TeslaApi).unwrap();
        assert_eq!(published(&e).0, (None, true, true));
        drop(go);
        store.join().unwrap();
        // the store answers: nothing unread (no drives: no estimate, for a reason of its own; no version anywhere)
        assert_eq!(published(&e), ((None, false, false), (None, false)));
    }

    /// The Overview's tick, which sends every car's Now in turn on one thread, waits for a car's held store once: its
    /// next reads of that store do not wait at all while it stays held, and the car's other Now reads are not changed
    /// by it (they still wait as before, the store not counted as held for them).
    #[test]
    fn the_tick_waits_for_a_held_store_once_not_on_every_tick() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 5_000;
        e.note_now_live(car, &[reading(t, 1.0)], Input::TeslaApi).unwrap();
        let (go, store) = hold_store(&e, car);
        let tick = |e: &Engine| {
            let e = e.clone();
            on_thread(Duration::from_secs(5), move || crate::query::now::shown_view_tick(&e, car).map(|n| n.at_ms))
                .expect("the tick waited for the car's store")
                .unwrap()
        };
        assert_eq!(tick(&e), Some(t));
        assert!(lock(&e.inner.live.tick_held).contains_key(&car), "a tick's miss did not count for the next ticks");
        assert!(!lock(&e.inner.live.store_held).contains_key(&car), "a tick's miss changed the Now's reads");
        let marked = lock(&e.inner.live.tick_held).get(&car).copied();
        // the next ticks: not waiting at all, from their first read
        let before = e.live_stats().tick_unwaited;
        assert_eq!(tick(&e), Some(t));
        assert_eq!(tick(&e), Some(t));
        assert!(e.live_stats().tick_unwaited >= before + 2, "{:?}", e.live_stats());
        // those misses without waiting renewed nothing: once the mark runs out, the tick waits again (and marks anew)
        let until = lock(&e.inner.live.tick_held).get(&car).copied().unwrap();
        assert_eq!(Some(until), marked, "a miss without waiting renewed the tick's mark");
        lock(&e.inner.live.tick_held).insert(car, std::time::Instant::now());
        assert_eq!(tick(&e), Some(t));
        assert!(
            lock(&e.inner.live.tick_held).get(&car).is_some_and(|u| *u > until),
            "a full wait's miss marked nothing"
        );
        drop(go);
        store.join().unwrap();
    }

    /// The API fix known here follows the store: once the stored fixes move earlier (re-dated, rewritten), the next
    /// read of the store's newest replaces the newer one known, and a re-dating forgets it at once; only a fix merged
    /// into the Now and not stored yet stays over an older read.
    #[test]
    fn the_api_fix_known_follows_the_store_once_its_data_moves() {
        let (_dir, e, car) = kit();
        // (noon two days back, whenever the test runs: its day wholly before the cut of the re-dating below, which
        // moves only what was stored before the moment less the zones' hours, so it moves these fixes at any hour of
        // the day; an hour back, it moved nothing in the first hours after midnight, the fixes' day not before the cut)
        let t = crate::now_ms() / 86_400_000 * 86_400_000 - 2 * 86_400_000 + 43_200_000;
        let known = |e: &Engine| e.inner.live.api_fix(car).map(|(s, _)| s.t_ms);
        // (made-up places)
        e.api_store_for_tests(Input::TeslaApi, car, vec![fix(t, 10.0, -30.0)], Vec::new()).unwrap();
        assert_eq!(known(&e), Some(t));
        // the stream rewritten under it: its newest fix is an earlier one now
        e.db()
            .write_points(car, model::Stream::TeslaApi, t - 600_000, t + 1_000, &[fix(t - 300_000, 10.5, -30.5)])
            .unwrap();
        e.note_now_from(car, &[fix(t + 1_000, 10.5001, -30.5001)], Input::Smo).unwrap();
        assert_eq!(known(&e), Some(t - 300_000), "the fix known kept a time the store no longer has");
        // an API's fix merged, not stored yet: an older read does not replace it
        e.inner.live.note_api_fix(car, Some((fix(t + 2_000, 10.5, -30.5), Input::TeslaApi)), false);
        e.note_now_from(car, &[fix(t + 3_000, 10.5001, -30.5001)], Input::Smo).unwrap();
        assert_eq!(known(&e), Some(t + 2_000));
        // a re-dating of the input's data: forgotten, the next merge reads the store's
        e.api_rezone(Input::TeslaApi, car, "UTC", "America/New_York", crate::now_ms()).unwrap();
        assert_eq!(known(&e), None, "the fix known outlived a re-dating of its data");
    }

    /// A car whose data keeps coming keeps its two threads: each waits a moment for more before it goes, woken at
    /// once by the next piece. Once nothing comes they go, and a stop of the engine never waits for one waiting.
    #[test]
    fn a_car_s_threads_wait_a_moment_for_more_before_they_go() {
        let (_dir, e, car) = kit();
        // (a wait for more far longer than a busy machine's gap between two pieces, or a stop's look at its threads)
        let linger = Duration::from_secs(10);
        e.inner.live.linger_ms.store(u64::try_from(linger.as_millis()).unwrap(), Ordering::SeqCst);
        let _rx = e.subscribe();
        let t = crate::now_ms() / 1_000 * 1_000 - 60_000;
        let long = Duration::from_secs(20);
        let started = e.live_stats().threads_started;
        for i in 0..5 {
            e.live_points(Input::TeslaApi, car, &[reading(t + i * 1_000, i as f64)]);
            assert!(within(long, || now_at(&e, car) == Some(t + i * 1_000)), "piece {i} never merged");
            std::thread::sleep(Duration::from_millis(100));
        }
        let s = e.live_stats();
        assert_eq!((s.threads_started - started, s.threads), (2, 2), "{s:?}");
        // nothing more: both go
        assert!(within(linger + long, || e.live_stats().threads == 0), "{:?}", e.live_stats());
        assert!(!lock(&e.inner.live.queue).cars.contains_key(&car));
        // data again, then a stop while its threads wait for more: not waited for, and they go then, long before
        // their wait for more would have ended
        e.live_points(Input::TeslaApi, car, &[reading(t + 10_000, 10.0)]);
        assert!(drained(&e));
        assert!(within(long, || now_at(&e, car) == Some(t + 10_000)));
        let stopping = std::time::Instant::now();
        assert!(e.stop_writers(Duration::from_secs(5)));
        assert!(stopping.elapsed() < linger / 4, "the stop waited {:?}", stopping.elapsed());
        assert!(within(linger / 2, || e.live_stats().threads == 0), "{:?}", e.live_stats());
    }

    /// A car with no key, no token and no history of its own, while long work holds its store after a start (nothing
    /// kept of the read of its import yet): not called silent on a guess (MQTT's `healthy`, the Overview's list), and
    /// its Now waits only a moment. Once the store is let go, a car with nothing imported at all is silent again.
    #[test]
    fn a_car_with_no_key_is_not_called_silent_while_its_store_is_held_after_a_start() {
        fn expected(e: &Engine, c: &model::Car, meta: &records::CarMeta) -> (bool, bool) {
            live_reads(|| crate::query::system::no_upload_expected(e, c, meta).unwrap())
        }
        let (_dir, e, car) = kit();
        let c = e.db().car(car).unwrap().unwrap();
        let meta = records::CarMeta::default();
        let (go, store) = hold_store(&e, car);
        let held = {
            let (e, c, meta) = (e.clone(), c.clone(), meta.clone());
            on_thread(Duration::from_secs(5), move || expected(&e, &c, &meta)).expect("waited for the car's store")
        };
        assert_eq!(held, (true, true), "a car not known to have an import was called silent while its store was held");
        drop(go);
        store.join().unwrap();
        assert_eq!(expected(&e, &c, &meta), (false, false), "a car with nothing at all is not silent");
    }

    /// The names of a thread's blank reads go up to the maker around them and no further: past the outermost nothing
    /// is left on the thread, however many Nows a long-lived thread (the Overview's tick, MQTT's) makes.
    #[test]
    fn a_thread_keeps_no_names_of_blank_reads_past_its_outermost_maker() {
        let (_dir, e, car) = kit();
        let (go, store) = hold_store(&e, car);
        let got = {
            let e = e.clone();
            on_thread(Duration::from_secs(10), move || {
                let read = |e: &Engine| {
                    let any = ReadFor::default();
                    e.live_read_or_blank(car, "test read", any, || crate::query::system::imported_span(e, car)).unwrap()
                };
                let mut sizes = Vec::new();
                for _ in 0..3 {
                    let ((), _, blanks) = live_reads_blanks(|| assert_eq!(read(&e), None));
                    sizes.push((blanks.len(), BLANKS.with_borrow(Vec::len), KEPT_USED.get()));
                }
                // (a maker inside another: its blank reads are the outer one's too)
                let ((), _, blanks) = live_reads_blanks(|| {
                    let (r, kept) = live_reads(|| read(&e));
                    assert_eq!((r, kept), (None, true));
                });
                sizes.push((blanks.len(), BLANKS.with_borrow(Vec::len), KEPT_USED.get()));
                sizes
            })
            .expect("waited for the car's store")
        };
        assert_eq!(got, vec![(1, 0, false); 4]);
        drop(go);
        store.join().unwrap();
    }

    /// An SMO second merged while an API input's data is stored, its merge reading the store's newest API fix between
    /// the input's points written and its newest time put in the car's small records (the read finds the time before:
    /// the fix before the new one, or none for the input's first data): once the store has the new time, the fix known
    /// here is the one stored, never the older one that read found, before and after the stored data's own merge.
    #[test]
    fn a_merge_reading_the_api_fix_while_an_input_s_data_is_stored_never_steps_the_fix_known_back() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() / 1_000 * 1_000 - 3_600_000;
        let known = move |e: &Engine| e.inner.live.api_fix(car).map(|(s, _)| s.t_ms);
        // (what the merge between found, and what was known once the store had the new time)
        let between = Arc::new(Mutex::new(Vec::new()));
        let noted = Arc::new(Mutex::new(Vec::new()));
        {
            let (between, noted) = (between.clone(), noted.clone());
            let smo = AtomicU64::new(t + 30_000);
            *lock(&e.inner.live.api_stored_hook) = Some(Arc::new(move |e: &Engine, car: CarId, put: bool| {
                if put {
                    lock(&noted).push(known(e));
                    return;
                }
                // (made-up places) an SMO second with a fix: its merge reads the API's newest fix from the store
                let at = smo.fetch_add(1_000, Ordering::SeqCst);
                e.note_now_from(car, &[fix(at, 10.0001, -30.0001)], Input::Smo).unwrap();
                lock(&between).push(known(e));
            }));
        }
        // the input's first data, then newer data
        e.api_store_for_tests(Input::TeslaApi, car, vec![fix(t, 10.0, -30.0)], Vec::new()).unwrap();
        assert_eq!(known(&e), Some(t));
        e.api_store_for_tests(Input::TeslaApi, car, vec![fix(t + 60_000, 10.01, -30.01)], Vec::new()).unwrap();
        assert_eq!(known(&e), Some(t + 60_000));
        *lock(&e.inner.live.api_stored_hook) = None;
        // (the merges did read the store between: what they found there)
        assert_eq!(*lock(&between), vec![None, Some(t)], "the merges between found what the store had before");
        assert_eq!(*lock(&noted), vec![Some(t), Some(t + 60_000)], "the fix known once the store had the new time");
    }

    /// A read of the store's newest API fix made before the fix known here was changed by the store (a newer fix
    /// stored, another read put in place, the data re-dated) is not put in place after it: it may be older.
    #[test]
    fn a_read_of_the_api_fix_made_before_the_store_changed_it_never_steps_it_back() {
        let (_dir, e, car) = kit();
        let live = &e.inner.live;
        let t = crate::now_ms() / 1_000 * 1_000 - 3_600_000;
        let api = |at: u64| Some((fix(at, 10.0, -30.0), Input::TeslaApi));
        let known = || live.api_fix(car).map(|(s, _)| s.t_ms);
        // a newer fix stored while the read was made
        let mark = live.api_fix_mark(car);
        live.note_api_fix(car, api(t), true);
        live.api_fix_read(car, api(t - 60_000), mark);
        assert_eq!(known(), Some(t), "an older read stepped the fix known back");
        // the input's data re-dated while it was made
        let mark = live.api_fix_mark(car);
        live.forget_api_fix(car);
        live.api_fix_read(car, api(t - 60_000), mark);
        assert_eq!(known(), None, "a read made before a re-dating was put in place after it");
        // nothing between: put in place, older or not (the store's data moved)
        live.note_api_fix(car, api(t), true);
        let mark = live.api_fix_mark(car);
        live.api_fix_read(car, api(t - 60_000), mark);
        assert_eq!(known(), Some(t - 60_000));
        // two reads at once: the one put in place first stays
        let (a, b) = (live.api_fix_mark(car), live.api_fix_mark(car));
        live.api_fix_read(car, api(t - 30_000), b);
        live.api_fix_read(car, api(t - 90_000), a);
        assert_eq!(known(), Some(t - 30_000));
    }

    /// A reading kept for the pipeline that newer ones push out before the pipeline took it is counted; one taken, or
    /// one replaced by the same log's newer reading, is not.
    #[test]
    fn readings_let_go_before_the_pipeline_took_them_are_counted() {
        let live = Live::default();
        let read = || crate::ahead::Read { stored: Ok(None), profile: String::new(), gps: None, decoded: None };
        for i in 0..readings_kept() {
            live.keep_reading(&format!("log-{i}"), read());
        }
        live.keep_reading("log-0", read());
        assert!(live.take_reading("log-1").is_some());
        assert_eq!(lock(&live.stats).readings_evicted_unused, 0);
        for i in 0..3 {
            live.keep_reading(&format!("new-{i}"), read());
        }
        assert_eq!(lock(&live.stats).readings_evicted_unused, 2);
    }

    /// The readings of a burst's logs are all kept for the lanes behind it (none let go unused); past the bytes kept
    /// at most the oldest goes first, the newest kept.
    #[test]
    fn a_burst_s_readings_are_kept_for_the_lanes_and_the_bytes_cap_lets_the_oldest_go() {
        let live = Live::default();
        let read = |len: usize| crate::ahead::Read {
            stored: Ok(Some((zeroize::Zeroizing::new(vec![7u8; len]), serde_json::Value::Null))),
            profile: String::new(),
            gps: None,
            decoded: None,
        };
        for i in 0..16 {
            live.keep_reading(&format!("burst-{i}"), read(1 << 20));
        }
        assert_eq!(lock(&live.stats).readings_evicted_unused, 0);
        for i in 0..16 {
            assert!(live.take_reading(&format!("burst-{i}")).is_some(), "burst-{i} let go");
        }
        assert_eq!(lock(&live.readings).bytes, 0);
        // (three of 50 MiB are past the 128 MiB kept at most: the first goes)
        for i in 0..3 {
            live.keep_reading(&format!("big-{i}"), read(50 << 20));
        }
        assert_eq!(lock(&live.stats).readings_evicted_unused, 1);
        assert!(live.take_reading("big-0").is_none());
        assert!(live.take_reading("big-2").is_some() && live.take_reading("big-1").is_some());
    }

    /// A burst is entered as the live pieces reach its mark and left only once they stayed few for [`BURST_LEAVE`];
    /// background work waits it out in steps, at most as long as asked per burst, and a stop ends the wait at once.
    #[test]
    fn a_burst_is_left_only_once_the_pieces_stay_few_and_its_waits_are_bounded() {
        let b = Burst::default();
        b.at.store(8, Ordering::SeqCst);
        b.note(7);
        assert!(!b.is_on());
        b.note(8);
        assert!(b.is_on());
        assert_eq!(b.entered(), 1);
        // (few: at most a quarter of the mark; then more again, which starts the wait to leave again)
        b.note(2);
        assert!(b.is_on(), "left at once");
        b.note(3);
        std::thread::sleep(BURST_LEAVE + Duration::from_millis(50));
        assert!(b.is_on(), "left while the pieces were not few");
        b.note(0);
        std::thread::sleep(BURST_LEAVE + Duration::from_millis(50));
        assert!(!b.is_on(), "never left");
        // a new burst: waited out as long as asked, then not again
        b.note(9);
        assert_eq!(b.entered(), 2);
        let mut held = (0, Duration::ZERO);
        let t = Instant::now();
        assert!(b.wait_out(&mut held, Duration::from_millis(100), || false));
        assert!(t.elapsed() >= Duration::from_millis(100) && t.elapsed() < Duration::from_secs(10));
        assert!(!b.wait_out(&mut held, Duration::from_millis(100), || false), "the same burst waited out again");
        assert!(b.held_ms() >= 100);
        // a stop ends the wait at once, whatever is left of it
        b.force(Some(true));
        let t = Instant::now();
        assert!(!b.wait_out(&mut held, Duration::from_secs(30), || true));
        assert!(t.elapsed() < Duration::from_secs(1));
        b.force(Some(false));
        assert!(!b.is_on());
        b.force(None);
    }

    /// Logs told of keys with no car yet make a burst, and are let go with no merge or send: the burst still ends
    /// once they are gone, not at some later live piece.
    #[test]
    fn a_burst_of_logs_of_keys_with_no_car_ends_once_they_are_let_go() {
        let (_dir, e, _car) = kit();
        e.inner.live.burst.at.store(8, Ordering::SeqCst);
        // (all told before the thread draining them starts: the burst sees the ten at once)
        lock(&e.inner.live.queue).draining = true;
        let weak = Arc::downgrade(&e.inner);
        for i in 0..10 {
            log_told(&weak, &format!("no-car-key-{i}"), &format!("log-{i}.bin"), crate::now_ms());
        }
        assert!(e.inner.live.burst.is_on(), "no burst of ten logs told");
        lock(&e.inner.live.queue).draining = false;
        e.live_drain();
        assert!(drained(&e));
        assert_eq!(lock(&e.inner.live.stats).logs_skipped, 10);
        std::thread::sleep(BURST_LEAVE + Duration::from_millis(100));
        assert!(!e.inner.live.burst.is_on(), "the burst stayed on with nothing live left");
    }

    /// The build's decodes and writes are counted only inside a send's count, and a count inside another adds to both.
    #[test]
    fn the_build_s_work_is_counted_only_inside_a_send() {
        note_build_decoded();
        note_build_written();
        let ((), counts) = counting_build(|| {
            note_build_decoded();
            let ((), inner) = counting_build(|| {
                note_build_decoded();
                note_build_written();
            });
            assert_eq!(inner, (1, 1));
        });
        assert_eq!(counts, (2, 1));
        let ((), none) = counting_build(|| ());
        assert_eq!(none, (0, 0));
        // (a count whose work panics puts the thread's count from before back: none outside a send)
        let panicked = std::panic::catch_unwind(|| {
            counting_build(|| {
                note_build_decoded();
                panic!("the build failed");
            })
        });
        assert!(panicked.is_err());
        assert_eq!(BUILD_IN_SEND.get(), None);
        // (and inside one, the panicked work's count added to it)
        let ((), outer) = counting_build(|| {
            let _ = std::panic::catch_unwind(|| {
                counting_build(|| {
                    note_build_written();
                    panic!("the build failed");
                })
            });
            assert_eq!(BUILD_IN_SEND.get(), Some((0, 1)));
        });
        assert_eq!(outer, (0, 1));
    }

    /// A step's time falls in the place of its length: under 1 ms, then doubling, the last open-ended.
    #[test]
    fn a_step_s_time_goes_in_the_place_of_its_length() {
        let mut s = Stage::default();
        for us in [0, 999, 1_000, 1_999, 2_000, 3_999, 4_000, 16_383_999, 16_384_000, u64::MAX / 2] {
            s.add(us);
        }
        let mut want = [0; STAGE_BUCKETS];
        want[0] = 2;
        want[1] = 2;
        want[2] = 2;
        want[3] = 1;
        want[14] = 1;
        want[15] = 2;
        assert_eq!(s.hist, want);
        assert_eq!((s.n, s.max_us), (10, u64::MAX / 2));
    }

    /// A piece of work's CPU time is never more than its wall time, and work that spins counts CPU time.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_turn_counts_the_thread_s_cpu_time() {
        let t = Turn::begin();
        let until = Instant::now() + Duration::from_millis(30);
        let mut x = 0u64;
        while Instant::now() < until {
            x = std::hint::black_box(x.wrapping_add(1));
        }
        let (cpu, wall) = t.took();
        let cpu = cpu.unwrap();
        assert!(cpu > 5_000 && cpu <= wall + 1_000, "cpu {cpu} µs, wall {wall} µs");
        // (asleep: next to none)
        let t = Turn::begin();
        std::thread::sleep(Duration::from_millis(30));
        let (cpu, wall) = t.took();
        assert!(cpu.unwrap() < wall / 2, "cpu {cpu:?} µs, wall {wall} µs");
    }
}
