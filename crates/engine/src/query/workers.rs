//! The threads that work out a long answer's days (its day parts: [`super::dayparts`], the parked spells' and the
//! charges' reads: [`super::parked::spread`], the drives' tracks: [`super::travel::tracks`]): a few places for the
//! whole process ([`limit`]), however many answers ask at once, as each place may hold a few days of whole samples
//! (over 100 MB at a car's biggest days).
//!
//! The thread that asks does its own work in a place, and starts a few helpers once it has one, which take the places
//! nobody who asks waits for, also those that come free while every other thread is inside a piece. A page's work goes
//! first: work in the background ([`in_background`]) takes a place only while no page has work left to hand out, and
//! gives its places back after the piece it is on once one has. Pages that ask take turns: while more of them wait
//! than there are free places, each gives its place back after a piece and asks again. So what a small answer waits
//! for is a piece of another's: a piece is a day, or a short run of rows ([`run_len`]), never a whole answer.
//!
//! Nothing here can wait for itself: whoever has a place never waits for one (work inside a piece runs on its own
//! thread, in the place it has), and a place is waited for with no lock of this module held. A caller may hold a lock
//! only if no piece of work takes it (none holds a car's). A wait ends once its query is cancelled
//! ([`super::decoding`]), which the engine stopping does to the work that runs under its flag.

use super::decoding;
use crate::lock;
use std::any::Any;
use std::cell::Cell;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::Duration;

/// Places at most, whatever the machine. Measured over 278 days: four threads were the fastest (9.6 s, against 10.5 s
/// on 12 and 16.4 s on 32: the days are limited by memory, not by cores) and peaked at half of what 12 took.
const MOST: usize = 4;

/// How often a wait looks whether its query was cancelled (a flag, which wakes nobody).
const LOOK_EVERY: Duration = Duration::from_millis(50);

/// The process's places: one a core on a small machine, [`MOST`] on any other.
static PLACES: LazyLock<Places> = LazyLock::new(|| {
    Places::new(std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get).min(MOST))
});

/// The places this thread's work goes in: the process's (a test may have its own: [`in_places`]).
fn places() -> &'static Places {
    #[cfg(test)]
    if let Some(p) = OWN.get() {
        return p;
    }
    &PLACES
}

/// How many of `n` rows in order (drives, charges) one piece takes, between `least` and `most`: a few pieces a place,
/// so that one of heavy days does not leave the others idle at the end, yet none so long that whoever waits for a
/// place waits long.
pub(crate) fn run_len(n: usize, least: usize, most: usize) -> usize {
    n.div_ceil(places().size * 4).clamp(least, most)
}

thread_local! {
    /// This thread has a place.
    static WORKING: Cell<bool> = const { Cell::new(false) };
    /// What this thread asks for is the background's ([`in_background`]).
    static BACKGROUND: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    static OWN: Cell<Option<&'static Places>> = const { Cell::new(None) };
}

/// Places of a test's own (never freed), so that it neither waits for the other tests' work nor holds it up, and has
/// as many as it says whatever the machine.
#[cfg(test)]
pub(crate) fn own_places(size: usize) -> &'static Places {
    Box::leak(Box::new(Places::new(size)))
}

/// Runs `f` with `p` for the process's places (on this thread: each thread a test starts says so itself).
#[cfg(test)]
pub(crate) fn in_places<R>(p: &'static Places, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<&'static Places>);
    impl Drop for Restore {
        fn drop(&mut self) {
            OWN.set(self.0);
        }
    }
    let _restore = Restore(OWN.replace(Some(p)));
    f()
}

/// Sets a thread's mark until dropped.
struct Marked(&'static std::thread::LocalKey<Cell<bool>>, bool);

impl Marked {
    fn new(key: &'static std::thread::LocalKey<Cell<bool>>) -> Marked {
        Marked(key, key.replace(true))
    }
}

impl Drop for Marked {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

/// Runs `f`, whose long answers are worked out ahead of any page asking: a page's work goes before theirs.
pub(crate) fn in_background<R>(f: impl FnOnce() -> R) -> R {
    let _mark = Marked::new(&BACKGROUND);
    f()
}

/// Whether this thread asks for the background ([`in_background`]).
pub(crate) fn is_background() -> bool {
    BACKGROUND.get()
}

/// Runs `f` as if on a one-place machine: every piece on this thread, in order (tests: what several threads give is
/// what one gives).
#[cfg(test)]
pub(crate) fn on_one_thread<R>(f: impl FnOnce() -> R) -> R {
    let _mark = Marked::new(&WORKING);
    f()
}

/// Some places, and who waits for one.
pub(crate) struct Places {
    size: usize,
    state: Mutex<State>,
    moved: Condvar,
    /// Pieces begun (tests).
    #[cfg(test)]
    begun: AtomicUsize,
}

/// Who asks for a place.
#[derive(Clone, Copy)]
struct Who {
    background: bool,
    /// One more thread for an answer that has its own: after everyone with none.
    helper: bool,
}

#[derive(Default)]
struct State {
    free: usize,
    /// The next one to wait gets this number.
    next: u64,
    /// The pages' work waiting for a place, and the background's, each in the order they asked.
    pages: VecDeque<u64>,
    later: VecDeque<u64>,
    /// The helpers of each ([`Who::helper`]).
    page_helpers: VecDeque<u64>,
    later_helpers: VecDeque<u64>,
    /// Pages' work with pieces left to hand out.
    wanting: usize,
}

impl State {
    fn queue(&mut self, who: Who) -> &mut VecDeque<u64> {
        match (who.helper, who.background) {
            (false, false) => &mut self.pages,
            (false, true) => &mut self.later,
            (true, false) => &mut self.page_helpers,
            (true, true) => &mut self.later_helpers,
        }
    }

    /// Whether the first of `who`'s queue may take a place now.
    fn may_take(&self, who: Who) -> bool {
        self.free > 0
            && (!(who.background || who.helper) || self.pages.is_empty())
            && (!who.background || self.wanting == 0)
            && (!(who.background && who.helper) || self.later.is_empty())
    }
}

impl Places {
    fn new(size: usize) -> Places {
        let size = size.max(1);
        Places {
            size,
            state: Mutex::new(State { free: size, ..State::default() }),
            moved: Condvar::new(),
            #[cfg(test)]
            begun: AtomicUsize::new(0),
        }
    }

    /// Waits for a place, in turn; `None` once the query is cancelled (also with a place free) or `over` says it is
    /// not needed any more.
    fn wait(&self, who: Who, over: impl Fn() -> bool) -> Option<Place<'_>> {
        /// Out of the queue however the wait ends.
        struct Queued<'a>(&'a Places, Who, u64);
        impl Drop for Queued<'_> {
            fn drop(&mut self) {
                let Queued(places, who, me) = *self;
                lock(&places.state).queue(who).retain(|n| *n != me);
                places.moved.notify_all();
            }
        }
        let mut st = lock(&self.state);
        let me = st.next;
        st.next += 1;
        st.queue(who).push_back(me);
        // (dropped after the guard of the state, which the returns below let go first)
        let queued = Queued(self, who, me);
        loop {
            if decoding::cancelled() || over() {
                drop(st);
                return None;
            }
            if st.queue(who).front() == Some(&me) && st.may_take(who) {
                st.free -= 1;
                drop(st);
                drop(queued);
                return Some(Place { places: self, background: who.background, held: true });
            }
            st = self.moved.wait_timeout(st, LOOK_EVERY).unwrap_or_else(std::sync::PoisonError::into_inner).0;
        }
    }

    fn give(&self, st: &mut State) {
        st.free += 1;
        self.moved.notify_all();
    }

    /// Every place, taken (tests: whoever works in one of them waits until these are dropped).
    #[cfg(test)]
    pub(crate) fn all_taken(&self) -> Vec<Place<'_>> {
        let who = Who { background: false, helper: false };
        (0..self.size).filter_map(|_| self.wait(who, || false)).collect()
    }

    /// How many pages' answers wait for a place, and how many of the background's (tests).
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> (usize, usize) {
        let st = lock(&self.state);
        (st.pages.len(), st.later.len())
    }

    /// The pieces begun in them so far (tests).
    #[cfg(test)]
    pub(crate) fn pieces_begun(&self) -> usize {
        self.begun.load(Ordering::SeqCst)
    }
}

/// A place had, given back when dropped.
pub(crate) struct Place<'a> {
    places: &'a Places,
    background: bool,
    held: bool,
}

impl Place<'_> {
    /// The place kept for a next piece, or given back for who goes first (the module's words).
    fn kept(mut self) -> Option<Self> {
        let places = self.places;
        let mut st = lock(&places.state);
        let wanted = if self.background {
            st.wanting > 0 || st.pages.len() + st.later.len() > st.free
        } else {
            st.pages.len() > st.free
        };
        if !wanted {
            drop(st);
            return Some(self);
        }
        self.held = false;
        places.give(&mut st);
        None
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        if self.held {
            self.places.give(&mut lock(&self.places.state));
        }
    }
}

/// A place for a piece the thread works out itself ([`here`]).
pub(crate) struct Here {
    _mark: Marked,
    _place: Option<Place<'static>>,
    /// (the mark is this thread's)
    _thread: PhantomData<*const ()>,
}

/// Waits for a place for one piece this thread works out itself, held until what is returned is dropped (none is
/// waited for inside another piece). `Err` once the query is cancelled, whether or not a place is free.
pub(crate) fn here() -> super::QResult<Here> {
    decoding::go_on()?;
    let who = Who { background: BACKGROUND.get(), helper: false };
    let place = if WORKING.get() { None } else { Some(places().wait(who, || false).ok_or_else(decoding::stopped)?) };
    Ok(Here { _mark: Marked::new(&WORKING), _place: place, _thread: PhantomData })
}

/// Why [`run`] gave nothing.
pub(crate) enum Ended {
    /// The query was cancelled before every piece was worked out.
    Cancelled,
    /// A piece panicked, with this: no further piece was begun.
    Panicked(Box<dyn Any + Send>),
}

/// The pieces of one answer, handed out to the threads that have a place for it.
struct Call<'a, V> {
    places: &'a Places,
    n: usize,
    next: AtomicUsize,
    /// Counted in [`State::wanting`].
    wants: AtomicBool,
    done: Mutex<Vec<(usize, V)>>,
    panicked: Mutex<Option<Box<dyn Any + Send>>>,
}

impl<'a, V> Call<'a, V> {
    fn new(places: &'a Places, n: usize, background: bool) -> Call<'a, V> {
        if !background {
            lock(&places.state).wanting += 1;
        }
        Call {
            places,
            n,
            next: AtomicUsize::new(0),
            wants: AtomicBool::new(!background),
            done: Mutex::new(Vec::with_capacity(n)),
            panicked: Mutex::new(None),
        }
    }

    fn left(&self) -> usize {
        self.n.saturating_sub(self.next.load(Ordering::SeqCst))
    }

    /// No piece is left to hand out: the background may go on, and the helpers waiting for a place end.
    fn no_more(&self) {
        let mut st = lock(&self.places.state);
        if self.wants.swap(false, Ordering::SeqCst) {
            st.wanting -= 1;
        }
        self.places.moved.notify_all();
    }

    /// No further piece is begun.
    fn end(&self) {
        self.next.store(self.n, Ordering::SeqCst);
        self.no_more();
    }

    /// One more thread for it: works pieces out whenever it gets a place, until none is left.
    fn help<S>(&self, background: bool, work: &impl Fn(&mut Option<S>, usize) -> V) {
        let who = Who { background, helper: true };
        while let Some(place) = self.places.wait(who, || self.left() == 0) {
            let (mut state, mut place) = (None, Some(place));
            while let Some(p) = place.take() {
                if !self.step(&mut state, work) {
                    return;
                }
                place = p.kept();
            }
        }
    }

    /// The next piece to work out, if one is left.
    fn take(&self) -> Option<usize> {
        let i = self.next.fetch_add(1, Ordering::SeqCst);
        if i >= self.n {
            return None;
        }
        if i + 1 == self.n {
            self.no_more();
        }
        Some(i)
    }

    /// Works out the next piece in the place the thread has: whether there may be more.
    fn step<S>(&self, state: &mut Option<S>, work: &impl Fn(&mut Option<S>, usize) -> V) -> bool {
        if decoding::cancelled() {
            return false;
        }
        let Some(i) = self.take() else { return false };
        #[cfg(test)]
        self.places.begun.fetch_add(1, Ordering::SeqCst);
        let r = catch_unwind(AssertUnwindSafe(|| {
            let _mark = Marked::new(&WORKING);
            work(state, i)
        }));
        match r {
            Ok(v) => {
                lock(&self.done).push((i, v));
                true
            }
            Err(p) => {
                lock(&self.panicked).get_or_insert(p);
                self.end();
                false
            }
        }
    }
}

impl<V> Drop for Call<'_, V> {
    fn drop(&mut self) {
        self.no_more();
    }
}

/// Works out the pieces `0..n` with `work(state, i)`, and what each gave, in order: on this thread, and on others
/// when places are free. Each thread has its own `state` (none at first), dropped whenever it gives its place back.
pub(crate) fn run<S, V: Send>(n: usize, work: impl Fn(&mut Option<S>, usize) -> V + Sync) -> Result<Vec<V>, Ended> {
    run_in(places(), n, work)
}

fn run_in<S, V: Send>(
    places: &Places,
    n: usize,
    work: impl Fn(&mut Option<S>, usize) -> V + Sync,
) -> Result<Vec<V>, Ended> {
    if n == 0 {
        return Ok(Vec::new());
    }
    // (part of a piece: on this thread, in the place it has, so it never waits for one another such piece has)
    if WORKING.get() {
        let mut state = None;
        let all = (0..n).map(|i| (!decoding::cancelled()).then(|| work(&mut state, i)));
        return all.collect::<Option<Vec<V>>>().ok_or(Ended::Cancelled);
    }
    let background = BACKGROUND.get();
    // (the threads look at the query's cancel flag too: a cancelled query, or the engine stopping under its
    // background work, ends at the next piece)
    let flag = decoding::flag();
    let call = Call::new(places, n, background);
    std::thread::scope(|sc| {
        let (call, work) = (&call, &work);
        let who = Who { background, helper: false };
        // (started once this thread has a place: an answer still waiting for its first one has no thread but its own)
        let mut helpers = places.size.min(n) - 1;
        let mut state = None;
        let mut place = None;
        while call.left() > 0 {
            let Some(mine) = place.take().or_else(|| places.wait(who, || call.left() == 0)) else { break };
            for _ in 0..std::mem::take(&mut helpers) {
                let flag = flag.clone();
                let helper = move || decoding::carried(flag, || call.help(background, work));
                // (one the system will not start: the others do its share)
                if std::thread::Builder::new().name("day-work".into()).spawn_scoped(sc, helper).is_err() {
                    break;
                }
            }
            if !call.step(&mut state, work) {
                break;
            }
            place = mine.kept();
            if place.is_none() {
                state = None;
            }
        }
        // (its helpers still waiting for a place end now)
        call.end();
    });
    if let Some(p) = lock(&call.panicked).take() {
        return Err(Ended::Panicked(p));
    }
    let mut done = std::mem::take(&mut *lock(&call.done));
    if done.len() < n {
        return Err(Ended::Cancelled);
    }
    done.sort_unstable_by_key(|d| d.0);
    Ok(done.into_iter().map(|d| d.1).collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    fn all<V>(r: Result<Vec<V>, Ended>) -> Vec<V> {
        match r {
            Ok(v) => v,
            Err(Ended::Cancelled) => panic!("cancelled"),
            Err(Ended::Panicked(_)) => panic!("panicked"),
        }
    }

    /// How many pieces run now, and the most that ran at once.
    #[derive(Default)]
    struct AtOnce(AtomicUsize, AtomicUsize);

    impl AtOnce {
        fn piece(&self) {
            let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            self.1.fetch_max(n, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(2));
            self.0.fetch_sub(1, Ordering::SeqCst);
        }

        fn most(&self) -> usize {
            self.1.load(Ordering::SeqCst)
        }
    }

    fn settled(p: &Places, size: usize) {
        let st = lock(&p.state);
        assert_eq!((st.free, st.pages.len(), st.later.len(), st.wanting), (size, 0, 0, 0), "everything given back");
        assert!(st.page_helpers.is_empty() && st.later_helpers.is_empty(), "a helper still waits");
    }

    /// Waits until `what` (20 s at most).
    fn until(what: impl Fn() -> bool) {
        let t = Instant::now();
        while !what() {
            assert!(t.elapsed() < Duration::from_secs(20), "it never came");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn many_answers_at_once_share_the_places_and_each_gets_its_pieces_in_order() {
        let places = Places::new(3);
        let at_once = AtOnce::default();
        std::thread::scope(|s| {
            for k in 0..12 {
                let (places, at_once) = (&places, &at_once);
                s.spawn(move || {
                    let work = |_: &mut Option<()>, i: usize| {
                        at_once.piece();
                        i * 10 + k
                    };
                    let run = || all(run_in(places, 15, work));
                    // (a third of them in the background)
                    let got = if k % 3 == 0 { in_background(run) } else { run() };
                    assert_eq!(got, (0..15).map(|i| i * 10 + k).collect::<Vec<_>>());
                });
            }
        });
        assert!((2..=3).contains(&at_once.most()), "{} at once", at_once.most());
        settled(&places, 3);
        assert!((1..=MOST).contains(&PLACES.size));
    }

    /// A place that comes free while the answer's only thread is inside a piece is used at once.
    #[test]
    fn a_place_freed_during_a_piece_is_taken_by_a_helper() {
        for background in [false, true] {
            let places = Places::new(2);
            let other = Mutex::new(places.wait(Who { background, helper: false }, || false));
            let begun = AtomicUsize::new(0);
            let run = || {
                all(run_in(&places, 2, |_: &mut Option<()>, _| {
                    begun.fetch_add(1, Ordering::SeqCst);
                    lock(&other).take();
                    // (the first piece ends only once the second has begun beside it)
                    until(|| begun.load(Ordering::SeqCst) == 2);
                }))
            };
            if background {
                in_background(run)
            } else {
                run()
            };
            settled(&places, 2);
        }
    }

    #[test]
    fn a_piece_is_never_long_however_many_rows_there_are() {
        in_places(own_places(4), || {
            assert_eq!([1, 100, 400, 1000, 100_000].map(|n| run_len(n, 12, 64)), [12, 12, 25, 63, 64]);
        });
    }

    /// With one place, and several answers whose pieces work out long answers of their own: nobody waits for a place
    /// it has.
    #[test]
    fn work_inside_a_piece_goes_on_in_its_place() {
        let places = own_places(1);
        let at_once = AtOnce::default();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let got = all(run_in(places, 5, |_: &mut Option<()>, i| {
                        let _here = in_places(places, here).unwrap();
                        all(run_in(places, 4, |_: &mut Option<()>, j| {
                            at_once.piece();
                            i * j
                        }))
                        .into_iter()
                        .sum::<usize>()
                    }));
                    assert_eq!(got, [0, 6, 12, 18, 24]);
                });
            }
        });
        assert_eq!(at_once.most(), 1);
        assert!(!WORKING.get());
        settled(places, 1);
    }

    #[test]
    fn a_pages_work_goes_before_the_backgrounds() {
        let places = Places::new(2);
        let begun = AtomicUsize::new(0);
        std::thread::scope(|s| {
            let back = s.spawn(|| {
                in_background(|| {
                    all(run_in(&places, 300, |_: &mut Option<()>, _| {
                        begun.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(3));
                    }))
                })
                .len()
            });
            until(|| begun.load(Ordering::SeqCst) > 4);
            let seen = all(run_in(&places, 20, |_: &mut Option<()>, _| {
                let n = begun.load(Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(3));
                n
            }));
            // (one the other place was about to begin as the page asked)
            assert!(seen[19] - seen[0] <= 1, "the background went on beside a page's work: {seen:?}");
            assert!(seen[19] < 300, "the page waited for the background's end");
            assert_eq!(back.join().unwrap(), 300, "the background goes on after it");
        });
        settled(&places, 2);
    }

    /// More pages than places: each gets its turn, none waits for another's whole answer.
    #[test]
    fn pages_take_turns() {
        let places = Places::new(1);
        let long = AtomicUsize::new(0);
        std::thread::scope(|s| {
            let first = s.spawn(|| {
                all(run_in(&places, 200, |state: &mut Option<usize>, _| {
                    // (what a thread keeps for its next piece goes when it gives its place back)
                    let n = state.get_or_insert(0);
                    *n += 1;
                    long.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(2));
                    *n
                }))
            });
            until(|| long.load(Ordering::SeqCst) > 2);
            all(run_in(&places, 3, |_: &mut Option<()>, _| ()));
            assert!(long.load(Ordering::SeqCst) < 200, "the short one waited for the long one's end");
            let kept = first.join().unwrap();
            assert!(kept.iter().skip(1).any(|n| *n == 1), "the state was kept with no place: {kept:?}");
        });
        settled(&places, 1);
    }

    #[test]
    fn a_wait_for_a_place_ends_once_its_query_is_cancelled() {
        let places = Places::new(1);
        let held = places.all_taken();
        let flag = Arc::new(AtomicBool::new(false));
        std::thread::scope(|s| {
            let waits =
                s.spawn(|| decoding::with_cancel(flag.clone(), || run_in(&places, 3, |_: &mut Option<()>, _| ())));
            until(|| lock(&places.state).pages.len() == 1);
            flag.store(true, Ordering::SeqCst);
            assert!(matches!(waits.join().unwrap(), Err(Ended::Cancelled)));
        });
        drop(held);
        settled(&places, 1);
        // cancelled while its pieces run: the one under way ends, no other begins
        let begun = AtomicUsize::new(0);
        let flag = Arc::new(AtomicBool::new(false));
        let r = decoding::with_cancel(flag.clone(), || {
            run_in(&places, 10, |_: &mut Option<()>, _| {
                begun.fetch_add(1, Ordering::SeqCst);
                flag.store(true, Ordering::SeqCst);
            })
        });
        assert!(matches!(r, Err(Ended::Cancelled)));
        assert_eq!(begun.load(Ordering::SeqCst), 1);
        settled(&places, 1);
        // cancelled before it asked: none is given, free or not
        assert!(in_places(own_places(1), || decoding::with_cancel(flag, || here().is_err())));
        assert!(in_places(own_places(1), || here().is_ok()));
    }

    #[test]
    fn a_panic_ends_that_answer_alone_and_gives_its_places_back() {
        let places = Places::new(2);
        let r = run_in(&places, 50, |_: &mut Option<()>, i| assert!(i != 7, "a made-up failure"));
        assert!(matches!(r, Err(Ended::Panicked(_))));
        assert!(!WORKING.get());
        settled(&places, 2);
        assert_eq!(all(run_in(&places, 3, |_: &mut Option<()>, i| i)), [0, 1, 2]);
    }
}
