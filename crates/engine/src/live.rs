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

use crate::records;
use crate::{Engine, Inner, Result, lock};
use model::{CarId, Input, Sample};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};

/// A log that starts this much before the car's Now is not read for it (a backlog arriving: the pipeline has it).
pub(crate) const OLD_LOG_MS: u64 = 10 * 60_000;
/// Readings kept for the pipeline at most (a minute's log is about a megabyte packed).
const READINGS_KEPT: usize = 4;
/// An API input's newest samples looked at at most: the Now wants the newest values only.
const API_SAMPLES: usize = 600;
/// The inputs' pieces of data waiting at most: past it the oldest is left to the pipeline (it brings the Now only
/// older values than those queued after it).
pub(crate) const ITEMS_KEPT: usize = 256;

/// One piece of data for the fast path.
enum Item {
    /// An API input's samples (the Tesla API's, TeslaFi's, local TeslaMate's).
    Points { input: Input, car: CarId, samples: Vec<Sample> },
    /// An input's values no CAN message carries, from its reading at `at_ms`.
    OffCan { input: Input, car: CarId, at_ms: u64, values: Box<model::OffCan> },
    /// An API input's values beside its samples.
    Meta { input: Input, car: CarId, meta: Box<tesla::ApiMeta> },
}

#[derive(Default)]
struct Queue {
    /// Per CAN key, the newest log told and not read yet, and when it arrived.
    logs: BTreeMap<String, (String, u64)>,
    items: VecDeque<Item>,
    /// A thread drains the queue now.
    draining: bool,
}

/// How quickly new data reached the live stream ([`Engine::live_stats`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct LiveStats {
    /// Pieces of data the fast path sent on (logs, API samples, values).
    pub sent: u64,
    /// Logs read (decoded) by the fast path, and those it left to the pipeline (older than the car's Now, a newer
    /// one of the same key came first, the car unknown yet).
    pub logs_read: u64,
    pub logs_skipped: u64,
    /// Inputs' pieces of data left to the pipeline because the queue was full ([`ITEMS_KEPT`]).
    pub items_dropped: u64,
    /// Pieces of data whose work failed or panicked (the fast path goes on with the next).
    pub failed: u64,
    /// From a log's arrival to its Now on the live stream (ms): the last, and the most since the server started.
    pub last_log_ms: Option<u64>,
    pub max_log_ms: u64,
    /// From an API input's data handed over to its Now on the live stream (ms): the last.
    pub last_api_ms: Option<u64>,
}

/// The fast path's state ([`Inner::live`]).
#[derive(Default)]
pub(crate) struct Live {
    queue: Mutex<Queue>,
    /// Per car and input, when its newest data arrived as the fast path saw it (the pipeline's records note it
    /// later): the Now's `received_ms` and its inputs' times.
    arrived: Mutex<HashMap<(CarId, Input), u64>>,
    /// Logs read here, for the pipeline ([`Live::take_reading`]).
    readings: Mutex<VecDeque<(String, crate::ahead::Read)>>,
    stats: Mutex<LiveStats>,
    /// Per car, the drive or charge its newest values show going on ([`Live::activity`]).
    activity: Mutex<HashMap<CarId, Activity>>,
    /// Tests: the work of this many next pieces of data panics.
    pub(crate) panic_next: std::sync::atomic::AtomicU64,
    /// Tests: told just before the pipeline or a re-dating writes a car's Now or when its values were recorded
    /// outside the merge ([`Engine::now_written`]).
    pub(crate) now_write_hook: Mutex<Option<NowWriteHook>>,
}

/// [`Live::now_write_hook`].
pub type NowWriteHook = Arc<dyn Fn(&Engine, CarId) + Send + Sync>;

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

/// Whether the car drives by its gear, speed and charging: in D, R or N; with no gear known, moving (over 1 km/h)
/// while not charging. A car in P, or charging (plugged in) with no gear out of P, stands still whatever speed it
/// shows: a speed of a km/h or two then is an input's last reading carried with a new time, or noise.
pub(crate) fn drives(gear: Option<model::Gear>, speed_kmh: Option<f64>, charging: Option<bool>) -> bool {
    match gear {
        Some(model::Gear::D | model::Gear::R | model::Gear::N) => true,
        Some(model::Gear::P) => false,
        None => charging != Some(true) && speed_kmh.is_some_and(|v| v.abs() > 1.0),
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
    /// The reading of a log the fast path made, when it has one (taken: the pipeline uses it once).
    pub(crate) fn take_reading(&self, name: &str) -> Option<crate::ahead::Read> {
        let mut r = lock(&self.readings);
        let i = r.iter().position(|(n, _)| n == name)?;
        r.remove(i).map(|(_, read)| read)
    }

    fn keep_reading(&self, name: &str, read: crate::ahead::Read) {
        let mut r = lock(&self.readings);
        r.retain(|(n, _)| n != name);
        r.push_back((name.to_string(), read));
        while r.len() > READINGS_KEPT {
            r.pop_front();
        }
    }

    /// When the car's newest data arrived as the fast path saw it, of any input (`None`: none seen yet).
    pub(crate) fn arrived_ms(&self, car: CarId) -> Option<u64> {
        lock(&self.arrived).iter().filter(|((c, _), _)| *c == car).map(|(_, t)| *t).max()
    }

    /// When the car's newest data of `input` arrived as the fast path saw it.
    pub(crate) fn arrived_of(&self, car: CarId, input: Input) -> Option<u64> {
        lock(&self.arrived).get(&(car, input)).copied()
    }

    /// The drive or charge the car's newest values show going on (`None`: neither, or no values for two minutes
    /// before `at_ms`, the car's Now).
    pub(crate) fn activity(&self, car: CarId, at_ms: u64) -> Option<Activity> {
        lock(&self.activity).get(&car).filter(|a| a.last_ms.saturating_add(120_000) >= at_ms).cloned()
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
        let seen = a.as_ref().map_or(0, |a| a.last_ms);
        for s in samples.iter().filter(|s| s.t_ms > seen && s.t_ms.saturating_add(OLD_LOG_MS) >= at_ms) {
            let Some(doing) = doing_of(s, gear, charging) else {
                if let Some(a) = a.as_mut() {
                    a.start_odometer_km = a.start_odometer_km.or(s.odometer_km);
                }
                continue;
            };
            let doing = if s.t_ms >= at_ms { now_doing } else { doing };
            a = match (a, doing) {
                (Some(mut a), Some(d)) if a.doing == d && s.t_ms <= a.last_ms.saturating_add(120_000) => {
                    a.last_ms = s.t_ms;
                    a.start_odometer_km = a.start_odometer_km.or(s.odometer_km);
                    a.inputs.insert(input);
                    Some(a)
                }
                (_, Some(d)) => {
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
                (_, None) => None,
            };
        }
        if let Some(a) = a {
            m.insert(car, a);
        }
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
    let replaced = {
        let mut q = lock(&e.inner.live.queue);
        let newer = q.logs.get(key).is_none_or(|(n, _)| records::name_start_ms(n) <= records::name_start_ms(name));
        if !newer {
            return;
        }
        q.logs.insert(key.to_string(), (name.to_string(), arrived_ms)).is_some()
    };
    if replaced {
        lock(&e.inner.live.stats).logs_skipped += 1;
    } else {
        e.inner.outstanding.fetch_add(1, Ordering::SeqCst);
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

    /// How quickly new data reached the live stream.
    pub fn live_stats(&self) -> LiveStats {
        lock(&self.inner.live.stats).clone()
    }

    /// An API input's samples for the fast path (before they are stored, in the background).
    pub(crate) fn live_points(&self, input: Input, car: CarId, samples: &[Sample]) {
        if samples.is_empty() {
            return;
        }
        let from = samples.len().saturating_sub(API_SAMPLES);
        self.live_push(Item::Points { input, car, samples: samples[from..].to_vec() });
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
        let dropped = {
            let mut q = lock(&self.inner.live.queue);
            q.items.push_back(item);
            let over = q.items.len().saturating_sub(ITEMS_KEPT);
            q.items.drain(..over);
            over as u64
        };
        if dropped > 0 {
            self.inner.outstanding.fetch_sub(dropped, Ordering::SeqCst);
            lock(&self.inner.live.stats).items_dropped += dropped;
        }
        self.live_drain();
    }

    /// Starts the thread that drains the fast path's queue, unless one runs. It goes when the queue is empty.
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
        let n = q.logs.len() + q.items.len();
        q.logs.clear();
        q.items.clear();
        self.inner.outstanding.fetch_sub(n as u64, Ordering::SeqCst);
    }

    /// A log's newest values into the car's Now and the Now on the live stream.
    fn live_log(&self, key: &str, name: &str, arrived_ms: u64) -> Result<()> {
        let db = &self.inner.db;
        let skip = || lock(&self.inner.live.stats).logs_skipped += 1;
        // (a new key's car is made by the pipeline: it has the claim)
        let Some(car) = db.car_for_key(key)? else {
            skip();
            return Ok(());
        };
        let Some(c) = db.car(car)? else { return Ok(()) };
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
        let stored = self.read_stored(name)?;
        let Some((bytes, side)) = &stored else { return Ok(()) };
        let profile = c.profile().dbc_name().to_string();
        let gps = self.gps_layout(car)?;
        let decoded =
            timeline::read_log_with(bytes, side, dbc::Profile::from_name(&profile), self.inner.opts.sample, gps);
        lock(&self.inner.live.stats).logs_read += 1;
        let usable = match &decoded {
            Ok(r) => !crate::pipeline::other_vin(&c, r.vin.as_ref()) && !r.samples.is_empty(),
            Err(_) => false,
        };
        if usable && let Ok(r) = &decoded {
            self.note_now_live(car, &r.samples, Input::Smo)?;
            self.inner.live.note_arrived(car, Input::Smo, arrived_ms);
            self.live_send(car);
            let took = crate::now_ms().saturating_sub(arrived_ms);
            let mut s = lock(&self.inner.live.stats);
            s.last_log_ms = Some(took);
            s.max_log_ms = s.max_log_ms.max(took);
        }
        self.inner
            .live
            .keep_reading(name, crate::ahead::Read { stored: Ok(stored), profile, gps, decoded: Some(decoded) });
        Ok(())
    }

    fn live_item(&self, item: Item) -> Result<()> {
        let began = crate::now_ms();
        let car = match item {
            Item::Points { input, car, samples } => {
                if self.db().car(car)?.is_none() {
                    return Ok(());
                }
                let samples = crate::tesla_in::normalized(samples);
                if samples.is_empty() {
                    return Ok(());
                }
                self.note_now_live(car, &samples, input)?;
                self.inner.live.note_arrived(car, input, began);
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

    /// The car's Now on the live stream now, whatever rebuild runs (it counts as the throttle's last send).
    fn live_send(&self, car: CarId) {
        lock(&self.inner.live.stats).sent += 1;
        if self.inner.events.receiver_count() == 0 {
            return;
        }
        if let Some(n) = lock(&self.inner.now_sent).get_mut(&car) {
            n.last_ms = Some((self.inner.opts.clock)());
            n.held = false;
        }
        self.emit_now(car);
    }
}

/// Drains the fast path's queue: the newest log of each key first (a car's Now), then the inputs' values, in turn.
/// A piece of data whose work panics counts as failed and the next one goes on: the queue is never left marked as
/// drained by a thread that is gone.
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
            if let Some(key) = q.logs.keys().next().cloned() {
                q.logs.remove(&key).map(|(name, at)| (Some((key, name, at)), None))
            } else if let Some(item) = q.items.pop_front() {
                Some((None, Some(item)))
            } else {
                q.draining = false;
                None
            }
        };
        let Some((log, item)) = next else { return };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let p = &e.inner.live.panic_next;
            let n = p.load(Ordering::SeqCst);
            if n > 0 && p.compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                std::panic::resume_unwind(Box::new("a test's panic"));
            }
            match (log, item) {
                (Some((key, name, at)), _) => e.live_log(&key, &name, at),
                (None, Some(item)) => e.live_item(item),
                (None, None) => Ok(()),
            }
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
        e.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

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
        assert!(drives(None, Some(1.6), None));
        assert!(drives(None, Some(30.0), Some(false)));
        assert!(!drives(None, Some(0.5), None));
        assert!(!drives(None, None, None));
        // a second's doing the same way: charging, not driving
        let s = |gear, speed_kmh, charging| Sample { gear, speed_kmh, charging, ..Sample::default() };
        assert_eq!(doing_of(&s(Some(P), Some(1.6), Some(true)), None, None), Some(Some(Doing::Charging)));
        assert_eq!(doing_of(&s(None, Some(1.6), Some(true)), None, None), Some(Some(Doing::Charging)));
        assert_eq!(doing_of(&s(None, Some(1.6), None), None, None), Some(Some(Doing::Driving)));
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
        (dir, e, car)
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
        e.live_points(Input::TeslaApi, car, &[reading(t, 2.0)]);
        assert!(drained(&e), "the fast path stopped: {} pieces wait", e.inner.outstanding.load(Ordering::SeqCst));
        // the thread counts its last piece done before it finds the queue empty and lets go of it: a moment later
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while lock(&e.inner.live.queue).draining && std::time::Instant::now() < until {
            std::thread::yield_now();
        }
        assert!(!lock(&e.inner.live.queue).draining);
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
            for i in 0..n {
                e.live_points(Input::TeslaApi, car, &[reading(t + i * 1_000, i as f64)]);
            }
            assert!(lock(&e.inner.live.queue).items.len() <= ITEMS_KEPT);
            assert!(e.inner.outstanding.load(Ordering::SeqCst) <= ITEMS_KEPT as u64 + 1);
            assert!(e.live_stats().items_dropped >= 49, "{:?}", e.live_stats());
        }
        assert!(drained(&e));
        // the newest data is kept
        assert_eq!(now_at(&e, car), Some(t + (n - 1) * 1_000));
    }
}
