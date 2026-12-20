//! The fake Pi: what it keeps ([`World`], with its simulated car) and its connection ([`Link`]).

use super::scheds::Scheds;
use super::{GROUPS, Kit, wait};
use bytes::{Bytes, BytesMut};
use carlink::carcode::{self, CodeResult, Slot};
use carlink::checks::{self, Cached, Lookups, Outcome};
use carlink::envelope::{self, Kind};
use carlink::keys::{self, Side};
use carlink::park::{self, Bcs, Drive, Gate};
use carlink::registry::{self, Group, Verb};
use carlink::{enc, log};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use web::broker::codec::{self, Connect, Packet, Publish, Will};
use web::control::confirm;

/// What the Pi does with a car command it accepted.
#[derive(Debug, Clone, PartialEq)]
pub enum Acts {
    /// Runs it at once and answers.
    Runs,
    /// Says `accepted` and no more (the test ends it: [`Link::finish`]).
    Waits,
    /// Keeps it and says nothing.
    Silent,
}

#[derive(Default, Clone)]
struct Answers {
    accepted: Option<Bytes>,
    end: Option<Bytes>,
    orphaned: bool,
    /// Only of the Pi's own schedules: these wait beside the executor (E.2).
    pi_only: bool,
}

/// What the Pi publishes, in order.
pub type Out = Vec<(Kind, Bytes)>;

pub struct World {
    pub slug: String,
    clock: Arc<AtomicU64>,
    pub seed: [u8; 32],
    sm: Option<(String, keys::VerifyingKey)>,
    pub vin_h: String,
    pub last_seq: u64,
    answers: HashMap<String, Answers>,
    idems: HashMap<String, String>,
    /// The envelopes of the commands as they came.
    raw: HashMap<String, Bytes>,
    pub log: Vec<String>,
    pub prev_conn: Option<String>,
    pub acts: Acts,
    /// How far the Pi's clock is off.
    pub clock_off_ms: i64,
    pub clock_synced: bool,
    pub control_on: bool,
    pub allow: Vec<Group>,
    pub ble: &'static str,
    /// More of its status, at the top level.
    pub more: Map<String, Value>,
    /// The command of someone else (its own page) that it works on: (id, verb). Each other one is refused as `busy`.
    pub busy: Option<(String, String)>,
    /// What it answers is on its way for long: it stays in `held` until the test publishes it.
    pub holds: bool,
    pub held: Out,
    /// A cancel only asks a command under way to stop: it ends later ([`Link::finish`]), as with a real one.
    pub slow_stop: bool,
    pub car_code_switch: bool,
    /// Whether the statuses say that the switch is on (a status is always of a moment ago).
    pub told_car_code: bool,
    pub slots: HashMap<String, Slot>,
    /// The car: state key to value.
    pub state: Map<String, Value>,
    pub gear: &'static str,
    /// Every send to the car: what, and when.
    pub sends: Vec<(String, u64)>,
    /// The commands as they came (opened), each once, also those dropped.
    pub got: Vec<Value>,
    pub drops: Vec<&'static str>,
    /// An unlock waits for a door: the id, and until when.
    pub relock: Option<(String, u64)>,
    pub scheds: Scheds,
    /// The charge and precondition schedules in the car itself: id to fields.
    pub car_list: BTreeMap<String, Value>,
}

impl Lookups for World {
    fn id_cache(&self, id: &str) -> Cached {
        match self.answers.get(id) {
            None => Cached::No,
            Some(a) if a.end.is_some() => Cached::Final,
            Some(a) if a.orphaned => Cached::Orphaned,
            Some(a) if a.accepted.is_some() => Cached::Accepted,
            Some(_) => Cached::InProgress,
        }
    }

    fn car_code(&mut self, slot: &str, code: &str, now_ms: u64) -> CodeResult {
        carcode::check(self.slots.get_mut(slot), code, now_ms)
    }

    fn caps_ok(&self, _: &Verb, _: &Map<String, Value>) -> bool {
        true
    }

    fn idem_earlier(&self, idem: &str) -> Option<String> {
        self.idems.get(idem).cloned()
    }

    fn executor_busy(&self) -> bool {
        self.busy.is_some() || self.answers.values().any(|a| a.accepted.is_some() && a.end.is_none() && !a.pi_only)
    }

    fn store_queue_full(&self) -> bool {
        false
    }
}

impl World {
    pub fn new(slug: &str, clock: Arc<AtomicU64>) -> World {
        let state = json!({
            "asleep": false, "locked": true, "doors_open": 0, "frunk_open": false, "trunk_open": false,
            "charge_port_open": false, "hvac_on": false, "sentry_on": false, "user_present": false,
        });
        World {
            slug: slug.into(),
            clock,
            seed: [7; 32],
            sm: None,
            vin_h: String::new(),
            last_seq: 0,
            answers: HashMap::new(),
            idems: HashMap::new(),
            raw: HashMap::new(),
            log: Vec::new(),
            prev_conn: None,
            acts: Acts::Runs,
            clock_off_ms: 0,
            clock_synced: true,
            control_on: true,
            allow: GROUPS.iter().map(|g| Group::from_allow_name(g).unwrap()).collect(),
            ble: "connected",
            more: Map::new(),
            busy: None,
            holds: false,
            held: Vec::new(),
            slow_stop: false,
            car_code_switch: false,
            told_car_code: false,
            slots: HashMap::new(),
            state: state.as_object().unwrap().clone(),
            gear: "P",
            sends: Vec::new(),
            got: Vec::new(),
            drops: Vec::new(),
            relock: None,
            scheds: Scheds::new(),
            car_list: BTreeMap::new(),
        }
    }

    pub fn public(&self) -> [u8; 32] {
        envelope::signing_key(&self.seed).verifying_key().to_bytes()
    }

    pub fn pair(&mut self, smk: &str, vin_h: &str) {
        let public = keys::parse_key_text(Side::Sm, smk).unwrap();
        self.sm = Some((keys::kid(&public), keys::check_public(&public).unwrap()));
        (self.vin_h, self.last_seq, self.prev_conn) = (vin_h.into(), 0, None);
        self.scheds.paired();
        self.note("pair", json!({ "what": "paired" }));
    }

    pub fn now(&self) -> u64 {
        (self.clock.load(Ordering::Relaxed) as i64 + self.clock_off_ms) as u64
    }

    /// The kid of the command key it was paired with.
    pub fn sm_kid(&self) -> String {
        self.sm.as_ref().unwrap().0.clone()
    }

    /// An envelope of the Pi's.
    pub fn seal(&self, kind: Kind, v: &Value) -> Bytes {
        Bytes::from(envelope::seal(kind, &envelope::signing_key(&self.seed), v.to_string().as_bytes()))
    }

    /// One more line of the log; what publishes it.
    pub fn note(&mut self, kind: &str, mut more: Value) -> (Kind, Bytes) {
        let prev = self.log.last().map_or_else(|| log::GENESIS.to_string(), |l| log::entry_hash(l.as_bytes()));
        more["n"] = json!(self.log.len() + 1);
        more["prev"] = json!(prev);
        more["at_ms"] = json!(self.now());
        more["kind"] = json!(kind);
        self.log.push(more.to_string());
        self.batch(self.log.len(), self.log.len())
    }

    fn batch(&self, from: usize, to: usize) -> (Kind, Bytes) {
        let entries: Vec<String> = self.log[from - 1..to].iter().map(|l| enc::b64url(l.as_bytes())).collect();
        (Kind::Log, self.seal(Kind::Log, &json!({ "v": 1, "car": self.slug, "first_n": from, "entries": entries })))
    }

    /// A status payload of the connection `conn`, its `n`th.
    pub fn status(&self, conn: &str, n: u64) -> Value {
        let state = |k: &str| self.state[k].clone();
        let mut v = json!({
            "v": 1, "car": self.slug, "vin_h": self.vin_h, "pi_kid": keys::kid(&self.public()),
            "sm_kid": self.sm.as_ref().unwrap().0, "conn": conn, "n": n, "pi_ms": self.now() - 300,
            "clock_synced": self.clock_synced, "control_on": self.control_on,
            "allow": self.allow.iter().map(|g| g.name()).collect::<Vec<_>>(),
            "ble": self.ble, "rssi": -58, "session": { "vcsec": true, "infotainment": true },
            "vehicle": {
                "asleep": state("asleep"), "user_present": state("user_present"), "gear": self.gear,
                "gear_age_ms": 1000,
                "bcs": {
                    "locked": state("locked"), "doors_open": state("doors_open"), "frunk_open": state("frunk_open"),
                    "trunk_open": state("trunk_open"), "charge_port_open": state("charge_port_open"), "age_ms": 500,
                },
            },
            "last_seq": self.last_seq, "access_used_hour": 0, "car_code_slots": self.slots.len(),
            "car_code_required": self.told_car_code, "relock_s": 60,
            "verbs": registry::VERBS.iter().filter(|v| !v.internal).map(|v| v.name).collect::<Vec<_>>(),
            "version": "1.0.0", "log_n": self.log.len(), "limits": {},
        });
        if self.shares() {
            (v["warmup"], v["sched_ver"]) = (self.warmup_status(), json!(self.scheds.ver));
        }
        if let Some(p) = &self.prev_conn {
            v["prev_conn"] = json!(p);
        }
        if let Some((id, verb)) = &self.busy {
            v["busy"] = json!({ "id": id, "verb": verb });
        }
        v.as_object_mut().unwrap().extend(self.more.clone());
        v
    }

    /// The payload of an answer to `req`.
    pub fn result(&self, req: &Value, status: &str, code: &str, msg: &str) -> Value {
        let mut v = json!({
            "v": 1, "car": self.slug, "id": req["id"], "seq": req["seq"], "status": status, "code": code,
            "at_ms": self.now(),
        });
        if status != "accepted" {
            v["msg"] = json!(msg);
            v["took_ms"] = json!(900);
            (v["woke"], v["attempts"]) = (json!(false), json!(u32::from(status == "done")));
            (v["before"], v["after"]) = (json!({}), json!({}));
            v["log_n"] = json!(self.log.len().max(1));
        }
        v
    }

    /// The final of a command: its log entry, then the answer, kept to be sent again. `sched`: the version and item of an
    /// edit (D.6).
    pub(super) fn end(
        &mut self,
        req: &Value,
        status: &str,
        code: &str,
        msg: &str,
        read: [Map<String, Value>; 2],
        sched: Option<Value>,
    ) -> Out {
        let entry = json!({
            "id": req["id"], "verb": req["verb"], "actor": req["actor"], "seq": req["seq"], "status": status,
            "code": code,
        });
        let line = self.note("cmd", entry);
        let mut v = self.result(req, status, code, msg);
        let [before, after] = read;
        (v["before"], v["after"]) = (Value::Object(before), Value::Object(after));
        if let Some(s) = sched {
            v["sched"] = s;
        }
        let end = self.seal(Kind::Res, &v);
        self.answers.entry(req["id"].as_str().unwrap().into()).or_default().end = Some(end.clone());
        vec![line, (Kind::Res, end)]
    }

    /// The command `id` as it came.
    pub fn req(&self, id: &str) -> Value {
        self.got.iter().find(|r| r["id"] == id).cloned().unwrap_or_else(|| panic!("{id} never came"))
    }

    /// The broker delivers the command `id` once more.
    pub fn again(&mut self, id: &str) -> Out {
        let bytes = self.raw[id].clone();
        self.take(&bytes)
    }

    /// Ends a command the Pi only accepted ([`Acts::Waits`]), or one with no answer.
    pub fn finish(&mut self, id: &str, status: &str, code: &str, msg: &str) -> Out {
        let req = self.req(id);
        if status == "done" { self.run(&req, msg) } else { self.end(&req, status, code, msg, Default::default(), None) }
    }

    /// Runs a command on the simulated car: the gate, then the send.
    fn run(&mut self, req: &Value, msg: &str) -> Out {
        if web::control::service::is_schedule_verb(req["verb"].as_str().unwrap()) {
            return self.run_sched(req);
        }
        let verb = registry::row(req["verb"].as_str().unwrap()).unwrap();
        let args = req["args"].as_object().unwrap().clone();
        if let Err(code) = self.gate(verb, &args) {
            return self.end(req, "refused", code, "", Default::default(), None);
        }
        self.sends.push((verb.name.into(), self.now()));
        let target = confirm::target(verb.name, &args);
        let pick = |s: &Map<String, Value>| -> Map<String, Value> {
            target.keys().filter_map(|k| Some((k.clone(), s.get(k)?.clone()))).collect()
        };
        let before = pick(&self.state);
        self.state.extend(target.clone());
        let after = pick(&self.state);
        let code = if !target.is_empty() && before == target { "already" } else { "ok" };
        if verb.name == "unlock" {
            self.relock = Some((req["id"].as_str().unwrap().into(), self.now() + 60_000));
        }
        self.end(req, "done", code, msg, [before, after], None)
    }

    /// E.2 with reads of the car as it is now.
    pub fn gate(&self, verb: &Verb, args: &Map<String, Value>) -> Result<(), &'static str> {
        let on = |k: &str| self.state[k].as_bool();
        let bcs = Bcs { asleep: on("asleep") == Some(true), user_present: on("user_present"), locked: on("locked") };
        let drive = Drive { shift_state: Some(self.gear.into()), speed: Some(0.0) };
        match park::gate(verb, args, &park::Read::Ok { value: bcs }, &park::Read::Ok { value: drive }) {
            Gate::Refuse(code) => Err(code),
            _ => Ok(()),
        }
    }

    /// The relock of an unlock after which no door opened: what is published once its time is over.
    pub fn relocks(&mut self) -> Out {
        let now = self.now();
        let Some((id, _)) = self.relock.take_if(|(_, at)| now >= *at) else { return Vec::new() };
        self.state.insert("locked".into(), json!(true));
        self.sends.push(("relock".into(), now));
        let more = json!({ "id": id, "why": "no_door", "status": "done", "code": "ok", "attempts": 1 });
        vec![self.note("relock", more)]
    }

    /// The Pi started again: what it had received with no final is orphaned (D.3).
    pub fn restarted(&mut self) {
        for a in self.answers.values_mut().filter(|a| a.end.is_none()) {
            a.orphaned = true;
        }
    }

    /// An envelope came (I.3 to I.5): what is published.
    pub fn take(&mut self, bytes: &[u8]) -> Out {
        let (kid, sm) = self.sm.clone().unwrap();
        let (slug, vin_h, allow) = (self.slug.clone(), self.vin_h.clone(), self.allow.clone());
        let pi = checks::Pi {
            sm_kid: &kid,
            sm_pub: &sm,
            car: &slug,
            vin_h: &vin_h,
            last_seq: self.last_seq,
            now_ms: self.now(),
            clock_synced: self.clock_synced,
            control_on: self.control_on,
            allow: &allow,
            supported: None,
            car_code_switch: self.car_code_switch,
        };
        let outcome = checks::check_req(&pi, self, bytes);
        let opened = envelope::open(Kind::Req, bytes, &kid, &sm).ok().map(|o| Value::Object(o.value));
        let Some(req) = opened else {
            self.drops.push("not_opened");
            return Vec::new();
        };
        let id = req["id"].as_str().unwrap_or_default().to_string();
        if outcome.persists_seq() {
            self.last_seq = req["seq"].as_u64().unwrap();
            self.answers.insert(id.clone(), Answers::default());
        }
        if self.raw.insert(id.clone(), Bytes::copy_from_slice(bytes)).is_none() {
            self.got.push(req.clone());
        }
        match outcome {
            Outcome::Drop(why) => {
                self.drops.push(why);
                Vec::new()
            }
            Outcome::Republish => {
                let a = &self.answers[&id];
                a.end.iter().chain(&a.accepted).take(1).map(|b| (Kind::Res, b.clone())).collect()
            }
            Outcome::Restarted => {
                let msg = "Pi restarted during the command; it may have happened";
                self.end(&req, "failed", "internal", msg, Default::default(), None)
            }
            Outcome::Final { status, code } => self.end(&req, status, &code, "", Default::default(), None),
            Outcome::Accept { .. } => self.accepted(&req),
        }
    }

    fn accepted(&mut self, req: &Value) -> Out {
        let id = req["id"].as_str().unwrap().to_string();
        if let Some(i) = req["idem"].as_str() {
            self.idems.insert(i.into(), id.clone());
        }
        let system = registry::row(req["verb"].as_str().unwrap()).unwrap().group == Group::System;
        if self.acts == Acts::Silent && !system {
            return Vec::new();
        }
        let accepted = self.seal(Kind::Res, &self.result(req, "accepted", "ok", ""));
        let verb = registry::row(req["verb"].as_str().unwrap()).unwrap();
        let pi_only = registry::pi_only(verb, req["args"].as_object().unwrap());
        let a = self.answers.get_mut(&id).unwrap();
        (a.accepted, a.pi_only) = (Some(accepted.clone()), pi_only);
        let mut out = vec![(Kind::Res, accepted)];
        match req["verb"].as_str().unwrap() {
            "ping" | "log-push-now" => out.extend(self.end(req, "done", "ok", "", Default::default(), None)),
            "cancel" => {
                // (the commands it names end first, G.5)
                let named = |id: &str| {
                    let list = req["args"]["ids"].as_array();
                    req["args"]["all"] == true || list.is_some_and(|l| l.iter().any(|i| i == id))
                };
                let open = |r: &&Value| {
                    let id = r["id"].as_str().unwrap();
                    r["verb"] != "cancel" && named(id) && self.answers.get(id).is_some_and(|a| a.end.is_none())
                };
                let ends: Vec<Value> = self.got.iter().filter(open).filter(|_| !self.slow_stop).cloned().collect();
                for r in ends {
                    out.extend(self.end(&r, "cancelled", "cancelled", "", Default::default(), None));
                }
                out.extend(self.end(req, "done", "ok", "", Default::default(), None));
            }
            "log-sync" => {
                let (from, newest) = (req["args"]["from_n"].as_u64().unwrap() as usize, self.log.len());
                // (its own entry goes out ahead of what was asked for)
                out.extend(self.end(req, "done", "ok", "", Default::default(), None));
                let to = newest.min(from + 199);
                for first in (from..=to).step_by(20) {
                    out.push(self.batch(first, to.min(first + 19)));
                }
            }
            _ if self.acts == Acts::Runs => out.extend(self.run(req, "")),
            _ => {}
        }
        out
    }
}

// ---------------------------------------------------------------- its connection

type Tls = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

/// A connection of the Pi (or of someone with its login who can't sign: no [`World`]).
pub struct Link {
    pi: Option<Arc<Mutex<World>>>,
    pub conn: String,
    n: AtomicU64,
    to: mpsc::UnboundedSender<(Kind, Bytes)>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Link {
    /// Signs in and listens for commands. `from`: the address it comes from (another machine's, 127.0.0.2).
    pub async fn open(k: &Kit, login: &(String, String), pi: Option<Arc<Mutex<World>>>, from: Option<&str>) -> Link {
        let slug = pi.as_ref().map_or_else(|| k.slug(), |w| w.lock().unwrap().slug.clone());
        let mut cfg = (*k.s.tls).clone();
        cfg.alpn_protocols = Vec::new();
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        if let Some(ip) = from {
            socket.bind(format!("{ip}:0").parse().unwrap()).unwrap();
        }
        let tcp = socket.connect(k.s.addr).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await.unwrap();
        static CONNS: AtomicU32 = AtomicU32::new(1);
        let conn = format!("conn-{:011}", CONNS.fetch_add(1, Ordering::Relaxed));
        let mut s = Wire { s: tls, buf: BytesMut::new() };
        let will = pi.as_ref().map(|w| {
            let v = json!({ "v": 1, "car": slug, "conn": conn, "online": false });
            let payload = w.lock().unwrap().seal(Kind::Will, &v);
            Will { topic: Kind::Will.topic(&slug), payload, qos: 1, retain: false }
        });
        s.send(&Packet::Connect(Connect {
            clean: true,
            keepalive: 120,
            client_id: format!("smpi-{slug}"),
            will,
            username: Some(login.0.clone()),
            password: Some(Bytes::copy_from_slice(login.1.as_bytes())),
        }))
        .await;
        let answer = s.recv().await;
        assert!(matches!(answer, Some(Packet::ConnAck { code: 0, .. })), "not signed in: {answer:?}");
        s.send(&Packet::Subscribe { pkid: 1, filters: vec![(Kind::Req.topic(&slug), 1)] }).await;
        let answer = s.recv().await;
        assert!(matches!(answer, Some(Packet::SubAck { .. })), "not subscribed: {answer:?}");
        let (to, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(s.run(slug, pi.clone(), rx));
        Link { pi, conn, n: AtomicU64::new(0), to, task }
    }

    /// Publishes a status of now.
    pub fn status(&self) {
        let mut w = self.pi.as_ref().unwrap().lock().unwrap();
        let v = w.status(&self.conn, self.n.fetch_add(1, Ordering::Relaxed) + 1);
        w.prev_conn = Some(self.conn.clone());
        let sealed = w.seal(Kind::Status, &v);
        self.publish(Kind::Status, sealed);
    }

    /// Publishes the schedules as they are now: right after the first status of a connection, and every 15 minutes.
    pub fn sched(&self) {
        let (kind, b) = self.pi.as_ref().unwrap().lock().unwrap().sched();
        self.publish(kind, b);
    }

    pub fn publish(&self, kind: Kind, b: Bytes) {
        let _ = self.to.send((kind, b));
    }

    /// Signed with the Pi's key and published.
    pub fn say(&self, kind: Kind, v: &Value) {
        let sealed = self.pi.as_ref().unwrap().lock().unwrap().seal(kind, v);
        self.publish(kind, sealed);
    }

    pub fn publish_all(&self, out: Out) {
        for (kind, b) in out {
            self.publish(kind, b);
        }
    }

    /// Ends a command ([`World::finish`]) and publishes it.
    pub fn finish(&self, id: &str, status: &str, code: &str, msg: &str) {
        let out = self.pi.as_ref().unwrap().lock().unwrap().finish(id, status, code, msg);
        self.publish_all(out);
    }

    /// The server ended the connection.
    pub async fn closed(&self) {
        wait("the connection is closed", async || self.task.is_finished()).await;
    }
}

struct Wire {
    s: Tls,
    buf: BytesMut,
}

impl Wire {
    async fn send(&mut self, p: &Packet) {
        // (on a connection the server closed, the end is read next)
        let _ = self.s.write_all(&codec::to_bytes(p)).await;
        let _ = self.s.flush().await;
    }

    async fn recv(&mut self) -> Option<Packet> {
        loop {
            if let Some(p) = codec::take(&mut self.buf, 1 << 20).unwrap() {
                return Some(p);
            }
            match self.s.read_buf(&mut self.buf).await {
                Ok(0) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    async fn run(
        mut self,
        slug: String,
        pi: Option<Arc<Mutex<World>>>,
        mut rx: mpsc::UnboundedReceiver<(Kind, Bytes)>,
    ) {
        let mut pkid = 1u16;
        let mut waiting: VecDeque<(Kind, Bytes)> = VecDeque::new();
        loop {
            while let Some((kind, payload)) = waiting.pop_front() {
                pkid = pkid.wrapping_add(1).max(2);
                let (retain, topic) = (kind == Kind::Sched, kind.topic(&slug));
                self.send(&Packet::Publish(Publish { dup: false, qos: 1, retain, topic, pkid, payload })).await;
            }
            tokio::select! {
                out = rx.recv() => match out {
                    Some(out) => waiting.push_back(out),
                    None => return,
                },
                p = self.recv() => match p {
                    Some(Packet::Publish(p)) => {
                        if p.qos > 0 {
                            self.send(&Packet::PubAck(p.pkid)).await;
                        }
                        if let Some(w) = &pi {
                            let mut w = w.lock().unwrap();
                            let out = w.take(&p.payload);
                            if w.holds { w.held.extend(out) } else { waiting.extend(out) }
                        }
                    }
                    Some(_) => {}
                    None => return,
                },
            }
        }
    }
}
