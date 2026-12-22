//! The live stream, `GET /api/v1/events` (docs/ui-api.md, "Events"): server-sent events fed from one broadcast,
//! [`Events`], that the engine publishes into.
//!
//! - The stream starts with `retry: 3000`; every 15 s a comment line and a `ping` event (no `id:`) keep it open and
//!   tell the page it is alive; each event is `event:` its name, `id:` a counter of the stream, `data:` JSON. No
//!   replay for `Last-Event-ID`.
//! - **Filtered per account**: only cars the account sees (checked again whenever its car list changes);
//!   admin-only notices only to admins; preferences only to their own person.
//! - `now`: the engine sends each change as the whole object and the delta ([`Event::Now`]); a stream sends the
//!   whole one first for each car, then deltas, and the whole one again for a car given back to the account, or
//!   when the delta is against a Now the stream did not send. When the stream opens (right after `retry:`), the
//!   newest Now of each car the account sees goes whole ([`engine::Engine::latest_nows`]), through the same filter
//!   as the live ones, between the live events (never all of them before the first live one is read), then one
//!   `nows` event (`complete`: every car's Now was there to send): a page that reconnects has every car's values,
//!   and reads `/now` only for a car none came of. A stream that opens while the cars' stored Nows are still being
//!   read (a start) holds its `nows` back until every car's came, [`OPEN_WAITS_FOR_NOWS`] at most. The opening sends
//!   each car once: a car's live Now that comes after the car's opening one went, before the `nows` event, follows
//!   that event (the newest of them alone; a start's lanes and looks send a car's again within seconds). A car given
//!   back to the account (or a car list changed) gets its newest Now the same way.
//! - `thermal`: the changes of a car's thermal readings, only to the streams of a session whose page shows them now
//!   ([`crate::thermal_feed`]).
//! - When an admin changes an account's car list ([`Event::AccountCars`]), that account's streams get `fleet`
//!   `added` / `removed` per car (or one `list_changed` with `car: null` when more than 100 changed, or when the
//!   list was or becomes "every car"), then a `prefs` event.
//! - `job`, `health`, `connections`, `storage`, `feed`: live figures ([`crate::live`]), each sent when it changed and
//!   at most a few times a second; jobs, connections, storage and the feeds to admins only, a car's health to whoever sees it.
//! - `app_log`: a car's SMO app log got lines, or was deleted ([`crate::resources::app_logs`]): to the admins who
//!   see the car.
//! - `link`: readings of how good the SMO app's connection is came in ([`crate::resources::link`]): to whoever sees the
//!   car.
//! - `pi_log`: logs of a car's Sentry USB came in, or were deleted ([`crate::resources::pi_logs`]): to the
//!   admins who see the car.
//! - A stream ends when its session ends, or when the two-step rules limit its account to setting up two-step
//!   sign-in (checked at once on [`Event::SessionsEnded`] and [`Event::PolicyChanged`], and with every keep-alive),
//!   when the owner's list of reverse proxies changed (the same checks: it was judged at home or not by the old one,
//!   and the browser's next stream is judged by the new one),
//!   and when it falls [`LAG_LIMIT`] events behind (it would miss a delta): the browser reconnects and loads again.

use crate::ctx::Viewer;
use crate::error::ApiResult;
use crate::{AppState, Conn, ids};
use accounts::{AccountId, CarAccess};
use axum::extract::State;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};
use bytes::Bytes;
use model::CarId;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

/// A stream this many events behind ends (the browser reconnects).
pub const LAG_LIMIT: usize = 1000;
pub const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// How long a stream that opens while the cars' stored Nows are still being read (a start,
/// [`engine::Engine::latest_nows_coming`]) waits at most for every car's before its `nows` event: under the pages'
/// own wait for it (ui live.js `SETTLE_MS`, 10 s), so a page never reads each car's `/now` while they come.
pub const OPEN_WAITS_FOR_NOWS: Duration = Duration::from_secs(8);
/// How often a stream waiting so looks at the Nows kept again ([`St::poll_opening`]).
const OPEN_POLL: Duration = Duration::from_millis(50);
/// What a stream sends every [`KEEP_ALIVE`]: a comment, and a `ping` event a browser can see (an `EventSource`
/// never shows comments), so the page can tell a silent stream from a dead one (ui/shared/api.js, its watchdog).
pub const KEEP_ALIVE_FRAME: &[u8] = b": keep-alive\nevent: ping\ndata: {}\n\n";

/// What a `fleet` event says changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetChange {
    Added,
    Removed,
    Renamed,
    ListChanged,
    /// The car has data from a new live input (its first Tesla API reading, its first SMO log).
    Inputs,
    /// An admin marked the car sold, or not sold any more.
    Sold,
    /// An admin typed a fact of the car's build (its trim, model, year ...) or its time zone, or had one forgotten.
    Config,
}

/// Something the open pages should hear about.
#[derive(Debug, Clone)]
pub enum Event {
    /// A car's live values changed: the whole object as it is now, and what changed (field by field; a
    /// `{ value, at_ms }` pair is always whole). `seq`: the engine's number of the Now ([`engine::Event::Now`]; 0:
    /// none). `base`: the number of the Now `delta` is against; none: the car's Now before it on this broadcast. A
    /// stream that last sent the car another Now than `base` sends the whole one; one that already sent this Now
    /// (or a newer one) sends nothing.
    Now { car: CarId, whole: Arc<Value>, delta: Arc<Value>, seq: u64, base: Option<u64> },
    /// Rows of a car started, ended or were rebuilt.
    Rows { car: CarId, kinds: Vec<String>, from_ms: u64, to_ms: u64 },
    /// A car was added, removed or renamed (to everyone who sees it).
    Fleet { car: CarId, change: FleetChange, name: Option<String> },
    /// A server notice (`{ code, level, message, since_ms, fix_link }`). `every_car`: only for admins who see every
    /// car (a Tesla, TeslaFi or local TeslaMate notice names an input that reads cars they may not see, and its
    /// activity).
    Notice { notice: Arc<Value>, admins_only: bool, every_car: bool },
    /// A person's preferences changed (the frame sends them, filtered, to that person's streams).
    Prefs { account: AccountId },
    /// The server's default preferences changed: everyone's streams send their person's preferences again.
    DefaultsChanged,
    /// An admin changed this account's car list (or role).
    AccountCars { account: AccountId },
    /// Sessions of this account ended (signed out, revoked, password changed, account removed), or its two-step
    /// sign-in was turned off: its streams check their session again.
    SessionsEnded { account: AccountId },
    /// A live figure changed ([`crate::live`]): `job`, `health`, `connections` or `storage`, or a car's SMO app log
    /// (`app_log`), its connection readings (`link`) or its Sentry USB's logs (`pi_log`), sent as `data` to the streams
    /// that see `car` (every stream when none), only admins' when `admins_only`, only those of admins who see every car
    /// when `every_car` (the Supercharger invoices' fetching: of every car's sessions).
    Live { name: &'static str, car: Option<CarId>, admins_only: bool, every_car: bool, data: Arc<Value> },
    /// A car command's state ([`crate::control::service`]): to the admins who see the car and to `account`, who sent
    /// it.
    Command { car: CarId, account: Option<AccountId>, data: Arc<Value> },
    /// The state of the link to a car's Sentry USB: to every account with a control role on the car.
    CarLink { car: CarId, data: Arc<Value> },
    /// The newest item of each connection's ring ([`model::feed`]): sent as `feed` `{ seqs }` only to admins who see
    /// every car (the rings are about any car; an admin of some cars has no connection feeds).
    Feed { newest: Arc<Vec<model::feed::Newest>> },
    /// A look at the full rebuild ([`crate::live`]), at each look at the jobs, whatever changed: each stream of
    /// an admin of some cars reads their own status again and sends it when it changed. Their frames follow changes of
    /// their own view alone, at the looks' own pace, never the `job` event of every car's run (which goes out when any
    /// car's progress moves: their own change sent at once only while a car they may not see is busy).
    FullRebuildLook,
    /// A car's schedules, its warm-up or a command about them changed ([`crate::control::sched`]): sent as `sched` to
    /// who may see them. `news`: not only the commands of `changed` (id and account), which each account is told of
    /// its own alone.
    Sched { car: CarId, news: bool, data: Arc<Value>, changed: Arc<Vec<(String, String)>> },
    /// What changed of a car's thermal readings ([`crate::thermal_feed`]): to the streams of a session whose page shows
    /// them.
    Thermal { car: CarId, data: Arc<Value> },
    /// The two-step rules, or the owner's list of reverse proxies, changed: every stream checks its session again (one
    /// that is now limited to setting up two-step sign-in, or not let in from where it is, ends; so does every one
    /// opened under another list of proxies).
    PolicyChanged,
}

/// The broadcast of [`Event`]s (cheap to clone; every clone publishes into the same streams).
#[derive(Clone)]
pub struct Events {
    tx: broadcast::Sender<Arc<Event>>,
    /// The engine's events the server's forwarding to this broadcast fell behind on ([`Events::note_missed`]).
    missed: Arc<Missed>,
    /// The open streams with the cars' newest Nows still to send as they opened ([`St::queue_latest`]): a stop waits
    /// for them too ([`Events::read_by_all`]).
    opening: Arc<std::sync::atomic::AtomicUsize>,
}

/// How often the forwarding of the engine's events fell behind, and how many it missed ([`Events::missed`]).
#[derive(Debug, Default)]
struct Missed {
    times: std::sync::atomic::AtomicU64,
    events: std::sync::atomic::AtomicU64,
}

impl Default for Events {
    fn default() -> Events {
        Events::new()
    }
}

impl Events {
    pub fn new() -> Events {
        let (tx, _) = broadcast::channel(LAG_LIMIT);
        Events { tx, missed: Arc::default(), opening: Arc::default() }
    }

    /// The forwarding of the engine's events into this broadcast fell `n` behind (they were missed: it sends each
    /// car's newest Now again, what changed since the one it last passed on, whole only on a stream whose last `now`
    /// of the car is another). Shown in `/system/health` (`engine.forward`).
    pub fn note_missed(&self, n: u64) {
        use std::sync::atomic::Ordering;
        self.missed.times.fetch_add(1, Ordering::Relaxed);
        self.missed.events.fetch_add(n, Ordering::Relaxed);
    }

    /// How many times the forwarding fell behind since the server started, and the events it missed in all.
    pub fn missed(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering;
        (self.missed.times.load(Ordering::Relaxed), self.missed.events.load(Ordering::Relaxed))
    }

    /// Sends an event to every open stream (nothing happens when none is open).
    pub fn publish(&self, e: Event) {
        let _ = self.tx.send(Arc::new(e));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.tx.subscribe()
    }

    /// Streams open now.
    pub fn streams(&self) -> usize {
        self.tx.receiver_count()
    }

    /// Events published that an open stream has not taken yet (a stop waits for them before the web port closes).
    pub fn unread(&self) -> usize {
        self.tx.len()
    }

    /// Open streams with the cars' newest Nows (or their `nows` event) still to send as they opened.
    pub fn opening(&self) -> usize {
        self.opening.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Waits at most `wait` until every open stream took every event published ([`Events::unread`]) and sent what it
    /// sends as it opens ([`Events::opening`]): whether they did. (Frames a stream made and its page has not read yet
    /// are not waited for.)
    pub async fn read_by_all(&self, wait: std::time::Duration) -> bool {
        let until = tokio::time::Instant::now() + wait;
        while self.unread() > 0 || self.opening() > 0 {
            if tokio::time::Instant::now() >= until {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        true
    }
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/events", get(stream))
}

/// The response body: frames from the stream's task.
struct Frames(mpsc::Receiver<Bytes>);

impl futures_core::Stream for Frames {
    type Item = Result<Bytes, std::convert::Infallible>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx).map(|o| o.map(Ok))
    }
}

fn frame(name: &str, id: u64, data: &Value) -> Bytes {
    Bytes::from(format!("event: {name}\nid: {id}\ndata: {data}\n\n"))
}

async fn stream(State(app): State<AppState>, v: Viewer, Extension(conn): Extension<Conn>) -> ApiResult<Response> {
    let rx = app.events.subscribe();
    let (tx, out) = mpsc::channel::<Bytes>(64);
    tokio::spawn(run(app, v, conn, rx, tx));
    let mut res = axum::body::Body::from_stream(Frames(out)).into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(res)
}

struct St {
    app: AppState,
    v: Viewer,
    /// The request the stream was opened with.
    conn: Conn,
    access: CarAccess,
    admin: bool,
    /// Per car, the number of the Now last sent ([`Event::Now`]'s `seq`): a delta goes only on top of it.
    whole_sent: HashMap<CarId, u64>,
    id: u64,
    shown: Shown,
    /// The cars' newest Nows still to send ([`St::queue_latest`]), a frame at a time between the live events.
    latest: VecDeque<(CarId, u64, Arc<engine::query::now::NowView>)>,
    /// The `nows` event still to send once `latest` is out (`complete`: [`engine::Engine::latest_nows`]'s).
    latest_end: Option<bool>,
    /// Opened while the cars' stored Nows were still being read: until when it waits for them before its `nows`
    /// event ([`St::poll_opening`]).
    open_wait: Option<tokio::time::Instant>,
    /// Counted in [`Events::opening`] while `latest` or `latest_end` is due ([`Opening`]).
    opening: Opening,
    /// Each car's newest Now that came while the stream opens, after the car's opening Now went ([`St::hold_back`]),
    /// sent right after the `nows` event; and whether it goes whole (a queued one, or one that took the place of
    /// another held: its delta is against the one held before it, which never went).
    held_nows: HashMap<CarId, (Arc<Event>, bool)>,
}

/// A stream counted in [`Events::opening`] while it has the cars' newest Nows to send; let go when it ends.
struct Opening {
    count: Arc<std::sync::atomic::AtomicUsize>,
    counted: bool,
}

impl Opening {
    fn set(&mut self, due: bool) {
        use std::sync::atomic::Ordering;
        if due != self.counted {
            self.counted = due;
            if due {
                self.count.fetch_add(1, Ordering::SeqCst);
            } else {
                self.count.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// The live figures an admin of some cars was last sent, filtered, per topic: one that reads the same once filtered
/// is not sent again (a frame for each change of another car's would tell them when it is busy, and how fast).
#[derive(Default)]
struct Shown(HashMap<String, Value>);

impl Shown {
    /// Whether `v` (compared without its `read_ms`) differs from the one last sent on `topic`; noted as sent when it
    /// does.
    fn changed(&mut self, topic: &str, v: &Value) -> bool {
        let mut key = v.clone();
        if let Some(o) = key.as_object_mut() {
            o.remove("read_ms");
        }
        if self.0.get(topic) == Some(&key) {
            return false;
        }
        self.0.insert(topic.to_string(), key);
        true
    }
}

/// A car's `health` event as an account that does not see every car is sent it ([`health_shown`]): `None` when it
/// reads as the last one of the car sent (the speed left out is the server's whole decoding, which moves with any
/// car's: a frame for each of its changes would tell when another car is busy).
fn health_for(shown: &mut Shown, car: Option<CarId>, data: &Value) -> Option<Value> {
    let v = health_shown(data);
    let topic = car.map_or_else(|| "health".to_string(), |c| format!("health:{}", ids::car(c)));
    shown.changed(&topic, &v).then_some(v)
}

/// The full rebuild's live `job` event as an admin of some cars may see it: the status of a run of their cars alone,
/// read again as their status endpoint answers it ([`crate::resources::full_rebuild::status_seen`]: the event's own
/// status is every car's run, which no filter of it would make theirs), its `id` the full rebuild's own `""`.
async fn job_shown(app: &AppState, access: &CarAccess) -> Option<Value> {
    let e = app.service::<engine::Engine>().ok()?;
    let access = access.clone();
    let now = app.now();
    let status = app
        .blocking_reads(move |_| {
            crate::resources::full_rebuild::status_seen(&e, &|c| access.allows(c), now)
                .map_err(|x| crate::ApiError::server(x.to_string()))
        })
        .await
        .ok()?
        .0;
    Some(json!({ "kind": "full_rebuild", "id": "", "status": status }))
}

/// A car's health as an account that does not see every car is sent it: no `rebuild_speed`, which is the server's
/// whole decoding (any car's logs, another car's full rebuild).
fn health_shown(data: &Value) -> Value {
    let mut shown = data.clone();
    if shown["health"].get("rebuild_speed").is_some() {
        shown["health"]["rebuild_speed"] = Value::Null;
    }
    shown
}

impl St {
    /// Takes in the account's cars as now. A change forgets the filtered figures last sent: what was sent meanwhile
    /// (unfiltered, while it saw every car, or of other cars) is not what they were, so the next one goes out.
    fn set_access(&mut self, next: CarAccess) {
        if next != self.access {
            self.shown = Shown::default();
        }
        self.access = next;
    }

    fn next_id(&mut self) -> u64 {
        self.id += 1;
        self.id
    }

    /// Queues the newest Now of each car the account sees (of `only` of them, when given) to go whole
    /// ([`St::next_latest`]); `end`: then the `nows` event. A server with no engine has none (its `nows` says not
    /// complete). Every car's (no `only`) takes the place of those still queued: they are among them, and a slow
    /// page under repeated changes never piles up a fleet's worth again and again.
    ///
    /// The `nows` event says complete only when every car's Now was there. Not complete while the cars' stored Nows
    /// are still being read (a start, [`engine::Engine::latest_nows_coming`]), the stream holds its `nows` event back
    /// and waits for them, [`OPEN_WAITS_FOR_NOWS`] at most, sending each car's as it comes ([`St::poll_opening`]).
    fn queue_latest(&mut self, only: Option<&[CarId]>, end: bool) {
        // (whether a reading runs, looked at first: once none runs, what the Nows kept say of being complete is final)
        let (nows, complete, coming) = match self.app.service::<engine::Engine>() {
            Ok(e) => {
                let coming = e.latest_nows_coming();
                let (nows, complete) = e.latest_nows();
                (nows, complete, coming)
            }
            Err(_) => (Vec::new(), false, false),
        };
        if only.is_none() {
            self.latest.clear();
        }
        for n in nows {
            if self.access.allows(n.0) && only.is_none_or(|o| o.contains(&n.0)) {
                self.latest.push_back(n);
            }
        }
        if end {
            if !complete && coming {
                self.open_wait = Some(tokio::time::Instant::now() + OPEN_WAITS_FOR_NOWS);
            } else {
                self.latest_end = Some(complete);
            }
        }
    }

    /// While the stream waits for the cars' stored Nows ([`St::queue_latest`]): queues the newest Now kept of each car
    /// the account sees that the stream has neither queued nor sent since it opened (one it sent is as new, or newer),
    /// and once every car's is there, or the reading ended, or the wait ran out, the `nows` event (complete only when
    /// every car's was there).
    fn poll_opening(&mut self) {
        let Some(until) = self.open_wait else { return };
        let (nows, complete, coming) = match self.app.service::<engine::Engine>() {
            Ok(e) => {
                let coming = e.latest_nows_coming();
                let (nows, complete) = e.latest_nows();
                (nows, complete, coming)
            }
            Err(_) => (Vec::new(), false, false),
        };
        let queued: std::collections::HashSet<CarId> = self.latest.iter().map(|n| n.0).collect();
        for n in nows {
            if self.access.allows(n.0) && !self.whole_sent.contains_key(&n.0) && !queued.contains(&n.0) {
                self.latest.push_back(n);
            }
        }
        if complete || !coming || tokio::time::Instant::now() >= until {
            self.open_wait = None;
            self.latest_end = Some(complete);
        }
    }

    /// Whether the stream opens still: its `nows` event is still to go.
    fn opens(&self) -> bool {
        self.latest_end.is_some() || self.open_wait.is_some()
    }

    /// Holds back a live Now (`true`) that comes while the stream opens, its `nows` event still to go, for a car whose
    /// opening Now went already (the car's first one goes at once, as its opening one, and a queued one not as new is
    /// then passed over; a newer queued one is held the same way, [`St::next_latest`]): the newest held of each car
    /// goes right after the `nows` event, so the opening carries each car once. Any other event goes on as it comes.
    fn hold_back(&mut self, e: &Arc<Event>) -> bool {
        let Event::Now { car, seq, .. } = &**e else { return false };
        if !self.opens() || !self.access.allows(*car) {
            return false;
        }
        let Some(&sent) = self.whole_sent.get(car) else { return false };
        // (this Now, or a newer one, went already: nothing to hold)
        if *seq > 0 && sent >= *seq {
            return false;
        }
        self.hold(*car, *seq, e.clone(), false);
        true
    }

    /// Keeps `e`, a Now of `car` numbered `seq`, as the car's held one ([`St::hold_back`]), unless the one held is as
    /// new (a queued one can be newer than a live one that comes after it: this one is passed over). `whole`: it goes
    /// whole (a queued one), as does one that took the place of another (its delta is against one that never went).
    fn hold(&mut self, car: CarId, seq: u64, e: Arc<Event>, whole: bool) {
        let held_seq = self.held_nows.get(&car).map(|(h, _)| match &**h {
            Event::Now { seq, .. } => *seq,
            _ => 0,
        });
        match held_seq {
            Some(h) if seq > 0 && h >= seq => {}
            Some(_) => {
                self.held_nows.insert(car, (e, true));
            }
            None => {
                self.held_nows.insert(car, (e, whole));
            }
        }
    }

    /// The Nows held back while the stream opened ([`St::hold_back`]), by car: each through [`St::frames`] (the
    /// account's cars as they are now), whole when held so.
    async fn held_frames(&mut self) -> Vec<Bytes> {
        let mut held: Vec<(CarId, (Arc<Event>, bool))> = self.held_nows.drain().collect();
        held.sort_by_key(|(car, _)| *car);
        let mut out = Vec::new();
        for (car, (e, whole)) in held {
            if whole {
                self.whole_sent.remove(&car);
            }
            out.extend(self.frames(&e).await.unwrap_or_default());
        }
        out
    }

    /// Whether a queued Now (or the `nows` event) is still to go.
    fn latest_due(&self) -> bool {
        !self.latest.is_empty() || self.latest_end.is_some()
    }

    /// The next queued Now, whole, through [`St::frames`] (the filter of the live ones, the account's cars as they
    /// are now), unless the stream sent the car this Now or a newer one meanwhile; or, all of them out, the `nows`
    /// event.
    async fn next_latest(&mut self) -> Vec<Bytes> {
        while let Some((car, seq, now)) = self.latest.pop_front() {
            let newer = match self.whole_sent.get(&car) {
                // (0: read from the store, never sent: any the stream sent of the car is newer)
                Some(s) if seq == 0 || *s >= seq => continue,
                Some(_) => true,
                None => false,
            };
            let Ok(whole) = serde_json::to_value(&*now) else { continue };
            let whole = Arc::new(whole);
            let ev = Event::Now { car, whole: whole.clone(), delta: whole, seq, base: None };
            if newer {
                // (the car's opening Now went already, a live one: this newer one follows the `nows` event, as a
                // newer live one would, so the opening carries the car once)
                if self.opens() {
                    if self.access.allows(car) {
                        self.hold(car, seq, Arc::new(ev), true);
                    }
                    continue;
                }
                // (whole, whatever the stream sent of the car before)
                self.whole_sent.remove(&car);
            }
            match self.frames(&ev).await {
                Ok(f) if !f.is_empty() => return f,
                _ => continue,
            }
        }
        match self.latest_end.take() {
            Some(complete) => {
                let mut out = vec![frame("nows", self.next_id(), &json!({ "complete": complete }))];
                out.extend(self.held_frames().await);
                out
            }
            None => vec![],
        }
    }

    async fn prefs_frame(&mut self) -> Option<Bytes> {
        let (app, v) = (self.app.clone(), self.v.clone());
        let access = self.access.clone();
        let prefs = crate::prefs::view_for(&app, v.id(), &access).await.ok()?;
        Some(frame("prefs", self.next_id(), &prefs))
    }

    /// Signs the stream's session in again: `None` when it ended, when it may now only set up two-step sign-in (no
    /// car is shown to it then; the page reconnects and is told so), or when the list of proxies is no longer the one
    /// that said whether the stream is at home (its session is left alone: the reconnect's headers say who it is now).
    /// Takes in the account's role and cars as now.
    async fn recheck(&mut self) -> Option<CarAccess> {
        if !self.conn.judged_as_now() {
            return None;
        }
        let token = zeroize::Zeroizing::new(self.v.token().to_string());
        let client = self.v.client().clone();
        let signed =
            self.app.blocking_writes(move |app| Ok(app.accounts.authenticate(&token, &client).ok())).await.ok()??;
        if signed.two_step_setup_only {
            return None;
        }
        self.admin = signed.account.role == accounts::Role::Admin;
        Some(signed.cars)
    }

    /// Whether the account has a control role on the car now.
    fn control_role(&self, car: CarId) -> bool {
        crate::control::service::has_role(&self.app, self.v.id(), car)
    }

    /// The frames for one event (none when it isn't for this stream); `Err` ends the stream.
    async fn frames(&mut self, e: &Event) -> Result<Vec<Bytes>, ()> {
        let me = self.v.id();
        Ok(match e {
            Event::Now { car, whole, delta, seq, base } => {
                if !self.access.allows(*car) {
                    return Ok(vec![]);
                }
                let sent = self.whole_sent.get(car).copied();
                // (this Now, or a newer one, went already: the one sent when the stream opened)
                if *seq > 0 && sent.is_some_and(|s| s >= *seq) {
                    return Ok(vec![]);
                }
                let first = match (sent, base) {
                    (None, _) => true,
                    (Some(s), Some(b)) => s != *b,
                    (Some(_), None) => false,
                };
                self.whole_sent.insert(*car, *seq);
                let now = if first { whole } else { delta };
                // (`sent_ms`: when the server put it on this stream, to tell the stream's delivery from the server's
                // own lag; the pages read `car` and `now` alone)
                let data = json!({ "car": ids::car(*car), "now": now.as_ref(), "sent_ms": self.app.now() });
                vec![frame("now", self.next_id(), &data)]
            }
            Event::Rows { car, kinds, from_ms, to_ms } if self.access.allows(*car) => {
                let data = json!({ "car": ids::car(*car), "kinds": kinds, "from_ms": from_ms, "to_ms": to_ms });
                vec![frame("rows", self.next_id(), &data)]
            }
            Event::Fleet { car, change, name } if self.access.allows(*car) => {
                if *change == FleetChange::Removed {
                    self.whole_sent.remove(car);
                    self.held_nows.remove(car);
                }
                let data = json!({ "car": ids::car(*car), "change": change, "name": name });
                vec![frame("fleet", self.next_id(), &data)]
            }
            Event::Notice { notice, admins_only, every_car }
                if (self.admin || !admins_only)
                    && (!every_car || (self.admin && matches!(self.access, CarAccess::All))) =>
            {
                vec![frame("notice", self.next_id(), notice)]
            }
            // a job's status may name any car: an admin of some cars hears none of the jobs' events (an import's rows,
            // an export, the scans and the compaction are of every car; the full rebuild's is every car's run, and
            // when it goes out tells when another car's progress moved)
            Event::Live { name: "job", .. } if self.admin && !matches!(self.access, CarAccess::All) => Vec::new(),
            // the full rebuild as a run of their own cars alone, read again at each look and sent when it changed
            Event::FullRebuildLook if self.admin && !matches!(self.access, CarAccess::All) => {
                let Some(shown) = job_shown(&self.app, &self.access).await else { return Ok(Vec::new()) };
                if !self.shown.changed("job", &shown) {
                    return Ok(Vec::new());
                }
                vec![frame("job", self.next_id(), &shown)]
            }
            // a car's health to whoever sees the car: its rebuild speed is the server's whole decoding, every car's
            Event::Live { name: "health", car, admins_only, every_car, data }
                if !matches!(self.access, CarAccess::All)
                    && (self.admin || !admins_only)
                    && car.is_none_or(|c| self.access.allows(c))
                    && !every_car =>
            {
                let Some(shown) = health_for(&mut self.shown, *car, data) else { return Ok(Vec::new()) };
                vec![frame("health", self.next_id(), &shown)]
            }
            // the connections overview holds every car's rows: an admin of some cars gets their own alone
            Event::Live { name: "connections", data, .. } if self.admin && !matches!(self.access, CarAccess::All) => {
                let access = self.access.clone();
                let shown = crate::resources::overview::shown_for(|c| access.allows(c), (**data).clone());
                if !self.shown.changed("connections", &shown) {
                    return Ok(Vec::new());
                }
                vec![frame("connections", self.next_id(), &shown)]
            }
            Event::Live { name, car, admins_only, every_car, data }
                if (self.admin || !admins_only)
                    && car.is_none_or(|c| self.access.allows(c))
                    && (!every_car || (self.admin && matches!(self.access, CarAccess::All))) =>
            {
                vec![frame(name, self.next_id(), data)]
            }
            // car control (docs/car-control.md, G.1): a command to the admins who see the car and to who sent it, as
            // long as it has a control role on the car
            Event::Command { car, account, data }
                if self.access.allows(*car) && (self.admin || (*account == Some(me) && self.control_role(*car))) =>
            {
                vec![frame("command", self.next_id(), data)]
            }
            // and its Sentry USB's link to whoever has a control role on the car
            Event::CarLink { car, data } if self.access.allows(*car) && self.control_role(*car) => {
                vec![frame("carlink", self.next_id(), data)]
            }
            Event::Feed { newest } if self.admin && matches!(self.access, CarAccess::All) => {
                let seqs: serde_json::Map<String, Value> =
                    newest.iter().map(|n| (n.connection.clone(), Value::from(n.all))).collect();
                vec![frame("feed", self.next_id(), &json!({ "seqs": seqs }))]
            }
            Event::Sched { car, news, data, changed } if self.access.allows(*car) => {
                let who = (me, self.admin);
                let shown = crate::control::sched::event_for(&self.app, who, *car, (*news, data), changed).await;
                shown.map(|d| frame("sched", self.next_id(), &d)).into_iter().collect()
            }
            Event::Thermal { car, data }
                if self.access.allows(*car) && self.app.thermal.watching(self.v.session_id(), *car) =>
            {
                vec![frame("thermal", self.next_id(), &crate::thermal_feed::sent(data, self.app.now()))]
            }
            Event::Prefs { account } if *account == me => self.prefs_frame().await.into_iter().collect(),
            Event::DefaultsChanged => self.prefs_frame().await.into_iter().collect(),
            Event::AccountCars { account } if *account == me => {
                let Some(next) = self.recheck().await else { return Err(()) };
                let mut out = Vec::new();
                let (mut added, mut all) = (Vec::new(), false);
                for (car, change) in changes(&self.access, &next) {
                    if change == FleetChange::Removed
                        && let Some(car) = car
                    {
                        self.whole_sent.remove(&car);
                        self.held_nows.remove(&car);
                    }
                    if change == FleetChange::Added
                        && let Some(car) = car
                    {
                        added.push(car);
                    }
                    if change == FleetChange::ListChanged {
                        self.whole_sent.clear();
                        self.held_nows.clear();
                        all = true;
                    }
                    let data = json!({ "car": car.map(ids::car), "change": change, "name": Value::Null });
                    out.push(frame("fleet", self.next_id(), &data));
                }
                self.set_access(next);
                out.extend(self.prefs_frame().await);
                // (a car given back: its newest Now, after the fleet and prefs events, not with its next change)
                if all {
                    self.queue_latest(None, false);
                } else if !added.is_empty() {
                    self.queue_latest(Some(&added), false);
                }
                out
            }
            Event::PolicyChanged => match self.recheck().await {
                Some(next) => {
                    let changed = next != self.access;
                    self.set_access(next);
                    if changed {
                        self.whole_sent.clear();
                        self.held_nows.clear();
                        self.queue_latest(None, false);
                    }
                    vec![]
                }
                None => return Err(()),
            },
            Event::SessionsEnded { account } if *account == me => match self.recheck().await {
                Some(next) => {
                    self.set_access(next);
                    vec![]
                }
                None => return Err(()),
            },
            _ => vec![],
        })
    }
}

/// What a change of an account's car list looks like to its streams.
fn changes(before: &CarAccess, after: &CarAccess) -> Vec<(Option<CarId>, FleetChange)> {
    match (before, after) {
        (CarAccess::All, CarAccess::All) => vec![],
        (CarAccess::Only(a), CarAccess::Only(b)) => {
            let added: Vec<CarId> = b.difference(a).copied().collect();
            let removed: Vec<CarId> = a.difference(b).copied().collect();
            if added.len() + removed.len() > 100 {
                return vec![(None, FleetChange::ListChanged)];
            }
            let mut out: Vec<(Option<CarId>, FleetChange)> =
                removed.into_iter().map(|c| (Some(c), FleetChange::Removed)).collect();
            out.extend(added.into_iter().map(|c| (Some(c), FleetChange::Added)));
            out.sort_by_key(|(c, _)| *c);
            out
        }
        _ => vec![(None, FleetChange::ListChanged)],
    }
}

async fn run(app: AppState, v: Viewer, conn: Conn, mut rx: broadcast::Receiver<Arc<Event>>, tx: mpsc::Sender<Bytes>) {
    let _open = crate::thermal_feed::stream_opened(&app, v.session_id());
    let app_opening = app.events.opening.clone();
    let access = v.cars().clone();
    let admin = v.is_admin();
    let mut st = St {
        app,
        v,
        conn,
        access,
        admin,
        whole_sent: HashMap::new(),
        id: 0,
        shown: Shown::default(),
        latest: VecDeque::new(),
        latest_end: None,
        open_wait: None,
        opening: Opening { count: app_opening, counted: false },
        held_nows: HashMap::new(),
    };
    if tx.send(Bytes::from_static(b"retry: 3000\n: connected\n\n")).await.is_err() {
        return;
    }
    // each car's newest Now, then `nows` (`rx` listens already: a Now sent meanwhile comes after, or is one of these)
    st.queue_latest(None, true);
    let mut tick = tokio::time::interval(KEEP_ALIVE);
    tick.tick().await;
    // (looked at only while the stream waits for the cars' stored Nows, [`St::poll_opening`])
    let mut open_poll = tokio::time::interval(OPEN_POLL);
    open_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        // (a stream waiting for the cars' stored Nows has its `nows` event still to send: a stop waits for it too, and
        // the reading ends once the engine is stopping)
        let due = st.latest_due() || st.open_wait.is_some();
        st.opening.set(due);
        tokio::select! {
            _ = open_poll.tick(), if st.open_wait.is_some() => st.poll_opening(),
            // (a frame at a time, between the live events: the live ones are read on, never left to pile up behind
            // a car list's worth of Nows to a slow page)
            () = std::future::ready(()), if st.latest_due() => {
                for f in st.next_latest().await {
                    if tx.send(f).await.is_err() {
                        return;
                    }
                }
            }
            r = rx.recv() => match r {
                Ok(e) => {
                    // (a car's newer Now while the stream opens: after its `nows` event)
                    if st.hold_back(&e) {
                        continue;
                    }
                    let Ok(frames) = st.frames(&e).await else { break };
                    for f in frames {
                        if tx.send(f).await.is_err() {
                            return;
                        }
                    }
                }
                // fell too far behind (it would miss a delta), or the server is stopping
                Err(_) => break,
            },
            _ = tick.tick() => {
                match st.recheck().await {
                    Some(next) if next == st.access => {}
                    Some(next) => {
                        // a change the stream didn't hear of: start again from whole objects
                        st.set_access(next);
                        st.whole_sent.clear();
                        st.held_nows.clear();
                        st.queue_latest(None, false);
                    }
                    None => break,
                }
                if tx.send(Bytes::from_static(KEEP_ALIVE_FRAME)).await.is_err() {
                    return;
                }
            }
            _ = tx.closed() => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keep_alive_is_a_ping_event_a_browser_sees() {
        let text = std::str::from_utf8(KEEP_ALIVE_FRAME).unwrap();
        assert!(text.ends_with("\n\n") && text.matches("\n\n").count() == 1, "one block: {text:?}");
        let fields: Vec<&str> = text.trim_end().lines().filter(|l| !l.starts_with(':')).collect();
        assert_eq!(fields, ["event: ping", "data: {}"], "no id: the page's last event id stays");
    }

    #[test]
    fn car_list_changes() {
        let only = |v: &[CarId]| CarAccess::Only(Arc::new(v.iter().copied().collect()));
        assert_eq!(
            changes(&only(&[1, 2]), &only(&[2, 3])),
            vec![(Some(1), FleetChange::Removed), (Some(3), FleetChange::Added)]
        );
        assert_eq!(changes(&CarAccess::All, &only(&[1])), vec![(None, FleetChange::ListChanged)]);
        let many: Vec<CarId> = (0..101).collect();
        assert_eq!(changes(&only(&[]), &only(&many)), vec![(None, FleetChange::ListChanged)]);
        assert!(changes(&CarAccess::All, &CarAccess::All).is_empty());
    }

    /// A car's health to an account that does not see every car: its rebuild speed (the server's whole decoding)
    /// left out, and a frame that reads as the last one of the car once it is left out not sent again, so another
    /// car's decoding sends them nothing; a change of the car's own goes out.
    #[test]
    fn a_cars_health_is_sent_again_only_when_it_reads_otherwise_without_the_speed() {
        let mut shown = Shown::default();
        let health = |speed: f64, pending: bool| json!({ "car": "c1", "health": { "rebuild_pending": pending, "rebuild_speed": { "logs_per_s": speed } } });
        let first = health_for(&mut shown, Some(1), &health(3.0, true)).expect("the first goes out");
        assert_eq!(first["health"]["rebuild_speed"], Value::Null);
        assert_eq!(health_for(&mut shown, Some(1), &health(4.5, true)), None, "another car's decoding moved the speed");
        assert!(health_for(&mut shown, Some(2), &health(4.5, true)).is_some(), "each car's own");
        assert!(health_for(&mut shown, Some(1), &health(4.5, false)).is_some(), "the car's own change");
    }
}
