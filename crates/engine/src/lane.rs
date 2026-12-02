//! Each car's lane of new logs: the logs the judge tells of, worked on in the order they came, one car at a time and
//! never behind another car's work.
//!
//! A log of a car the fleet knows goes to its car's lane ([`Engine::lane_push`]), not to the shared workers
//! ([`crate::Options::workers`]): a lane holds no worker's place, so a car whose lock a long job holds keeps only its
//! own logs waiting, and every other car's go on. One thread per car with logs waiting drains them: once it has the
//! car's lock (taken as live work: a long job of the car steps aside for it, [`crate::CarHold::should_yield`]) it
//! works on all the car's queued logs it can within [`crate::LOCK_BUDGET`], in the order they came, then rebuilds
//! the windows they change once ([`Engine::rebuild_span`], joined where they meet) and the pages hear of it
//! (`Event::Rows`). A log the live fast path read is not decoded again ([`crate::live::Live::take_reading`]).
//!
//! Logs a CAN import stores (`bulk`) wait behind the car's live ones: the lane takes its live logs first, and bulk
//! ones a few at a time.

use crate::pipeline::join_spans;
use crate::{Engine, Error, Result, lock, records};
use model::CarId;
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::Ordering;

/// Bulk logs a lane takes at once (live logs that come meanwhile go before the next few).
const BULK_RUN: usize = 16;

/// A log waiting in its car's lane.
struct Told {
    key: String,
    name: String,
}

#[derive(Default)]
struct Lane {
    live: VecDeque<Told>,
    bulk: VecDeque<Told>,
}

/// The cars' lanes ([`crate::Inner::lanes`]): a car is here while its lane's thread runs.
#[derive(Default)]
pub(crate) struct Lanes {
    map: Mutex<HashMap<CarId, Lane>>,
}

impl Engine {
    /// A log told for `car` (its key the car's): queued in the car's lane, behind the car's live logs when `bulk`, and
    /// the lane's thread started unless one runs. The log was counted as work sent ([`Engine::queued`]); the lane
    /// counts it done.
    pub(crate) fn lane_push(&self, car: CarId, key: String, name: String, bulk: bool) {
        if let Some(order) = lock(&self.inner.lane_order).as_mut() {
            order.push(name.clone());
        }
        let start = {
            let mut m = lock(&self.inner.lanes.map);
            let start = !m.contains_key(&car);
            let lane = m.entry(car).or_default();
            let told = Told { key, name };
            if bulk {
                lane.bulk.push_back(told);
            } else {
                lane.live.push_back(told);
            }
            start
        };
        self.inner.counters.queued.fetch_add(1, Ordering::Relaxed);
        if !start {
            return;
        }
        let e = self.clone();
        match self.handle() {
            Ok(rt) => Engine::background(&rt, "engine-lane", move || e.lane_run(car)),
            // (no runtime: the engine is not started; worked on here)
            Err(_) => e.lane_run(car),
        }
    }

    /// The lane's thread: takes the car's waiting logs (live first) until none is left, then goes.
    fn lane_run(&self, car: CarId) {
        let _working = crate::WorkingGuard::named(self, "the car's new logs".into(), Some(car));
        loop {
            let (batch, bulk) = {
                let mut m = lock(&self.inner.lanes.map);
                let Some(lane) = m.get_mut(&car) else { return };
                if !lane.live.is_empty() {
                    (lane.live.drain(..).collect::<Vec<_>>(), false)
                } else if !lane.bulk.is_empty() {
                    let n = lane.bulk.len().min(BULK_RUN);
                    (lane.bulk.drain(..n).collect(), true)
                } else {
                    // (gone while the map is held: a log pushed after this starts a new thread)
                    m.remove(&car);
                    return;
                }
            };
            let started = Cell::new(0);
            let r =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.lane_batch(car, &batch, bulk, &started)));
            let mut batch = batch;
            match r {
                Ok(Ok(())) => {}
                Ok(Err(err)) => self.failed(&err),
                Err(_) => {
                    self.failed(&Error::Other(format!("car {car}: its lane of new logs panicked")));
                    // the logs of the run not begun yet, back at the head of the lane, still counted (only the one it
                    // panicked on is lost here, as one worker per log lost it); that one, and the windows of those
                    // done before it, left for a look at the car's logs
                    let rest = batch.split_off(started.get().min(batch.len()));
                    self.lane_unshift(car, rest, bulk);
                    self.send(crate::Work::Reconcile { car: Some(car) });
                }
            }
            let n = batch.len() as u64;
            self.inner.counters.queued.fetch_sub(n, Ordering::Relaxed);
            self.inner.outstanding.fetch_sub(n, Ordering::SeqCst);
        }
    }

    /// Puts `logs` back at the head of the car's lane, in their order (its thread runs: the car is in the map).
    fn lane_unshift(&self, car: CarId, logs: Vec<Told>, bulk: bool) {
        let mut m = lock(&self.inner.lanes.map);
        let lane = m.entry(car).or_default();
        let q = if bulk { &mut lane.bulk } else { &mut lane.live };
        for t in logs.into_iter().rev() {
            q.push_front(t);
        }
    }

    /// Works on a run of the car's logs: as many as fit in [`crate::LOCK_BUDGET`] per hold of the car's lock, then the
    /// windows they change, once. A log whose key moved to another car meanwhile goes to that car's lane. `started`:
    /// how many of the run's logs it began on (the rest go back to the lane should it panic).
    fn lane_batch(&self, car: CarId, batch: &[Told], bulk: bool, started: &Cell<usize>) -> Result<()> {
        let db = &self.inner.db;
        let l = self.car_lock(car);
        let mut i = 0;
        // (a log whose car could not be read: left for a look at the car's logs, once the run is done)
        let mut look = false;
        while i < batch.len() {
            // (counted as live work waiting: a long job of the car lets it in between its steps)
            let held = self.lock_live(car, &l);
            let _by = self.held_by(car, if bulk { "a CAN import's logs" } else { "its new logs" });
            let _hot = crate::hot::Keep::new(self);
            let since = std::time::Instant::now();
            let mut spans = Vec::new();
            while let Some(t) = batch.get(i) {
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
                // (tests: a log whose decoding panics)
                if lock(&self.inner.lane_panic_on).as_deref() == Some(t.name.as_str()) {
                    #[allow(clippy::panic)]
                    {
                        panic!("a test's panic on the log {}", t.name);
                    }
                }
                // (the live fast path's reading of the log, when it made one: not decoded again)
                let read = self.inner.live.take_reading(&t.name);
                match self.log_read_noted(car, &t.key, &t.name, false, false, read) {
                    Ok(Some(s)) => spans.push(s),
                    Ok(None) => {}
                    Err(err) => self.failed(&err),
                }
                if since.elapsed() >= crate::LOCK_BUDGET {
                    break;
                }
            }
            if !spans.is_empty()
                && let Err(err) = self.lane_rebuild(car, &spans)
            {
                // (their windows stay noted dirty: the next look at the car rebuilds them)
                self.failed(&err);
            }
            drop(held);
        }
        if look {
            self.send(crate::Work::Reconcile { car: Some(car) });
        }
        Ok(())
    }

    /// The windows the lane's logs (`spans`, as each noted it dirty) change, rebuilt once, joined where they meet;
    /// then the logs' notes crossed off.
    fn lane_rebuild(&self, car: CarId, spans: &[(u64, u64)]) -> Result<()> {
        let db = &self.inner.db;
        let mut meta = records::meta(db, car)?;
        for (a, b) in join_spans(spans.to_vec()) {
            self.rebuild_span(car, &mut meta, a, b)?;
        }
        let mut dirty = records::dirty(db, car)?;
        for s in spans {
            if let Some(i) = dirty.iter().position(|d| d == s) {
                dirty.remove(i);
            }
        }
        records::put_dirty(db, car, &dirty)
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

    /// Makes the lane panic on the log named `name` (tests).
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
