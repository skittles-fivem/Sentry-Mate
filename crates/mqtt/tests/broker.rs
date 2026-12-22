//! Publishing against a small in-process broker (MQTT 3.1.1 over TLS with an rcgen certificate, or plain), which
//! records what it receives and can misbehave on purpose: refuse connections for a while, cut a connection before
//! acknowledging anything, or refuse subscriptions. A test can also hand the client a message, as Home Assistant's
//! birth would come. All data here is synthetic.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use bytes::BytesMut;
use model::{Drive, Gear, Now, Sample, Source, State};
use mqtt::{CarInfo, Event, Limits, Mqtt, Settings};
use rumqttc::mqttbytes::v4::{ConnAck, ConnectReturnCode, Packet, PubAck, Publish, SubAck, SubscribeReasonCode};
use rumqttc::{LastWill, QoS};
use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_rustls::rustls;

#[derive(Debug, Clone)]
struct Got {
    /// Which connection (0 = the first) it came on.
    conn: usize,
    topic: String,
    payload: String,
    retain: bool,
    qos: QoS,
}

#[derive(Debug, Clone)]
struct Hello {
    client_id: String,
    clean_session: bool,
    keep_alive: u16,
    login: Option<(String, String)>,
    will: Option<LastWill>,
}

#[derive(Default)]
struct Log {
    hellos: Vec<Hello>,
    got: Vec<Got>,
    /// Each subscription: the connection, the topic filter and its QoS.
    subscribes: Vec<(usize, String, QoS)>,
    disconnects: usize,
    tls_failures: usize,
    /// The client's acknowledgements of QoS 1 messages handed to it.
    pubacks: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Tls {
    None,
    V13,
    V12Only,
}

/// How the broker misbehaves on purpose: it acknowledges only the first `acked` publishes of a connection and closes
/// it after `after` publishes, `linger` later (so the acknowledgements it sent reach the client first). Only the
/// first connection, unless `every`.
#[derive(Clone, Copy)]
struct Cut {
    after: usize,
    acked: usize,
    linger: Duration,
    every: bool,
}

impl Cut {
    /// The first connection acknowledges nothing and is closed after `after` publishes.
    fn first(after: usize) -> Cut {
        Cut { after, acked: 0, linger: Duration::ZERO, every: false }
    }
}

struct Broker {
    addr: SocketAddr,
    log: Arc<Mutex<Log>>,
    /// While false, connections are closed as soon as they are accepted.
    open: Arc<AtomicBool>,
    /// While true, every subscription is refused (SUBACK 0x80, as a broker's ACL does).
    refuse_subscribe: Arc<AtomicBool>,
    /// Packets to hand each connection (by its number), as if another client had published them.
    inject: Arc<Mutex<Vec<mpsc::UnboundedSender<Packet>>>>,
    fingerprint: String,
}

impl Broker {
    async fn start(tls: Tls, cut: Option<Cut>) -> Broker {
        let made = rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
        let fingerprint = mqtt::security::fingerprint(made.cert.der());
        let acceptor = (tls != Tls::None).then(|| {
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let versions: &[&rustls::SupportedProtocolVersion] =
                if tls == Tls::V12Only { &[&rustls::version::TLS12] } else { &[&rustls::version::TLS13] };
            let key = rustls::pki_types::PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into());
            let config = rustls::ServerConfig::builder_with_provider(provider)
                .with_protocol_versions(versions)
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![made.cert.der().clone()], key)
                .unwrap();
            tokio_rustls::TlsAcceptor::from(Arc::new(config))
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Log::default()));
        let open = Arc::new(AtomicBool::new(true));
        let refuse_subscribe = Arc::new(AtomicBool::new(false));
        let inject: Arc<Mutex<Vec<mpsc::UnboundedSender<Packet>>>> = Arc::default();
        let (log2, open2, refuse2, inject2) = (log.clone(), open.clone(), refuse_subscribe.clone(), inject.clone());
        tokio::spawn(async move {
            let mut conns = 0usize;
            loop {
                let Ok((tcp, _)) = listener.accept().await else { return };
                if !open2.load(Ordering::SeqCst) {
                    drop(tcp);
                    continue;
                }
                let cut = cut.filter(|c| c.every || conns == 0);
                let (log, conn, refuse) = (log2.clone(), conns, refuse2.clone());
                conns += 1;
                let (tx, rx) = mpsc::unbounded_channel();
                inject2.lock().unwrap().push(tx);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    match acceptor {
                        None => serve(tcp, log, conn, cut, refuse, rx).await,
                        Some(a) => match a.accept(tcp).await {
                            Ok(s) => serve(s, log, conn, cut, refuse, rx).await,
                            Err(_) => log.lock().unwrap().tls_failures += 1,
                        },
                    }
                });
            }
        });
        Broker { addr, log, open, refuse_subscribe, inject, fingerprint }
    }

    fn subscribes(&self) -> Vec<(usize, String, QoS)> {
        self.log.lock().unwrap().subscribes.clone()
    }

    /// Hands the newest connection a message on `topic`, as another client's publish (QoS 0).
    fn inject(&self, topic: &str, payload: &[u8], retain: bool) {
        let mut p = Publish::new(topic, QoS::AtMostOnce, payload.to_vec());
        p.retain = retain;
        let senders = self.inject.lock().unwrap();
        senders.last().unwrap().send(Packet::Publish(p)).unwrap();
    }

    /// As [`Broker::inject`], not retained and at QoS 1: the client acknowledges it once it has read it
    /// ([`Broker::pubacks`]).
    fn inject_acked(&self, topic: &str, payload: &[u8]) {
        let mut p = Publish::new(topic, QoS::AtLeastOnce, payload.to_vec());
        p.pkid = 1;
        self.inject.lock().unwrap().last().unwrap().send(Packet::Publish(p)).unwrap();
    }

    fn pubacks(&self) -> usize {
        self.log.lock().unwrap().pubacks
    }

    /// Closes the newest connection from the broker's side, after what was handed to it before.
    fn drop_connection(&self) {
        self.inject.lock().unwrap().last().unwrap().send(Packet::Disconnect).unwrap();
    }

    fn got(&self) -> Vec<Got> {
        self.log.lock().unwrap().got.clone()
    }

    fn hellos(&self) -> Vec<Hello> {
        self.log.lock().unwrap().hellos.clone()
    }

    /// The last payload on each topic.
    fn latest(&self) -> HashMap<String, String> {
        self.got().into_iter().map(|g| (g.topic, g.payload)).collect()
    }
}

async fn write<S: AsyncWrite + Unpin>(s: &mut S, p: Packet) -> bool {
    let mut out = BytesMut::new();
    p.write(&mut out, 1 << 20).unwrap();
    s.write_all(&out).await.is_ok() && s.flush().await.is_ok()
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    mut s: S,
    log: Arc<Mutex<Log>>,
    conn: usize,
    cut: Option<Cut>,
    refuse: Arc<AtomicBool>,
    mut inject: mpsc::UnboundedReceiver<Packet>,
) {
    let mut buf = BytesMut::new();
    let mut publishes = 0usize;
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        loop {
            let packet = match Packet::read(&mut buf, 1 << 20) {
                Ok(p) => p,
                Err(rumqttc::mqttbytes::Error::InsufficientBytes(_)) => break,
                Err(_) => return,
            };
            let reply = match packet {
                Packet::Connect(c) => {
                    log.lock().unwrap().hellos.push(Hello {
                        client_id: c.client_id,
                        clean_session: c.clean_session,
                        keep_alive: c.keep_alive,
                        login: c.login.map(|l| (l.username, l.password)),
                        will: c.last_will,
                    });
                    Some(Packet::ConnAck(ConnAck::new(ConnectReturnCode::Success, false)))
                }
                Packet::Publish(p) => {
                    log.lock().unwrap().got.push(Got {
                        conn,
                        topic: p.topic.clone(),
                        payload: String::from_utf8(p.payload.to_vec()).unwrap(),
                        retain: p.retain,
                        qos: p.qos,
                    });
                    publishes += 1;
                    match cut {
                        Some(c) if publishes >= c.after => {
                            tokio::time::sleep(c.linger).await;
                            return;
                        }
                        Some(c) if publishes > c.acked => None,
                        _ => (p.qos == QoS::AtLeastOnce).then(|| Packet::PubAck(PubAck::new(p.pkid))),
                    }
                }
                Packet::Subscribe(sub) => {
                    let refused = refuse.load(Ordering::SeqCst);
                    let mut codes = Vec::new();
                    for f in &sub.filters {
                        log.lock().unwrap().subscribes.push((conn, f.path.clone(), f.qos));
                        codes.push(if refused {
                            SubscribeReasonCode::Failure
                        } else {
                            SubscribeReasonCode::Success(f.qos)
                        });
                    }
                    Some(Packet::SubAck(SubAck::new(sub.pkid, codes)))
                }
                Packet::PubAck(_) => {
                    log.lock().unwrap().pubacks += 1;
                    None
                }
                Packet::PingReq => Some(Packet::PingResp),
                Packet::Disconnect => {
                    log.lock().unwrap().disconnects += 1;
                    return;
                }
                _ => None,
            };
            if let Some(r) = reply
                && !write(&mut s, r).await
            {
                return;
            }
        }
        tokio::select! {
            r = s.read(&mut chunk) => match r {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            },
            // (a DISCONNECT handed over is the test's way to close the connection from the broker's side)
            Some(p) = inject.recv() => match p {
                Packet::Disconnect => {
                    let _ = s.shutdown().await;
                    return;
                }
                p => if !write(&mut s, p).await { return },
            },
        }
    }
}

fn settings(b: &Broker) -> Settings {
    Settings {
        enabled: true,
        broker: format!("mqtts://127.0.0.1:{}", b.addr.port()),
        cert_sha256: Some(b.fingerprint.clone()),
        username: Some("ha".into()),
        password: Some("synthetic-password".into()),
        client_id: "sentry-mate-test".into(),
        discovery: true,
        limits: Limits {
            reconnect_min_ms: 50,
            reconnect_max_ms: 200,
            connect_timeout_s: 2,
            rediscover_jitter_ms: 0,
            ..Limits::default()
        },
        ..Settings::default()
    }
}

async fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A parked car with made-up values (and a made-up position).
fn now(car: u32, soc: f64) -> Now {
    Now {
        range_estimated_km: None,
        healthy: None,
        since_ms: None,
        trim: None,
        off_can: Box::default(),
        software: None,
        car,
        at_ms: 1_794_150_000_000,
        state: Some(State::Online),
        driving: false,
        place: None,
        sample: Sample {
            lat: Some(1.234_567),
            lon: Some(2.345_678),
            soc: Some(soc),
            range_km: Some(300.0),
            gear: Some(Gear::P),
            odometer_km: Some(1000.0),
            outside_temp_c: Some(12.0),
            tpms_bar: [Some(2.9); 4],
            ..Sample::default()
        },
    }
}

fn drive(car: u32) -> Drive {
    Drive {
        id: 1,
        car,
        start_ms: 1_794_150_000_000,
        end_ms: 1_794_150_600_000,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(1000.0),
        end_odometer_km: Some(1010.0),
        distance_km: Some(10.0),
        speed_max_kmh: Some(80.0),
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: Some(1.5),
        start_soc: Some(80.0),
        end_soc: Some(78.0),
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source: Source::Live,
        inputs: model::Inputs::NONE,
        rules_version: 1,
    }
}

fn info(name: &str) -> CarInfo {
    CarInfo { name: name.into(), model: Some("Model Y 2022".into()) }
}

#[tokio::test]
async fn publishes_over_pinned_tls() {
    let b = Broker::start(Tls::V13, None).await;
    // each car's device links to its Car overview on the server's address (only its https://host[:port])
    let m = Mqtt::start_linked(&settings(&b), Some("https://sm.example/old/path")).unwrap().unwrap();
    m.publish_now(&info("One"), &now(1, 80.5), Some("Home"));
    m.publish_now(&info("Two"), &now(2, 55.0), None);
    m.publish_event(Event::DriveEnded { drive: Box::new(drive(1)), start_place: Some("Home".into()), end_place: None });
    wait_for("both cars and the event", || {
        let l = b.latest();
        l.contains_key("sentry-mate/cars/c2/soc") && l.contains_key("sentry-mate/cars/c1/event")
    })
    .await;

    let hello = &b.hellos()[0];
    assert_eq!(hello.client_id, "sentry-mate-test");
    assert!(hello.clean_session);
    assert_eq!(hello.keep_alive, 30);
    assert_eq!(hello.login, Some(("ha".into(), "synthetic-password".into())));
    let will = hello.will.clone().unwrap();
    assert_eq!(
        (will.topic.as_str(), &will.message[..], will.qos, will.retain),
        ("sentry-mate/status", &b"offline"[..], QoS::AtLeastOnce, true)
    );

    let got = b.got();
    assert_eq!((got[0].topic.as_str(), got[0].payload.as_str(), got[0].retain), ("sentry-mate/status", "online", true));
    assert!(got.iter().all(|g| g.qos == QoS::AtLeastOnce), "QoS 1 throughout");
    let event = got.iter().find(|g| g.topic == "sentry-mate/cars/c1/event").unwrap();
    assert!(!event.retain, "events are moments, not retained");
    let v: serde_json::Value = serde_json::from_str(&event.payload).unwrap();
    assert_eq!((v["event_type"].as_str(), v["distance"].as_f64()), (Some("drive_ended"), Some(10.0)));
    let values: Vec<_> =
        got.iter().filter(|g| g.topic.starts_with("sentry-mate/cars/") && !g.topic.ends_with("/event")).collect();
    for (i, g) in values.iter().enumerate() {
        if g.retain {
            continue;
        }
        // only Home Assistant's `None` for a sensor or binary sensor whose value became empty, and the empty
        // retained message that clears the broker's copy comes right after it
        assert_eq!(g.payload, "None", "{} is retained", g.topic);
        let next = values[i + 1];
        assert_eq!((next.topic.as_str(), next.payload.as_str(), next.retain), (g.topic.as_str(), "", true));
    }
    let l = b.latest();
    assert_eq!(l["sentry-mate/cars/c1/soc"], "80.5");
    assert_eq!(l["sentry-mate/cars/c1/place"], "Home");
    assert_eq!(l["sentry-mate/cars/c1/state"], "online");
    assert_eq!(l["sentry-mate/cars/c1/latitude"], "", "location publishing is off");
    assert!(got.iter().all(|g| !g.payload.contains("1.234567") && !g.payload.contains("2.345678")), "no position");
    let config: serde_json::Value = serde_json::from_str(&l["homeassistant/sensor/sentry-mate_c2/soc/config"]).unwrap();
    assert_eq!(config["device"]["name"], "Two");
    assert_eq!(config["device"]["configuration_url"], "https://sm.example/cars/c2");
    assert_eq!(l["homeassistant/device_tracker/sentry-mate_c1/location/config"], "");

    wait_for("acknowledgements", || m.stats().delivered as usize == b.got().len()).await;
    let s = m.stats();
    assert!(s.connected && s.connects == 1 && s.last_error.is_none(), "{s:?}");
    assert_eq!(s.broker, format!("mqtts://127.0.0.1:{} (TLS, pinned)", b.addr.port()));
    assert_eq!((s.states_waiting, s.events_waiting), (0, 0));

    // the same values again: nothing new to say
    let before = b.got().len();
    m.publish_now(&info("One"), &now(1, 80.5), Some("Home"));
    m.publish_now(&info("One"), &now(1, 80.0), Some("Home"));
    wait_for("the changed value", || b.latest()["sentry-mate/cars/c1/soc"] == "80").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let after: Vec<_> = b.got()[before..].iter().map(|g| g.topic.clone()).collect();
    assert_eq!(after, ["sentry-mate/cars/c1/soc"], "only what changed is sent again");

    m.stop().await;
    wait_for("the clean disconnect", || b.log.lock().unwrap().disconnects > 0).await;
    let log = b.log.lock().unwrap();
    let last = log.got.last().unwrap();
    assert_eq!((last.topic.as_str(), last.payload.as_str(), last.retain), ("sentry-mate/status", "offline", true));
    assert_eq!(log.disconnects, 1, "a clean disconnect");
}

/// "Send to Home Assistant again": after the broker lost its retained messages, every car's configs and values go out
/// again in full, once, on the same connection (no reconnect), with `online` first; nothing more after that.
#[tokio::test]
async fn rediscover_sends_every_car_again_once_on_the_same_connection() {
    let b = Broker::start(Tls::V13, None).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    let cars = [(1, info("Car 1"), now(1, 80.0)), (2, info("Car 2"), now(2, 55.0))];
    for (_, i, n) in &cars {
        m.publish_now(i, n, None);
    }
    wait_for("both cars", || b.latest().contains_key("sentry-mate/cars/c2/soc")).await;
    wait_for("acknowledgements", || m.stats().delivered as usize == b.got().len()).await;
    let first = b.got();
    // what a car's first full send was: its configs and values (the topic of each, in order)
    let of = |got: &[Got], car: u32| -> Vec<String> {
        let (node, values) = (format!("/sentry-mate_c{car}/"), format!("sentry-mate/cars/c{car}/"));
        got.iter()
            .filter(|g| g.topic.contains(&node) || g.topic.starts_with(&values))
            .map(|g| g.topic.clone())
            .collect()
    };
    assert!(of(&first, 1).iter().any(|t| t.starts_with("homeassistant/")), "configs the first time");

    // the same values again: nothing goes out, until a rediscover
    let before = b.got().len();
    for (_, i, n) in &cars {
        m.publish_now(i, n, None);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.got().len(), before, "nothing new, nothing sent");

    m.rediscover().expect("the first ask is taken");
    let wait = m.rediscover().expect_err("one more at once is refused");
    assert!(wait > Duration::ZERO && wait <= mqtt::REDISCOVER_GAP, "{wait:?}");
    tokio::time::timeout(Duration::from_secs(5), m.rediscover_wanted().notified())
        .await
        .expect("the caller is told to hand every car over again");
    for (_, i, n) in &cars {
        m.publish_now(i, n, None);
    }
    wait_for("both cars again", || of(&b.got()[before..], 2).len() == of(&first, 2).len()).await;
    let again = b.got()[before..].to_vec();
    assert_eq!((again[0].topic.as_str(), again[0].payload.as_str()), ("sentry-mate/status", "online"));
    for (car, ..) in &cars {
        assert_eq!(of(&again, *car), of(&first, *car), "car {car}: every config and value again, once");
    }
    assert!(again.iter().all(|g| g.conn == 0), "on the same connection");
    assert_eq!((b.hellos().len(), m.stats().connects), (1, 1), "no reconnect");

    // and after it only changes again
    let before = b.got().len();
    for (_, i, n) in &cars {
        m.publish_now(i, n, None);
    }
    m.publish_now(&cars[0].1, &now(1, 79.0), None);
    wait_for("the changed value", || b.latest()["sentry-mate/cars/c1/soc"] == "79").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let after: Vec<_> = b.got()[before..].iter().map(|g| g.topic.clone()).collect();
    assert_eq!(after, ["sentry-mate/cars/c1/soc"], "only what changed");
    m.stop().await;
}

/// A car's topics in the order the broker got them: its discovery configs and its values.
fn car_topics(got: &[Got], car: u32) -> Vec<String> {
    let (node, values) = (format!("/sentry-mate_c{car}/"), format!("sentry-mate/cars/c{car}/"));
    got.iter().filter(|g| g.topic.contains(&node) || g.topic.starts_with(&values)).map(|g| g.topic.clone()).collect()
}

/// Two cars sent and acknowledged, with the subscription made.
async fn two_cars_sent(b: &Broker, m: &Mqtt) -> [(CarInfo, Now); 2] {
    let cars = [(info("Car 1"), now(1, 80.0)), (info("Car 2"), now(2, 55.0))];
    for (i, n) in &cars {
        m.publish_now(i, n, None);
    }
    wait_for("both cars", || b.latest().contains_key("sentry-mate/cars/c2/soc")).await;
    wait_for("acknowledgements", || m.stats().delivered as usize == b.got().len()).await;
    wait_for("the subscription", || !b.subscribes().is_empty()).await;
    // (the SUBACK reaches the client right after; nothing waits on it)
    tokio::time::sleep(Duration::from_millis(100)).await;
    cars
}

/// With discovery on, each connection subscribes to Home Assistant's status topic and to nothing else: exactly
/// `<discovery_prefix>/status`, QoS 0, again on every connection (the session is clean). Without discovery, nothing.
#[tokio::test]
async fn subscribes_to_home_assistants_status_alone_and_only_with_discovery() {
    // the first connection is cut after two messages: the second subscribes again
    let b = Broker::start(Tls::V13, Some(Cut::first(2))).await;
    let mut s = settings(&b);
    s.discovery_prefix = "home/ha".into();
    let m = Mqtt::start(&s).unwrap().unwrap();
    m.publish_now(&info("Car 1"), &now(1, 80.0), None);
    wait_for("the second connection's subscription", || b.subscribes().iter().any(|(c, ..)| *c == 1)).await;
    wait_for("car 1", || b.got().iter().any(|g| g.conn == 1 && g.topic == "sentry-mate/cars/c1/soc")).await;
    let subs = b.subscribes();
    assert!(subs.iter().all(|(_, t, q)| t == "home/ha/status" && *q == QoS::AtMostOnce), "{subs:?}");
    assert_eq!(subs.iter().filter(|(c, ..)| *c == 1).count(), 1, "once per connection: {subs:?}");
    m.stop().await;

    let b = Broker::start(Tls::V13, None).await;
    let mut s = settings(&b);
    s.discovery = false;
    let m = Mqtt::start(&s).unwrap().unwrap();
    m.publish_now(&info("Car 1"), &now(1, 80.0), None);
    wait_for("car 1", || b.latest().contains_key("sentry-mate/cars/c1/soc")).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(b.subscribes().is_empty(), "discovery off: nothing subscribed");
    m.stop().await;
}

/// Home Assistant came back (a broker without persistence lost the configs): its birth message sends every car's
/// configs and values again, once, on the same connection. Three births within a second are one round.
#[tokio::test]
async fn home_assistants_birth_sends_every_car_again_once() {
    let b = Broker::start(Tls::V13, None).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    let cars = two_cars_sent(&b, &m).await;
    let first = b.got();
    let before = first.len();
    assert_eq!(m.stats().rediscoveries, 0);

    for _ in 0..3 {
        b.inject("homeassistant/status", b"online", false);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::timeout(Duration::from_secs(5), m.rediscover_wanted().notified())
        .await
        .expect("the caller is told to hand every car over again");
    for (i, n) in &cars {
        m.publish_now(i, n, None);
    }
    wait_for("both cars again", || car_topics(&b.got()[before..], 2).len() == car_topics(&first, 2).len()).await;
    let again = b.got()[before..].to_vec();
    assert_eq!((again[0].topic.as_str(), again[0].payload.as_str()), ("sentry-mate/status", "online"));
    for car in [1, 2] {
        assert_eq!(car_topics(&again, car), car_topics(&first, car), "car {car}: every config and value again, once");
    }
    assert!(again.iter().all(|g| g.conn == 0), "on the same connection");

    // one round only: the same values once more send nothing, and the caller is not told again
    let before = b.got().len();
    for (i, n) in &cars {
        m.publish_now(i, n, None);
    }
    let told = tokio::time::timeout(Duration::from_millis(500), m.rediscover_wanted().notified()).await;
    assert!(told.is_err(), "told once");
    assert_eq!(b.got().len(), before, "nothing new, nothing sent");
    let st = m.stats();
    assert_eq!((st.rediscoveries, st.connects, b.hellos().len()), (1, 1, 1), "one round, no reconnect");
    assert!(st.last_rediscover_ms.is_some());
    // and an admin's ask right after waits its turn, as after one of its own
    assert!(m.rediscover().is_err());
    m.stop().await;
}

/// Only Home Assistant's own birth counts: its retained copy (handed over at every subscribe), `offline`, other
/// words, longer payloads and other topics change nothing.
#[tokio::test]
async fn what_is_not_a_birth_sends_nothing() {
    let b = Broker::start(Tls::V13, None).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    let _cars = two_cars_sent(&b, &m).await;
    let before = b.got().len();
    let t = "homeassistant/status";
    let long = [b'x'; 900];
    let others: [(&str, &[u8], bool); 9] = [
        (t, b"online", true),
        (t, b"offline", false),
        (t, b"Online", false),
        (t, b"online ", false),
        (t, b"online-online-online", false),
        (t, &long, false),
        ("homeassistant/status/x", b"online", false),
        ("homeassistant/statu", b"online", false),
        ("sentry-mate/status", b"online", false),
    ];
    for (topic, payload, retain) in others {
        b.inject(topic, payload, retain);
    }
    let told = tokio::time::timeout(Duration::from_millis(500), m.rediscover_wanted().notified()).await;
    assert!(told.is_err(), "nothing asked for");
    assert_eq!(b.got().len(), before, "nothing sent");
    let st = m.stats();
    assert_eq!((st.rediscoveries, st.connects), (0, 1));
    assert!(st.connected && st.last_rediscover_ms.is_none(), "{st:?}");
    m.stop().await;
}

/// The client takes only small packets from the broker: a big one (as a big retained message there would come at
/// every subscribe) ends that connection once and asks for nothing; the next one doesn't subscribe and stays up.
#[tokio::test]
async fn a_big_incoming_message_is_not_taken() {
    let b = Broker::start(Tls::V13, None).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    let cars = two_cars_sent(&b, &m).await;
    b.inject("homeassistant/status", &[b'o'; 2048], true);
    wait_for("the next connection", || m.stats().connects == 2 && m.stats().connected).await;
    m.publish_now(&cars[0].0, &now(1, 79.0), None);
    wait_for("the changed value", || b.latest()["sentry-mate/cars/c1/soc"] == "79").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let st = m.stats();
    assert_eq!((st.connects, st.rediscoveries), (2, 0), "up, once more only: {st:?}");
    assert!(st.connected, "{st:?}");
    assert!(b.subscribes().iter().all(|(c, ..)| *c == 0), "not subscribed again: {:?}", b.subscribes());
    m.stop().await;
}

/// Home Assistant's birth taken, and the connection lost during the short wait: the round goes out on the next one.
#[tokio::test]
async fn a_birth_round_outlives_a_lost_connection() {
    let b = Broker::start(Tls::V13, None).await;
    let mut s = settings(&b);
    s.limits.rediscover_jitter_ms = 3_000;
    let m = Mqtt::start(&s).unwrap().unwrap();
    let _cars = two_cars_sent(&b, &m).await;
    // the birth at QoS 1, whose acknowledgement says the client has read it (a drop that came in the same read would
    // lose it with the connection, however slow the machine), then the connection closed from the broker's side
    // during the round's wait (up to 3 s: it is still on but for a few milliseconds' worth)
    b.inject_acked("homeassistant/status", b"online");
    wait_for("the birth read", || b.pubacks() == 1).await;
    b.drop_connection();
    tokio::time::timeout(Duration::from_secs(5), m.rediscover_wanted().notified())
        .await
        .expect("the round is not lost with the connection");
    wait_for("the next connection", || m.stats().connects == 2).await;
    assert_eq!(m.stats().rediscoveries, 1);
    m.stop().await;
}

/// An admin's ask and Home Assistant's birth a moment apart are one round, not two.
#[tokio::test]
async fn an_admins_ask_and_a_birth_are_one_round() {
    let b = Broker::start(Tls::V13, None).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    let _cars = two_cars_sent(&b, &m).await;
    m.rediscover().unwrap();
    tokio::time::timeout(Duration::from_secs(5), m.rediscover_wanted().notified()).await.unwrap();
    wait_for("the admin's round", || m.stats().rediscoveries == 1).await;
    b.inject("homeassistant/status", b"online", false);
    let told = tokio::time::timeout(Duration::from_millis(500), m.rediscover_wanted().notified()).await;
    assert!(told.is_err(), "not told again");
    assert_eq!(m.stats().rediscoveries, 1);
    m.stop().await;
}

/// A broker whose ACL refuses the subscription: publishing goes on as before, on the same connection.
#[tokio::test]
async fn a_refused_subscription_keeps_publishing() {
    let b = Broker::start(Tls::V13, None).await;
    b.refuse_subscribe.store(true, Ordering::SeqCst);
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    let cars = two_cars_sent(&b, &m).await;
    m.publish_now(&cars[0].0, &now(1, 79.0), None);
    wait_for("the changed value", || b.latest()["sentry-mate/cars/c1/soc"] == "79").await;
    let st = m.stats();
    assert!(st.connected && st.connects == 1 && st.last_error.is_none(), "{st:?}");
    assert_eq!(b.subscribes().len(), 1, "asked once");
    m.stop().await;
}

#[tokio::test]
async fn wrong_pin_is_refused() {
    let b = Broker::start(Tls::V13, None).await;
    let mut s = settings(&b);
    s.cert_sha256 = Some("00".repeat(32));
    let m = Mqtt::start(&s).unwrap().unwrap();
    m.publish_now(&info("One"), &now(1, 80.0), None);
    wait_for("a refused connection", || m.stats().last_error.is_some()).await;
    let err = m.stats().last_error.unwrap();
    assert!(err.contains("does not match the pinned SHA-256") && err.contains(&b.fingerprint), "{err}");
    assert_eq!(m.stats().last_error_code, Some("pin_mismatch"));
    assert!(b.hellos().is_empty() && b.got().is_empty(), "nothing, not even the password, was sent");
    assert_eq!(m.stats().states_waiting, 1, "kept for when the setup is fixed");
    m.stop().await;
}

#[tokio::test]
async fn without_a_pin_a_self_signed_broker_is_refused() {
    let b = Broker::start(Tls::V13, None).await;
    let mut s = settings(&b);
    s.cert_sha256 = None;
    s.broker = format!("mqtts://localhost:{}", b.addr.port());
    let m = Mqtt::start(&s).unwrap().unwrap();
    wait_for("a refused connection", || m.stats().last_error.is_some()).await;
    let err = m.stats().last_error.unwrap();
    assert!(err.contains("not from a public CA"), "{err}");
    assert_eq!(m.stats().last_error_code, Some("tls_failed"));
    assert!(b.hellos().is_empty());
    m.stop().await;
}

#[tokio::test]
async fn tls_12_only_when_allowed() {
    let b = Broker::start(Tls::V12Only, None).await;
    let mut s = settings(&b);
    let m = Mqtt::start(&s).unwrap().unwrap();
    wait_for("a refused connection", || m.stats().last_error.is_some()).await;
    let err = m.stats().last_error.unwrap();
    assert!(err.contains("doesn't offer TLS 1.3"), "{err}");
    assert!(b.hellos().is_empty());
    m.stop().await;

    s.allow_tls12 = true;
    let m = Mqtt::start(&s).unwrap().unwrap();
    m.publish_now(&info("One"), &now(1, 80.0), None);
    wait_for("a TLS 1.2 connection", || b.latest().contains_key("sentry-mate/cars/c1/soc")).await;
    m.stop().await;
}

#[tokio::test]
async fn plain_mqtt_only_when_allowed_and_never_with_a_password() {
    let b = Broker::start(Tls::None, None).await;
    let mut s = settings(&b);
    s.broker = format!("mqtt://127.0.0.1:{}", b.addr.port());
    s.cert_sha256 = None;
    assert_eq!(Mqtt::start(&s).err(), Some(mqtt::Error::Unencrypted("mqtt".into())));
    s.allow_unencrypted = true;
    assert_eq!(Mqtt::start(&s).err(), Some(mqtt::Error::PasswordUnencrypted));
    s.password = None;
    let m = Mqtt::start(&s).unwrap().unwrap();
    assert!(m.stats().broker.ends_with("(UNENCRYPTED)"));
    m.publish_now(&info("One"), &now(1, 80.0), None);
    wait_for("a plain connection", || b.latest().contains_key("sentry-mate/cars/c1/soc")).await;
    assert_eq!(b.hellos()[0].login, Some(("ha".into(), String::new())));
    m.stop().await;
}

#[tokio::test]
async fn off_and_filtered() {
    let b = Broker::start(Tls::V13, None).await;
    let mut s = settings(&b);
    s.enabled = false;
    assert!(Mqtt::start(&s).unwrap().is_none(), "off: nothing starts");
    s.enabled = true;
    s.cars = Some([2].into_iter().collect());
    s.discovery = false;
    let m = Mqtt::start(&s).unwrap().unwrap();
    m.publish_now(&info("One"), &now(1, 80.0), None);
    m.publish_event(Event::DriveStarted { drive: Box::new(drive(1)), start_place: None });
    m.publish_now(&info("Two"), &now(2, 60.0), None);
    wait_for("car 2", || b.latest().contains_key("sentry-mate/cars/c2/soc")).await;
    m.forget_car(1);
    wait_for("car 1 cleared", || b.latest().contains_key("sentry-mate/cars/c1/soc")).await;
    // (its Home Assistant configs are cleared after its values: wait for those too)
    wait_for("car 1's configs cleared", || b.latest().contains_key("homeassistant/sensor/sentry-mate_c1/soc/config"))
        .await;
    let got = b.got();
    assert!(
        got.iter().filter(|g| g.topic.starts_with("sentry-mate/cars/c1/")).all(|g| g.payload.is_empty()),
        "car 1 is only ever cleared"
    );
    assert!(got.iter().any(|g| g.topic == "homeassistant/sensor/sentry-mate_c1/soc/config" && g.payload.is_empty()));
    assert!(!got.iter().any(|g| g.topic.starts_with("homeassistant/") && !g.payload.is_empty()), "discovery is off");
    assert!(got.iter().all(|g| g.retain && g.payload != "None"), "without discovery, no Home Assistant None");
    m.stop().await;
}

#[tokio::test]
async fn location_when_turned_on() {
    let b = Broker::start(Tls::V13, None).await;
    let mut s = settings(&b);
    s.publish_location = true;
    let m = Mqtt::start(&s).unwrap().unwrap();
    m.publish_now(&info("One"), &now(1, 80.0), None);
    wait_for("the position", || b.latest().contains_key("sentry-mate/cars/c1/location")).await;
    let l = b.latest();
    assert_eq!(
        (l["sentry-mate/cars/c1/latitude"].as_str(), l["sentry-mate/cars/c1/longitude"].as_str()),
        ("1.234567", "2.345678")
    );
    let tracker: serde_json::Value =
        serde_json::from_str(&l["homeassistant/device_tracker/sentry-mate_c1/location/config"]).unwrap();
    assert_eq!(tracker["json_attributes_topic"], "sentry-mate/cars/c1/location");
    m.stop().await;
}

/// Taking a car out of the set that publishes clears exactly its value topics and Home Assistant configs, on a
/// connection of its own, and never the status topic: the cars still published stay available in Home Assistant.
#[tokio::test]
async fn narrowing_the_cars_clears_only_the_dropped_ones() {
    let b = Broker::start(Tls::V13, None).await;
    let old = settings(&b);
    let m = Mqtt::start(&old).unwrap().unwrap();
    m.publish_now(&info("One"), &now(1, 80.0), None);
    m.publish_now(&info("Two"), &now(2, 60.0), None);
    wait_for("both cars", || {
        let l = b.latest();
        ["sentry-mate/cars/c1/soc", "sentry-mate/cars/c2/soc", "homeassistant/sensor/sentry-mate_c2/soc/config"]
            .iter()
            .all(|t| l.contains_key(*t))
    })
    .await;
    m.stop().await;
    let new = Settings { cars: Some([2].into_iter().collect()), ..old.clone() };
    let msgs = mqtt::cleanup::after_change(&old, &new, &[1, 2]).unwrap();
    let n = mqtt::cleanup::clear(&old, msgs).await.unwrap();
    // (what came on the clean-up's own connection, the last one)
    let conn = b.hellos().len() - 1;
    let got: Vec<Got> = b.got().into_iter().filter(|g| g.conn == conn).collect();
    assert_eq!(n, got.len());
    assert!(got.iter().all(|g| g.retain && g.payload.is_empty() && g.qos == QoS::AtLeastOnce), "{got:?}");
    let layout = mqtt::Layout::new(&old).unwrap();
    let want: BTreeSet<String> = mqtt::discovery::removals(&layout, 1)
        .into_iter()
        .chain(mqtt::render::clear_messages(&layout, 1))
        .map(|m| m.topic)
        .collect();
    let topics: BTreeSet<String> = got.iter().map(|g| g.topic.clone()).collect();
    assert_eq!(topics, want, "car 1's values and configs, nothing else");
    assert_eq!(topics.len(), got.len(), "each once");
    assert!(!topics.contains("sentry-mate/status"));
    assert_eq!(b.hellos().last().unwrap().client_id, "sentry-mate-test-cleanup", "its own connection");
    // what the broker keeps: car 2 as it was, nothing of car 1
    let l = b.latest();
    assert_eq!(l["sentry-mate/cars/c2/soc"], "60");
    assert!(!l["homeassistant/sensor/sentry-mate_c2/soc/config"].is_empty());
    assert!(l["sentry-mate/cars/c1/soc"].is_empty() && l["homeassistant/sensor/sentry-mate_c1/soc/config"].is_empty());
    // widening back clears nothing (the publisher sends the car again in full)
    assert!(mqtt::cleanup::after_change(&new, &old, &[1, 2]).unwrap().is_empty());
}

/// Every message on `topic`, as (connection, payload, retained), in the order the broker got them.
fn on_topic(b: &Broker, topic: &str) -> Vec<(usize, String, bool)> {
    b.got().into_iter().filter(|g| g.topic == topic).map(|g| (g.conn, g.payload, g.retain)).collect()
}

#[tokio::test]
async fn a_value_no_longer_known_turns_unknown_in_home_assistant_then_is_cleared() {
    let b = Broker::start(Tls::V13, None).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    let topic = "sentry-mate/cars/c1/energy_at_destination";
    let mut route = now(1, 80.0);
    route.sample.extra.navigating = Some(true);
    route.sample.extra.energy_at_destination_kwh = Some(42.0);
    m.publish_now(&info("One"), &route, None);
    wait_for("the route's figure", || b.latest().get(topic).is_some_and(|p| p == "42")).await;
    let mut ended = now(1, 80.0);
    ended.sample.extra.navigating = Some(false);
    m.publish_now(&info("One"), &ended, None);
    wait_for("the clear", || on_topic(&b, topic).len() == 3).await;
    assert_eq!(
        on_topic(&b, topic),
        [(0, "42".into(), true), (0, "None".into(), false), (0, String::new(), true)],
        "Home Assistant's None (not retained), then the broker's copy cleared"
    );
    assert!(b.got().iter().all(|g| g.qos == QoS::AtLeastOnce));
    m.stop().await;
}

#[tokio::test]
async fn the_none_and_the_clear_stay_in_order_when_sent_again_after_a_drop() {
    use model::{Input, Sourced};
    let mut n = now(1, 80.0);
    n.off_can.locked = Some(Sourced { value: true, at_ms: 1, input: Input::TeslaApi, stale: true });
    let topic = "sentry-mate/cars/c1/locked";
    // where the `None` falls on a connection ("online", the configs, then the values, always in the same order)
    let at = {
        let b = Broker::start(Tls::V13, None).await;
        let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
        m.publish_now(&info("One"), &n, None);
        wait_for("the clear", || on_topic(&b, topic).len() == 2).await;
        m.stop().await;
        b.got().iter().position(|g| g.topic == topic && g.payload == "None").unwrap()
    };
    // the first connection acknowledges everything before that `None` (so the client's in-flight window never
    // fills), takes the `None` without acknowledging it, and drops before the clear
    let cut = Cut { after: at + 1, acked: at, linger: Duration::from_millis(200), every: false };
    let b = Broker::start(Tls::V13, Some(cut)).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    m.publish_now(&info("One"), &n, None);
    wait_for("the second connection's clear", || on_topic(&b, topic).iter().any(|(c, p, _)| *c == 1 && p.is_empty()))
        .await;
    let got = on_topic(&b, topic);
    let of = |conn: usize| -> Vec<(String, bool)> {
        got.iter().filter(|(c, ..)| *c == conn).map(|(_, p, r)| (p.clone(), *r)).collect()
    };
    assert_eq!(of(0), [("None".to_string(), false)], "the drop came between the None and the clear");
    assert_eq!(of(1), [("None".to_string(), false), (String::new(), true)], "both again, in order");
    assert_eq!(m.stats().connects, 2);
    m.stop().await;
}

/// A value that went unknown just before the link dropped, its clear never confirmed: the broker may still hold the
/// value, so the next connection clears it again.
#[tokio::test]
async fn a_clear_lost_with_the_link_is_sent_on_the_next_connection() {
    let topic = "sentry-mate/cars/c1/speed_limit";
    let last = "sentry-mate/cars/c1/location";
    let unknown = now(1, 80.0);
    let mut known = now(1, 80.0);
    known.sample.extra.speed_limit_kph = Some(80.0);
    // how many messages a connection takes before the clear
    let at = {
        let b = Broker::start(Tls::V13, None).await;
        let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
        m.publish_now(&info("One"), &known, None);
        wait_for("the car", || b.latest().contains_key(last)).await;
        m.publish_now(&info("One"), &unknown, None);
        wait_for("the clear", || on_topic(&b, topic).len() == 3).await;
        m.stop().await;
        b.got().iter().position(|g| g.topic == topic && g.payload == "None").unwrap()
    };
    // the first connection acknowledges all before the `None`, takes that one, and drops before the clear
    let cut = Cut { after: at + 1, acked: at, linger: Duration::from_millis(200), every: false };
    let b = Broker::start(Tls::V13, Some(cut)).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    m.publish_now(&info("One"), &known, None);
    wait_for("the car", || b.latest().contains_key(last)).await;
    m.publish_now(&info("One"), &unknown, None);
    // (the car's last topic: all the second connection says of it came before)
    wait_for("the second connection's values", || b.got().iter().any(|g| g.conn == 1 && g.topic == last)).await;
    let want = [(0, "80", true), (0, "None", false), (1, "None", false), (1, "", true)];
    assert_eq!(on_topic(&b, topic), want.map(|(c, p, r)| (c, p.to_string(), r)));
    m.stop().await;
}

#[tokio::test]
async fn unconfirmed_messages_are_sent_again_after_a_drop() {
    // the first connection takes 5 messages, acknowledges none, and drops
    let b = Broker::start(Tls::V13, Some(Cut::first(5))).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    m.publish_now(&info("One"), &now(1, 80.0), None);
    m.publish_event(Event::DriveStarted { drive: Box::new(drive(1)), start_place: None });
    wait_for("the second connection's values", || {
        b.got().iter().any(|g| g.conn == 1 && g.topic == "sentry-mate/cars/c1/soc")
    })
    .await;
    wait_for("the event, again", || b.got().iter().any(|g| g.conn == 1 && g.topic == "sentry-mate/cars/c1/event"))
        .await;
    let got = b.got();
    assert!(got.iter().filter(|g| g.conn == 0).count() <= 5);
    let second: Vec<_> = got.iter().filter(|g| g.conn == 1).collect();
    assert_eq!(second[0].payload, "online");
    assert!(second.iter().any(|g| g.topic == "homeassistant/sensor/sentry-mate_c1/soc/config"), "all of it again");
    let s = m.stats();
    assert_eq!(s.connects, 2);
    assert_eq!(s.states_waiting + s.events_waiting, 0);
    m.stop().await;
}

#[tokio::test]
async fn only_unconfirmed_messages_are_sent_again() {
    // the first connection acknowledges "online" and the first two events, takes a third, and drops
    let cut = Cut { after: 4, acked: 3, linger: Duration::from_millis(200), every: false };
    let b = Broker::start(Tls::V13, Some(cut)).await;
    b.open.store(false, Ordering::SeqCst);
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    for id in 1..=5u64 {
        let mut d = drive(1);
        d.id = id;
        m.publish_event(Event::DriveStarted { drive: Box::new(d), start_place: None });
    }
    b.open.store(true, Ordering::SeqCst);
    let ids = |conn: usize| -> Vec<u64> {
        b.got()
            .iter()
            .filter(|g| g.conn == conn && g.topic.ends_with("/event"))
            .map(|g| {
                serde_json::from_str::<serde_json::Value>(&g.payload).unwrap()["drive"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap()
            })
            .collect()
    };
    wait_for("the last event on the second connection", || ids(1).contains(&5)).await;
    assert_eq!(ids(0), [1, 2, 3], "the first connection took three events");
    assert_eq!(ids(1), [3, 4, 5], "confirmed ones are not sent again, the rest are, in order");
    assert_eq!(m.stats().connects, 2);
    m.stop().await;
}

fn drive_event(id: u64) -> Event {
    let mut d = drive(1);
    d.id = id;
    Event::DriveStarted { drive: Box::new(d), start_place: None }
}

/// The drive each event the broker got is about, in the order they came.
fn event_drives(b: &Broker) -> Vec<String> {
    let mut drives = Vec::new();
    for g in b.got().iter().filter(|g| g.topic.ends_with("/event")) {
        let payload: serde_json::Value = serde_json::from_str(&g.payload).unwrap();
        drives.push(payload["drive"].as_str().unwrap().to_string());
    }
    drives
}

/// The next publisher (a saved change starts one) gets every event that did not go out, and none that did.
#[tokio::test]
async fn a_stop_gives_back_the_events_that_did_not_go_out() {
    // no connection yet: all of them
    let b = Broker::start(Tls::None, None).await;
    b.open.store(false, Ordering::SeqCst);
    let mut s = settings(&b);
    s.broker = format!("mqtt://{}", b.addr);
    s.cert_sha256 = None;
    s.password = None;
    s.allow_unencrypted = true;
    let m = Mqtt::start(&s).unwrap().unwrap();
    for id in 1..=3 {
        m.publish_event(drive_event(id));
    }
    assert_eq!(m.stop().await, [drive_event(1), drive_event(2), drive_event(3)]);

    // stopped in the middle of sending: each went out or is given back, never both
    b.open.store(true, Ordering::SeqCst);
    let m = Mqtt::start(&s).unwrap().unwrap();
    for id in 1..=500 {
        m.publish_event(drive_event(id));
    }
    wait_for("the first events", || !event_drives(&b).is_empty()).await;
    let left = m.stop().await;
    let mut all = event_drives(&b);
    let sent = all.len() as u64;
    assert_eq!(left, (sent + 1..=500).map(drive_event).collect::<Vec<_>>());
    all.extend((sent + 1..=500).map(|id| id.to_string()));
    assert_eq!(all, (1..=500).map(|id: u64| id.to_string()).collect::<Vec<_>>());
}

/// Events the broker was sent but never acknowledged are given back too: the link died with them on it.
#[tokio::test]
async fn a_stop_gives_back_the_events_never_acknowledged() {
    // "online" and the first event are acknowledged, nothing after
    let cut = Cut { after: usize::MAX, acked: 2, linger: Duration::ZERO, every: true };
    let b = Broker::start(Tls::V13, Some(cut)).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    for id in 1..=3 {
        m.publish_event(drive_event(id));
    }
    wait_for("the events", || event_drives(&b).len() == 3).await;
    let (left, ()) = tokio::join!(m.stop(), async {
        wait_for("offline", || b.got().iter().any(|g| g.payload == "offline")).await;
        b.drop_connection();
    });
    assert_eq!(left, [drive_event(2), drive_event(3)]);
}

#[tokio::test]
async fn a_broker_that_drops_each_connection_at_once_is_not_hammered() {
    // e.g. another client with the same id, or a broker that refuses what we publish by closing the link: each
    // connection is accepted, then closed after its first message. The wait must keep doubling (50, 100, 200,
    // 400, 800 ms: about 5 connections in 1.5 s), not start again at 50 ms because the broker said yes first.
    let cut = Cut { after: 1, acked: 0, linger: Duration::ZERO, every: true };
    let b = Broker::start(Tls::V13, Some(cut)).await;
    let mut s = settings(&b);
    s.limits.reconnect_max_ms = 1_600;
    let m = Mqtt::start(&s).unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let tries = b.hellos().len();
    assert!((3..=8).contains(&tries), "{tries} connections in 1.5 s");
    assert!(m.stats().last_error.is_some());
    m.stop().await;
}

#[tokio::test]
async fn a_copy_of_the_pinned_certificate_without_its_key_is_refused() {
    // someone in the middle has the broker's certificate (it is public) but not its private key: the pin matches,
    // and the handshake's signature, made with another key, must not
    let real = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let other = rcgen::KeyPair::generate().unwrap();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(other.serialize_der().into());
    let signer = rustls::crypto::aws_lc_rs::sign::any_supported_type(&key).unwrap();
    let certified = rustls::sign::CertifiedKey::new(vec![real.cert.der().clone()], signer);
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let got_bytes = Arc::new(AtomicBool::new(false));
    let got = got_bytes.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            if let Ok(mut s) = acceptor.accept(tcp).await {
                let mut buf = [0u8; 64];
                if matches!(s.read(&mut buf).await, Ok(n) if n > 0) {
                    got.store(true, Ordering::SeqCst);
                }
            }
        }
    });
    let s = Settings {
        enabled: true,
        broker: format!("mqtts://127.0.0.1:{port}"),
        cert_sha256: Some(mqtt::security::fingerprint(real.cert.der())),
        username: Some("ha".into()),
        password: Some("synthetic-password".into()),
        limits: Limits { reconnect_min_ms: 50, reconnect_max_ms: 200, connect_timeout_s: 2, ..Limits::default() },
        ..Settings::default()
    };
    let m = Mqtt::start(&s).unwrap().unwrap();
    wait_for("a refused connection", || m.stats().last_error.is_some()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let st = m.stats();
    assert!(!st.connected && st.connects == 0, "{st:?}");
    assert!(!got_bytes.load(Ordering::SeqCst), "nothing, not even the password, was sent");
    let err = st.last_error.unwrap_or_default();
    assert!(err.contains("not signed with the key of the broker's certificate"), "{err}");
    m.stop().await;
}

#[tokio::test]
async fn names_too_long_for_a_packet_dont_stop_publishing() {
    // a name longer than a packet may be (256 KiB) would fail the connection; since what wasn't confirmed is sent
    // first again, that one car would stop publishing for every car, for good
    let b = Broker::start(Tls::V13, None).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    let long = "x".repeat(300 * 1024);
    m.publish_now(&info(&long), &now(1, 80.0), Some(&long));
    m.publish_event(Event::DriveEnded {
        drive: Box::new(drive(1)),
        start_place: Some(long.clone()),
        end_place: Some(long.clone()),
    });
    m.publish_now(&info("Two"), &now(2, 60.0), None);
    wait_for("both cars and the event", || {
        let l = b.latest();
        ["sentry-mate/cars/c1/soc", "sentry-mate/cars/c2/soc", "sentry-mate/cars/c1/event"]
            .iter()
            .all(|t| l.contains_key(*t))
    })
    .await;
    let l = b.latest();
    assert_eq!(l["sentry-mate/cars/c1/place"].len(), mqtt::render::MAX_NAME, "cut to fit");
    let config: serde_json::Value = serde_json::from_str(&l["homeassistant/sensor/sentry-mate_c1/soc/config"]).unwrap();
    assert_eq!(config["device"]["name"].as_str().map(str::len), Some(mqtt::render::MAX_NAME));
    assert_eq!(m.stats().connects, 1, "the link never dropped");
    m.stop().await;
}

// `#[tokio::test]` runs on one thread: the publisher shares it with every other task
#[tokio::test]
async fn going_through_many_cars_lets_other_tasks_run() {
    let b = Broker::start(Tls::V13, None).await;
    let mut s = settings(&b);
    s.discovery = false;
    let m = Arc::new(Mqtt::start(&s).unwrap().unwrap());
    let cars = 2_000u32;
    for car in 0..cars {
        m.publish_now(&info("Car"), &now(car, 50.0), None);
    }
    // the last message of the last car is in and acknowledged: the publisher is idle, waiting for work
    let last = format!("sentry-mate/cars/c{}/location", cars - 1);
    wait_for("every car", || {
        let got = b.got();
        got.iter().any(|g| g.topic == last) && m.stats().delivered as usize == got.len()
    })
    .await;
    // the same values again: nothing to send, but going through 2,000 cars must not hold the thread until done
    for car in 0..cars {
        m.publish_now(&info("Car"), &now(car, 50.0), None);
    }
    let m2 = m.clone();
    let waiting_when_we_ran = tokio::spawn(async move { m2.stats().states_waiting }).await.unwrap();
    assert!(waiting_when_we_ran > 0, "another task ran only once the publisher had gone through every car");
    wait_for("the queue to drain", || m.stats().states_waiting == 0).await;
    let before = b.got().len();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(b.got().len(), before, "nothing new, nothing sent");
    Arc::into_inner(m).unwrap().stop().await;
}

#[tokio::test]
async fn coalesces_2000_cars_while_the_broker_is_away() {
    let b = Broker::start(Tls::V13, None).await;
    b.open.store(false, Ordering::SeqCst);
    let mut s = settings(&b);
    s.discovery = false;
    let m = Mqtt::start(&s).unwrap().unwrap();

    let cars = 2_000u32;
    let t = Instant::now();
    for round in 0..5 {
        for car in 0..cars {
            m.publish_now(&info("Car"), &now(car, f64::from(round)), None);
        }
    }
    let queued = t.elapsed();
    assert!(queued < Duration::from_secs(2), "callers never wait: {queued:?}");
    let st = m.stats();
    assert_eq!(st.states_waiting, cars as usize, "one state per car while away, not 10,000");
    assert!(!st.connected);

    b.open.store(true, Ordering::SeqCst);
    let t = Instant::now();
    // every car's last message is in and all are acknowledged: the second round below counts from here
    wait_for("every car", || {
        let got = b.got();
        got.iter().filter(|g| g.topic.ends_with("/location")).count() >= cars as usize
            && m.stats().delivered as usize == got.len()
    })
    .await;
    let sent = t.elapsed();
    let got = b.got();
    let mut socs: HashMap<&str, Vec<&str>> = HashMap::new();
    for g in got.iter().filter(|g| g.topic.ends_with("/soc")) {
        socs.entry(g.topic.as_str()).or_default().push(g.payload.as_str());
    }
    assert_eq!(socs.len(), cars as usize);
    assert!(socs.values().all(|v| v == &["4"]), "each car's newest state, once");
    eprintln!(
        "2,000 cars x 5 updates queued in {queued:?}; {} messages over TLS in {sent:?} after the broker came back",
        got.len()
    );

    // a second round: only what changed goes out
    let before = b.got().len();
    for car in 0..cars {
        let mut n = now(car, 4.0);
        n.sample.outside_temp_c = Some(13.0);
        m.publish_now(&info("Car"), &n, None);
    }
    wait_for("the new temperatures", || {
        b.got()[before..].iter().filter(|g| g.topic.ends_with("/outside_temp")).count() >= cars as usize
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let round2 = b.got().len() - before;
    assert_eq!(round2, cars as usize, "one changed value per car, nothing else");
    m.stop().await;
}

/// What one reconnect costs at 256 cars with Home Assistant discovery on: the new connection forgets what was sent,
/// so each car's next state sends its discovery configs and every known value again, once. Counted against the first
/// connection, car by car; none of it is dropped on the way (256 cars is far under `max_pending_cars` and
/// `cache_cars`), and the time it takes on this one thread is printed for docs/plans/performance.md.
#[tokio::test]
async fn reconnect_of_256_cars_sends_bounded_messages() {
    let b = Broker::start(Tls::V13, None).await;
    let m = Mqtt::start(&settings(&b)).unwrap().unwrap();
    let cars: Vec<(CarInfo, Now)> = (1..=256u32).map(|c| (info(&format!("Car {c}")), now(c, 50.0))).collect();
    let all_in = |conn: usize, want: usize| {
        let got = b.got();
        got.iter().filter(|g| g.conn == conn).count() >= want && m.stats().delivered as usize == got.len()
    };
    let t = Instant::now();
    for (i, n) in &cars {
        m.publish_now(i, n, None);
    }
    let last = "sentry-mate/cars/c256/soc";
    wait_for("every car", || b.got().iter().any(|g| g.topic == last)).await;
    let first = b.got();
    // one car's share of a connection: its discovery configs, then its values; the same for every car
    let configs = car_topics(&first, 1).iter().filter(|t| t.starts_with("homeassistant/")).count();
    let values = car_topics(&first, 1).len() - configs;
    assert!(configs > 0 && values > 0, "{configs} configs and {values} values");
    // `online`, then each car's configs and values: the status topic is no car's
    let per_connection = 1 + cars.len() * (configs + values);
    wait_for("the first connection acknowledged", || all_in(0, per_connection)).await;
    let first_took = t.elapsed();
    let first = b.got();
    assert_eq!(first.len(), per_connection, "the first connection: {configs} configs and {values} values a car");
    let firsts: Vec<Vec<String>> = (1..=256).map(|c| car_topics(&first, c)).collect();
    assert!(firsts.iter().all(|t| t.len() == configs + values), "every car the same");

    // the link drops (a packet too big from the broker ends it) and comes back
    b.inject("homeassistant/status", &[b'o'; 2048], false);
    wait_for("the next connection", || m.stats().connects == 2 && m.stats().connected).await;
    let t = Instant::now();
    for (i, n) in &cars {
        m.publish_now(i, n, None);
    }
    let queued = t.elapsed();
    wait_for("every car again", || all_in(1, per_connection)).await;
    let again_took = t.elapsed();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let got = b.got();
    let again: Vec<Got> = got.iter().filter(|g| g.conn == 1).cloned().collect();
    assert_eq!(again.len(), per_connection, "one full round, nothing more");
    assert_eq!((again[0].topic.as_str(), again[0].payload.as_str()), ("sentry-mate/status", "online"));
    for (c, before) in (1..=256).zip(&firsts) {
        assert_eq!(&car_topics(&again, c), before, "car {c}: every config and value again, once, in order");
    }
    let st = m.stats();
    assert_eq!((st.states_dropped, st.events_dropped), (0, 0), "nothing dropped: {st:?}");
    assert_eq!((st.states_waiting, st.events_waiting), (0, 0), "nothing left waiting: {st:?}");
    assert_eq!(st.delivered as usize, got.len(), "every message acknowledged");
    assert_eq!(st.connects, 2, "{st:?}");
    // the one thread is shared with the broker and the TLS on both ends: a generous bound (15 s on a busy
    // test machine), the figures are printed
    assert!(queued < Duration::from_secs(1), "callers never wait: {queued:?}");
    assert!(again_took < Duration::from_secs(40), "a reconnect's round at 256 cars took {again_took:?}");

    // every car is still remembered: the same values again send nothing
    for (i, n) in &cars {
        m.publish_now(i, n, None);
    }
    wait_for("the queue to drain", || m.stats().states_waiting == 0).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.got().len(), got.len(), "nothing new, nothing sent");

    let bytes: usize = again.iter().map(|g| g.topic.len() + g.payload.len()).sum();
    let config_bytes: usize =
        again.iter().filter(|g| g.topic.starts_with("homeassistant/")).map(|g| g.topic.len() + g.payload.len()).sum();
    eprintln!(
        "256 cars, a reconnect: {} messages ({} configs and {} values a car, plus online), {:.1} MB ({:.1} MB of \
         configs); first connection {first_took:?}, again after the reconnect {again_took:?} (handed over in \
         {queued:?})",
        again.len(),
        configs,
        values,
        bytes as f64 / 1e6,
        config_bytes as f64 / 1e6,
    );
    m.stop().await;
}

#[tokio::test]
async fn the_test_button_publishes_one_message_and_says_why_not() {
    let b = Broker::start(Tls::V13, None).await;
    let s = settings(&b);
    let p = mqtt::probe::probe(&s).await;
    assert!(p.ok, "{p:?}");
    assert_eq!(p.topic.as_deref(), Some("sentry-mate/test"));
    assert!(p.latency_ms.is_some() && p.tls);
    let got = b.got();
    assert_eq!(got.len(), 1, "one message: {got:?}");
    assert_eq!((got[0].topic.as_str(), got[0].retain), ("sentry-mate/test", false));
    let hello = &b.hellos()[0];
    assert_eq!(hello.client_id, "sentry-mate-test-test", "its own client id");
    assert!(hello.will.is_none(), "no last will: the test never says offline");
    // a wrong pin: nothing sent
    let wrong = Settings { cert_sha256: Some("00".repeat(32)), ..settings(&b) };
    let p = mqtt::probe::probe(&wrong).await;
    assert_eq!(p.error, Some("pin_mismatch"), "{p:?}");
    assert!(p.message.contains(&b.fingerprint), "{}", p.message);
    assert_eq!(b.hellos().len(), 1);
}
