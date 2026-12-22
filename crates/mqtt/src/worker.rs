//! The connection, run as one task: connect, publish what waits in the queue, and on any error drop the connection
//! whole and try again after a wait that doubles (reset once a connection has lasted [`STABLE_AFTER`], so a broker
//! that accepts and then drops the connection, e.g. another client with the same id, isn't hammered every second).
//! Each try gets a fresh rumqttc client and event loop, so nothing from a dead connection is replayed out of order.
//!
//! Nothing is lost to a dropped link: the broker acknowledges QoS 1 messages in the order it got them (MQTT 3.1.1,
//! 4.6), so counting its PUBACKs tells exactly which items it has. Items it hasn't confirmed when the link drops go
//! back to the queue (unless a newer state of that car is already waiting). That window is bounded by rumqttc's
//! in-flight limit plus its request channel, a few hundred messages, whatever the number of cars.
//!
//! With discovery on, each connection also subscribes to Home Assistant's status topic. The network side only notes a
//! birth message there (see [`is_birth`]); the publisher does the work, after a short random wait, at most once per
//! gap.

use crate::cache::{Sent, SentCache, fingerprint};
use crate::discovery;
use crate::queue::{Item, NowItem, Pending, Queue};
use crate::render::{self, Field, Layout, Message};
use crate::settings::STABLE_AFTER;
use model::CarId;
use rumqttc::{AsyncClient, EventLoop, MqttOptions, NetworkOptions, Outgoing, Packet, QoS, SubscribeReasonCode};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, watch};

/// Requests rumqttc holds before `publish` waits; with the in-flight limit, the most a dropped link can leave
/// unconfirmed.
pub(crate) const CHANNEL: usize = 64;
pub(crate) const INFLIGHT: u16 = 100;

/// Items worked through between yields to the runtime. A car with nothing new sends nothing (no await at all), and
/// handing a message to rumqttc doesn't wait while its channel has room: without this, going through many cars would
/// hold a runtime thread (and every other task on it) until the queue is empty.
const ITEMS_PER_YIELD: u32 = 64;

/// What the callers and the connection task share.
#[derive(Debug)]
pub(crate) struct Shared {
    queue: Mutex<Queue>,
    pub wake: Notify,
    pub connected: AtomicBool,
    pub connects: AtomicU64,
    pub delivered: AtomicU64,
    /// Asked for by [`crate::Mqtt::rediscover`]: the connection forgets what it sent, so every car goes again in full.
    pub rediscover: AtomicBool,
    /// Told the same, for the caller that hands every car over again ([`crate::Mqtt::rediscover_wanted`]).
    pub rediscover_wanted: Notify,
    /// When the last [`crate::Mqtt::rediscover`] was taken, for the gap between two (Home Assistant's birth sets it
    /// too).
    last_rediscover: Mutex<Option<Instant>>,
    /// Rounds of every car sent again on a running connection (an admin's ask or Home Assistant's birth), and when
    /// the last began (ms since 1970; 0: never).
    pub rediscoveries: AtomicU64,
    pub last_rediscover_ms: AtomicU64,
    /// When Home Assistant's birth message was last taken, for the gap between two (kept across reconnects).
    last_birth: Mutex<Option<Instant>>,
    /// When the round asked for by Home Assistant's birth message is due (a short random wait after it came). Kept
    /// across reconnects: a connection lost during the wait still has its round sent on the next one.
    birth_due: Mutex<Option<Instant>>,
    /// The broker refused the subscription to Home Assistant's status: said once, not at every reconnect.
    subscribe_refused: AtomicBool,
    /// Until when the link does not subscribe, after the broker handed it a packet too big to take on that topic
    /// (see [`BIG_PAUSE`]).
    subscribe_paused: Mutex<Option<Instant>>,
    /// Why the last connection failed or dropped: the page's code (as [`crate::probe`] gives it) and the words.
    last_error: Mutex<Option<(&'static str, String)>>,
}

impl Shared {
    pub fn new(queue: Queue) -> Shared {
        Shared {
            queue: Mutex::new(queue),
            wake: Notify::new(),
            connected: AtomicBool::new(false),
            connects: AtomicU64::new(0),
            delivered: AtomicU64::new(0),
            rediscover: AtomicBool::new(false),
            rediscover_wanted: Notify::new(),
            last_rediscover: Mutex::new(None),
            rediscoveries: AtomicU64::new(0),
            last_rediscover_ms: AtomicU64::new(0),
            last_birth: Mutex::new(None),
            birth_due: Mutex::new(None),
            subscribe_refused: AtomicBool::new(false),
            subscribe_paused: Mutex::new(None),
            last_error: Mutex::new(None),
        }
    }

    /// The queue; a panic elsewhere while it was held leaves it usable (it is consistent after every operation).
    pub fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn last_rediscover(&self) -> MutexGuard<'_, Option<Instant>> {
        self.last_rediscover.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn last_error(&self) -> MutexGuard<'_, Option<(&'static str, String)>> {
        self.last_error.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn last_birth(&self) -> MutexGuard<'_, Option<Instant>> {
        self.last_birth.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn birth_due(&self) -> MutexGuard<'_, Option<Instant>> {
        self.birth_due.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn subscribe_paused(&self) -> MutexGuard<'_, Option<Instant>> {
        self.subscribe_paused.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Everything the task needs, fixed for its life (new settings: a new publisher).
pub(crate) struct Config {
    pub layout: Layout,
    pub options: MqttOptions,
    pub connect_timeout_s: u64,
    pub cache_cars: usize,
    pub reconnect_min: Duration,
    pub reconnect_max: Duration,
    /// Least time between two rounds asked for by Home Assistant's birth message, and the most each waits first.
    pub birth_gap: Duration,
    pub birth_jitter: Duration,
    /// The longest a stop waits for the broker, before what it has not acknowledged goes back to the queue.
    pub stop_wait: Duration,
    /// The broker and how it is trusted, for the log.
    pub describe: String,
}

/// One connection's state, shared by its two halves (reading the network, publishing).
#[derive(Default)]
struct Conn {
    up: AtomicBool,
    /// When the broker accepted it.
    up_since: OnceLock<Instant>,
    up_notify: Notify,
    /// PUBACKs received on this connection.
    acked: AtomicU64,
    acked_notify: Notify,
}

enum Ended {
    Lost(&'static str, String),
    Closed,
}

/// Items handed to the connection, each with the number of messages sent up to and including its own.
#[derive(Default)]
struct Flight {
    items: VecDeque<(u64, Item)>,
}

impl Flight {
    fn push(&mut self, last_seq: u64, item: Item) {
        self.items.push_back((last_seq, item));
    }

    /// Lets go of every item whose messages are all acknowledged.
    fn confirm(&mut self, acked: u64) {
        while self.items.front().is_some_and(|(seq, _)| *seq <= acked) {
            self.items.pop_front();
        }
    }

    /// The items the broker had not confirmed when the connection ended. What `cache` has as sent of their cars may
    /// not have arrived, so it no longer counts ([`SentCache::unconfirmed`]).
    fn unconfirmed(&mut self, acked: u64, cache: &mut SentCache) -> Vec<Item> {
        self.confirm(acked);
        let items: Vec<Item> = self.items.drain(..).map(|(_, item)| item).collect();
        for item in &items {
            if let Item::State(car, Pending::Now(_)) = item {
                cache.unconfirmed(*car);
            }
        }
        items
    }
}

pub(crate) async fn run(shared: std::sync::Arc<Shared>, cfg: Config, mut stop: watch::Receiver<bool>) {
    let mut cache = SentCache::new(cfg.cache_cars);
    let mut delay = cfg.reconnect_min;
    let birth = birth_topic(&cfg.layout);
    loop {
        if *stop.borrow() {
            return;
        }
        let (client, mut eventloop) = AsyncClient::new(cfg.options.clone(), CHANNEL);
        let mut net = NetworkOptions::new();
        net.set_connection_timeout(cfg.connect_timeout_s);
        eventloop.set_network_options(net);
        let conn = Conn::default();
        let mut flight = Flight::default();
        let subscribe = birth.as_deref().filter(|_| !subscribe_paused_now(&shared));
        let ended = {
            let driver = drive(&mut eventloop, &conn, &shared, &cfg, subscribe);
            let publisher =
                publish(&client, &conn, &shared, &cfg.layout, subscribe, &mut cache, &mut flight, stop.clone());
            tokio::select! {
                e = driver => e,
                () = publisher => Ended::Closed,
                () = overdue(stop.clone(), cfg.stop_wait) => Ended::Closed,
            }
        };
        shared.connected.store(false, Ordering::SeqCst);
        let unconfirmed = flight.unconfirmed(conn.acked.load(Ordering::SeqCst), &mut cache);
        shared.queue().requeue(unconfirmed);
        if *stop.borrow() {
            return;
        }
        match ended {
            Ended::Closed => return,
            Ended::Lost(code, e) => {
                if conn.up_since.get().is_some_and(|t| t.elapsed() >= STABLE_AFTER) {
                    delay = cfg.reconnect_min;
                }
                tracing::warn!("MQTT {}: {e}; trying again in {:.1} s", cfg.describe, delay.as_secs_f64());
                let entry = model::feed::Entry::new(feed_now(), "connect")
                    .ok(false)
                    .code(code.to_string())
                    .message(&e)
                    .field("retry_s", delay.as_secs());
                model::feed::push(FEED, entry);
                *shared.last_error() = Some((code, e));
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    r = stop.changed() => if r.is_err() { return },
                }
                delay = (delay * 2).min(cfg.reconnect_max);
            }
        }
    }
}

/// Ends once a stop was asked for `wait` ago: the broker had its time to acknowledge what it was sent (a dead link
/// says nothing at all).
async fn overdue(mut stop: watch::Receiver<bool>, wait: Duration) {
    if stop.wait_for(|s| *s).await.is_err() {
        return std::future::pending().await;
    }
    tokio::time::sleep(wait).await;
}

/// Reads the network until the connection ends; never blocks on the publisher. `birth`: the topic subscribed to.
async fn drive(eventloop: &mut EventLoop, conn: &Conn, shared: &Shared, cfg: &Config, birth: Option<&str>) -> Ended {
    let describe = &cfg.describe;
    loop {
        match eventloop.poll().await {
            Ok(rumqttc::Event::Incoming(Packet::ConnAck(_))) => {
                let _ = conn.up_since.set(Instant::now());
                conn.up.store(true, Ordering::SeqCst);
                conn.up_notify.notify_one();
                shared.connected.store(true, Ordering::SeqCst);
                shared.connects.fetch_add(1, Ordering::SeqCst);
                *shared.last_error() = None;
                tracing::info!("MQTT connected to {describe}");
                model::feed::push(FEED, model::feed::Entry::new(feed_now(), "connect"));
            }
            Ok(rumqttc::Event::Incoming(Packet::PubAck(_))) => {
                conn.acked.fetch_add(1, Ordering::SeqCst);
                conn.acked_notify.notify_one();
                shared.delivered.fetch_add(1, Ordering::SeqCst);
            }
            Ok(rumqttc::Event::Incoming(Packet::Publish(p))) => {
                // only Home Assistant's status topic is subscribed to: a birth there is noted for the publisher
                // (nothing is sent from here, the network's side), and anything else is dropped as it came, never
                // kept, logged or handed on
                if birth.is_some_and(|t| is_birth(t, &p)) && take_birth(shared, cfg.birth_gap, cfg.birth_jitter) {
                    shared.wake.notify_one();
                }
            }
            Ok(rumqttc::Event::Incoming(Packet::SubAck(s))) => {
                if s.return_codes.contains(&SubscribeReasonCode::Failure) {
                    subscribe_refused(shared, birth.unwrap_or_default());
                }
            }
            Ok(rumqttc::Event::Outgoing(Outgoing::Disconnect)) => return Ended::Closed,
            Ok(_) => {}
            Err(e) => {
                if let Some(topic) = birth
                    && too_big(&e)
                {
                    pause_subscribe(shared, topic);
                }
                return Ended::Lost(crate::probe::classify(&e), explain(&e));
            }
        }
    }
}

/// The broker handed over a packet larger than the client takes ([`crate::MAX_INCOMING`]).
fn too_big(e: &rumqttc::ConnectionError) -> bool {
    matches!(
        e,
        rumqttc::ConnectionError::MqttState(rumqttc::StateError::Deserialization(
            rumqttc::Error::PayloadSizeLimitExceeded(_)
        ))
    )
}

/// How long the link leaves Home Assistant's status alone after the broker handed it a packet too big to take there.
/// The client can't skip such a packet, only end the connection, and a retained one would come again at every
/// subscribe: so the next connections don't subscribe (the link stays up and publishes; only Home Assistant's
/// restarts go unfollowed meanwhile), and the first after this tries again.
pub(crate) const BIG_PAUSE: Duration = Duration::from_secs(60 * 60);

/// A packet too big came while subscribed: no subscription for [`BIG_PAUSE`], said in the MQTT connection's log.
fn pause_subscribe(shared: &Shared, topic: &str) {
    *shared.subscribe_paused() = Some(Instant::now() + BIG_PAUSE);
    tracing::warn!("MQTT: the broker sent something too big on {topic}; not subscribed to it for an hour");
    let entry = model::feed::Entry::new(feed_now(), "subscribe")
        .ok(false)
        .code("incoming_too_big")
        .field("topic", topic)
        .field("retry_s", BIG_PAUSE.as_secs())
        .message(
            "The broker sent a message too big to take on Home Assistant's status (more than 1 KiB): publishing goes \
             on, but Home Assistant's restarts are not followed for an hour (clear whatever is kept on that topic).",
        );
    model::feed::push(FEED, entry);
}

/// Whether the subscription is paused now (see [`BIG_PAUSE`]); once the pause is over it is forgotten.
fn subscribe_paused_now(shared: &Shared) -> bool {
    let mut until = shared.subscribe_paused();
    if until.is_some_and(|at| Instant::now() < at) {
        return true;
    }
    *until = None;
    false
}

/// The reason a connection failed, in words that say what to change where we can tell.
pub(crate) fn explain(e: &rumqttc::ConnectionError) -> String {
    use rumqttc::{ConnectReturnCode as Code, ConnectionError as E, TlsError};
    let tls = match e {
        E::Tls(TlsError::TLS(t)) => Some(t),
        E::Tls(TlsError::Io(io)) => io.get_ref().and_then(|r| r.downcast_ref::<rustls::Error>()),
        _ => None,
    };
    if let Some(t) = tls {
        use rustls::{AlertDescription, CertificateError as C, Error as R};
        return match t {
            R::InvalidCertificate(C::Other(o)) => o.0.to_string(),
            R::InvalidCertificate(C::UnknownIssuer) => {
                "the broker's certificate is not from a public CA (self-signed?): pin its SHA-256 instead".into()
            }
            R::InvalidCertificate(C::NotValidForName | C::NotValidForNameContext { .. }) => {
                "the broker's certificate is not for this host name".into()
            }
            R::InvalidCertificate(C::Expired | C::ExpiredContext { .. }) => {
                "the broker's certificate has expired".into()
            }
            R::InvalidCertificate(C::BadSignature) => {
                "the handshake was not signed with the key of the broker's certificate: something else answers".into()
            }
            R::AlertReceived(AlertDescription::ProtocolVersion) => {
                "the broker doesn't offer TLS 1.3 (allow TLS 1.2 for an old broker)".into()
            }
            other => format!("TLS: {other}"),
        };
    }
    match e {
        E::ConnectionRefused(Code::BadUserNamePassword) => "the broker refused the user name or password".into(),
        E::ConnectionRefused(Code::NotAuthorized) => "the broker refused: not authorized".into(),
        E::ConnectionRefused(Code::BadClientId) => "the broker refused the client id".into(),
        E::ConnectionRefused(Code::RefusedProtocolVersion) => "the broker doesn't speak MQTT 3.1.1".into(),
        other => other.to_string(),
    }
}

/// The one topic subscribed to: Home Assistant's status, with discovery on. None when it is the link's own status
/// topic too (one prefix for both): the link's own `online` would come back looking like Home Assistant's birth, and
/// send every car again at every gap.
pub(crate) fn birth_topic(layout: &Layout) -> Option<String> {
    let topic = layout.topics.ha_status();
    (layout.discovery && topic != layout.topics.status()).then_some(topic)
}

/// What Home Assistant says on its status topic when it has started.
const BIRTH: &[u8] = b"online";

/// Home Assistant's birth message, and nothing else: on the subscribed topic exactly (byte for byte), sent now (a
/// retained copy is one the broker kept from an earlier start and hands over at every subscribe: not a restart), and
/// `online` exactly (so at most 16 bytes; `offline` and anything else are ignored).
pub(crate) fn is_birth(topic: &str, p: &rumqttc::Publish) -> bool {
    !p.retain && p.topic == topic && p.payload.as_ref() == BIRTH
}

/// Takes a birth message unless one was taken less than `gap` ago (on this connection or an earlier one), or a
/// round began less than [`crate::REDISCOVER_GAP`] ago (an admin's ask: it is sending everything already): the round
/// it asks for is then due after a random wait of at most `jitter`, on this connection or the next. Says whether it
/// was taken.
fn take_birth(shared: &Shared, gap: Duration, jitter: Duration) -> bool {
    let now = Instant::now();
    if recent_round(shared, now) {
        return false;
    }
    {
        let mut last = shared.last_birth();
        if last.is_some_and(|at| now.saturating_duration_since(at) < gap) {
            return false;
        }
        *last = Some(now);
    }
    *shared.birth_due() = Some(now + random_up_to(jitter));
    true
}

/// A round of every car began less than [`crate::REDISCOVER_GAP`] ago: another would start it over.
fn recent_round(shared: &Shared, now: Instant) -> bool {
    shared.last_rediscover().is_some_and(|at| now.saturating_duration_since(at) < crate::REDISCOVER_GAP)
}

/// Whether the round Home Assistant's birth asked for is due now; taken if so. One that comes due within
/// [`crate::REDISCOVER_GAP`] of an admin's round (asked for during the wait) is dropped: that round sends it all.
fn birth_due_now(shared: &Shared) -> bool {
    let now = Instant::now();
    let mut due = shared.birth_due();
    if due.is_some_and(|at| now >= at) {
        *due = None;
        drop(due);
        return !recent_round(shared, now);
    }
    false
}

/// A wait between none and `most`, random enough to spread senders out (not for anything secret).
fn random_up_to(most: Duration) -> Duration {
    use std::hash::BuildHasher;
    let ms = u64::try_from(most.as_millis()).unwrap_or(u64::MAX);
    if ms == 0 {
        return Duration::ZERO;
    }
    let r = std::collections::hash_map::RandomState::new().hash_one(Instant::now());
    Duration::from_millis(r % ms.saturating_add(1))
}

/// The broker refused the subscription (its ACL, most often): publishing goes on as before, only Home Assistant's
/// restarts are not followed. Said once per publisher, not at every reconnect.
fn subscribe_refused(shared: &Shared, topic: &str) {
    if shared.subscribe_refused.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::warn!("MQTT: the broker refused the subscription to {topic}; publishing goes on");
    let entry = model::feed::Entry::new(feed_now(), "subscribe")
        .ok(false)
        .code("subscribe_refused")
        .field("topic", topic)
        .message(
            "The broker refused the subscription to Home Assistant's status: publishing goes on, but a Home \
             Assistant restart is not followed (allow this client to read that topic).",
        );
    model::feed::push(FEED, entry);
}

/// Publishes what waits, once the broker has accepted the connection. Returns only when told to stop before the
/// connection is up; when stopping with it up, says `offline`, waits for the acknowledgements and disconnects, and the
/// driver ends the connection.
#[allow(clippy::too_many_arguments)]
async fn publish(
    client: &AsyncClient,
    conn: &Conn,
    shared: &Shared,
    layout: &Layout,
    birth: Option<&str>,
    cache: &mut SentCache,
    flight: &mut Flight,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        if *stop.borrow() {
            return;
        }
        if conn.up.load(Ordering::SeqCst) {
            break;
        }
        tokio::select! {
            () = conn.up_notify.notified() => {}
            r = stop.changed() => if r.is_err() { return },
        }
    }
    // (a new connection sends everything anyway: a rediscover asked for while the link was down is done by this)
    cache.clear();
    shared.rediscover.store(false, Ordering::SeqCst);
    let mut seq = 0u64;
    let status = layout.topics.status();
    send(client, &mut seq, Message { topic: status.clone(), payload: "online".into(), retain: true, car: None }).await;
    if let Some(topic) = birth {
        // the session is clean, so every connection subscribes again: one exact topic, QoS 0, never a wildcard
        if client.subscribe(topic, QoS::AtMostOnce).await.is_ok() {
            model::feed::push(FEED, model::feed::Entry::new(feed_now(), "subscribe").field("topic", topic));
        }
    }
    let mut since_yield = 0u32;
    loop {
        if *stop.borrow() {
            send(client, &mut seq, Message { topic: status, payload: "offline".into(), retain: true, car: None }).await;
            // what is still unacknowledged when the connection ends counts as not sent and goes out again later: so
            // the broker says first that it has everything (one that does not: see [`overdue`])
            while conn.acked.load(Ordering::SeqCst) < seq {
                conn.acked_notify.notified().await;
            }
            let _ = client.disconnect().await;
            return std::future::pending().await;
        }
        // here, before an item is taken, never between taking it and putting it in `flight`: a link that drops while
        // this waits ends the task at this point, and an item held then would be lost
        since_yield += 1;
        if since_yield >= ITEMS_PER_YIELD {
            since_yield = 0;
            tokio::task::yield_now().await;
        }
        let asked = shared.rediscover.swap(false, Ordering::SeqCst);
        // (an admin's ask sets the gap before it gets here: a birth due with it is part of the same round)
        let born = birth_due_now(shared) && !asked;
        if asked || born {
            // an admin asked for everything again (the broker lost its retained messages, or devices were deleted in
            // Home Assistant), or Home Assistant came back (its birth message): what this connection sent is
            // forgotten, so each car's configs and values go out in full with its next state, and `online` again,
            // as on a new connection but without dropping this one
            cache.clear();
            let at_ms = feed_now();
            shared.rediscoveries.fetch_add(1, Ordering::SeqCst);
            shared.last_rediscover_ms.store(at_ms, Ordering::SeqCst);
            let by = if asked { "admin" } else { "home_assistant" };
            model::feed::push(FEED, model::feed::Entry::new(at_ms, "rediscover").field("asked_by", by));
            if !asked {
                // the same gap as after an admin's ask (one round goes out before another may start), and the caller
                // hands every car over again (an admin's ask told it already)
                *shared.last_rediscover() = Some(Instant::now());
                shared.rediscover_wanted.notify_one();
            }
            send(
                client,
                &mut seq,
                Message { topic: status.clone(), payload: "online".into(), retain: true, car: None },
            )
            .await;
        }
        flight.confirm(conn.acked.load(Ordering::SeqCst));
        let next = shared.queue().take();
        let Some(item) = next else {
            let due = *shared.birth_due();
            let at = tokio::time::Instant::from_std(due.unwrap_or_else(Instant::now));
            tokio::select! {
                () = shared.wake.notified() => {}
                () = tokio::time::sleep_until(at), if due.is_some() => {}
                r = stop.changed() => if r.is_err() { return std::future::pending().await },
            }
            continue;
        };
        let msgs = messages_for(layout, &item, cache);
        if msgs.is_empty() {
            continue;
        }
        flight.push(seq + msgs.len() as u64, item);
        for m in msgs {
            send(client, &mut seq, m).await;
        }
    }
}

/// The publisher's id in the ring of what went out ([`model::feed`], the connections overview's `mqtt`).
const FEED: &str = "mqtt";

fn feed_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// A message published, as the broker's ring keeps it: its topic, the payload's size (never the payload: it may say
/// where a car is) and the car it is about.
fn publish_entry(m: &Message, at_ms: u64) -> model::feed::Entry {
    model::feed::Entry::new(at_ms, "publish")
        .field("topic", m.topic.as_str())
        .field("bytes", m.payload.len())
        .field("retained", m.retain)
        .car(m.car)
}

async fn send(client: &AsyncClient, seq: &mut u64, m: Message) {
    let entry = publish_entry(&m, feed_now());
    // rumqttc refuses only a topic with wildcards, which checked prefixes can't make: such a message is skipped
    if client.publish(m.topic, QoS::AtLeastOnce, m.retain, m.payload).await.is_ok() {
        *seq += 1;
        model::feed::push(FEED, entry);
    } else {
        model::feed::push(FEED, entry.ok(false).code("refused").message("The topic was refused (a wildcard)."));
    }
}

fn messages_for(layout: &Layout, item: &Item, cache: &mut SentCache) -> Vec<Message> {
    match item {
        Item::Event(e) => vec![render::event_message(layout, e)],
        Item::State(car, Pending::Forget) => {
            cache.forget(*car);
            let mut msgs = render::clear_messages(layout, *car);
            msgs.extend(discovery::removals(layout, *car));
            msgs
        }
        Item::State(car, Pending::Now(n)) => changed(layout, *car, n, cache.entry(*car)),
    }
}

/// A car's discovery configs (when its name or model is new on this connection) and the values that changed since
/// they were last sent on it.
fn changed(layout: &Layout, car: CarId, n: &NowItem, sent: &mut Sent) -> Vec<Message> {
    let mut out = Vec::new();
    if layout.discovery {
        let h = fingerprint(&n.info);
        if sent.discovery != h {
            out.extend(discovery::configs(layout, car, &n.info));
            sent.discovery = h;
        }
    }
    for f in Field::ALL {
        let left = sent.left_on(f);
        let slot = &mut sent.fields[f.index()];
        // a value that was sent and is no longer known (the route ended, the charge stopped) is cleared on the
        // broker with an empty retained message, once, also when it was sent on an earlier connection of this run
        // (it went unknown while the link was down); one never sent stays unpublished, but for those an earlier run
        // may have left a retained value on ([`clears_left_unknown`])
        let payload = match render::field_payload(layout, f, &n.now, n.place.as_deref()) {
            Some(p) => p,
            None if *slot != 0 || left || clears_left_unknown(f) => String::new(),
            None => continue,
        };
        let h = fingerprint(&payload);
        if *slot != h {
            *slot = h;
            sent.touched |= 1u128 << f.index();
            let topic = layout.topics.field(car, f.key());
            if payload.is_empty() && layout.discovery && discovery::takes_none(f) {
                // Home Assistant ignores an empty message on a number or binary sensor, and an enum refuses it, so
                // the entity would keep showing the last value; its `None` makes any sensor unknown (see
                // `discovery::takes_none`). Not retained, so the broker keeps nothing of it: the empty retained
                // message right after clears the broker's copy, as without discovery (where a plain subscriber gets
                // only that one). Home Assistant gets that one too: a text sensor would take it as an empty state,
                // so every sensor that is not a number reads it as unknown (`discovery::EMPTY_IS_UNKNOWN`)
                out.push(Message { topic: topic.clone(), payload: NONE.into(), retain: false, car: Some(car) });
            }
            out.push(Message { topic, payload, retain: true, car: Some(car) });
        }
    }
    out
}

/// The fields an earlier run may have left a retained value on that this run can't know of.
///
/// Those an older build published a value on that was no reading: the recommended tyre pressures, sent
/// as 0 bar from the raw 0 of a car with none to give; the ideal range, sent from a Model 3/Y's `UI_idealRange` (a
/// counter, not a range: no longer read); the heading, sent as 0 from a car whose `UI_gpsVehicleHeading` is only ever
/// raw 0 or 1. The broker and Home Assistant keep that value through a restart, and this run's record of what was sent
/// starts empty, so an unknown one is cleared once on each connection (Home Assistant's `None`, then the empty
/// retained message), whether or not this run sent it. A known one (an API input's ideal range, a real heading) is
/// published as before.
///
/// And the values of a route or a charge, unknown most of the time: their clear was lost for good when the link
/// dropped before the broker confirmed it (builds before [`SentCache::unconfirmed`]), and never sent when the route or
/// the charge ended while the server was stopped. The schedule times too: one that had passed was published for as long
/// as an input went on answering it, and is none now.
fn clears_left_unknown(f: Field) -> bool {
    matches!(
        f,
        Field::TirePressureFrontRecommended
            | Field::TirePressureRearRecommended
            | Field::RangeIdeal
            | Field::Heading
            | Field::EnergyAtDestination
            | Field::ChargePower
            | Field::ChargeKind
            | Field::TimeToFull
            | Field::EnergyToCharge
            | Field::ChargerPhases
            | Field::ChargeCurrentLimit
            | Field::ScheduledChargeStart
            | Field::ScheduledDeparture
    )
}

/// What Home Assistant's MQTT entities take as "unknown" (its `PAYLOAD_NONE`).
pub(crate) const NONE: &str = "None";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::CarInfo;
    use crate::render::tests::{layout, parked};
    use crate::settings::Units;

    fn item(soc: f64) -> NowItem {
        let mut now = parked(7);
        now.sample.soc = Some(soc);
        NowItem { info: CarInfo { name: "Y".into(), model: None }, now, place: Some("Home".into()) }
    }

    fn keys(msgs: &[Message]) -> Vec<&str> {
        msgs.iter().map(|m| m.topic.rsplit('/').next().unwrap_or_default()).collect()
    }

    #[test]
    fn only_changes_are_sent_again() {
        let l = layout(false, Units::default());
        let mut sent = Sent::default();
        let first = changed(&l, 7, &item(80.0), &mut sent);
        assert!(first.iter().any(|m| m.topic.starts_with("homeassistant/")), "discovery the first time");
        assert!(first.iter().any(|m| m.topic == "sentry-mate/cars/c7/soc"));
        assert!(changed(&l, 7, &item(80.0), &mut sent).is_empty(), "nothing new, nothing sent");
        let mut later = item(79.0);
        later.now.at_ms += 60_000;
        assert_eq!(keys(&changed(&l, 7, &later, &mut sent)), ["soc", "updated"]);
        let mut renamed = item(79.0);
        renamed.info.name = "Renamed".into();
        renamed.now.at_ms = later.now.at_ms;
        let again = changed(&l, 7, &renamed, &mut sent);
        assert!(
            !again.is_empty() && again.iter().all(|m| m.topic.starts_with("homeassistant/")),
            "a new name: configs again"
        );
    }

    #[test]
    fn every_message_names_its_car_and_so_does_its_ring_item() {
        let l = layout(false, Units::default());
        let mut cache = SentCache::new(4);
        let mut msgs = changed(&l, 7, &item(80.0), &mut Sent::default());
        msgs.extend(messages_for(&l, &Item::State(7, Pending::Forget), &mut cache));
        assert!(msgs.iter().any(|m| m.topic.starts_with("homeassistant/")) && msgs.len() > 10);
        for m in &msgs {
            assert_eq!(m.car, Some(7), "{}", m.topic);
            let e = publish_entry(m, 1);
            let c = "test:mqtt-publish";
            model::feed::push(c, e);
            let got = model::feed::page(c, &model::feed::Query { limit: 1, ..Default::default() }, 1);
            assert_eq!((got.items[0].car, &got.items[0].fields["topic"]), (Some(7), &serde_json::json!(m.topic)));
            model::feed::forget(c);
        }
    }

    #[test]
    fn a_value_no_longer_known_is_cleared_once() {
        // without discovery: the broker's copy alone (with it, Home Assistant's `None` goes first, below)
        let mut l = layout(false, Units::default());
        l.discovery = false;
        let mut sent = Sent::default();
        let topic = "sentry-mate/cars/c7/speed_limit";
        let of = |msgs: &[Message]| msgs.iter().find(|m| m.topic == topic).map(|m| (m.payload.clone(), m.retain));
        // never known: nothing is published for the speed limit
        let unknown = item(80.0);
        assert_eq!(of(&changed(&l, 7, &unknown, &mut sent)), None);
        let known = with_speed_limit();
        assert_eq!(of(&changed(&l, 7, &known, &mut sent)), Some(("80".to_string(), true)));
        // no longer known: the broker's retained 80 is cleared with an empty retained message, once
        assert_eq!(of(&changed(&l, 7, &unknown, &mut sent)), Some((String::new(), true)));
        assert_eq!(of(&changed(&l, 7, &unknown, &mut sent)), None, "cleared once, not again");
        // and the figure is sent again, the same one too
        assert_eq!(of(&changed(&l, 7, &known, &mut sent)), Some(("80".to_string(), true)));
    }

    /// A car that knows its road's speed limit (a value not cleared unless this run sent it: it is none of
    /// [`clears_left_unknown`]).
    fn with_speed_limit() -> NowItem {
        let mut it = item(80.0);
        it.now.sample.extra.speed_limit_kph = Some(80.0);
        it
    }

    #[test]
    fn a_value_that_went_unknown_while_the_link_was_down_is_cleared_on_the_next_connection() {
        let l = layout(false, Units::default());
        let mut cache = SentCache::new(4);
        let topic = "sentry-mate/cars/c7/speed_limit";
        let state = |it: &NowItem| Item::State(7, Pending::Now(Box::new(it.clone())));
        assert_eq!(on(&messages_for(&l, &state(&with_speed_limit()), &mut cache), topic), [("80".to_string(), true)]);
        // the link drops, the value goes unknown meanwhile: the next connection clears it, once
        cache.clear();
        let unknown = item(80.0);
        let clear = [(NONE.to_string(), false), (String::new(), true)];
        assert_eq!(on(&messages_for(&l, &state(&unknown), &mut cache), topic), clear);
        assert_eq!(on(&messages_for(&l, &state(&unknown), &mut cache), topic), []);
        // and the one after has nothing left to clear
        cache.clear();
        assert_eq!(on(&messages_for(&l, &state(&unknown), &mut cache), topic), []);
    }

    /// A clear handed to a connection that dropped before the broker confirmed it goes out again on the next one (the
    /// broker may still hold the value), also when a round of everything again came between the two; once confirmed,
    /// not again.
    #[test]
    fn a_clear_the_broker_never_confirmed_is_sent_again_on_the_next_connection() {
        let l = layout(false, Units::default());
        let topic = "sentry-mate/cars/c7/speed_limit";
        let known = Item::State(7, Pending::Now(Box::new(with_speed_limit())));
        let unknown = Item::State(7, Pending::Now(Box::new(item(80.0))));
        let clear = [(NONE.to_string(), false), (String::new(), true)];
        for round_between in [false, true] {
            let mut cache = SentCache::new(4);
            let mut flight = Flight::default();
            let sent = messages_for(&l, &known, &mut cache).len() as u64;
            flight.push(sent, known.clone());
            let msgs = messages_for(&l, &unknown, &mut cache);
            assert_eq!(on(&msgs, topic), clear);
            let last = sent + msgs.len() as u64;
            flight.push(last, unknown.clone());
            if round_between {
                cache.clear();
                let msgs = messages_for(&l, &unknown, &mut cache);
                assert_eq!(on(&msgs, topic), [], "cleared on this connection already");
                flight.push(last + msgs.len() as u64, unknown.clone());
            }
            // the link drops with the known value confirmed, the clear not
            let again = flight.unconfirmed(sent, &mut cache);
            assert_eq!(again.len(), if round_between { 2 } else { 1 });
            cache.clear();
            let msgs = messages_for(&l, &unknown, &mut cache);
            assert_eq!(on(&msgs, topic), clear, "a round between: {round_between}");
            // this one is confirmed: the connection after has nothing left to clear
            let count = msgs.len() as u64;
            flight.push(count, unknown.clone());
            assert!(flight.unconfirmed(count, &mut cache).is_empty());
            cache.clear();
            assert_eq!(on(&messages_for(&l, &unknown, &mut cache), topic), []);
        }
    }

    /// A route's and a charge's values an earlier run left on the broker (their clear lost with the link, or the
    /// server stopped when they ended), and a schedule time long past, are cleared while unknown, though this run never
    /// sent them.
    #[test]
    fn a_route_and_a_charge_left_on_the_broker_by_an_earlier_run_are_cleared() {
        let l = layout(false, Units::default());
        let mut sent = Sent::default();
        let msgs = changed(&l, 7, &item(80.0), &mut sent);
        let clear = [(NONE.to_string(), false), (String::new(), true)];
        for key in [
            "energy_at_destination",
            "charge_power",
            "charge_kind",
            "time_to_full",
            "energy_to_charge",
            "charger_phases",
            "charge_current_limit",
            "scheduled_charge_start",
            "scheduled_departure",
        ] {
            assert_eq!(on(&msgs, &format!("sentry-mate/cars/c7/{key}")), clear, "{key}");
        }
        assert!(changed(&l, 7, &item(80.0), &mut sent).is_empty(), "once");
    }

    /// An older build published an ideal range from a Model 3/Y's `UI_idealRange` counter, and a heading of 0 from a
    /// car that sends no heading, retained: after the upgrade, with neither known, each is cleared to Home Assistant's
    /// unknown once on each connection; an API input's ideal range and a real heading go out as before.
    #[test]
    fn an_ideal_range_and_a_heading_left_on_the_broker_by_an_older_build_are_cleared_once_a_connection() {
        let l = layout(false, Units::default());
        let mut cache = SentCache::new(4);
        let state = |it: &NowItem| Item::State(7, Pending::Now(Box::new(it.clone())));
        let mut none = item(80.0);
        none.now.sample.ideal_range_km = None;
        none.now.sample.extra.heading_deg = None;
        let clear = [(NONE.to_string(), false), (String::new(), true)];
        let (ideal, heading) = ("sentry-mate/cars/c7/range_ideal", "sentry-mate/cars/c7/heading");
        let msgs = messages_for(&l, &state(&none), &mut cache);
        assert_eq!((on(&msgs, ideal), on(&msgs, heading)), (clear.to_vec(), clear.to_vec()));
        let msgs = messages_for(&l, &state(&none), &mut cache);
        assert_eq!((on(&msgs, ideal), on(&msgs, heading)), (vec![], vec![]), "once");
        // the next connection clears them again, once
        cache.clear();
        let msgs = messages_for(&l, &state(&none), &mut cache);
        assert_eq!((on(&msgs, ideal), on(&msgs, heading)), (clear.to_vec(), clear.to_vec()));
        // known ones are published
        let mut known = none.clone();
        known.now.sample.ideal_range_km = Some(420.0);
        known.now.sample.extra.heading_deg = Some(181.6);
        let msgs = messages_for(&l, &state(&known), &mut cache);
        assert_eq!(on(&msgs, ideal), [("420".to_string(), true)]);
        assert_eq!(on(&msgs, heading), [("182".to_string(), true)]);
    }

    /// An older build published a recommended tyre pressure of 0 bar (the raw 0 of a car with none to give), retained:
    /// after the upgrade, with nothing sent by this run, it is cleared to Home Assistant's unknown once on each
    /// connection; a real figure goes out as before.
    #[test]
    fn a_recommended_pressure_left_on_the_broker_by_an_older_build_is_cleared_once_a_connection() {
        let l = layout(false, Units::default());
        let mut cache = SentCache::new(4);
        let state = |it: &NowItem| Item::State(7, Pending::Now(Box::new(it.clone())));
        // the Now after the upgrade: the 0 it held is no reading (gone, or still 0 bar in a Now kept from before)
        let mut kept = item(80.0);
        kept.now.sample.extra.tire_recommended_front_bar = Some(0.0);
        let clear = [(NONE.to_string(), false), (String::new(), true)];
        let msgs = messages_for(&l, &state(&kept), &mut cache);
        for k in ["tire_pressure_front_recommended", "tire_pressure_rear_recommended"] {
            assert_eq!(on(&msgs, &format!("sentry-mate/cars/c7/{k}")), clear, "{k}");
        }
        assert_eq!(
            on(&messages_for(&l, &state(&kept), &mut cache), "sentry-mate/cars/c7/tire_pressure_front_recommended"),
            []
        );
        // the next connection clears it again, once
        cache.clear();
        let topic = "sentry-mate/cars/c7/tire_pressure_rear_recommended";
        assert_eq!(on(&messages_for(&l, &state(&kept), &mut cache), topic), clear);
        // a real figure is published
        let mut real = item(80.0);
        real.now.sample.extra.tire_recommended_rear_bar = Some(3.1);
        assert_eq!(on(&messages_for(&l, &state(&real), &mut cache), topic), [("3.1".to_string(), true)]);
        // other values never sent stay unpublished
        assert_eq!(on(&msgs, "sentry-mate/cars/c7/speed_limit"), []);
    }

    /// Every message on `topic`, as (payload, retained), in the order they go out.
    fn on(msgs: &[Message], topic: &str) -> Vec<(String, bool)> {
        msgs.iter().filter(|m| m.topic == topic).map(|m| (m.payload.clone(), m.retain)).collect()
    }

    #[test]
    fn with_discovery_a_value_no_longer_known_turns_unknown_in_home_assistant_once() {
        let topic = "sentry-mate/cars/c7/energy_at_destination";
        let mut route = item(80.0);
        route.now.sample.extra.navigating = Some(true);
        route.now.sample.extra.energy_at_destination_kwh = Some(42.0);
        let mut ended = item(80.0);
        ended.now.sample.extra.navigating = Some(false);
        let clear = vec![(NONE.to_string(), false), (String::new(), true)];

        let mut l = layout(false, Units::default());
        assert!(l.discovery);
        let mut sent = Sent::default();
        assert_eq!(on(&changed(&l, 7, &route, &mut sent), topic), [("42".to_string(), true)]);
        // the route ended: Home Assistant's `None` (not retained) first, then the broker's copy is cleared
        assert_eq!(on(&changed(&l, 7, &ended, &mut sent), topic), clear);
        assert_eq!(on(&changed(&l, 7, &ended, &mut sent), topic), [], "once, not again");
        assert_eq!(on(&changed(&l, 7, &route, &mut sent), topic), [("42".to_string(), true)]);

        // without discovery a plain subscriber gets only the empty retained message, as before
        l.discovery = false;
        let mut sent = Sent::default();
        let _ = changed(&l, 7, &route, &mut sent);
        assert_eq!(on(&changed(&l, 7, &ended, &mut sent), topic), [(String::new(), true)]);
        assert_eq!(on(&changed(&l, 7, &ended, &mut sent), topic), []);
    }

    #[test]
    fn with_discovery_a_stale_value_turns_unknown_and_only_an_empty_one_is_sent_as_none() {
        use model::{Input, Sourced};
        let l = layout(false, Units::default());
        let mut sent = Sent::default();
        let mut it = item(80.0);
        it.now.off_can.locked = Some(Sourced { value: true, at_ms: 1, input: Input::TeslaApi, stale: true });
        let msgs = changed(&l, 7, &it, &mut sent);
        assert_eq!(
            on(&msgs, "sentry-mate/cars/c7/locked"),
            [(NONE.to_string(), false), (String::new(), true)],
            "stale: unknown, then cleared"
        );
        // only an empty value gets the `None` first, and it is the only message not retained
        for (i, m) in msgs.iter().enumerate().filter(|(_, m)| !m.retain) {
            assert_eq!(m.payload, NONE, "{}", m.topic);
            let next = &msgs[i + 1];
            assert_eq!((next.topic.as_str(), next.payload.as_str(), next.retain), (m.topic.as_str(), "", true));
        }
        assert!(on(&msgs, "sentry-mate/cars/c7/soc").iter().all(|(p, r)| p == "80" && *r));
    }

    #[test]
    fn at_no_saved_place_gets_only_the_empty_text() {
        // the place's empty text is a value (at no saved place), not an unknown one: no `None`
        let l = layout(false, Units::default());
        assert!(l.discovery);
        let mut sent = Sent::default();
        let at_home = item(80.0);
        let mut away = item(80.0);
        away.place = None;
        let topic = "sentry-mate/cars/c7/place";
        assert_eq!(on(&changed(&l, 7, &at_home, &mut sent), topic), [("Home".to_string(), true)]);
        let msgs = changed(&l, 7, &away, &mut sent);
        assert_eq!(on(&msgs, topic), [(String::new(), true)]);
        assert!(msgs.iter().all(|m| m.retain), "no None for the place");
    }

    /// A text sensor's state as Home Assistant's MQTT sensor (`mqtt/sensor.py`) takes `msgs` on its topic: what the
    /// config's value template renders, trimmed as Home Assistant trims it (the template's expression, `value if
    /// value != '' else 'None'`, worked here: it knows only [`discovery::EMPTY_IS_UNKNOWN`]), `None` (unknown) for
    /// its `PAYLOAD_NONE`, else the text, an empty one too.
    fn text_sensor_state(config: &Message, msgs: &[(String, bool)]) -> Option<String> {
        let config: serde_json::Value = serde_json::from_str(&config.payload).unwrap();
        let template = config.get("value_template").and_then(|t| t.as_str());
        assert!(template.is_none_or(|t| t == discovery::EMPTY_IS_UNKNOWN), "{template:?}");
        let render = |value: &str| (if value.is_empty() { "None" } else { value }).trim().to_string();
        let mut state = Some("last".to_string());
        for (payload, _) in msgs {
            let rendered = if template.is_some() { render(payload) } else { payload.clone() };
            state = (rendered != NONE).then_some(rendered);
        }
        state
    }

    #[test]
    fn a_text_value_no_longer_known_is_unknown_in_home_assistant_not_empty() {
        // the live check: with location publishing off the route's destination is cleared on every connection, its
        // `None` then the empty retained message ~0.2 ms later, which a plain text sensor took as an empty state
        let l = layout(false, Units::default());
        assert!(l.discovery && !l.location);
        let mut sent = Sent::default();
        let msgs = changed(&l, 7, &item(80.0), &mut sent);
        let config = |key: &str| {
            msgs.iter().find(|m| m.topic == format!("homeassistant/sensor/sentry-mate_c7/{key}/config")).unwrap()
        };
        let topic = "sentry-mate/cars/c7/route_destination";
        let clear = [(NONE.to_string(), false), (String::new(), true)];
        assert_eq!(on(&msgs, topic), clear);
        assert_eq!(text_sensor_state(config("route_destination"), &clear), None, "unknown, not empty");
        // the version and the update's version (text sensors) the same way, a retained empty one alone (Home
        // Assistant restarted) too
        for key in ["version", "update_version", "route_destination"] {
            assert_eq!(text_sensor_state(config(key), &clear), None, "{key}");
            assert_eq!(text_sensor_state(config(key), &[(String::new(), true)]), None, "{key}");
            assert_eq!(text_sensor_state(config(key), &[("2026.2.3".into(), true)]).as_deref(), Some("2026.2.3"));
            // (what the template gives is trimmed: spaces at either end are dropped)
            assert_eq!(text_sensor_state(config(key), &[(" 2026.2.3 ".into(), true)]).as_deref(), Some("2026.2.3"));
        }
        // the place: empty is a value of its own (at no saved place), sent alone
        let mut away = item(80.0);
        away.place = None;
        let gone = changed(&l, 7, &away, &mut sent);
        let place = on(&gone, "sentry-mate/cars/c7/place");
        assert_eq!(place, [(String::new(), true)]);
        assert_eq!(text_sensor_state(config("place"), &place).as_deref(), Some(""));
    }

    #[test]
    fn an_enum_value_no_longer_known_turns_unknown_too() {
        // Home Assistant refuses an empty message on an enum sensor (not one of its options) and keeps the last one
        let l = layout(false, Units::default());
        let mut sent = Sent::default();
        let mut charging = item(80.0);
        charging.now.sample.charge_kind = Some(model::ChargeKind::Dc);
        let topic = "sentry-mate/cars/c7/charge_kind";
        assert_eq!(on(&changed(&l, 7, &charging, &mut sent), topic), [("dc".to_string(), true)]);
        assert_eq!(
            on(&changed(&l, 7, &item(80.0), &mut sent), topic),
            [(NONE.to_string(), false), (String::new(), true)]
        );
    }

    #[test]
    fn an_items_none_and_clear_are_counted_together_so_a_drop_sends_both_again_in_order() {
        // the flight counts every message of an item: a link that drops between the `None` and the clear leaves the
        // item unconfirmed, and it goes back to the queue whole (its messages are made again, in the same order)
        let l = layout(false, Units::default());
        let mut cache = SentCache::new(4);
        let mut it = item(80.0);
        it.now.off_can.locked =
            Some(model::Sourced { value: true, at_ms: 1, input: model::Input::TeslaApi, stale: true });
        let state = Item::State(7, Pending::Now(Box::new(it)));
        let first = messages_for(&l, &state, &mut cache);
        let i = first.iter().position(|m| m.payload == NONE).unwrap();
        let mut f = Flight::default();
        f.push(first.len() as u64, state.clone());
        let left = f.unconfirmed(i as u64 + 1, &mut cache);
        assert_eq!(left, vec![state.clone()], "the None alone acknowledged: not confirmed");
        // a new connection starts with nothing sent on it (worker.rs `cache.clear()`): the same messages, in order
        cache.clear();
        let again = messages_for(&l, &state, &mut cache);
        let pairs = |m: &[Message]| on(m, "sentry-mate/cars/c7/locked");
        assert_eq!(pairs(&again), pairs(&first));
        assert_eq!(pairs(&again), [(NONE.to_string(), false), (String::new(), true)]);
    }

    /// What a car's newest values cost to turn into messages (docs/plans/performance.md, "MQTT"): by hand,
    /// `cargo test --release -p mqtt measure_a_sample -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, run by hand in release"]
    #[allow(clippy::print_stdout)]
    fn measure_a_sample() {
        let l = layout(true, Units::default());
        let mut sent = Sent::default();
        let first = changed(&l, 7, &item(80.0), &mut sent);
        let (configs, values) = first
            .iter()
            .fold((0, 0), |(c, v), m| if m.topic.starts_with("homeassistant/") { (c + 1, v) } else { (c, v + 1) });
        let bytes: usize = first.iter().map(|m| m.topic.len() + m.payload.len()).sum();
        let n = 20_000u32;
        let t = std::time::Instant::now();
        for _ in 0..n {
            assert!(changed(&l, 7, &item(80.0), &mut sent).is_empty());
        }
        let same = t.elapsed().as_secs_f64() * 1e6 / f64::from(n);
        let t = std::time::Instant::now();
        let mut msgs = 0;
        for i in 0..n {
            let mut it = item(50.0 + f64::from(i % 300) / 10.0);
            it.now.at_ms += u64::from(i) * 1000;
            msgs += changed(&l, 7, &it, &mut sent).len();
        }
        let moving = t.elapsed().as_secs_f64() * 1e6 / f64::from(n);
        let t = std::time::Instant::now();
        for i in 0..2_000u32 {
            let mut it = item(80.0);
            it.info.name = format!("Car {i}");
            std::hint::black_box(changed(&l, 7, &it, &mut sent));
        }
        let renamed = t.elapsed().as_secs_f64() * 1e6 / 2_000.0;
        println!(
            "mqtt: the first time {configs} discovery configs and {values} values ({bytes} bytes); a sample with \
             nothing new {same:.1} us and no message; one with the charge level and time new {moving:.1} us and \
             {:.1} messages; a renamed car (every config again) {renamed:.0} us",
            f64::from(u32::try_from(msgs).unwrap_or(u32::MAX)) / f64::from(n)
        );
    }

    #[test]
    fn forget_clears_everything() {
        let l = layout(true, Units::default());
        let mut cache = SentCache::new(16);
        let _ = messages_for(&l, &Item::State(7, Pending::Now(Box::new(item(50.0)))), &mut cache);
        let msgs = messages_for(&l, &Item::State(7, Pending::Forget), &mut cache);
        assert!(msgs.iter().all(|m| m.payload.is_empty() && m.retain));
        assert!(msgs.iter().any(|m| m.topic == "sentry-mate/cars/c7/soc"));
        assert!(msgs.iter().any(|m| m.topic == "homeassistant/sensor/sentry-mate_c7/soc/config"));
        assert_eq!(cache.len(), 0);
        // and a car that comes back is sent in full
        let back = messages_for(&l, &Item::State(7, Pending::Now(Box::new(item(50.0)))), &mut cache);
        assert!(back.iter().any(|m| m.topic == "sentry-mate/cars/c7/soc"));
    }

    fn publish_of(topic: &str, payload: &[u8], retain: bool) -> rumqttc::Publish {
        let mut p = rumqttc::Publish::new(topic, QoS::AtMostOnce, payload.to_vec());
        p.retain = retain;
        p
    }

    #[test]
    fn only_home_assistants_birth_counts() {
        let t = "homeassistant/status";
        assert!(is_birth(t, &publish_of(t, b"online", false)));
        assert!(!is_birth(t, &publish_of(t, b"online", true)), "the copy kept from an earlier start");
        let others: [&[u8]; 7] =
            [b"offline", b"Online", b"online ", b" online", b"", b"onlineonlineonline", &[b'x'; 900]];
        for other in others {
            assert!(!is_birth(t, &publish_of(t, other, false)), "{other:?}");
        }
        for topic in ["homeassistant/status/x", "homeassistant/statu", "Homeassistant/status", "sentry-mate/status"] {
            assert!(!is_birth(t, &publish_of(topic, b"online", false)), "{topic}");
        }
    }

    #[test]
    fn subscribed_only_with_discovery_and_never_to_the_links_own_status() {
        let mut l = layout(false, Units::default());
        assert_eq!(birth_topic(&l).as_deref(), Some("homeassistant/status"));
        l.discovery = false;
        assert_eq!(birth_topic(&l), None);
        // one prefix for both: the link's own `online` would come back as a birth
        let same = crate::Settings {
            prefix: "homeassistant".into(),
            discovery_prefix: "homeassistant".into(),
            discovery: true,
            ..crate::Settings::default()
        };
        assert_eq!(birth_topic(&Layout::new(&same).unwrap()), None);
    }

    #[test]
    fn births_are_taken_once_per_gap_after_a_short_wait() {
        let shared = Shared::new(Queue::new(4, 4));
        let gap = Duration::from_secs(60);
        assert!(!birth_due_now(&shared), "nothing asked");
        assert!(take_birth(&shared, gap, Duration::ZERO));
        assert!(!take_birth(&shared, gap, Duration::ZERO), "another within the gap");
        assert!(birth_due_now(&shared) && !birth_due_now(&shared), "due once");
        *shared.last_birth() = Instant::now().checked_sub(gap);
        let jitter = Duration::from_secs(5);
        let before = Instant::now();
        assert!(take_birth(&shared, gap, jitter), "once the gap is over");
        let due = shared.birth_due().unwrap();
        assert!(due >= before && due <= Instant::now() + jitter, "within the wait");
        // the round waits in what outlives a connection: one lost during the wait still has it on the next
        *shared.birth_due() = Some(Instant::now());
        assert!(birth_due_now(&shared));
    }

    #[test]
    fn a_birth_and_an_admins_round_are_one_round() {
        let gap = Duration::from_secs(60);
        // an admin's round began a moment ago: a birth now is not taken
        let shared = Shared::new(Queue::new(4, 4));
        *shared.last_rediscover() = Some(Instant::now());
        assert!(!take_birth(&shared, gap, Duration::ZERO) && !birth_due_now(&shared));
        // a birth taken, then an admin's round during its wait: the birth's round is dropped
        let shared = Shared::new(Queue::new(4, 4));
        assert!(take_birth(&shared, gap, Duration::ZERO));
        *shared.last_rediscover() = Some(Instant::now());
        assert!(!birth_due_now(&shared) && shared.birth_due().is_none(), "dropped, not kept for later");
        // long after an admin's round, a birth is taken as usual
        let shared = Shared::new(Queue::new(4, 4));
        *shared.last_rediscover() = Instant::now().checked_sub(crate::REDISCOVER_GAP);
        assert!(take_birth(&shared, gap, Duration::ZERO) && birth_due_now(&shared));
    }

    #[test]
    fn a_packet_too_big_pauses_the_subscription_for_a_while() {
        let shared = Shared::new(Queue::new(4, 4));
        assert!(!subscribe_paused_now(&shared));
        let big = rumqttc::ConnectionError::MqttState(rumqttc::StateError::Deserialization(
            rumqttc::Error::PayloadSizeLimitExceeded(2048),
        ));
        assert!(too_big(&big));
        assert!(!too_big(&rumqttc::ConnectionError::NetworkTimeout));
        pause_subscribe(&shared, "homeassistant/status");
        assert!(subscribe_paused_now(&shared));
        *shared.subscribe_paused() = Instant::now().checked_sub(Duration::from_secs(1));
        assert!(!subscribe_paused_now(&shared) && shared.subscribe_paused().is_none(), "subscribed again after");
    }

    #[test]
    fn random_waits_stay_within_their_bound() {
        assert_eq!(random_up_to(Duration::ZERO), Duration::ZERO);
        let most = Duration::from_millis(5_000);
        let waits: Vec<_> = (0..200).map(|_| random_up_to(most)).collect();
        assert!(waits.iter().all(|w| *w <= most));
        assert!(waits.iter().any(|w| *w != waits[0]), "not all the same");
    }

    #[test]
    fn a_refused_subscription_is_said_once() {
        let shared = Shared::new(Queue::new(4, 4));
        let q = model::feed::Query { limit: 500, kind: Some("subscribe".into()), ..Default::default() };
        let count = || {
            model::feed::page(FEED, &q, feed_now())
                .items
                .iter()
                .filter(|i| i.code.as_deref() == Some("subscribe_refused"))
                .count()
        };
        let before = count();
        subscribe_refused(&shared, "homeassistant/status");
        subscribe_refused(&shared, "homeassistant/status");
        assert_eq!(count(), before + 1);
    }

    /// A broker that takes the connection and then never says a word: a stop does not wait for it for long, and an
    /// event it was handed but never acknowledged is there for the next publisher.
    #[tokio::test]
    async fn a_stop_on_a_silent_link_keeps_the_event_it_had_sent() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen, mut handed) = watch::channel(false);
        tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            assert!(tcp.read(&mut buf).await.unwrap() > 0, "the CONNECT");
            tcp.write_all(&[0x20, 2, 0, 0]).await.unwrap();
            buf.clear();
            while tcp.read_buf(&mut buf).await.is_ok_and(|n| n > 0) {
                if buf.windows(6).any(|w| w == b"/event") {
                    let _ = seen.send(true);
                }
            }
        });
        let cfg = Config {
            layout: layout(false, Units::default()),
            options: MqttOptions::new("sentry-mate-test", "127.0.0.1", port),
            connect_timeout_s: 30,
            cache_cars: 4,
            reconnect_min: Duration::from_millis(10),
            reconnect_max: Duration::from_millis(10),
            birth_gap: Duration::ZERO,
            birth_jitter: Duration::ZERO,
            stop_wait: Duration::from_millis(20),
            describe: "test".into(),
        };
        let shared = std::sync::Arc::new(Shared::new(Queue::new(4, 4)));
        let event = crate::Event::DriveStarted { drive: Box::new(crate::render::tests::drive(7)), start_place: None };
        shared.queue().put_event(event.clone());
        let (stop, stop_rx) = watch::channel(false);
        let task = tokio::spawn(run(shared.clone(), cfg, stop_rx));
        handed.wait_for(|s| *s).await.unwrap();
        assert_eq!(shared.queue().events_len(), 0, "the connection has it");
        stop.send(true).unwrap();
        task.await.unwrap();
        assert_eq!(shared.queue().take_events(), [event]);
    }

    #[test]
    fn flight_confirms_in_order() {
        let ev = |soc| Item::State(1, Pending::Now(Box::new(item(soc))));
        let mut f = Flight::default();
        f.push(3, ev(1.0));
        f.push(5, ev(2.0));
        f.push(9, ev(3.0));
        f.confirm(4);
        assert_eq!(f.items.len(), 2);
        let left = f.unconfirmed(5, &mut SentCache::new(4));
        assert_eq!(left, vec![ev(3.0)]);
        assert!(f.items.is_empty());
    }
}
