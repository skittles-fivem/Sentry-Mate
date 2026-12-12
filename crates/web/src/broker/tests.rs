#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The broker over in-memory connections: sign-in, access, QoS 1, retained messages, wills, keepalive, limits, and
//! bytes that are no packet (none of it panics).

use super::acl::Access;
use super::codec::{self, Connect, Packet, Publish, Will};
use super::*;
use bytes::BytesMut;
use sha2::Digest;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

fn login(id: &str, user: &str, pass: &str, access: Access) -> Login {
    Login { id: id.into(), username: user.into(), password_sha256: sha2::Sha256::digest(pass).into(), access }
}

fn bridge() -> Login {
    login("b1", "bridge", "bridge-pass", Access::Bridge { prefix: "screenmate".into() })
}

fn reader() -> Login {
    login("b2", "usb", "usb-pass", Access::Read { prefixes: vec!["screenmate".into(), "sentrymate".into()] })
}

fn quick() -> Limits {
    Limits { fail_delay: Duration::from_millis(5), ..Limits::default() }
}

fn kit_with(limits: Limits) -> Arc<Broker> {
    let b = Broker::new(limits);
    b.set_logins(vec![bridge(), reader()]);
    b.set_enabled(true);
    b
}

fn kit() -> Arc<Broker> {
    kit_with(quick())
}

struct Client {
    s: DuplexStream,
    buf: BytesMut,
}

const IP: &str = "192.0.2.10";

fn open_from(b: &Arc<Broker>, ip: &str) -> Client {
    let (server, client) = tokio::io::duplex(1 << 20);
    let b = b.clone();
    let ip: IpAddr = ip.parse().unwrap();
    tokio::spawn(async move { b.serve(server, ip, || {}).await });
    Client { s: client, buf: BytesMut::new() }
}

fn open(b: &Arc<Broker>) -> Client {
    open_from(b, IP)
}

fn connect_packet(user: Option<&str>, pass: Option<&str>, id: &str, will: Option<Will>, keepalive: u16) -> Packet {
    Packet::Connect(Connect {
        clean: true,
        keepalive,
        client_id: id.into(),
        will,
        username: user.map(str::to_string),
        password: pass.map(|p| Bytes::copy_from_slice(p.as_bytes())),
    })
}

fn publish(topic: &str, payload: &str, qos: u8, retain: bool, pkid: u16) -> Packet {
    Packet::Publish(Publish {
        dup: false,
        qos,
        retain,
        topic: topic.into(),
        pkid,
        payload: Bytes::copy_from_slice(payload.as_bytes()),
    })
}

impl Client {
    async fn send(&mut self, p: &Packet) {
        let _ = self.s.write_all(&codec::to_bytes(p)).await;
    }

    async fn raw(&mut self, b: &[u8]) {
        let _ = self.s.write_all(b).await;
    }

    async fn recv_within(&mut self, wait: Duration) -> Result<Option<Packet>, ()> {
        let read = async {
            loop {
                if let Some(p) = codec::take(&mut self.buf, 1 << 20).ok()? {
                    return Some(p);
                }
                match self.s.read_buf(&mut self.buf).await {
                    Ok(0) | Err(_) => return None,
                    Ok(_) => {}
                }
            }
        };
        tokio::time::timeout(wait, read).await.map_err(|_| ())
    }

    /// The next packet (`None`: closed).
    async fn recv(&mut self) -> Option<Packet> {
        self.recv_within(Duration::from_secs(60)).await.expect("a packet or the end within 60 s")
    }

    async fn closed(&mut self) -> bool {
        self.recv().await.is_none()
    }

    /// Nothing comes for a moment (and it is not closed).
    async fn quiet(&mut self) -> bool {
        matches!(self.recv_within(Duration::from_millis(150)).await, Err(()))
    }

    async fn publish_of(&mut self) -> Publish {
        match self.recv().await {
            Some(Packet::Publish(p)) => p,
            other => panic!("not a PUBLISH: {other:?}"),
        }
    }
}

/// A CONNECT as MQTT 3.1 sends it (`MQIsdp`, level 3; otherwise the same packet).
fn as_31(p: &Packet) -> Vec<u8> {
    let b = codec::to_bytes(p).to_vec();
    assert!(b[1] < 126 && &b[2..9] == b"\x00\x04MQTT\x04", "a short 3.1.1 CONNECT");
    let mut out = vec![0x10, b[1] + 2, 0, 6];
    out.extend_from_slice(b"MQIsdp");
    out.push(3);
    out.extend_from_slice(&b[9..]);
    out
}

async fn signed(b: &Arc<Broker>, user: &str, pass: &str, id: &str) -> Client {
    let mut c = open(b);
    c.send(&connect_packet(Some(user), Some(pass), id, None, 30)).await;
    assert_eq!(c.recv().await, Some(Packet::ConnAck { session_present: false, code: 0 }), "{user} signs in");
    c
}

async fn code_of(b: &Arc<Broker>, p: Packet) -> Option<Packet> {
    let mut c = open(b);
    c.send(&p).await;
    c.recv().await
}

fn connack(code: u8) -> Option<Packet> {
    Some(Packet::ConnAck { session_present: false, code })
}

async fn subscribe(c: &mut Client, filters: &[(&str, u8)]) -> Vec<u8> {
    c.send(&Packet::Subscribe { pkid: 1, filters: filters.iter().map(|(f, q)| (f.to_string(), *q)).collect() }).await;
    match c.recv().await {
        Some(Packet::SubAck { pkid: 1, codes }) => codes,
        other => panic!("not a SUBACK: {other:?}"),
    }
}

#[tokio::test]
async fn sign_in_and_its_refusals() {
    let b = kit();
    let _ok = signed(&b, "bridge", "bridge-pass", "canbridge-1").await;
    assert_eq!(code_of(&b, connect_packet(Some("bridge"), Some("wrong"), "x", None, 30)).await, connack(4));
    assert_eq!(code_of(&b, connect_packet(Some("nobody"), Some("bridge-pass"), "x", None, 30)).await, connack(4));
    assert_eq!(code_of(&b, connect_packet(None, None, "x", None, 30)).await, connack(4));
    // an empty client id: given one with a clean session, refused without
    assert_eq!(code_of(&b, connect_packet(Some("usb"), Some("usb-pass"), "", None, 30)).await, connack(0));
    let unclean = Packet::Connect(Connect {
        clean: false,
        keepalive: 30,
        client_id: String::new(),
        will: None,
        username: Some("usb".into()),
        password: Some(Bytes::from_static(b"usb-pass")),
    });
    assert_eq!(code_of(&b, unclean).await, connack(2));
    assert_eq!(code_of(&b, connect_packet(Some("usb"), Some("usb-pass"), &"x".repeat(65), None, 30)).await, connack(2));
    // MQTT 3.1 (MQIsdp): taken as 3.1.1, so its answer is the login's (Paho retries a refused 3.1.1 CONNECT as 3.1)
    let mut c = open(&b);
    c.raw(&[0x10, 15, 0, 6, b'M', b'Q', b'I', b's', b'd', b'p', 3, 2, 0, 30, 0, 1, b'x']).await;
    assert_eq!(c.recv().await, connack(4), "no login: as for 3.1.1");
    let mut c = open(&b);
    c.raw(&as_31(&connect_packet(Some("bridge"), Some("wrong"), "x", None, 30))).await;
    assert_eq!(c.recv().await, connack(4));
    let mut c = open(&b);
    c.raw(&as_31(&connect_packet(Some("bridge"), Some("bridge-pass"), "paho-31", None, 30))).await;
    assert_eq!(c.recv().await, connack(0));
    c.send(&Packet::PingReq).await;
    assert_eq!(c.recv().await, Some(Packet::PingResp));
    // MQTT 5: CONNACK 1
    let mut c = open(&b);
    c.raw(&[0x10, 13, 0, 4, b'M', b'Q', b'T', b'T', 5, 2, 0, 30, 0, 1, b'x']).await;
    assert_eq!(c.recv().await, connack(1));
    // the first packet not a CONNECT: closed without an answer
    let mut c = open(&b);
    c.send(&Packet::PingReq).await;
    assert!(c.closed().await);
    // off: CONNACK 3 ("not available")
    b.set_enabled(false);
    assert_eq!(code_of(&b, connect_packet(Some("bridge"), Some("bridge-pass"), "y", None, 30)).await, connack(3));
    let s = b.snapshot();
    assert!(s.auth_failures >= 3, "{s:?}");
    assert_eq!(s.last_error.map(|e| e.0), Some("bad_login".to_string()));
}

#[tokio::test]
async fn an_address_that_fails_too_often_is_refused_for_a_while() {
    let b = kit();
    for _ in 0..b.limits.auth_fails_per_min {
        assert_eq!(code_of(&b, connect_packet(Some("bridge"), Some("guess"), "x", None, 30)).await, connack(4));
    }
    // the right password now: refused all the same, from that address (and its /64 for IPv6) only
    assert_eq!(code_of(&b, connect_packet(Some("bridge"), Some("bridge-pass"), "x", None, 30)).await, connack(5));
    let mut other = open_from(&b, "198.51.100.3");
    other.send(&connect_packet(Some("bridge"), Some("bridge-pass"), "x", None, 30)).await;
    assert_eq!(other.recv().await, connack(0));
}

#[tokio::test]
async fn each_login_publishes_and_reads_only_what_it_may() {
    let b = kit();
    let mut usb = signed(&b, "usb", "usb-pass", "sentryusb-1").await;
    assert_eq!(
        subscribe(
            &mut usb,
            &[
                ("screenmate/json/BMSminPackTemperature", 0),
                ("screenmate/status", 0),
                ("#", 0),
                ("+/status", 0),
                ("$SYS/#", 0),
                ("other/x", 0),
                ("a/#/b", 0)
            ]
        )
        .await,
        vec![0, 0, 0x80, 0x80, 0x80, 0x80, 0x80]
    );
    let mut br = signed(&b, "bridge", "bridge-pass", "canbridge-1").await;
    br.send(&publish("screenmate/json/BMSminPackTemperature", r#"{"value":21.5}"#, 0, false, 0)).await;
    let p = usb.publish_of().await;
    assert_eq!(
        (p.topic.as_str(), &p.payload[..], p.qos, p.retain),
        ("screenmate/json/BMSminPackTemperature", &br#"{"value":21.5}"#[..], 0, false)
    );
    // outside its prefix: dropped (a QoS 1 one still acknowledged)
    br.send(&publish("sentrymate/red/status", "x", 1, false, 5)).await;
    assert_eq!(br.recv().await, Some(Packet::PubAck(5)));
    // a reader publishes nothing
    usb.send(&publish("screenmate/status", "offline", 1, true, 9)).await;
    assert_eq!(usb.recv().await, Some(Packet::PubAck(9)));
    assert!(usb.quiet().await, "its own publish never reached it");
    assert_eq!(b.retained("screenmate/status"), None);
    let s = b.snapshot();
    assert_eq!((s.refused_publish, s.refused_subscribe), (2, 5));
    // a will outside its prefix: CONNACK 5
    let w = Will { topic: "elsewhere/status".into(), payload: Bytes::from_static(b"offline"), qos: 1, retain: true };
    assert_eq!(code_of(&b, connect_packet(Some("bridge"), Some("bridge-pass"), "w", Some(w), 30)).await, connack(5));
}

#[tokio::test]
async fn qos_1_is_acknowledged_and_delivered_at_the_lower_qos() {
    let b = kit();
    let mut q1 = signed(&b, "usb", "usb-pass", "reader-1").await;
    let mut q0 = signed(&b, "usb", "usb-pass", "reader-0").await;
    assert_eq!(subscribe(&mut q1, &[("screenmate/#", 2)]).await, vec![1], "QoS 2 asked, 1 granted");
    assert_eq!(subscribe(&mut q0, &[("screenmate/#", 0)]).await, vec![0]);
    let mut br = signed(&b, "bridge", "bridge-pass", "canbridge-1").await;
    br.send(&publish("screenmate/signal/X", "1", 1, false, 42)).await;
    assert_eq!(br.recv().await, Some(Packet::PubAck(42)));
    let p = q1.publish_of().await;
    assert_eq!(p.qos, 1);
    assert_ne!(p.pkid, 0);
    q1.send(&Packet::PubAck(p.pkid)).await;
    assert_eq!(q0.publish_of().await.qos, 0);
    // a QoS 0 message to a QoS 1 subscription stays QoS 0
    br.send(&publish("screenmate/signal/Y", "2", 0, false, 0)).await;
    assert_eq!(q1.publish_of().await.qos, 0);
}

#[tokio::test]
async fn messages_in_flight_wait_for_their_puback() {
    let b = kit_with(Limits { inflight: 2, ..quick() });
    let mut r = signed(&b, "usb", "usb-pass", "slow").await;
    subscribe(&mut r, &[("screenmate/#", 1)]).await;
    let mut br = signed(&b, "bridge", "bridge-pass", "canbridge-1").await;
    for i in 1..=3u16 {
        br.send(&publish("screenmate/n", &i.to_string(), 1, false, i)).await;
        assert_eq!(br.recv().await, Some(Packet::PubAck(i)));
    }
    let a = r.publish_of().await;
    let _b2 = r.publish_of().await;
    assert!(r.quiet().await, "the third waits: two in flight");
    r.send(&Packet::PubAck(a.pkid)).await;
    assert_eq!(&r.publish_of().await.payload[..], b"3");
}

#[tokio::test]
async fn retained_messages_are_kept_sent_on_subscribe_and_deleted_by_an_empty_one() {
    let b = kit_with(Limits { retained_max: 4, retained_per_login: 2, ..quick() });
    let mut br = signed(&b, "bridge", "bridge-pass", "canbridge-1").await;
    br.send(&publish("screenmate/status", r#"{"online":true}"#, 0, true, 0)).await;
    br.send(&publish("screenmate/json/A", "1", 0, true, 0)).await;
    br.send(&publish("screenmate/json/B", "2", 0, true, 0)).await;
    br.send(&Packet::PingReq).await;
    assert_eq!(br.recv().await, Some(Packet::PingResp));
    assert_eq!(b.snapshot().retained, 2, "the third was not kept: at most 2");
    assert_eq!(b.snapshot().last_error.map(|e| e.0), Some("retained_full".to_string()));
    let mut r = signed(&b, "usb", "usb-pass", "usb-1").await;
    subscribe(&mut r, &[("screenmate/status", 0)]).await;
    let p = r.publish_of().await;
    assert_eq!((p.topic.as_str(), p.retain), ("screenmate/status", true));
    // deleted by an empty retained message: a new subscriber gets nothing
    br.send(&publish("screenmate/status", "", 0, true, 0)).await;
    assert_eq!(&r.publish_of().await.payload[..], b"", "the live one is still delivered");
    let mut r2 = signed(&b, "usb", "usb-pass", "usb-2").await;
    subscribe(&mut r2, &[("screenmate/status", 0)]).await;
    assert!(r2.quiet().await);
    // the bridge login removed: its retained topics go with it
    assert!(b.retained("screenmate/json/A").is_some());
    b.set_logins(vec![reader()]);
    assert!(br.closed().await, "its connection closed now");
    assert_eq!(b.retained("screenmate/json/A"), None);
    assert_eq!(b.snapshot().retained, 0);
}

#[tokio::test]
async fn the_will_goes_out_when_the_connection_is_lost_not_after_disconnect() {
    let b = kit();
    let mut r = signed(&b, "usb", "usb-pass", "usb-1").await;
    subscribe(&mut r, &[("screenmate/status", 0)]).await;
    let will = || {
        Some(Will { topic: "screenmate/status".into(), payload: Bytes::from_static(b"offline"), qos: 1, retain: true })
    };
    let mut br = open(&b);
    br.send(&connect_packet(Some("bridge"), Some("bridge-pass"), "canbridge-1", will(), 30)).await;
    assert_eq!(br.recv().await, connack(0));
    drop(br);
    let p = r.publish_of().await;
    assert_eq!(&p.payload[..], b"offline");
    assert_eq!(b.retained("screenmate/status").as_deref(), Some(&b"offline"[..]), "retained, as asked");
    // after DISCONNECT: no will
    b.clear_retained("screenmate");
    let mut br = open(&b);
    br.send(&connect_packet(Some("bridge"), Some("bridge-pass"), "canbridge-2", will(), 30)).await;
    assert_eq!(br.recv().await, connack(0));
    br.send(&Packet::Disconnect).await;
    assert!(br.closed().await);
    assert!(r.quiet().await);
    assert_eq!(b.retained("screenmate/status"), None);
}

#[tokio::test(start_paused = true)]
async fn keepalive_closes_a_silent_client_and_publishes_its_will() {
    let b = kit();
    // (a reader that asks for no keepalive: it stays through the bridge's minute)
    let mut r = open(&b);
    r.send(&connect_packet(Some("usb"), Some("usb-pass"), "usb-1", None, 0)).await;
    assert_eq!(r.recv().await, connack(0));
    subscribe(&mut r, &[("screenmate/status", 0)]).await;
    let will = Some(Will {
        topic: "screenmate/status".into(),
        payload: Bytes::from_static(b"offline"),
        qos: 0,
        retain: false,
    });
    let mut br = open(&b);
    br.send(&connect_packet(Some("bridge"), Some("bridge-pass"), "canbridge-1", will, 10)).await;
    assert_eq!(br.recv().await, connack(0));
    // pings keep it: 14 s apart (under 1.5 x 10 s) three times
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_secs(14)).await;
        br.send(&Packet::PingReq).await;
        assert_eq!(br.recv().await, Some(Packet::PingResp));
    }
    // then silent: closed after 15 s
    let t0 = tokio::time::Instant::now();
    assert!(br.closed().await);
    let waited = t0.elapsed();
    assert!((Duration::from_secs(14)..=Duration::from_secs(16)).contains(&waited), "{waited:?}");
    assert_eq!(&r.publish_of().await.payload[..], b"offline");
}

#[tokio::test(start_paused = true)]
async fn a_connection_that_never_connects_is_closed() {
    let b = kit();
    let mut c = open(&b);
    assert!(c.closed().await, "closed after the CONNECT wait");
}

#[tokio::test]
async fn limits_on_packets_subscriptions_clients_and_rate() {
    let b = kit_with(Limits {
        max_packet: 1024,
        subs_per_client: 2,
        max_clients: 3,
        rate_msgs: 1.0,
        burst_msgs: 3.0,
        ..quick()
    });
    // a packet over the limit: closed (refused at its header)
    let mut big = signed(&b, "bridge", "bridge-pass", "big").await;
    big.raw(&[0x30, 0x80, 0x10]).await; // remaining length 2048
    assert!(big.closed().await);
    // a remaining length of 5 bytes
    let mut odd = signed(&b, "bridge", "bridge-pass", "odd").await;
    odd.raw(&[0x30, 0xFF, 0xFF, 0xFF, 0xFF, 0x01]).await;
    assert!(odd.closed().await);
    // subscriptions per client
    let mut r = signed(&b, "usb", "usb-pass", "usb-1").await;
    assert_eq!(
        subscribe(&mut r, &[("screenmate/a", 0), ("screenmate/b", 0), ("screenmate/c", 0)]).await,
        vec![0, 0, 0x80]
    );
    assert_eq!(subscribe(&mut r, &[("screenmate/a", 1)]).await, vec![1], "the same filter again changes its QoS");
    // the publish rate: 3 at once, then dropped
    let mut br = signed(&b, "bridge", "bridge-pass", "br").await;
    for i in 0..6 {
        br.send(&publish("screenmate/a", &i.to_string(), 0, false, 0)).await;
    }
    br.send(&Packet::PingReq).await;
    assert_eq!(br.recv().await, Some(Packet::PingResp));
    for want in ["0", "1", "2"] {
        assert_eq!(&r.publish_of().await.payload[..], want.as_bytes());
    }
    assert!(r.quiet().await);
    assert_eq!(b.snapshot().dropped_rate, 3);
    // clients: three at most
    let _third = signed(&b, "usb", "usb-pass", "usb-3").await;
    let mut fourth = open(&b);
    fourth.send(&connect_packet(Some("usb"), Some("usb-pass"), "usb-4", None, 30)).await;
    assert_eq!(fourth.recv().await, connack(3));
}

#[tokio::test]
async fn sessions_per_login_are_capped() {
    let b = kit_with(Limits { sessions_per_login: 2, ..quick() });
    let _a = signed(&b, "usb", "usb-pass", "a").await;
    let _b2 = signed(&b, "usb", "usb-pass", "b").await;
    assert_eq!(code_of(&b, connect_packet(Some("usb"), Some("usb-pass"), "c", None, 30)).await, connack(3));
    let _br = signed(&b, "bridge", "bridge-pass", "c").await;
}

#[tokio::test]
async fn the_same_client_id_takes_over_and_another_logins_is_refused() {
    let b = kit();
    let mut r = signed(&b, "usb", "usb-pass", "usb-1").await;
    subscribe(&mut r, &[("screenmate/status", 0)]).await;
    let will = Some(Will {
        topic: "screenmate/status".into(),
        payload: Bytes::from_static(b"offline"),
        qos: 0,
        retain: false,
    });
    let mut old = open(&b);
    old.send(&connect_packet(Some("bridge"), Some("bridge-pass"), "canbridge-1", will, 30)).await;
    assert_eq!(old.recv().await, connack(0));
    // another login with that id: refused, the old one kept
    assert_eq!(code_of(&b, connect_packet(Some("usb"), Some("usb-pass"), "canbridge-1", None, 30)).await, connack(2));
    // the same login: takes over, the old one closed and its will published first
    let mut new = signed(&b, "bridge", "bridge-pass", "canbridge-1").await;
    assert!(old.closed().await);
    assert_eq!(&r.publish_of().await.payload[..], b"offline");
    new.send(&publish("screenmate/status", "{\"online\":true}", 0, true, 0)).await;
    assert_eq!(&r.publish_of().await.payload[..], b"{\"online\":true}");
    assert_eq!(b.snapshot().clients.len(), 2);
}

#[tokio::test]
async fn turning_it_off_closes_everyone_and_forgets_the_retained_messages() {
    let b = kit();
    let mut r = signed(&b, "usb", "usb-pass", "usb-1").await;
    assert!(b.publish_internal("sentrymate/red/status", Bytes::from_static(b"{}"), true));
    assert!(!b.publish_internal("sentrymate/+/x", Bytes::new(), false), "no wildcard");
    b.set_enabled(false);
    assert!(r.closed().await);
    let s = b.snapshot();
    assert_eq!((s.enabled, s.clients.len(), s.retained), (false, 0, 0));
    assert!(!b.publish_internal("sentrymate/red/status", Bytes::from_static(b"{}"), true), "nothing while off");
}

#[tokio::test]
async fn a_changed_password_closes_the_logins_connections() {
    let b = kit();
    let mut r = signed(&b, "usb", "usb-pass", "usb-1").await;
    let mut br = signed(&b, "bridge", "bridge-pass", "br").await;
    b.set_logins(vec![bridge(), login("b2", "usb", "new-pass", reader().access)]);
    assert!(r.closed().await);
    assert!(br.quiet().await, "the other login's connection stays");
    assert_eq!(code_of(&b, connect_packet(Some("usb"), Some("usb-pass"), "x", None, 30)).await, connack(4));
}

#[tokio::test]
async fn sentry_mates_own_messages_reach_a_reader() {
    let b = kit();
    let mut r = signed(&b, "usb", "usb-pass", "usb-1").await;
    subscribe(&mut r, &[("sentrymate/red/json/BMSminPackTemperature", 0)]).await;
    assert!(b.publish_internal(
        "sentrymate/red/json/BMSminPackTemperature",
        Bytes::from_static(b"{\"value\":5}"),
        true
    ));
    assert_eq!(&r.publish_of().await.payload[..], b"{\"value\":5}");
    let s = b.snapshot();
    assert!(s.messages_per_min >= 1 && s.messages_out >= 1, "{s:?}");
}

/// A small seeded generator (no dependency): xorshift64*.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn mangled(rng: &mut Rng) -> Vec<u8> {
    let samples = codec::tests::samples();
    let mut b = codec::to_bytes(&samples[rng.below(samples.len() as u64) as usize]).to_vec();
    match rng.below(4) {
        // bits flipped
        0 => {
            for _ in 0..=rng.below(4) {
                let i = rng.below(b.len() as u64) as usize;
                b[i] ^= 1 << rng.below(8);
            }
        }
        // cut short
        1 => b.truncate(rng.below(b.len() as u64) as usize),
        // random bytes
        2 => b = (0..rng.below(40)).map(|_| rng.next() as u8).collect(),
        // a random first byte on a good body
        _ => b[0] = rng.next() as u8,
    }
    b
}

#[test]
fn bytes_that_are_no_packet_never_panic_the_codec() {
    let mut rng = Rng(0x5EED_1234_ABCD_0001);
    for _ in 0..20_000 {
        let mut buf = BytesMut::from(&mangled(&mut rng)[..]);
        // (whatever it is: a packet, an error, or waiting for more)
        while let Ok(Some(_)) = codec::take(&mut buf, 64 * 1024) {}
    }
    // and every good packet comes back as it was
    for p in codec::tests::samples() {
        let mut buf = BytesMut::from(&codec::to_bytes(&p)[..]);
        assert_eq!(codec::take(&mut buf, 64 * 1024).unwrap(), Some(p));
    }
}

#[tokio::test]
async fn bytes_that_are_no_packet_never_panic_a_session() {
    let b = kit();
    let mut r = signed(&b, "usb", "usb-pass", "watch").await;
    subscribe(&mut r, &[("screenmate/#", 1)]).await;
    let mut rng = Rng(0xF00D_0000_0000_0042);
    for i in 0..300 {
        let mut c = open(&b);
        if i % 2 == 0 {
            c.send(&connect_packet(Some("bridge"), Some("bridge-pass"), &format!("fuzz-{i}"), None, 30)).await;
            let _ = c.recv_within(Duration::from_secs(2)).await;
        }
        for _ in 0..8 {
            c.raw(&mangled(&mut rng)).await;
        }
        drop(c);
    }
    // the broker still works
    let mut br = signed(&b, "bridge", "bridge-pass", "after").await;
    br.send(&Packet::PingReq).await;
    assert_eq!(br.recv().await, Some(Packet::PingResp));
}

#[tokio::test]
async fn packets_sent_with_the_connect_are_served_at_once() {
    let b = kit();
    assert!(b.publish_internal("sentrymate/red/status", Bytes::from_static(b"{}"), true));
    let mut c = open(&b);
    let mut both = codec::to_bytes(&connect_packet(Some("usb"), Some("usb-pass"), "pipelined", None, 30)).to_vec();
    let sub = Packet::Subscribe { pkid: 3, filters: vec![("sentrymate/red/status".into(), 0)] };
    both.extend_from_slice(&codec::to_bytes(&sub));
    both.extend_from_slice(&codec::to_bytes(&Packet::PingReq));
    c.raw(&both).await;
    // (nothing more is sent: all of it comes all the same)
    assert_eq!(c.recv().await, connack(0));
    assert_eq!(c.recv().await, Some(Packet::SubAck { pkid: 3, codes: vec![0] }));
    let mut got = vec![c.recv().await, c.recv().await];
    got.sort_by_key(|p| matches!(p, Some(Packet::PingResp)));
    assert!(matches!(&got[0], Some(Packet::Publish(p)) if p.retain && p.topic == "sentrymate/red/status"), "{got:?}");
    assert_eq!(got[1], Some(Packet::PingResp));
}

#[tokio::test]
async fn a_subscribe_of_one_filter_many_times_looks_once_and_sends_each_retained_message_once() {
    let b = kit();
    for i in 0..50 {
        assert!(b.publish_internal(&format!("sentrymate/red/json/S{i}"), Bytes::from_static(b"1"), true));
    }
    let mut r = signed(&b, "usb", "usb-pass", "usb-1").await;
    let many: Vec<(&str, u8)> = (0..500).map(|i| ("sentrymate/#", u8::from(i == 499))).collect();
    let codes = subscribe(&mut r, &many).await;
    assert_eq!(codes.len(), 500);
    assert!(codes.iter().all(|c| *c == 1), "each answered with the QoS it ends with: {codes:?}");
    let mut topics = std::collections::BTreeSet::new();
    for _ in 0..50 {
        let p = r.publish_of().await;
        assert!(p.retain && p.qos == 0, "kept at QoS 0, so sent at 0: {p:?}");
        assert!(topics.insert(p.topic), "a topic twice");
    }
    assert!(r.quiet().await, "each retained message once");
    assert_eq!(b.snapshot().clients[0].subs, 1);
}

#[test]
fn retained_messages_waiting_for_a_client_are_one_per_topic() {
    let mut p = session::Pending::default();
    for _ in 0..1000 {
        p.add("a/b", &Bytes::from_static(b"old"), 0);
    }
    p.add("a/c", &Bytes::from_static(b"c"), 0);
    p.add("a/b", &Bytes::from_static(b"new"), 1);
    let first = p.pop().unwrap();
    assert_eq!((&*first.topic, &first.payload[..], first.qos), ("a/b", &b"new"[..], 1), "its place, the newer one");
    assert_eq!(&*p.pop().unwrap().topic, "a/c");
    assert!(p.pop().is_none());
}

#[tokio::test]
async fn subscribes_look_through_the_retained_messages_at_a_bounded_rate() {
    let b = kit();
    let mut r = signed(&b, "usb", "usb-pass", "usb-1").await;
    // (32 distinct filters at most a client: the burst is 256 a client, then 64 a second)
    let filters: Vec<String> = (0..32).map(|i| format!("sentrymate/c{i}/#")).collect();
    let list: Vec<(&str, u8)> = filters.iter().map(|f| (f.as_str(), 0)).collect();
    let t0 = std::time::Instant::now();
    for _ in 0..9 {
        assert_eq!(subscribe(&mut r, &list).await, vec![0; 32]);
    }
    // (9 x 32 = 288 looks: 256 at once, the other 32 at 64 a second)
    assert!(t0.elapsed() >= Duration::from_millis(450), "it waited: {:?}", t0.elapsed());
}

#[tokio::test]
async fn a_logins_retained_messages_have_a_share_and_sentry_mates_keep_room() {
    let b = kit_with(Limits { retained_max: 8, retained_per_login: 3, ..quick() });
    let mut br = signed(&b, "bridge", "bridge-pass", "canbridge-1").await;
    for i in 0..6 {
        br.send(&publish(&format!("screenmate/json/S{i}"), "1", 0, true, 0)).await;
    }
    br.send(&Packet::PingReq).await;
    assert_eq!(br.recv().await, Some(Packet::PingResp));
    assert_eq!(b.snapshot().retained, 3, "its share");
    // its own topic replaced: still kept (no new topic)
    br.send(&publish("screenmate/json/S0", "2", 0, true, 0)).await;
    br.send(&Packet::PingReq).await;
    assert_eq!(br.recv().await, Some(Packet::PingResp));
    assert_eq!(b.retained("screenmate/json/S0").as_deref(), Some(&b"2"[..]));
    // Sentry Mate's own: the rest of the room
    for i in 0..5 {
        assert!(b.publish_internal(&format!("sentrymate/red/json/S{i}"), Bytes::from_static(b"1"), true));
    }
    assert_eq!(b.snapshot().retained, 8);
    assert!(b.retained("sentrymate/red/json/S4").is_some());
    // one deleted frees its place in the share
    br.send(&publish("screenmate/json/S1", "", 0, true, 0)).await;
    br.send(&publish("screenmate/json/S9", "9", 0, true, 0)).await;
    br.send(&Packet::PingReq).await;
    assert_eq!(br.recv().await, Some(Packet::PingResp));
    assert_eq!(b.retained("screenmate/json/S9").as_deref(), Some(&b"9"[..]));
    // the login removed: its share goes with its topics
    b.set_logins(vec![reader()]);
    assert!(br.closed().await);
    assert_eq!(b.snapshot().retained, 5);
}

#[tokio::test]
async fn a_retained_message_is_never_dropped_for_the_message_rate() {
    let b = kit_with(Limits { rate_msgs: 1.0, burst_msgs: 1.0, ..quick() });
    let mut br = signed(&b, "bridge", "bridge-pass", "canbridge-1").await;
    br.send(&publish("screenmate/json/A", "1", 0, false, 0)).await;
    br.send(&publish("screenmate/json/B", "1", 0, false, 0)).await;
    for i in 0..3 {
        br.send(&publish("screenmate/status", &format!("{{\"totalFrames\":{i}}}"), 0, true, 0)).await;
    }
    br.send(&Packet::PingReq).await;
    assert_eq!(br.recv().await, Some(Packet::PingResp));
    assert_eq!(b.retained("screenmate/status").as_deref(), Some(&b"{\"totalFrames\":2}"[..]));
    assert_eq!(b.snapshot().dropped_rate, 1, "the second plain one only");
}

#[tokio::test]
async fn a_connection_dropped_from_outside_takes_its_session_and_publishes_its_will() {
    let b = kit();
    let mut r = signed(&b, "usb", "usb-pass", "usb-1").await;
    subscribe(&mut r, &[("screenmate/status", 0)]).await;
    // (as the web port drops a connection to make room: its task is dropped, not ended; a new client id each time,
    // as Sentry USB makes one per try)
    for i in 0..(b.limits.sessions_per_login + 2) {
        let (server, mut client) = tokio::io::duplex(1 << 16);
        let b2 = b.clone();
        let task = tokio::spawn(async move { b2.serve(server, IP.parse().unwrap(), || {}).await });
        let will =
            Will { topic: "screenmate/status".into(), payload: Bytes::from_static(b"offline"), qos: 0, retain: false };
        let id = format!("canbridge-{i}");
        let c = codec::to_bytes(&connect_packet(Some("bridge"), Some("bridge-pass"), &id, Some(will), 30));
        client.write_all(&c).await.unwrap();
        let mut buf = BytesMut::new();
        let got = loop {
            if let Some(p) = codec::take(&mut buf, 1024).unwrap() {
                break p;
            }
            client.read_buf(&mut buf).await.unwrap();
        };
        assert_eq!(Some(got), connack(0), "try {i}: never refused for sessions left behind");
        assert_eq!(b.snapshot().clients.len(), 2);
        task.abort();
        let _ = task.await;
        assert_eq!(b.snapshot().clients.len(), 1, "its session went with it");
        assert_eq!(&r.publish_of().await.payload[..], b"offline", "its will, as for a connection lost");
    }
}

#[tokio::test]
async fn a_connect_checked_before_its_login_changed_is_not_kept() {
    // (admit checks the login again under the state lock: a login removed between the password check and the
    // session's insert is refused there; here the change comes first, so the second check is what refuses it)
    let b = kit();
    let c = match connect_packet(Some("usb"), Some("usb-pass"), "late", None, 30) {
        Packet::Connect(c) => c,
        _ => unreachable!(),
    };
    let ip: IpAddr = IP.parse().unwrap();
    assert!(b.check_login(c.username.as_deref(), c.password.as_deref()).is_some(), "the password checks out");
    b.set_logins(vec![bridge()]);
    assert!(matches!(b.admit(&c, ip), Err(Refusal { code: 4, .. })));
    b.set_logins(vec![bridge(), reader()]);
    b.set_enabled(false);
    assert!(matches!(b.admit(&c, ip), Err(Refusal { code: 3, .. })));
    assert_eq!(b.snapshot().clients.len(), 0);
}

// ---- car control's logins (docs/car-control.md, C)

const CAR_REQ: &str = "sentrymate-cmd/c1/req";

fn link(id: &str, car: &str) -> Login {
    login(id, &format!("carlink-{car}-{id}"), &format!("{id}-pass"), Access::CarLink { car: car.into() })
}

/// The bridge and the reader (and one of everything a reader may list), and the links of two cars.
fn link_kit() -> (Arc<Broker>, Arc<Mutex<Vec<Note>>>) {
    let b = Broker::new(quick());
    b.set_logins(vec![bridge(), reader(), link("l1", "c1"), link("l2", "c2")]);
    b.set_enabled(true);
    let notes: Arc<Mutex<Vec<Note>>> = Arc::default();
    let n2 = notes.clone();
    b.set_notes(Arc::new(move |n| lock(&n2).push(n)));
    (b, notes)
}

fn will(topic: &str, retain: bool) -> Option<Will> {
    Some(Will { topic: topic.into(), payload: Bytes::from_static(b"gone"), qos: 0, retain })
}

async fn link_up(b: &Arc<Broker>, id: &str, car: &str, client_id: &str) -> Client {
    let mut c = open(b);
    let w = will(&format!("sentrymate-cmd/{car}/will"), false);
    let (user, pass) = (format!("carlink-{car}-{id}"), format!("{id}-pass"));
    c.send(&connect_packet(Some(&user), Some(&pass), client_id, w, 30)).await;
    assert_eq!(c.recv().await, connack(0), "{id} signs in");
    c
}

async fn next_in(rx: &mut Inbox) -> InternalMsg {
    tokio::time::timeout(Duration::from_secs(60), rx.recv()).await.expect("within 60 s").expect("still subscribed")
}

fn kinds(notes: &Arc<Mutex<Vec<Note>>>, kind: &str) -> Vec<Note> {
    lock(notes).iter().filter(|n| n.kind == kind).cloned().collect()
}

#[tokio::test]
async fn a_command_reaches_its_cars_link_only_at_qos_1() {
    let (b, _) = link_kit();
    let send =
        |p: &'static str| b.publish_internal_qos(CAR_REQ, Bytes::from_static(p.as_bytes()), 1, false, Some("l1"));
    assert_eq!(send("0").subscribers, 0, "no one connected");
    let mut one = link_up(&b, "l1", "c1", "pi-1").await;
    let mut two = link_up(&b, "l2", "c2", "pi-2").await;
    assert_eq!(send("1").subscribers, 0, "connected, not subscribed yet");
    assert!(!b.subscribed("l1", CAR_REQ));
    assert_eq!(subscribe(&mut one, &[(CAR_REQ, 1)]).await, vec![1]);
    assert_eq!(subscribe(&mut two, &[("sentrymate-cmd/c2/req", 1)]).await, vec![1]);
    assert!(b.subscribed("l1", CAR_REQ) && !b.subscribed("l2", CAR_REQ));
    assert_eq!(b.client_for_login("l1").map(|c| (c.client_id, c.subs)), Some(("pi-1".to_string(), 1)));
    assert_eq!(b.client_for_login("b1"), None);
    assert_eq!(send("2").subscribers, 1);
    let p = one.publish_of().await;
    assert_eq!((p.topic.as_str(), &p.payload[..], p.qos, p.retain), (CAR_REQ, &b"2"[..], 1, false));
    one.send(&Packet::PubAck(p.pkid)).await;
    assert!(two.quiet().await, "another car's link never gets it");
    // never retained, never to another car's login or to none named, never by the way the CAN topics go out
    assert_eq!(b.publish_internal_qos(CAR_REQ, Bytes::from_static(b"3"), 1, true, Some("l1")).subscribers, 0);
    for link in [Some("l2"), Some("b1"), Some("gone"), None] {
        assert_eq!(b.publish_internal_qos(CAR_REQ, Bytes::from_static(b"3"), 1, false, link).subscribers, 0);
    }
    assert!(!b.publish_internal(CAR_REQ, Bytes::from_static(b"3"), true));
    assert_eq!(b.publish_internal_qos("sentrymate-cmd/+/req", Bytes::new(), 1, false, Some("l1")).subscribers, 0);
    assert!(one.quiet().await && two.quiet().await && b.snapshot().retained == 0);
    // nothing waits for a link that is gone, nor for a broker turned off
    one.send(&Packet::Disconnect).await;
    assert!(one.closed().await);
    assert_eq!(send("4").subscribers, 0);
    let mut one = link_up(&b, "l1", "c1", "pi-1").await;
    subscribe(&mut one, &[(CAR_REQ, 1)]).await;
    assert!(one.quiet().await, "what was sent meanwhile is not kept for it");
    b.set_enabled(false);
    assert_eq!(send("5").subscribers, 0);
}

#[tokio::test]
async fn what_a_link_publishes_goes_to_sentry_mate_alone_with_its_login() {
    let (b, _) = link_kit();
    let mut rx = b.subscribe_internal("sentrymate-cmd");
    let mut usb = signed(&b, "usb", "usb-pass", "usb-1").await;
    let mut br = signed(&b, "bridge", "bridge-pass", "canbridge-1").await;
    assert_eq!(
        subscribe(&mut usb, &[("sentrymate-cmd/#", 0), ("sentrymate-cmd/c1/status", 1), ("sentrymate/#", 0)]).await,
        vec![0x80, 0x80, 0]
    );
    let mut one = link_up(&b, "l1", "c1", "pi-1").await;
    for (i, leaf) in ["status", "res", "log", "sched"].iter().enumerate() {
        let topic = format!("sentrymate-cmd/c1/{leaf}");
        one.send(&publish(&topic, leaf, 1, false, i as u16 + 1)).await;
        assert_eq!(one.recv().await, Some(Packet::PubAck(i as u16 + 1)));
        let m = next_in(&mut rx).await;
        assert_eq!((m.login_id.as_str(), m.topic, &m.payload[..]), ("l1", topic, leaf.as_bytes()));
    }
    // (another login's publish there is dropped, as any outside its prefix, and its connection goes on)
    br.send(&publish("sentrymate-cmd/c1/sched", "forged", 1, true, 7)).await;
    assert_eq!(br.recv().await, Some(Packet::PubAck(7)));
    br.send(&publish("screenmate/status", "on", 1, false, 8)).await;
    assert_eq!(br.recv().await, Some(Packet::PubAck(8)));
    assert!(usb.quiet().await && rx.try_recv().is_err());
    assert_eq!(b.snapshot().retained, 0);
    // the will, once its connection is lost: with the login and connection that set it
    drop(one);
    let m = next_in(&mut rx).await;
    assert_eq!((m.login_id.as_str(), m.topic.as_str(), &m.payload[..]), ("l1", "sentrymate-cmd/c1/will", &b"gone"[..]));
    // a subscriber of one car gets that car's only; one that went away is in nobody's way
    drop(rx);
    let mut of_two = b.subscribe_internal("sentrymate-cmd/c2");
    let mut one = link_up(&b, "l1", "c1", "pi-1").await;
    let mut two = link_up(&b, "l2", "c2", "pi-2").await;
    one.send(&publish("sentrymate-cmd/c1/status", "1", 1, false, 1)).await;
    assert_eq!(one.recv().await, Some(Packet::PubAck(1)));
    two.send(&publish("sentrymate-cmd/c2/status", "2", 1, false, 1)).await;
    assert_eq!(next_in(&mut of_two).await.login_id, "l2");
}

#[tokio::test]
async fn a_links_refused_publish_or_subscribe_closes_its_connection() {
    let (b, notes) = link_kit();
    let mut rx = b.subscribe_internal("sentrymate-cmd");
    let refused_publishes = [
        publish("sentrymate-cmd/c1/res", "x", 1, true, 1),
        publish("sentrymate-cmd/c1/status", "x", 0, true, 0),
        publish("sentrymate-cmd/c1/log", "x", 1, true, 1),
        publish("sentrymate-cmd/c1/res", "x", 2, false, 1),
        publish("sentrymate-cmd/c2/res", "x", 1, false, 1),
        publish("sentrymate-cmd/c1/req", "x", 1, false, 1),
        publish("sentrymate-cmd/c1/will", "x", 0, false, 0),
        publish("sentrymate/red/status", "x", 0, false, 0),
    ];
    for (i, p) in refused_publishes.iter().enumerate() {
        let mut c = link_up(&b, "l1", "c1", "pi-1").await;
        c.send(p).await;
        assert_eq!(c.recv().await, None, "closed, and not acknowledged: {p:?}");
        // nothing of it got through; its will did (it did not say goodbye)
        assert_eq!(next_in(&mut rx).await.topic, "sentrymate-cmd/c1/will");
        assert_eq!(kinds(&notes, "publish_refused").len(), i + 1);
    }
    let n = kinds(&notes, "publish_refused").pop().unwrap();
    assert_eq!(n.topic.as_deref(), Some("sentrymate/red/status"));
    assert_eq!(n.link.map(|l| (l.login_id, l.car)), Some(("l1".to_string(), "c1".to_string())));
    for filters in [
        vec!["sentrymate-cmd/c1/#"],
        vec!["sentrymate-cmd/c2/req"],
        vec!["#"],
        vec![CAR_REQ, "sentrymate-cmd/c1/res"],
        vec!["sentrymate/#"],
    ] {
        let mut c = link_up(&b, "l1", "c1", "pi-1").await;
        let filters: Vec<(String, u8)> = filters.iter().map(|f| (f.to_string(), 1)).collect();
        c.send(&Packet::Subscribe { pkid: 1, filters: filters.clone() }).await;
        assert!(c.closed().await, "{filters:?}");
        assert_eq!(next_in(&mut rx).await.topic, "sentrymate-cmd/c1/will");
    }
    assert_eq!(kinds(&notes, "subscribe_refused").len(), 5);
    let ended = kinds(&notes, "disconnected");
    assert!(ended.iter().all(|n| n.code == Some("not_allowed")), "{ended:?}");
    assert_eq!((b.snapshot().refused_publish, b.snapshot().refused_subscribe), (8, 5));
    assert!(b.client_for_login("l1").is_none());
    // a will anywhere else, or retained: CONNACK 5
    for w in [
        will("sentrymate-cmd/c1/will", true),
        will("sentrymate-cmd/c2/will", false),
        will("sentrymate-cmd/c1/status", false),
    ] {
        assert_eq!(
            code_of(&b, connect_packet(Some("carlink-c1-l1"), Some("l1-pass"), "pi-1", w, 30)).await,
            connack(5)
        );
    }
    // another login's will there: refused as any outside its prefix
    let w = will("sentrymate-cmd/c1/will", false);
    assert_eq!(code_of(&b, connect_packet(Some("bridge"), Some("bridge-pass"), "w", w, 30)).await, connack(5));
}

#[tokio::test]
async fn a_link_has_one_connection_and_a_new_one_takes_its_place() {
    let (b, notes) = link_kit();
    let mut rx = b.subscribe_internal("sentrymate-cmd");
    let mut old = link_up(&b, "l1", "c1", "pi-1").await;
    subscribe(&mut old, &[(CAR_REQ, 1)]).await;
    old.send(&publish("sentrymate-cmd/c1/status", "old", 1, false, 1)).await;
    assert_eq!(old.recv().await, Some(Packet::PubAck(1)));
    let first = next_in(&mut rx).await;
    assert!(kinds(&notes, "taken_over").is_empty());
    // another client id: the older one's place all the same, its will handed over before anything of the new one
    let mut new = link_up(&b, "l1", "c1", "pi-again").await;
    assert!(old.closed().await);
    new.send(&publish("sentrymate-cmd/c1/status", "new", 1, false, 1)).await;
    let w = next_in(&mut rx).await;
    assert_eq!((w.topic.as_str(), w.conn), ("sentrymate-cmd/c1/will", first.conn), "the old connection's will");
    let m = next_in(&mut rx).await;
    assert_eq!(&m.payload[..], b"new");
    assert_ne!(m.conn, first.conn);
    let t = kinds(&notes, "taken_over");
    assert_eq!(t.len(), 1);
    assert_eq!((t[0].client_id.as_deref(), t[0].ip), (Some("pi-again"), IP.parse().ok()));
    assert_eq!(t[0].link, Some(LinkNote { login_id: "l1".into(), car: "c1".into(), conn: m.conn }));
    // it is subscribed to nothing it did not ask for itself
    assert!(!b.subscribed("l1", CAR_REQ));
    assert_eq!(b.publish_internal_qos(CAR_REQ, Bytes::from_static(b"x"), 1, false, Some("l1")).subscribers, 0);
    assert_eq!(b.client_for_login("l1").map(|c| c.client_id), Some("pi-again".to_string()));
    // the same client id is a takeover too; a connection after a goodbye is not, nor another car's
    let again = link_up(&b, "l1", "c1", "pi-again").await;
    assert_eq!(kinds(&notes, "taken_over").len(), 2);
    let _two = link_up(&b, "l2", "c2", "pi-2").await;
    let mut again = again;
    again.send(&Packet::Disconnect).await;
    assert!(again.closed().await);
    let _third = link_up(&b, "l1", "c1", "pi-again").await;
    assert_eq!(kinds(&notes, "taken_over").len(), 2);
    // the others have their connections as before, without that note
    let _u1 = signed(&b, "usb", "usb-pass", "usb-1").await;
    let _u2 = signed(&b, "usb", "usb-pass", "usb-2").await;
    let _u1 = signed(&b, "usb", "usb-pass", "usb-1").await;
    assert_eq!(b.snapshot().clients.iter().filter(|c| c.login == "b2").count(), 2);
    assert_eq!(kinds(&notes, "taken_over").len(), 2);
}

#[tokio::test]
async fn a_replaced_links_late_messages_are_not_taken() {
    let (b, _) = link_kit();
    let l1 = link("l1", "c1");
    let admit = |id: &str| {
        let Packet::Connect(c) = connect_packet(Some("carlink-c1-l1"), Some("l1-pass"), id, None, 30) else {
            unreachable!()
        };
        b.admit(&c, IP.parse().unwrap()).ok().unwrap()
    };
    let Packet::Publish(p) = publish("sentrymate-cmd/c1/sched", "s", 1, true, 1) else { unreachable!() };
    let old = admit("pi-1");
    assert!(b.publish_from(&p, old.conn, &old.key, &l1));
    let new = admit("pi-1");
    assert!(new.replaced && !old.replaced);
    b.clear_retained("sentrymate-cmd/c1/sched");
    assert!(!b.publish_from(&p, old.conn, &old.key, &l1), "read from the old connection after it was replaced");
    assert_eq!(b.retained_msg("sentrymate-cmd/c1/sched", "l1"), None);
    assert!(b.publish_from(&p, new.conn, &new.key, &l1));
    // nor after its login went
    b.set_logins(vec![bridge()]);
    assert!(!b.publish_from(&p, new.conn, &new.key, &l1));
    assert_eq!(b.retained_msg("sentrymate-cmd/c1/sched", "l1"), None);
}

#[tokio::test]
async fn each_logins_sched_is_kept_for_sentry_mate_until_it_goes() {
    const SCHED: &str = "sentrymate-cmd/c1/sched";
    let (b, _) = link_kit();
    b.set_clock(Arc::new(|| 1_000));
    let mut one = link_up(&b, "l1", "c1", "pi-1").await;
    one.send(&publish(SCHED, "v1", 1, true, 1)).await;
    one.send(&publish(SCHED, "v2", 1, true, 2)).await;
    one.send(&publish(SCHED, "not kept", 1, false, 3)).await;
    for i in 1..=3 {
        assert_eq!(one.recv().await, Some(Packet::PubAck(i)));
    }
    let kept = b.retained_msg(SCHED, "l1").unwrap();
    assert_eq!((kept.login_id.as_str(), &kept.payload[..], kept.recv_ms), ("l1", &b"v2"[..], 1_000));
    // a subscriber made later gets it first
    let mut rx = b.subscribe_internal("sentrymate-cmd");
    assert_eq!(next_in(&mut rx).await, kept);
    // an empty one clears it and is handed to nobody
    one.send(&publish(SCHED, "", 1, true, 4)).await;
    assert_eq!(one.recv().await, Some(Packet::PubAck(4)));
    assert!(b.retained_msg(SCHED, "l1").is_none() && rx.try_recv().is_err());
    one.send(&publish(SCHED, "v3", 1, true, 5)).await;
    assert_eq!(one.recv().await, Some(Packet::PubAck(5)));
    assert_eq!(&next_in(&mut rx).await.payload[..], b"v3");
    // a new password closes the connection and keeps it; the login removed takes it along, not another car's
    let mut two = link_up(&b, "l2", "c2", "pi-2").await;
    two.send(&publish("sentrymate-cmd/c2/sched", "two", 1, true, 1)).await;
    assert_eq!(two.recv().await, Some(Packet::PubAck(1)));
    let new_pw = Login { password_sha256: sha2::Sha256::digest("other").into(), ..link("l1", "c1") };
    b.set_logins(vec![new_pw.clone(), link("l2", "c2")]);
    assert!(one.closed().await && b.retained_msg(SCHED, "l1").is_some());
    b.set_logins(vec![link("l3", "c1"), link("l2", "c2")]);
    assert!(b.retained_msg(SCHED, "l1").is_none() && b.retained_msg("sentrymate-cmd/c2/sched", "l2").is_some());
    // paired again: each of the car's two logins has its own, and neither replaces or clears the other's
    b.set_logins(vec![new_pw, link("l3", "c1"), link("l2", "c2")]);
    let mut one = open(&b);
    one.send(&connect_packet(Some("carlink-c1-l1"), Some("other"), "pi-1", None, 30)).await;
    assert_eq!(one.recv().await, connack(0));
    let mut three = link_up(&b, "l3", "c1", "pi-1").await;
    one.send(&publish(SCHED, "old", 1, true, 1)).await;
    assert_eq!(one.recv().await, Some(Packet::PubAck(1)));
    let of = |l: &str| b.retained_msg(SCHED, l).map(|m| m.payload);
    three.send(&publish(SCHED, "", 1, true, 1)).await;
    assert_eq!(three.recv().await, Some(Packet::PubAck(1)));
    assert_eq!((of("l1").as_deref(), of("l3")), (Some(&b"old"[..]), None));
    three.send(&publish(SCHED, "new", 1, true, 2)).await;
    assert_eq!(three.recv().await, Some(Packet::PubAck(2)));
    assert_eq!((of("l1").as_deref(), of("l3").as_deref()), (Some(&b"old"[..]), Some(&b"new"[..])));
    b.set_logins(vec![link("l3", "c1"), link("l2", "c2")]);
    assert_eq!((of("l1"), of("l3").as_deref()), (None, Some(&b"new"[..])));
    b.clear_retained(SCHED);
    assert!(of("l3").is_none() && b.retained_msg("sentrymate-cmd/c2/sched", "l2").is_some());
    // off: forgotten, and the subscriber still there once it is on again
    b.set_enabled(false);
    b.set_enabled(true);
    assert_eq!(b.snapshot().retained, 0);
    while rx.try_recv().is_ok() {}
    let mut two = link_up(&b, "l2", "c2", "pi-2").await;
    two.send(&publish("sentrymate-cmd/c2/status", "up", 1, false, 1)).await;
    assert_eq!(&next_in(&mut rx).await.payload[..], b"up");
}

#[tokio::test]
async fn a_sched_of_64_kib_is_taken_whatever_the_bridges_keep() {
    let b = Broker::new(Limits { retained_max: 2, retained_per_login: 1, ..quick() });
    b.set_logins(vec![bridge(), link("l1", "c1")]);
    b.set_enabled(true);
    let mut br = signed(&b, "bridge", "bridge-pass", "canbridge-1").await;
    br.send(&publish("screenmate/status", "1", 1, true, 1)).await;
    assert_eq!(br.recv().await, Some(Packet::PubAck(1)));
    assert!(b.publish_internal("sentrymate/red/status", Bytes::from_static(b"{}"), true));
    let mut one = link_up(&b, "l1", "c1", "pi-1").await;
    let cap = carlink::envelope::Kind::Sched.cap();
    one.send(&publish("sentrymate-cmd/c1/sched", &"x".repeat(cap), 1, true, 1)).await;
    assert_eq!(one.recv().await, Some(Packet::PubAck(1)));
    assert_eq!(b.retained_msg("sentrymate-cmd/c1/sched", "l1").map(|m| m.payload.len()), Some(cap));
    // the bridge's own limit stays as it was
    br.send(&publish("screenmate/status", &"x".repeat(cap), 1, true, 2)).await;
    assert!(br.closed().await);
}

/// Every Pi of a car has the same client id (`smpi-<car>`), and anyone may know it.
#[tokio::test]
async fn a_links_client_id_is_in_nobodys_way() {
    let (b, notes) = link_kit();
    b.set_logins(vec![bridge(), reader(), link("l1", "c1"), link("l2", "c2"), link("l3", "c1")]);
    let mut usb = signed(&b, "usb", "usb-pass", "smpi-c1").await;
    let mut other = link_up(&b, "l2", "c2", "smpi-c1").await;
    let mut pi = link_up(&b, "l1", "c1", "smpi-c1").await;
    // the car being paired again: the new login beside the old one, whichever came first
    let mut new = link_up(&b, "l3", "c1", "smpi-c1").await;
    for c in [&mut pi, &mut new] {
        assert_eq!(subscribe(c, &[(CAR_REQ, 1)]).await, vec![1]);
    }
    assert!(kinds(&notes, "taken_over").is_empty());
    // a command is for the login it is sent to alone
    let send = |l: &str| b.publish_internal_qos(CAR_REQ, Bytes::from_static(b"go"), 1, false, Some(l)).subscribers;
    assert_eq!(send("l1"), 1);
    assert_eq!(&pi.publish_of().await.payload[..], b"go");
    assert!(new.quiet().await);
    let ids: Vec<String> = b.snapshot().clients.into_iter().map(|c| c.client_id).collect();
    assert_eq!(ids, ["smpi-c1"; 4]);
    // the pinned one gone, the other is no stand-in for it
    pi.send(&Packet::Disconnect).await;
    assert!(pi.closed().await);
    assert_eq!(send("l1"), 0);
    assert!(new.quiet().await && usb.quiet().await && other.quiet().await);
    // another login's client id is refused as before when neither is a link
    assert_eq!(code_of(&b, connect_packet(Some("bridge"), Some("bridge-pass"), "smpi-c1", None, 30)).await, connack(2));
}

#[tokio::test]
async fn a_link_that_sends_too_fast_is_read_slower_and_loses_nothing() {
    let b = Broker::new(Limits { link_rate_msgs: 20.0, link_burst_msgs: 5.0, ..quick() });
    b.set_logins(vec![link("l1", "c1"), link("l2", "c2")]);
    b.set_enabled(true);
    let mut rx = b.subscribe_internal("sentrymate-cmd");
    let mut two = link_up(&b, "l2", "c2", "smpi-c2").await;
    let start = std::time::Instant::now();
    for i in 1..=15 {
        // (a retained one counts too)
        two.send(&publish("sentrymate-cmd/c2/sched", &i.to_string(), 1, i % 2 == 0, i)).await;
    }
    // another car's goes on meanwhile
    let mut one = link_up(&b, "l1", "c1", "smpi-c1").await;
    one.send(&publish("sentrymate-cmd/c1/status", "up", 1, false, 1)).await;
    assert_eq!(one.recv().await, Some(Packet::PubAck(1)));
    for i in 1..=15 {
        assert_eq!(two.recv().await, Some(Packet::PubAck(i)));
    }
    assert!(start.elapsed() >= Duration::from_millis(400), "15 at 20 a second after 5 at once: {:?}", start.elapsed());
    let mut got = Vec::new();
    while let Ok(m) = rx.try_recv() {
        if m.login_id == "l2" {
            got.push(String::from_utf8(m.payload.to_vec()).unwrap());
        }
    }
    assert_eq!(got, (1..=15).map(|i| i.to_string()).collect::<Vec<_>>());
    assert_eq!(b.snapshot().dropped_rate, 0);
}

#[tokio::test]
async fn a_message_sentry_mate_has_no_room_for_is_not_acknowledged() {
    let b = Broker::new(Limits { link_queue_len: 8, link_queue_bytes: 100, ..quick() });
    b.set_logins(vec![link("l1", "c1"), link("l2", "c2")]);
    b.set_enabled(true);
    let mut rx = b.subscribe_internal("sentrymate-cmd");
    let mut one = link_up(&b, "l1", "c1", "smpi-c1").await;
    let mut two = link_up(&b, "l2", "c2", "smpi-c2").await;
    for _ in 0..8 {
        one.send(&publish("sentrymate-cmd/c1/log", "x", 1, false, 1)).await;
        assert_eq!(one.recv().await, Some(Packet::PubAck(1)));
    }
    one.send(&publish("sentrymate-cmd/c1/res", "late", 1, false, 2)).await;
    assert_eq!(one.recv().await, None, "closed, so it is sent again");
    assert_eq!(b.snapshot().last_error.map(|e| e.0).as_deref(), Some("internal_full"));
    // another car's has its own room, in bytes too
    two.send(&publish("sentrymate-cmd/c2/log", &"x".repeat(90), 1, false, 1)).await;
    assert_eq!(two.recv().await, Some(Packet::PubAck(1)));
    two.send(&publish("sentrymate-cmd/c2/log", &"x".repeat(90), 1, false, 2)).await;
    assert_eq!(two.recv().await, None);
    while rx.try_recv().is_ok() {}
    let mut one = link_up(&b, "l1", "c1", "smpi-c1").await;
    one.send(&publish("sentrymate-cmd/c1/res", "late", 1, false, 2)).await;
    assert_eq!(one.recv().await, Some(Packet::PubAck(2)));
    assert_eq!(&next_in(&mut rx).await.payload[..], b"late");
}
