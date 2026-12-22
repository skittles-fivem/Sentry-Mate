//! A car's stored logs read and decoded ahead, on other cores, while the car's own work goes on one log after the
//! other: [`Engine::reconcile_car`] (the logs found at the start, a car rebuilt whole, a full rebuild) hands the
//! names it is about to work on to [`Ahead::run`], and [`Engine::log_locked`] takes each log's reading from it in
//! the same order.
//!
//! Only the part of a log that depends on the log alone is done ahead: its stored file and sidecar read and its
//! frames decoded into samples ([`timeline::read_log_with`], a pure function of the bytes, the car's DBC set, the
//! sample parameters and the car's GPS layout). Everything that reads or writes the car's history (its samples, the
//! day records, the windows of its timeline) stays where it was, in order, under the car's lock. A reading made with
//! another DBC set or GPS layout than the car has when its log's turn comes (the VIN seen in a log meanwhile, a
//! layout applied) is not used: that log is decoded again in place, as without this. So the history is the very one
//! a log-by-log decoding gives (`crates/sentry-mate/src/window_batch.rs` compares everything stored, ids included).
//!
//! At most [`AHEAD_PER_THREAD`] logs a thread are read ahead of the one being worked on (a minute's log is about a
//! megabyte packed), so memory stays small however long the car's history.

use crate::{Engine, Error, Result, lock};
use model::CarId;
use std::collections::HashMap;
use std::sync::{Condvar, Mutex};

/// Logs read ahead at most, per thread.
pub(crate) const AHEAD_PER_THREAD: usize = 2;

/// Threads that read logs ahead at most, however many cores the machine has.
const MOST_THREADS: usize = 16;

/// [`Ahead::threads`] on a machine of `cores` cores.
fn threads_on(cores: usize) -> usize {
    if cores <= 2 { 0 } else { (cores - 1).min(MOST_THREADS) }
}

/// A stored log as read: its bytes and its sidecar, `None` when it is not stored.
pub(crate) type Stored = Option<(zeroize::Zeroizing<Vec<u8>>, serde_json::Value)>;

/// A log read and decoded ahead.
pub(crate) struct Read {
    pub(crate) stored: Result<Stored>,
    /// The DBC set and GPS layout it was decoded with, and what that gave (`None`: not decoded, the car's record or
    /// layout could not be read; it is decoded in place).
    pub(crate) profile: String,
    pub(crate) gps: Option<model::gps::GpsLayout>,
    pub(crate) decoded: Option<std::result::Result<timeline::LogRead, logfmt::Error>>,
}

impl Read {
    /// What stands for the log `name` when reading it panicked.
    fn panicked(name: &str) -> Read {
        Read { stored: Err(panicked_on(name)), profile: String::new(), gps: None, decoded: None }
    }

    /// The decoding, when it was made with this DBC set and GPS layout.
    pub(crate) fn decoded_with(
        &mut self,
        profile: &str,
        gps: Option<&model::gps::GpsLayout>,
    ) -> Option<std::result::Result<timeline::LogRead, logfmt::Error>> {
        if self.profile == profile && self.gps.as_ref() == gps { self.decoded.take() } else { None }
    }
}

/// What is said of a log whose reading panicked.
pub(crate) fn panicked_on(name: &str) -> Error {
    Error::Other(format!("the decoder panicked on the log {name}"))
}

struct State {
    /// The next log a thread takes, and the one the car's work waits for.
    next: usize,
    wanted: usize,
    done: HashMap<usize, Read>,
    stop: bool,
}

/// The readings of one run of logs, handed out in order.
pub(crate) struct Ahead {
    state: Mutex<State>,
    moved: Condvar,
    names: Vec<String>,
    ahead: usize,
}

impl Ahead {
    /// Threads that read logs ahead, from the machine's cores: one left for the car's own work and the server's
    /// other work (the pages, the uploads), [`MOST_THREADS`] at most. `0` on one or two cores: logs are read in place.
    pub(crate) fn threads() -> usize {
        threads_on(std::thread::available_parallelism().map_or(1, std::num::NonZero::get))
    }

    /// Runs `work` with `names` (logs of `car`, in the order `work` asks for them) read ahead on `threads` threads
    /// ([`Ahead::take`]); with fewer than two logs or no threads, `work` gets `None` and reads in place. The threads
    /// stop when `work` returns, early or not (each finishes the log it is on).
    pub(crate) fn run<T>(
        e: &Engine,
        car: CarId,
        names: Vec<String>,
        threads: usize,
        work: impl FnOnce(Option<&Ahead>) -> T,
    ) -> T {
        if threads == 0 || names.len() < 2 {
            return work(None);
        }
        let threads = threads.min(names.len());
        let a = Ahead {
            state: Mutex::new(State { next: 0, wanted: 0, done: HashMap::new(), stop: false }),
            moved: Condvar::new(),
            names,
            ahead: threads * AHEAD_PER_THREAD,
        };
        std::thread::scope(|s| {
            for i in 0..threads {
                let (a, e) = (&a, e.clone());
                // (a thread that can't start leaves its logs to the others; with none, each is read in place)
                let _ = std::thread::Builder::new()
                    .name(format!("log-ahead-{i}"))
                    .spawn_scoped(s, move || a.worker(&e, car));
            }
            struct Stop<'a>(&'a Ahead);
            impl Drop for Stop<'_> {
                fn drop(&mut self) {
                    lock(&self.0.state).stop = true;
                    self.0.moved.notify_all();
                }
            }
            let _stop = Stop(&a);
            work(Some(&a))
        })
    }

    fn worker(&self, e: &Engine, car: CarId) {
        // (the burst of the fast path's this thread last waited out, and how long)
        let mut held = (0, std::time::Duration::ZERO);
        loop {
            // (the fast path in a burst: no log taken until it ends, [`crate::live::BURST_HOLD_MAX`] at most per burst,
            // the car's own work reading in place meanwhile the logs no thread took; the run ending, cancelled or not,
            // or the server stopping ends the wait)
            e.inner
                .live
                .burst
                .wait_out(&mut held, crate::live::BURST_HOLD_MAX, || lock(&self.state).stop || e.is_stopping());
            let i = {
                let mut st = lock(&self.state);
                loop {
                    // (the server stopping, or its data moved away: nothing more is read ahead)
                    if st.stop || st.next >= self.names.len() || e.is_stopping() {
                        return;
                    }
                    if st.next < st.wanted + self.ahead {
                        break;
                    }
                    st = self.moved.wait(st).unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                st.next += 1;
                st.next - 1
            };
            // (a log the decoder panics on: said so in its place, never left out, as the car's work waits for it here
            // for ever; that work counts it as a log that could not be worked on and goes on with the next)
            let read = std::panic::AssertUnwindSafe(|| e.read_ahead(car, &self.names[i]));
            let r = std::panic::catch_unwind(read).unwrap_or_else(|_| Read::panicked(&self.names[i]));
            lock(&self.state).done.insert(i, r);
            self.moved.notify_all();
        }
    }

    /// The reading of `name` when it is the next log of the run (`None`: it is read in place: a log not read ahead,
    /// or one no thread took).
    pub(crate) fn take(&self, name: &str) -> Option<Read> {
        let mut st = lock(&self.state);
        let i = st.wanted;
        if self.names.get(i).map(String::as_str) != Some(name) {
            return None;
        }
        st.wanted += 1;
        // (the threads go on to the logs after it)
        self.moved.notify_all();
        loop {
            if let Some(r) = st.done.remove(&i) {
                return Some(r);
            }
            // taken by no thread yet, and none will take it: read in place
            if st.next <= i {
                st.next = st.next.max(i + 1);
                return None;
            }
            st = self.moved.wait(st).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Engine {
    /// Tests: panics as the decoder would on the log [`Engine::decode_panic_on_for_tests`] names.
    pub(crate) fn decode_panic_point(&self, name: &str) {
        let it = lock(&self.inner.decode_panic_on).as_deref() == Some(name);
        assert!(!it, "a made-up panic of the decoder");
    }

    /// A stored log and its sidecar, as the store has them now (`None`: not stored).
    pub(crate) fn read_stored(&self, name: &str) -> Result<Stored> {
        let read = |n: &str| self.inner.store.read_here(n).map_err(|e| Error::Store(e.to_string()));
        let Some(bytes) = read(name)? else { return Ok(None) };
        let side: serde_json::Value =
            read(&format!("{name}.json"))?.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Ok(Some((bytes, side)))
    }

    /// A log of `car` read and decoded with the car's DBC set and GPS layout as they are now.
    fn read_ahead(&self, car: CarId, name: &str) -> Read {
        self.decode_panic_point(name);
        let stored = self.read_stored(name);
        let car_now = self.inner.db.car(car).ok().flatten();
        let gps = self.gps_layout(car).ok();
        let profile = car_now.as_ref().map(|c| c.profile().dbc_name().to_string()).unwrap_or_default();
        let decoded = match (&stored, car_now, gps) {
            (Ok(Some((bytes, side))), Some(_), Some(gps)) => Some(timeline::read_log_with(
                bytes,
                side,
                dbc::Profile::from_name(&profile),
                self.inner.opts.sample,
                gps,
            )),
            _ => None,
        };
        Read { stored, profile, gps: gps.flatten(), decoded }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_are_read_ahead_on_every_core_but_one_sixteen_at_most() {
        let threads = [1, 2, 3, 4, 9, 16, 17, 32].map(threads_on);
        assert_eq!(threads, [0, 0, 2, 3, 8, 15, 16, 16]);
    }
}
