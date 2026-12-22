//! The Overview's live feed: the cars whose Overview shows their live CAN stream ([`Engine::set_live_now_cars`]:
//! each car's own switch, kept by the web server), their Now with the stream's values over it
//! ([`crate::query::now::shown_view`]) sent to the live stream by a thread of its own. Memory only: the values are
//! shown, never stored.
//!
//! The thread (`engine-live-tick`) is a plain one, off the engine's runtime, holding the engine only while it works.
//! It wakes as a car opted in sends frames ([`crate::Engine::live_can_frames`] wakes it; at most every
//! [`MIN_GAP_MS`]), when a car's next Now is due, and at least every [`TICK_MS`]; it does nothing while nobody
//! listens, and for each car opted in sends its Now ([`crate::Event::Now`] with `shown_only`), as the Stream Deck's
//! live stream does its answers:
//!
//! - at once on the first frame after a gap (the car not shown live);
//! - then as frames change the values, at most every [`crate::Options::live_now_every_ms`] (250 ms: four a second).
//!   Frames that come between two Nows are not sent each: the next Now carries the newest values (coalesced), so a
//!   car whose bridge sends a hundred frames a second costs four Nows a second at most, whoever and however many
//!   watch it (the Now is worked out once per car, and each page gets only what changed). Frames that change no value
//!   (only the values' times: a parked car, whose bridge sends each message again every second) send nothing until
//!   [`LIVE_REFRESH_MS`] after the last Now: then one, so the page's values' times and "Live" stay current. Between
//!   two such refreshes a Now keeps the times last sent of the values that did not change
//!   ([`crate::query::now::hold_live_times`]), so each page is sent the values that changed, not every value the
//!   stream carries (each is stamped with the newest frame's time);
//! - once more when no frame came for [`crate::Options::live_now_fresh_ms`] (`live.state` `stopped`: the stored values
//!   again, each with its own input and age), at that time (not at the next tick): the bridge dropped, the mobile data
//!   stalled, the stream was turned off ([`crate::Engine::live_can_close`]);
//! - and once more, with no `live` part, when its live view is let go or the car leaves the cars opted in (switch off,
//!   stream off, sold), so a page open on it never keeps a stream it no longer shows.
//!
//! A car whose stream sends while its switch is off (not sold) has its Now sent with `live.state` `hidden` (the
//! frames' times only, none of its values: [`crate::query::now::hidden_over`]) at once on its first frame after a gap,
//! again every [`hidden_every`] while frames come (so a page keeps saying the stream runs but is not shown, under the
//! fresh window), and once more without it when no frame came for the fresh window or its view is let go.
//!
//! The car's stored Now, under the live values, is read at most every [`BASE_MS`] for these Nows, and again at once
//! after each stored Now sent ([`Engine::live_tick_forget`]: a log, an API reading), so a newer value of another input
//! is ranked against the stream's at the next Now (newest wins, as on the Stream Deck); only the stream's values are
//! worked out again for each. A Now worked out while a stored Now was sent is worked out again over it, never sent
//! after it with the older values under it.
//!
//! While nobody listens nothing is sent, but how each car's stream stands is remembered as if it were (a stale view
//! never sent as stopped), so a page that opens later, shown the live state by `/now`, still gets the Now without it.
//!
//! A Now that could not be worked out is tried again a [`TICK_MS`] later (unless the car is gone).
//!
//! A tick that panics is let go (the next one starts afresh); the thread ends with the engine.

use crate::query::now::{ChargeHistory, NowView};
use crate::{Engine, Inner, lock};
use model::CarId;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// The thread wakes at least this often (ms).
pub const TICK_MS: u64 = 1_000;
/// Ticks woken by frames go at most this often (ms): a car's frames come in batches many times a second.
pub const MIN_GAP_MS: u64 = 20;
/// The car's stored Now under the live values is read again after this (ms), or after a stored Now is sent.
pub const BASE_MS: u64 = 1_000;
/// A car whose frames come but change none of its values (only their times: every value the stream carries is
/// stamped with its newest frame's) has its Now sent again this long after the last (ms): a page keeps its values'
/// times and the stream's arrival (its "Live" pill, under the fresh window) current, at a half of the four a second.
pub const LIVE_REFRESH_MS: u64 = 2_000;
/// Times a Now is worked out again when a stored Now was sent while it was worked out (its base older than it).
const RACE_TRIES: usize = 3;

/// How often a car whose stream sends while its switch is off has its `hidden` Now sent again (ms): a third of the
/// fresh window, so a page's "not shown here" never runs out while frames still come.
pub fn hidden_every(fresh_ms: u64) -> u64 {
    (fresh_ms / 3).max(1)
}

/// What the tick last did of a car whose stream sends while its switch is off.
#[derive(Debug, Clone, Copy)]
struct Hidden {
    /// When (the server's clock, ms).
    at_ms: u64,
    /// Its Now went as `hidden` (else the car is sold: nothing shown, looked at again after [`hidden_every`]).
    shown: bool,
}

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
    /// When its Now was last worked out to be sent (the server's clock, ms): sent, or not, as none of its values
    /// changed ([`values_key`]); the next is worked out a gap after.
    looked_ms: u64,
    /// What its values were then, without their times ([`values_key`]; 0: not known, as not worked out).
    values: u64,
}

/// What a Now's values are, without their times (each value's `at_ms`, the inputs' and the stream's arrival times and
/// ages): the same while a page would show the same values. Hashed, so only this is kept of each car's Now.
fn values_key(n: &crate::query::now::NowView) -> u64 {
    use std::hash::{Hash, Hasher};
    fn strip(v: &mut serde_json::Value) {
        const TIMES: [&str; 6] = ["at_ms", "last_ms", "received_ms", "arrived_ms", "age_s", "last_frame_ms"];
        match v {
            serde_json::Value::Object(m) => {
                m.retain(|k, _| !TIMES.contains(&k.as_str()));
                m.values_mut().for_each(strip);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let Ok(mut v) = serde_json::to_value(n) else { return 0 };
    strip(&mut v);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.to_string().hash(&mut h);
    h.finish().max(1)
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
    /// Each car's stored Now as the tick last read it ([`BASE_MS`]).
    bases: Mutex<HashMap<CarId, Base>>,
    /// When each car's Now last could not be worked out (the server's clock, ms): tried again [`TICK_MS`] after, not at
    /// each batch of its frames.
    failed: Mutex<HashMap<CarId, u64>>,
    /// Each car's last Now sent with the live values over it, and when its values' times were last made current
    /// ([`crate::query::now::hold_live_times`]): between two refreshes a page is sent only the values that changed.
    sent: Mutex<HashMap<CarId, (Arc<NowView>, u64)>>,
    /// The cars whose stream sends while their switch is off, as the tick last sent them ([`hidden_every`]).
    hidden: Mutex<HashMap<CarId, Hidden>>,
    /// Tests: called in a tick just before it reads a car's stream.
    #[cfg(test)]
    before_view: Mutex<Option<Box<dyn Fn() + std::marker::Send>>>,
    /// Tests: called as a Now to send was worked out, before it is checked against the stored Nows sent since.
    #[cfg(test)]
    before_send: Mutex<Option<Box<dyn Fn() + std::marker::Send>>>,
}

/// A car's stored Now as the tick last read it, for the Nows of the live values over it.
#[derive(Default)]
struct Base {
    /// Counts the car's stored Nows sent since ([`Engine::live_tick_forget`]): a read begun before one is not kept.
    stored_nows: u64,
    kept: Option<Kept>,
}

struct Kept {
    /// When it was read (the server's clock, ms).
    at_ms: u64,
    view: NowView,
    /// The charge's history, once a Now needed it (the car charges).
    history: Option<Arc<ChargeHistory>>,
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
/// was let go) gets a Now at `now`, and as what: at once on the first frame after a gap, then while new frames came
/// at most every `every_ms` (the frames between coalesced: the Now carries the newest; worked out then, and sent if its
/// values changed or [`LIVE_REFRESH_MS`] passed: [`Engine::live_tick_send`]), once when the stream stopped,
/// and once more when its live view is let go.
fn due(view: Option<(u64, u64)>, last: Option<Pushed>, now: u64, every_ms: u64, fresh_ms: u64) -> Option<Send> {
    let fresh = view.filter(|(_, age)| *age <= fresh_ms);
    match (fresh, last) {
        (Some(_), None | Some(Pushed { live: false, .. })) => Some(Send::Live),
        (Some((arrived, _)), Some(p)) => {
            (arrived > p.arrived_ms && now >= p.looked_ms.saturating_add(every_ms)).then_some(Send::Live)
        }
        // (its live view let go while live, the stream turned off: once, with no live part)
        (None, Some(Pushed { live: true, .. })) if view.is_none() => Some(Send::Clear),
        (None, Some(Pushed { live: true, .. })) => Some(Send::Stopped),
        // (a live view held but stale, never sent: a page shows it as stopped, so it is remembered as such, and its
        // Now goes once more without live values when the view is let go or the car leaves the cars opted in)
        (None, None) if view.is_some() => Some(Send::Stopped),
        (None, Some(Pushed { live: false, .. })) if view.is_none() => Some(Send::Clear),
        (None, _) => None,
    }
}

/// When (the server's clock, ms) a car sent as live is next due by itself ([`due`]): newer frames than its last Now
/// at the end of the gap after it, and in any case the stream's stop, once its newest frame is older than
/// `fresh_ms`. None while it is not sent as live (its first frame wakes the thread: [`Engine::live_can_frames`]).
fn next_due(view: Option<(u64, u64)>, last: Option<Pushed>, every_ms: u64, fresh_ms: u64) -> Option<u64> {
    let (arrived, age) = view?;
    let p = last.filter(|p| p.live)?;
    if age > fresh_ms {
        return None;
    }
    let stop = arrived.saturating_add(fresh_ms).saturating_add(1);
    Some(if arrived > p.arrived_ms { p.looked_ms.saturating_add(every_ms).min(stop) } else { stop })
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
    /// live state by `/now` is sent the Now without it when the car leaves or its live view is let go. Answers when
    /// the next car is due by itself ([`next_due`]; none: at the next frame or tick).
    pub(crate) fn live_tick_once(&self, now: u64) -> Option<u64> {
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
        // (one whose Now could not be worked out: tried again a tick after, as the cars opted in, not at each batch of
        // another car's frames)
        let retry_at = |car: &CarId| lock(&t.failed).get(car).map(|f| f.saturating_add(TICK_MS)).filter(|r| *r > now);
        let mut next: Option<u64> = None;
        let mut left_sent = Vec::new();
        for car in left {
            if let Some(retry) = retry_at(&car) {
                next = Some(next.map_or(retry, |n| n.min(retry)));
                continue;
            }
            self.live_tick_send(car, Send::Clear, now, 0);
            left_sent.push(car);
        }
        // (the cars whose stream sends while their switch is off: `hidden`, kept current while frames come)
        let on: HashSet<CarId> = cars.iter().copied().collect();
        if let Some(d) = self.live_tick_hidden(now, &on, &left_sent) {
            next = Some(next.map_or(d, |n| n.min(d)));
        }
        // (the stored Nows read of cars no longer opted in let go; the failures of those still to be sent kept)
        lock(&t.bases).retain(|car, _| cars.contains(car));
        lock(&t.sent).retain(|car, _| cars.contains(car));
        let pushed: HashSet<CarId> = lock(&t.pushed).keys().copied().collect();
        lock(&t.failed).retain(|car, _| cars.contains(car) || pushed.contains(car));
        let (every, fresh) = (self.inner.opts.live_now_every_ms, self.inner.opts.live_now_fresh_ms);
        for car in cars {
            #[cfg(test)]
            if let Some(f) = lock(&t.before_view).as_ref() {
                f();
            }
            let view = self.live_can_arrival(car);
            // (who listens read after the car's stream, not once at the tick's start: a page that listened before a
            // frame this read sees gets the Now it brings, never remembered as sent to nobody, which held the stream's
            // first Now back until the car's next slot)
            let listening = self.listeners() > 0;
            let last = lock(&t.pushed).get(&car).copied();
            // (a Now that could not be worked out: tried again a tick after, not at each batch of the car's frames)
            if let Some(retry) = retry_at(&car) {
                next = Some(next.map_or(retry, |n| n.min(retry)));
                continue;
            }
            if let Some(send) = due(view, last, now, every, fresh) {
                let arrived = view.map_or(0, |(a, _)| a);
                if listening {
                    self.live_tick_send(car, send, now, arrived);
                } else {
                    self.live_tick_remember(car, send, now, arrived, 0);
                }
            }
            let last = lock(&t.pushed).get(&car).copied();
            if let Some(d) = next_due(view, last, every, fresh) {
                next = Some(next.map_or(d, |n| n.min(d)));
            }
        }
        next
    }

    /// Whether the car (its switch off) is not yet known to the tick as streaming: its frames then wake the tick.
    pub(crate) fn live_tick_hidden_new(&self, car: CarId) -> bool {
        !lock(&self.inner.live_tick.hidden).contains_key(&car)
    }

    /// Wakes the tick for a car whose stream starts while its switch is off (its thread started if need be).
    pub(crate) fn live_tick_hidden_wake(&self) {
        self.live_tick_start();
        self.live_tick_wake();
    }

    /// The tick's part for the cars whose stream sends while their switch is off (`on`: the cars opted in; `left`:
    /// those just sent without their live values, whose Now went already): each not sold has its Now sent as
    /// `hidden` on its first frame after a gap, then every [`hidden_every`] while frames come, and once more (with no
    /// `live` part) when no frame came for the fresh window or its view is let go. While nobody listens nothing is
    /// sent, but each is remembered as if it were. Answers when the next is due by itself.
    fn live_tick_hidden(&self, now: u64, on: &HashSet<CarId>, left: &[CarId]) -> Option<u64> {
        let t = &self.inner.live_tick;
        let fresh = self.inner.opts.live_now_fresh_ms;
        let every = hidden_every(fresh);
        let known: HashMap<CarId, Hidden> = lock(&t.hidden).clone();
        let mut cands: HashSet<CarId> = self.live_can_cars().into_iter().collect();
        cands.extend(known.keys().copied());
        // (one that left the cars opted in whose Now is still to go, tried again: that Now goes first, as `hidden`)
        let pending: HashSet<CarId> = lock(&t.pushed).keys().copied().collect();
        cands.retain(|car| !on.contains(car) && !pending.contains(car));
        let listening = self.listeners() > 0;
        let send = |car: CarId| {
            if listening {
                self.live_tick_send(car, Send::Clear, now, 0);
            }
        };
        let mut keep: HashMap<CarId, Hidden> = HashMap::new();
        let mut next: Option<u64> = None;
        let mut due_at = |d: u64| next = Some(next.map_or(d, |n: u64| n.min(d)));
        for car in cands {
            let arrived = self.live_can_arrival(car).filter(|(_, age)| *age <= fresh).map(|(a, _)| a);
            let last = known.get(&car).copied();
            let Some(arrived) = arrived else {
                // (no frame for the fresh window, or its view let go: once without the `hidden` part)
                if last.is_some_and(|h| h.shown) && !left.contains(&car) {
                    send(car);
                }
                continue;
            };
            let h = match last {
                Some(h) if now < h.at_ms.saturating_add(every) => h,
                // (its Now just went, as it left the cars opted in: `hidden` already)
                _ if left.contains(&car) => Hidden { at_ms: now, shown: true },
                _ => {
                    let shown = !crate::query::fleet::is_sold(self, car);
                    if shown || last.is_some_and(|h| h.shown) {
                        send(car);
                    }
                    Hidden { at_ms: now, shown }
                }
            };
            keep.insert(car, h);
            due_at(h.at_ms.saturating_add(every));
            if h.shown {
                due_at(arrived.saturating_add(fresh).saturating_add(1));
            }
        }
        *lock(&t.hidden) = keep;
        next
    }

    /// A stored Now of the car was sent ([`Engine::emit`]): the tick reads the stored Now again for its next Now of
    /// the live values, so a value another input sent since is ranked against the stream's at once.
    pub(crate) fn live_tick_forget(&self, car: CarId) {
        if let Some(b) = lock(&self.inner.live_tick.bases).get_mut(&car) {
            b.stored_nows += 1;
            b.kept = None;
        }
        // (the stored Now went with its values' times current: the next live Now's are too)
        lock(&self.inner.live_tick.sent).remove(&car);
        // (a stored Now read before the live Now last sent can go after it, with the stream's older values or none: the
        // page shows what came last, so the next live Now is sent, as soon as due, never held back as the same values)
        let live = match lock(&self.inner.live_tick.pushed).get_mut(&car) {
            Some(p) if p.live => {
                p.values = 0;
                p.arrived_ms = 0;
                true
            }
            _ => false,
        };
        if live {
            self.live_tick_wake();
        }
    }

    /// The car's Now as the Overview shows it ([`crate::query::now::shown_view`]), with the stored Now under it read
    /// at most every [`BASE_MS`] ([`Engine::live_tick_forget`]): the same Now as `shown_view`'s at a time it gave the
    /// stored values. Its reads of the car's store wait as the tick's do ([`crate::live::Maker::Tick`]); what such a
    /// read gave from before (long work holds the store) is used once, never kept.
    fn live_tick_view(&self, car: CarId) -> crate::query::QResult<(NowView, u64)> {
        use crate::live::{Maker, live_reads_as};
        let t = &self.inner.live_tick;
        let now = crate::now_ms();
        let (stored_nows, kept) = {
            let mut b = lock(&t.bases);
            let b = b.entry(car).or_default();
            let kept = b.kept.as_ref().filter(|k| now.saturating_sub(k.at_ms) < BASE_MS && k.at_ms <= now);
            (b.stored_nows, kept.map(|k| (k.view.clone(), k.history.clone())))
        };
        let (mut n, mut history) = match kept {
            Some(k) => k,
            None => {
                let (r, behind) = live_reads_as(Maker::Tick, || {
                    crate::query::now::now_view(self, car, crate::query::vehicle::BuildRead::Kept)
                });
                let n = r?;
                if !behind {
                    let mut b = lock(&t.bases);
                    let b = b.entry(car).or_default();
                    if b.stored_nows == stored_nows {
                        b.kept = Some(Kept { at_ms: now, view: n.clone(), history: None });
                    }
                }
                (n, None)
            }
        };
        if !self.live_now_on(car) {
            // (taken off while it still streams: `hidden`, with none of its values, as `/now` says it)
            crate::query::now::hidden_over(self, car, &mut n);
            return Ok((n, stored_nows));
        }
        let Some(view) = self.live_can_now(car) else {
            crate::query::now::kept_live_over(self, car, &mut n, now);
            return Ok((n, stored_nows));
        };
        let o = &self.inner.opts;
        // (the charge's history only while the car charges: its figures are worked out again from the live values)
        let fresh = view.age_ms <= o.live_now_fresh_ms;
        let charging = view.sample.charging.or(view.charging_held) == Some(true) || n.state == "charging";
        history = history.filter(|_| fresh && charging);
        if fresh && charging && history.is_none() {
            let (r, behind) = live_reads_as(Maker::Tick, || crate::query::now::charge_history(self, car, &n, now));
            let h = Arc::new(r?);
            if !behind {
                let mut b = lock(&t.bases);
                if let Some(b) = b.get_mut(&car).filter(|b| b.stored_nows == stored_nows)
                    && let Some(k) = b.kept.as_mut()
                {
                    k.history = Some(h.clone());
                }
            }
            history = Some(h);
        }
        crate::query::now::shown_over(&mut n, &view, history.as_deref(), now, o.live_now_fresh_ms, o.live_now_every_ms);
        Ok((n, stored_nows))
    }

    /// Remembers that the car's Now went as `send` (or, nobody listening, would have; `values`: 0, not worked out).
    fn live_tick_remember(&self, car: CarId, send: Send, now: u64, arrived_ms: u64, values: u64) {
        let mut p = lock(&self.inner.live_tick.pushed);
        match send {
            Send::Clear => p.remove(&car),
            Send::Live | Send::Stopped => {
                let live = send == Send::Live;
                p.insert(car, Pushed { at_ms: now, arrived_ms, live, looked_ms: now, values })
            }
        };
    }

    /// Sends the car's Overview Now as `send`, and remembers it once sent. One that could not be worked out is
    /// tried again a [`TICK_MS`] later, as nothing was remembered of it (a car gone is let go).
    ///
    /// As the Stream Deck's live stream does: a Now of newer frames whose values are those of the car's last one sent
    /// live (only their times moved) is not sent, only looked at ([`Pushed::looked_ms`]), until [`LIVE_REFRESH_MS`]
    /// after that one.
    ///
    /// Sent with the newest stored Now under it: one sent while it was worked out (a log, an API reading, under way
    /// on another thread) has it worked out again over it, and the check and the send are made under one lock with
    /// the count of stored Nows ([`Engine::live_tick_forget`] waits for it), so the live Now never goes after a newer
    /// stored Now with the older values under it.
    fn live_tick_send(&self, car: CarId, send: Send, now: u64, arrived_ms: u64) {
        let t = &self.inner.live_tick;
        for _ in 0..RACE_TRIES {
            let (mut n, stored_nows) = match self.live_tick_view(car) {
                Ok(v) => v,
                Err(err) => {
                    tracing::debug!("the Overview's live feed: car {car}'s Now: {err}");
                    lock(&t.stats).failed += 1;
                    lock(&t.failed).insert(car, now);
                    if self.inner.db.car(car).ok().flatten().is_none() {
                        lock(&t.pushed).remove(&car);
                        lock(&t.bases).remove(&car);
                    }
                    return;
                }
            };
            #[cfg(test)]
            if let Some(f) = lock(&t.before_send).as_ref() {
                f();
            }
            let values = if send == Send::Live { values_key(&n) } else { 0 };
            if send == Send::Live
                && let Some(p) = lock(&t.pushed).get_mut(&car)
                && p.live
                && p.values == values
                && now < p.at_ms.saturating_add(LIVE_REFRESH_MS)
            {
                // (the same values, only newer times: looked at, not sent)
                p.looked_ms = now;
                lock(&t.failed).remove(&car);
                return;
            }
            // (between two refreshes the values that did not change keep the times last sent: each page is sent only
            // those that changed)
            let restamped = match lock(&t.sent).get(&car) {
                Some((before, at)) if send == Send::Live && now < at.saturating_add(LIVE_REFRESH_MS) => {
                    crate::query::now::hold_live_times(&mut n, before);
                    *at
                }
                _ => now,
            };
            let n = Arc::new(n);
            {
                let b = lock(&t.bases);
                if b.get(&car).map_or(0, |b| b.stored_nows) != stored_nows {
                    // (a stored Now went while this was worked out: again, over it)
                    continue;
                }
                self.emit(crate::Event::Now { car, now: n.clone(), shown_only: true, again: false, seq: 0 });
                // (under the same lock: a stored Now sent after it lets it go, [`Engine::live_tick_forget`])
                match send {
                    Send::Live => lock(&t.sent).insert(car, (n, restamped)),
                    Send::Stopped | Send::Clear => lock(&t.sent).remove(&car),
                };
            }
            self.live_tick_remember(car, send, now, arrived_ms, values);
            lock(&t.failed).remove(&car);
            let mut st = lock(&t.stats);
            match send {
                Send::Live => st.pushed += 1,
                Send::Stopped => st.stopped += 1,
                Send::Clear => {}
            }
            return;
        }
        // (stored Nows went each time: they carry the live values themselves, so this one is not needed; the next due
        // goes as it comes)
        tracing::debug!("the Overview's live feed: car {car}'s Now: stored Nows came each time it was worked out");
    }
}

/// The thread's loop: holds the engine only while a tick works, so it never keeps it alive. Sleeps until the next
/// car is due by itself, at most [`TICK_MS`]; woken sooner by frames, it ticks at most every [`MIN_GAP_MS`].
fn run(weak: &Weak<Inner>) {
    use std::time::{Duration, Instant};
    loop {
        let began = Instant::now();
        let next = {
            let Some(inner) = weak.upgrade() else { return };
            let e = Engine { inner, view_zone: None };
            let now = crate::now_ms();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| e.live_tick_once(now)));
            let took = began.elapsed().as_micros() as u64;
            let mut st = lock(&e.inner.live_tick.stats);
            st.tick_last_ms = Some(now);
            st.tick_last_us = took;
            st.tick_max_us = st.tick_max_us.max(took);
            match r {
                Ok(next) => next,
                Err(_) => {
                    st.failed += 1;
                    drop(st);
                    tracing::warn!("the Overview's live feed: a tick panicked");
                    None
                }
            }
        };
        let wait = next.map_or(TICK_MS, |d| d.saturating_sub(crate::now_ms()).min(TICK_MS));
        std::thread::park_timeout(Duration::from_millis(wait));
        // (frames wake it as they come, a batch at a time: the ticks they bring go at most every MIN_GAP_MS)
        let gap = Duration::from_millis(MIN_GAP_MS);
        if let Some(rest) = gap.checked_sub(began.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod overview_tests {
    use crate::live_can::LiveCanNow;
    use crate::query::now::{LiveMode, NowView, V, now_view, shown_over, with_live_as};
    use model::{Input, Origin, Sample};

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
            doing_odometer_km: None,
            lv: Default::default(),
        }
    }

    fn moving(kph: f64) -> Sample {
        Sample { t_ms: T, speed_kmh: Some(kph), battery_temp_c: Some(25.0), ..Sample::default() }
    }

    #[test]
    fn the_overview_shows_the_live_values_while_a_frame_came_in_the_fresh_window() {
        let (_d, base) = stored();
        let mut n = base.clone();
        shown_over(&mut n, &live(moving(50.0), 10_000), None, T + 10_500, 10_000, 5_000);
        let speed = n.speed_kph.unwrap();
        assert_eq!((speed.value, speed.at_ms, speed.origin), (50.0, T, Origin::SmoLive));
        let l = n.live.clone().unwrap();
        assert_eq!((l.state, l.last_frame_ms, l.arrived_ms, l.age_s, l.every_s), ("live", T, T + 500, 10, 5));
        assert_eq!(n.inputs[0].input.kind, "smo_live");
        // a millisecond past it: the stored Now's own values, and the stream said to have stopped
        let mut n = base.clone();
        shown_over(&mut n, &live(moving(50.0), 10_001), None, T + 10_501, 10_000, 5_000);
        assert_eq!(n.speed_kph, base.speed_kph);
        assert_eq!(n.inputs, base.inputs);
        assert_eq!(n.live.unwrap().state, "stopped");
    }

    /// Newest wins, as on the Stream Deck, whatever the car's order of inputs: the fast values (speed, power, the
    /// battery %) too, which the stored Now ranks by the order between its inputs.
    #[test]
    fn the_overview_ranks_the_live_values_newest_wins_as_the_deck() {
        let (_d, base) = stored();
        let with_api = |api_at: u64| {
            let mut n = base.clone();
            n.speed_kph = Some(V { value: 80.0, at_ms: api_at, origin: Origin::TeslaApi });
            n.power_kw = Some(V { value: 9.0, at_ms: api_at, origin: Origin::TeslaApi });
            n
        };
        let mut drive = moving(50.0);
        drive.battery_power_kw = Some(20.0);
        let shown = |mut n: NowView, mode| {
            with_live_as(&mut n, &live(drive.clone(), 1_000), None, T + 1_000, mode);
            (n.speed_kph.unwrap().value, n.power_kw.unwrap().value, n.speed_kph.unwrap().origin)
        };
        for (mode, smo) in [(LiveMode::Overview, Origin::SmoLive), (LiveMode::Deck, Origin::Smo)] {
            // an API value a millisecond newer than the stream's newest frame wins; as old or older, the stream's
            assert_eq!(shown(with_api(T + 1), mode), (80.0, 9.0, Origin::TeslaApi), "{mode:?}");
            assert_eq!(shown(with_api(T), mode), (50.0, 20.0, smo), "{mode:?}");
            assert_eq!(shown(with_api(T - 30_000), mode), (50.0, 20.0, smo), "{mode:?}");
        }
        // the battery %: the newer wins, the stream's or the API's
        for (api_at, want) in [(T + 300_000, 70.0), (T - 1, 71.0)] {
            let mut n = base.clone();
            n.soc_pct = Some(V { value: 70.0, at_ms: api_at, origin: Origin::TeslaApi });
            let s = Sample { t_ms: T, soc: Some(71.0), ..Sample::default() };
            with_live_as(&mut n, &live(s, 1_000), None, T + 1_000, LiveMode::Overview);
            assert_eq!(n.soc_pct.unwrap().value, want, "API at {api_at}");
        }
        assert_eq!(Origin::TeslaApi.input(), Some(Input::TeslaApi));
    }

    /// Between two refreshes a live Now keeps the times last sent of the stream's values that did not change, so a
    /// page is sent only those that did (a `{ value, at_ms }` pair goes whole when its time alone moved).
    #[test]
    fn a_live_value_that_did_not_change_keeps_the_time_last_sent() {
        let (_d, base) = stored();
        let s = |t_ms: u64, kph: f64| Sample { t_ms, speed_kmh: Some(kph), battery_temp_c: Some(25.0), ..moving(0.0) };
        let mut before = base.clone();
        shown_over(&mut before, &live(s(T, 50.0), 1_000), None, T + 1_000, 10_000, 250);
        let mut n = base.clone();
        let mut view = live(s(T + 250, 52.0), 1_000);
        view.arrived_ms = T + 750;
        shown_over(&mut n, &view, None, T + 1_250, 10_000, 250);
        // (a stored value, not the stream's: never touched)
        n.outside_c = Some(V { value: 9.0, at_ms: T + 250, origin: Origin::TeslaApi });
        before.outside_c = Some(V { value: 9.0, at_ms: T, origin: Origin::TeslaApi });
        crate::query::now::hold_live_times(&mut n, &before);
        let speed = n.speed_kph.unwrap();
        assert_eq!((speed.value, speed.at_ms), (52.0, T + 250), "changed: its new time");
        assert_eq!(n.battery_c, before.battery_c, "unchanged: the time last sent, so the same pair");
        assert_eq!(n.outside_c.unwrap().at_ms, T + 250);
        assert_eq!(n.at_ms, Some(T + 250), "the Now's newest time stays current");
        // a value newer in `before` than in `n` (never): left as it is
        let mut older = n.clone();
        let mut ahead = before.clone();
        ahead.battery_c.as_mut().unwrap().at_ms = T + 10_000;
        crate::query::now::hold_live_times(&mut older, &ahead);
        assert_eq!(older.battery_c, n.battery_c);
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
        with_live_as(&mut over, &view, None, T + 1_000, LiveMode::Overview);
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
        shown_over(&mut n, &live(moving(30.0), 2_000), None, T + 2_500, 10_000, 5_000);
        assert!(!n.stale);
        assert_eq!((n.delay_s, n.received_ms), (Some(75.0), received));
        assert_eq!(n.at_ms, Some(T));
    }
}

#[cfg(test)]
mod due_tests {
    use super::*;

    const EVERY: u64 = 250;
    const FRESH: u64 = 10_000;

    fn pushed(at_ms: u64, arrived_ms: u64, live: bool) -> Option<Pushed> {
        Some(Pushed { at_ms, arrived_ms, live, looked_ms: at_ms, values: 0 })
    }

    /// Frames every 20 ms, ticks at each (as frames wake the thread): the first Now at once, then one every 250 ms
    /// carrying the newest frame (the ones between coalesced), never two closer, and when the frames stop, once as
    /// stopped at the end of the fresh window, which the thread is told to wake for.
    #[test]
    fn the_first_frame_goes_at_once_then_the_newest_every_gap_then_stopped_once() {
        let t0 = 1_000_000_000;
        assert_eq!(due(Some((t0, 0)), None, t0, EVERY, FRESH), Some(Send::Live));
        let stopped = pushed(t0 - 60_000, t0 - 60_000, false);
        assert_eq!(due(Some((t0, 0)), stopped, t0, EVERY, FRESH), Some(Send::Live));
        let mut last = pushed(t0, t0, true);
        let mut at = Vec::new();
        for s in 1..=150 {
            let now = t0 + s * 20;
            if let Some(send) = due(Some((now, 0)), last, now, EVERY, FRESH) {
                assert_eq!(send, Send::Live);
                last = pushed(now, now, true);
                at.push(now);
            }
            // (the thread sleeps no longer than the car's next Now)
            let next = next_due(Some((now, 0)), last, EVERY, FRESH).unwrap();
            let p = last.unwrap();
            assert_eq!(next, if p.at_ms == now { now + FRESH + 1 } else { p.at_ms + EVERY }, "at {now}");
        }
        // 3 s of frames: 12 Nows after the first, each 260 ms after the one before (the first tick past the gap)
        assert!((11..=12).contains(&at.len()), "{at:?}");
        assert!(at.windows(2).all(|w| (EVERY..EVERY + 20).contains(&(w[1] - w[0]))), "{at:?}");
        // no new frame: nothing, and the thread wakes for the stop
        let p = last.unwrap();
        assert_eq!(due(Some((p.arrived_ms, 2_000)), last, p.at_ms + 2_000, EVERY, FRESH), None);
        assert_eq!(next_due(Some((p.arrived_ms, 2_000)), last, EVERY, FRESH), Some(p.arrived_ms + FRESH + 1));
        // the stream stopped: once, then nothing
        let stop = Some(Send::Stopped);
        assert_eq!(due(Some((p.arrived_ms, FRESH + 1)), last, p.at_ms + FRESH + 1, EVERY, FRESH), stop);
        // (its live view let go while live, the stream turned off: once, with no live part)
        assert_eq!(due(None, last, p.at_ms + FRESH + 1, EVERY, FRESH), Some(Send::Clear));
        let gone = pushed(p.at_ms + FRESH + 1, p.arrived_ms, false);
        assert_eq!(due(Some((p.arrived_ms, FRESH + 2_000)), gone, p.at_ms + FRESH + 2_000, EVERY, FRESH), None);
        assert_eq!(next_due(Some((p.arrived_ms, FRESH + 2_000)), gone, EVERY, FRESH), None);
        assert_eq!(due(None, None, t0, EVERY, FRESH), None);
        // frames again: at once
        let back = p.at_ms + 60_000;
        assert_eq!(due(Some((back, 0)), gone, back, EVERY, FRESH), Some(Send::Live));
    }

    #[test]
    fn a_stopped_cars_now_goes_once_more_without_live_values_when_its_live_view_is_let_go() {
        let t0 = 1_000_000_000;
        let stopped = pushed(t0, t0 - FRESH - 1, false);
        // the live view still held (stopped): nothing; let go: once, as clear
        assert_eq!(due(Some((t0 - FRESH - 1, 60_000)), stopped, t0 + 60_000, EVERY, FRESH), None);
        assert_eq!(due(None, stopped, t0 + 600_000, EVERY, FRESH), Some(Send::Clear));
    }

    #[test]
    fn a_stale_live_view_never_sent_is_remembered_as_stopped() {
        let t0 = 1_000_000_000;
        assert_eq!(due(Some((t0, FRESH + 1)), None, t0 + FRESH + 1, EVERY, FRESH), Some(Send::Stopped));
        assert_eq!(due(None, None, t0, EVERY, FRESH), None);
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
        frame_c(t_ms, 20.0)
    }

    /// A frame of the battery inlet's coolant at `c` °C.
    fn frame_c(t_ms: u64, c: f64) -> logfmt::Frame {
        let raw = ((c + 40.0) / 0.125) as u16;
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

    /// The tick's Nows read the stored Now under the live values once per [`BASE_MS`], not at each Now; a stored Now
    /// sent (a log, an API reading) has the next one read it again.
    /// What it gives is the Overview's Now as `/now` gives it.
    #[test]
    fn the_stored_now_under_the_live_values_is_read_again_after_a_stored_now_or_its_time() {
        let (_dir, e, car) = kit(10_000);
        *lock(&e.inner.live_tick.cars) = HashSet::from([car]);
        assert!(e.live_can_open(car).is_some());
        assert!(e.live_can_frames(car, &[frame(crate::now_ms())]));
        let kept_at =
            |e: &Engine| lock(&e.inner.live_tick.bases).get(&car).and_then(|b| b.kept.as_ref().map(|k| k.at_ms));
        let without_ages = |mut n: crate::query::now::NowView| {
            if let Some(l) = n.live.as_mut() {
                l.age_s = 0;
            }
            n
        };
        let ticked = e.live_tick_view(car).unwrap().0;
        assert_eq!(ticked.live.as_ref().map(|l| l.state), Some("live"));
        assert_eq!(without_ages(ticked), without_ages(crate::query::now::shown_view(&e, car).unwrap()));
        let first = kept_at(&e).expect("the stored Now kept");
        e.live_tick_view(car).unwrap();
        assert_eq!(kept_at(&e), Some(first), "read once, not at each Now");
        // a Now of the live values alone keeps it; a stored Now sent lets it go
        let stored = Arc::new(crate::query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap());
        e.emit(crate::Event::Now { car, now: stored.clone(), shown_only: true, again: false, seq: 0 });
        assert_eq!(kept_at(&e), Some(first));
        e.emit(crate::Event::Now { car, now: stored.clone(), shown_only: false, again: false, seq: 0 });
        assert_eq!(kept_at(&e), None);
        e.live_tick_view(car).unwrap();
        assert!(kept_at(&e).is_some());
        // its time past: read again
        lock(&e.inner.live_tick.bases).get_mut(&car).unwrap().kept.as_mut().unwrap().at_ms -= BASE_MS;
        let old = kept_at(&e);
        e.live_tick_view(car).unwrap();
        assert!(kept_at(&e) > old, "{:?} after {old:?}", kept_at(&e));
        // a car no longer opted in: its stored Now let go at the next tick
        *lock(&e.inner.live_tick.cars) = HashSet::new();
        e.live_tick_once(crate::now_ms());
        assert!(!lock(&e.inner.live_tick.bases).contains_key(&car));
    }

    /// A car whose stream sends while its switch is off: its Now goes as `hidden` on its first frame, again every
    /// [`hidden_every`] while frames come (a page's "not shown here" never runs out while the stream sends, with the
    /// push stream open), and once without it when the stream stops; none of its values ever go. A sold car's: never.
    #[test]
    fn a_stream_sending_with_its_switch_off_is_sent_as_hidden_while_it_sends_then_once_without() {
        let fresh = 300;
        let every = hidden_every(fresh);
        let (_dir, e, car) = kit(fresh);
        // (no tick thread: the test ticks)
        e.inner.live_tick.started.store(true, Ordering::SeqCst);
        assert!(e.live_can_open(car).is_some());
        let mut rx = e.subscribe();
        assert!(e.live_tick_hidden_new(car));
        assert!(e.live_can_frames(car, &[frame_c(crate::now_ms(), 37.5)]));
        let t0 = crate::now_ms();
        e.live_tick_once(t0);
        assert_eq!(nows(&mut rx), ["hidden"]);
        assert!(!e.live_tick_hidden_new(car), "its next frames do not wake the tick each");
        assert!(e.live_can_frames(car, &[frame_c(crate::now_ms(), 37.5)]));
        e.live_tick_once(t0 + every - 1);
        assert_eq!(nows(&mut rx), Vec::<&str>::new());
        assert!(e.live_can_frames(car, &[frame_c(crate::now_ms(), 37.5)]));
        e.live_tick_once(t0 + every);
        assert_eq!(nows(&mut rx), ["hidden"]);
        // no value of the stream's in any of them
        let n = e.live_tick_view(car).unwrap().0;
        let text = serde_json::to_string(&n).unwrap();
        assert!(!text.contains("smo_live") && !text.contains("37.5"), "{text}");
        // the stream stops: once without it, then nothing
        std::thread::sleep(std::time::Duration::from_millis(fresh + 100));
        e.live_tick_once(t0 + 10 * every);
        e.live_tick_once(t0 + 20 * every);
        assert_eq!(nows(&mut rx), ["none"]);
        assert!(e.live_tick_hidden_new(car), "its next frame after the gap wakes the tick");
        // opted in: the opted-in Nows only
        *lock(&e.inner.live_tick.cars) = HashSet::from([car]);
        assert!(e.live_can_frames(car, &[frame_c(crate::now_ms(), 37.5)]));
        e.live_tick_once(t0 + 30 * every);
        assert_eq!(nows(&mut rx), ["live"]);
        // taken off while it sends: `hidden` once (not twice in the one tick), then as before
        *lock(&e.inner.live_tick.cars) = HashSet::new();
        e.live_tick_once(t0 + 31 * every);
        e.live_tick_once(t0 + 31 * every + 1);
        assert_eq!(nows(&mut rx), ["hidden"]);
        // a sold car's: never
        let version = crate::query::fleet::car(&e, car).unwrap().version;
        let sold = serde_json::json!({ "version": version, "sold": true }).as_object().unwrap().clone();
        crate::query::fleet::patch_car(&e, car, &sold).unwrap();
        for i in 0..4 {
            assert!(e.live_can_frames(car, &[frame_c(crate::now_ms(), 37.5)]));
            e.live_tick_once(t0 + (40 + 2 * i) * every);
        }
        assert_eq!(nows(&mut rx), ["none"], "once without it as it was sold, then nothing");
    }

    /// As the Stream Deck's live stream: newer frames that change no value (only the values' times) send nothing
    /// until [`LIVE_REFRESH_MS`] after the last Now, and a changed value goes at the next gap.
    #[test]
    fn frames_that_change_no_value_send_nothing_until_the_refresh_and_a_changed_one_goes_at_the_next_gap() {
        let (_dir, e, car) = kit(10_000);
        *lock(&e.inner.live_tick.cars) = HashSet::from([car]);
        assert!(e.live_can_open(car).is_some());
        let mut rx = e.subscribe();
        let every = e.inner.opts.live_now_every_ms;
        let frames = |c: f64| {
            std::thread::sleep(std::time::Duration::from_millis(3));
            assert!(e.live_can_frames(car, &[frame_c(crate::now_ms(), c)]));
        };
        let t0 = crate::now_ms();
        frames(20.0);
        e.live_tick_once(t0);
        assert_eq!(nows(&mut rx), ["live"]);
        // the same value, newer frames: looked at each gap, nothing sent
        let mut at = t0;
        for _ in 0..4 {
            frames(20.0);
            at += every;
            e.live_tick_once(at);
        }
        assert_eq!(nows(&mut rx), Vec::<&str>::new());
        assert_eq!(lock(&e.inner.live_tick.pushed)[&car].looked_ms, at);
        // a changed value: at the next gap, not before
        frames(21.0);
        e.live_tick_once(at + every - 1);
        assert_eq!(nows(&mut rx), Vec::<&str>::new());
        at += every;
        e.live_tick_once(at);
        assert_eq!(nows(&mut rx), ["live"]);
        // the same again: nothing, then one at the refresh
        frames(21.0);
        e.live_tick_once(at + every);
        assert_eq!(nows(&mut rx), Vec::<&str>::new());
        frames(21.0);
        e.live_tick_once(at + LIVE_REFRESH_MS);
        assert_eq!(nows(&mut rx), ["live"]);
        assert_eq!(e.live_now_stats().pushed, 3);
    }

    /// A stored Now (an API reading, a log) sent while the tick works out the car's live Now: the live Now is worked
    /// out again over it and goes after it, never with the older stored values under it after the newer ones.
    #[test]
    fn a_live_now_worked_out_while_a_stored_now_went_is_worked_out_again_and_goes_after_it() {
        let (_dir, e, car) = kit(10_000);
        *lock(&e.inner.live_tick.cars) = HashSet::from([car]);
        assert!(e.live_can_open(car).is_some());
        assert!(e.live_can_frames(car, &[frame(crate::now_ms())]));
        let mut rx = e.subscribe();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (page, c) = (e.clone(), calls.clone());
        *lock(&e.inner.live_tick.before_send) = Some(Box::new(move || {
            if c.fetch_add(1, Ordering::SeqCst) == 0 {
                let stored = crate::query::now::now_view(&page, car, crate::query::vehicle::BuildRead::Kept).unwrap();
                page.emit(crate::Event::Now { car, now: Arc::new(stored), shown_only: false, again: false, seq: 0 });
            }
        }));
        e.live_tick_once(crate::now_ms());
        // (the hook holds an engine: let go)
        *lock(&e.inner.live_tick.before_send) = None;
        assert_eq!(calls.load(Ordering::SeqCst), 2, "worked out again once");
        let mut got = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let crate::Event::Now { shown_only, seq, now, .. } = ev {
                got.push((shown_only, seq, now.live.as_ref().map(|l| l.state)));
            }
        }
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(!got[0].0 && got[1].0 && got[1].1 > got[0].1, "the live Now after the stored one: {got:?}");
        assert_eq!(got[1].2, Some("live"));
        assert_eq!(e.live_now_stats().pushed, 1);
    }

    /// A stored Now sent after the car's live Now (read before it, so with the stream's older values or none): the
    /// page shows what came last, so the next live Now goes at the next gap, not held back as the same values until
    /// [`LIVE_REFRESH_MS`].
    #[test]
    fn a_stored_now_sent_after_the_live_now_has_the_next_live_now_go_at_the_next_gap() {
        let (_dir, e, car) = kit(10_000);
        *lock(&e.inner.live_tick.cars) = HashSet::from([car]);
        assert!(e.live_can_open(car).is_some());
        let mut rx = e.subscribe();
        let every = e.inner.opts.live_now_every_ms;
        let frames = || {
            std::thread::sleep(std::time::Duration::from_millis(3));
            assert!(e.live_can_frames(car, &[frame_c(crate::now_ms(), 20.0)]));
        };
        let t0 = crate::now_ms();
        frames();
        e.live_tick_once(t0);
        assert_eq!(nows(&mut rx), ["live"]);
        // the stored Now (no live part) goes after it
        let stored = Arc::new(crate::query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap());
        e.emit(crate::Event::Now { car, now: stored, shown_only: false, again: false, seq: 0 });
        // the same values, newer frames: the live Now again at the next gap
        frames();
        e.live_tick_once(t0 + every);
        assert_eq!(nows(&mut rx), ["live"]);
        // and then held as before
        frames();
        e.live_tick_once(t0 + 2 * every);
        assert_eq!(nows(&mut rx), Vec::<&str>::new());
        assert_eq!(e.live_now_stats().pushed, 2);
    }
    /// A car that left the cars opted in (its switch off) while its Now could not be worked out is tried again a
    /// [`TICK_MS`] after, not at each tick another car's frames bring.
    #[test]
    fn a_car_that_left_whose_now_failed_is_tried_again_a_tick_after_not_at_each_tick() {
        let (_dir, e, car) = kit(10_000);
        *lock(&e.inner.live_tick.cars) = HashSet::from([car]);
        assert!(e.live_can_open(car).is_some());
        assert!(e.live_can_frames(car, &[frame(crate::now_ms())]));
        let mut rx = e.subscribe();
        let t0 = crate::now_ms();
        e.live_tick_once(t0);
        assert_eq!(nows(&mut rx), ["live"]);
        // it leaves as its Now fails (as a store that errors would)
        *lock(&e.inner.live_tick.cars) = HashSet::new();
        lock(&e.inner.live_tick.failed).insert(car, t0 + 10);
        for s in 1..40 {
            assert!(e.live_tick_once(t0 + 10 + s * MIN_GAP_MS).is_some_and(|d| d == t0 + 10 + TICK_MS));
        }
        assert_eq!(nows(&mut rx), Vec::<&str>::new());
        assert!(lock(&e.inner.live_tick.failed).contains_key(&car), "its failure kept while it is still to be sent");
        // a tick after: sent, without live values (`hidden`: its stream still sends), and let go
        e.live_tick_once(t0 + 10 + TICK_MS);
        assert_eq!(nows(&mut rx), ["hidden"]);
        assert!(!lock(&e.inner.live_tick.pushed).contains_key(&car));
        assert!(!lock(&e.inner.live_tick.failed).contains_key(&car));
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
