#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used, clippy::result_large_err)]
//! The schedules of a car and its Sentry USB (docs/car-control.md, S): what the paired Pi signs and the broker hands
//! over is shown whole and as it is, nothing else is; what may be kept and for how long; who sees it; and the edits'
//! route with its own checks, in front of a stand-in for the command service. The broker is the real one, the Pi a test
//! client of it over TLS. Made-up cars, VINs, places and keys only.

use base64::Engine as _;
use bytes::{Bytes, BytesMut};
use carlink::envelope::{self, Kind};
use carlink::keys::Side;
use engine::Engine;
use model::{Car, CarId, VinInfo};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use web::broker::codec::{self, Connect, Packet, Publish};
use web::broker::{Inbox, InternalMsg};
use web::control::pairing;
use web::control::sched::commands::{Answer, Ask, Commands, Link};
use web::control::sched::pending::{Outcome, ResSched, Row};
use web::control::sched::{self, Took};
use web::ctx::Viewer;
use web::resources::mqtt_broker::BrokerService;
use web::resources::notices::Sources;
use web::testkit::{ADMIN, ADMIN_PASSWORD, Client, Res, TestServer, WATCH, read_until};
use web::{ApiError, AppState};

const BROKER: &str = "/api/v1/integrations/mqtt-broker";
const SETTINGS: &str = "/api/v1/settings/car-control";
const VIN: &str = "5YJYGCEK0RF000001";
const SEED: u8 = 1;

type Sent = (String, Map<String, Value>, Value);

/// Stands in for the command service: keeps what it is asked to send, sends nothing.
#[derive(Default)]
struct Fake {
    issued: AtomicUsize,
    rows: Mutex<Vec<Row>>,
    /// The keys seen, each with its body and answer.
    sent: Mutex<Vec<Sent>>,
    /// What it was told the Pi's list shows.
    listed: Mutex<Vec<(String, Outcome)>>,
    /// What its own checks say before the schedules' do.
    refuses: Mutex<Option<ApiError>>,
}

impl Fake {
    fn issued(&self) -> usize {
        self.issued.load(Ordering::SeqCst)
    }
}

impl Commands for Fake {
    fn seen<'a>(
        &'a self,
        _: &'a AppState,
        _: &'a Viewer,
        _: CarId,
        key: Option<&'a str>,
        body: &'a Map<String, Value>,
    ) -> Answer<'a, Option<Value>> {
        Box::pin(async move {
            let key = key.ok_or_else(|| ApiError::bad_input("Idempotency-Key", "Needed."))?;
            let sent = self.sent.lock().unwrap();
            let Some((_, was, answer)) = sent.iter().find(|s| s.0 == key) else { return Ok(None) };
            if was != body {
                return Err(ApiError::conflict("idempotency_mismatch", "Another body."));
            }
            let mut answer = answer.clone();
            answer["replayed"] = json!(true);
            Ok(Some(answer))
        })
    }

    fn issue<'a>(&'a self, app: &'a AppState, ask: Ask) -> Answer<'a, Value> {
        Box::pin(async move {
            let refuses = self.refuses.lock().unwrap().clone();
            if let Some(e) = refuses {
                return Err(e);
            }
            let gates = ask.gates.clone();
            app.blocking(move |app| (*gates)(app)).await?;
            let id = format!("01TEST{:020}", self.issued.fetch_add(1, Ordering::SeqCst));
            let row = Row {
                id: id.clone(),
                account: web::ids::account(ask.viewer.id()),
                verb: ask.verb.name.into(),
                args: ask.args.clone(),
                status: "queued".into(),
                exec_deadline_ms: app.now() + 75_000,
                ..Row::default()
            };
            self.rows.lock().unwrap().insert(0, row);
            let tier = carlink::registry::tier(ask.verb, &ask.args);
            let answer =
                json!({ "id": id, "status": "queued", "verb": ask.verb.name, "tier": tier, "replayed": false });
            self.sent.lock().unwrap().push((ask.key.unwrap(), ask.body, answer.clone()));
            Ok(answer)
        })
    }

    fn rows(&self, _: &AppState, _: CarId, _: u64) -> web::ApiResult<Vec<Row>> {
        Ok(self.rows.lock().unwrap().clone())
    }

    fn edit_seen(&self, _: &AppState, _: CarId, id: &str, o: Outcome) {
        self.listed.lock().unwrap().push((id.into(), o));
    }
}

struct Kit {
    s: TestServer,
    engine: Engine,
    car: CarId,
    blue: CarId,
    cert: PathBuf,
    fake: Arc<Fake>,
    /// What the command service would read of the broker.
    inbox: Inbox,
    key: AtomicUsize,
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

fn build(
    e: &Engine,
    cars: [CarId; 2],
    cert: &std::path::Path,
    fake: &Arc<Fake>,
) -> impl FnOnce(web::Builder) -> web::Builder + use<> {
    let (e, cert, fake) = (e.clone(), cert.to_path_buf(), fake.clone());
    move |b| {
        b.cars(Arc::new(web::FixedCars(cars.into_iter().collect())))
            .service(Arc::new(e))
            .service(Arc::new(BrokerService::new()))
            .service(Arc::new(Link(fake)))
            .service(Arc::new(web::resources::mqtt::Network { web_port: 8443, upload_port: 8444 }))
            .service(Arc::new(Sources { certificate: Some(cert), ..Sources::default() }))
            .requests_per_minute(1_000_000)
    }
}

fn inbox(s: &TestServer) -> Inbox {
    let service = s.app.service::<BrokerService>().unwrap();
    service.broker().set_clock(s.app.clock.clone());
    service.broker().subscribe_internal("sentrymate-cmd")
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
        let (cert, fake) = (dir.path().join("cert.pem"), Arc::new(Fake::default()));
        let s = TestServer::start_with(build(&engine, [car, blue], &cert, &fake)).await;
        std::fs::copy(s.dir.path().join("data/tls/cert.pem"), &cert).unwrap();
        let inbox = inbox(&s);
        Kit { s, engine, car, blue, cert, fake, inbox, key: AtomicUsize::new(0), _dir: dir }
    }

    /// The broker on, the car paired and answering, its control on with the schedules and comfort; the Pi's login.
    async fn on() -> (Kit, Client, (String, String)) {
        let k = Kit::new().await;
        let mut admin = k.s.admin().await;
        ok(admin.put(BROKER, json!({ "version": 0, "enabled": true, "confirm_password": ADMIN_PASSWORD })).await);
        let login = k.pair(&mut admin).await;
        k.set(&mut admin, json!({ "enabled": true, "groups": ["schedules", "comfort"] })).await;
        (k, admin, login)
    }

    async fn pair(&self, admin: &mut Client) -> (String, String) {
        let url = self.pairing();
        let r = admin.post(&url, json!({ "vin": VIN, "confirm_password": ADMIN_PASSWORD })).await;
        assert_eq!(r.status, 201, "{}", r.text());
        let v = r.json();
        let login = v["started"]["login"]["username"].as_str().unwrap().to_string();
        ok(admin.put(&url, pin_body(&login, SEED)).await);
        let now = pairing::paired(&self.s.app, self.car).unwrap().unwrap();
        assert!(pairing::verified(&self.s.app, self.car, &now).await.unwrap());
        (login, v["password"].as_str().unwrap().to_string())
    }

    /// The car's control settings.
    async fn set(&self, admin: &mut Client, car: Value) {
        ok(put_now(admin, SETTINGS, json!({ "enabled": true, "cars": { self.slug(): car } })).await);
    }

    /// The watch account's grant on the car.
    async fn grant(&self, admin: &mut Client, grant: Value) {
        let all = ok(admin.get("/api/v1/accounts").await);
        let id = all["items"].as_array().unwrap().iter().find(|a| a["name"] == WATCH).unwrap()["id"].clone();
        let path = format!("/api/v1/accounts/{}/car-control", id.as_str().unwrap());
        ok(put_now(admin, &path, json!({ "cars": { self.slug(): grant } })).await);
    }

    /// The server started again; the admin signed in there.
    async fn restart(&mut self) -> Client {
        self.s.restart(build(&self.engine, [self.car, self.blue], &self.cert, &self.fake)).await;
        self.inbox = inbox(&self.s);
        // (as `serve` does)
        web::resources::mqtt_broker::spawn(self.s.app.clone());
        let set_up = self.engine.db().setting("mqtt_broker").unwrap().is_some();
        for i in 0..200 {
            if self.s.app.service::<BrokerService>().unwrap().applied().is_some() || (!set_up && i > 20) {
                return self.s.sign_in_admin().await;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the broker did not start");
    }

    fn slug(&self) -> String {
        format!("c{}", self.car)
    }

    fn url(&self) -> String {
        format!("/api/v1/cars/c{}/schedules", self.car)
    }

    fn pairing(&self) -> String {
        format!("/api/v1/cars/c{}/control/pairing", self.car)
    }

    /// The Pi of the car on the broker, listening for commands.
    async fn pi(&self, login: &(String, String)) -> Pi {
        let mut cfg = (*self.s.tls).clone();
        cfg.alpn_protocols = Vec::new();
        let tcp = tokio::net::TcpStream::connect(self.s.addr).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await.unwrap();
        let mut pi = Pi { s: tls, buf: BytesMut::new(), slug: self.slug(), pkid: 1 };
        pi.send(Packet::Connect(Connect {
            clean: true,
            keepalive: 30,
            client_id: format!("smpi-c{}", self.car),
            will: None,
            username: Some(login.0.clone()),
            password: Some(Bytes::copy_from_slice(login.1.as_bytes())),
        }))
        .await;
        assert!(matches!(pi.recv(10_000).await, Some(Packet::ConnAck { code: 0, .. })));
        let filters = vec![(Kind::Req.topic(&pi.slug), 1)];
        pi.send(Packet::Subscribe { pkid: 1, filters }).await;
        assert!(matches!(pi.recv(10_000).await, Some(Packet::SubAck { .. })));
        pi
    }

    /// What the command service's reader does with the next message of the Pi.
    async fn take(&mut self) -> Took {
        let m = tokio::time::timeout(Duration::from_secs(10), self.inbox.recv()).await.unwrap().unwrap();
        sched::received(&self.s.app, m).await.unwrap()
    }

    /// Published by the Pi, through the broker, and taken in.
    async fn says(&mut self, pi: &mut Pi, list: &Value) -> Took {
        pi.publish(Bytes::from(signed(list, SEED))).await;
        self.take().await
    }

    fn list(&self, n: u64, ver: u64, items: Vec<Value>) -> Value {
        let public = envelope::signing_key(&[SEED; 32]).verifying_key().to_bytes();
        json!({
            "v": 1, "car": self.slug(), "vin_h": carlink::keys::vin_h(VIN).unwrap(),
            "pi_kid": carlink::keys::kid(&public), "n": n, "ver": ver, "pi_ms": 5_000_000, "at_ms": 4_000_000,
            "origin": "car", "shared": true, "tz": "Etc/UTC",
            "car_read": { "state": "asleep", "ok_ms": 1_400_000 }, "items": items,
        })
    }

    /// What it says once it shares nothing.
    fn off(&self, n: u64, ver: u64) -> Value {
        let mut v = self.list(n, ver, vec![]);
        v["shared"] = json!(false);
        v.as_object_mut().unwrap().remove("car_read");
        v
    }

    /// The car's record as it is stored.
    fn record(&self) -> Option<Value> {
        let kv = self.engine.db().kv();
        kv.get(sched::NS, &self.slug()).unwrap().map(|b| serde_json::from_slice(&b).unwrap())
    }

    /// A status of the Pi that the command service verified.
    async fn status(&self, more: Value) {
        let mut s = json!({
            "ble": "connected", "control_on": true,
            "verbs": ["sched-add", "sched-edit", "sched-delete", "warmup-set", "warmup-test-start", "warmup-test-stop"],
        });
        s.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let app = &self.s.app;
        sched::status_changed(app, self.car, s.as_object().unwrap().clone(), app.now()).await.unwrap();
    }

    async fn edit(&self, c: &mut Client, body: Value) -> Res {
        let key = format!("made-up-key-{:08}", self.key.fetch_add(1, Ordering::Relaxed));
        self.edit_with(c, body, &key).await
    }

    async fn edit_with(&self, c: &mut Client, body: Value, key: &str) -> Res {
        let headers = [("Content-Type", "application/json"), ("Idempotency-Key", key)];
        c.request("POST", &format!("{}/commands", self.url()), Some(body.to_string().as_bytes()), &headers).await
    }

    /// The newest command's row changed.
    async fn answered(&self, f: impl FnOnce(&mut Row)) {
        let row = {
            let mut rows = self.fake.rows.lock().unwrap();
            f(&mut rows[0]);
            rows[0].clone()
        };
        sched::command_changed(&self.s.app, self.car, row).await.unwrap();
    }

    /// The audit log's entries of the schedules, oldest first: code, account, summary.
    async fn audited(&self, admin: &mut Client) -> Vec<(String, Value, String)> {
        let rows = ok(admin.get("/api/v1/audit?limit=500").await)["items"].clone();
        let of = |r: &&Value| r["action"].as_str().unwrap().starts_with("car-sched-");
        let said = |r: &Value| {
            assert_eq!(r["target"], json!(format!("car:c{}", self.car)), "{r}");
            (r["action"].as_str().unwrap().into(), r["account"].clone(), r["summary"].as_str().unwrap().into())
        };
        rows.as_array().unwrap().iter().rev().filter(of).map(said).collect()
    }
}

struct Pi {
    s: tokio_rustls::client::TlsStream<tokio::net::TcpStream>,
    buf: BytesMut,
    slug: String,
    pkid: u16,
}

impl Pi {
    async fn send(&mut self, p: Packet) {
        self.s.write_all(&codec::to_bytes(&p)).await.unwrap();
        self.s.flush().await.unwrap();
    }

    /// The next packet (`None`: closed, or nothing for `ms`).
    async fn recv(&mut self, ms: u64) -> Option<Packet> {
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

    /// Whether nothing came for `ms`, on a connection that is open still.
    async fn heard_nothing(&mut self, ms: u64) -> bool {
        if self.recv(ms).await.is_some() {
            return false;
        }
        self.send(Packet::PingReq).await;
        self.recv(10_000).await == Some(Packet::PingResp)
    }

    /// On its list's topic, kept by the broker.
    async fn publish(&mut self, payload: Bytes) {
        self.pkid += 1;
        let topic = Kind::Sched.topic(&self.slug);
        self.send(Packet::Publish(Publish { dup: false, qos: 1, retain: true, topic, pkid: self.pkid, payload })).await;
        assert_eq!(self.recv(10_000).await, Some(Packet::PubAck(self.pkid)));
    }
}

fn signed(payload: &Value, seed: u8) -> Vec<u8> {
    envelope::seal(Kind::Sched, &envelope::signing_key(&[seed; 32]), payload.to_string().as_bytes())
}

fn charge(id: u64, ver: u64, name: &str) -> Value {
    json!({ "id": format!("ch-{id}"), "type": "charge", "ver": ver, "origin": "car", "at_ms": 5, "name": name,
            "days": 62, "start": 120, "end": 360, "one_time": false, "enabled": true, "lat": 37_000_000,
            "lon": -122_000_000 })
}

fn warmup(ver: u64) -> Value {
    json!({ "id": "wu", "type": "warmup", "ver": ver, "origin": "pi", "at_ms": 5, "on": true, "mode": "range",
            "low_dc": -44, "high_dc": 211, "target_dc": 156, "how": "manual", "start": 240, "end": 420, "days": 127 })
}

fn delete(item: &str, base: u64) -> Value {
    json!({ "verb": "sched-delete", "args": { "base_version": base, "item": item } })
}

/// What pins the key of `seed` to the pairing of the broker user `login`.
fn pin_body(login: &str, seed: u8) -> Value {
    let public = envelope::signing_key(&[seed; 32]).verifying_key().to_bytes();
    json!({
        "pi_key": carlink::keys::key_text(Side::Pi, &public), "fingerprint": carlink::keys::fingerprint(&public),
        "fingerprint_matches": true, "login": login, "confirm_password": ADMIN_PASSWORD,
    })
}

fn ok(r: Res) -> Value {
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()
}

fn is(r: &Res, status: u16, code: &str) {
    assert_eq!((r.status, r.code().as_deref()), (status, Some(code)), "{}", r.text());
}

async fn put_now(c: &mut Client, path: &str, mut body: Value) -> Res {
    body["version"] = ok(c.get(path).await)["version"].clone();
    body["confirm_password"] = json!(ADMIN_PASSWORD);
    c.put(path, body).await
}

#[tokio::test]
async fn the_list_is_the_pis_last_one_whole() {
    let (mut k, mut admin, login) = Kit::on().await;
    // never received
    let v = ok(admin.get(&k.url()).await);
    assert_eq!((&v["ver"], &v["shared"], &v["items"]), (&Value::Null, &Value::Null, &json!([])));
    assert_eq!((&v["level"], &v["pi"]["online"]), (&json!("edit"), &json!(false)));
    assert!(k.record().is_none());

    let mut pi = k.pi(&login).await;
    let first = k.list(5, 4, vec![charge(1, 2, "Home"), charge(2, 4, "Work"), warmup(1)]);
    assert_eq!(k.says(&mut pi, &first).await, Took::Shown);
    let v = ok(admin.get(&k.url()).await);
    assert_eq!((&v["items"], &v["ver"], &v["tz"]), (&first["items"], &json!(4), &json!("Etc/UTC")));
    let recv = v["recv_ms"].as_u64().unwrap();
    assert!(recv.abs_diff(k.s.app.now()) < 60_000, "by this server's clock");
    // (the Pi read the car 3,600 s before it sent this)
    assert_eq!(v["car_read"], json!({ "state": "asleep", "ok_ms": 1_400_000, "as_of_ms": recv - 3_600_000 }));
    assert_eq!(v["warmup"], json!({ "settings": warmup(1), "status": null, "status_age_ms": null }));
    assert!(v.get("pi_invalid").is_none() && v["recent"][0]["first"] == json!(true), "{v}");

    // a newer one replaces it whole: one gone, one changed, one new
    let mut second = k.list(7, 6, vec![charge(2, 5, "Work late"), charge(3, 6, "<img onerror=x>"), warmup(1)]);
    assert_eq!(k.says(&mut pi, &second).await, Took::Shown);
    let v = ok(admin.get(&k.url()).await);
    assert_eq!(v["items"], second["items"]);
    let r = &v["recent"][0];
    assert_eq!((&r["added"], &r["changed"], &r["removed"]), (&json!(["ch-3"]), &json!(["ch-2"]), &json!(["ch-1"])));
    assert_eq!((&r["names"]["ch-1"], &r["by"], &r["you"]), (&json!("Home"), &Value::Null, &json!(false)));
    // an old or repeated one says nothing
    assert_eq!(k.says(&mut pi, &second).await, Took::Dropped("old"));
    assert_eq!(k.says(&mut pi, &first).await, Took::Dropped("old"));

    // the same version: only what is beside the list may differ
    second["n"] = json!(8);
    second["pi_invalid"] = json!(2);
    second["car_read"] = json!({ "state": "ok", "ok_ms": 5_000_000, "unaddressable": 1 });
    assert_eq!(k.says(&mut pi, &second).await, Took::Shown);
    let v = ok(admin.get(&k.url()).await);
    assert_eq!((&v["pi_invalid"], &v["car_read"]["unaddressable"]), (&json!(2), &json!(1)));
    assert_eq!(v["recent"].as_array().unwrap().len(), 2, "no new version");
    second["n"] = json!(9);
    second.as_object_mut().unwrap().remove("pi_invalid");
    assert_eq!(k.says(&mut pi, &second).await, Took::Shown);
    assert!(ok(admin.get(&k.url()).await).get("pi_invalid").is_none());

    // one that contradicts it is ignored, said once, and shown to the admin
    for (n, ver) in [(10, 6), (11, 3)] {
        let odd = k.list(n, ver, vec![warmup(1)]);
        assert_eq!(k.says(&mut pi, &odd).await, Took::Conflict);
    }
    let v = ok(admin.get(&k.url()).await);
    assert_eq!((&v["items"], &v["ver"]), (&second["items"], &json!(6)));
    let said = k.audited(&mut admin).await;
    let codes: Vec<&str> = said.iter().map(|s| s.0.as_str()).collect();
    assert_eq!(codes, ["car-sched-mirror-updated", "car-sched-mirror-updated", "car-sched-version-conflict"]);
    assert!(said.iter().all(|s| s.1.is_null()), "no account did it: {said:?}");
    let mut other = k.s.admin_of(&mut admin, &[k.blue]).await;
    for (c, told) in [(&mut admin, true), (&mut other, false)] {
        let notices = c.get("/api/v1/notices").await.text();
        assert_eq!(notices.contains("car_sched_conflict"), told, "{notices}");
    }

    // the Pi stops sharing: no list, and no old one shown for it
    assert_eq!(k.says(&mut pi, &k.off(12, 7)).await, Took::Shown);
    let v = ok(admin.get(&k.url()).await);
    assert_eq!((&v["shared"], &v["items"], &v["car_read"]), (&json!(false), &json!([]), &Value::Null));
    assert_eq!(k.audited(&mut admin).await[3].0, "car-sched-sharing-changed");
    // nothing of all this went to the Pi
    assert!(pi.heard_nothing(300).await);
}

#[tokio::test]
async fn only_what_the_paired_pi_signed_for_this_car_counts() {
    let (mut k, mut admin, login) = Kit::on().await;
    let good = k.list(5, 4, vec![warmup(1)]);
    let mut pi = k.pi(&login).await;
    pi.publish(Bytes::from(signed(&good, 9))).await;
    let Took::Dropped(why) = k.take().await else { panic!("taken") };
    assert!(why.contains("kid"), "{why}");
    // another's signature under this key's name
    let mut forged: Value = serde_json::from_slice(&signed(&good, 9)).unwrap();
    forged["kid"] = good["pi_kid"].clone();
    let Value::Object(f) = &forged else { panic!("{forged}") };
    let text = |k: &str| f[k].as_str().unwrap();
    pi.publish(Bytes::from(envelope::outer(text("t"), text("kid"), text("p"), text("sig")))).await;
    let Took::Dropped(why) = k.take().await else { panic!("taken") };
    assert!(why.contains("sig"), "{why}");
    // signed right, and wrong in what it says
    for (key, v, why) in [
        ("car", json!("c99"), "wrong_car"),
        ("vin_h", json!("00112233445566aa"), "wrong_vin_h"),
        ("pi_kid", json!("00112233445566aa"), "wrong_kid"),
        ("pi_invalid", json!(0), "bad_schema"),
        ("items", json!([charge(1, 5, "Newer than the list"), warmup(1)]), "bad_schema"),
        ("items", json!([charge(1, 1, "x\u{202e}y"), warmup(1)]), "bad_schema"),
        ("items", json!([]), "bad_schema"),
    ] {
        let mut odd = good.clone();
        odd[key] = v;
        assert_eq!(k.says(&mut pi, &odd).await, Took::Dropped(why), "{key}");
    }
    // from another login, or on another topic (the broker lets neither through)
    let raw = Bytes::from(signed(&good, SEED));
    for (topic, why) in [
        (Kind::Sched.topic(&k.slug()), "wrong_login"),
        (Kind::Status.topic(&k.slug()), "wrong_type"),
        (Kind::Sched.topic(&format!("c{}", k.blue)), "not_paired"),
    ] {
        let now = k.s.app.now();
        let m = InternalMsg { login_id: "another".into(), conn: 1, topic, payload: raw.clone(), recv_ms: now };
        assert_eq!(sched::received(&k.s.app, m).await.unwrap(), Took::Dropped(why));
    }
    assert!(k.record().is_none(), "nothing kept of any");
    assert!(k.audited(&mut admin).await.is_empty());
    assert_eq!(k.says(&mut pi, &good).await, Took::Shown);
}

#[tokio::test]
async fn the_list_is_there_after_a_start_and_comes_back_when_turned_on_again() {
    let (mut k, _, login) = Kit::on().await;
    let mut pi = k.pi(&login).await;
    let mut list = k.list(5, 4, vec![charge(1, 2, "Home"), warmup(1)]);
    assert_eq!(k.says(&mut pi, &list).await, Took::Shown);

    // a restart: there at once, before anything is heard; the same message again is old
    let mut admin = k.restart().await;
    assert_eq!(ok(admin.get(&k.url()).await)["items"], list["items"]);
    let mut pi = k.pi(&login).await;
    assert_eq!(k.says(&mut pi, &list).await, Took::Dropped("old"));

    // the schedules off here: the list goes, its numbers stay and go on
    k.set(&mut admin, json!({ "groups": ["comfort"] })).await;
    is(&admin.get(&k.url()).await, 404, "no_such_car");
    let r = k.record().unwrap();
    assert_eq!((r.get("stored"), &r["last_n"], &r["last_ver"]), (None, &json!(5), &json!(4)));
    (list["n"], list["ver"]) = (json!(8), json!(5));
    assert_eq!(k.says(&mut pi, &list).await, Took::Noted);
    let r = k.record().unwrap();
    assert_eq!((r.get("stored"), &r["last_n"], &r["last_ver"]), (None, &json!(8), &json!(5)));
    // on again: from what the broker holds (the very message that was counted)
    k.set(&mut admin, json!({ "groups": ["comfort", "schedules"] })).await;
    let v = ok(admin.get(&k.url()).await);
    assert_eq!((&v["ver"], &v["items"]), (&json!(5), &list["items"]));
    assert_eq!(k.says(&mut pi, &list).await, Took::Dropped("old"), "once it is there, that message is old");
    assert!(pi.heard_nothing(300).await, "nothing was sent to the Pi for it");
    // the same for the car, and for car control
    for (path, again) in [
        (format!("/api/v1/cars/{}/control/off", k.slug()), json!({ "cars": { k.slug(): { "enabled": true } } })),
        ("/api/v1/car-control/off".to_string(), json!({ "enabled": true })),
    ] {
        ok(admin.post(&path, json!({ "confirm_password": ADMIN_PASSWORD })).await);
        assert!(k.record().unwrap().get("stored").is_none(), "{path}");
        ok(put_now(&mut admin, SETTINGS, again).await);
        assert_eq!(ok(admin.get(&k.url()).await)["ver"], json!(5), "{path}");
    }
    // (each time the Pi is told to stop what it runs, G.5; and nothing else)
    for _ in 0..2 {
        let Some(Packet::Publish(p)) = pi.recv(10_000).await else { panic!("no cancel") };
        let outer: Value = serde_json::from_slice(&p.payload).unwrap();
        let said = carlink::enc::b64url_decode(outer["p"].as_str().unwrap()).unwrap();
        let said: Value = serde_json::from_slice(&said).unwrap();
        assert_eq!((&said["verb"], &said["args"]), (&json!("cancel"), &json!({ "all": true })));
    }
    assert!(pi.heard_nothing(300).await);

    // what is stored no longer as the Pi signed it: not shown, and gone at the next start
    let mut r = k.record().unwrap();
    let mut forged = list.clone();
    forged["items"] = json!([warmup(1)]);
    r["stored"]["raw"] = json!(base64::engine::general_purpose::STANDARD.encode(signed(&forged, 9)));
    k.engine.db().kv().put(sched::NS, &k.slug(), &serde_json::to_vec(&r).unwrap()).unwrap();
    assert_eq!(ok(admin.get(&k.url()).await)["ver"], Value::Null);
    let mut admin = k.restart().await;
    assert!(k.record().unwrap().get("stored").is_none());
    let mut pi = k.pi(&login).await;
    assert_eq!(k.says(&mut pi, &list).await, Took::Shown, "the Pi says it again");
    assert_eq!(ok(admin.get(&k.url()).await)["ver"], json!(5));
}

#[tokio::test]
async fn nothing_is_left_of_a_pairing_that_ended() {
    let (mut k, mut admin, login) = Kit::on().await;
    let mut pi = k.pi(&login).await;
    let list = k.list(5, 4, vec![charge(1, 2, "Home"), warmup(1)]);
    assert_eq!(k.says(&mut pi, &list).await, Took::Shown);
    // another key of the Pi: nothing of the old one's, numbers included
    let mut replace = pin_body(&login.0, 2);
    replace["replace"] = json!(true);
    ok(admin.put(&k.pairing(), replace).await);
    assert!(k.record().is_none());
    assert_eq!(ok(admin.get(&k.url()).await)["ver"], Value::Null);
    // paired again: its numbers start again
    let login = k.pair(&mut admin).await;
    let mut pi = k.pi(&login).await;
    let fresh = k.list(1, 1, vec![warmup(1)]);
    assert_eq!(k.says(&mut pi, &fresh).await, Took::Shown);
    let login = k.pair(&mut admin).await;
    assert!(k.record().is_none(), "by pairing again alone");
    let mut pi = k.pi(&login).await;
    assert_eq!(k.says(&mut pi, &fresh).await, Took::Shown);
    ok(admin.delete(&k.pairing(), json!({ "confirm_password": ADMIN_PASSWORD })).await);
    assert!(k.record().is_none(), "unpaired");

    // a server without the command key its pairings were made with
    let login = k.pair(&mut admin).await;
    k.set(&mut admin, json!({ "enabled": true })).await;
    let mut pi = k.pi(&login).await;
    assert_eq!(k.says(&mut pi, &fresh).await, Took::Shown);
    std::fs::remove_dir_all(k.s.dir.path().join("data/.carlink")).unwrap();
    let mut admin = k.restart().await;
    assert_eq!(ok(admin.get(&k.pairing()).await)["state"], "needs_repair");
    assert!(k.record().is_none());
}

#[tokio::test]
async fn a_server_nobody_paired_keeps_nothing_of_it() {
    let mut k = Kit::new().await;
    k.s.admin().await;
    let unused = k.engine.db().kv().unused();
    let mut admin = k.restart().await;
    is(&admin.get(&k.url()).await, 404, "no_such_car");
    ok(put_now(&mut admin, SETTINGS, json!({ "cars": { k.slug(): { "groups": ["comfort"] } } })).await);
    assert_eq!(k.engine.db().kv().unused(), unused, "not even the store's own key is made for it");
    assert!(k.engine.db().kv().usage().unwrap().iter().all(|u| u.namespace != sched::NS));
    assert!(!k.s.dir.path().join("data/.carlink").exists());
}

#[tokio::test]
async fn who_sees_the_list_and_what_they_may_do() {
    let (mut k, mut admin, login) = Kit::on().await;
    let mut pi = k.pi(&login).await;
    let list = k.list(5, 4, vec![charge(1, 2, "Home"), warmup(1)]);
    assert_eq!(k.says(&mut pi, &list).await, Took::Shown);
    let url = k.url();
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    let mut other = k.s.admin_of(&mut admin, &[k.blue]).await;
    let heat = json!({ "verb": "warmup-test-start", "args": {} });

    is(&watch.get(&url).await, 404, "no_such_car");
    is(&other.get(&url).await, 404, "no_such_car");
    is(&k.edit(&mut other, heat.clone()).await, 404, "no_such_car");
    is(&admin.request("GET", &url, None, &[("Authorization", "Bearer x")]).await, 401, "session_only");
    is(&admin.post(&format!("{url}/commands?token=x"), heat.clone()).await, 401, "session_only");

    // comfort without the schedules: the heating buttons are on a tab they do not have
    k.grant(&mut admin, json!({ "role": "driver", "groups": ["comfort"] })).await;
    is(&watch.get(&url).await, 404, "no_such_car");
    is(&k.edit(&mut watch, heat.clone()).await, 404, "no_such_car");

    let verbs = |v: &Value| -> Vec<String> {
        let one = |x: &Value| format!("{} {}", x["verb"].as_str().unwrap(), x["tier"]);
        v["verbs"].as_array().unwrap().iter().map(one).collect()
    };
    k.grant(&mut admin, json!({ "role": "viewer", "sched": "view" })).await;
    let v = ok(watch.get(&url).await);
    assert_eq!((&v["level"], &v["verbs"], &v["items"]), (&json!("view"), &json!([]), &list["items"]));
    let r = k.edit(&mut watch, delete("ch-1", 4)).await;
    is(&r, 403, "not_allowed");
    assert_eq!(r.json()["error"]["reason"], "group_not_granted");

    k.grant(&mut admin, json!({ "role": "driver", "groups": ["comfort"], "sched": "view" })).await;
    let v = ok(watch.get(&url).await);
    assert_eq!((&v["level"], verbs(&v).join(",")), (&json!("view"), "warmup-test-start 0,warmup-test-stop 0".into()));
    is(&k.edit(&mut watch, delete("ch-1", 4)).await, 403, "not_allowed");
    assert_eq!(k.edit(&mut watch, heat.clone()).await.status, 202);

    k.grant(&mut admin, json!({ "role": "driver", "sched": "edit" })).await;
    let v = ok(watch.get(&url).await);
    let edits = "sched-add 0,sched-edit 0,sched-delete 1,warmup-set 0";
    assert_eq!((&v["level"], verbs(&v).join(",").as_str()), (&json!("edit"), edits));
    is(&k.edit(&mut watch, heat).await, 403, "not_allowed");
    assert_eq!(k.edit(&mut watch, delete("ch-1", 4)).await.status, 202);
    // only what the Pi knows, once it says so
    k.status(json!({ "verbs": ["wake", "warmup-set"] })).await;
    assert_eq!(verbs(&ok(watch.get(&url).await)), ["warmup-set 0"]);
    // a grant that ended
    let until = k.s.app.now() + 60_000;
    k.grant(&mut admin, json!({ "role": "driver", "sched": "edit", "expires_ms": until })).await;
    assert_eq!(watch.get(&url).await.status, 200);
    k.s.advance(60_001);
    is(&watch.get(&url).await, 404, "no_such_car");
}

#[tokio::test]
async fn an_edit_is_checked_here_first() {
    let (mut k, mut admin, login) = Kit::on().await;
    let to = format!("{}/commands", k.url());
    let mut pi = k.pi(&login).await;
    // never received: an edit has nothing to be one of
    is(&k.edit(&mut admin, delete("ch-1", 9)).await, 409, "sched_sharing_off");
    let list = k.list(5, 4, vec![charge(1, 2, "Home"), charge(2, 4, "Work"), warmup(1)]);
    assert_eq!(k.says(&mut pi, &list).await, Took::Shown);

    let text = [("Content-Type", "text/plain"), ("Idempotency-Key", "made-up-key-0001")];
    let body = delete("ch-1", 4).to_string();
    is(&admin.request("POST", &to, Some(body.as_bytes()), &text).await, 415, "json_only");
    is(&admin.post(&to, delete("ch-1", 4)).await, 400, "bad_input");
    for verb in ["wake", "charge-schedule-add", "ping", "summon", "nonsense"] {
        is(&k.edit(&mut admin, json!({ "verb": verb, "args": {} })).await, 400, "unknown_verb");
    }
    for (body, field) in [
        (delete("ch-1", 5), "base_version"),
        (delete("wu", 4), "item"),
        (json!({ "verb": "warmup-test-stop", "args": { "x": 1 } }), "x"),
        (json!({ "verb": "warmup-test-stop", "args": {}, "car_code": "123456" }), "car_code"),
    ] {
        let r = k.edit(&mut admin, body).await;
        is(&r, 400, "bad_args");
        assert_eq!(r.json()["error"]["field"], json!(field), "{}", r.text());
    }
    is(&k.edit(&mut admin, json!({ "verb": "sched-add", "slot": "cc-1" })).await, 400, "bad_input");

    // what changed here since the page loaded it
    for item in ["ch-2", "ch-9"] {
        let r = k.edit(&mut admin, delete(item, 3)).await;
        is(&r, 409, "changed_on_pi");
        assert_eq!(r.json()["error"]["current_ver"], json!(4));
    }
    let said = k.audited(&mut admin).await;
    assert_eq!((said[1].0.as_str(), said[1].1.as_str()), ("car-sched-edit-conflict", Some(ADMIN)));
    assert_eq!((k.fake.issued(), said.len()), (0, 3));

    // sent once, however often the page asks
    let r = k.edit_with(&mut admin, delete("ch-1", 3), "made-up-key-once").await;
    assert_eq!((r.status, &r.json()["tier"], &r.json()["replayed"]), (202, &json!(1), &json!(false)), "{}", r.text());
    let again = k.edit_with(&mut admin, delete("ch-1", 3), "made-up-key-once").await;
    assert_eq!((again.status, &again.json()["id"], &again.json()["replayed"]), (202, &r.json()["id"], &json!(true)));
    is(&k.edit_with(&mut admin, delete("ch-1", 4), "made-up-key-once").await, 409, "idempotency_mismatch");
    assert_eq!(k.fake.issued(), 1);

    // what the command service refuses comes back as it says (the limits are its own: car_commands.rs)
    *k.fake.refuses.lock().unwrap() = Some(ApiError::conflict("pi_offline", "Offline."));
    is(&k.edit(&mut admin, delete("ch-1", 4)).await, 409, "pi_offline");
    *k.fake.refuses.lock().unwrap() = None;
    assert_eq!(k.edit(&mut admin, json!({ "verb": "warmup-test-stop", "args": {} })).await.status, 202);

    // the Pi stops sharing
    assert_eq!(k.says(&mut pi, &k.off(6, 5)).await, Took::Shown);
    is(&k.edit(&mut admin, json!({ "verb": "warmup-test-start" })).await, 409, "sched_sharing_off");
    // control off
    ok(admin.post("/api/v1/car-control/off", json!({ "confirm_password": ADMIN_PASSWORD })).await);
    is(&k.edit(&mut admin, delete("ch-1", 4)).await, 404, "no_such_car");
}

#[tokio::test]
async fn edits_under_way_are_beside_the_list_and_their_end_sends_nothing() {
    let (mut k, mut admin, login) = Kit::on().await;
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    k.grant(&mut admin, json!({ "role": "driver", "sched": "edit" })).await;
    let mut pi = k.pi(&login).await;
    let list = k.list(5, 4, vec![charge(1, 2, "Home"), warmup(1)]);
    assert_eq!(k.says(&mut pi, &list).await, Took::Shown);

    let mut args = charge(1, 2, "Home");
    for x in ["id", "ver", "origin", "at_ms"] {
        args.as_object_mut().unwrap().remove(x);
    }
    (args["item"], args["base_version"], args["start"]) = (json!("ch-1"), json!(4), json!(200));
    assert_eq!(k.edit(&mut watch, json!({ "verb": "sched-edit", "args": args })).await.status, 202);
    k.answered(|_| {}).await;
    let v = ok(watch.get(&k.url()).await);
    let p = &v["pending"][0];
    assert_eq!((&p["verb"], &p["item"], &p["status"]), (&json!("sched-edit"), &json!("ch-1"), &json!("queued")));
    assert_eq!(v["items"][0]["start"], json!(120), "the list is the Pi's still");
    assert_eq!(ok(admin.get(&k.url()).await)["pending"][0]["you"], json!(false), "an admin sees everyone's");
    let now = k.s.app.now();
    let result = |ver, read_back| Some(ResSched { ver, item: "ch-1".into(), read_back });
    k.answered(|r| {
        (r.status, r.sched, r.at_ms, r.ended_ms) = ("done".into(), result(5, true), Some(5_000_500), Some(now));
    })
    .await;
    let v = ok(watch.get(&k.url()).await);
    assert_eq!((&v["pending"][0]["ver"], &v["pending"][0]["outcome"]), (&json!(5), &Value::Null));
    // the list it is in: saved, and whose version it is, for them and an admin
    let mut item = charge(1, 5, "Home");
    (item["start"], item["origin"]) = (json!(200), json!("sm"));
    let mut next = k.list(6, 5, vec![item, warmup(1)]);
    next["origin"] = json!("sm");
    assert_eq!(k.says(&mut pi, &next).await, Took::Shown);
    let v = ok(watch.get(&k.url()).await);
    assert_eq!(v["pending"][0]["outcome"], json!("saved"));
    let first = v["pending"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(*k.fake.listed.lock().unwrap(), [(first, Outcome::Saved)]);
    assert_eq!((&v["recent"][0]["you"], v["recent"][0].get("by")), (&json!(true), None));
    let v = ok(admin.get(&k.url()).await);
    assert_eq!((&v["recent"][0]["by"]["name"], &v["recent"][0]["you"]), (&json!(WATCH), &json!(false)));
    k.s.advance(2 * 60_000);
    assert_eq!(ok(watch.get(&k.url()).await)["pending"], json!([]), "shown two minutes");

    // the admin's own: not told to the driver; refused by the Pi as changed, said in the admin's name
    assert_eq!(k.edit(&mut admin, delete("ch-1", 5)).await.status, 202);
    assert_eq!(ok(watch.get(&k.url()).await)["pending"], json!([]));
    let now = k.s.app.now();
    k.answered(|r| {
        (r.status, r.code, r.ended_ms) = ("refused".into(), Some("changed_on_pi".into()), Some(now));
        r.sched = result(6, true);
    })
    .await;
    let p = ok(admin.get(&k.url()).await)["pending"][0].clone();
    assert_eq!((&p["code"], &p["ver"]), (&json!("changed_on_pi"), &json!(6)));
    let said = k.audited(&mut admin).await;
    let last = said.last().unwrap();
    assert_eq!((last.0.as_str(), last.1.as_str()), ("car-sched-edit-conflict", Some(ADMIN)));

    // every other end: changed again, not seen, and nobody knows
    for (n, status, sched, want) in [
        (10, "done", result(7, true), "changed_again"),
        (20, "done", result(1, false), "not_seen"),
        (30, "unknown", None, "cleared"),
    ] {
        assert_eq!(k.edit(&mut admin, delete("ch-1", 5)).await.status, 202);
        let now = k.s.app.now();
        k.answered(|r| {
            (r.status, r.sched, r.at_ms, r.ended_ms) = (status.into(), sched, Some(9_000_000), Some(now));
        })
        .await;
        assert_eq!(ok(admin.get(&k.url()).await)["pending"][0]["outcome"], Value::Null, "{want}");
        k.s.advance(31 * 60_000 - 30_000);
        if want != "not_seen" {
            let list = k.list(n, n, vec![charge(1, 5, "Home"), warmup(1)]);
            assert_eq!(k.says(&mut pi, &list).await, Took::Shown);
        }
        assert_eq!(ok(admin.get(&k.url()).await)["pending"][0]["outcome"], json!(want));
        k.s.advance(5 * 60_000);
        assert_eq!(ok(admin.get(&k.url()).await)["pending"], json!([]), "{want}");
    }
    // how each ended goes to the command service, so the history does not wait for it
    let told: Vec<Outcome> = k.fake.listed.lock().unwrap().iter().map(|l| l.1).collect();
    // (the one that was not seen is noted with the list after it)
    assert_eq!(told, [Outcome::Saved, Outcome::ChangedAgain, Outcome::Cleared, Outcome::NotSeen]);
    // five were sent because someone pressed something; however they ended nothing more was, and nothing to the Pi
    assert_eq!(k.fake.issued(), 5);
    assert!(pi.heard_nothing(500).await);
    let mut admin = k.restart().await;
    let v = ok(admin.get(&k.url()).await);
    assert_eq!((&v["recent"][0]["ver"], &v["pending"]), (&json!(30), &json!([])));
    assert_eq!(k.fake.issued(), 5);
}

/// The `sched` events of a stream's text.
fn sched_events(text: &str) -> Vec<Value> {
    let of = |e: &str| {
        let data = e.lines().find_map(|l| l.strip_prefix("data: "))?;
        e.contains("event: sched\n").then(|| serde_json::from_str(data).unwrap())
    };
    text.split("\n\n").filter_map(of).collect()
}

type Stream = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

async fn open(c: &Client) -> Stream {
    let cookie: Vec<String> = c.cookies.iter().map(|(a, b)| format!("{a}={b}")).collect();
    let mut s = c.open_stream("/api/v1/events", &[("Cookie", cookie.join("; ").as_str())]).await;
    read_until(&mut s, "event: nows", 10_000).await;
    s
}

/// The `sched` events of the stream up to the first one (or of `ms`).
async fn heard(s: &mut Stream, ms: u64) -> Vec<Value> {
    sched_events(&read_until(s, "event: sched", ms).await)
}

#[tokio::test]
async fn open_pages_hear_of_it_and_only_those_who_may() {
    let (mut k, mut admin, login) = Kit::on().await;
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    let mut pi = k.pi(&login).await;
    let (mut a, mut w) = (open(&admin).await, open(&watch).await);
    // the list's version to who may see it, nothing to one with no right to
    let list = k.list(5, 4, vec![charge(1, 2, "Home"), warmup(1)]);
    assert_eq!(k.says(&mut pi, &list).await, Took::Shown);
    let of = heard(&mut a, 10_000).await[0].clone();
    assert_eq!((&of["car"], &of["ver"], &of["shared"]), (&json!(k.slug()), &json!(4), &json!(true)));
    assert_eq!((&of["car_read"]["state"], &of["pending_changed"]), (&json!("asleep"), &json!([])));
    assert!(!of.to_string().contains("Home"), "{of}");
    assert!(heard(&mut w, 500).await.is_empty());
    k.grant(&mut admin, json!({ "role": "driver", "sched": "edit" })).await;

    // an admin's command: theirs alone
    assert_eq!(k.edit(&mut admin, delete("ch-1", 4)).await.status, 202);
    k.answered(|r| r.status = "accepted".into()).await;
    let id = k.fake.rows.lock().unwrap()[0].id.clone();
    assert_eq!(heard(&mut a, 10_000).await[0]["pending_changed"], json!([id]));
    assert!(heard(&mut w, 500).await.is_empty());
    // the driver's own: to both
    assert_eq!(k.edit(&mut watch, delete("ch-1", 4)).await.status, 202);
    k.answered(|_| {}).await;
    assert_eq!((heard(&mut a, 10_000).await.len(), heard(&mut w, 10_000).await.len()), (1, 1));

    // the warm-up: at once, then at most every 5 s with the newest; its reading's age alone is no change
    let warm = |state: &str, age: u64| {
        json!({ "sched_ver": 4, "warmup": {
            "state": state, "test": false, "in_window": true, "since_ms": 1, "held": true, "pack_min_dc": -31,
            "pack_max_dc": 12, "plugged_in": null, "age_ms": age } })
    };
    k.status(warm("waiting", 1)).await;
    let of = heard(&mut w, 10_000).await[0]["warmup_status"].clone();
    assert_eq!((&of["state"], &of["held"]), (&json!("waiting"), &json!(true)));
    for (state, age) in [("waiting", 900), ("outside_window", 1), ("waiting", 1), ("cooldown", 1)] {
        k.status(warm(state, age)).await;
    }
    assert!(heard(&mut w, 1_000).await.is_empty());
    let of = heard(&mut w, 10_000).await;
    assert_eq!((of.len(), &of[0]["warmup_status"]["state"]), (1, &json!("cooldown")));
    let v = ok(watch.get(&k.url()).await);
    assert_eq!((&v["warmup"]["status"]["held"], &v["warmup"]["status"]["pack_min_dc"]), (&json!(true), &json!(-31)));
    assert_eq!(v["pi"], json!({ "online": true, "ble": "connected", "control_on": true }));
    // the Pi has a newer list, said twice: it is on its way
    for updating in [false, true] {
        k.status(json!({ "sched_ver": 9 })).await;
        assert_eq!(ok(admin.get(&k.url()).await)["updating"], json!(updating));
    }
    assert_eq!(k.says(&mut pi, &k.list(6, 9, vec![warmup(1)])).await, Took::Shown);
    assert_eq!(ok(admin.get(&k.url()).await)["updating"], json!(false));
    // gone quiet, or gone
    k.s.advance(sched::FRESH_MS + 60_000);
    let v = ok(admin.get(&k.url()).await);
    assert_eq!((&v["pi"]["online"], &v["ver"]), (&json!(false), &json!(9)), "still shown");
    k.status(json!({})).await;
    assert_eq!(ok(admin.get(&k.url()).await)["pi"]["online"], json!(true));
    drop(pi);
    for _ in 0..100 {
        if ok(admin.get(&k.url()).await)["pi"]["online"] == json!(false) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("online without a connection");
}
