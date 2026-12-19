#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Car control's keys and pairing (docs/car-control.md, B): who may, what asks for the password (and the code) again,
//! a whole pairing with the Pi signing in to the built-in broker over TLS, pairing again, the new broker password, the
//! new Pi key, unpairing with the password alone, a pairing that waited too long, and a server without the command key
//! its pairings were made with. Then its settings, the accounts' grants and steps, and the kill switches (F, G): which
//! change asks for what, who may make it, and what is kept. Made-up cars, VINs and keys only.

use bytes::{Bytes, BytesMut};
use carlink::envelope::{self, Kind};
use carlink::keys::Side;
use engine::Engine;
use model::{Car, CarId, VinInfo};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use web::broker::codec::{self, Connect, Packet};
use web::control::pairing::{self, PairState};
use web::control::{perm, settings};
use web::resources::mqtt_broker::BrokerService;
use web::resources::notices::Sources;
use web::testkit::{ADMIN_PASSWORD, Client, Res, TestServer};

const BROKER: &str = "/api/v1/integrations/mqtt-broker";
const VIN: &str = "5YJYGCEK0RF000001";
const MIN: u64 = 60_000;

/// An engine with two made-up cars, and the server over it (its own data folder holds `.carlink/`).
struct Kit {
    s: TestServer,
    engine: Engine,
    car: CarId,
    blue: CarId,
    cert: PathBuf,
    _dir: tempfile::TempDir,
}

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

fn build(e: &Engine, cars: [CarId; 2], cert: &std::path::Path) -> impl FnOnce(web::Builder) -> web::Builder + use<> {
    let (e, cert) = (e.clone(), cert.to_path_buf());
    move |b| {
        b.cars(Arc::new(web::FixedCars(cars.into_iter().collect())))
            .service(Arc::new(e))
            .service(Arc::new(BrokerService::new()))
            .service(Arc::new(web::resources::mqtt::Network { web_port: 8443, upload_port: 8444 }))
            .service(Arc::new(Sources { certificate: Some(cert), ..Sources::default() }))
            .requests_per_minute(1_000_000)
    }
}

impl Kit {
    async fn new() -> Kit {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let car = db.create_car(made_up_car("Red Car")).unwrap().id;
        let blue = db.create_car(made_up_car("Blue Car")).unwrap().id;
        let engine = Engine::new(db, ingest::Store::new(data.join("can"), v), engine::Options::default());
        let cert = dir.path().join("cert.pem");
        let s = TestServer::start_with(build(&engine, [car, blue], &cert)).await;
        std::fs::copy(s.dir.path().join("data/tls/cert.pem"), &cert).unwrap();
        Kit { s, engine, car, blue, cert, _dir: dir }
    }

    /// With the broker turned on, and an admin signed in.
    async fn on() -> (Kit, Client) {
        let k = Kit::new().await;
        let mut admin = k.s.admin().await;
        let r = admin.put(BROKER, json!({ "version": 0, "enabled": true, "confirm_password": ADMIN_PASSWORD })).await;
        assert_eq!(r.status, 200, "{}", r.text());
        (k, admin)
    }

    async fn restart(&mut self) {
        self.s.restart(build(&self.engine, [self.car, self.blue], &self.cert)).await;
        // (as `serve` does)
        web::resources::mqtt_broker::spawn(self.s.app.clone());
        let up = || self.s.app.service::<BrokerService>().unwrap().applied().is_some();
        for _ in 0..200 {
            if up() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the broker did not start");
    }

    fn url(&self) -> String {
        path(self.car)
    }

    fn carlink(&self) -> PathBuf {
        self.s.dir.path().join("data/.carlink")
    }

    fn setting(&self, key: &str) -> Option<Value> {
        self.engine.db().setting(key).unwrap()
    }

    /// What a Pi of these gets from the broker: 0 (it is in), 4 (refused).
    async fn mqtt(&self, login: &(String, String)) -> (u8, Pi) {
        let mut cfg = (*self.s.tls).clone();
        cfg.alpn_protocols = Vec::new();
        let tcp = tokio::net::TcpStream::connect(self.s.addr).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await.unwrap();
        let mut pi = Pi { s: tls, buf: BytesMut::new() };
        let connect = codec::to_bytes(&Packet::Connect(Connect {
            clean: true,
            keepalive: 30,
            // (as every Pi of this car, whichever login it has)
            client_id: format!("smpi-c{}", self.car),
            will: None,
            username: Some(login.0.clone()),
            password: Some(Bytes::copy_from_slice(login.1.as_bytes())),
        }));
        pi.s.write_all(&connect).await.unwrap();
        pi.s.flush().await.unwrap();
        match pi.recv().await {
            Some(Packet::ConnAck { code, .. }) => (code, pi),
            other => panic!("not a CONNACK: {other:?}"),
        }
    }

    /// The audit log's car-control entries, oldest first: code and summary.
    async fn audited(&self, admin: &mut Client) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = admin.get("/api/v1/audit?limit=500").await.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["action"].as_str().unwrap().starts_with("car-link-"))
            .map(|r| {
                assert_eq!(r["target"], json!(format!("car:c{}", self.car)), "{r}");
                (r["action"].as_str().unwrap().into(), r["summary"].as_str().unwrap().into())
            })
            .collect();
        out.reverse();
        out
    }

    async fn codes(&self, admin: &mut Client) -> Vec<String> {
        self.audited(admin).await.into_iter().map(|(c, _)| c).collect()
    }
}

struct Pi {
    s: tokio_rustls::client::TlsStream<tokio::net::TcpStream>,
    buf: BytesMut,
}

impl Pi {
    /// The next packet (`None`: closed).
    async fn recv(&mut self) -> Option<Packet> {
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
        tokio::time::timeout(Duration::from_secs(10), read).await.expect("a packet, or closed")
    }
}

fn path(car: CarId) -> String {
    format!("/api/v1/cars/c{car}/control/pairing")
}

/// A made-up Pi's public key text and fingerprint.
fn pi_key(seed: u8) -> (String, String) {
    let public = carlink::envelope::signing_key(&[seed; 32]).verifying_key().to_bytes();
    (carlink::keys::key_text(Side::Pi, &public), carlink::keys::fingerprint(&public))
}

fn is(r: &Res, status: u16, code: &str) {
    assert_eq!((r.status, r.code().as_deref()), (status, Some(code)), "{}", r.text());
}

fn pw() -> Value {
    json!({ "confirm_password": ADMIN_PASSWORD })
}

/// What pins `key` to the pairing of the broker user `login`.
fn pin_body(login: &str, key: &str) -> Value {
    let print =
        carlink::keys::parse_key_text(Side::Pi, key).map_or_else(|_| "none".into(), |k| carlink::keys::fingerprint(&k));
    json!({
        "pi_key": key, "fingerprint": print, "fingerprint_matches": true, "login": login,
        "confirm_password": ADMIN_PASSWORD,
    })
}

/// A login the broker's page made.
async fn add_login(admin: &mut Client, name: &str) -> (String, String) {
    let body = json!({ "name": name, "access": "read", "confirm_password": ADMIN_PASSWORD });
    let r = admin.post(&format!("{BROKER}/logins"), body).await;
    assert_eq!(r.status, 201, "{}", r.text());
    (r.json()["login"]["username"].as_str().unwrap().into(), r.json()["password"].as_str().unwrap().into())
}

async fn broker_again(admin: &mut Client) {
    let body = json!({ "confirm_password": ADMIN_PASSWORD, "paired_pis": true });
    assert_eq!(admin.delete(BROKER, body).await.status, 200);
    let on = json!({ "version": 0, "enabled": true, "confirm_password": ADMIN_PASSWORD });
    assert_eq!(admin.put(BROKER, on).await.status, 200);
}

/// Starts a pairing: the answer, and the Pi's login.
async fn start(admin: &mut Client, url: &str) -> (Value, (String, String)) {
    let r = admin.post(url, json!({ "vin": VIN, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let v = r.json();
    let login =
        (v["started"]["login"]["username"].as_str().unwrap().to_string(), v["password"].as_str().unwrap().to_string());
    (v, login)
}

async fn pair(admin: &mut Client, url: &str, seed: u8) -> (String, String) {
    let (_, login) = start(admin, url).await;
    let r = admin.put(url, pin_body(&login.0, &pi_key(seed).0)).await;
    assert_eq!((r.status, &r.json()["state"]), (200, &json!("pinned")), "{}", r.text());
    login
}

#[tokio::test]
async fn only_admins_who_see_the_car_and_only_with_the_password() {
    let (k, mut admin) = Kit::on().await;
    let url = k.url();
    let key = pi_key(1).0;
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    let mut other = k.s.admin_of(&mut admin, &[k.blue]).await;
    let mut nobody = k.s.client();
    for (c, status) in [(&mut nobody, 401), (&mut watch, 403), (&mut other, 404)] {
        assert_eq!(c.get(&url).await.status, status);
        for (method, to) in [
            ("POST", url.clone()),
            ("PUT", url.clone()),
            ("DELETE", url.clone()),
            ("POST", format!("{url}/key")),
            ("POST", format!("{url}/password")),
        ] {
            let r = c.request(method, &to, Some(b"{}"), &[("content-type", "application/json")]).await;
            assert!(r.status == status || (status == 401 && r.status == 403), "{method} {to}: {}", r.text());
        }
    }
    // the password again, for every change (said after what is wrong with the rest)
    let vin = json!({ "vin": VIN });
    is(&admin.post(&url, vin.clone()).await, 403, "password_needed");
    let wrong = |mut b: Value| {
        b["confirm_password"] = json!("not the password");
        b
    };
    is(&admin.post(&url, wrong(vin)).await, 403, "wrong_password");
    assert!(k.setting(pairing::KEY).is_none() && !k.carlink().exists(), "nothing made yet");
    let (_, login) = start(&mut admin, &url).await;
    let mut none = pin_body(&login.0, &key);
    none.as_object_mut().unwrap().remove("confirm_password");
    is(&admin.put(&url, none).await, 403, "password_needed");
    is(&admin.put(&url, wrong(pin_body(&login.0, &key))).await, 403, "wrong_password");
    is(&admin.post(&format!("{url}/password"), json!({})).await, 403, "password_needed");
    is(&admin.post(&format!("{url}/password"), wrong(json!({}))).await, 403, "wrong_password");
    is(&admin.delete(&url, json!({})).await, 403, "password_needed");
    is(&admin.delete(&url, wrong(json!({}))).await, 403, "wrong_password");
    assert_eq!(admin.get(&url).await.json()["state"], "awaiting_pi_key", "nothing changed");
}

#[tokio::test]
async fn a_whole_pairing() {
    let (k, mut admin) = Kit::on().await;
    let url = k.url();
    let c = format!("c{}", k.car);
    // before: what reading says, and that it keeps nothing
    let v = admin.get(&url).await.json();
    assert_eq!((&v["state"], &v["sentry_mate"], &v["started"]), (&json!("unpaired"), &Value::Null, &Value::Null));
    assert!(k.setting(pairing::KEY).is_none() && !k.carlink().exists());
    is(&admin.put(&url, pin_body("x", &pi_key(1).0)).await, 409, "pairing_not_started");
    is(&admin.post(&format!("{url}/password"), pw()).await, 409, "not_paired");
    is(&admin.delete(&url, pw()).await, 409, "not_paired");
    // the VIN: needed the first time, whole, and this car's
    for (body, want) in [
        (pw(), "whole VIN"),
        (json!({ "vin": "5YJYGCEK0RF", "confirm_password": ADMIN_PASSWORD }), "17 letters"),
        (json!({ "vin": "7SAYGDEE0PF000001", "confirm_password": ADMIN_PASSWORD }), "not this car's"),
    ] {
        let r = admin.post(&url, body).await;
        assert_eq!(r.status, 422, "{}", r.text());
        assert!(r.text().contains(want) && !r.text().contains("000001"), "{}", r.text());
    }

    // started
    let (v, login) = start(&mut admin, &url).await;
    assert_eq!((&v["state"], &v["pi"]), (&json!("awaiting_pi_key"), &Value::Null));
    assert_eq!(v["vin_h"], json!(carlink::keys::vin_h(VIN).unwrap()));
    assert_eq!(carlink::enc::car_of_login(&login.0), Some(c.as_str()));
    let sm = v["sentry_mate"]["key"].as_str().unwrap();
    let public = carlink::keys::parse_key_text(Side::Sm, sm).unwrap();
    assert_eq!(v["sentry_mate"]["fingerprint"], json!(carlink::keys::fingerprint(&public)));
    assert_eq!(v["sentry_mate"]["kid"], json!(carlink::keys::kid(&public)));
    let ms = |x: &Value| x.as_u64().unwrap();
    assert_eq!(ms(&v["started"]["expires_ms"]) - ms(&v["started"]["started_ms"]), 30 * MIN);
    // what to type on the Pi: the broker's address, and the pin of the certificate's public key (found here by the
    // bytes a P-256 key's SubjectPublicKeyInfo starts with)
    // (the test's certificate names only this machine to itself: no address for a Pi)
    assert_eq!(v["broker"]["url"], Value::Null);
    let pem = std::fs::read_to_string(&k.cert).unwrap();
    let tls = k._dir.path().join("named");
    ingest::server::Identity::load_or_create(&tls, &["nas.example".to_string()], &k.s.app.vault).unwrap();
    std::fs::copy(tls.join("cert.pem"), &k.cert).unwrap();
    assert_eq!(admin.get(&url).await.json()["broker"]["url"], "mqtts://nas.example:8443");
    std::fs::write(&k.cert, &pem).unwrap();
    // a saved host name the certificate leaves out (one of the home network): the addresses still have it
    let version = admin.get("/api/v1/settings").await.json()["version"].clone();
    let r = admin.patch("/api/v1/settings", json!({ "version": version, "host_names": ["nas.lan"] })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(admin.get(&url).await.json()["broker"]["url"], "mqtts://nas.lan:8443");
    let b = admin.get(BROKER).await.json();
    assert_eq!(b["paste"]["sentry_usb"]["url"], "mqtts://nas.lan:8443");
    assert!(!b["hosts"].to_string().contains("nas.lan"), "the certificate's names only: {b}");
    let der = {
        use base64::Engine as _;
        let b: String = pem.lines().skip(1).take_while(|l| !l.starts_with("-----")).collect();
        base64::engine::general_purpose::STANDARD.decode(b).unwrap()
    };
    let head = hex::decode("3059301306072a8648ce3d020106082a8648ce3d03010703420004").unwrap();
    let at = der.windows(head.len()).position(|w| w == head).expect("a P-256 key");
    let pin = {
        use sha2::Digest;
        sha2::Sha256::digest(&der[at..at + 91])
    };
    let shown = v["broker"]["tls_pin"].as_str().unwrap();
    assert_eq!(shown.len(), 95);
    assert_eq!(carlink::enc::parse_spki_pin(shown).map(hex::encode), Some(hex::encode(pin)));
    assert_ne!(admin.get(BROKER).await.json()["certificate"]["sha256"], json!(shown), "not the certificate's hash");
    // the Pi can sign in already; its password is nowhere but in that answer
    let (code, pi) = k.mqtt(&login).await;
    assert_eq!(code, 0);
    let v = admin.get(&url).await;
    assert!(!v.text().contains(&login.1) && !v.text().contains("password"), "{}", v.text());
    assert_eq!(v.json()["started"]["login"]["connected"], json!(true));
    drop(pi);

    // the Pi's key: read first (nothing kept), then pinned
    let (key, print) = pi_key(1);
    let check = format!("{url}/key");
    let r = admin.post(&check, json!({ "pi_key": key })).await;
    assert_eq!((r.status, &r.json()["fingerprint"]), (200, &json!(print)), "{}", r.text());
    for (bad, reason) in
        [(sm.to_string(), "is_sm_key"), (format!(" {key}"), "bad_prefix"), ("spk1:AAAA".into(), "bad_length")]
    {
        let r = admin.post(&check, json!({ "pi_key": bad })).await;
        assert_eq!((r.status, &r.json()["error"]["reason"]), (422, &json!(reason)), "{}", r.text());
        assert_eq!(admin.put(&url, pin_body(&login.0, &bad)).await.status, 422);
    }
    for (field, not) in [("fingerprint_matches", json!(false)), ("fingerprint", json!(pi_key(2).1))] {
        let mut unseen = pin_body(&login.0, &key);
        unseen[field] = not;
        assert_eq!(admin.put(&url, unseen).await.status, 422, "this key's fingerprint was not compared");
    }
    let r = admin.put(&url, pin_body(&login.0, &key)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let v = r.json();
    assert_eq!((&v["state"], &v["started"]), (&json!("pinned"), &Value::Null));
    assert_eq!((&v["pi"]["key"], &v["pi"]["fingerprint"]), (&json!(key), &json!(print)));
    assert_eq!(v["login"]["username"], json!(login.0));
    assert_eq!(k.s.app.control_keys.seq(&c).unwrap(), 0);
    is(&admin.put(&url, pin_body(&login.0, &key)).await, 409, "pairing_not_started");

    // verified: by the Pi of this pairing with the pinned key only
    let now = pairing::paired(&k.s.app, k.car).unwrap().unwrap();
    let another = pairing::Paired { pi_kid: "0011223344556677".into(), ..now.clone() };
    assert!(!pairing::verified(&k.s.app, k.car, &another).await.unwrap());
    assert!(pairing::verified(&k.s.app, k.car, &now).await.unwrap());
    let v = admin.get(&url).await.json();
    assert!(v["state"] == "verified" && v["verified_ms"].is_u64(), "{v}");
    assert!(!pairing::key_mismatch(&k.s.app, k.car, &now).await.unwrap(), "only before it was verified");

    // what is kept: no VIN, no password, no private key in the clear; the entries say both fingerprints
    let kept = format!("{:?}{:?}", k.setting(pairing::KEY), k.setting("mqtt_broker"));
    let said = format!("{:?}", k.audited(&mut admin).await);
    for secret in [VIN, "000001", &login.1, "BEGIN"] {
        assert!(!kept.contains(secret) && !said.contains(secret), "{secret}: {kept} {said}");
    }
    assert!(vault::stream::is_sealed(&std::fs::read(k.carlink().join("command-key")).unwrap()));
    let all = k.audited(&mut admin).await;
    assert_eq!(all.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(), ["car-link-pairing-started", "car-link-paired"]);
    assert!(all[1].1.contains(&print) && all[1].1.contains(&carlink::keys::fingerprint(&public)), "{}", all[1].1);
}

#[tokio::test]
async fn pairing_again_keeps_the_old_one_until_the_new_key_is_pinned() {
    let (k, mut admin) = Kit::on().await;
    let (url, c) = (k.url(), format!("c{}", k.car));
    let old = pair(&mut admin, &url, 1).await;
    assert_eq!(k.s.app.control_keys.with_next_seq(&c, |_, n| n).unwrap(), 1);
    let (_, mut pi) = k.mqtt(&old).await;
    // started (the VIN is known now), twice: the first one's login goes, the pairing's stays
    let r = admin.post(&url, pw()).await;
    assert_eq!((r.status, &r.json()["state"]), (201, &json!("pinned")), "{}", r.text());
    let first = (
        r.json()["started"]["login"]["username"].as_str().unwrap().to_string(),
        r.json()["password"].as_str().unwrap().to_string(),
    );
    assert_eq!(k.mqtt(&first).await.0, 0);
    let (_, new) = start(&mut admin, &url).await;
    assert_eq!(k.mqtt(&first).await.0, 4);
    // a page still open on the first start can't pin its Pi to the second one's login
    is(&admin.put(&url, pin_body(&first.0, &pi_key(2).0)).await, 409, "pairing_changed");
    is(&admin.put(&url, pin_body(&old.0, &pi_key(2).0)).await, 409, "pairing_changed");
    // the replacement Pi connects beside the one paired, with the same client id
    let (code, _new_pi) = k.mqtt(&new).await;
    assert_eq!(code, 0);
    assert_eq!(k.s.app.control_keys.seq(&c).unwrap(), 1, "its numbers go on");
    let v = admin.get(&url).await.json();
    assert_eq!((&v["state"], &v["login"]["connected"]), (&json!("pinned"), &json!(true)));
    // pinned (the Pi kept its key): the old login is cut off now, the numbers start again
    let before = pairing::paired(&k.s.app, k.car).unwrap().unwrap();
    let r = admin.put(&url, pin_body(&new.0, &pi_key(1).0)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // an answer still on its way from the old pairing says nothing of the new one
    assert!(!pairing::verified(&k.s.app, k.car, &before).await.unwrap());
    assert!(!pairing::key_mismatch(&k.s.app, k.car, &before).await.unwrap());
    assert_eq!(admin.get(&url).await.json()["state"], "pinned");
    assert_eq!(pi.recv().await, None);
    assert_eq!((k.mqtt(&old).await.0, k.mqtt(&new).await.0), (4, 0));
    assert_eq!(k.s.app.control_keys.seq(&c).unwrap(), 0);
    let logins = admin.get(BROKER).await.json()["logins"].as_array().unwrap().len();
    assert_eq!(logins, 1);
    // the other car has its own
    let blue = pair(&mut admin, &path(k.blue), 3).await;
    assert_eq!((k.mqtt(&new).await.0, k.mqtt(&blue).await.0), (0, 0));
}

#[tokio::test]
async fn a_new_broker_password_and_a_new_pi_key_keep_the_pairing() {
    let (k, mut admin) = Kit::on().await;
    let (url, c) = (k.url(), format!("c{}", k.car));
    let mut old = pair(&mut admin, &url, 1).await;
    k.s.app.control_keys.with_next_seq(&c, |_, _| ()).unwrap();
    let (_, mut pi) = k.mqtt(&old).await;
    let r = admin.post(&format!("{url}/password"), pw()).await;
    assert_eq!((r.status, &r.json()["username"]), (200, &json!(old.0)), "{}", r.text());
    assert_eq!(pi.recv().await, None, "disconnected now");
    assert_eq!(k.mqtt(&old).await.0, 4);
    let password = r.json()["password"].as_str().unwrap().to_string();
    old.1 = password.clone();
    assert_eq!(k.mqtt(&old).await.0, 0);
    // another key of the Pi: pinned in its place, not verified yet, the login and the numbers kept
    let now = pairing::paired(&k.s.app, k.car).unwrap().unwrap();
    assert!(pairing::key_mismatch(&k.s.app, k.car, &now).await.unwrap());
    assert!(!pairing::key_mismatch(&k.s.app, k.car, &now).await.unwrap(), "said once");
    assert_eq!(admin.get(&url).await.json()["state"], "pi_key_mismatch");
    let mut replace = pin_body("carlink-c9-00000000", &pi_key(2).0);
    replace["replace"] = json!(true);
    is(&admin.put(&url, replace.clone()).await, 409, "pairing_changed");
    replace["login"] = json!(old.0);
    let r = admin.put(&url, replace.clone()).await;
    assert_eq!((r.status, &r.json()["state"]), (200, &json!("pinned")), "{}", r.text());
    assert_eq!(r.json()["pi"]["fingerprint"], json!(pi_key(2).1));
    assert_eq!((k.mqtt(&old).await.0, k.s.app.control_keys.seq(&c).unwrap()), (0, 1));
    // the same one again changes nothing
    let again = admin.put(&url, replace.clone()).await.json();
    assert_eq!(again["pi"], r.json()["pi"]);
    is(&admin.put(&path(k.blue), replace.clone()).await, 409, "not_paired");
    assert_eq!(
        k.codes(&mut admin).await,
        [
            "car-link-pairing-started",
            "car-link-paired",
            "car-link-password-reset",
            "car-link-bad-signature",
            "car-link-pi-key-replaced"
        ]
    );
    assert!(!format!("{:?}", k.audited(&mut admin).await).contains(&password));
    // the broker removed, and turned on again: the login went with it, and its place is not another's
    broker_again(&mut admin).await;
    is(&admin.post(&format!("{url}/password"), pw()).await, 409, "login_removed");
    replace["pi_key"] = json!(pi_key(3).0);
    replace["fingerprint"] = json!(pi_key(3).1);
    is(&admin.put(&url, replace).await, 409, "login_removed");
    // and one started before it was: its Pi could never sign in with the password it was given
    let (_, gone) = start(&mut admin, &url).await;
    broker_again(&mut admin).await;
    let was = k.setting(pairing::KEY);
    is(&admin.put(&url, pin_body(&gone.0, &pi_key(3).0)).await, 409, "login_removed");
    assert_eq!((k.setting(pairing::KEY), k.s.app.control_keys.seq(&c).unwrap()), (was, 1), "nothing changed");
    let (_, unfinished) = start(&mut admin, &url).await;
    k.s.advance(31 * MIN);
    pairing::look(&k.s.app).await.unwrap();
    assert_eq!(k.mqtt(&unfinished).await.0, 4);
}

#[tokio::test]
async fn unpairing_asks_for_the_password_alone_and_the_rest_for_a_code_too() {
    let (k, mut admin) = Kit::on().await;
    let (url, c) = (k.url(), format!("c{}", k.car));
    // two-step sign-in on
    let r = admin.post("/api/v1/me/two-step", json!({})).await;
    let secret = accounts::totp::base32_decode(r.json()["secret"].as_str().unwrap()).unwrap();
    let now = || accounts::totp::code_for_step(&secret, accounts::totp::step_at(k.s.clock_ms.load(Ordering::Relaxed)));
    let r = admin.post("/api/v1/me/two-step/confirm", json!({ "password": ADMIN_PASSWORD, "code": now() })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // each of these needs its own code
    let with = |mut b: Value| {
        k.s.advance(60_000);
        b["confirm_password"] = json!(ADMIN_PASSWORD);
        b["code"] = json!(now());
        b
    };
    let refused = |r: Res| assert!(r.code().as_deref() == Some("wrong_code"), "{}", r.text());
    refused(admin.post(&url, json!({ "vin": VIN, "confirm_password": ADMIN_PASSWORD })).await);
    assert!(k.setting(pairing::KEY).is_none());
    let r = admin.post(&url, with(json!({ "vin": VIN }))).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let login: (String, String) = (
        r.json()["started"]["login"]["username"].as_str().unwrap().into(),
        r.json()["password"].as_str().unwrap().into(),
    );
    let pin = pin_body(&login.0, &pi_key(1).0);
    refused(admin.put(&url, pin.clone()).await);
    let r = admin.put(&url, with(pin)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    refused(admin.post(&format!("{url}/password"), pw()).await);
    // unpaired: no code, and none is taken
    let (code, mut pi) = k.mqtt(&login).await;
    assert_eq!(code, 0);
    assert_eq!(admin.delete(&url, with(json!({}))).await.status, 400);
    let r = admin.delete(&url, pw()).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(pi.recv().await, None, "cut off now");
    assert_eq!(k.mqtt(&login).await.0, 4);
    assert!(k.setting(pairing::KEY).is_none(), "nothing of it kept");
    assert!(k.s.app.control_keys.seq(&c).is_err() && !k.carlink().join(format!("seq-{c}")).exists());
    assert_eq!(admin.get(&url).await.json()["state"], "unpaired");
    assert_eq!(k.codes(&mut admin).await.last().unwrap(), "car-link-removed");
}

/// Someone may have a copy of the server's keys: unpairing every car and pairing again makes the copied key useless.
#[tokio::test]
async fn pairing_after_every_car_was_unpaired_makes_a_new_command_key() {
    let (k, mut admin) = Kit::on().await;
    let (url, other) = (k.url(), path(k.blue));
    let key = || k.s.app.control_keys.command_key().unwrap();
    pair(&mut admin, &url, 1).await;
    pair(&mut admin, &other, 2).await;
    let (copied, actor) = (key(), k.s.app.control_keys.actor(1).unwrap());
    // while a car is paired the key stays: its Sentry USB trusts that one
    ok(admin.delete(&url, pw()).await);
    pair(&mut admin, &url, 1).await;
    assert_eq!(key().kid(), copied.kid());
    assert_eq!(admin.get(&other).await.json()["state"], "pinned");
    // the last one unpaired: the next pairing has a new key
    ok(admin.delete(&url, pw()).await);
    ok(admin.delete(&other, pw()).await);
    let (v, _) = start(&mut admin, &url).await;
    let new = key();
    assert_ne!(new.kid(), copied.kid());
    assert_eq!(v["sentry_mate"]["key"], json!(new.text()), "the one to give the Sentry USB");
    let public = carlink::keys::check_public(new.public()).unwrap();
    let opens = |by: &web::control::keys::CommandKey| {
        let sealed = by.seal(Kind::Req, br#"{"v":1}"#);
        envelope::open(Kind::Req, &sealed, &new.kid(), &public).is_ok()
    };
    assert!(opens(&new) && !opens(&copied), "what the copied key signs is refused");
    // started again, finished, and the other car after it: all with that one
    pair(&mut admin, &url, 1).await;
    pair(&mut admin, &other, 2).await;
    assert_eq!(key().kid(), new.kid());
    assert_eq!(admin.get(&url).await.json()["state"], "pinned");
    assert_eq!(k.s.app.control_keys.actor(1).unwrap(), actor, "the accounts keep their names in the history");
}

#[tokio::test]
async fn a_pairing_not_finished_in_30_minutes_is_removed() {
    let (mut k, mut admin) = Kit::on().await;
    let url = k.url();
    let (_, login) = start(&mut admin, &url).await;
    k.s.advance(29 * MIN);
    assert!(pairing::look(&k.s.app).await.unwrap(), "it waits");
    assert_eq!(k.mqtt(&login).await.0, 0);
    k.s.advance(MIN);
    assert_eq!(admin.get(&url).await.json()["state"], "unpaired", "not shown any more");
    is(&admin.put(&url, pin_body(&login.0, &pi_key(1).0)).await, 409, "pairing_not_started");
    assert_eq!(k.mqtt(&login).await.0, 4);
    assert!(k.setting(pairing::KEY).is_none());
    assert_eq!(k.codes(&mut admin).await, ["car-link-pairing-started", "car-link-removed"]);
    // one that ran out while the server was off: gone at its start
    let (_, login) = start(&mut admin, &url).await;
    k.s.advance(31 * MIN);
    k.restart().await;
    assert_eq!(k.mqtt(&login).await.0, 4);
    assert!(k.setting(pairing::KEY).is_none());
}

#[tokio::test]
async fn without_the_command_key_a_pairing_needs_a_repair() {
    let (mut k, mut admin) = Kit::on().await;
    let (url, c) = (k.url(), format!("c{}", k.car));
    let login = pair(&mut admin, &url, 1).await;
    let blue = pair(&mut admin, &path(k.blue), 2).await;
    // a restart with everything there: as it was
    k.restart().await;
    let mut admin = k.s.sign_in_admin().await;
    assert_eq!(admin.get(&url).await.json()["state"], "pinned");
    assert_eq!((k.mqtt(&login).await.0, k.mqtt(&blue).await.0), (0, 0));
    // the data restored or moved without its `.carlink/`
    std::fs::remove_dir_all(k.carlink()).unwrap();
    k.restart().await;
    let mut admin = k.s.sign_in_admin().await;
    let v = admin.get(&url).await.json();
    assert_eq!((&v["state"], &v["sentry_mate"]), (&json!("needs_repair"), &Value::Null));
    assert_eq!(v["login"]["disabled"], json!(true));
    assert_eq!((k.mqtt(&login).await.0, k.mqtt(&blue).await.0), (4, 4), "neither signs in");
    let list = admin.get(BROKER).await.json();
    assert!(list["logins"].as_array().unwrap().iter().all(|l| l["disabled"] == json!(true)), "{list}");
    let now = pairing::paired(&k.s.app, k.car).unwrap().unwrap();
    assert!(!pairing::verified(&k.s.app, k.car, &now).await.unwrap(), "only pairing again ends it");
    is(&admin.post(&format!("{url}/password"), pw()).await, 409, "needs_repair");
    let mut replace = pin_body(&login.0, &pi_key(2).0);
    replace["replace"] = json!(true);
    is(&admin.put(&url, replace).await, 409, "needs_repair");
    assert!(!k.carlink().exists(), "no key is made by looking");
    // said once for each car, not at every start
    k.restart().await;
    let mut admin = k.s.sign_in_admin().await;
    let rows = admin.get("/api/v1/audit?limit=500").await.json()["items"].clone();
    let said: Vec<&Value> =
        rows.as_array().unwrap().iter().filter(|r| r["action"] == "car-link-needs-repair").collect();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said.iter().all(|r| r["account"].is_null()));
    // paired again: a new key for this car; the other one still needs its own
    let new = pair(&mut admin, &url, 1).await;
    assert_eq!((k.mqtt(&login).await.0, k.mqtt(&new).await.0, k.mqtt(&blue).await.0), (4, 0, 4));
    assert_eq!(admin.get(&path(k.blue)).await.json()["state"], "needs_repair");
    let p = pairing::paired(&k.s.app, k.car).unwrap().unwrap();
    assert_eq!((p.state, p.sm_kid), (PairState::Pinned, k.s.app.control_keys.command_key().unwrap().kid()));
    // its command numbers lost: never counted from the start again by itself
    std::fs::remove_file(k.carlink().join(format!("seq-{c}"))).unwrap();
    k.restart().await;
    assert_eq!(k.mqtt(&new).await.0, 4);
    assert!(k.s.app.control_keys.with_next_seq(&c, |_, _| ()).is_err());
}

#[tokio::test]
async fn a_pairing_that_cannot_be_read_is_left_alone() {
    let (mut k, mut admin) = Kit::on().await;
    let login = pair(&mut admin, &k.url(), 1).await;
    let other = add_login(&mut admin, "Reader").await;
    let was = k.setting(pairing::KEY).unwrap();
    let odd = json!({ "cars": { "c1": { "paired": "from a later version" } } });
    k.engine.db().set_setting(pairing::KEY, odd.clone()).unwrap();
    assert!(pairing::look(&k.s.app).await.is_err());
    assert_eq!(admin.get(&k.url()).await.status, 500);
    assert_eq!(k.setting(pairing::KEY), Some(odd.clone()));
    assert_eq!(k.mqtt(&login).await.0, 0, "its login was not taken for one of no pairing");
    // at a start nothing tells whether it may sign in: it does not (and is not removed), the others do
    let stored = k.setting("mqtt_broker");
    k.restart().await;
    assert_eq!((k.mqtt(&login).await.0, k.mqtt(&other).await.0), (4, 0));
    assert_eq!((k.setting(pairing::KEY), k.setting("mqtt_broker")), (Some(odd), stored));
    // a change of the broker's other settings does not let it in
    let mut admin = k.s.sign_in_admin().await;
    add_login(&mut admin, "Another").await;
    assert_eq!(k.mqtt(&login).await.0, 4);
    // once it can be read: in again
    k.engine.db().set_setting(pairing::KEY, was).unwrap();
    pairing::look(&k.s.app).await.unwrap();
    assert_eq!(k.mqtt(&login).await.0, 0);
}

#[tokio::test]
async fn a_command_key_the_disk_does_not_give_is_not_taken_for_a_missing_one() {
    let (mut k, mut admin) = Kit::on().await;
    let (url, c) = (k.url(), format!("c{}", k.car));
    let login = pair(&mut admin, &url, 1).await;
    for name in ["command-key".to_string(), format!("seq-{c}")] {
        // (a folder in its place: an error, and not that it is missing)
        let (file, aside) = (k.carlink().join(&name), k.carlink().join("aside"));
        std::fs::rename(&file, &aside).unwrap();
        std::fs::create_dir(&file).unwrap();
        k.restart().await;
        assert_eq!(k.mqtt(&login).await.0, 4, "{name}");
        let mut admin = k.s.sign_in_admin().await;
        assert_eq!(admin.get(&url).await.json()["state"], "pinned", "{name}: not taken for lost");
        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(&aside, &file).unwrap();
        assert!(!pairing::look(&k.s.app).await.unwrap());
        assert_eq!(k.mqtt(&login).await.0, 0, "{name}: looked at again");
    }
}

#[tokio::test]
async fn a_car_can_be_paired_again_with_every_login_taken() {
    let (k, mut admin) = Kit::on().await;
    let url = k.url();
    pair(&mut admin, &url, 1).await;
    for i in 2..=16 {
        add_login(&mut admin, &format!("Reader {i}")).await;
    }
    let vin = json!({ "vin": VIN, "confirm_password": ADMIN_PASSWORD });
    is(&admin.post(&path(k.blue), vin).await, 409, "too_many_logins");
    start(&mut admin, &url).await;
    let new = pair(&mut admin, &url, 2).await;
    assert_eq!(k.mqtt(&new).await.0, 0);
    assert_eq!(admin.get(BROKER).await.json()["logins"].as_array().unwrap().len(), 16);
}

// ---- the settings, the grants and the steps (docs/car-control.md, F and G)

const SETTINGS: &str = "/api/v1/settings/car-control";
const OWN: &str = "/api/v1/account/car-control";
const ALL_OFF: &str = "/api/v1/car-control/off";
/// Of the admins [`TestServer::admin_of`] and [`TestServer::admin_named`] make.
const OTHER_PASSWORD: &str = "a long enough password here";

fn off_path(car: CarId) -> String {
    format!("/api/v1/cars/c{car}/control/off")
}

fn rights(account: &str) -> String {
    format!("/api/v1/accounts/{account}/car-control")
}

fn ok(r: Res) -> Value {
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()
}

/// `body` with the version `path` answers now and the admin's password.
async fn fresh(c: &mut Client, path: &str, mut body: Value) -> Value {
    body["version"] = ok(c.get(path).await)["version"].clone();
    body["confirm_password"] = json!(ADMIN_PASSWORD);
    body
}

async fn put_now(c: &mut Client, path: &str, body: Value) -> Res {
    let body = fresh(c, path, body).await;
    c.put(path, body).await
}

async fn account_id(admin: &mut Client, name: &str) -> String {
    let all = admin.get("/api/v1/accounts").await.json();
    let found = all["items"].as_array().unwrap().iter().find(|a| a["name"] == name).unwrap();
    found["id"].as_str().unwrap().to_string()
}

/// One entry of the audit log.
#[derive(Debug)]
struct Said {
    code: String,
    target: String,
    car: Value,
    summary: String,
}

impl Kit {
    fn slug(&self) -> String {
        format!("c{}", self.car)
    }

    fn control(&self) -> Value {
        self.setting(settings::KEY).unwrap_or(Value::Null)
    }

    /// The car's entry of `GET /settings/car-control`.
    async fn shown(&self, c: &mut Client) -> Value {
        let v = ok(c.get(SETTINGS).await);
        v["cars"].as_array().unwrap().iter().find(|x| x["car"] == json!(self.slug())).cloned().unwrap()
    }

    /// The car paired, and its control on with the groups security, access and comfort.
    async fn in_use(&self, admin: &mut Client) {
        pair(admin, &self.url(), 1).await;
        let car = json!({ "enabled": true, "groups": ["security", "access", "comfort"] });
        ok(put_now(admin, SETTINGS, json!({ "enabled": true, "cars": { self.slug(): car } })).await);
    }

    /// The audit log's `car-control-` entries, oldest first.
    async fn control_audit(&self, admin: &mut Client) -> Vec<Said> {
        let rows = admin.get("/api/v1/audit?limit=500").await.json()["items"].clone();
        let text = |v: &Value| v.as_str().unwrap().to_string();
        let said = |r: &Value| Said {
            code: text(&r["action"]),
            target: text(&r["target"]),
            car: r["car"].clone(),
            summary: text(&r["summary"]),
        };
        let of = |r: &&Value| r["action"].as_str().unwrap().starts_with("car-control-");
        rows.as_array().unwrap().iter().rev().filter(of).map(said).collect()
    }
}

/// A change whose headers are with the server (it passed the guard and waits for the body), and the body sent only
/// after that.
struct Held(tokio_rustls::client::TlsStream<tokio::net::TcpStream>, Vec<u8>);

impl Held {
    async fn start(k: &Kit, c: &Client, method: &str, path: &str, body: &Value) -> Held {
        let tcp = tokio::net::TcpStream::connect(k.s.addr).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let mut tls = tokio_rustls::TlsConnector::from(k.s.tls.clone()).connect(name, tcp).await.unwrap();
        let body = serde_json::to_vec(body).unwrap();
        let cookies: Vec<String> = c.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nX-Sentry-Mate: 1\r\nCookie: {}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nExpect: 100-continue\r\n\r\n",
            cookies.join("; "),
            body.len()
        );
        tls.write_all(head.as_bytes()).await.unwrap();
        // (asked for once the handler reads the body: the guard is past)
        let mut go = [0u8; 25];
        tokio::time::timeout(Duration::from_secs(10), tls.read_exact(&mut go)).await.unwrap().unwrap();
        assert_eq!(&go, b"HTTP/1.1 100 Continue\r\n\r\n");
        Held(tls, body)
    }

    async fn answer(mut self) -> (u16, String) {
        self.0.write_all(&self.1).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(20), self.0.read_to_end(&mut out)).await.unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        (text.split(' ').nth(1).unwrap().parse().unwrap(), text)
    }

    /// Sends the body and goes away after `wait`.
    async fn leave(mut self, wait: Duration) {
        self.0.write_all(&self.1).await.unwrap();
        self.0.flush().await.unwrap();
        tokio::time::sleep(wait).await;
    }
}

/// Two-step sign-in turned on for the admin; each call of what it gives is a code not used yet.
async fn two_step<'a>(k: &'a Kit, admin: &mut Client) -> impl Fn() -> String + 'a {
    let r = admin.post("/api/v1/me/two-step", json!({})).await;
    let secret = accounts::totp::base32_decode(r.json()["secret"].as_str().unwrap()).unwrap();
    let next = move || {
        k.s.advance(60_000);
        accounts::totp::code_for_step(&secret, accounts::totp::step_at(k.s.clock_ms.load(Ordering::Relaxed)))
    };
    let r = admin.post("/api/v1/me/two-step/confirm", json!({ "password": ADMIN_PASSWORD, "code": next() })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    next
}

#[tokio::test]
async fn control_is_off_until_a_paired_car_is_turned_on() {
    let (k, mut admin) = Kit::on().await;
    let c = k.slug();
    // reading it all writes nothing, and says what could be turned on
    let v = ok(admin.get(SETTINGS).await);
    assert_eq!((&v["enabled"], &v["can_turn_on"]), (&json!(false), &json!(true)));
    assert_eq!(v["cars"].as_array().unwrap().len(), 2);
    let groups: Vec<&str> = v["groups"].as_array().unwrap().iter().map(|g| g["group"].as_str().unwrap()).collect();
    assert!(groups.contains(&"schedules") && !groups.contains(&"basic") && !groups.contains(&"system"), "{groups:?}");
    let car = k.shown(&mut admin).await;
    assert_eq!((&car["pairing"], &car["enabled"], &car["groups"]), (&json!("unpaired"), &json!(false), &json!([])));
    let me = account_id(&mut admin, web::testkit::ADMIN).await;
    ok(admin.get(OWN).await);
    ok(admin.get(&rights(&me)).await);
    // off when it is off: nothing is written either
    ok(admin.post(ALL_OFF, pw()).await);
    ok(admin.post(&off_path(k.car), pw()).await);
    assert!(k.setting(settings::KEY).is_none());
    assert!(k.control_audit(&mut admin).await.is_empty());

    // a car that is not paired can't be turned on
    let on = json!({ "cars": { c.clone(): { "enabled": true } } });
    is(&put_now(&mut admin, SETTINGS, on).await, 409, "not_paired");
    assert!(k.setting(settings::KEY).is_none());
    pair(&mut admin, &k.url(), 1).await;
    assert_eq!(k.shown(&mut admin).await["enabled"], json!(false), "pairing turns nothing on");
    let car = json!({ "enabled": true, "groups": ["comfort"], "verbs_off": ["defrost-max"], "min": { "code": true } });
    let v = ok(put_now(&mut admin, SETTINGS, json!({ "enabled": true, "cars": { c.clone(): car } })).await);
    assert_eq!(v["enabled"], json!(true));
    let car = k.shown(&mut admin).await;
    assert_eq!((&car["groups"], &car["pairing"]), (&json!(["comfort"]), &json!("pinned")));
    assert_eq!(car["min"], json!({ "password": false, "code": true }));
    assert_eq!((&car["remote_start"], &car["car_code"]), (&json!(false), &json!(false)));
    assert_eq!(car["who"][0]["role"], json!("admin"));
    assert_eq!(car["who"][0]["steps"], json!({ "password": false, "code": true, "car_code": false, "slot": false }));
    let said = k.control_audit(&mut admin).await;
    let codes: Vec<(&str, &str)> = said.iter().map(|s| (s.code.as_str(), s.target.as_str())).collect();
    let target = format!("car:{c}");
    assert_eq!(codes, [("car-control-switched", "settings:car_control"), ("car-control-changed", &*target)]);
    assert!(said[1].summary.contains("control on") && said[1].summary.contains("comfort"), "{said:?}");

    // the same again is no change
    let before = k.control();
    ok(put_now(&mut admin, SETTINGS, json!({ "enabled": true })).await);
    assert_eq!((k.control(), k.control_audit(&mut admin).await.len()), (before, 2));

    // unpaired and paired again: off until it is turned on again
    assert_eq!(admin.delete(&k.url(), pw()).await.status, 200);
    pair(&mut admin, &k.url(), 2).await;
    assert_eq!(k.shown(&mut admin).await["enabled"], json!(false));
    // with everything back at its default, nothing is kept
    let none = json!({ "groups": [], "verbs_off": [], "min": { "code": false } });
    ok(put_now(&mut admin, SETTINGS, json!({ "enabled": false, "cars": { c: none } })).await);
    assert!(k.setting(settings::KEY).is_none());
}

#[tokio::test]
async fn what_the_settings_refuse() {
    let (k, mut admin) = Kit::on().await;
    let c = k.slug();
    k.in_use(&mut admin).await;
    let before = k.control();
    for (car, field) in [
        (json!({ "groups": ["basic"] }), "groups"),
        (json!({ "groups": "comfort" }), "groups"),
        (json!({ "verbs_off": ["ping"] }), "verbs_off"),
        (json!({ "enabled": 1 }), "enabled"),
        (json!({ "auto_off": "takeover" }), "auto_off"),
        (json!({ "min": { "pin": true } }), "min.pin"),
        (json!({ "grants": {} }), "grants"),
    ] {
        let r = put_now(&mut admin, SETTINGS, json!({ "cars": { c.clone(): car } })).await;
        is(&r, 400, "bad_input");
        let key = format!("cars.{c}.{field}");
        assert!(r.json()["error"]["fields"].get(&key).is_some(), "{key}: {}", r.text());
    }
    is(&put_now(&mut admin, SETTINGS, json!({ "cars": { "c99": {} } })).await, 404, "no_such_car");
    is(&admin.put(SETTINGS, json!({ "enabled": false, "confirm_password": ADMIN_PASSWORD })).await, 400, "bad_input");
    assert_eq!(k.control(), before);
    let old = fresh(&mut admin, SETTINGS, json!({ "cars": { c.clone(): { "remote_start": true } } })).await;
    ok(put_now(&mut admin, SETTINGS, json!({ "cars": { c.clone(): { "key_mgmt": true } } })).await);
    is(&admin.put(SETTINGS, old).await, 409, "stale_version");
    // a setting that can't be read is said, and not written over
    k.engine.db().set_setting(settings::KEY, json!({ "cars": 3 })).unwrap();
    assert_eq!(admin.get(SETTINGS).await.status, 500);
    assert_eq!(admin.post(ALL_OFF, pw()).await.status, 500);
    // (nor does it stop the accounts' page)
    k.s.watch(&mut admin, &[k.car]).await;
    assert_eq!(k.control(), json!({ "cars": 3 }));
}

#[tokio::test]
async fn car_control_takes_no_token_and_no_watch_account() {
    let (k, mut admin) = Kit::on().await;
    k.in_use(&mut admin).await;
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    let mut other = k.s.admin_of(&mut admin, &[k.blue]).await;
    let mut nobody = k.s.client();
    let of_watch = rights(&account_id(&mut admin, web::testkit::WATCH).await);
    let (c, off, pairing) = (k.slug(), off_path(k.car), k.url());
    // a token, beside a good cookie too
    for path in [SETTINGS, OWN, of_watch.as_str(), pairing.as_str()] {
        is(&admin.request("GET", path, None, &[("Authorization", "Bearer x")]).await, 401, "session_only");
        is(&admin.get(&format!("{path}?token=x")).await, 401, "session_only");
        is(&admin.get(&format!("{path}?token=")).await, 401, "session_only");
        is(&nobody.get(path).await, 401, "not_signed_in");
    }
    for path in [ALL_OFF, off.as_str()] {
        is(&admin.post(&format!("{path}?token=x"), pw()).await, 401, "session_only");
        is(&watch.post(path, json!({ "confirm_password": web::testkit::WATCH_PASSWORD })).await, 403, "not_allowed");
    }
    for path in [SETTINGS, of_watch.as_str()] {
        is(&watch.get(path).await, 403, "not_allowed");
        is(&watch.put(path, json!({ "version": 1 })).await, 403, "not_allowed");
    }
    // an account with no control role has no steps to set
    let steps = json!({ "steps": { "password": true }, "confirm_password": web::testkit::WATCH_PASSWORD });
    assert_eq!(ok(watch.get(OWN).await)["cars"], json!([]));
    is(&watch.put(OWN, steps).await, 403, "not_allowed");

    // an admin of other cars: this one is not there
    let v = ok(other.get(SETTINGS).await);
    assert_eq!((v["cars"].as_array().unwrap().len(), &v["can_turn_on"]), (1, &json!(false)));
    assert_eq!(v["outside_password"], json!(true));
    assert!(!v.to_string().contains(&format!("\"{c}\"")), "{v}");
    is(&other.post(&off, json!({ "confirm_password": OTHER_PASSWORD })).await, 404, "no_such_car");
    let mut body = json!({ "version": v["version"], "confirm_password": OTHER_PASSWORD });
    body["cars"] = json!({ c.clone(): { "enabled": false } });
    is(&other.put(SETTINGS, body.clone()).await, 404, "no_such_car");
    is(&other.get(&of_watch).await, 404, "no_such_account");
    is(&other.put(&of_watch, body).await, 404, "no_such_account");
    // theirs to turn off for every car, not on again
    ok(other.post(ALL_OFF, json!({ "confirm_password": OTHER_PASSWORD })).await);
    let version = ok(other.get(SETTINGS).await)["version"].clone();
    let on = json!({ "version": version, "enabled": true, "confirm_password": OTHER_PASSWORD });
    is(&other.put(SETTINGS, on).await, 403, "not_allowed");
    assert_eq!(k.control()["enabled"], json!(false));
}

#[tokio::test]
async fn off_needs_the_password_and_on_the_code_too() {
    let (k, mut admin) = Kit::on().await;
    let (c, off) = (k.slug(), off_path(k.car));
    k.in_use(&mut admin).await;
    k.s.watch(&mut admin, &[k.car]).await;
    let driver = rights(&account_id(&mut admin, web::testkit::WATCH).await);
    let code = two_step(&k, &mut admin).await;
    // without the password, or with a wrong one: never
    for path in [ALL_OFF, off.as_str()] {
        is(&admin.post(path, json!({})).await, 403, "password_needed");
        is(&admin.post(path, json!({ "confirm_password": "not it" })).await, 403, "wrong_password");
    }
    for path in [SETTINGS, driver.as_str()] {
        let mut b = fresh(&mut admin, path, json!({})).await;
        b.as_object_mut().unwrap().remove("confirm_password");
        is(&admin.put(path, b).await, 403, "password_needed");
    }
    is(&admin.put(OWN, json!({ "steps": { "password": true } })).await, 403, "password_needed");

    let car = |p: Value| json!({ "cars": { c.clone(): p } });
    let grant = json!({ "role": "driver", "groups": ["comfort"], "t2": true, "min": { "password": true } });
    // (where, what asks for the password alone, what allows more or protects less and asks for the code too)
    let steps: Vec<(&str, Value, Value)> = vec![
        (SETTINGS, json!({ "enabled": false }), json!({ "enabled": true })),
        (SETTINGS, car(json!({ "enabled": false })), car(json!({ "enabled": true }))),
        (SETTINGS, car(json!({ "groups": ["comfort"] })), car(json!({ "groups": ["comfort", "access"] }))),
        (SETTINGS, car(json!({ "verbs_off": ["honk"] })), car(json!({ "verbs_off": [] }))),
        (SETTINGS, car(json!({ "min": { "password": true } })), car(json!({ "min": { "password": false } }))),
        (SETTINGS, car(json!({ "car_code": true })), car(json!({ "car_code": false }))),
        (OWN, json!({ "steps": { "password": true } }), json!({ "steps": { "password": false } })),
        (OWN, json!({ "steps": { "code": true } }), json!({ "steps": { "code": false } })),
        (&driver, car(json!({ "role": "none" })), car(grant.clone())),
        (&driver, car(json!({ "role": "driver", "min": { "password": true } })), car(grant)),
    ];
    for (path, less, more) in steps {
        let with = |v: &Value, b: &Value, code: Option<String>| {
            let mut b = b.clone();
            b["confirm_password"] = json!(ADMIN_PASSWORD);
            if path != OWN {
                b["version"] = v["version"].clone();
            }
            if let Some(code) = code {
                b["code"] = json!(code);
            }
            b
        };
        let v = ok(admin.get(path).await);
        ok(admin.put(path, with(&v, &less, None)).await);
        let (v, kept) = (ok(admin.get(path).await), k.control());
        is(&admin.put(path, with(&v, &more, None)).await, 401, "wrong_code");
        assert_eq!(k.control(), kept, "{more}");
        ok(admin.put(path, with(&v, &more, Some(code()))).await);
        assert_ne!(k.control(), kept, "{more}");
    }
    // the kill switches: the password alone, and no code is taken
    is(&admin.post(&off, json!({ "confirm_password": ADMIN_PASSWORD, "code": code() })).await, 400, "bad_input");
    assert_eq!(ok(admin.post(&off, pw()).await)["enabled"], json!(false));
    assert_eq!(ok(admin.post(ALL_OFF, pw()).await)["enabled"], json!(false));
    let kept = k.control();
    assert_eq!((&kept["enabled"], &kept["cars"][&c]["enabled"]), (&json!(false), &json!(false)));
    let said = k.control_audit(&mut admin).await;
    let last: Vec<&str> = said.iter().rev().take(2).map(|r| r.code.as_str()).collect();
    assert_eq!(last, ["car-control-switched", "car-control-changed"]);
    assert!(!format!("{said:?}").contains(ADMIN_PASSWORD), "{said:?}");
}

/// Without the broker no command reaches a car any more: that is said before the password is asked for or a code is used.
#[tokio::test]
async fn a_broker_with_a_paired_sentry_usb_goes_only_once_that_was_said() {
    let (k, mut admin) = Kit::on().await;
    pair(&mut admin, &k.url(), 1).await;
    let next = two_step(&k, &mut admin).await;
    let car = async |admin: &mut Client| {
        let v = ok(admin.get(SETTINGS).await);
        (v["broker_on"].clone(), v["cars"][0]["login_ok"].clone(), v["cars"][1]["login_ok"].clone())
    };
    assert_eq!(car(&mut admin).await, (json!(true), json!(true), Value::Null));
    let code = next();
    let body = |more: Value| {
        let mut b = json!({ "confirm_password": ADMIN_PASSWORD, "code": code });
        b.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        b
    };
    is(&admin.delete(BROKER, body(json!({}))).await, 409, "paired_pis");
    is(&admin.delete(BROKER, body(json!({ "paired_pis": false }))).await, 409, "paired_pis");
    is(&admin.delete(BROKER, json!({ "confirm_password": "not the password" })).await, 409, "paired_pis");
    assert_eq!(car(&mut admin).await.0, json!(true), "it is still on");
    // (the same code: none of those used it)
    ok(admin.delete(BROKER, body(json!({ "paired_pis": true }))).await);
    assert_eq!(car(&mut admin).await, (json!(false), json!(false), Value::Null));
    // the broker alone again does not bring the login back
    let on = json!({ "version": 0, "enabled": true, "confirm_password": ADMIN_PASSWORD, "code": next() });
    ok(admin.put(BROKER, on).await);
    assert_eq!(car(&mut admin).await, (json!(true), json!(false), Value::Null));
}

/// Turned on or off for every car is about no car: an admin of some cars reads it too, under the filter of its own.
#[tokio::test]
async fn car_control_has_an_audit_filter_of_its_own() {
    let (k, mut admin) = Kit::on().await;
    k.in_use(&mut admin).await;
    let mut some = k.s.admin_named(&mut admin, "second", &[k.car]).await;
    for c in [&mut admin, &mut some] {
        let v = ok(c.get("/api/v1/audit?group=car-control&limit=500").await);
        let codes: Vec<&str> = v["items"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
        for code in ["car-control-switched", "car-control-changed", "car-link-paired"] {
            assert!(codes.contains(&code), "{code}: {codes:?}");
        }
        assert!(codes.iter().all(|c| c.starts_with("car-")), "{codes:?}");
    }
}

#[tokio::test]
async fn what_the_schedules_tab_opens_with() {
    let (k, mut admin) = Kit::on().await;
    let c = k.slug();
    k.in_use(&mut admin).await;
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    let path = rights(&account_id(&mut admin, web::testkit::WATCH).await);
    let now = k.s.clock_ms.load(Ordering::Relaxed);
    for (group, grant, want, admins) in [
        (false, "edit", "none", "none"), // the car's group is off: nobody has the tab
        (true, "edit", "edit", "edit"),
        (true, "view", "view", "edit"),
        (true, "none", "none", "edit"),
    ] {
        let groups = if group { json!(["comfort", "schedules"]) } else { json!(["comfort"]) };
        ok(put_now(&mut admin, SETTINGS, json!({ "cars": { c.clone(): { "groups": groups } } })).await);
        let g = json!({ "role": "driver", "groups": ["comfort"], "sched": grant, "expires_ms": now + 60 * MIN });
        ok(put_now(&mut admin, &path, json!({ "cars": { c.clone(): g } })).await);
        assert_eq!(ok(watch.get(OWN).await)["cars"][0]["sched"], json!(want), "{group} {grant}");
        assert_eq!(ok(admin.get(OWN).await)["cars"][0]["sched"], json!(admins), "{group} {grant}");
    }
    let g = json!({ "role": "driver", "groups": ["comfort"], "sched": "view", "expires_ms": now + 60 * MIN });
    ok(put_now(&mut admin, &path, json!({ "cars": { c.clone(): g } })).await);
    k.s.advance(61 * MIN);
    let after = ok(watch.get(OWN).await);
    assert!(after["cars"].as_array().unwrap().iter().all(|x| x["sched"] == json!("none")), "it ended: {after}");
}

#[tokio::test]
async fn a_drivers_grant() {
    let (k, mut admin) = Kit::on().await;
    let c = k.slug();
    k.in_use(&mut admin).await;
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    let me = rights(&account_id(&mut admin, web::testkit::ADMIN).await);
    let id = account_id(&mut admin, web::testkit::WATCH).await;
    let path = rights(&id);
    let v = ok(admin.get(&path).await);
    assert_eq!((&v["account"], &v["admin"], &v["own"]), (&json!(id), &json!(false), &json!(false)));
    assert_eq!(v["cars"].as_array().unwrap().len(), 1, "only the car both see");
    assert_eq!((&v["cars"][0]["role"], &v["cars"][0]["grant"]), (&Value::Null, &Value::Null));
    let for_car = |g: Value| json!({ "cars": { c.clone(): g } });

    let now = k.s.clock_ms.load(Ordering::Relaxed);
    for (g, field) in [
        (json!({}), "role"),
        (json!({ "role": "admin" }), "role"),
        (json!({ "role": "driver", "groups": ["software"] }), "groups"),
        (json!({ "role": "driver", "groups": ["schedules"] }), "groups"),
        (json!({ "role": "driver", "allow": ["remote-start"] }), "allow"),
        (json!({ "role": "driver", "allow": ["sched-add"] }), "allow"),
        (json!({ "role": "driver", "cc_slot": "1a2b3c4d" }), "cc_slot"),
        (json!({ "role": "driver", "expires_ms": now }), "expires_ms"),
        (json!({ "role": "driver", "by": "a9" }), "by"),
        (json!({ "role": "viewer", "sched": "edit" }), "sched"),
        (json!({ "role": "viewer", "t2": true }), "role"),
        (json!({ "role": "none", "t2": true }), "t2"),
    ] {
        let r = put_now(&mut admin, &path, for_car(g)).await;
        is(&r, 400, "bad_input");
        assert!(r.json()["error"]["fields"].get(format!("cars.{c}.{field}")).is_some(), "{field}: {}", r.text());
    }
    // a car the account does not see, one's own rights, another's slot, and an admin's grant
    let g = json!({ "role": "driver", "groups": ["comfort"] });
    let blue = format!("c{}", k.blue);
    is(&put_now(&mut admin, &path, json!({ "cars": { blue: g.clone() } })).await, 404, "no_such_car");
    is(&put_now(&mut admin, &me, for_car(g.clone())).await, 403, "not_allowed");
    is(&put_now(&mut admin, &path, json!({ "admin_cc": { c.clone(): "cc-1a2b3c4d" } })).await, 403, "not_allowed");
    is(&admin.get(&rights("a99")).await, 404, "no_such_account");
    k.s.admin_named(&mut admin, "second", &[k.car]).await;
    let second = rights(&account_id(&mut admin, "second").await);
    is(&put_now(&mut admin, &second, for_car(g)).await, 422, "invalid");

    let g = json!({
        "role": "driver", "groups": ["comfort", "security"], "deny": ["guest-mode"], "t2": true, "sched": "view",
        "min": { "code": true }, "expires_ms": now + 60 * MIN, "cc_slot": "cc-1a2b3c4d",
    });
    let v = ok(put_now(&mut admin, &path, for_car(g.clone())).await);
    let car = &v["cars"][0];
    assert_eq!((&car["role"], &car["on"], &car["grant"]["t2"]), (&json!("driver"), &json!(true), &json!(true)));
    assert_eq!(car["pairing"], ok(admin.get(SETTINGS).await)["cars"][0]["pairing"], "how its pairing stands");
    assert!(car["pairing"].as_str().is_some_and(|p| p != "unpaired"), "{car}");
    assert_eq!(car["steps"], json!({ "password": false, "code": true, "car_code": false, "slot": true }));
    let kept = k.control();
    ok(put_now(&mut admin, &path, for_car(g)).await);
    assert_eq!(k.control(), kept, "the same again: not even a new date");
    // the driver sees what an admin asks of them, and adds to it
    let own = ok(watch.get(OWN).await);
    let want = json!([{ "car": c, "role": "driver", "min": { "password": false, "code": true }, "car_code": false,
                        "sched": "none", "paired": true, "risky": true }]);
    assert_eq!((&own["cars"], &own["two_step"]), (&want, &json!(false)));
    let mine = |s: Value| json!({ "steps": s, "confirm_password": web::testkit::WATCH_PASSWORD });
    is(&watch.put(OWN, mine(json!({ "code": true }))).await, 422, "invalid");
    is(&watch.put(OWN, mine(json!({ "car_code": true }))).await, 400, "bad_input");
    is(&watch.put(OWN, json!({ "confirm_password": web::testkit::WATCH_PASSWORD })).await, 400, "bad_input");
    let own = ok(watch.put(OWN, mine(json!({ "password": true }))).await);
    assert_eq!(own["steps"], json!({ "password": true, "code": false }));
    let s = settings::load(&k.engine).unwrap();
    let asked = perm::risky_steps(&s, perm::Who { id: &id, admin: false, sees: true }, &c, false, false);
    assert!(asked.password && asked.code && asked.slot.as_deref() == Some("cc-1a2b3c4d"), "{asked:?}");

    // it ends by itself, and stays to be given again
    k.s.advance(61 * MIN);
    let v = ok(admin.get(&path).await);
    assert_eq!((&v["cars"][0]["role"], &v["cars"][0]["grant"]["role"]), (&Value::Null, &json!("driver")));
    let shown = k.shown(&mut admin).await;
    let row = shown["who"].as_array().unwrap().iter().find(|w| w["account"] == json!(id)).unwrap();
    assert_eq!((&row["role"], &row["grant"]["t2"]), (&Value::Null, &json!(true)));
    ok(put_now(&mut admin, &path, for_car(json!({ "role": "none" }))).await);
    assert_eq!(k.control()["cars"][&c]["grants"], json!({}));

    let said = k.control_audit(&mut admin).await;
    let of = |code: &str| said.iter().filter(|r| r.code == code).collect::<Vec<_>>();
    let grants = of("car-control-grant-changed");
    assert_eq!(grants.len(), 2, "{said:?}");
    assert!(grants.iter().all(|r| r.target == format!("account:{id}") && r.car == json!(c)), "{said:?}");
    assert!(grants[0].summary.contains("from nothing to driver (groups: comfort, security)"), "{}", grants[0].summary);
    assert!(grants[1].summary.ends_with("to nothing."), "{}", grants[1].summary);
    let steps = of("car-control-steps-changed");
    assert_eq!((steps.len(), steps[0].target.as_str()), (1, &*format!("account:{id}")));
    assert!(!format!("{said:?}").contains("1a2b3c4d"), "no slot in the log");
}

#[tokio::test]
async fn an_admins_own_car_code_slot() {
    let (k, mut admin) = Kit::on().await;
    let c = k.slug();
    k.in_use(&mut admin).await;
    let me = rights(&account_id(&mut admin, web::testkit::ADMIN).await);
    let slot = |s: Value| json!({ "admin_cc": { c.clone(): s } });
    is(&put_now(&mut admin, &me, slot(json!("cc-xyz"))).await, 400, "bad_input");
    let v = ok(put_now(&mut admin, &me, slot(json!("cc-1a2b3c4d"))).await);
    assert_eq!((&v["own"], &v["admin"]), (&json!(true), &json!(true)));
    let of_car = v["cars"].as_array().unwrap().iter().find(|x| x["car"] == json!(c)).unwrap();
    assert_eq!((&of_car["admin_cc"], &of_car["steps"]["slot"]), (&json!("cc-1a2b3c4d"), &json!(true)));
    ok(put_now(&mut admin, &me, slot(Value::Null)).await);
    assert_eq!(k.control()["cars"][&c]["admin_cc"], json!({}));
}

#[tokio::test]
async fn what_an_account_had_goes_with_it() {
    let (k, mut admin) = Kit::on().await;
    let c = k.slug();
    k.in_use(&mut admin).await;
    let mut watch = k.s.watch(&mut admin, &[k.car, k.blue]).await;
    let id = account_id(&mut admin, web::testkit::WATCH).await;
    let grant = json!({ "cars": { c.clone(): { "role": "driver", "groups": ["comfort"] } } });
    ok(put_now(&mut admin, &rights(&id), grant.clone()).await);
    let mine = json!({ "steps": { "password": true }, "confirm_password": web::testkit::WATCH_PASSWORD });
    ok(watch.put(OWN, mine).await);
    // it no longer sees the car: no role there, and the grant goes at once
    let one = format!("/api/v1/accounts/{id}");
    let change = fresh(&mut admin, &one, json!({ "cars": [format!("c{}", k.blue)] })).await;
    ok(admin.patch(&one, change).await);
    assert_eq!(ok(watch.get(OWN).await)["cars"], json!([]));
    assert_eq!(k.control()["cars"][&c]["grants"], json!({}));
    let said = k.control_audit(&mut admin).await;
    let last = said.last().unwrap();
    assert_eq!(last.code, "car-control-grant-changed", "said when it goes: {said:?}");
    assert!(last.summary.ends_with("to nothing.") && last.target == format!("account:{id}"), "{last:?}");
    // it sees the car again: nothing comes back by itself
    let change = fresh(&mut admin, &one, json!({ "cars": [c.clone()] })).await;
    ok(admin.patch(&one, change).await);
    assert_eq!(ok(watch.get(OWN).await)["cars"], json!([]));
    // given again: a change that leaves it the car leaves the grant too
    ok(put_now(&mut admin, &rights(&id), grant.clone()).await);
    let change = fresh(&mut admin, &one, json!({ "cars": [c.clone(), format!("c{}", k.blue)] })).await;
    ok(admin.patch(&one, change).await);
    assert_eq!(ok(watch.get(OWN).await)["cars"][0]["role"], json!("driver"));
    // made an admin, with a car-code slot of its own: what it had counts for nothing
    let change = fresh(&mut admin, &one, json!({ "role": "admin" })).await;
    ok(admin.patch(&one, change).await);
    assert_eq!(ok(watch.get(OWN).await)["cars"][0]["role"], json!("admin"));
    let mut slot = fresh(&mut watch, &rights(&id), json!({ "admin_cc": { c.clone(): "cc-1a2b3c4d" } })).await;
    slot["confirm_password"] = json!(web::testkit::WATCH_PASSWORD);
    ok(watch.put(&rights(&id), slot).await);
    // a watch account again: nothing of it comes back, and that is said
    let change = fresh(&mut admin, &one, json!({ "role": "watch" })).await;
    ok(admin.patch(&one, change).await);
    assert_eq!(ok(watch.get(OWN).await)["cars"], json!([]));
    let of_car = k.control()["cars"][&c].clone();
    assert_eq!((&of_car["grants"], &of_car["admin_cc"]), (&json!({}), &json!({})));
    let said = k.control_audit(&mut admin).await;
    let last = said.last().unwrap();
    assert!(last.code == "car-control-grant-changed" && last.target == format!("account:{id}"), "{said:?}");
    assert!(last.summary.ends_with("from driver (groups: comfort) to nothing."), "{last:?}");
    // a driver again once an admin says so, and then the account is removed
    ok(put_now(&mut admin, &rights(&id), grant).await);
    assert_eq!(ok(watch.get(OWN).await)["cars"][0]["role"], json!("driver"));
    ok(admin.delete(&one, pw()).await);
    let kept = k.control();
    assert!(kept["cars"][&c]["grants"] == json!({}) && kept.get("steps").is_none(), "{kept}");
}

#[tokio::test]
async fn an_admin_who_comes_to_see_a_controlled_car_is_said() {
    let (k, mut admin) = Kit::on().await;
    let c = k.slug();
    k.in_use(&mut admin).await;
    let gained = |v: Value| -> Vec<Value> {
        v["items"].as_array().unwrap().iter().filter(|n| n["code"] == "car_control_admin_gained").cloned().collect()
    };
    const NOTICES: &str = "/api/v1/notices";
    // an admin of the other car, and a watch account: nothing to say
    let mut fleet = k.s.admin_of(&mut admin, &[k.blue]).await;
    k.s.watch(&mut admin, &[k.car]).await;
    assert!(gained(admin.get(NOTICES).await.json()).is_empty());
    let id = account_id(&mut admin, "fleet").await;
    let one = format!("/api/v1/accounts/{id}");
    let change = fresh(&mut admin, &one, json!({ "cars": [c.clone(), format!("c{}", k.blue)] })).await;
    ok(admin.patch(&one, change).await);
    let n = gained(admin.get(NOTICES).await.json());
    assert_eq!((n.len(), &n[0]["detail"]), (1, &json!({ "car": c, "account": id })), "{n:?}");
    assert!(gained(fleet.get(NOTICES).await.json()).is_empty(), "not to themselves");
    // an admin of some cars, who is not told of that account, is told that there is one
    let mut mine = k.s.admin_named(&mut admin, "ours", &[k.car]).await;
    let n = gained(mine.get(NOTICES).await.json());
    assert_eq!((n.len(), &n[0]["detail"]["account"]), (1, &Value::Null), "{n:?}");
    assert!(!n[0]["message"].as_str().unwrap().contains("fleet"), "{n:?}");
    // a watch account made an admin gains it too
    let watch = format!("/api/v1/accounts/{}", account_id(&mut admin, web::testkit::WATCH).await);
    let change = fresh(&mut admin, &watch, json!({ "role": "admin" })).await;
    ok(admin.patch(&watch, change).await);
    let said = k.control_audit(&mut admin).await;
    let of: Vec<&Said> = said.iter().filter(|r| r.code == "car-control-admin-gained").collect();
    assert_eq!(of.len(), 3, "{said:?}");
    assert!(of.iter().all(|r| r.car == json!(c) && r.target.starts_with("account:a")), "{of:?}");
    // for a week
    k.s.advance(settings::GAINED_MS);
    let mut admin = k.s.sign_in_admin().await;
    assert!(gained(admin.get(NOTICES).await.json()).is_empty());
}

#[tokio::test]
async fn a_pairing_that_needs_a_repair_turns_the_control_off() {
    let (mut k, mut admin) = Kit::on().await;
    let c = k.slug();
    k.in_use(&mut admin).await;
    std::fs::remove_dir_all(k.carlink()).unwrap();
    k.restart().await;
    let mut admin = k.s.sign_in_admin().await;
    let car = k.shown(&mut admin).await;
    assert_eq!((&car["pairing"], &car["auto_off"]), (&json!("needs_repair"), &json!("needs_repair")));
    let back = json!({ "cars": { c.clone(): { "auto_off": null } } });
    is(&put_now(&mut admin, SETTINGS, back.clone()).await, 409, "needs_repair");
    // paired again: still off, until an admin turns it back on
    pair(&mut admin, &k.url(), 1).await;
    let car = k.shown(&mut admin).await;
    assert_eq!((&car["enabled"], &car["auto_off"]), (&json!(true), &json!("needs_repair")));
    ok(put_now(&mut admin, SETTINGS, back).await);
    let car = k.shown(&mut admin).await;
    assert_eq!((&car["enabled"], &car["auto_off"]), (&json!(true), &Value::Null));
    let said = k.control_audit(&mut admin).await;
    assert!(said.last().unwrap().summary.contains("control on"), "{said:?}");
}

#[tokio::test]
async fn a_change_is_made_with_the_rights_of_now_not_of_when_it_was_sent() {
    let (k, mut admin) = Kit::on().await;
    let (c, blue) = (k.slug(), format!("c{}", k.blue));
    k.in_use(&mut admin).await;
    k.s.watch(&mut admin, &[k.car]).await;
    let driver = rights(&account_id(&mut admin, web::testkit::WATCH).await);
    let mut fleet = k.s.admin_of(&mut admin, &[k.car, k.blue]).await;
    let one = format!("/api/v1/accounts/{}", account_id(&mut admin, "fleet").await);
    let mut grant =
        fresh(&mut fleet, &driver, json!({ "cars": { c.clone(): { "role": "driver", "t2": true } } })).await;
    let mut car = fresh(&mut fleet, SETTINGS, json!({ "cars": { c.clone(): { "remote_start": true } } })).await;
    let mut pairing = json!({ "confirm_password": OTHER_PASSWORD });
    for body in [&mut grant, &mut car, &mut pairing] {
        body["confirm_password"] = json!(OTHER_PASSWORD);
    }
    let kept = k.control();
    let url = k.url();
    let sent =
        [("PUT", &*driver, &grant), ("PUT", SETTINGS, &car), ("POST", &*url, &pairing), ("DELETE", &*url, &pairing)];
    // the car taken away, then the role, while each change waits with its body
    for (change, status, code) in
        [(json!({ "cars": [blue] }), 409, "changed_meanwhile"), (json!({ "role": "watch" }), 403, "not_allowed")]
    {
        let mut held = Vec::new();
        for (method, path, body) in sent {
            held.push(Held::start(&k, &fleet, method, path, body).await);
        }
        let change = fresh(&mut admin, &one, change).await;
        ok(admin.patch(&one, change).await);
        for (h, (method, path, _)) in held.into_iter().zip(sent) {
            let (got, text) = h.answer().await;
            assert!(got == status && text.contains(code), "{method} {path}: {text}");
        }
        assert_eq!(k.control(), kept);
        assert_eq!(admin.get(&url).await.json()["state"], "pinned");
        // (the cars again, for the role alone)
        let change = fresh(&mut admin, &one, json!({ "cars": [c.clone(), format!("c{}", k.blue)] })).await;
        ok(admin.patch(&one, change).await);
    }
}

#[tokio::test]
async fn an_admins_gain_is_said_though_their_browser_went_away() {
    let (k, mut admin) = Kit::on().await;
    k.in_use(&mut admin).await;
    k.s.admin_of(&mut admin, &[k.blue]).await;
    let one = format!("/api/v1/accounts/{}", account_id(&mut admin, "fleet").await);
    let change = fresh(&mut admin, &one, json!({ "cars": [k.slug(), format!("c{}", k.blue)] })).await;
    // the browser goes a little later each time, until the change is made: then all of it is
    for wait in (0..2000).step_by(4) {
        Held::start(&k, &admin, "PATCH", &one, &change).await.leave(Duration::from_millis(wait)).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        if ok(admin.get(&one).await)["version"] != change["version"] {
            // (the account's own change shows first: the rest is made right after it)
            let mut said = k.control_audit(&mut admin).await;
            for _ in 0..200 {
                if said.last().unwrap().code == "car-control-admin-gained" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
                said = k.control_audit(&mut admin).await;
            }
            assert_eq!(said.last().unwrap().code, "car-control-admin-gained", "after {wait} ms: {said:?}");
            assert_eq!(k.control()["admin_gained"].as_array().unwrap().len(), 1);
            return;
        }
    }
    panic!("the account was never changed");
}

#[tokio::test]
async fn an_admin_of_some_cars_reads_no_account_hidden_from_them() {
    let (k, mut admin) = Kit::on().await;
    let c = k.slug();
    k.in_use(&mut admin).await;
    let owner = account_id(&mut admin, web::testkit::ADMIN).await;
    let slot = json!({ "admin_cc": { c.clone(): "cc-1a2b3c4d" } });
    ok(put_now(&mut admin, &rights(&owner), slot).await);
    k.s.watch(&mut admin, &[k.car]).await;
    let driver = rights(&account_id(&mut admin, web::testkit::WATCH).await);
    ok(put_now(&mut admin, &driver, json!({ "cars": { c.clone(): { "role": "driver" } } })).await);
    assert_eq!(ok(admin.get(&driver).await)["cars"][0]["grant"]["by"], json!(owner));
    assert_eq!(k.shown(&mut admin).await["others"], json!(false));
    // an admin of this car alone: that there are others, not who
    let mut fleet = k.s.admin_of(&mut admin, &[k.car]).await;
    let shown = k.shown(&mut fleet).await;
    assert_eq!(shown["others"], json!(true));
    let row = shown["who"].as_array().unwrap().iter().find(|w| w["role"] == "driver").unwrap().clone();
    assert_eq!((&row["grant"]["by"], &row["name"]), (&Value::Null, &json!(web::testkit::WATCH)));
    assert_eq!(ok(fleet.get(&driver).await)["cars"][0]["grant"]["by"], Value::Null);
    let said = k.control_audit(&mut fleet).await;
    assert!(said.iter().any(|s| s.summary.ends_with("an admin's car-code slot set.")), "{said:?}");
    assert!(!format!("{said:?}").contains(web::testkit::ADMIN), "{said:?}");
}

#[tokio::test]
async fn pairing_again_ends_the_car_code_slots_and_pairing_anew_the_control() {
    let (k, mut admin) = Kit::on().await;
    let c = k.slug();
    k.in_use(&mut admin).await;
    k.s.watch(&mut admin, &[k.car]).await;
    let owner = rights(&account_id(&mut admin, web::testkit::ADMIN).await);
    let id = account_id(&mut admin, web::testkit::WATCH).await;
    let slots = || async {
        let car = k.control()["cars"][&c].clone();
        (car["admin_cc"].as_object().unwrap().len(), car["grants"][&id]["cc_slot"].clone())
    };
    let give = async |admin: &mut Client| {
        ok(put_now(admin, &owner, json!({ "admin_cc": { c.clone(): "cc-1a2b3c4d" } })).await);
        let grant = json!({ "role": "driver", "groups": ["comfort"], "cc_slot": "cc-5e6f7a8b" });
        ok(put_now(admin, &rights(&id), json!({ "cars": { c.clone(): grant } })).await);
    };
    give(&mut admin).await;
    // cancelled: only the new pairing goes
    let before = pairing::paired(&k.s.app, k.car).unwrap();
    let (_, login) = start(&mut admin, &k.url()).await;
    let cancel = json!({ "started": true, "confirm_password": ADMIN_PASSWORD });
    ok(admin.delete(&k.url(), cancel.clone()).await);
    is(&admin.delete(&k.url(), cancel.clone()).await, 409, "pairing_not_started");
    assert_eq!((k.mqtt(&login).await.0, pairing::paired(&k.s.app, k.car).unwrap()), (4, before));
    assert_eq!(slots().await, (1, json!("cc-5e6f7a8b")));
    // finished: the slots go, the control stays on and the grant stays
    pair(&mut admin, &k.url(), 1).await;
    assert_eq!(slots().await, (0, Value::Null));
    assert_eq!(k.shown(&mut admin).await["enabled"], json!(true));
    assert_eq!(k.control()["cars"][&c]["grants"][&id]["groups"], json!(["comfort"]));
    let said = k.control_audit(&mut admin).await;
    assert!(said.iter().any(|s| s.summary.contains("an admin's car-code slot removed")), "{said:?}");
    // unpaired and paired anew: the control too, and it is said
    ok(admin.delete(&k.url(), pw()).await);
    // (a pairing cancelled leaves the car unpaired)
    start(&mut admin, &k.url()).await;
    ok(admin.delete(&k.url(), cancel).await);
    assert_eq!(admin.get(&k.url()).await.json()["state"], "unpaired");
    pair(&mut admin, &k.url(), 1).await;
    assert_eq!(k.shown(&mut admin).await["enabled"], json!(false));
    let said = k.control_audit(&mut admin).await;
    let last = said.last().unwrap();
    assert!(last.code == "car-control-changed" && last.summary.contains("control off"), "{said:?}");
}
