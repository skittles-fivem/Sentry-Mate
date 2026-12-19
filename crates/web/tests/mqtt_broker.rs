#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The built-in MQTT broker (docs/ui-api.md, "Integrations: Built-in MQTT broker"): MQTT over TLS on the web port
//! beside HTTP (plain MQTT never), off and nothing stored until an admin turns it on, logins with a password shown
//! once, the ACL, the audit log, and Sentry Mate's own CAN topics in the CAN Bridge app's shapes, read the way Sentry
//! USB reads them. Made-up cars and values only.

use bytes::{Bytes, BytesMut};
use engine::Engine;
use model::{Car, CarId, VinInfo};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use web::broker::codec::{self, Connect, Packet, Publish};
use web::resources::mqtt_broker::BrokerService;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer};

const T: &str = "/api/v1/integrations/mqtt-broker";
const LOGINS: &str = "/api/v1/integrations/mqtt-broker/logins";

type Tls = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

/// An MQTT client over TLS to the test server's web port (`alpn`: what it offers, none like Sentry USB).
struct Mqtt {
    s: Tls,
    buf: BytesMut,
}

/// A TLS connection to the web port offering `alpn` (an error: the handshake failed).
async fn tls_to(s: &TestServer, alpn: &[&[u8]]) -> std::io::Result<Tls> {
    let mut cfg = (*s.tls).clone();
    cfg.alpn_protocols = alpn.iter().map(|a| a.to_vec()).collect();
    let tcp = tokio::net::TcpStream::connect(s.addr).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await
}

/// While the broker is off nothing of it answers: `mqtt` is not offered (a client asking only for it fails its
/// handshake, one offering HTTP too gets HTTP), and a CONNECT over TLS is HTTP's to refuse (never a CONNACK).
async fn not_served(s: &TestServer) {
    assert!(tls_to(s, &[b"mqtt"]).await.is_err(), "no mqtt ALPN while off");
    let t = tls_to(s, &[b"http/1.1", b"mqtt"]).await.unwrap();
    assert_eq!(t.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    let mut t = tls_to(s, &[]).await.unwrap();
    let connect = codec::to_bytes(&Packet::Connect(Connect {
        clean: true,
        keepalive: 30,
        client_id: "sentryusb-1".into(),
        will: None,
        username: Some("nobody".into()),
        password: Some(Bytes::from_static(b"nothing")),
    }));
    t.write_all(&connect).await.unwrap();
    t.flush().await.unwrap();
    let mut got = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(30), t.read_to_end(&mut got)).await.expect("closed");
    assert!(got.first() != Some(&0x20), "no CONNACK while off: {got:?}");
}

impl Mqtt {
    async fn open(s: &TestServer, alpn: Option<&[u8]>) -> Mqtt {
        let tls = tls_to(s, alpn.as_slice()).await.unwrap();
        Mqtt { s: tls, buf: BytesMut::new() }
    }

    async fn send(&mut self, p: &Packet) {
        self.s.write_all(&codec::to_bytes(p)).await.unwrap();
        self.s.flush().await.unwrap();
    }

    /// The next packet within `ms` (`None`: closed; panics when none came).
    async fn recv_within(&mut self, ms: u64) -> Option<Packet> {
        let read = async {
            loop {
                if let Some(p) = codec::take(&mut self.buf, 1 << 20).unwrap() {
                    return Some(p);
                }
                match self.s.read_buf(&mut self.buf).await {
                    Ok(0) | Err(_) => return None,
                    Ok(_) => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_millis(ms), read).await.expect("a packet in time")
    }

    /// The next packet within `ms`, or `None` (closed, or nothing came).
    async fn try_recv(&mut self, ms: u64) -> Option<Packet> {
        let read = async {
            loop {
                if let Some(p) = codec::take(&mut self.buf, 1 << 20).unwrap() {
                    return Some(p);
                }
                match self.s.read_buf(&mut self.buf).await {
                    Ok(0) | Err(_) => return None,
                    Ok(_) => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_millis(ms), read).await.ok().flatten()
    }

    async fn recv(&mut self) -> Option<Packet> {
        self.recv_within(10_000).await
    }

    async fn connect(&mut self, user: &str, pass: &str, id: &str) -> u8 {
        self.send(&Packet::Connect(Connect {
            clean: true,
            keepalive: 30,
            client_id: id.into(),
            will: None,
            username: Some(user.into()),
            password: Some(Bytes::copy_from_slice(pass.as_bytes())),
        }))
        .await;
        match self.recv().await {
            Some(Packet::ConnAck { code, .. }) => code,
            other => panic!("not a CONNACK: {other:?}"),
        }
    }

    async fn subscribe(&mut self, filters: &[&str]) -> Vec<u8> {
        self.send(&Packet::Subscribe { pkid: 7, filters: filters.iter().map(|f| (f.to_string(), 0)).collect() }).await;
        loop {
            match self.recv().await {
                Some(Packet::SubAck { pkid: 7, codes }) => return codes,
                Some(Packet::Publish(_)) => {}
                other => panic!("not a SUBACK: {other:?}"),
            }
        }
    }

    async fn publish(&mut self, topic: &str, payload: &str, qos: u8, retain: bool) {
        self.send(&Packet::Publish(Publish {
            dup: false,
            qos,
            retain,
            topic: topic.into(),
            pkid: if qos > 0 { 9 } else { 0 },
            payload: Bytes::copy_from_slice(payload.as_bytes()),
        }))
        .await;
        if qos == 1 {
            assert_eq!(self.recv().await, Some(Packet::PubAck(9)));
        }
    }

    async fn message(&mut self) -> Publish {
        match self.recv().await {
            Some(Packet::Publish(p)) => p,
            other => panic!("not a PUBLISH: {other:?}"),
        }
    }
}

/// A server with an engine (the settings live in its database) and two made-up cars: Red Car (the first) and Blue
/// Car; the built-in broker handed to the web port.
async fn server() -> (TestServer, Engine, CarId, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car: CarId = db.create_car(made_up_car("Red Car")).unwrap().id;
    let blue: CarId = db.create_car(made_up_car("Blue Car")).unwrap().id;
    let engine = Engine::new(db, ingest::Store::new(data.join("can"), v), engine::Options::default());
    let e2 = engine.clone();
    let s = TestServer::start_with(move |b| {
        b.cars(Arc::new(web::FixedCars([car, blue].into_iter().collect())))
            .service(Arc::new(e2))
            .service(Arc::new(BrokerService::new()))
            .service(Arc::new(web::resources::mqtt::Network { web_port: 8443, upload_port: 8444 }))
            .requests_per_minute(1_000_000)
    })
    .await;
    (s, engine, car, dir)
}

async fn turn_on(admin: &mut Client) -> Value {
    let r = admin.put(T, json!({ "version": 0, "enabled": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()
}

async fn add_login(admin: &mut Client, body: Value) -> (Value, String) {
    let mut body = body;
    body["confirm_password"] = json!(ADMIN_PASSWORD);
    let r = admin.post(LOGINS, body).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let v = r.json();
    (v["login"].clone(), v["password"].as_str().unwrap().to_string())
}

fn stored(e: &Engine) -> bool {
    e.db().setting("mqtt_broker").unwrap().is_some()
}

#[tokio::test]
async fn http_still_works_and_mqtt_is_refused_while_off_and_never_plain() {
    let (s, _e, _car, _dir) = server().await;
    let mut admin = s.admin().await;
    // HTTP/1.1 over TLS as before
    let r = admin.get(T).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["enabled"].clone(), r.json()["set_up"].clone()), (json!(false), json!(false)));
    // MQTT over TLS while it is off: not served at all, and nothing of it noted
    not_served(&s).await;
    let st = admin.get(T).await.json()["status"].clone();
    assert_eq!((st["auth_failures"].clone(), st["last_error"].clone()), (json!(0), Value::Null), "nothing kept: {st}");
    // plain MQTT: closed, never answered
    let mut tcp = tokio::net::TcpStream::connect(s.addr).await.unwrap();
    let connect = codec::to_bytes(&Packet::Connect(Connect {
        clean: true,
        keepalive: 30,
        client_id: "plain".into(),
        will: None,
        username: Some("x".into()),
        password: Some(Bytes::from_static(b"y")),
    }));
    tcp.write_all(&connect).await.unwrap();
    let mut got = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), tcp.read_to_end(&mut got)).await.expect("closed");
    assert!(got.first() != Some(&0x20), "no CONNACK in plain: {got:?}");
    // and HTTP still answers after all that
    assert_eq!(admin.get("/api/v1/me").await.status, 200);
}

#[tokio::test]
async fn an_admin_turns_it_on_adds_logins_and_the_acl_holds() {
    let (s, e, _car, _dir) = server().await;
    let mut admin = s.admin().await;
    // reading writes nothing; turning on asks for the password
    assert_eq!(admin.get(T).await.json()["enabled"], false);
    assert!(!stored(&e), "nothing stored before it is turned on");
    let r = admin.put(T, json!({ "version": 0, "enabled": true })).await;
    assert_ne!(r.status, 200, "the password is asked again");
    let r = admin.put(T, json!({ "version": 0, "enabled": true, "confirm_password": "wrong" })).await;
    assert_ne!(r.status, 200);
    let on = turn_on(&mut admin).await;
    assert_eq!((on["enabled"].clone(), on["version"].clone()), (json!(true), json!(1)));
    let r = admin.put(T, json!({ "version": 0, "enabled": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("stale_version")));
    // logins: the password shown once, never again
    let (bridge, bridge_pw) = add_login(&mut admin, json!({ "name": "CAN Bridge", "access": "bridge" })).await;
    assert_eq!((bridge["username"].clone(), bridge["prefix"].clone()), (json!("can-bridge"), json!("canbridge")));
    assert!(bridge_pw.starts_with("smq_") && bridge_pw.len() == 47);
    let (usb, usb_pw) =
        add_login(&mut admin, json!({ "name": "Sentry USB", "access": "read", "read": ["canbridge", "sentrymate"] }))
            .await;
    assert_eq!(usb["read"], json!(["canbridge", "sentrymate"]));
    let r = admin
        .post(
            LOGINS,
            json!({ "name": "Other", "access": "bridge", "prefix": "canbridge/x", "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 422, "bridges' prefixes never overlap: {}", r.text());
    let r = admin
        .post(
            LOGINS,
            json!({ "name": "Other", "access": "bridge", "prefix": "sentrymate", "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 422, "sentrymate is Sentry Mate's own: {}", r.text());
    let view = admin.get(T).await;
    assert!(!view.text().contains(&bridge_pw) && !view.text().contains(&usb_pw), "no password in GET");
    let v = view.json();
    assert_eq!(v["logins"].as_array().unwrap().len(), 2);
    assert_eq!(v["paste"]["can_bridge"]["prefix"], "canbridge");
    assert_eq!(v["paste"]["can_bridge"]["username"], "can-bridge");
    assert_eq!(v["paste"]["sentry_usb"]["username"], "sentry-usb");
    if let Some(url) = v["paste"]["sentry_usb"]["url"].as_str() {
        assert!(url.starts_with("mqtts://") && url.ends_with(":8443"), "{url}");
    }
    let net = admin.get("/api/v1/network").await.json();
    assert!(net.to_string().contains("\"mqtt_broker\""), "the inbound row: {net}");
    // sign-ins
    let mut bad = Mqtt::open(&s, None).await;
    assert_eq!(bad.connect("can-bridge", "smq_wrong", "canbridge-x").await, 4);
    let mut r1 = Mqtt::open(&s, None).await;
    assert_eq!(r1.connect("sentry-usb", &usb_pw, "sentryusb-1").await, 0);
    assert_eq!(
        r1.subscribe(&["canbridge/json/BMSminPackTemperature", "canbridge/status", "#", "$SYS/#"]).await,
        vec![0, 0, 0x80, 0x80]
    );
    let mut b = Mqtt::open(&s, Some(b"mqtt")).await;
    assert_eq!(b.connect("can-bridge", &bridge_pw, "canbridge-1").await, 0);
    b.publish("canbridge/status", r#"{"online":true}"#, 1, true).await;
    let m = r1.message().await;
    assert_eq!((m.topic.as_str(), &m.payload[..]), ("canbridge/status", &br#"{"online":true}"#[..]));
    b.publish("canbridge/json/BMSminPackTemperature", r#"{"value":3.5}"#, 0, false).await;
    assert_eq!(&r1.message().await.payload[..], br#"{"value":3.5}"#);
    // outside its prefix, and a reader's publish: dropped (QoS 1 still acknowledged)
    b.publish("other/x", "1", 1, false).await;
    r1.publish("canbridge/status", "forged", 1, false).await;
    assert_eq!(r1.try_recv(300).await, None, "nothing published to the reader");
    // a late reader gets the retained status at once
    let mut r2 = Mqtt::open(&s, None).await;
    assert_eq!(r2.connect("sentry-usb", &usb_pw, "sentryusb-2").await, 0);
    assert_eq!(r2.subscribe(&["canbridge/status"]).await, vec![0]);
    let m = r2.message().await;
    assert!(m.retain && &m.payload[..] == br#"{"online":true}"#);
    // status: its clients
    let v = admin.get(T).await.json();
    assert_eq!(v["status"]["clients"].as_array().unwrap().len(), 3, "{v}");
    assert!(v["status"]["refused"].as_u64().unwrap() >= 2);
    // a new password: its clients are closed, the old password no longer signs in
    let r = admin
        .post(
            &format!("{LOGINS}/{}/password", bridge["id"].as_str().unwrap()),
            json!({ "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let new_pw = r.json()["password"].as_str().unwrap().to_string();
    assert_eq!(b.recv().await, None, "the bridge was disconnected");
    let mut b = Mqtt::open(&s, None).await;
    assert_eq!(b.connect("can-bridge", &bridge_pw, "canbridge-1").await, 4);
    let mut b = Mqtt::open(&s, None).await;
    assert_eq!(b.connect("can-bridge", &new_pw, "canbridge-1").await, 0);
    // removed: disconnected now
    let r = admin
        .delete(&format!("{LOGINS}/{}", usb["id"].as_str().unwrap()), json!({ "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r1.recv().await, None);
    assert_eq!(r2.recv().await, None);
    // removed altogether: nothing left stored, MQTT not available
    let r = admin.delete(T, json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(b.recv().await, None);
    assert!(!stored(&e));
    not_served(&s).await;
    assert_eq!(admin.get(T).await.json()["set_up"], false);
    // each change audited, no password in the log
    let audit = admin.get("/api/v1/audit?limit=500").await;
    assert!(!audit.text().contains(&bridge_pw) && !audit.text().contains(&new_pw) && !audit.text().contains(&usb_pw));
    let rows = audit.json()["items"].as_array().unwrap().clone();
    let actions: Vec<&str> = rows.iter().filter_map(|e| e["action"].as_str()).collect();
    for a in [
        "mqtt-broker-enabled",
        "mqtt-broker-login-added",
        "mqtt-broker-login-reset",
        "mqtt-broker-login-removed",
        "mqtt-broker-disabled",
    ] {
        assert!(actions.contains(&a), "{a}: {actions:?}");
    }
    for r in rows.iter().filter(|r| r["action"].as_str().unwrap().starts_with("mqtt-broker-")) {
        assert_eq!(r["group"], "integrations", "{r}");
        let t = r["target"].as_str().unwrap();
        assert!(t == "settings:mqtt_broker" || t.starts_with("mqtt-broker:b"), "{r}");
    }
}

#[tokio::test]
async fn sentry_usbs_paste_prefix_is_one_its_login_may_read() {
    let (s, _e, car, _dir) = server().await;
    let mut admin = s.admin().await;
    turn_on(&mut admin).await;
    add_login(&mut admin, json!({ "name": "Second bridge", "access": "bridge", "prefix": "screenmate-2" })).await;
    let (_usb, usb_pw) = add_login(&mut admin, json!({ "name": "Sentry USB", "access": "read" })).await;
    let p = admin.get(T).await.json()["paste"]["sentry_usb"].clone();
    // the reader reads sentrymate (every car Sentry Mate publishes): screenmate-2 is not in it, and the page says so
    assert_eq!((p["prefix"].clone(), p["prefix_readable"].clone()), (json!("screenmate-2"), json!(false)), "{p}");
    assert_eq!(p["prefixes"], json!([]));
    let mut r = Mqtt::open(&s, None).await;
    assert_eq!(r.connect("sentry-usb", &usb_pw, "sentryusb-1").await, 0);
    assert_eq!(r.subscribe(&["screenmate-2/status"]).await, vec![0x80], "as the warning says");
    // a car Sentry Mate publishes comes first, and the reader may read it
    let version = admin.get(T).await.json()["version"].clone();
    let c = format!("c{car}");
    let r = admin
        .put(T, json!({ "version": version, "topics": { "enabled": true, "cars": [{ "car": c }] }, "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let p = admin.get(T).await.json()["paste"]["sentry_usb"].clone();
    assert!(p["prefix"].as_str().is_some_and(|x| x.starts_with("sentrymate/")), "{p}");
    assert_eq!(p["prefix_readable"], json!(true), "{p}");
}

#[tokio::test]
async fn only_an_admin_who_sees_every_car() {
    let (s, e, car, _dir) = server().await;
    let mut admin = s.admin().await;
    let mut watch = s.watch(&mut admin, &[car]).await;
    assert_eq!(watch.get(T).await.status, 403);
    let mut some = s.admin_of(&mut admin, &[car]).await;
    let r = some.get(T).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")));
    let r = some.put(T, json!({ "version": 0, "enabled": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 403);
    assert!(!stored(&e));
}

/// A login goes on working when the admin who made it is removed (a bridge in a car is never cut off by itself), and
/// the admins who see every car are told, until it gets a new password. One stored before its maker was kept loads,
/// signs in, and gets its maker from the audit log, once.
#[tokio::test]
async fn a_login_whose_maker_is_gone_works_on_and_is_told() {
    let (s, e, _car, _dir) = server().await;
    let mut admin = s.admin().await;
    turn_on(&mut admin).await;
    // (the same password as the first admin's, which `add_login` sends)
    let r = admin
        .post(
            "/api/v1/accounts",
            json!({ "name": "partner", "password": ADMIN_PASSWORD, "role": "admin", "cars": "all",
                    "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let partner_id = r.json()["id"].as_str().unwrap().to_string();
    let mut partner = s.client();
    let r = partner.post("/api/v1/session", json!({ "name": "partner", "password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let (login, pw) = add_login(&mut partner, json!({ "name": "CAN Bridge", "access": "bridge" })).await;
    assert_eq!((&login["made_by"], &login["maker_gone"]), (&json!("partner"), &json!(false)), "{login}");

    // as the versions before stored it
    let stored_now = || e.db().setting("mqtt_broker").unwrap().unwrap();
    let mut old = stored_now();
    for k in ["made_by", "made_by_ms"] {
        old["logins"][0].as_object_mut().unwrap().remove(k).unwrap();
    }
    e.db().set_setting("mqtt_broker", old.clone()).unwrap();
    let l = admin.get(T).await.json()["logins"][0].clone();
    assert_eq!((&l["made_by"], &l["maker_gone"]), (&Value::Null, &Value::Null), "{l}");
    web::resources::mqtt_broker::note_makers(&s.app).unwrap();
    let noted = stored_now();
    assert_eq!((&noted["logins"][0]["made_by"], &noted["version"]), (&json!("partner"), &old["version"]));
    web::resources::mqtt_broker::note_makers(&s.app).unwrap();
    assert_eq!(stored_now(), noted, "looked for once");

    let r =
        admin.delete(&format!("/api/v1/accounts/{partner_id}"), json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let left = json!([{ "kind": "mqtt_login", "id": login["id"], "name": "CAN Bridge", "car": null }]);
    assert_eq!(r.json()["still_on"], left);
    let l = admin.get(T).await.json()["logins"][0].clone();
    assert_eq!((&l["made_by"], &l["maker_gone"]), (&json!("partner"), &json!(true)), "{l}");
    assert!(admin.get("/api/v1/notices").await.text().contains("mqtt_login_maker_gone"));
    let mut bridge = Mqtt::open(&s, None).await;
    assert_eq!(bridge.connect("can-bridge", &pw, "canbridge-1").await, 0, "it goes on working");

    let path = format!("{LOGINS}/{}/password", login["id"].as_str().unwrap());
    let r = admin.post(&path, json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["login"]["maker_gone"], false, "{}", r.text());
    assert!(!admin.get("/api/v1/notices").await.text().contains("mqtt_login_maker_gone"));
}

/// A login whose making is no longer in the audit log: its maker stays not known, and is not looked for again.
#[tokio::test]
async fn an_old_login_the_audit_log_does_not_know_has_no_maker() {
    let (s, e, _car, _dir) = server().await;
    web::resources::mqtt_broker::note_makers(&s.app).unwrap();
    assert!(!stored(&e), "nothing is written before the broker is set up");
    let old = web::resources::mqtt_broker::Stored {
        version: 2,
        enabled: true,
        next_id: 1,
        logins: vec![web::resources::mqtt_broker::StoredLogin {
            id: "b1".into(),
            name: "CAN Bridge".into(),
            username: "can-bridge".into(),
            access: "bridge".into(),
            prefix: Some("canbridge".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    e.db().set_setting("mqtt_broker", serde_json::to_value(&old).unwrap()).unwrap();
    web::resources::mqtt_broker::note_makers(&s.app).unwrap();
    assert_eq!(e.db().setting("mqtt_broker").unwrap().unwrap()["logins"][0]["made_by"], "");
    let mut admin = s.admin().await;
    let l = admin.get(T).await.json()["logins"][0].clone();
    assert_eq!((&l["made_by"], &l["maker_gone"]), (&Value::Null, &Value::Null), "{l}");
    assert!(!admin.get("/api/v1/notices").await.text().contains("mqtt_login_maker_gone"));
}

// ---------------------------------------------------------------- Sentry Mate's own CAN topics

fn made_up_car(name: &str) -> Car {
    Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: Some(VinInfo {
            vin_prefix: "5YJYGCEK0RF".into(),
            model: Some('Y'),
            year: Some(2024),
            plant: Some('F'),
            via: 0x405,
        }),
        profile_setting: None,
        time_zone: "UTC".into(),
        time_zone_typed: Some(true),
        efficiency_wh_km: None,
        created_ms: 1_790_000_000_000,
        inputs: Default::default(),
    }
}

/// A Model 3/Y frame of message `id` with `values` (made up), its other signals 0.
fn frame_of(id: u32, time_us: u64, values: &[(&str, f64)]) -> logfmt::Frame {
    let msg = dbc::Profile::Tesla3Y.dbc().messages.get(&id).unwrap();
    let (bytes, _) = dbc::encode_message(msg, values).unwrap();
    let mut data = [0u8; 64];
    data[..bytes.len()].copy_from_slice(&bytes);
    logfmt::Frame { time_us, bus: 0, id, extended: false, len: bytes.len() as u8, data }
}

/// 0x332 page 0: the pack's coolest and warmest sensors (made up).
fn bricks(time_us: u64, min_c: f64, max_c: f64) -> logfmt::Frame {
    frame_of(0x332, time_us, &[("BattBrickTempMin332", min_c), ("BattBrickTempMax332", max_c)])
}

/// 0x118 with the gear (`DI_gear`: 1 P, 4 D) and 0x25D with the charge cable (`CP_chargeCablePresent` 1 or 0, and
/// `CP_chargeCableState` 2 connected or 1 not), made up.
fn gear_and_cable(time_us: u64, gear: f64, cable: bool) -> [logfmt::Frame; 2] {
    let (present, state) = if cable { (1.0, 2.0) } else { (0.0, 1.0) };
    [
        frame_of(0x118, time_us, &[("DI_gear", gear)]),
        frame_of(0x25D, time_us, &[("CP_chargeCablePresent", present), ("CP_chargeCableState", state)]),
    ]
}

/// The next message on `topic` within `ms` (the others read past).
async fn next_on(c: &mut Mqtt, topic: &str, ms: u64) -> Publish {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "nothing on {topic} within {ms} ms");
        match c.try_recv(left.as_millis() as u64).await {
            Some(Packet::Publish(p)) if p.topic == topic => return p,
            Some(_) => {}
            None => panic!("nothing on {topic} within {ms} ms (or the connection closed)"),
        }
    }
}

/// The next message on each of `topics` (under `prefix`) within `ms`, in their order (the others read past).
async fn next_of(c: &mut Mqtt, prefix: &str, topics: &[&str], ms: u64) -> Vec<Publish> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    let mut got: Vec<Option<Publish>> = vec![None; topics.len()];
    while got.iter().any(Option::is_none) {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let missing: Vec<&str> = topics.iter().zip(&got).filter(|(_, g)| g.is_none()).map(|(t, _)| *t).collect();
        assert!(!left.is_zero(), "nothing on {missing:?} within {ms} ms");
        match c.try_recv(left.as_millis() as u64).await {
            Some(Packet::Publish(p)) => {
                if let Some(i) = topics.iter().position(|t| p.topic == format!("{prefix}/{t}")) {
                    got[i] = Some(p);
                }
            }
            Some(_) => {}
            None => panic!("nothing on {missing:?} within {ms} ms (or the connection closed)"),
        }
    }
    got.into_iter().flatten().collect()
}

/// A json topic's `value` and `label`.
fn value_and_label(p: &Publish) -> (Value, Value) {
    let v: Value = serde_json::from_slice(&p.payload).unwrap();
    (v["value"].clone(), v["label"].clone())
}

fn now_us() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as u64
}

/// Sentry USB's reading of the topics (its `Readings::on_message`, crates/api/src/winter_precondition.rs): `status`
/// with a numeric `totalFrames` that rose within 60 s is "CAN live"; any other status forgets the temperatures; a
/// json topic's `value` within -60..100 C is the reading, `null` a lost signal.
#[derive(Default, Debug)]
struct Readings {
    last_total: Option<(u64, u64)>,
    can_live: bool,
    min_c: Option<f64>,
    max_c: Option<f64>,
}

impl Readings {
    fn on_message(&mut self, prefix: &str, topic: &str, payload: &[u8], now_ms: u64) {
        let v: Option<Value> = serde_json::from_slice(payload).ok();
        if topic == format!("{prefix}/status") {
            match v.as_ref().and_then(|v| v.get("totalFrames")).and_then(Value::as_u64) {
                Some(total) => {
                    match self.last_total {
                        Some((t, _)) if total < t => {
                            self.min_c = None;
                            self.max_c = None;
                            self.can_live = false;
                        }
                        Some((t, at)) => self.can_live = total > t && now_ms.saturating_sub(at) <= 60_000,
                        None => {}
                    }
                    self.last_total = Some((total, now_ms));
                }
                None => {
                    self.last_total = None;
                    self.can_live = false;
                    self.min_c = None;
                    self.max_c = None;
                }
            }
            return;
        }
        let Some(v) = v else { return };
        let value = v.get("value").and_then(Value::as_f64).filter(|c| (-60.0..=100.0).contains(c));
        if topic == format!("{prefix}/json/BMSminPackTemperature") {
            self.min_c = value;
        } else if topic == format!("{prefix}/json/BMSmaxPackTemperature") {
            self.max_c = value;
        }
    }
}

/// A `<prefix>/status` with a numeric `totalFrames`: when it came, and that.
fn total_frames(prefix: &str, p: &Publish) -> Option<(tokio::time::Instant, u64)> {
    if p.topic != format!("{prefix}/status") {
        return None;
    }
    let v: Value = serde_json::from_slice(&p.payload).ok()?;
    Some((tokio::time::Instant::now(), v.get("totalFrames")?.as_u64()?))
}

/// The payload's keys are `want`, in that order (the bridge's): every key, and each `"key":` after the one before.
fn keys_in_order(raw: &[u8], want: &[&str]) {
    let text = std::str::from_utf8(raw).unwrap();
    let v: Value = serde_json::from_str(text).unwrap();
    let mut have: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    let mut sorted = want.to_vec();
    have.sort_unstable();
    sorted.sort_unstable();
    assert_eq!(have, sorted, "{text}");
    let at: Vec<usize> = want.iter().map(|k| text.find(&format!("\"{k}\":")).unwrap()).collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "not in the bridge's order: {text}");
}

#[tokio::test]
async fn sentry_mate_publishes_the_cars_can_signals_as_the_bridge_does() {
    let (s, engine, car, _dir) = server().await;
    let task = web::resources::mqtt_broker::spawn(s.app.clone());
    let mut admin = s.admin().await;
    turn_on(&mut admin).await;
    let c = format!("c{car}");
    let r = admin
        .put(T, json!({ "version": 1, "topics": { "enabled": true, "cars": [{ "car": c }] }, "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let v = r.json();
    assert_eq!(v["topics"]["cars"][0]["prefix"], "sentrymate/red-car", "{v}");
    let prefix = "sentrymate/red-car";
    let (_, usb_pw) = add_login(&mut admin, json!({ "name": "Sentry USB", "access": "read" })).await;
    let mut usb = Mqtt::open(&s, None).await;
    assert_eq!(usb.connect("sentry-usb", &usb_pw, "sentryusb-1").await, 0);
    let subs = [
        format!("{prefix}/json/BMSminPackTemperature"),
        format!("{prefix}/json/BMSmaxPackTemperature"),
        format!("{prefix}/status"),
    ];
    let subs: Vec<&str> = subs.iter().map(String::as_str).collect();
    assert_eq!(usb.subscribe(&subs).await, vec![0, 0, 0]);
    let mut all = Mqtt::open(&s, None).await;
    assert_eq!(all.connect("sentry-usb", &usb_pw, "sentryusb-2").await, 0);
    assert_eq!(all.subscribe(&[&format!("{prefix}/#")]).await, vec![0]);
    // the car's live stream: frames
    assert!(engine.live_can_open(car).is_some());
    let t0 = now_us();
    assert!(engine.live_can_frames(car, &[bricks(t0, 4.5, 9.0)]));
    let mut readings = Readings::default();
    let mut seen: std::collections::HashMap<String, Publish> = std::collections::HashMap::new();
    // each status that came: when, and its totalFrames
    let mut statuses: Vec<(tokio::time::Instant, u64)> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline
        && !(seen.contains_key("json/BMSmaxPackTemperature") && seen.contains_key("status"))
    {
        let Some(Packet::Publish(p)) = usb.recv().await else { panic!("closed") };
        readings.on_message(prefix, &p.topic, &p.payload, (accounts::system_clock())());
        statuses.extend(total_frames(prefix, &p));
        seen.insert(p.topic.trim_start_matches(&format!("{prefix}/")).to_string(), p);
    }
    // the status: the bridge's keys, in its order
    let status: Value = serde_json::from_slice(&seen["status"].payload).unwrap();
    keys_in_order(
        &seen["status"].payload,
        &[
            "source",
            "framing",
            "totalFrames",
            "decodedFrames",
            "lastFrameMs",
            "uptimeMs",
            "dbcMessages",
            "dbcSignals",
            "capturing",
            "readOnly",
        ],
    );
    assert_eq!((status["totalFrames"].clone(), status["readOnly"].clone()), (json!(1), json!(true)));
    // (retained: kept for later subscribers; the flag is set only on what a SUBSCRIBE gets, as MQTT 3.1.1 says)
    let broker = s.app.service::<BrokerService>().unwrap().broker();
    assert!(broker.retained(&format!("{prefix}/status")).is_some());
    // the pack's temperatures: the bridge's json, in its order
    let min: Value = serde_json::from_slice(&seen["json/BMSminPackTemperature"].payload).unwrap();
    keys_in_order(
        &seen["json/BMSminPackTemperature"].payload,
        &["name", "message", "bus", "value", "unit", "label", "ts"],
    );
    assert_eq!(
        min,
        json!({ "name": "BMSminPackTemperature", "message": "ID332BattBrickMinMax", "bus": 0, "value": 4.5, "unit": "C",
            "label": null, "ts": t0 / 1000 })
    );
    assert_eq!(readings.min_c, Some(4.5));
    assert_eq!(readings.max_c, Some(9.0));
    assert!(!readings.can_live, "one status is not yet live");
    // the signal topics too (seen by the reader of everything under the prefix)
    let mut texts = std::collections::HashMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && texts.len() < 2 {
        let p = all.message().await;
        if p.topic.ends_with("/signal/BMSminPackTemperature") || p.topic.ends_with("/signal/BattBrickTempMax332") {
            texts.insert(p.topic.clone(), String::from_utf8(p.payload.to_vec()).unwrap());
        }
    }
    assert_eq!(texts.get(&format!("{prefix}/signal/BMSminPackTemperature")).map(String::as_str), Some("4.5"));
    assert_eq!(texts.get(&format!("{prefix}/signal/BattBrickTempMax332")).map(String::as_str), Some("9"));
    // only on change, at most 2 Hz: the same values again send nothing; a change does
    assert!(engine.live_can_frames(car, &[bricks(t0 + 100_000, 4.5, 9.0)]));
    let quiet = usb.try_recv(800).await;
    assert!(
        quiet.as_ref().is_none_or(|p| matches!(p, Packet::Publish(x) if x.topic.ends_with("/status"))),
        "{quiet:?}"
    );

    // the next status (10 s on) with more frames: CAN live, as Sentry USB judges it
    for i in 0..30u64 {
        assert!(engine.live_can_frames(car, &[bricks(t0 + 200_000 + i * 400_000, 5.0, 9.0)]));
        tokio::time::sleep(Duration::from_millis(400)).await;
        while let Some(Packet::Publish(p)) = usb.try_recv(5).await {
            readings.on_message(prefix, &p.topic, &p.payload, (accounts::system_clock())());
            statuses.extend(total_frames(prefix, &p));
        }
        if readings.can_live {
            break;
        }
    }
    assert!(readings.can_live, "{readings:?}");
    assert_eq!(readings.min_c, Some(5.0));
    // the status came again 10 s on, with more frames
    assert!(statuses.len() >= 2, "{statuses:?}");
    for w in statuses.windows(2) {
        let gap = w[1].0.duration_since(w[0].0);
        assert!(w[1].1 > w[0].1, "totalFrames rises: {statuses:?}");
        assert!((Duration::from_millis(9_500)..=Duration::from_millis(11_500)).contains(&gap), "every 10 s: {gap:?}");
    }

    // what Sentry USB stops heating on within seconds: the gear (out of Park) and the charge cable (unplugged)
    let t1 = now_us();
    assert!(engine.live_can_frames(car, &gear_and_cable(t1, 1.0, true)));
    let got =
        next_of(&mut all, prefix, &["json/DI_gear", "json/CP_chargeCablePresent", "json/CP_chargeCableState"], 5_000)
            .await;
    let (gear, present, state) = (&got[0], &got[1], &got[2]);
    keys_in_order(&gear.payload, &["name", "message", "bus", "value", "unit", "label", "ts"]);
    assert_eq!(value_and_label(gear), (json!(1), json!("DI_GEAR_P")));
    assert_eq!(value_and_label(present), (json!(1), json!("CABLE_PRESENT")));
    assert_eq!(value_and_label(state), (json!(2), json!("CHARGE_CABLE_CONNECTED")));
    let changed = tokio::time::Instant::now();
    assert!(engine.live_can_frames(car, &gear_and_cable(t1 + 300_000, 4.0, false)));
    let got = next_of(&mut all, prefix, &["json/DI_gear", "json/CP_chargeCablePresent"], 3_000).await;
    let (gear, present) = (&got[0], &got[1]);
    assert_eq!(value_and_label(gear), (json!(4), json!("DI_GEAR_D")));
    assert_eq!(value_and_label(present), (json!(0), json!("CABLE_NOT_PRESENT")));
    assert!(changed.elapsed() < Duration::from_secs(2), "{:?}", changed.elapsed());
    // the temperatures, the gear, the cable and the status are retained (a client that subscribes gets them now)
    for t in [
        "status",
        "json/BMSminPackTemperature",
        "json/BMSmaxPackTemperature",
        "json/DI_gear",
        "json/CP_chargeCablePresent",
        "json/CP_chargeCableState",
        "signal/DI_gear",
    ] {
        assert!(broker.retained(&format!("{prefix}/{t}")).is_some_and(|p| !p.is_empty()), "{t} retained");
    }
    assert_eq!(&broker.retained(&format!("{prefix}/signal/DI_gear")).unwrap()[..], b"DI_GEAR_D");
    let mut fresh = Mqtt::open(&s, None).await;
    assert_eq!(fresh.connect("sentry-usb", &usb_pw, "sentryusb-4").await, 0);
    assert_eq!(fresh.subscribe(&[&format!("{prefix}/json/CP_chargeCablePresent")]).await, vec![0]);
    let m = fresh.message().await;
    assert!(m.retain, "a retained one");
    assert_eq!(value_and_label(&m), (json!(0), json!("CABLE_NOT_PRESENT")));
    // the stream stops: offline, retained, the readings forgotten, the signals' retained topics cleared
    engine.live_can_close(car);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut offline = false;
    while tokio::time::Instant::now() < deadline && !offline {
        let p = usb.message().await;
        readings.on_message(prefix, &p.topic, &p.payload, (accounts::system_clock())());
        offline = p.topic.ends_with("/status") && &p.payload[..] == b"offline";
    }
    assert!(offline);
    assert!(!readings.can_live && readings.min_c.is_none());
    let mut late = Mqtt::open(&s, None).await;
    assert_eq!(late.connect("sentry-usb", &usb_pw, "sentryusb-3").await, 0);
    assert_eq!(late.subscribe(&[&format!("{prefix}/#")]).await, vec![0]);
    let m = late.message().await;
    assert_eq!((m.topic.as_str(), &m.payload[..], m.retain), (&*format!("{prefix}/status"), &b"offline"[..], true));
    assert_eq!(late.try_recv(500).await, None, "nothing else retained");
    task.abort();
}

/// A server with the broker on, Red Car's CAN topics published, and Sentry USB's client subscribed to its status.
struct Publishing {
    s: TestServer,
    engine: Engine,
    car: CarId,
    _dir: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
    admin: Client,
    usb: Mqtt,
    /// The read-only login's password.
    pw: String,
}

async fn publishing() -> Publishing {
    let (s, engine, car, dir) = server().await;
    let task = web::resources::mqtt_broker::spawn(s.app.clone());
    let mut admin = s.admin().await;
    turn_on(&mut admin).await;
    let r = admin
        .put(
            T,
            json!({ "version": 1, "topics": { "enabled": true, "cars": [{ "car": format!("c{car}") }] },
                "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let (_, pw) = add_login(&mut admin, json!({ "name": "Sentry USB", "access": "read" })).await;
    let mut usb = Mqtt::open(&s, None).await;
    assert_eq!(usb.connect("sentry-usb", &pw, "sentryusb-1").await, 0);
    assert_eq!(usb.subscribe(&["sentrymate/red-car/status", "sentrymate/red-car/json/#"]).await, vec![0, 0]);
    assert!(engine.live_can_open(car).is_some());
    Publishing { s, engine, car, _dir: dir, task, admin, usb, pw }
}

/// Frames until a live status (a numeric `totalFrames`) comes: that.
async fn live(engine: &Engine, car: CarId, usb: &mut Mqtt) -> u64 {
    let t = now_us();
    assert!(engine.live_can_frames(car, &[bricks(t, 3.0, 6.0)]));
    let p = next_on(usb, "sentrymate/red-car/status", 5_000).await;
    total_frames("sentrymate/red-car", &p).expect("a live status").1
}

/// A status `offline` comes within `ms` (only live ones before it), and then the connection closes (`closes`) or not.
async fn offline_then(usb: &mut Mqtt, closes: bool, ms: u64) {
    // (a live status may come before it: the 10 s one while the newest frame is not yet 15 s old)
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now()).as_millis() as u64;
        let p = next_on(usb, "sentrymate/red-car/status", left.max(1)).await;
        if &p.payload[..] == b"offline" {
            assert!(!p.retain, "{p:?}");
            break;
        }
        assert!(total_frames("sentrymate/red-car", &p).is_some(), "{p:?}");
    }
    if closes {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            assert!(tokio::time::Instant::now() < deadline, "still open");
            match usb.try_recv(1_000).await {
                None => break,
                Some(Packet::Publish(p)) => assert!(p.payload.is_empty() || p.topic.contains("/json/"), "{p:?}"),
                Some(other) => panic!("{other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn the_status_goes_offline_when_frames_stop_and_when_the_broker_is_turned_off() {
    let Publishing { s, engine, car, _dir, task, mut admin, mut usb, .. } = publishing().await;
    let broker = s.app.service::<BrokerService>().unwrap().broker();
    assert!(live(&engine, car, &mut usb).await >= 1);
    assert!(broker.retained("sentrymate/red-car/json/BMSminPackTemperature").is_some());
    // frames stop (the stream stays open): `offline` once the newest is 15 s old, retained; the values cleared
    offline_then(&mut usb, false, 20_000).await;
    assert_eq!(&broker.retained("sentrymate/red-car/status").unwrap()[..], b"offline");
    assert_eq!(broker.retained("sentrymate/red-car/json/BMSminPackTemperature"), None);
    // frames again: live again, its count from where it was
    assert!(live(&engine, car, &mut usb).await >= 2);
    // the admin turns the broker off: the client is sent `offline` before its connection closes
    let version = admin.get(T).await.json()["version"].clone();
    let r = admin.put(T, json!({ "version": version, "enabled": false, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    offline_then(&mut usb, true, 5_000).await;
    assert!(!broker.enabled() && broker.retained("sentrymate/red-car/status").is_none());
    task.abort();
}

#[tokio::test]
async fn the_status_goes_offline_when_the_server_stops() {
    let Publishing { s, engine, car, _dir, task, mut usb, pw, .. } = publishing().await;
    let svc = s.app.service::<BrokerService>().unwrap();
    assert!(live(&engine, car, &mut usb).await >= 1);
    let mut other = Mqtt::open(&s, None).await;
    assert_eq!(other.connect("sentry-usb", &pw, "sentryusb-2").await, 0);
    assert_eq!(other.subscribe(&["sentrymate/#"]).await, vec![0]);
    // (what the server's stop does before its web port closes: crates/sentry-mate's Side::stop_then)
    assert!(svc.shut_down(Duration::from_secs(3)).await, "every client closed in time");
    offline_then(&mut usb, true, 5_000).await;
    let mut got_offline = false;
    while let Some(p) = other.try_recv(1_000).await {
        if let Packet::Publish(p) = p {
            got_offline |= p.topic == "sentrymate/red-car/status" && &p.payload[..] == b"offline";
        }
    }
    assert!(got_offline, "the reader of everything got it too");
    assert!(!svc.broker().enabled());
    // nothing published after it: the topics are no longer published
    assert!(engine.live_can_frames(car, &[bricks(now_us(), 3.0, 6.0)]));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(svc.broker().retained("sentrymate/red-car/status"), None);
    task.abort();
}

// ---------------------------------------------------------------- a prefix of one's own per car

/// `PUT` the CAN topics' cars (`[car id, prefix or null]`), at the version there is: the answer.
async fn put_cars(admin: &mut Client, cars: &[(CarId, Option<&str>)]) -> web::testkit::Res {
    let version = admin.get(T).await.json()["version"].clone();
    let cars: Vec<Value> = cars.iter().map(|(c, p)| json!({ "car": format!("c{c}"), "prefix": p })).collect();
    admin
        .put(T, json!({ "version": version, "topics": { "enabled": true, "cars": cars }, "confirm_password": ADMIN_PASSWORD }))
        .await
}

#[tokio::test]
async fn a_car_takes_any_prefix_none_overlaps_and_a_reader_gets_only_its_cars() {
    let (s, _e, red, _dir) = server().await;
    let blue = red + 1;
    let mut admin = s.admin().await;
    turn_on(&mut admin).await;
    add_login(&mut admin, json!({ "name": "CAN Bridge", "access": "bridge" })).await;
    // any valid prefix, not only under sentrymate
    let r = put_cars(&mut admin, &[(red, Some("garage/red"))]).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["topics"]["cars"][0]["prefix"], "garage/red");
    // never two cars one within the other, never into a bridge's prefix, never sentrymate itself or an invalid one
    for (cars, why) in [
        (vec![(red, Some("garage/red")), (blue, Some("garage/red/blue"))], "under the other car"),
        (vec![(red, Some("garage")), (blue, Some("garage/blue"))], "over the other car"),
        (vec![(red, Some("garage/red")), (blue, Some("garage/red"))], "the same"),
        (vec![(red, Some("canbridge/red"))], "under the bridge's"),
        (vec![(red, Some("canbridge"))], "the bridge's"),
        (vec![(red, Some("sentrymate"))], "sentrymate itself"),
        (vec![(red, Some("a//b"))], "an empty level"),
        (vec![(red, Some("$SYS/red"))], "starts with $"),
        (vec![(red, Some("/red"))], "starts with /"),
    ] {
        let r = put_cars(&mut admin, &cars).await;
        assert_eq!(r.status, 422, "{why}: {}", r.text());
    }
    assert_eq!(admin.get(T).await.json()["topics"]["cars"][0]["prefix"], "garage/red", "unchanged");
    // a bridge's prefix: never over or under a car's, never sentrymate; under sentrymate when no car is there
    for p in ["garage", "garage/red/x", "garage/red", "sentrymate"] {
        let r = admin
            .post(
                LOGINS,
                json!({ "name": "Other", "access": "bridge", "prefix": p, "confirm_password": ADMIN_PASSWORD }),
            )
            .await;
        assert_eq!(r.status, 422, "{p}: {}", r.text());
    }
    add_login(&mut admin, json!({ "name": "Other bridge", "access": "bridge", "prefix": "sentrymate/blue-car" })).await;
    // Blue Car's default steps around the bridge's prefix
    let r = put_cars(&mut admin, &[(red, None), (blue, None)]).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let cars = r.json()["topics"]["cars"].clone();
    let prefixes: Vec<&str> = cars.as_array().unwrap().iter().map(|c| c["prefix"].as_str().unwrap()).collect();
    assert_eq!(prefixes, ["garage/red", "sentrymate/blue-car-2"], "{cars}");
    // a reader with Red Car's prefix only: Blue Car's topics, the bridges' and everything else refused
    let (reader, pw) =
        add_login(&mut admin, json!({ "name": "Red reader", "access": "read", "read": ["garage/red"] })).await;
    assert_eq!(reader["read"], json!(["garage/red"]));
    let mut r = Mqtt::open(&s, None).await;
    assert_eq!(r.connect(reader["username"].as_str().unwrap(), &pw, "red-1").await, 0);
    assert_eq!(
        r.subscribe(&[
            "garage/red/status",
            "garage/red/#",
            "sentrymate/blue-car-2/status",
            "sentrymate/#",
            "canbridge/#",
            "garage/#",
            "#",
        ])
        .await,
        vec![0, 0, 0x80, 0x80, 0x80, 0x80, 0x80]
    );
    // the default reader reads sentrymate: Blue Car, not Red Car's own prefix
    let (usb, _) = add_login(&mut admin, json!({ "name": "Sentry USB", "access": "read" })).await;
    assert_eq!(usb["read"], json!(["sentrymate"]));
    // the paste for Sentry USB: the first car's prefix its reader (the first one) may read
    let p = admin.get(T).await.json()["paste"]["sentry_usb"].clone();
    assert_eq!((p["prefix"].clone(), p["prefix_readable"].clone()), (json!("garage/red"), json!(true)), "{p}");
}

#[tokio::test]
async fn a_cars_prefix_changed_clears_the_old_topics_and_publishes_under_the_new() {
    let Publishing { s, engine, car, _dir, task, mut admin, mut usb, .. } = publishing().await;
    let broker = s.app.service::<BrokerService>().unwrap().broker();
    assert!(live(&engine, car, &mut usb).await >= 1);
    assert!(broker.retained("sentrymate/red-car/json/BMSminPackTemperature").is_some());
    let r = put_cars(&mut admin, &[(car, Some("sentrymate/garage-red"))]).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // the old status: `offline`, then emptied (a live status may come before)
    loop {
        let p = next_on(&mut usb, "sentrymate/red-car/status", 5_000).await;
        if &p.payload[..] == b"offline" {
            break;
        }
        assert!(total_frames("sentrymate/red-car", &p).is_some(), "{p:?}");
    }
    let p = next_on(&mut usb, "sentrymate/red-car/status", 5_000).await;
    assert!(p.payload.is_empty(), "{p:?}");
    for t in ["status", "json/BMSminPackTemperature", "signal/BMSminPackTemperature"] {
        assert_eq!(broker.retained(&format!("sentrymate/red-car/{t}")), None, "{t}");
    }
    // frames: under the new prefix
    assert_eq!(usb.subscribe(&["sentrymate/garage-red/status"]).await, vec![0]);
    assert!(engine.live_can_frames(car, &[bricks(now_us(), 3.0, 6.0)]));
    let p = next_on(&mut usb, "sentrymate/garage-red/status", 5_000).await;
    assert!(total_frames("sentrymate/garage-red", &p).is_some(), "{p:?}");
    assert!(broker.retained("sentrymate/garage-red/json/BMSminPackTemperature").is_some());
    assert_eq!(broker.retained("sentrymate/red-car/status"), None, "nothing under the old one again");
    task.abort();
}

struct Login {
    id: String,
    username: String,
    password: String,
}

#[tokio::test]
async fn car_controls_login_is_listed_read_only_and_kept_to_its_car() {
    let (s, e, car, _dir) = server().await;
    let c = format!("c{car}");
    let mut admin = s.admin().await;
    // nothing is made while the broker is off, and nothing stored
    let pairing = format!("/api/v1/cars/{c}/control/pairing");
    let start = json!({ "vin": "5YJYGCEK0RF000001", "confirm_password": ADMIN_PASSWORD });
    let r = admin.post(&pairing, start.clone()).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("mqtt_broker_off")), "{}", r.text());
    assert!(!stored(&e));
    turn_on(&mut admin).await;
    let _publishing = web::resources::mqtt_broker::spawn(s.app.clone());
    let (usb, usb_pw) = add_login(&mut admin, json!({ "name": "Sentry USB", "access": "read" })).await;
    let r = admin.post(&pairing, start).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let r = r.json();
    let of = |v: &Value| v.as_str().unwrap().to_string();
    let login = &r["started"]["login"];
    let l = Login { id: of(&login["id"]), username: of(&login["username"]), password: of(&r["password"]) };
    assert_eq!(carlink::enc::car_of_login(&l.username), Some(c.as_str()));
    assert!(l.password.starts_with("smq_") && l.password.len() == 47);
    // listed with its kind and car, never with its password; not what Sentry USB's reader is told to paste
    let view = admin.get(T).await;
    assert!(!view.text().contains(&l.password));
    let v = view.json();
    let row = v["logins"].as_array().unwrap().iter().find(|x| x["id"] == json!(l.id)).unwrap().clone();
    assert_eq!((&row["kind"], &row["car"], &row["access"]), (&json!("carlink"), &json!(c), &json!("carlink")));
    assert_eq!((&row["prefix"], &row["read"]), (&Value::Null, &json!([])));
    assert_eq!((&usb["kind"], &usb["car"]), (&Value::Null, &Value::Null));
    assert_eq!(v["paste"]["sentry_usb"]["username"], "sentry-usb");
    // not changed here
    let pw = json!({ "confirm_password": ADMIN_PASSWORD });
    let r = admin.post(&format!("{LOGINS}/{}/password", l.id), pw.clone()).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("car_control_login")), "{}", r.text());
    let r = admin.delete(&format!("{LOGINS}/{}", l.id), pw.clone()).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("car_control_login")), "{}", r.text());
    // no login and no car gets a prefix there
    for (body, field) in [
        (json!({ "name": "X", "access": "bridge", "prefix": "sentrymate-cmd" }), "prefix"),
        (json!({ "name": "X", "access": "bridge", "prefix": format!("sentrymate-cmd/{c}") }), "prefix"),
        (json!({ "name": "X", "access": "read", "read": ["sentrymate", "sentrymate-cmd"] }), "read"),
        (json!({ "name": "X", "access": "read", "read": ["sentrymate-cmd/c9/req"] }), "read"),
        (json!({ "name": "X", "access": "carlink" }), "access"),
    ] {
        let mut b = body.clone();
        b["confirm_password"] = json!(ADMIN_PASSWORD);
        let r = admin.post(LOGINS, b).await;
        assert_eq!(r.status, 422, "{body}: {}", r.text());
        assert!(r.json().to_string().contains(&format!("\"{field}\"")), "{body}: {}", r.text());
    }
    let version = admin.get(T).await.json()["version"].clone();
    let topics = json!({ "cars": [{ "car": c, "prefix": format!("sentrymate-cmd/{c}") }] });
    let r = admin.put(T, json!({ "version": version, "topics": topics, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 422, "{}", r.text());
    // over TLS on the web port: its commands reach it, what it says reaches Sentry Mate
    let broker = s.app.service::<BrokerService>().unwrap().broker();
    let mut rx = broker.subscribe_internal("sentrymate-cmd");
    let (req, status) = (format!("sentrymate-cmd/{c}/req"), format!("sentrymate-cmd/{c}/status"));
    let mut pi = Mqtt::open(&s, None).await;
    assert_eq!(pi.connect(&l.username, &l.password, "pi-1").await, 0);
    assert_eq!(pi.subscribe(&[&req]).await, vec![0]);
    assert_eq!(broker.publish_internal_qos(&req, Bytes::from_static(b"go"), 1, false, Some(&l.id)).subscribers, 1);
    assert_eq!(&pi.message().await.payload[..], b"go");
    pi.publish(&status, "up", 0, false).await;
    let m = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap().unwrap();
    assert_eq!((m.login_id.as_str(), m.topic.as_str(), &m.payload[..]), (l.id.as_str(), status.as_str(), &b"up"[..]));
    let mut r = Mqtt::open(&s, None).await;
    assert_eq!(r.connect("sentry-usb", &usb_pw, "sentryusb-1").await, 0);
    assert_eq!(r.subscribe(&["sentrymate-cmd/#", &status, "sentrymate/#"]).await, vec![0x80, 0x80, 0]);
    // what it may not: closed, twice within the minute, one audit entry
    pi.send(&Packet::Subscribe { pkid: 9, filters: vec![("sentrymate-cmd/#".into(), 0)] }).await;
    assert_eq!(pi.recv().await, None);
    let mut pi = Mqtt::open(&s, None).await;
    assert_eq!(pi.connect(&l.username, &l.password, "pi-1").await, 0);
    pi.send(&Packet::Publish(Publish {
        dup: false,
        qos: 0,
        retain: true,
        topic: status.clone(),
        pkid: 0,
        payload: Bytes::from_static(b"kept?"),
    }))
    .await;
    assert_eq!(pi.recv().await, None);
    let mut refused = Vec::new();
    for _ in 0..200 {
        let rows = admin.get("/api/v1/audit?limit=500").await.json()["items"].as_array().unwrap().clone();
        refused = rows.into_iter().filter(|r| r["action"] == "car-link-refused").collect();
        if !refused.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    let r0 = &refused[0];
    assert_eq!((&r0["target"], &r0["car"], &r0["account"]), (&json!(format!("car:{c}")), &json!(c), &Value::Null));
    assert!(r0["summary"].as_str().unwrap().contains("sentrymate-cmd/#"), "{r0}");
    // stored with its kind and car, and only the hash of its password; loaded again as it is
    let raw = e.db().setting("mqtt_broker").unwrap().unwrap();
    let st = raw["logins"].as_array().unwrap().iter().find(|x| x["id"] == json!(l.id)).unwrap().clone();
    assert_eq!((&st["kind"], &st["car"]), (&json!("carlink"), &json!(c)));
    assert!(!raw.to_string().contains(&l.password));
    // removed by car control (unpaired): disconnected now, another kind left alone
    let mut pi = Mqtt::open(&s, None).await;
    assert_eq!(pi.connect(&l.username, &l.password, "pi-1").await, 0);
    assert_eq!(admin.delete(&pairing, json!({ "confirm_password": ADMIN_PASSWORD })).await.status, 200);
    assert_eq!(pi.recv().await, None);
    let mut pi = Mqtt::open(&s, None).await;
    assert_eq!(pi.connect(&l.username, &l.password, "pi-1").await, 4);
    assert_eq!(admin.get(T).await.json()["logins"].as_array().unwrap().len(), 1);
}
