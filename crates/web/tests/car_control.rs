#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Car control's keys and pairing (docs/car-control.md, B): who may, what asks for the password (and the code) again,
//! a whole pairing with the Pi signing in to the built-in broker over TLS, pairing again, the new broker password, the
//! new Pi key, unpairing with the password alone, a pairing that waited too long, and a server without the command key
//! its pairings were made with. Made-up cars, VINs and keys only.

use bytes::{Bytes, BytesMut};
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
    assert_eq!(admin.delete(BROKER, pw()).await.status, 200);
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
