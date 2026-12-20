//! A server with the built-in broker, a paired car, and a fake Sentry USB (the Pi) that signs in to it over TLS and
//! answers as docs/car-control.md I.3 to I.5 say, with [`carlink::checks`] and a simulated car. Made-up cars, VINs and
//! keys only. Time is the test server's clock ([`Kit::later`]): it moves only when a test says so.
#![allow(dead_code)]

pub mod pi;
pub mod scheds;

#[allow(unused_imports)] // (not every test file uses each of them)
pub use pi::{Acts, Link, World};

use carlink::keys::{self, Side};
use carlink::registry::Group;
use engine::Engine;
use ingest::pi_logs::PiLogs;
use model::{Car, CarId, VinInfo};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use web::resources::mqtt_broker::BrokerService;
use web::resources::notices::Sources;
use web::testkit::{ADMIN_PASSWORD, Client, Res, TestServer};

pub const BROKER: &str = "/api/v1/integrations/mqtt-broker";
pub const SETTINGS: &str = "/api/v1/settings/car-control";
/// Of the accounts [`member`] makes.
pub const PASSWORD: &str = "a long enough password here";
pub const VIN: &str = "5YJYGCEK0RF000001";
pub const GROUPS: [&str; 8] = ["security", "access", "comfort", "charging", "alerts", "media", "software", "admin"];
pub const MIN: u64 = 60_000;
pub const HOUR: u64 = 60 * MIN;

pub struct Kit {
    pub s: TestServer,
    pub engine: Engine,
    pub car: CarId,
    pub blue: CarId,
    /// The Pi's broker login.
    pub login: (String, String),
    pub pi: Arc<Mutex<World>>,
    pub pi_logs: Arc<PiLogs>,
    /// What a test changes of the server from its next start on.
    pub tune: Tune,
    cert: PathBuf,
    /// The broker's task, with car control in it: it holds the server, so it ends only with a restart.
    broker: Option<tokio::task::JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

/// The last hand on a server being built ([`Kit::tune`]).
pub type Tune = Arc<dyn Fn(web::Builder) -> web::Builder + Send + Sync>;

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
    cert: &Path,
    logs: &Arc<PiLogs>,
    tune: &Tune,
) -> impl FnOnce(web::Builder) -> web::Builder + use<> {
    let (e, cert, logs, tune) = (e.clone(), cert.to_path_buf(), logs.clone(), tune.clone());
    move |b| {
        let b = b
            .cars(Arc::new(web::FixedCars(cars.into_iter().collect())))
            .service(Arc::new(e))
            .service(Arc::new(BrokerService::new()))
            .service(Arc::new(web::resources::mqtt::Network { web_port: 8443, upload_port: 8444 }))
            .service(Arc::new(Sources { certificate: Some(cert), ..Sources::default() }))
            .requests_per_minute(1_000_000)
            .service(logs);
        tune(b)
    }
}

/// Polls until `done`; panics with `what` after ten seconds.
pub async fn wait(what: &str, mut done: impl AsyncFnMut() -> bool) {
    for _ in 0..400 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("not within 10 s: {what}");
}

pub fn is(r: &Res, status: u16, code: &str) {
    assert_eq!((r.status, r.code().as_deref()), (status, Some(code)), "{}", r.text());
}

pub fn ok(r: Res) -> Value {
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()
}

static KEYS: AtomicU32 = AtomicU32::new(0);

/// An `Idempotency-Key` not used yet.
pub fn new_key() -> String {
    format!("test-key-{:08}", KEYS.fetch_add(1, Ordering::Relaxed))
}

/// A watch-only account of these, signed in, that sees the car; and its id.
pub async fn member(k: &Kit, admin: &mut Client, name: &str) -> (Client, String) {
    let body = json!({
        "name": name, "password": PASSWORD, "role": "watch", "cars": [k.slug()],
        "confirm_password": web::testkit::ADMIN_PASSWORD,
    });
    let r = admin.post("/api/v1/accounts", body).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let mut c = k.s.client();
    ok(c.post("/api/v1/session", json!({ "name": name, "password": PASSWORD })).await);
    (c, account_id(admin, name).await)
}

pub async fn account_id(admin: &mut Client, name: &str) -> String {
    let all = ok(admin.get("/api/v1/accounts").await);
    let found = all["items"].as_array().unwrap().iter().find(|a| a["name"] == name).unwrap();
    found["id"].as_str().unwrap().to_string()
}

impl Kit {
    /// The broker on and the car paired with a fake Pi (not connected yet): state `pinned`, control off.
    pub async fn paired() -> (Kit, Client) {
        let (mut k, mut admin) = Kit::unpaired().await;
        k.pair(&mut admin).await;
        (k, admin)
    }

    pub async fn unpaired() -> (Kit, Client) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let car = db.create_car(made_up_car("Red Car")).unwrap().id;
        let blue = db.create_car(made_up_car("Blue Car")).unwrap().id;
        let limits = ingest::pi_logs::Limits { free_space: |_| u64::MAX, ..Default::default() };
        let pi_logs = PiLogs::with_limits(&data, v.clone(), gate::Gate::memory(), limits);
        let tune: Tune = Arc::new(|b: web::Builder| b);
        let engine = Engine::new(db, ingest::Store::new(data.join("can"), v), engine::Options::default());
        let cert = dir.path().join("cert.pem");
        let s = TestServer::start_with(build(&engine, [car, blue], &cert, &pi_logs, &tune)).await;
        std::fs::copy(s.dir.path().join("data/tls/cert.pem"), &cert).unwrap();
        let pi = Arc::new(Mutex::new(World::new(&format!("c{car}"), s.clock_ms.clone())));
        let login = Default::default();
        let mut k = Kit { s, engine, car, blue, login, pi, pi_logs, tune, cert, broker: None, _dir: dir };
        let mut admin = k.s.admin().await;
        let on = json!({ "version": 0, "enabled": true, "confirm_password": ADMIN_PASSWORD });
        ok(admin.put(BROKER, on).await);
        k.spawn().await;
        (k, admin)
    }

    /// The car paired with the fake Pi's key (again, when it was), as its two owners would.
    pub async fn pair(&mut self, admin: &mut Client) {
        let (car, pi) = (self.car, self.pi.clone());
        self.login = Kit::pair_car(admin, car, &pi).await;
    }

    /// Pairs `car` with the Pi `pi`: its login.
    pub async fn pair_car(admin: &mut Client, car: CarId, pi: &Mutex<World>) -> (String, String) {
        let url = format!("/api/v1/cars/c{car}/control/pairing");
        let r = admin.post(&url, json!({ "vin": VIN, "confirm_password": ADMIN_PASSWORD })).await;
        assert_eq!(r.status, 201, "{}", r.text());
        let v = r.json();
        let text = |v: &Value| v.as_str().unwrap().to_string();
        let login = (text(&v["started"]["login"]["username"]), text(&v["password"]));
        let public = {
            let mut w = pi.lock().unwrap();
            w.pair(v["sentry_mate"]["key"].as_str().unwrap(), v["vin_h"].as_str().unwrap());
            w.public()
        };
        let pin = json!({
            "pi_key": keys::key_text(Side::Pi, &public), "fingerprint": keys::fingerprint(&public),
            "fingerprint_matches": true, "login": login.0, "confirm_password": ADMIN_PASSWORD,
        });
        assert_eq!(ok(admin.put(&url, pin).await)["state"], "pinned");
        login
    }

    /// Paired, the Pi connected and verified, the car's control on with every group, also on the Pi.
    pub async fn ready() -> (Kit, Client, Link) {
        let (k, mut admin) = Kit::paired().await;
        let link = k.connect().await;
        link.status();
        k.verified(&mut admin).await;
        let car = json!({ "enabled": true, "groups": GROUPS, "remote_start": true });
        k.settings(&mut admin, json!({ "enabled": true, "cars": { k.slug(): car } })).await;
        (k, admin, link)
    }

    /// [`Kit::ready`] with the schedules on too, here and on the Pi, which has `items` (a car's are in the car as well)
    /// and said so.
    pub async fn scheds(items: &[(&str, Value)]) -> (Kit, Client, Link) {
        let (k, mut admin, link) = Kit::ready().await;
        let groups: Vec<&str> = GROUPS.into_iter().chain(["schedules"]).collect();
        k.settings(&mut admin, json!({ "cars": { k.slug(): { "groups": groups } } })).await;
        {
            let mut w = k.world();
            w.allow.push(Group::Schedules);
            w.read_car();
            items.iter().for_each(|(id, v)| drop(w.page_puts(id, v.clone())));
        }
        link.status();
        link.sched();
        k.listed(&mut admin).await;
        (k, admin, link)
    }

    /// Waits until the server shows the list the Pi has now; the page's answer.
    pub async fn listed(&self, c: &mut Client) -> Value {
        let mut last = Value::Null;
        for _ in 0..400 {
            last = self.schedules(c).await;
            if last["ver"] == json!(self.world().scheds.ver) {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("not the list of the Pi: {last}");
    }

    pub async fn schedules(&self, c: &mut Client) -> Value {
        ok(c.get(&self.url("/schedules")).await)
    }

    /// `POST`s a command to the schedules' route.
    pub async fn edit(&self, c: &mut Client, verb: &str, args: Value) -> Res {
        let (body, key) = (json!({ "verb": verb, "args": args }).to_string(), new_key());
        let h = [("content-type", "application/json"), ("idempotency-key", key.as_str())];
        c.request("POST", &self.url("/schedules/commands"), Some(body.as_bytes()), &h).await
    }

    /// Sends an edit that must be taken: its id.
    pub async fn edited(&self, c: &mut Client, verb: &str, args: Value) -> String {
        let r = self.edit(c, verb, args).await;
        assert_eq!(r.status, 202, "{verb}: {}", r.text());
        r.json()["id"].as_str().unwrap().to_string()
    }

    /// Waits until the edit `id` came to `outcome`; how the page lists it.
    pub async fn outcome(&self, c: &mut Client, id: &str, outcome: &str) -> Value {
        let mut last = Value::Null;
        for _ in 0..400 {
            last = self.schedules(c).await["pending"].clone();
            if let Some(p) = last.as_array().unwrap().iter().find(|p| p["id"] == id && p["outcome"] == outcome) {
                return p.clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{id} is not {outcome}: {last}");
    }

    pub async fn verified(&self, admin: &mut Client) {
        let url = self.url("/control/pairing");
        wait("the pairing is verified", async || ok(admin.get(&url).await)["state"] == "verified").await;
    }

    pub async fn settings(&self, admin: &mut Client, body: Value) {
        self.put(admin, SETTINGS, body).await;
    }

    /// `PUT`s `body` with the version and the admin's password.
    pub async fn put(&self, c: &mut Client, path: &str, mut body: Value) -> Value {
        body["version"] = ok(c.get(path).await)["version"].clone();
        body["confirm_password"] = json!(ADMIN_PASSWORD);
        ok(c.put(path, body).await)
    }

    async fn spawn(&mut self) {
        // (as `serve` does)
        self.broker = Some(web::resources::mqtt_broker::spawn(self.s.app.clone()));
        let b = self.s.app.service::<BrokerService>().unwrap();
        wait("the broker started", async || b.applied().is_some()).await;
        // (it was on before this start: nothing says when the rest runs)
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    pub async fn restart(&mut self) {
        self.restart_inner(None).await;
    }

    /// [`Kit::restart`], with `between` run once the old server is gone and before the new one starts: what is done to
    /// its records while the program is stopped.
    pub async fn restart_with(&mut self, between: impl FnOnce() + Send + 'static) {
        self.restart_inner(Some(Box::new(between))).await;
    }

    async fn restart_inner(&mut self, between: Option<Box<dyn FnOnce() + Send>>) {
        // (a restart of the program ends all of it: the broker's task holds the old server, whose car control would
        // else go on looking at the clock and the pairings beside the new one, over the same records and key files)
        if let Some(old) = self.broker.take() {
            old.abort();
            let _ = old.await;
        }
        let f = build(&self.engine, [self.car, self.blue], &self.cert, &self.pi_logs, &self.tune);
        let Some(between) = between else {
            self.s.restart_between(f, axum::Router::new(), |_, _| {}).await;
            self.spawn().await;
            return;
        };
        // (the aborted task leaves work of the old car control already on a blocking thread, and its pairing watches
        // hold it while they look: `between` waits until nothing holds the old server any more, 5 s at most, as old
        // connections still closing hold it too)
        let old = self.s.app.downgrade();
        self.s
            .restart_between(f, axum::Router::new(), move |_, _| {
                for _ in 0..100 {
                    if old.upgrade().is_none() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                between();
            })
            .await;
        self.spawn().await;
    }

    /// The data folder of the cars' records.
    pub fn data(&self) -> PathBuf {
        self._dir.path().join("data")
    }

    pub fn slug(&self) -> String {
        format!("c{}", self.car)
    }

    pub fn url(&self, rest: &str) -> String {
        format!("/api/v1/cars/c{}{rest}", self.car)
    }

    pub fn now(&self) -> u64 {
        self.s.clock_ms.load(Ordering::Relaxed)
    }

    pub fn world(&self) -> MutexGuard<'_, World> {
        self.pi.lock().unwrap()
    }

    /// The Pi's next connection.
    pub async fn connect(&self) -> Link {
        Link::open(self, &self.login, Some(self.pi.clone()), None).await
    }

    /// `ms` later, with a fresh status of the Pi that the server has read.
    pub async fn later(&self, admin: &mut Client, link: &Link, ms: u64) {
        self.s.advance(ms);
        link.status();
        self.heard(admin).await;
    }

    /// The server has a status of the Pi of now.
    pub async fn heard(&self, admin: &mut Client) {
        let url = self.url("/control");
        wait("the status came", async || {
            let r = ok(admin.get(&url).await)["reachability"].clone();
            r["online"] == true && r["status_age_ms"] == 0
        })
        .await;
    }

    pub async fn send_with(&self, c: &mut Client, body: Value, key: &str) -> Res {
        let h = [("content-type", "application/json"), ("idempotency-key", key)];
        c.request("POST", &self.url("/commands"), Some(body.to_string().as_bytes()), &h).await
    }

    pub async fn send(&self, c: &mut Client, body: Value) -> Res {
        self.send_with(c, body, &new_key()).await
    }

    /// Sends a command that must be taken: its id.
    pub async fn sent(&self, c: &mut Client, verb: &str, args: Value) -> String {
        let r = self.send(c, json!({ "verb": verb, "args": args })).await;
        assert_eq!(r.status, 202, "{verb}: {}", r.text());
        r.json()["id"].as_str().unwrap().to_string()
    }

    pub async fn command(&self, c: &mut Client, id: &str) -> Value {
        ok(c.get(&self.url(&format!("/commands/{id}"))).await)
    }

    pub async fn history(&self, c: &mut Client) -> Vec<Value> {
        ok(c.get(&self.url("/commands")).await)["items"].as_array().unwrap().clone()
    }

    async fn until_so(&self, c: &mut Client, id: &str, what: &str, so: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        for _ in 0..400 {
            last = self.command(c, id).await;
            if so(&last) {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{id} is not {what}: {last}");
    }

    /// Waits for a command's status.
    pub async fn until(&self, c: &mut Client, id: &str, status: &str) -> Value {
        self.until_so(c, id, status, |v| v["status"] == status).await
    }

    /// Waits for what is known of its effect.
    pub async fn confirm(&self, c: &mut Client, id: &str, state: &str) -> Value {
        self.until_so(c, id, state, |v| v["confirm"]["state"] == state).await
    }

    /// Waits until the Pi got the command `id`.
    pub async fn came(&self, id: &str) -> Value {
        wait("the command came", async || self.world().got.iter().any(|r| r["id"] == id)).await;
        self.world().req(id)
    }

    /// Gives an account rights on the car.
    pub async fn grant(&self, admin: &mut Client, account: &str, grant: Value) {
        let path = format!("/api/v1/accounts/{account}/car-control");
        self.put(admin, &path, json!({ "cars": { self.slug(): grant } })).await;
    }

    /// A CAN frame of the car that the server gets now (its other signals are 0).
    pub fn frame(&self, id: u32, values: &[(&str, f64)]) {
        assert!(self.engine.live_can_open(self.car).is_some());
        let msg = dbc::Profile::Tesla3Y.dbc().messages.get(&id).unwrap();
        let (bytes, _) = dbc::encode_message(msg, values).unwrap();
        let mut data = [0u8; 64];
        data[..bytes.len()].copy_from_slice(&bytes);
        let time_us = engine::now_ms() * 1000;
        let f = logfmt::Frame { time_us, bus: 0, id, extended: false, len: bytes.len() as u8, data };
        assert!(self.engine.live_can_frames(self.car, &[f]));
    }

    /// The same, again and again until the server picks the signals out of the live frames: it starts to a moment
    /// after the pairing, and one frame of before that says nothing.
    pub async fn watched_frame(&self, id: u32, values: &[(&str, f64)]) {
        wait("the signals are watched", async || {
            self.frame(id, values);
            self.engine.live_can_watched(self.car, values[0].0).is_some()
        })
        .await;
    }

    /// The codes of the audit log's entries that start with `start`, oldest first, with what they say.
    pub async fn audit(&self, admin: &mut Client, start: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for r in ok(admin.get("/api/v1/audit?limit=500").await)["items"].as_array().unwrap() {
            let code = r["action"].as_str().unwrap();
            if code.starts_with(start) {
                out.push((code.to_string(), r["summary"].as_str().unwrap().to_string()));
            }
        }
        out.reverse();
        out
    }

    /// What the entries `code` say, once there are `times` of them.
    pub async fn audited(&self, admin: &mut Client, code: &str, times: usize) -> Vec<String> {
        let mut found = Vec::new();
        for _ in 0..400 {
            found = self.audit(admin, code).await.into_iter().filter(|(c, _)| c == code).map(|(_, s)| s).collect();
            if found.len() >= times {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(found.len(), times, "{code}: {found:?}");
        found
    }

    pub async fn notice(&self, c: &mut Client, code: &str) -> Option<Value> {
        let all = ok(c.get("/api/v1/notices").await);
        all["items"].as_array().unwrap().iter().find(|n| n["code"] == code).cloned()
    }

    /// The banners of `GET control`, by code.
    pub async fn banners(&self, c: &mut Client) -> BTreeMap<String, Value> {
        let v = ok(c.get(&self.url("/control")).await);
        let all = v["banners"].as_array().unwrap().iter();
        all.map(|b| (b["code"].as_str().unwrap().to_string(), b.clone())).collect()
    }
}

/// The `data:` of the events `name` in what a stream sent.
pub fn events(text: &str, name: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for block in text.replace('\r', "").split("\n\n") {
        if block.lines().any(|l| l == format!("event: {name}"))
            && let Some(d) = block.lines().find_map(|l| l.strip_prefix("data: "))
        {
            out.push(serde_json::from_str(d).unwrap());
        }
    }
    out
}
