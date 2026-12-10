//! The built-in MQTT broker: MQTT 3.1.1 over TLS on the web port, off until an admin turns it on
//! (`resources::mqtt_broker`). Written by hand (no broker crate): [`codec`] the packets, [`topic`] the names and
//! filters, [`acl`] what each login may do, `session` one connection.
//!
//! - **Spoken:** QoS 0 and 1 (QoS 2 closes the connection), retained messages, the last will, keepalive. A
//!   `clean_session` of 0 is taken as 1: no session is kept after a connection ends (CONNACK says no session
//!   present). A client id in use by the same login takes the old connection over (its will is published); another
//!   login's is refused (CONNACK 2).
//! - **Signed in:** every client gives a login's user name and password ([`Login`]: only the password's SHA-256 is
//!   kept, compared in constant time; an unknown name takes the same path). A wrong one waits [`Limits::fail_delay`]
//!   before CONNACK 4; an address (an IPv6 /64) with [`Limits::auth_fails_per_min`] failures in the last minute is
//!   refused (CONNACK 5) without its password being looked at.
//! - **Access** is checked on every SUBSCRIBE and PUBLISH ([`acl::Access`]); a PUBLISH refused is dropped and
//!   counted (QoS 1 still gets its PUBACK, so a client does not send it again forever), a SUBSCRIBE refused gets
//!   `0x80`.
//! - **Limits** ([`Limits`]): packet size, clients, sessions per login, subscriptions, retained topics and bytes, the
//!   outgoing queue per client (messages beyond it dropped and counted; a client whose queue stays full is closed),
//!   messages in flight, and each client's publish rate (over it: dropped and counted).
//! - **Memory only:** sessions, subscriptions, retained messages and the counters; nothing is written anywhere. A
//!   restart forgets the retained messages (the CAN Bridge sends its status every 10 s; Sentry Mate's own topics are
//!   published again).

pub mod acl;
pub mod codec;
mod session;
pub mod topic;

use acl::Access;
use bytes::Bytes;
use codec::Will;
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

/// The broker's limits ([`Limits::default`] is what the server uses; the tests make them small).
#[derive(Debug, Clone)]
pub struct Limits {
    /// The longest packet a client may send (its remaining length).
    pub max_packet: usize,
    pub max_clients: usize,
    pub sessions_per_login: usize,
    pub subs_per_client: usize,
    pub client_id_max: usize,
    pub retained_max: usize,
    pub retained_bytes: usize,
    /// Retained messages one login's clients may keep (their topics and bytes); the clients of every login together
    /// keep at most half of [`Limits::retained_max`] and [`Limits::retained_bytes`], so the rest stays for Sentry
    /// Mate's own topics.
    pub retained_per_login: usize,
    pub retained_bytes_per_login: usize,
    /// Messages and bytes waiting to go out to one client, at most.
    pub queue_len: usize,
    pub queue_bytes: usize,
    /// A client whose queue stayed full this long is closed.
    pub queue_full_close: Duration,
    /// QoS 1 messages sent to a client and not acknowledged yet, at most (the rest wait).
    pub inflight: usize,
    /// Each client's publish rate: messages and bytes per second, and the bursts. A retained message counts in the
    /// bytes only, so a status is never dropped for the message count.
    pub rate_msgs: f64,
    pub burst_msgs: f64,
    pub rate_bytes: f64,
    pub burst_bytes: f64,
    /// The CONNECT comes within this of the TLS handshake.
    pub connect_wait: Duration,
    /// A client with keepalive 0 is closed after this long without a packet.
    pub idle_cap: Duration,
    /// Sign-in failures per address in the last minute that refuse its next tries.
    pub auth_fails_per_min: u32,
    /// The wait before a refusal for a wrong login.
    pub fail_delay: Duration,
    /// A write to a client that takes longer closes it.
    pub write_wait: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_packet: 64 * 1024,
            max_clients: 32,
            sessions_per_login: 4,
            subs_per_client: 32,
            client_id_max: 64,
            retained_max: 4096,
            retained_bytes: 8 << 20,
            retained_per_login: 1024,
            retained_bytes_per_login: 2 << 20,
            queue_len: 1024,
            queue_bytes: 1 << 20,
            queue_full_close: Duration::from_secs(30),
            inflight: 32,
            // (the CAN Bridge with no signal filter sends every changed signal twice, signal/ and json/, up to 2 Hz
            // each: thousands a second on a busy bus)
            rate_msgs: 12_000.0,
            burst_msgs: 24_000.0,
            rate_bytes: 4.0 * 1024.0 * 1024.0,
            burst_bytes: 8.0 * 1024.0 * 1024.0,
            connect_wait: Duration::from_secs(10),
            idle_cap: Duration::from_secs(600),
            auth_fails_per_min: 10,
            fail_delay: Duration::from_secs(1),
            write_wait: Duration::from_secs(30),
        }
    }
}

/// A login clients sign in with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    pub id: String,
    pub username: String,
    /// SHA-256 of the password (generated, 256 random bits: a slow hash adds nothing).
    pub password_sha256: [u8; 32],
    pub access: Access,
}

/// Something that happened, for the connection's list of what came in (no password, ever).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// `connected`, `disconnected`, `refused`, `publish_refused`, `subscribe_refused`.
    pub kind: &'static str,
    pub ok: bool,
    /// A short code: the CONNACK refusal (`bad_login`, `throttled`, `off`, `not_allowed`, `full`, `bad_client_id`,
    /// `bad_protocol`) or why it ended (`disconnect`, `lost`, `timeout`, `protocol_error`, `taken_over`, `removed`,
    /// `turned_off`, `too_slow`).
    pub code: Option<&'static str>,
    pub login: Option<String>,
    pub client_id: Option<String>,
    pub ip: Option<IpAddr>,
    pub topic: Option<String>,
}

/// A client connected now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInfo {
    pub login: String,
    pub username: String,
    pub client_id: String,
    pub ip: IpAddr,
    pub since_ms: u64,
    pub subs: usize,
}

/// The broker as it stands ([`Broker::snapshot`]).
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub enabled: bool,
    pub clients: Vec<ClientInfo>,
    pub retained: usize,
    pub retained_bytes: usize,
    /// Messages published to the broker (by clients and by Sentry Mate) since the start.
    pub messages_in: u64,
    /// Messages sent to clients since the start.
    pub messages_out: u64,
    /// Messages published in the last minute.
    pub messages_per_min: u64,
    /// Messages not sent to a client whose queue was full.
    pub dropped_queue: u64,
    /// Messages dropped for a client's publish rate.
    pub dropped_rate: u64,
    pub refused_publish: u64,
    pub refused_subscribe: u64,
    pub auth_failures: u64,
    pub connects: u64,
    /// The last refusal or error: (code, words, when).
    pub last_error: Option<(String, String, u64)>,
}

/// Why a connection was told to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum KillWhy {
    None = 0,
    TakenOver = 1,
    Removed = 2,
    Off = 3,
    TooSlow = 4,
}

struct Kill {
    notify: Notify,
    why: AtomicU8,
}

impl Kill {
    fn new() -> Arc<Kill> {
        Arc::new(Kill { notify: Notify::new(), why: AtomicU8::new(KillWhy::None as u8) })
    }

    fn fire(&self, why: KillWhy) {
        let _ = self.why.compare_exchange(KillWhy::None as u8, why as u8, Ordering::SeqCst, Ordering::SeqCst);
        self.notify.notify_one();
    }

    fn why(&self) -> KillWhy {
        match self.why.load(Ordering::SeqCst) {
            1 => KillWhy::TakenOver,
            2 => KillWhy::Removed,
            3 => KillWhy::Off,
            4 => KillWhy::TooSlow,
            _ => KillWhy::None,
        }
    }
}

/// A message on its way to one client.
#[derive(Debug, Clone)]
struct Out {
    topic: Arc<str>,
    payload: Bytes,
    qos: u8,
    retain: bool,
    /// Counted in the client's queued bytes (the queue's, not the retained messages a SUBSCRIBE sends).
    counted: bool,
}

struct Sess {
    conn: u64,
    login: String,
    username: String,
    ip: IpAddr,
    since_ms: u64,
    subs: Vec<(String, u8)>,
    tx: mpsc::Sender<Out>,
    queued: Arc<AtomicUsize>,
    full_since: Option<Instant>,
    will: Option<Will>,
    kill: Arc<Kill>,
}

/// A retained message: its payload, QoS, and the login whose client published it (`None`: Sentry Mate's own).
struct Kept {
    payload: Bytes,
    qos: u8,
    owner: Option<String>,
}

#[derive(Default)]
struct State {
    next: u64,
    sessions: HashMap<String, Sess>,
    retained: BTreeMap<String, Kept>,
    retained_bytes: usize,
    /// Retained messages (count, bytes) per login, and of every login's clients together.
    owned: HashMap<String, (usize, usize)>,
    clients_owned: (usize, usize),
}

#[derive(Default)]
struct Counters {
    messages_in: AtomicU64,
    messages_out: AtomicU64,
    dropped_queue: AtomicU64,
    dropped_rate: AtomicU64,
    refused_publish: AtomicU64,
    refused_subscribe: AtomicU64,
    auth_failures: AtomicU64,
    connects: AtomicU64,
}

type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;
type NoteSink = Arc<dyn Fn(Note) + Send + Sync>;

/// The broker (shared: `Arc<Broker>`).
pub struct Broker {
    limits: Limits,
    enabled: AtomicBool,
    logins: RwLock<Arc<Vec<Login>>>,
    state: Mutex<State>,
    counters: Counters,
    /// Messages published per second of the clock, the last 60 seconds: (second, count).
    per_second: Mutex<[(u64, u64); 60]>,
    fails: Mutex<HashMap<IpAddr, Vec<Instant>>>,
    clock: RwLock<Clock>,
    notes: RwLock<Option<NoteSink>>,
    last_error: Mutex<Option<(String, String, u64)>>,
    /// Connections being served ([`Broker::serve`]), however their sessions stand.
    serving: AtomicUsize,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn system_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Why a CONNECT was refused: its CONNACK code, whether the answer waits first, and a code for the list.
pub(crate) struct Refusal {
    pub code: u8,
    pub delay: bool,
    pub why: &'static str,
}

/// A CONNECT taken: what its connection works with.
pub(crate) struct Admitted {
    conn: u64,
    client_id: String,
    login: Login,
    rx: mpsc::Receiver<Out>,
    queued: Arc<AtomicUsize>,
    kill: Arc<Kill>,
}

impl Broker {
    pub fn new(limits: Limits) -> Arc<Broker> {
        Arc::new(Broker {
            limits,
            enabled: AtomicBool::new(false),
            logins: RwLock::new(Arc::new(Vec::new())),
            state: Mutex::new(State::default()),
            counters: Counters::default(),
            per_second: Mutex::new([(0, 0); 60]),
            fails: Mutex::new(HashMap::new()),
            clock: RwLock::new(Arc::new(system_ms)),
            notes: RwLock::new(None),
            last_error: Mutex::new(None),
            serving: AtomicUsize::new(0),
        })
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// The clock the times it gives are read from (ms since 1970; the server's clock).
    pub fn set_clock(&self, clock: Arc<dyn Fn() -> u64 + Send + Sync>) {
        *self.clock.write().unwrap_or_else(|p| p.into_inner()) = clock;
    }

    fn now_ms(&self) -> u64 {
        let c = self.clock.read().unwrap_or_else(|p| p.into_inner()).clone();
        c()
    }

    /// Where what happens is told ([`Note`]).
    pub fn set_notes(&self, sink: Arc<dyn Fn(Note) + Send + Sync>) {
        *self.notes.write().unwrap_or_else(|p| p.into_inner()) = Some(sink);
    }

    fn note(&self, n: Note) {
        let sink = self.notes.read().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(s) = sink {
            s(n);
        }
    }

    fn error(&self, code: &str, words: String) {
        *lock(&self.last_error) = Some((code.to_string(), words, self.now_ms()));
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// Turns it on or off. Off closes every connection (no will is published) and forgets the retained messages.
    pub fn set_enabled(&self, on: bool) {
        if on {
            self.enabled.store(true, Ordering::SeqCst);
        } else {
            self.turn_off_with(&[], &Bytes::new());
        }
    }

    /// Turns it off as [`Broker::set_enabled`] does, each of `topics` that holds a retained message other than
    /// `last` (and not an empty one) published as `last` first, in the same step (nothing published after it but
    /// before the connections are told to close): their clients get it before they close
    /// ([`session`]: a connection turned off sends what was queued for it first). Sentry Mate's CAN topics' status
    /// goes `offline` so as the broker is turned off or the server stops.
    pub fn turn_off_with(&self, topics: &[String], last: &Bytes) {
        let mut st = lock(&self.state);
        let was = self.enabled.swap(false, Ordering::SeqCst);
        if was {
            for t in topics {
                let held = st.retained.get(t.as_str()).is_some_and(|k| !k.payload.is_empty() && k.payload != *last);
                if held && topic::valid_name(t) {
                    self.publish_locked(&mut st, t, last.clone(), 0, true, None);
                }
            }
            for (_, s) in st.sessions.drain() {
                s.kill.fire(KillWhy::Off);
            }
            st.retained.clear();
            st.retained_bytes = 0;
            st.owned.clear();
            st.clients_owned = (0, 0);
        }
    }

    /// The logins clients may sign in with. A login removed, or changed (its password or access), has its
    /// connections closed now (no will), and the retained messages under a removed bridge login's prefix go.
    pub fn set_logins(&self, logins: Vec<Login>) {
        let old = std::mem::replace(&mut *self.logins.write().unwrap_or_else(|p| p.into_inner()), Arc::new(logins));
        let new = self.logins.read().unwrap_or_else(|p| p.into_inner()).clone();
        let gone: Vec<&Login> = old.iter().filter(|o| !new.iter().any(|n| n == *o)).collect();
        if gone.is_empty() {
            return;
        }
        let mut st = lock(&self.state);
        let ids: Vec<String> = gone.iter().map(|l| l.id.clone()).collect();
        let kicked: Vec<String> =
            st.sessions.iter().filter(|(_, s)| ids.contains(&s.login)).map(|(c, _)| c.clone()).collect();
        for c in kicked {
            if let Some(s) = st.sessions.remove(&c) {
                s.kill.fire(KillWhy::Removed);
            }
        }
        for l in gone {
            let still = new.iter().any(|n| n.id == l.id && n.access == l.access);
            if let (Access::Bridge { prefix }, false) = (&l.access, still) {
                Self::drop_retained_locked(&mut st, prefix);
            }
        }
    }

    fn drop_retained_locked(st: &mut State, prefix: &str) {
        let drop: Vec<String> = st.retained.keys().filter(|t| topic::name_within(t, prefix)).cloned().collect();
        for t in drop {
            Self::unretain_locked(st, &t);
        }
    }

    /// Takes a retained message out (and out of its login's count).
    fn unretain_locked(st: &mut State, topic: &str) -> Option<Kept> {
        let k = st.retained.remove(topic)?;
        let len = k.payload.len() + topic.len();
        st.retained_bytes = st.retained_bytes.saturating_sub(len);
        if let Some(o) = &k.owner {
            if let Some(c) = st.owned.get_mut(o) {
                *c = (c.0.saturating_sub(1), c.1.saturating_sub(len));
                if c.0 == 0 {
                    st.owned.remove(o);
                }
            }
            st.clients_owned = (st.clients_owned.0.saturating_sub(1), st.clients_owned.1.saturating_sub(len));
        }
        Some(k)
    }

    fn put_retained_locked(st: &mut State, topic: &str, k: Kept) {
        let len = k.payload.len() + topic.len();
        st.retained_bytes += len;
        if let Some(o) = &k.owner {
            let c = st.owned.entry(o.clone()).or_default();
            *c = (c.0 + 1, c.1 + len);
            st.clients_owned = (st.clients_owned.0 + 1, st.clients_owned.1 + len);
        }
        st.retained.insert(topic.to_string(), k);
    }

    /// Forgets the retained messages on `prefix` and under it.
    pub fn clear_retained(&self, prefix: &str) {
        Self::drop_retained_locked(&mut lock(&self.state), prefix);
    }

    /// The retained message of a topic (tests, and the page's preview).
    pub fn retained(&self, topic: &str) -> Option<Bytes> {
        lock(&self.state).retained.get(topic).map(|k| k.payload.clone())
    }

    /// Sentry Mate's own message: published without a login (no access check), QoS 0. Nothing while it is off; `false`
    /// for a topic it does not take.
    pub fn publish_internal(&self, topic: &str, payload: Bytes, retain: bool) -> bool {
        if !topic::valid_name(topic) {
            return false;
        }
        let mut st = lock(&self.state);
        // (looked at under the lock: never published after a turn off took it)
        if !self.enabled() {
            return false;
        }
        self.publish_locked(&mut st, topic, payload, 0, retain, None);
        true
    }

    fn count_second(&self) {
        let sec = self.now_ms() / 1000;
        let mut ring = lock(&self.per_second);
        let slot = &mut ring[(sec % 60) as usize];
        if slot.0 != sec {
            *slot = (sec, 0);
        }
        slot.1 += 1;
    }

    /// Stores (retain) and sends a message to every client subscribed to it (each at the lower of the message's and
    /// its subscription's QoS). `owner`: the login whose client published it (`None`: Sentry Mate's own).
    fn publish_locked(&self, st: &mut State, topic: &str, payload: Bytes, qos: u8, retain: bool, owner: Option<&str>) {
        self.counters.messages_in.fetch_add(1, Ordering::Relaxed);
        self.count_second();
        if retain {
            self.retain_locked(st, topic, &payload, qos, owner);
        }
        let shared: Arc<str> = Arc::from(topic);
        let now = Instant::now();
        let mut slow = Vec::new();
        for (cid, s) in st.sessions.iter_mut() {
            let Some(q) = s.subs.iter().filter(|(f, _)| topic::matches(f, topic)).map(|(_, q)| *q).max() else {
                continue;
            };
            let len = payload.len() + topic.len();
            let over_bytes = s.queued.load(Ordering::Relaxed) + len > self.limits.queue_bytes;
            let sent = !over_bytes
                && s.tx
                    .try_send(Out {
                        topic: shared.clone(),
                        payload: payload.clone(),
                        qos: q.min(qos),
                        retain: false,
                        counted: true,
                    })
                    .is_ok();
            if sent {
                s.queued.fetch_add(len, Ordering::Relaxed);
                s.full_since = None;
            } else {
                self.counters.dropped_queue.fetch_add(1, Ordering::Relaxed);
                let since = *s.full_since.get_or_insert(now);
                if now.duration_since(since) >= self.limits.queue_full_close {
                    slow.push(cid.clone());
                }
            }
        }
        for cid in slow {
            if let Some(s) = st.sessions.remove(&cid) {
                s.kill.fire(KillWhy::TooSlow);
                // (its will goes as for a connection lost)
                if let Some(w) = s.will {
                    self.publish_locked(st, &w.topic, w.payload, w.qos, w.retain, Some(&s.login));
                }
            }
        }
    }

    /// Keeps (or, empty, deletes) a topic's retained message, within the limits: all of them, every login's clients'
    /// together, and the publishing login's own ([`Limits::retained_per_login`]). One that does not fit is not kept
    /// (the one kept before stays).
    fn retain_locked(&self, st: &mut State, topic: &str, payload: &Bytes, qos: u8, owner: Option<&str>) {
        let old = Self::unretain_locked(st, topic);
        if payload.is_empty() {
            return;
        }
        let l = &self.limits;
        let len = payload.len() + topic.len();
        let fits = st.retained.len() < l.retained_max
            && st.retained_bytes + len <= l.retained_bytes
            && owner.is_none_or(|o| {
                let mine = st.owned.get(o).copied().unwrap_or_default();
                mine.0 < l.retained_per_login
                    && mine.1 + len <= l.retained_bytes_per_login
                    && st.clients_owned.0 < l.retained_max / 2
                    && st.clients_owned.1 + len <= l.retained_bytes / 2
            });
        if fits {
            let k = Kept { payload: payload.clone(), qos, owner: owner.map(str::to_string) };
            Self::put_retained_locked(st, topic, k);
        } else {
            if let Some(k) = old {
                Self::put_retained_locked(st, topic, k);
            }
            self.error("retained_full", format!("No more retained messages are kept: {topic} was not."));
        }
    }

    /// The broker as it stands.
    pub fn snapshot(&self) -> Status {
        let st = lock(&self.state);
        let logins = self.logins.read().unwrap_or_else(|p| p.into_inner()).clone();
        let mut clients: Vec<ClientInfo> = st
            .sessions
            .iter()
            .map(|(cid, s)| ClientInfo {
                login: s.login.clone(),
                username: logins
                    .iter()
                    .find(|l| l.id == s.login)
                    .map_or_else(|| s.username.clone(), |l| l.username.clone()),
                client_id: cid.clone(),
                ip: s.ip,
                since_ms: s.since_ms,
                subs: s.subs.len(),
            })
            .collect();
        clients.sort_by(|a, b| (a.since_ms, &a.client_id).cmp(&(b.since_ms, &b.client_id)));
        let sec = self.now_ms() / 1000;
        let per_min = lock(&self.per_second).iter().filter(|(s, _)| *s + 60 > sec && *s <= sec).map(|(_, n)| n).sum();
        let c = &self.counters;
        Status {
            enabled: self.enabled(),
            clients,
            retained: st.retained.len(),
            retained_bytes: st.retained_bytes,
            messages_in: c.messages_in.load(Ordering::Relaxed),
            messages_out: c.messages_out.load(Ordering::Relaxed),
            messages_per_min: per_min,
            dropped_queue: c.dropped_queue.load(Ordering::Relaxed),
            dropped_rate: c.dropped_rate.load(Ordering::Relaxed),
            refused_publish: c.refused_publish.load(Ordering::Relaxed),
            refused_subscribe: c.refused_subscribe.load(Ordering::Relaxed),
            auth_failures: c.auth_failures.load(Ordering::Relaxed),
            connects: c.connects.load(Ordering::Relaxed),
            last_error: lock(&self.last_error).clone(),
        }
    }

    /// Serves one connection (after the web port told MQTT from HTTP, over TLS) until it ends. `on_auth` is called
    /// once its CONNECT is taken (the web port then keeps the connection as a signed-in one).
    pub async fn serve<S>(self: &Arc<Self>, stream: S, ip: IpAddr, on_auth: impl FnOnce())
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        /// (counted down however the connection ends, even dropped from outside)
        struct Serving<'a>(&'a AtomicUsize);
        impl Drop for Serving<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.serving.fetch_add(1, Ordering::SeqCst);
        let _serving = Serving(&self.serving);
        session::run(self.clone(), stream, ip, on_auth).await;
    }

    /// Waits, at most `wait`, until no connection is served any more (after a turn off: each sent what was queued for
    /// it and closed). Whether none is.
    pub async fn connections_closed(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        while self.serving.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        true
    }

    /// Whether `ip` failed to sign in too often lately (and forgets failures older than a minute).
    fn throttled(&self, ip: IpAddr) -> bool {
        let key = crate::policy::address_key(ip);
        let mut f = lock(&self.fails);
        let now = Instant::now();
        if f.len() > 10_000 {
            f.retain(|_, v| v.iter().any(|t| now.duration_since(*t) < Duration::from_secs(60)));
        }
        let Some(v) = f.get_mut(&key) else { return false };
        v.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        v.len() >= self.limits.auth_fails_per_min as usize
    }

    fn failed_from(&self, ip: IpAddr) {
        let key = crate::policy::address_key(ip);
        lock(&self.fails).entry(key).or_default().push(Instant::now());
        self.counters.auth_failures.fetch_add(1, Ordering::Relaxed);
    }

    /// The login a user name and password are (the same work for an unknown name).
    fn check_login(&self, user: Option<&str>, pass: Option<&[u8]>) -> Option<Login> {
        use sha2::Digest;
        use subtle::ConstantTimeEq;
        let logins = self.logins.read().unwrap_or_else(|p| p.into_inner()).clone();
        let hash: [u8; 32] = sha2::Sha256::digest(pass.unwrap_or_default()).into();
        let found = user.and_then(|u| logins.iter().find(|l| l.username == u));
        let want = found.map_or([0xA5u8; 32], |l| l.password_sha256);
        let same: bool = hash.ct_eq(&want).into();
        if same && pass.is_some() { found.cloned() } else { None }
    }

    /// Takes a CONNECT (or says why not).
    pub(crate) fn admit(&self, c: &codec::Connect, ip: IpAddr) -> Result<Admitted, Refusal> {
        if !self.enabled() {
            return Err(Refusal { code: 3, delay: false, why: "off" });
        }
        if self.throttled(ip) {
            self.counters.auth_failures.fetch_add(1, Ordering::Relaxed);
            return Err(Refusal { code: 5, delay: true, why: "throttled" });
        }
        let Some(login) = self.check_login(c.username.as_deref(), c.password.as_deref()) else {
            self.failed_from(ip);
            self.error("bad_login", format!("A client from {ip} gave a wrong user name or password."));
            return Err(Refusal { code: 4, delay: true, why: "bad_login" });
        };
        if c.client_id.len() > self.limits.client_id_max || (c.client_id.is_empty() && !c.clean) {
            return Err(Refusal { code: 2, delay: false, why: "bad_client_id" });
        }
        let will = match &c.will {
            None => None,
            Some(w) => match (topic::valid_name(&w.topic), login.access.will(&w.topic)) {
                (true, Some(true)) => Some(w.clone()),
                (_, None) => None,
                _ => return Err(Refusal { code: 5, delay: false, why: "not_allowed" }),
            },
        };
        let mut st = lock(&self.state);
        // (checked again under the lock: turning it off, or removing or changing a login, closes the sessions under
        // it, so a CONNECT checked just before is refused here rather than kept on past it)
        if !self.enabled() {
            return Err(Refusal { code: 3, delay: false, why: "off" });
        }
        if !self.logins.read().unwrap_or_else(|p| p.into_inner()).iter().any(|l| *l == login) {
            return Err(Refusal { code: 4, delay: true, why: "bad_login" });
        }
        st.next += 1;
        let conn = st.next;
        let client_id = if c.client_id.is_empty() { format!("auto-{conn}") } else { c.client_id.clone() };
        if let Some(old) = st.sessions.get(&client_id)
            && old.login != login.id
        {
            return Err(Refusal { code: 2, delay: false, why: "bad_client_id" });
        }
        let others = st.sessions.iter().filter(|(cid, _)| **cid != client_id);
        let (clients, mine) = others.fold((0, 0), |(a, b), (_, s)| (a + 1, b + usize::from(s.login == login.id)));
        if clients >= self.limits.max_clients || mine >= self.limits.sessions_per_login {
            self.error("full", format!("A client of {} was refused: too many clients.", login.username));
            return Err(Refusal { code: 3, delay: false, why: "full" });
        }
        if let Some(old) = st.sessions.remove(&client_id) {
            old.kill.fire(KillWhy::TakenOver);
            if let Some(w) = old.will {
                self.publish_locked(&mut st, &w.topic, w.payload, w.qos, w.retain, Some(&old.login));
            }
        }
        let (tx, rx) = mpsc::channel(self.limits.queue_len);
        let queued = Arc::new(AtomicUsize::new(0));
        let kill = Kill::new();
        st.sessions.insert(
            client_id.clone(),
            Sess {
                conn,
                login: login.id.clone(),
                username: login.username.clone(),
                ip,
                since_ms: self.now_ms(),
                subs: Vec::new(),
                tx,
                queued: queued.clone(),
                full_since: None,
                will,
                kill: kill.clone(),
            },
        );
        self.counters.connects.fetch_add(1, Ordering::Relaxed);
        Ok(Admitted { conn, client_id, login, rx, queued, kill })
    }

    /// A connection ended: its session goes (if it is still its own), and its will is published when `will`.
    fn end(&self, conn: u64, client_id: &str, will: bool) {
        let mut st = lock(&self.state);
        if st.sessions.get(client_id).is_some_and(|s| s.conn == conn)
            && let Some(s) = st.sessions.remove(client_id)
            && will
            && let Some(w) = s.will
        {
            self.publish_locked(&mut st, &w.topic, w.payload, w.qos, w.retain, Some(&s.login));
        }
    }

    /// Adds (or changes the QoS of) a subscription; `found` is given each retained message it matches, with its QoS
    /// for it. `false`: refused (too many subscriptions, or the connection is gone).
    fn subscribe(
        &self,
        conn: u64,
        client_id: &str,
        filter: &str,
        qos: u8,
        mut found: impl FnMut(&str, &Bytes, u8),
    ) -> bool {
        let mut st = lock(&self.state);
        let Some(s) = st.sessions.get_mut(client_id).filter(|s| s.conn == conn) else { return false };
        match s.subs.iter().position(|(f, _)| f == filter) {
            Some(i) => s.subs[i].1 = qos,
            None if s.subs.len() >= self.limits.subs_per_client => return false,
            None => s.subs.push((filter.to_string(), qos)),
        }
        for (t, k) in st.retained.iter().filter(|(t, _)| topic::matches(filter, t)) {
            found(t, &k.payload, k.qos.min(qos));
        }
        true
    }

    fn unsubscribe(&self, conn: u64, client_id: &str, filter: &str) {
        let mut st = lock(&self.state);
        if let Some(s) = st.sessions.get_mut(client_id).filter(|s| s.conn == conn) {
            s.subs.retain(|(f, _)| f != filter);
        }
    }

    fn publish_from(&self, p: &codec::Publish, login: &str) {
        let mut st = lock(&self.state);
        self.publish_locked(&mut st, &p.topic, p.payload.clone(), p.qos, p.retain, Some(login));
    }
}

#[cfg(test)]
mod tests;
