//! The Thermal page's readings pushed to the pages that show them: the `thermal` event of `/api/v1/events`
//! (docs/ui-api.md, "Events").
//!
//! A page says that it shows a car by reading `/cars/{car}/thermal?watch=1`, and again while it does: for
//! [`WATCH_FOR`] after it the event streams of its sign-in session get the car's changes. Kept in memory only. While
//! no such page has an event stream open nothing is worked out for a car: its task has ended.
//!
//! One state per watched car, behind a lock, with a number that only goes up (one counter for the server). A push and
//! a watching read take the same step under that lock ([`ThermalFeed::step`]): work the readings out, and where they
//! differ from the last state give them the next number and send what changed. So the read's answer is a state the
//! events go on from, and a page sees by the numbers when it missed one.
//!
//! What is sent: a changed value (or one that came, went, or is no longer the live stream's) as the frames bring it,
//! at most every [`GAP`], the newest values of what came between; the values' newer times alone only every
//! [`TIMES_EVERY`] while the stream is live. The stream's stop has no frame to say it: a timer does.

use crate::events::Event;
use crate::resources::now::failed;
use crate::{ApiResult, AppState, WeakAppState, ids};
use engine::Engine;
use engine::query::thermal::{ThermalStored, ThermalValue, ThermalView, thermal_stored};
use model::CarId;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::time::Instant;

/// How long a read with `watch=1` has a session's streams sent the car's changes (a page reads again every 12 s).
pub const WATCH_FOR: Duration = Duration::from_secs(30);
/// Two events of a car are at least this far apart (a read's own step aside).
pub const GAP: Duration = Duration::from_millis(250);
/// Newer times of unchanged values are sent this often while the stream is live.
pub const TIMES_EVERY: Duration = Duration::from_secs(5);
/// The car is looked at this often though no frame came (a log's newer values, its switch), and its stored readings are
/// read again after this.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// Frames come in batches many times a second: the readings are worked out at most this often.
const LOOK_GAP: Duration = Duration::from_millis(50);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

type Values = std::collections::BTreeMap<&'static str, Option<ThermalValue>>;

/// The last state of a watched car.
struct State {
    seq: u64,
    view: ThermalView,
}

#[derive(Default)]
struct CarFeed {
    last: Option<State>,
    /// Its stored readings, when they were read, and the number of that read.
    stored: Option<(Arc<ThermalStored>, Instant, u64)>,
    /// When the last event was sent, and when the last with every newer time.
    sent: Option<Instant>,
    times: Option<Instant>,
}

#[derive(Default)]
struct Watches {
    /// Until when each session watches a car.
    until: HashMap<(String, CarId), Instant>,
    /// The open event streams of each session.
    streams: HashMap<String, usize>,
    cars: HashMap<CarId, Arc<Mutex<CarFeed>>>,
    /// The cars whose task runs.
    running: HashSet<CarId>,
}

impl Watches {
    /// Whether a page watches the car and has an event stream to get its changes on.
    fn wanted(&self, car: CarId, now: Instant) -> bool {
        self.until.iter().any(|((s, c), until)| *c == car && *until > now && self.streams.contains_key(s))
    }

    /// Lets go what ran out: the watches, and the state of a car nobody watches.
    fn sweep(&mut self, now: Instant) {
        self.until.retain(|_, until| *until > now);
        let watched: HashSet<CarId> = self.until.keys().map(|(_, c)| *c).collect();
        self.cars.retain(|c, _| watched.contains(c) || self.running.contains(c));
    }
}

/// The watched cars' thermal readings ([`AppState`]'s `thermal`).
pub struct ThermalFeed {
    watches: Mutex<Watches>,
    seq: AtomicU64,
    /// Numbers the reads of stored readings, so an older one never takes a newer one's place.
    reads: AtomicU64,
    /// How often the readings were worked out to be pushed.
    looks: AtomicU64,
    watch_for: Duration,
}

/// Why the readings are worked out.
#[derive(Clone, Copy, PartialEq)]
enum Why {
    /// A watching page reads them: whatever differs is sent, so the answer is the newest state.
    Read,
    Push,
}

impl ThermalFeed {
    pub(crate) fn new(watch_for: Duration) -> ThermalFeed {
        ThermalFeed {
            watches: Mutex::default(),
            seq: AtomicU64::new(0),
            reads: AtomicU64::new(0),
            looks: AtomicU64::new(0),
            watch_for,
        }
    }

    /// How often the readings were worked out to be pushed since the server started: it stands still while nobody
    /// watches.
    pub fn looks(&self) -> u64 {
        self.looks.load(Ordering::Relaxed)
    }

    /// Whether the event streams of this session get the car's changes now.
    pub(crate) fn watching(&self, session: &str, car: CarId) -> bool {
        let now = Instant::now();
        lock(&self.watches).until.get(&(session.to_string(), car)).is_some_and(|until| *until > now)
    }

    fn feed(&self, car: CarId) -> Arc<Mutex<CarFeed>> {
        lock(&self.watches).cars.entry(car).or_default().clone()
    }

    /// The step of a push or a watching read (see the module's head): the state after it, and for a push how long
    /// until the next is due by itself.
    fn step(&self, app: &AppState, e: &Engine, car: CarId, why: Why) -> ApiResult<(u64, ThermalView, Duration)> {
        let feed = self.feed(car);
        let old = |f: &CarFeed| f.stored.as_ref().is_none_or(|(_, at, _)| at.elapsed() >= LOOK_EVERY);
        if why == Why::Read || old(&lock(&feed)) {
            // (read with the lock free: a store that other work holds keeps no read of the page waiting for a push)
            let no = self.reads.fetch_add(1, Ordering::SeqCst);
            let at = Instant::now();
            let stored = Arc::new(thermal_stored(e, car).map_err(failed)?);
            let mut f = lock(&feed);
            if f.stored.as_ref().is_none_or(|(_, _, n)| *n < no) {
                f.stored = Some((stored, at, no));
            }
        }
        let mut f = lock(&feed);
        let f = &mut *f;
        let stored = f.stored.as_ref().map(|(s, _, _)| s.clone()).unwrap_or_default();
        let now = Instant::now();
        let view = stored.view(e, car);
        // (the stream's stop, when no frame comes any more)
        let next = match view.live.age_ms.filter(|_| view.live.state != "stopped") {
            Some(age) => LOOK_EVERY
                .min(Duration::from_millis(e.options().live_now_fresh_ms.saturating_sub(age).saturating_add(1))),
            None => LOOK_EVERY,
        };
        let next = match f.times.filter(|_| view.live.state == "live") {
            Some(t) => next.min(TIMES_EVERY.saturating_sub(now.saturating_duration_since(t)).max(LOOK_GAP)),
            None => next,
        };
        let Some(last) = &f.last else {
            let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
            f.last = Some(State { seq, view: view.clone() });
            f.times = Some(now);
            return Ok((seq, view, next));
        };
        if why == Why::Push
            && let Some(left) = f.sent.and_then(|t| GAP.checked_sub(now.duration_since(t))).filter(|d| !d.is_zero())
        {
            return Ok((last.seq, view, left.min(next)));
        }
        let state_changed = last.view.live.state != view.live.state || last.view.live.asleep != view.live.asleep;
        let refresh =
            view.live.state == "live" && f.times.is_none_or(|t| now.saturating_duration_since(t) >= TIMES_EVERY);
        // (a read takes every newer time with it: its answer is the whole state)
        let all_times = why == Why::Read || refresh;
        let changed: Values = view
            .values
            .iter()
            .filter(|(name, v)| {
                let was = last.view.values.get(*name).and_then(Option::as_ref);
                if all_times { was != v.as_ref() } else { !same(was, v.as_ref()) }
            })
            .map(|(name, v)| (*name, v.clone()))
            .collect();
        let due = state_changed
            || !changed.is_empty()
            || (why == Why::Push && refresh)
            || (why == Why::Read && last.view.at_ms != view.at_ms);
        if !due {
            return Ok((last.seq, view, next));
        }
        let prev = last.seq;
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let data = json!({
            "car": ids::car(car),
            "seq": seq,
            "prev": prev,
            "at_ms": view.at_ms,
            "live": view.live,
            "values": changed,
        });
        // (what a page holds after the event: a value that did not change keeps the time last sent)
        let mut values = last.view.values.clone();
        values.extend(changed);
        f.last = Some(State { seq, view: ThermalView { values, ..view.clone() } });
        f.sent = Some(now);
        if all_times {
            f.times = Some(now);
        }
        // (under the car's lock: its events go out in the order of their numbers)
        app.events.publish(Event::Thermal { car, data: Arc::new(data) });
        Ok((seq, view, next))
    }
}

/// Whether a reading is the same to look at: its time alone is no change.
fn same(a: Option<&ThermalValue>, b: Option<&ThermalValue>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.value == b.value && a.live == b.live,
        (None, None) => true,
        _ => false,
    }
}

/// An event as it goes out: `sent_ms`, the server's clock then.
pub(crate) fn sent(data: &Value, sent_ms: u64) -> Value {
    let mut o = data.as_object().cloned().unwrap_or_else(Map::new);
    o.insert("sent_ms".into(), json!(sent_ms));
    Value::Object(o)
}

/// A page of `session` shows the car: its streams get the changes from now on, and the answer is the state they go on
/// from, with its number.
pub(crate) async fn watch(app: &AppState, session: &str, car: CarId) -> ApiResult<(u64, ThermalView)> {
    let e = app.service::<Engine>()?;
    {
        let now = Instant::now();
        let mut w = lock(&app.thermal.watches);
        w.sweep(now);
        w.until.insert((session.to_string(), car), now + app.thermal.watch_for);
        start(app, &mut w, car);
    }
    let (seq, view, _) = app.blocking_reads(move |app| app.thermal.step(app, &e, car, Why::Read)).await?;
    Ok((seq, view))
}

/// An open event stream of a session, counted until it is dropped.
pub(crate) struct StreamOpen(WeakAppState, String);

impl Drop for StreamOpen {
    fn drop(&mut self) {
        let Some(app) = self.0.upgrade() else { return };
        let mut w = lock(&app.thermal.watches);
        if let Some(n) = w.streams.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                w.streams.remove(&self.1);
            }
        }
    }
}

pub(crate) fn stream_opened(app: &AppState, session: &str) -> StreamOpen {
    let mut w = lock(&app.thermal.watches);
    *w.streams.entry(session.to_string()).or_default() += 1;
    let mine: Vec<CarId> = w.until.keys().filter(|(s, _)| s == session).map(|(_, c)| *c).collect();
    for car in mine {
        start(app, &mut w, car);
    }
    StreamOpen(app.downgrade(), session.to_string())
}

/// Starts the car's task if a page wants its changes and none runs.
fn start(app: &AppState, w: &mut Watches, car: CarId) {
    if w.running.contains(&car) || !w.wanted(car, Instant::now()) {
        return;
    }
    if let Ok(e) = app.service::<Engine>() {
        w.running.insert(car);
        tokio::spawn(run(app.downgrade(), car, e.live_can_subscribe()));
    }
}

/// A car's task, let go of when it ends, however it does.
struct Running(WeakAppState, CarId, bool);

impl Running {
    /// Whether the car's changes are still wanted; else the task is let go of, under one lock with the watches, so a
    /// page that begins to watch meanwhile starts the next.
    fn go_on(&mut self, app: &AppState) -> bool {
        let now = Instant::now();
        let mut w = lock(&app.thermal.watches);
        if w.wanted(self.1, now) {
            return true;
        }
        w.running.remove(&self.1);
        w.sweep(now);
        self.2 = true;
        false
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(app) = self.0.upgrade().filter(|_| !self.2) {
            lock(&app.thermal.watches).running.remove(&self.1);
        }
    }
}

/// Pushes a car's changes while a page wants them. (The state is held only while it works, so a server that stopped is
/// let go.)
async fn run(weak: WeakAppState, car: CarId, mut frames: Receiver<CarId>) {
    let mut running = Running(weak.clone(), car, false);
    let mut next = Instant::now() + LOOK_EVERY;
    let mut looked = Instant::now();
    loop {
        tokio::select! {
            r = frames.recv() => match r {
                Ok(c) if c != car => continue,
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            },
            () = tokio::time::sleep_until(next) => {}
        }
        let Some(gap) = weak.upgrade().map(|a| lock(&a.thermal.feed(car)).sent.map(|t| t + GAP)) else { return };
        tokio::time::sleep_until(gap.unwrap_or(looked).max(looked + LOOK_GAP)).await;
        // (what came meanwhile is in the readings worked out now)
        while matches!(frames.try_recv(), Ok(_) | Err(TryRecvError::Lagged(_))) {}
        let Some(app) = weak.upgrade() else { return };
        if !running.go_on(&app) {
            return;
        }
        looked = Instant::now();
        app.thermal.looks.fetch_add(1, Ordering::Relaxed);
        let step = app.blocking_reads(move |app| {
            let e = app.service::<Engine>()?;
            app.thermal.step(app, &e, car, Why::Push)
        });
        // (a store that could not be read: tried again a look later, as long as a page watches)
        next = looked + step.await.map_or(LOOK_EVERY, |(_, _, next)| next);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_car_is_wanted_while_a_watching_session_has_a_stream_open() {
        let now = Instant::now();
        let mut w = Watches::default();
        w.until.insert(("a".into(), 1), now + WATCH_FOR);
        w.cars.entry(1).or_default();
        assert!(!w.wanted(1, now), "no stream to send it on");
        w.streams.insert("b".into(), 1);
        assert!(!w.wanted(1, now), "another session's stream");
        w.streams.insert("a".into(), 1);
        assert!(w.wanted(1, now) && !w.wanted(2, now));
        assert!(!w.wanted(1, now + WATCH_FOR), "asked for too long ago");
        w.sweep(now);
        assert_eq!(w.cars.len(), 1);
        w.sweep(now + WATCH_FOR);
        assert!(w.until.is_empty() && w.cars.is_empty(), "nothing is kept of it");
    }
}
