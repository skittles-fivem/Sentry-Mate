//! One client's connection: its CONNECT within [`super::Limits::connect_wait`], then its packets, the messages for
//! it, and its keepalive (nothing read for 1.5 times its keepalive closes it), until it ends.
//!
//! How it ends says whether its will is published: not after its DISCONNECT, nor when the broker was turned off or
//! its login removed; after a lost connection, a keepalive timeout, a broken packet, a queue that stayed full, and
//! when another connection with its client id took over (the new one publishes it, before it goes on).

use super::codec::{self, Packet, ProtoError, Publish};
use super::{Admitted, Broker, KillWhy, Note, Out, topic};
use bytes::{Bytes, BytesMut};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

/// How a connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Disconnect,
    Lost,
    Timeout,
    Protocol,
    Killed(KillWhy),
}

impl End {
    fn code(self) -> &'static str {
        match self {
            End::Disconnect => "disconnect",
            End::Lost => "lost",
            End::Timeout => "timeout",
            End::Protocol => "protocol_error",
            End::Killed(KillWhy::TakenOver) => "taken_over",
            End::Killed(KillWhy::Removed) => "removed",
            End::Killed(KillWhy::Off) => "turned_off",
            End::Killed(KillWhy::TooSlow) => "too_slow",
            End::Killed(KillWhy::None) => "lost",
        }
    }

    /// Whether its will is published by it (a takeover's and a slow client's were published already).
    fn will(self) -> bool {
        matches!(self, End::Lost | End::Timeout | End::Protocol)
    }
}

/// A token bucket.
struct Bucket {
    tokens: f64,
    per_s: f64,
    burst: f64,
    at: Instant,
}

impl Bucket {
    fn new(per_s: f64, burst: f64) -> Bucket {
        Bucket { tokens: burst, per_s, burst, at: Instant::now() }
    }

    fn take(&mut self, n: f64) -> bool {
        let now = Instant::now();
        self.tokens = (self.tokens + now.duration_since(self.at).as_secs_f64() * self.per_s).min(self.burst);
        self.at = now;
        if self.tokens >= n {
            self.tokens -= n;
            true
        } else {
            false
        }
    }

    /// Takes `n` (going into debt): how long to wait for them.
    fn wait(&mut self, n: f64) -> Duration {
        let now = Instant::now();
        self.tokens = (self.tokens + now.duration_since(self.at).as_secs_f64() * self.per_s).min(self.burst);
        self.at = now;
        self.tokens -= n.min(self.burst);
        if self.tokens >= 0.0 { Duration::ZERO } else { Duration::from_secs_f64(-self.tokens / self.per_s) }
    }
}

/// Filters a client's SUBSCRIBEs may look through the retained messages with, a second, and at once.
const SCANS_PER_S: f64 = 64.0;
const SCANS_BURST: f64 = 256.0;

async fn write<S: AsyncWrite + Unpin>(s: &mut S, p: &Packet, wait: Duration) -> bool {
    let bytes = codec::to_bytes(p);
    let go = async {
        s.write_all(&bytes).await?;
        s.flush().await
    };
    matches!(tokio::time::timeout(wait, go).await, Ok(Ok(())))
}

/// The next whole packet, reading more as needed. `Err(None)`: the connection ended.
async fn read_packet<S: AsyncRead + Unpin>(
    s: &mut S,
    buf: &mut BytesMut,
    max: usize,
) -> Result<Packet, Option<ProtoError>> {
    loop {
        if let Some(p) = codec::take(buf, max).map_err(Some)? {
            return Ok(p);
        }
        match s.read_buf(buf).await {
            Ok(0) | Err(_) => return Err(None),
            Ok(_) => {}
        }
    }
}

pub(super) async fn run<S>(broker: Arc<Broker>, mut s: S, ip: IpAddr, on_auth: impl FnOnce())
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let l = broker.limits.clone();
    let mut buf = BytesMut::with_capacity(4096);
    let refused = |why: &'static str, login: Option<String>, client_id: Option<String>| Note {
        kind: "refused",
        ok: false,
        code: Some(why),
        login,
        client_id,
        ip: Some(ip),
        topic: None,
    };
    let first = tokio::time::timeout(l.connect_wait, read_packet(&mut s, &mut buf, l.max_packet)).await;
    let c = match first {
        Ok(Ok(Packet::Connect(c))) => c,
        Ok(Err(Some(ProtoError::Unacceptable))) => {
            broker.note(refused("bad_protocol", None, None));
            write(&mut s, &Packet::ConnAck { session_present: false, code: 1 }, l.write_wait).await;
            return;
        }
        _ => return,
    };
    let a: Admitted = match broker.admit(&c, ip) {
        Ok(a) => a,
        Err(r) => {
            // (not while off: nothing is kept of what a client sends a broker no one turned on)
            if r.why != "off" {
                broker.note(refused(r.why, c.username.clone(), Some(c.client_id.clone())));
            }
            if r.delay {
                tokio::time::sleep(l.fail_delay).await;
            }
            write(&mut s, &Packet::ConnAck { session_present: false, code: r.code }, l.write_wait).await;
            return;
        }
    };
    let Admitted { conn, client_id, login, mut rx, queued, kill } = a;
    let note = |kind: &'static str, ok: bool, code: Option<&'static str>, topic: Option<String>| Note {
        kind,
        ok,
        code,
        login: Some(login.username.clone()),
        client_id: Some(client_id.clone()),
        ip: Some(ip),
        topic,
    };
    // (from here the session goes when this ends, however it ends)
    let mut ending = Ending { broker: broker.clone(), conn, client_id: client_id.clone(), will: true };
    if !write(&mut s, &Packet::ConnAck { session_present: false, code: 0 }, l.write_wait).await {
        return;
    }
    on_auth();
    broker.note(note("connected", true, None, None));

    let keepalive = if c.keepalive == 0 { l.idle_cap } else { Duration::from_millis(u64::from(c.keepalive) * 1500) };
    let mut last_read = Instant::now();
    let mut local = Pending::default();
    let mut inflight: HashSet<u16> = HashSet::new();
    let mut next_pkid: u16 = 0;
    let mut msgs = Bucket::new(l.rate_msgs, l.burst_msgs);
    let mut bytes = Bucket::new(l.rate_bytes, l.burst_bytes);
    let mut scans = Bucket::new(SCANS_PER_S, SCANS_BURST);
    let mut told_refusal = false;
    let end: End = 'conn: loop {
        // the whole packets read already (those that came with the CONNECT too), before waiting for more
        loop {
            let p = match codec::take(&mut buf, l.max_packet) {
                Ok(Some(p)) => p,
                Ok(None) => break,
                Err(_) => break 'conn End::Protocol,
            };
            match p {
                Packet::Publish(p) => {
                    if p.qos > 1 || !topic::valid_name(&p.topic) {
                        break 'conn End::Protocol;
                    }
                    if !login.access.may_publish(&p.topic) {
                        broker.counters.refused_publish.fetch_add(1, Ordering::Relaxed);
                        if !told_refusal {
                            told_refusal = true;
                            broker.note(note("publish_refused", false, Some("not_allowed"), Some(p.topic.clone())));
                            broker.error(
                                "publish_refused",
                                format!("{} may not publish on {}.", login.username, p.topic),
                            );
                        }
                    } else if !(p.retain || msgs.take(1.0)) || !bytes.take((p.payload.len() + p.topic.len()) as f64) {
                        broker.counters.dropped_rate.fetch_add(1, Ordering::Relaxed);
                    } else {
                        broker.publish_from(&p, &login.id);
                    }
                    if p.qos == 1 && !write(&mut s, &Packet::PubAck(p.pkid), l.write_wait).await {
                        break 'conn End::Lost;
                    }
                }
                Packet::PubAck(id) => {
                    inflight.remove(&id);
                }
                Packet::Subscribe { pkid, filters } => {
                    // each filter once (the last QoS asked for it wins, as for a filter subscribed again), and the
                    // retained messages looked through at most [`SCANS_PER_S`] filters a second
                    let mut distinct: Vec<(String, u8)> = Vec::new();
                    for (f, q) in &filters {
                        match distinct.iter_mut().find(|(x, _)| x == f) {
                            Some(d) => d.1 = (*q).min(1),
                            None => distinct.push((f.clone(), (*q).min(1))),
                        }
                    }
                    let wait = scans.wait(distinct.len() as f64);
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                    let mut granted: Vec<(String, u8)> = Vec::with_capacity(distinct.len());
                    for (f, q) in distinct {
                        let ok = topic::valid_filter(&f)
                            && login.access.may_subscribe(&f)
                            && broker.subscribe(conn, &client_id, &f, q, |t, p, q| local.add(t, p, q));
                        if ok {
                            granted.push((f, q));
                        } else {
                            broker.counters.refused_subscribe.fetch_add(1, Ordering::Relaxed);
                            broker.note(note("subscribe_refused", false, Some("not_allowed"), Some(f.clone())));
                            broker.error("subscribe_refused", format!("{} may not subscribe to {f}.", login.username));
                        }
                    }
                    let codes = filters
                        .iter()
                        .map(|(f, _)| granted.iter().find(|(x, _)| x == f).map_or(0x80, |(_, q)| *q))
                        .collect();
                    if !write(&mut s, &Packet::SubAck { pkid, codes }, l.write_wait).await {
                        break 'conn End::Lost;
                    }
                    // (a SUBSCRIBE's work is the server's: let the other connections run)
                    tokio::task::yield_now().await;
                }
                Packet::Unsubscribe { pkid, filters } => {
                    for f in &filters {
                        broker.unsubscribe(conn, &client_id, f);
                    }
                    if !write(&mut s, &Packet::UnsubAck(pkid), l.write_wait).await {
                        break 'conn End::Lost;
                    }
                }
                Packet::PingReq => {
                    if !write(&mut s, &Packet::PingResp, l.write_wait).await {
                        break 'conn End::Lost;
                    }
                }
                Packet::Disconnect => break 'conn End::Disconnect,
                // a second CONNECT, and what only a server sends
                _ => break 'conn End::Protocol,
            }
        }
        let room = inflight.len() < l.inflight;
        tokio::select! {
            biased;
            () = kill.notify.notified() => {
                let why = kill.why();
                if why == KillWhy::Off {
                    farewell(&broker, &mut s, &mut rx, l.write_wait).await;
                }
                break End::Killed(why);
            }
            () = tokio::time::sleep_until(last_read + keepalive) => break End::Timeout,
            r = s.read_buf(&mut buf) => {
                match r {
                    Ok(0) | Err(_) => break End::Lost,
                    Ok(_) => last_read = Instant::now(),
                }
            }
            o = next_out(&mut local, &mut rx), if room => {
                if o.counted {
                    queued.fetch_sub(o.payload.len() + o.topic.len(), Ordering::Relaxed);
                }
                let pkid = if o.qos > 0 {
                    loop {
                        next_pkid = next_pkid.wrapping_add(1).max(1);
                        if !inflight.contains(&next_pkid) {
                            break next_pkid;
                        }
                    }
                } else {
                    0
                };
                if o.qos > 0 {
                    inflight.insert(pkid);
                }
                let p = Packet::Publish(Publish {
                    dup: false,
                    qos: o.qos,
                    retain: o.retain,
                    topic: o.topic.to_string(),
                    pkid,
                    payload: o.payload,
                });
                if !write(&mut s, &p, l.write_wait).await {
                    break End::Lost;
                }
                broker.counters.messages_out.fetch_add(1, Ordering::Relaxed);
            }
        }
    };
    ending.will = end.will();
    drop(ending);
    broker.note(note("disconnected", matches!(end, End::Disconnect), Some(end.code()), None));
}

/// The retained messages SUBSCRIBEs asked for, waiting to go out: each topic once (a topic asked for again while it
/// waits keeps its place, with the newer message and the higher QoS), so they are never more than the retained
/// messages there are, however often a client subscribes without reading.
#[derive(Default)]
pub(super) struct Pending {
    order: VecDeque<Arc<str>>,
    by_topic: HashMap<Arc<str>, (Bytes, u8)>,
}

impl Pending {
    pub(super) fn add(&mut self, topic: &str, payload: &Bytes, qos: u8) {
        match self.by_topic.get_mut(topic) {
            Some(x) => *x = (payload.clone(), x.1.max(qos)),
            None => {
                let t: Arc<str> = Arc::from(topic);
                self.order.push_back(t.clone());
                self.by_topic.insert(t, (payload.clone(), qos));
            }
        }
    }

    pub(super) fn pop(&mut self) -> Option<Out> {
        let topic = self.order.pop_front()?;
        let (payload, qos) = self.by_topic.remove(&topic)?;
        Some(Out { topic, payload, qos, retain: true, counted: false })
    }
}

/// Ends a connection's session however its task ends (even dropped from outside, as when the web port closes it to
/// make room): the session goes, and its will is published unless [`Ending::will`] was cleared.
struct Ending {
    broker: Arc<Broker>,
    conn: u64,
    client_id: String,
    will: bool,
}

impl Drop for Ending {
    fn drop(&mut self) {
        self.broker.end(self.conn, &self.client_id, self.will);
    }
}

/// A connection turned off sends what was queued for it within this, in all.
const FAREWELL_WAIT: Duration = Duration::from_secs(1);

/// Turned off: what was queued for the client already (Sentry Mate's `offline` status among it: [`Broker::turn_off_with`])
/// goes out before the connection closes, within [`FAREWELL_WAIT`] in all, each at QoS 0 (nothing could be sent
/// again after).
async fn farewell<S: AsyncWrite + Unpin>(
    broker: &Broker,
    s: &mut S,
    rx: &mut tokio::sync::mpsc::Receiver<Out>,
    write_wait: Duration,
) {
    let deadline = Instant::now() + FAREWELL_WAIT;
    while let Ok(o) = rx.try_recv() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        let p = Packet::Publish(Publish {
            dup: false,
            qos: 0,
            retain: o.retain,
            topic: o.topic.to_string(),
            pkid: 0,
            payload: o.payload,
        });
        if !write(s, &p, write_wait.min(left)).await {
            return;
        }
        broker.counters.messages_out.fetch_add(1, Ordering::Relaxed);
    }
}

/// The next message to send: a retained one a SUBSCRIBE asked for first, then the queue's. `None`: the queue is
/// closed (the connection is being taken over or closed: its kill follows).
async fn next_out(local: &mut Pending, rx: &mut tokio::sync::mpsc::Receiver<Out>) -> Out {
    if let Some(o) = local.pop() {
        return o;
    }
    match rx.recv().await {
        Some(o) => o,
        // (nothing more will come: wait for the kill rather than spin)
        None => std::future::pending().await,
    }
}
