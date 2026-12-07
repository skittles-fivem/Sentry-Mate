//! The Overview's live feed: the cars whose Overview shows their live CAN stream ([`Engine::set_live_now_cars`]:
//! each car's own switch, kept by the web server), their Now with the stream's values over it
//! ([`crate::query::now::shown_view`]) sent to the live stream by a thread of its own. Memory only: the values are
//! shown, never stored.
//!
//! The thread (`engine-live-tick`) is a plain one, off the engine's runtime, holding the engine only while it works: it
//! wakes every [`TICK_MS`] (and at once when a car's stream starts or comes again), does nothing while nobody listens,
//! and for each car opted in sends its Now ([`crate::Event::Now`] with `shown_only`):
//!
//! - at once on the first frame after a gap (the car not shown live);
//! - then about every [`crate::Options::live_now_every_ms`] while new frames come, each car in its own slot of that
//!   time (its id spread over it), so the cars' Nows do not all go in the same tick;
//! - once more when no frame came for [`crate::Options::live_now_fresh_ms`] (`live.state` `stopped`: the stored values
//!   again), with no timer: the thread remembers which cars it sent as live;
//! - and once more, with no `live` part, when its live view is let go or the car leaves the cars opted in (switch off,
//!   stream off, sold), so a page open on it never keeps a stream it no longer shows.
//!
//! While nobody listens nothing is sent, but how each car's stream stands is remembered as if it were (a stale view
//! never sent as stopped), so a page that opens later, shown the live state by `/now`, still gets the Now without it.
//!
//! A Now that could not be worked out is tried again at the next tick (unless the car is gone).
//!
//! A tick that panics is let go (the next one starts afresh); the thread ends with the engine.

use crate::{Engine, Inner, lock};
use model::CarId;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Weak};

/// The thread wakes this often (ms).
pub const TICK_MS: u64 = 1_000;

/// How the Overview's live feed is doing (for `/system/health`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct LiveNowStats {
    /// The cars opted in.
    pub cars: usize,
    /// Nows sent with the live values over them, and those sent when a stream stopped.
    pub pushed: u64,
    pub stopped: u64,
    /// When the thread last ticked (ms since the epoch): far behind, it is stuck.
    pub tick_last_ms: Option<u64>,
    /// How long the last tick and the longest took (µs).
    pub tick_last_us: u64,
    pub tick_max_us: u64,
    /// Ticks that panicked, and Nows that could not be worked out.
    pub failed: u64,
}

/// What the thread last sent of a car.
#[derive(Debug, Clone, Copy)]
struct Pushed {
    /// When (the server's clock, ms), and the arrival of the newest frame then.
    at_ms: u64,
    arrived_ms: u64,
    /// Sent as live (else as stopped).
    live: bool,
}

/// The engine's part of the Overview's live feed ([`crate::Inner::live_tick`]).
#[derive(Default)]
pub(crate) struct LiveTick {
    /// The cars opted in.
    cars: Mutex<HashSet<CarId>>,
    pushed: Mutex<HashMap<CarId, Pushed>>,
    stats: Mutex<LiveNowStats>,
    /// The thread, once started (it wakes early when unparked).
    thread: Mutex<Option<std::thread::Thread>>,
    started: AtomicBool,
    /// Tests: called in a tick just before it reads a car's stream.
    #[cfg(test)]
    before_view: Mutex<Option<Box<dyn Fn() + std::marker::Send>>>,
}

/// A car's slot in the time between its Nows (ms): its id spread over `every_ms`.
fn offset(car: CarId, every_ms: u64) -> u64 {
    // (a multiplicative hash: neighbouring ids land far apart)
    (u64::from(car).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) % every_ms.max(1)
}

/// What a car's Now is sent as ([`due`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Send {
    /// With the live values over it.
    Live,
    /// As the stream stopped (`live.state` `stopped`).
    Stopped,
    /// With no `live` part: the car's live view was let go, or it left the cars opted in. Nothing of it is kept after.
    Clear,
}

/// Whether a car whose stream stands as given (`view`: the newest frame's arrival and age, none when its live view
/// was let go) gets a Now at `now`, and as what: at once on the first frame after a gap, then at the first tick in
/// each new slot of `every_ms` (the car's own, at least half that after the one before) while new frames came, once
/// when the stream stopped, and once more when its live view is let go.
fn due(
    car: CarId,
    view: Option<(u64, u64)>,
    last: Option<Pushed>,
    now: u64,
    every_ms: u64,
    fresh_ms: u64,
) -> Option<Send> {
    let fresh = view.filter(|(_, age)| *age <= fresh_ms);
    match (fresh, last) {
        (Some(_), None | Some(Pushed { live: false, .. })) => Some(Send::Live),
        (Some((arrived, _)), Some(p)) => {
            let every = every_ms.max(1);
            let off = offset(car, every);
            let slot = |t: u64| t.saturating_add(off) / every;
            let new_slot = slot(now) > slot(p.at_ms) && now.saturating_sub(p.at_ms) >= every / 2;
            (arrived > p.arrived_ms && new_slot).then_some(Send::Live)
        }
        (None, Some(Pushed { live: true, .. })) => Some(Send::Stopped),
        // (a live view held but stale, never sent: a page shows it as stopped, so it is remembered as such, and its
        // Now goes once more without live values when the view is let go or the car leaves the cars opted in)
        (None, None) if view.is_some() => Some(Send::Stopped),
        (None, Some(Pushed { live: false, .. })) if view.is_none() => Some(Send::Clear),
        (None, _) => None,
    }
}

impl Engine {
    /// The cars whose Overview shows their live stream, all of them (replacing the set before): set at the start
    /// and each time a car's switch changes. A car not in it has its Now shown as stored, as before. Starts the
    /// thread that sends their Nows the first time a car is in it.
    pub fn set_live_now_cars(&self, cars: impl IntoIterator<Item = CarId>) {
        let set: HashSet<CarId> = cars.into_iter().collect();
        let any = !set.is_empty();
        let n = set.len();
        *lock(&self.inner.live_tick.cars) = set;
        lock(&self.inner.live_tick.stats).cars = n;
        if any {
            self.live_tick_start();
        }
        self.live_tick_wake();
    }

    /// Whether the car's Overview shows its live stream ([`Engine::set_live_now_cars`]).
    pub fn live_now_on(&self, car: CarId) -> bool {
        lock(&self.inner.live_tick.cars).contains(&car)
    }

    /// The cars whose Overview shows their live stream.
    pub fn live_now_cars(&self) -> Vec<CarId> {
        let mut v: Vec<CarId> = lock(&self.inner.live_tick.cars).iter().copied().collect();
        v.sort_unstable();
        v
    }

    /// The car's stored Now's notes: when each value was recorded, and which API input sent it (tests: that the live
    /// stream never reaches them).
    #[doc(hidden)]
    pub fn now_notes_for_tests(
        &self,
        car: CarId,
    ) -> (std::collections::BTreeMap<String, u64>, std::collections::BTreeMap<String, model::Input>) {
        let db = &self.inner.db;
        (crate::records::now_at(db, car).unwrap_or_default(), crate::records::now_from(db, car).unwrap_or_default())
    }

    /// How the Overview's live feed is doing.
    pub fn live_now_stats(&self) -> LiveNowStats {
        lock(&self.inner.live_tick.stats).clone()
    }

    /// Wakes the thread now (a car's stream started or came again: its first Now goes at once, not at the next tick).
    pub(crate) fn live_tick_wake(&self) {
        if let Some(t) = lock(&self.inner.live_tick.thread).as_ref() {
            t.unpark();
        }
    }

    fn live_tick_start(&self) {
        let t = &self.inner.live_tick;
        if t.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = std::sync::Arc::downgrade(&self.inner);
        match std::thread::Builder::new().name("engine-live-tick".into()).spawn(move || run(&weak)) {
            Ok(h) => *lock(&t.thread) = Some(h.thread().clone()),
            Err(err) => {
                // (no thread: the Overview gets the live values with each stored Now, and a later set tries again)
                tracing::warn!("the Overview's live feed: no thread: {err}");
                t.started.store(false, Ordering::SeqCst);
            }
        }
    }

    /// One tick at `now` (the server's clock, ms): each car opted in whose Now is due sent, and each car sent with
    /// live values that is no longer opted in sent once without them. While nobody listens nothing is sent, but how
    /// each car's stream stands is remembered all the same (as if sent), so a page that opens later and is shown the
    /// live state by `/now` is sent the Now without it when the car leaves or its live view is let go.
    pub(crate) fn live_tick_once(&self, now: u64) {
        let t = &self.inner.live_tick;
        let cars = self.live_now_cars();
        let listening = self.listeners() > 0;
        // (the cars remembered that left the cars opted in: nobody listening, nothing to take back)
        let left: Vec<CarId> = {
            let mut p = lock(&t.pushed);
            if !listening {
                p.retain(|car, _| cars.contains(car));
            }
            p.keys().filter(|car| !cars.contains(car)).copied().collect()
        };
        for car in left {
            self.live_tick_send(car, Send::Clear, now, 0);
        }
        let (every, fresh) = (self.inner.opts.live_now_every_ms, self.inner.opts.live_now_fresh_ms);
        for car in cars {
            #[cfg(test)]
            if let Some(f) = lock(&t.before_view).as_ref() {
                f();
            }
            let view = self.live_can_now(car).map(|v| (v.arrived_ms, v.age_ms));
            // (who listens read after the car's stream, not once at the tick's start: a page that listened before a
            // frame this read sees gets the Now it brings, never remembered as sent to nobody, which held the stream's
            // first Now back until the car's next slot, seconds later)
            let listening = self.listeners() > 0;
            let last = lock(&t.pushed).get(&car).copied();
            let Some(send) = due(car, view, last, now, every, fresh) else { continue };
            let arrived = view.map_or(0, |(a, _)| a);
            if listening {
                self.live_tick_send(car, send, now, arrived);
            } else {
                self.live_tick_remember(car, send, now, arrived);
            }
        }
    }

    /// Remembers that the car's Now went as `send` (or, nobody listening, would have).
    fn live_tick_remember(&self, car: CarId, send: Send, now: u64, arrived_ms: u64) {
        let mut p = lock(&self.inner.live_tick.pushed);
        match send {
            Send::Clear => p.remove(&car),
            Send::Live | Send::Stopped => p.insert(car, Pushed { at_ms: now, arrived_ms, live: send == Send::Live }),
        };
    }

    /// Sends the car's Overview Now as `send`, and remembers it once sent. One that could not be worked out is
    /// tried again at the next tick, as nothing was remembered of it (a car gone is let go).
    fn live_tick_send(&self, car: CarId, send: Send, now: u64, arrived_ms: u64) {
        let t = &self.inner.live_tick;
        match crate::query::now::shown_view_tick(self, car) {
            Ok(n) => {
                self.emit(crate::Event::Now {
                    car,
                    now: std::sync::Arc::new(n),
                    shown_only: true,
                    again: false,
                    seq: 0,
                });
                self.live_tick_remember(car, send, now, arrived_ms);
                let mut st = lock(&t.stats);
                match send {
                    Send::Live => st.pushed += 1,
                    Send::Stopped => st.stopped += 1,
                    Send::Clear => {}
                }
            }
            Err(err) => {
                tracing::debug!("the Overview's live feed: car {car}'s Now: {err}");
                lock(&t.stats).failed += 1;
                if self.inner.db.car(car).ok().flatten().is_none() {
                    lock(&t.pushed).remove(&car);
                }
            }
        }
    }
}

/// The thread's loop: holds the engine only while a tick works, so it never keeps it alive.
fn run(weak: &Weak<Inner>) {
    loop {
        {
            let Some(inner) = weak.upgrade() else { return };
            let e = Engine { inner, view_zone: None };
            let began = std::time::Instant::now();
            let now = crate::now_ms();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| e.live_tick_once(now)));
            let took = began.elapsed().as_micros() as u64;
            let mut st = lock(&e.inner.live_tick.stats);
            st.tick_last_ms = Some(now);
            st.tick_last_us = took;
            st.tick_max_us = st.tick_max_us.max(took);
            if r.is_err() {
                st.failed += 1;
                drop(st);
                tracing::warn!("the Overview's live feed: a tick panicked");
            }
        }
        std::thread::park_timeout(std::time::Duration::from_millis(TICK_MS));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod overview_tests {
    use crate::live_can::LiveCanNow;
    use crate::query::now::{LiveMode, NowView, V, now_view, shown_over, with_live_as};
    use model::{Input, Origin, Sample, SourceOrder};

    const T: u64 = 1_800_000_000_000;

    fn stored() -> (tempfile::TempDir, NowView) {
        let (dir, e, car) = crate::live_can::tests::kit();
        let n = now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
        (dir, n)
    }

    fn live(sample: Sample, age_ms: u64) -> LiveCanNow {
        LiveCanNow {
            seen: crate::query::now::live_seen(&sample),
            sample,
            arrived_ms: T + 500,
            age_ms,
            frames: 10,
            gear_held: None,
            charging_held: None,
            time_to_full_since_ms: None,
            doing_since_ms: None,
        }
    }

    fn moving(kph: f64) -> Sample {
        Sample { t_ms: T, speed_kmh: Some(kph), battery_temp_c: Some(25.0), ..Sample::default() }
    }

    fn api_first() -> SourceOrder {
        serde_json::from_str(r#"["tesla_api","smo","teslafi_api","teslamate_local"]"#).unwrap()
    }

    #[test]
    fn the_overview_shows_the_live_values_while_a_frame_came_in_the_fresh_window() {
        let (_d, base) = stored();
        let mut n = base.clone();
        shown_over(&mut n, &live(moving(50.0), 10_000), None, T + 10_500, SourceOrder::default(), 10_000, 5_000);
        let speed = n.speed_kph.unwrap();
        assert_eq!((speed.value, speed.at_ms, speed.origin), (50.0, T, Origin::SmoLive));
        let l = n.live.clone().unwrap();
        assert_eq!((l.state, l.last_frame_ms, l.arrived_ms, l.age_s, l.every_s), ("live", T, T + 500, 10, 5));
        assert_eq!(n.inputs[0].input.kind, "smo_live");
        // a millisecond past it: the stored Now's own values, and the stream said to have stopped
        let mut n = base.clone();
        shown_over(&mut n, &live(moving(50.0), 10_001), None, T + 10_501, SourceOrder::default(), 10_000, 5_000);
        assert_eq!(n.speed_kph, base.speed_kph);
        assert_eq!(n.inputs, base.inputs);
        assert_eq!(n.live.unwrap().state, "stopped");
    }

    #[test]
    fn the_overview_ranks_the_live_values_as_the_stored_now_ranks_its_inputs() {
        let (_d, base) = stored();
        let with_api = |api_at: u64| {
            let mut n = base.clone();
            n.speed_kph = Some(V { value: 80.0, at_ms: api_at, origin: Origin::TeslaApi });
            n
        };
        let shown = |mut n: NowView, order| {
            with_live_as(&mut n, &live(moving(50.0), 1_000), None, T + 1_000, LiveMode::Overview(order));
            n.speed_kph.unwrap().value
        };
        // by default (SMO first) the stream's speed holds against an API value up to a minute newer, not past it
        assert_eq!(shown(with_api(T + 60_000), SourceOrder::default()), 50.0);
        assert_eq!(shown(with_api(T + 60_001), SourceOrder::default()), 80.0);
        // with the Tesla API ranked above SMO its newer value wins
        assert_eq!(shown(with_api(T + 1), api_first()), 80.0);
        assert_eq!(shown(with_api(T - 60_001), api_first()), 50.0);
        // the deck as before: the stream's unless the Now's is newer
        let mut n = with_api(T + 1);
        with_live_as(&mut n, &live(moving(50.0), 1_000), None, T + 1_000, LiveMode::Deck);
        assert_eq!(n.speed_kph.unwrap().value, 80.0);
        // the battery %: the screen's figure on the stream holds ten minutes against a newer API one
        let mut n = base.clone();
        n.soc_pct = Some(V { value: 70.0, at_ms: T + 300_000, origin: Origin::TeslaApi });
        let s = Sample { t_ms: T, soc: Some(71.0), ..Sample::default() };
        with_live_as(&mut n, &live(s, 1_000), None, T + 1_000, LiveMode::Overview(SourceOrder::default()));
        assert_eq!(n.soc_pct.unwrap().value, 71.0);
        assert_eq!(Origin::TeslaApi.input(), Some(Input::TeslaApi));
    }

    #[test]
    fn a_value_the_stream_stopped_giving_falls_back_on_the_overview_and_is_none_on_the_deck() {
        let (_d, base) = stored();
        let mut stored_temp = base.clone();
        stored_temp.battery_c = Some(V { value: 21.0, at_ms: T - 90_000, origin: Origin::Smo });
        // the stream carried the battery's temperature, and no longer gives it
        let mut view = live(Sample { t_ms: T, speed_kmh: Some(10.0), ..Sample::default() }, 1_000);
        view.seen |= crate::query::now::live_seen(&moving(0.0));
        let mut over = stored_temp.clone();
        with_live_as(&mut over, &view, None, T + 1_000, LiveMode::Overview(SourceOrder::default()));
        assert_eq!(over.battery_c, stored_temp.battery_c, "the stored value, with its own source and age");
        assert_eq!(over.speed_kph.unwrap().origin, Origin::SmoLive);
        let mut deck = stored_temp.clone();
        with_live_as(&mut deck, &view, None, T + 1_000, LiveMode::Deck);
        assert_eq!(deck.battery_c, None);
        let speed = deck.speed_kph.unwrap();
        assert_eq!((speed.value, speed.origin), (10.0, Origin::Smo), "the deck's values stay SMO's");
        assert!(deck.inputs.iter().all(|i| i.input.kind != "smo_live"));
    }

    #[test]
    fn a_live_only_car_is_not_stale_and_its_delay_stays_the_stored_datas() {
        let (_d, mut n) = stored();
        assert!(n.stale, "nothing stored arrived");
        n.delay_s = Some(75.0);
        let received = n.received_ms;
        shown_over(&mut n, &live(moving(30.0), 2_000), None, T + 2_500, SourceOrder::default(), 10_000, 5_000);
        assert!(!n.stale);
        assert_eq!((n.delay_s, n.received_ms), (Some(75.0), received));
        assert_eq!(n.at_ms, Some(T));
    }
}

#[cfg(test)]
mod due_tests {
    use super::*;

    const EVERY: u64 = 5_000;
    const FRESH: u64 = 10_000;

    fn pushed(at_ms: u64, arrived_ms: u64, live: bool) -> Option<Pushed> {
        Some(Pushed { at_ms, arrived_ms, live })
    }

    #[test]
    fn the_first_frame_after_a_gap_goes_at_once_then_each_slot_once_then_stopped_once() {
        let car = 7;
        let t0 = 1_000_000_000;
        assert_eq!(due(car, Some((t0, 0)), None, t0, EVERY, FRESH), Some(Send::Live));
        let stopped = pushed(t0 - 60_000, t0 - 60_000, false);
        assert_eq!(due(car, Some((t0, 0)), stopped, t0, EVERY, FRESH), Some(Send::Live));
        // ticks every second with new frames: one Now per slot, none twice in a slot
        let mut last = pushed(t0, t0, true);
        let mut at = Vec::new();
        for s in 1..=30 {
            let now = t0 + s * 1_000;
            if let Some(send) = due(car, Some((now, 0)), last, now, EVERY, FRESH) {
                assert_eq!(send, Send::Live);
                last = pushed(now, now, true);
                at.push(now);
            }
        }
        assert!((5..=6).contains(&at.len()), "{at:?}");
        assert!(at.windows(2).all(|w| w[1] - w[0] == EVERY), "{at:?}");
        assert!(at[0] - t0 >= EVERY / 2);
        // no new frame: nothing
        let p = last.unwrap();
        assert_eq!(due(car, Some((p.arrived_ms, 2_000)), last, p.at_ms + 2 * EVERY, EVERY, FRESH), None);
        // the stream stopped: once, then nothing
        let stop = Some(Send::Stopped);
        assert_eq!(due(car, Some((p.arrived_ms, FRESH + 1)), last, p.at_ms + FRESH + 1, EVERY, FRESH), stop);
        assert_eq!(due(car, None, last, p.at_ms + FRESH + 1, EVERY, FRESH), stop);
        let gone = pushed(p.at_ms + FRESH + 1, p.arrived_ms, false);
        assert_eq!(due(car, Some((p.arrived_ms, FRESH + 2_000)), gone, p.at_ms + FRESH + 2_000, EVERY, FRESH), None);
        assert_eq!(due(car, None, None, t0, EVERY, FRESH), None);
    }

    #[test]
    fn a_stopped_cars_now_goes_once_more_without_live_values_when_its_live_view_is_let_go() {
        let car = 7;
        let t0 = 1_000_000_000;
        let stopped = pushed(t0, t0 - FRESH - 1, false);
        // the live view still held (stopped): nothing; let go: once, as clear
        assert_eq!(due(car, Some((t0 - FRESH - 1, 60_000)), stopped, t0 + 60_000, EVERY, FRESH), None);
        assert_eq!(due(car, None, stopped, t0 + 600_000, EVERY, FRESH), Some(Send::Clear));
    }

    #[test]
    fn a_stale_live_view_never_sent_is_remembered_as_stopped() {
        let car = 7;
        let t0 = 1_000_000_000;
        assert_eq!(due(car, Some((t0, FRESH + 1)), None, t0 + FRESH + 1, EVERY, FRESH), Some(Send::Stopped));
        assert_eq!(due(car, None, None, t0, EVERY, FRESH), None);
    }

    #[test]
    fn the_cars_slots_are_spread_over_the_time_between_nows() {
        let offsets: Vec<u64> = (1..=256).map(|car| offset(car, EVERY)).collect();
        // (each second of the five gets some, none most)
        for s in 0..5 {
            let n = offsets.iter().filter(|o| **o / 1_000 == s).count();
            assert!((25..=80).contains(&n), "second {s}: {n} of 256");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod unheard_tests {
    use super::*;
    use std::sync::Arc;

    /// An engine whose live stream is fresh for `fresh_ms`, and a car (no tick thread: the test ticks).
    fn kit(fresh_ms: u64) -> (tempfile::TempDir, Engine, CarId) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let c = model::Car {
            id: 0,
            name: "Grey".into(),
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
        let car = db.create_car(c).unwrap().id;
        let opts = crate::Options { live_now_fresh_ms: fresh_ms, ..crate::Options::default() };
        let e = Engine::new(db, ingest::Store::new(data.join("can"), v), opts);
        (dir, e, car)
    }

    fn frame(t_ms: u64) -> logfmt::Frame {
        let raw = ((20.0f64 + 40.0) / 0.125) as u16;
        let mut data = [0u8; 64];
        data[..2].copy_from_slice(&[raw as u8, (raw >> 8) as u8 & 0x03]);
        logfmt::Frame { time_us: t_ms * 1000, bus: 0, id: 0x321, extended: false, len: 8, data }
    }

    /// The car's Nows sent so far: the live state each says ("none": no live part).
    fn nows(rx: &mut tokio::sync::broadcast::Receiver<crate::Event>) -> Vec<&'static str> {
        let mut v = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let crate::Event::Now { now, shown_only: true, .. } = ev {
                v.push(now.live.as_ref().map_or("none", |l| l.state));
            }
        }
        v
    }

    /// A stream that stopped while nobody listened, then a page that opens (`/now` shows it stopped): the car taken
    /// off its Overview's live stream has its Now sent once without live values, whether a tick came between or not.
    #[test]
    fn a_stream_that_stopped_unheard_has_its_now_sent_once_without_live_values_when_the_car_leaves() {
        for tick_between in [false, true] {
            let (_dir, e, car) = kit(50);
            *lock(&e.inner.live_tick.cars) = HashSet::from([car]);
            assert!(e.live_can_open(car).is_some());
            assert!(e.live_can_frames(car, &[frame(crate::now_ms())]));
            std::thread::sleep(std::time::Duration::from_millis(120));
            let t0 = crate::now_ms();
            e.live_tick_once(t0);
            // a page opens: its /now shows the stream stopped
            let shown = crate::query::now::shown_view(&e, car).unwrap();
            assert_eq!(shown.live.map(|l| l.state), Some("stopped"));
            let mut rx = e.subscribe();
            let mut got = Vec::new();
            if tick_between {
                e.live_tick_once(t0 + 1_000);
                got.extend(nows(&mut rx));
            }
            // the switch off (or stream off, or sold): once without live values, then nothing
            *lock(&e.inner.live_tick.cars) = HashSet::new();
            for s in 2..5 {
                e.live_tick_once(t0 + s * 1_000);
            }
            got.extend(nows(&mut rx));
            // (remembered as stopped while nobody listened: the page's /now said so, nothing more goes until it leaves)
            assert_eq!(got, ["none"], "a tick between: {tick_between}");
        }
    }

    /// A page that listens as a car's stream starts, while a tick is under way (begun before the page listened, it
    /// reads the car's stream after the first frame): the stream's first Now goes to it at once, not remembered as
    /// sent to nobody (it would then wait for the car's next slot, seconds later).
    #[test]
    fn a_page_that_listens_while_a_tick_runs_gets_the_streams_first_now_at_once() {
        let (_dir, e, car) = kit(10_000);
        *lock(&e.inner.live_tick.cars) = HashSet::from([car]);
        assert!(e.live_can_open(car).is_some());
        let rx = Arc::new(Mutex::new(None));
        let (page, rx2) = (e.clone(), rx.clone());
        *lock(&e.inner.live_tick.before_view) = Some(Box::new(move || {
            let mut rx = lock(&rx2);
            if rx.is_none() {
                *rx = Some(page.subscribe());
                assert!(page.live_can_frames(car, &[frame(crate::now_ms())]));
            }
        }));
        e.live_tick_once(crate::now_ms());
        // (the hook holds an engine: let go)
        *lock(&e.inner.live_tick.before_view) = None;
        let mut rx = lock(&rx).take().expect("the tick read no car's stream");
        assert_eq!(nows(&mut rx), ["live"]);
        assert_eq!(e.live_now_stats().pushed, 1);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod thread_tests {
    #[test]
    fn the_thread_never_keeps_the_engine_alive() {
        let (dir, e, car) = crate::live_can::tests::kit();
        e.set_live_now_cars([car]);
        let mut rx = e.subscribe();
        assert!(e.live_can_open(car).is_some());
        let t = crate::now_ms() * 1000;
        let raw = ((20.0f64 + 40.0) / 0.125) as u16;
        let mut data = [0u8; 64];
        data[..2].copy_from_slice(&[raw as u8, (raw >> 8) as u8 & 0x03]);
        let f = logfmt::Frame { time_us: t, bus: 0, id: 0x321, extended: false, len: 8, data };
        assert!(e.live_can_frames(car, &[f]));
        // (the thread works: the first Now goes at once; given long, as a busy machine's debug tick may take)
        let began = std::time::Instant::now();
        loop {
            if let Ok(crate::Event::Now { shown_only: true, .. }) = rx.try_recv() {
                break;
            }
            assert!(began.elapsed().as_millis() < 20_000, "no Now from the thread");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let weak = std::sync::Arc::downgrade(&e.inner);
        drop(e);
        // gone as soon as the engine is (at most the tick under way holds it; a thread that kept it would keep it for
        // good, however long it is given)
        let began = std::time::Instant::now();
        while weak.strong_count() > 0 {
            assert!(began.elapsed().as_millis() < 10_000, "the thread holds the engine");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        drop(dir);
    }
}
