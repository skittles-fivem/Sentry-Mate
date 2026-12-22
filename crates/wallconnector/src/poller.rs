//! One connector's reads: a task per connector, paced by what it is doing.
//!
//! - Vitals every [`Pace::active`] (5 s) while a vehicle is connected or the contactor closed, every [`Pace::idle`]
//!   (60 s) otherwise.
//! - Its version and lifetime totals at the first contact and then every [`Pace::slow`] (an hour); its Wi-Fi every
//!   [`Pace::wifi`] (5 minutes).
//! - After a failed read, a wait that doubles from [`Pace::backoff_min`] up to [`Pace::backoff_max`]; a connector that
//!   answers 404 (a Gen 2 Wall Connector, which has no API, or another device) is asked again only every
//!   [`Pace::no_api`].
//!
//! Each read is kept in a short ring ([`RING`]) for the integration's incoming-data view.

use crate::api::{Lifetime, ParseError, Read, Version, Vitals, Wifi};
use crate::http::{Http, HttpError};
use crate::session::{Builder, Session, Step};
use crate::store::{Store, StoreError};
use crate::temps::Steady;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Reads kept per connector for the incoming-data view (at 5 s, ten minutes of a charge).
pub const RING: usize = 120;

/// The open session is written at least this often.
const SAVE_OPEN: Duration = Duration::from_secs(5 * 60);

/// Whether what was last done at `last` is due again after `every` (never done: due). By a clock that nobody sets:
/// the server's own clock set back does not put it off.
fn due(last: Option<Instant>, every: Duration) -> bool {
    last.is_none_or(|t| t.elapsed() >= every)
}

/// How often the connector is asked.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    pub active: Duration,
    pub idle: Duration,
    pub slow: Duration,
    pub wifi: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub no_api: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            active: Duration::from_secs(5),
            idle: Duration::from_secs(60),
            slow: Duration::from_secs(3600),
            wifi: Duration::from_secs(300),
            backoff_min: Duration::from_secs(10),
            backoff_max: Duration::from_secs(600),
            no_api: Duration::from_secs(900),
        }
    }
}

impl Pace {
    /// The wait after a good vitals read.
    pub fn after_ok(&self, v: &Vitals) -> Duration {
        if v.in_session() { self.active } else { self.idle }
    }

    /// The wait after the `n`th failed read in a row (1, 2, ...).
    pub fn after_error(&self, n: u32) -> Duration {
        let f = 1u32 << n.saturating_sub(1).min(16);
        self.backoff_min.saturating_mul(f).min(self.backoff_max)
    }
}

/// How the connector is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Added, not read yet.
    #[default]
    Checking,
    /// Its last read worked.
    Ok,
    /// An admin paused it: nothing is asked.
    Paused,
    /// It answers, but has no Wall Connector API (404): a Gen 2 Wall Connector, or another device.
    NoApi,
    /// It could not be reached (no answer, refused, timed out, not found).
    Unreachable,
    /// It answered something that is not its API's (not JSON, too large, a redirect, an error status), or the server
    /// could not read its own settings of it (code `storage`).
    Error,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Checking => "checking",
            State::Ok => "ok",
            State::Paused => "paused",
            State::NoApi => "no_api",
            State::Unreachable => "unreachable",
            State::Error => "error",
        }
    }
}

/// What failed, in a word and a sentence (never a body).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorInfo {
    pub code: String,
    pub message: String,
    pub at_ms: u64,
}

/// A read's failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    #[error("{0}")]
    Http(HttpError),
    /// The path is not there: no Wall Connector API.
    #[error("it has no Wall Connector API (404)")]
    NoApi,
    #[error("it answered {0}")]
    Status(u16),
    #[error("{0}")]
    Parse(ParseError),
}

impl ReadError {
    pub fn code(&self) -> &'static str {
        match self {
            ReadError::Http(e) => e.code(),
            ReadError::NoApi => "no_api",
            ReadError::Status(_) => "http_status",
            ReadError::Parse(ParseError::NotJson) => "not_json",
            ReadError::Parse(ParseError::NotObject) => "not_object",
        }
    }

    /// The state it puts the connector in.
    pub fn state(&self) -> State {
        match self {
            ReadError::NoApi => State::NoApi,
            ReadError::Http(HttpError::Connect | HttpError::Timeout | HttpError::NoHost) => State::Unreachable,
            _ => State::Error,
        }
    }

    /// A sentence for an admin.
    pub fn message(&self) -> String {
        match self {
            ReadError::NoApi => "It answers, but has no Wall Connector API. A Gen 2 Wall Connector has none (only the \
                                 Gen 3 Wall Connector can be read), or this address is another device."
                .to_string(),
            ReadError::Http(HttpError::NotLocal) => {
                "The address is not on the local network: only a Wall Connector on your own network is read.".into()
            }
            ReadError::Http(HttpError::Timeout) => "It did not answer in time.".into(),
            ReadError::Http(HttpError::Connect) => "Could not connect to it (is it on, and on this network?).".into(),
            ReadError::Http(HttpError::NoHost) => "The host name was not found.".into(),
            ReadError::Http(HttpError::Redirect) => "It answered with a redirect, which is not followed.".into(),
            ReadError::Http(e) => format!("Reading it failed: {e}."),
            ReadError::Status(s) => format!("It answered HTTP {s}."),
            ReadError::Parse(e) => format!("Its answer could not be read: {e}."),
        }
    }

    pub fn info(&self, at_ms: u64) -> ErrorInfo {
        ErrorInfo { code: self.code().to_string(), message: self.message(), at_ms }
    }
}

/// One read as the incoming-data view lists it. The serial number is never in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub t_ms: u64,
    pub read: Read,
    pub ok: bool,
    /// The error code of a failed read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// How long it took, ms.
    pub took_ms: u64,
    /// The values read (parsed; unknown fields under `raw`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<Value>,
}

/// A connector's status now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Status {
    pub state: State,
    /// The last read that worked.
    pub last_contact_ms: Option<u64>,
    pub last_error: Option<ErrorInfo>,
    /// Since when reads fail (the first failure in a row).
    pub failing_since_ms: Option<u64>,
    pub vitals: Option<Vitals>,
    pub vitals_ms: Option<u64>,
    pub lifetime: Option<Lifetime>,
    pub lifetime_ms: Option<u64>,
    pub wifi: Option<Wifi>,
    pub wifi_ms: Option<u64>,
    pub firmware_version: Option<String>,
    /// The session going on now (without its curve).
    pub session: Option<Session>,
    /// Reads sent and failed since the start (the connections overview counts what grows).
    pub reads: u64,
    pub errors: u64,
    /// The wait before the next read, s, and when it is.
    pub pace_s: u64,
    pub next_ms: Option<u64>,
}

pub(crate) struct Shared {
    pub status: Mutex<Status>,
    pub ring: Mutex<VecDeque<Reading>>,
    /// The session going on with its whole curve, as the last good read left it: what a stop writes
    /// ([`Poller::flush`]).
    pub open: Mutex<Option<Session>>,
    pub wake: Notify,
    /// An admin's "Pull now" ([`crate::Service::pull`]).
    pub pull: Mutex<PullDesk>,
}

/// The pull of one connector: since when one waits for a read, and the last one's outcome.
#[derive(Debug, Default)]
pub(crate) struct PullDesk {
    pub started_ms: Option<u64>,
    pub last: Option<crate::Pulled>,
}

impl Shared {
    pub fn new() -> Shared {
        Shared {
            status: Mutex::new(Status::default()),
            ring: Mutex::new(VecDeque::new()),
            open: Mutex::new(None),
            wake: Notify::new(),
            pull: Mutex::new(PullDesk::default()),
        }
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// One read of `read` from `host`, its answer's body checked.
pub async fn fetch(http: &Http, host: &str, read: Read) -> Result<hyper::body::Bytes, ReadError> {
    let a = http.get(host, read).await.map_err(ReadError::Http)?;
    match a.status {
        200 => Ok(a.body),
        404 => Err(ReadError::NoApi),
        s => Err(ReadError::Status(s)),
    }
}

/// The connector's id in [`model::feed`] (the connections overview's).
pub fn feed_id(id: &str) -> String {
    format!("wall_connector:{id}")
}

/// Values of one read the connection's feed shows, at most.
const FEED_VALUES: usize = 12;

/// A read as the connection's feed ([`model::feed`]) keeps it: its kind, how it went and how long it took, and a few
/// of its numbers and yes/no values (never a text: no serial number, network name or address).
fn feed_entry<T>(
    t0: u64,
    read: Read,
    r: &Result<T, ReadError>,
    took_ms: u64,
    vals: Option<&Value>,
) -> model::feed::Entry {
    let mut e = model::feed::Entry::new(t0, read.word()).ok(r.is_ok()).field("took_ms", took_ms);
    match r {
        Ok(_) => e = e.status(Some(200)),
        Err(err) => {
            e = e.code(err.code()).message(err.message());
            if let ReadError::Status(s) = err {
                e = e.status(Some(*s));
            }
        }
    }
    if let Some(Value::Object(m)) = vals {
        let kept = m.iter().filter(|(k, v)| {
            (v.is_number() || v.is_boolean()) && !k.to_ascii_lowercase().contains("serial") && !k.contains("mac")
        });
        for (k, v) in kept.take(FEED_VALUES) {
            e = e.field(k, v.clone());
        }
    }
    e
}

/// The values of a read for the ring, the serial number left out.
fn values<T: Serialize>(t: &T) -> Option<Value> {
    let mut v = serde_json::to_value(t).ok()?;
    if let Value::Object(m) = &mut v {
        m.remove("serial_number");
        if let Some(Value::Object(raw)) = m.get_mut("raw") {
            raw.retain(|k, _| !k.to_ascii_lowercase().contains("serial"));
        }
    }
    Some(v)
}

pub(crate) struct Poller {
    pub id: String,
    pub store: Store,
    pub http: Http,
    pub pace: Pace,
    pub shared: Arc<Shared>,
}

impl Poller {
    fn ring(&self, r: Reading) {
        let mut ring = lock(&self.shared.ring);
        ring.push_back(r);
        while ring.len() > RING {
            ring.pop_front();
        }
    }

    /// `read`, kept in the ring, parsed by `parse`.
    async fn read<T: Serialize>(
        &self,
        host: &str,
        read: Read,
        parse: impl Fn(&[u8]) -> Result<T, ParseError>,
    ) -> Result<T, ReadError> {
        let t0 = now_ms();
        let started = Instant::now();
        let r = fetch(&self.http, host, read).await.and_then(|b| parse(&b).map_err(ReadError::Parse));
        let took_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        {
            let mut st = lock(&self.shared.status);
            st.reads += 1;
            if r.is_err() {
                st.errors += 1;
            }
        }
        let vals = r.as_ref().ok().and_then(values);
        model::feed::push(&feed_id(&self.id), feed_entry(t0, read, &r, took_ms, vals.as_ref()));
        self.ring(Reading {
            t_ms: t0,
            read,
            ok: r.is_ok(),
            error: r.as_ref().err().map(|e| e.code().to_string()),
            took_ms,
            values: vals,
        });
        r
    }

    fn failed(&self, e: &ReadError, at: u64) {
        let mut st = lock(&self.shared.status);
        st.state = e.state();
        st.last_error = Some(e.info(at));
        st.failing_since_ms.get_or_insert(at);
    }

    /// Its settings could not be read, the `n`th time in a row: the status says so (nothing is asked of the connector
    /// without them), logged once. The wait before they are read again: as after a failed read, at most
    /// [`Pace::idle`].
    fn settings_unread(&self, e: &StoreError, n: u32) -> Duration {
        if n == 1 {
            tracing::warn!(connector = %self.id, "wall connector settings not read, trying again: {e}");
        }
        let wait = self.pace.after_error(n).min(self.pace.idle);
        let at = now_ms();
        let mut st = lock(&self.shared.status);
        st.state = State::Error;
        st.last_error = Some(ErrorInfo {
            code: "storage".to_string(),
            message: format!("The server could not read its own settings of this Wall Connector: {e}."),
            at_ms: at,
        });
        st.failing_since_ms.get_or_insert(at);
        st.pace_s = wait.as_secs();
        st.next_ms = Some(at + wait.as_millis() as u64);
        wait
    }

    /// Runs until the task is stopped.
    pub async fn run(self) {
        let mut builder: Option<Builder> = None;
        let mut errors: u32 = 0;
        // failed reads of its settings, in a row
        let mut unread: u32 = 0;
        let mut last_slow: Option<Instant> = None;
        let mut last_wifi: Option<Instant> = None;
        let mut last_saved: Option<Instant> = None;
        let mut steady = Steady::default();
        // (a server that kept a sensor's filler as a session's hottest puts its log right by itself)
        match self.store.mend(&self.id) {
            Ok(true) => {
                tracing::info!(connector = %self.id, "wall connector log: temperatures that are no reading taken out")
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(connector = %self.id, "wall connector log not mended: {e}"),
        }
        loop {
            // (a removal stops the task itself: settings that can't be read, or are missing, are so only for a moment)
            let c = match self.store.get(&self.id) {
                Ok(c) => c,
                Err(e) => {
                    unread = unread.saturating_add(1);
                    let wait = self.settings_unread(&e, unread);
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = self.shared.wake.notified() => {}
                    }
                    continue;
                }
            };
            if unread > 0 {
                unread = 0;
                tracing::info!(connector = %self.id, "wall connector settings read again");
            }
            if c.paused {
                // what comes after a pause is not known to be the same plug-in: the open session ends at its last
                // reading (one loaded from the store too)
                let b = builder.get_or_insert_with(|| self.builder());
                *lock(&self.shared.open) = None;
                if let Some(s) = b.close() {
                    self.save(&s);
                }
                {
                    let mut st = lock(&self.shared.status);
                    st.session = None;
                    st.state = State::Paused;
                    st.next_ms = None;
                }
                self.shared.wake.notified().await;
                continue;
            }
            let restored = builder.is_none();
            let b = builder.get_or_insert_with(|| self.builder());
            if restored {
                // the session the store held open is the connector's until a reading says otherwise: it is the
                // session going on from the start (before the first good read), so what tells its car (the cars
                // charging now) can already be laid over it. Only while it is no older than a gap: a session whose
                // last reading is older is ended by the first good read (it is not the plug-in going on), so the
                // cars charging now are not laid over it, nor written down for it
                lock(&self.shared.status).session = b
                    .open()
                    .filter(|s| now_ms().saturating_sub(s.last_ms) <= crate::session::GAP_MS)
                    .map(Session::summary);
            }
            // (the part number is read after the first vitals, so a new connector's first readings are counted by
            // the voltages alone)
            b.set_market(c.market());
            let now = now_ms();
            let wait = match self.read(&c.host, Read::Vitals, Vitals::parse).await {
                Ok(mut v) => {
                    errors = 0;
                    let at = now_ms();
                    steady.apply(at, &mut v);
                    let step = b.feed(at, &v);
                    // (before anything is written: a stop meanwhile writes no session that has just ended as open)
                    *lock(&self.shared.open) = b.open().cloned();
                    let to_save = match step {
                        Step::Ended(s) => Some(*s),
                        Step::Started => b.open().cloned(),
                        Step::Replaced(old) => {
                            self.save(&old);
                            b.open().cloned()
                        }
                        Step::Same => b.open().filter(|_| due(last_saved, SAVE_OPEN)).cloned(),
                    };
                    if let Some(s) = to_save {
                        last_saved = Some(Instant::now());
                        self.save(&s);
                    }
                    {
                        let mut st = lock(&self.shared.status);
                        st.state = State::Ok;
                        st.last_contact_ms = Some(at);
                        st.failing_since_ms = None;
                        st.vitals = Some(v.clone());
                        st.vitals_ms = Some(at);
                        st.session = b.open().map(Session::summary);
                    }
                    // the slower reads, while it answers
                    if due(last_slow, self.pace.slow) {
                        last_slow = Some(Instant::now());
                        self.slow(&c.host).await;
                    }
                    if due(last_wifi, self.pace.wifi) {
                        last_wifi = Some(Instant::now());
                        if let Ok(w) = self.read(&c.host, Read::WifiStatus, Wifi::parse).await {
                            let mut st = lock(&self.shared.status);
                            st.wifi = Some(w);
                            st.wifi_ms = Some(now_ms());
                        }
                    }
                    self.pace.after_ok(&v)
                }
                Err(e) => {
                    errors = errors.saturating_add(1);
                    self.failed(&e, now);
                    if e == ReadError::NoApi { self.pace.no_api } else { self.pace.after_error(errors) }
                }
            };
            {
                let mut st = lock(&self.shared.status);
                st.pace_s = wait.as_secs();
                st.next_ms = Some(now_ms() + wait.as_millis() as u64);
            }
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.shared.wake.notified() => {}
            }
        }
    }

    /// The builder of this connector, with its open session from the store (after a restart). As saved: what the poller
    /// writes again is what it read, not the session as a part number reads it ([`Store::sessions`]).
    fn builder(&self) -> Builder {
        let open = self.store.sessions_saved(&self.id).ok().and_then(|s| s.into_iter().last());
        Builder::new(&self.id, open)
    }

    fn save(&self, s: &Session) {
        if let Err(e) = self.store.put_session(s) {
            tracing::warn!(connector = %self.id, "wall connector session not saved: {e}");
        }
    }

    /// Writes the open session (on a stop): its totals and its curve up to the last good read. Nothing when none was
    /// read since the start (it is as it was saved).
    pub fn flush(shared: &Shared, store: &Store) {
        let open = lock(&shared.open).take();
        if let Some(s) = open
            && let Err(e) = store.put_session(&s)
        {
            tracing::warn!(connector = %s.connector, "wall connector session not saved: {e}");
        }
    }

    /// The version and the lifetime totals.
    async fn slow(&self, host: &str) {
        if let Ok(v) = self.read(host, Read::Version, Version::parse).await {
            lock(&self.shared.status).firmware_version = v.firmware_version.clone();
            let _ = self.store.note(&self.id, |c| {
                c.identity.firmware_version = v.firmware_version.clone();
                c.identity.part_number = v.part_number.clone();
                if v.serial_number.is_some() {
                    c.identity.serial_number = v.serial_number.clone();
                }
            });
        }
        if let Ok(l) = self.read(host, Read::Lifetime, Lifetime::parse).await {
            if let Some(n) = l.thermal_foldbacks {
                let _ = self.store.note(&self.id, |c| c.count_foldbacks(n, now_ms()));
            }
            let mut st = lock(&self.shared.status);
            st.lifetime = Some(l);
            st.lifetime_ms = Some(now_ms());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_seconds_in_a_session_a_minute_otherwise() {
        let p = Pace::default();
        let on = Vitals { vehicle_connected: Some(true), ..Vitals::default() };
        let closed = Vitals { contactor_closed: Some(true), ..Vitals::default() };
        assert_eq!(p.after_ok(&on), Duration::from_secs(5));
        assert_eq!(p.after_ok(&closed), Duration::from_secs(5));
        assert_eq!(p.after_ok(&Vitals::default()), Duration::from_secs(60));
    }

    #[test]
    fn errors_back_off_up_to_the_most() {
        let p = Pace::default();
        assert_eq!(p.after_error(1), Duration::from_secs(10));
        assert_eq!(p.after_error(2), Duration::from_secs(20));
        assert_eq!(p.after_error(4), Duration::from_secs(80));
        assert_eq!(p.after_error(30), Duration::from_secs(600));
    }

    #[test]
    fn the_feed_keeps_numbers_and_yes_or_no_never_a_text() {
        let vals = serde_json::json!({ "grid_v": 241.2, "vehicle_connected": true, "ssid": "home-net",
                                       "serial_number": "X", "raw": { "a": 1 }, "firmware_version": "23.1" });
        let r: Result<(), ReadError> = Ok(());
        let e = feed_entry(5, Read::Vitals, &r, 40, Some(&vals));
        model::feed::push("test:wc", e);
        let p = model::feed::page("test:wc", &model::feed::Query { limit: 5, ..Default::default() }, 10);
        let f = &p.items[0].fields;
        assert_eq!(
            (f["grid_v"].as_f64(), f["vehicle_connected"].as_bool(), f["took_ms"].as_u64()),
            (Some(241.2), Some(true), Some(40))
        );
        assert!(f.get("ssid").is_none() && f.get("serial_number").is_none() && f.get("raw").is_none());
        assert_eq!((p.items[0].kind.as_str(), p.items[0].status), ("vitals", Some(200)));
        let bad: Result<(), ReadError> = Err(ReadError::Status(503));
        model::feed::push("test:wc", feed_entry(6, Read::Lifetime, &bad, 7, None));
        let p = model::feed::page("test:wc", &model::feed::Query { limit: 5, ..Default::default() }, 10);
        assert_eq!(
            (p.items[0].ok, p.items[0].status, p.items[0].code.as_deref()),
            (false, Some(503), Some("http_status"))
        );
        model::feed::forget("test:wc");
    }

    #[test]
    fn the_ring_never_holds_a_serial() {
        let v = Version::parse(br#"{"firmware_version": "1.2.3", "serial_number": "X", "serial_extra": "Y"}"#).unwrap();
        let out = values(&v).unwrap();
        assert!(!out.to_string().contains("serial"), "{out}");
    }
}
