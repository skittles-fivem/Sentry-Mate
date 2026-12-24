//! How good the connection of the SMO app is, as the app itself says, on the upload port (docs/smo-link.md):
//!
//! `POST /api/can/link`, JSON, at most [`MAX_BODY`] bytes: `{ run, readings: [{ seq, t, event, net, ... }] }`, a
//! reading every 15 s while the live stream runs, else every 60 s, and those taken without a connection once it is
//! back, with their own times. Answers `{ ok, saved, duplicates, bad }` once they are on the disk. What they come to
//! (why the app is quiet, the spells it was offline) is worked out as it is read ([`crate::link_view`]).
//!
//! It shares the uploads' port, TLS and tokens and nothing else, as the app's own log does ([`crate::app_logs`], whose
//! parts and request handling it uses): a folder of its own (`<data>/link/<car key>/`), requests in a window of their
//! own ([`MAX_REQUESTS`]), no CAN log and no contact of the bridge, and nothing stored with less than
//! [`crate::app_logs::MIN_FREE`] free. Kept for [`KEEP_DAYS`] days or [`MAX_BYTES`], the oldest deleted first.

use crate::api::Uploads;
use crate::app_logs::{Cars, Door, Failed, Limits, Saved, hold, lock, take};
use crate::cache::{KeyLocks, Lru};
use crate::error::ApiError;
use crate::link_view::{View, view};
use crate::parts::{DAY, Parts, pack};
use axum::Json;
use axum::extract::{Request, State};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use vault::Vault;

/// The path of the route.
pub const PATH: &str = "/api/can/link";
/// The version of the readings a ping names.
pub const VERSION: u32 = 1;
/// The most bytes of a request's body.
pub const MAX_BODY: usize = 64 * 1024;
/// Requests per token in [`crate::api::WINDOW`] (10 minutes), counted apart from the uploads' and the app log's: one
/// every 15 s is 40, the rest is for changes of the network and for what was kept without one.
pub const MAX_REQUESTS: usize = 120;
/// How long a car's readings are kept (whole days), and how many bytes of them on the disk.
pub const KEEP_DAYS: u64 = 7;
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// The folder under the data folder.
pub const DIR: &str = "link";

/// The latest time a reading may name, and the highest whole number a browser reads exactly.
const MAX_T: u64 = 8_640_000_000_000_000;
const MAX_INT: u64 = (1 << 53) - 1;
/// Cars whose numbers held are kept in memory, and cars whose readings are (at most a few MB each).
const CACHED: usize = 512;
const CACHED_READINGS: usize = 16;

/// What made the app take a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Start,
    Tick,
    NetLost,
    NetBack,
    NetChanged,
    Sleep,
    Shutdown,
}

impl Event {
    /// A word the server does not know (yet) is a reading like any other.
    fn parse(s: &str) -> Event {
        match s {
            "start" => Event::Start,
            "net_lost" => Event::NetLost,
            "net_back" => Event::NetBack,
            "net_changed" => Event::NetChanged,
            "sleep" => Event::Sleep,
            "shutdown" => Event::Shutdown,
            _ => Event::Tick,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Net {
    Wifi,
    Cellular,
    Ethernet,
    Other,
    None,
}

impl Net {
    fn parse(s: &str) -> Net {
        match s {
            "wifi" => Net::Wifi,
            "cellular" => Net::Cellular,
            "ethernet" => Net::Ethernet,
            "none" => Net::None,
            _ => Net::Other,
        }
    }
}

/// One reading, as it is stored: what the app sent, with `received_ms` (when the server got it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// The app's run (16 hex digits).
    #[serde(with = "hex_run")]
    pub run: u64,
    pub seq: u64,
    /// The app's clock, Unix ms: it can be wrong ([`Reading::at`]).
    pub t: u64,
    pub received_ms: u64,
    pub event: Event,
    /// Seconds since the unit itself started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<Net>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi_dbm: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_age_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs_waiting: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_upload_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_error: Option<String>,
    /// How warm the unit itself is, °C.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_c: Option<f64>,
}

/// A run's 16 hex digits.
fn run_of(s: &str) -> Option<u64> {
    let ok = s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
    ok.then(|| u64::from_str_radix(s, 16).ok())?
}

mod hex_run {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(run: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("{run:016x}"))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        let s = String::deserialize(d)?;
        super::run_of(&s).ok_or_else(|| serde::de::Error::custom("not a run"))
    }
}

/// Why an upload failed, as one of the words agreed on: everyone who sees the car sees it, so no other text gets in.
fn upload_error(s: &str) -> String {
    let http = s.strip_prefix("http_").is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()));
    let known = http || ["timeout", "dns", "unreachable", "refused", "tls", "cut"].contains(&s);
    if known { s.to_string() } else { "other".into() }
}

impl Reading {
    /// A reading of a request; `None` when it can't be read. Only its number and time must be there; a value that is no
    /// real one (a signal of 0, a level of 9) is left out.
    fn parse(run: u64, v: &Value, received_ms: u64) -> Option<Reading> {
        let o = v.as_object()?;
        let int = |k: &str| o.get(k).and_then(Value::as_u64).filter(|n| *n <= MAX_INT);
        let word = |k: &str| o.get(k).and_then(Value::as_str);
        let seq = int("seq").filter(|n| *n > 0)?;
        let t = int("t").filter(|t| *t <= MAX_T)?;
        let net = word("net").map(Net::parse);
        // (-127 is what Android says for no Wi-Fi signal; of a mobile network it is a real, very weak one)
        let lowest = if net == Some(Net::Wifi) { -126.0 } else { -160.0 };
        // (what a working unit can be: a sensor that fails says far more or less)
        let temp = o.get("temp_c").and_then(Value::as_f64).filter(|c| (-40.0..=125.0).contains(c));
        let rssi = o.get("rssi_dbm").and_then(Value::as_f64).filter(|d| (lowest..=-1.0).contains(d));
        Some(Reading {
            run,
            seq,
            t,
            received_ms,
            event: word("event").map_or(Event::Tick, Event::parse),
            up_s: int("up_s"),
            net,
            rssi_dbm: rssi.map(|d| d.round() as i32),
            level: int("level").filter(|n| *n <= 4).map(|n| n as u8),
            internet: o.get("internet").and_then(Value::as_bool),
            rtt_ms: int("rtt_ms"),
            can_age_ms: int("can_age_ms"),
            logs_waiting: int("logs_waiting"),
            last_upload_ms: int("last_upload_ms"),
            upload_error: word("upload_error").map(upload_error),
            temp_c: temp.map(|c| (c * 10.0).round() / 10.0),
        })
    }

    /// When it was taken: by the app's clock, unless that can't be (after the server got it, or longer before than
    /// readings are kept, as from a unit whose clock was not set yet): then when the server got it.
    pub fn at(&self) -> u64 {
        match self.received_ms.checked_sub(self.t) {
            Some(late) if late <= KEEP_DAYS * DAY => self.t,
            _ => self.received_ms,
        }
    }

    /// The app said it would be quiet from now on: the unit goes to sleep, or off.
    pub fn goodbye(&self) -> bool {
        matches!(self.event, Event::Sleep | Event::Shutdown)
    }
}

/// The numbers held of a car's runs, as ranges ([`hold`]).
#[derive(Default)]
struct Held {
    runs: HashMap<u64, BTreeMap<u64, u64>>,
    /// Its parts were synced since they were read: what it holds is on the disk for certain.
    synced: bool,
}

/// The cars' readings. Every method that reads or writes files blocks.
pub struct Links {
    parts: Parts,
    /// The data folder's write gate: whoever calls [`Links::store`] or [`Links::clean`] goes through it first
    /// ([`crate::api::enter_gate`]).
    pub gate: gate::Gate,
    locks: KeyLocks<Mutex<()>>,
    held: Mutex<Lru<Held>>,
    readings: Mutex<Lru<Arc<Vec<Reading>>>>,
    door: Arc<Door>,
}

/// The readings' limits: the app log's, but for how much is kept.
pub fn limits() -> Limits {
    Limits { part_bytes: 256 * 1024, max_bytes: MAX_BYTES, keep_days: KEEP_DAYS, ..Limits::default() }
}

impl Links {
    /// The readings in `<data>/link` (made with the first one stored, not before).
    pub fn new(data: &Path, vault: Arc<Vault>, gate: gate::Gate) -> Arc<Links> {
        Links::with_limits(data, vault, gate, limits())
    }

    pub fn with_limits(data: &Path, vault: Arc<Vault>, gate: gate::Gate, limits: Limits) -> Arc<Links> {
        Arc::new(Links {
            parts: Parts::new(data, DIR, "the SMO's connection readings", vault, limits),
            gate,
            locks: KeyLocks::new(),
            held: Mutex::new(Lru::new(CACHED)),
            readings: Mutex::new(Lru::new(CACHED_READINGS)),
            door: Door::new("connection reading", MAX_BODY, Uploads::link_request),
        })
    }

    /// The server's cars, from now on.
    pub fn set_cars(&self, cars: Arc<dyn Cars>) {
        self.door.set_cars(cars);
    }

    /// The car key's readings, in the order they came: from memory, or its parts. The caller holds the car's lock.
    fn kept(&self, key: &str) -> io::Result<Arc<Vec<Reading>>> {
        if let Some(r) = lock(&self.readings).get(key) {
            return Ok(r.clone());
        }
        let mut out = Vec::new();
        for p in self.parts.list(key)? {
            self.parts.read(key, &p, |l| {
                if let Ok(r) = serde_json::from_slice(l) {
                    out.push(r);
                }
            })?;
        }
        let out = Arc::new(out);
        if !out.is_empty() {
            lock(&self.readings).put(key.to_string(), out.clone());
        }
        Ok(out)
    }

    fn forget(&self, key: &str) {
        lock(&self.held).remove(key);
        lock(&self.readings).remove(key);
    }

    /// Stores the readings of a request's `body`, received at `now` (Unix ms), for the car key `key`: on the disk when
    /// it returns. Readings held already are counted and not stored again, ones that can't be read are counted and
    /// skipped.
    pub fn store(&self, key: &str, body: &[u8], now: u64) -> Result<Saved, Failed> {
        const FORM: &str = "Send { \"run\": \"<16 hex digits>\", \"readings\": [...] }.";
        if !crate::ledger::valid_key(key) {
            return Err(Failed::Io(io::Error::other("not a car key")));
        }
        let body: Value = serde_json::from_slice(body).map_err(|_| Failed::Unread(FORM))?;
        let sent = body.get("readings").and_then(Value::as_array).ok_or(Failed::Unread(FORM))?;
        let run = body.get("run").and_then(Value::as_str).and_then(run_of);
        let guard = self.locks.get(key);
        let guard = lock(&guard);
        // (taken out: a write that fails lets it go, and it is read again from the disk)
        let held = lock(&self.held).take(key);
        let mut held = match held {
            Some(h) => h,
            None => {
                let mut h = Held::default();
                for r in self.kept(key)?.iter() {
                    hold(h.runs.entry(r.run).or_default(), r.seq);
                }
                h
            }
        };
        if !held.synced {
            self.parts.sync(key)?;
            held.synced = true;
        }
        let mut out = Saved::default();
        let mut new: Vec<Reading> = Vec::new();
        let mut records: Vec<Vec<u8>> = Vec::new();
        for v in sent {
            let Some(r) = run.and_then(|run| Reading::parse(run, v, now)) else {
                out.bad += 1;
                continue;
            };
            if !hold(held.runs.entry(r.run).or_default(), r.seq) {
                out.duplicates += 1;
                continue;
            }
            pack(&mut records, serde_json::to_vec(&r).map_err(io::Error::other)?);
            new.push(r);
            out.saved += 1;
        }
        if out.saved == 0 {
            lock(&self.held).put(key.to_string(), held);
            return Ok(out);
        }
        if !self.parts.room() {
            return Err(Failed::Full);
        }
        if let Err(e) = self.parts.append(key, &records, now) {
            self.forget(key);
            return Err(e.into());
        }
        let kept = lock(&self.readings).take(key);
        if let Some(mut kept) = kept {
            Arc::make_mut(&mut kept).extend(new);
            lock(&self.readings).put(key.to_string(), kept);
        }
        lock(&self.held).put(key.to_string(), held);
        // (the oldest parts over the limits go, and what is in memory of them)
        if self.prune(key, now) {
            self.forget(key);
        }
        drop(guard);
        self.door.changed(key);
        Ok(out)
    }

    /// Whether parts over the limits went (or may have). The caller holds the car's lock.
    fn prune(&self, key: &str, now: u64) -> bool {
        self.parts.prune(key, now).unwrap_or_else(|e| {
            tracing::warn!("the SMO's old connection readings could not be deleted: {e}");
            true
        })
    }

    /// Deletes every car's readings past their days; how many cars had some. Called now and then, through the gate.
    pub fn clean(&self, now: u64) -> io::Result<usize> {
        let mut cars = 0;
        for key in self.parts.keys()? {
            let guard = self.locks.get(&key);
            let _guard = lock(&guard);
            if self.prune(&key, now) {
                self.forget(&key);
                cars += 1;
            }
        }
        Ok(cars)
    }

    /// What the readings of the car keys (a car's) come to at `now`.
    pub fn view(&self, keys: &[String], now: u64) -> io::Result<View> {
        let mut kept = Vec::new();
        for key in keys {
            let guard = self.locks.get(key);
            let _guard = lock(&guard);
            kept.push(self.kept(key)?);
        }
        Ok(view(kept.iter().flat_map(|r| r.iter()), now))
    }
}

/// `POST /api/can/link`.
pub(crate) async fn receive(State(up): State<Arc<Uploads>>, req: Request) -> Result<Json<Value>, ApiError> {
    let link = up.link.clone();
    let door = link.door.clone();
    take(up, door, req, move |key, body| link.store(key, body, crate::store::now_ms())).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::link_view::State as Is;
    use serde_json::json;

    const T0: u64 = 1_797_530_400_000;
    const KEY: &str = "abcdef123456";
    const RUN: &str = "9f2c4e10a7b3d852";

    fn open(dir: &Path, limits: Limits) -> Arc<Links> {
        let data = dir.join("data");
        let keys = dir.join("keys");
        std::fs::create_dir_all(&data).unwrap();
        let v = match Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS) {
            Ok((v, _)) => v,
            Err(_) => Vault::open(&data, &keys).unwrap(),
        };
        Links::with_limits(&data, Arc::new(v), gate::Gate::memory(), limits)
    }

    fn roomy() -> Limits {
        Limits { free_space: |_| u64::MAX, ..limits() }
    }

    fn body(run: &str, seqs: std::ops::RangeInclusive<u64>) -> Vec<u8> {
        let readings: Vec<Value> =
            seqs.map(|s| json!({ "seq": s, "t": T0 + s * 1000, "event": "tick", "net": "wifi" })).collect();
        json!({ "run": run, "readings": readings }).to_string().into_bytes()
    }

    #[test]
    fn what_a_reading_may_be() {
        let of = |v: Value| Reading::parse(run_of(RUN).unwrap(), &v, T0 + 500);
        // the contract's own, with fields nobody knows yet
        let all = json!({
            "seq": 412, "t": T0, "up_s": 8120, "event": "net_back", "net": "wifi", "rssi_dbm": -71, "level": 2,
            "internet": true, "rtt_ms": 84, "can_age_ms": 40, "logs_waiting": 3, "last_upload_ms": T0 - 300_000,
            "upload_error": "timeout", "temp_c": 41.5, "colour": { "new": [1] }
        });
        let r = of(all.clone()).unwrap();
        // (as it is stored: every field again, and when it was received)
        let mut stored = serde_json::to_value(&r).unwrap();
        assert_eq!(serde_json::from_value::<Reading>(stored.clone()).unwrap(), r);
        let o = stored.as_object_mut().unwrap();
        assert_eq!((o.remove("run"), o.remove("received_ms")), (Some(json!(RUN)), Some(json!(T0 + 500))));
        let mut sent = all;
        sent.as_object_mut().unwrap().remove("colour");
        assert_eq!(stored, sent);
        // the least there can be
        let r = of(json!({ "seq": 1, "t": T0 })).unwrap();
        assert_eq!((r.event, r.net, r.rssi_dbm, r.internet, r.upload_error), (Event::Tick, None, None, None, None));
        // no real values, and words not known
        let odd = |k: &str, v: Value| {
            let mut o = json!({ "seq": 1, "t": T0, "net": "wifi" });
            o[k] = v;
            of(o).unwrap()
        };
        for no in [json!(0), json!(-127), json!(-500), json!(20), json!("strong"), json!(null)] {
            assert_eq!(odd("rssi_dbm", no.clone()).rssi_dbm, None, "{no}");
        }
        assert_eq!(of(json!({ "seq": 1, "t": T0, "net": "cellular", "rssi_dbm": -127 })).unwrap().rssi_dbm, Some(-127));
        assert_eq!(odd("level", json!(9)).level, None);
        for no in [json!(-273.1), json!(-40.1), json!(125.1), json!(41_500), json!("41"), json!(null)] {
            assert_eq!(odd("temp_c", no.clone()).temp_c, None, "{no}");
        }
        assert_eq!(odd("temp_c", json!(41.26)).temp_c, Some(41.3));
        assert_eq!((odd("temp_c", json!(-12)).temp_c, odd("temp_c", json!(0)).temp_c), (Some(-12.0), Some(0.0)));
        assert_eq!(odd("net", json!("satellite")).net, Some(Net::Other));
        assert_eq!(odd("event", json!("yawn")).event, Event::Tick);
        assert_eq!(odd("upload_error", json!("http_503")).upload_error.as_deref(), Some("http_503"));
        assert_eq!(odd("upload_error", json!("at 192.0.2.7 <b>")).upload_error.as_deref(), Some("other"));
        for no in [
            json!([]),
            json!({ "t": T0 }),
            json!({ "seq": 0, "t": T0 }),
            json!({ "seq": 1 }),
            json!({ "seq": 1, "t": -5 }),
            json!({ "seq": 1.5, "t": T0 }),
        ] {
            assert!(of(no.clone()).is_none(), "{no}");
        }
    }

    #[test]
    fn a_clock_that_can_not_be_right_is_not_believed() {
        let at = |t: u64, received: u64| Reading::parse(1, &json!({ "seq": 1, "t": t }), received).unwrap().at();
        assert_eq!(at(T0 - 3_600_000, T0), T0 - 3_600_000, "kept without a connection");
        assert_eq!(at(T0 + 3_600_000, T0), T0, "ahead");
        assert_eq!(at(1_000, T0), T0, "not set");
    }

    #[test]
    fn stored_once_also_after_a_restart_and_nothing_in_the_clear() {
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path(), roomy());
        assert_eq!(a.view(&[KEY.to_string()], T0).unwrap().state, Is::None);
        assert!(!dir.path().join("data/link").exists(), "nothing written before the first reading");
        let saved = |saved, duplicates, bad| Saved { saved, duplicates, bad };
        assert_eq!(a.store(KEY, &body(RUN, 1..=3), T0 + 5000).unwrap(), saved(3, 0, 0));
        assert_eq!(a.store(KEY, &body(RUN, 2..=4), T0 + 6000).unwrap(), saved(1, 2, 0));
        // one that can't be read is skipped, and with no run none can
        let odd = json!({ "run": RUN, "readings": [{ "seq": 9 }, { "seq": 5, "t": T0 }] }).to_string();
        assert_eq!(a.store(KEY, odd.as_bytes(), T0 + 6000).unwrap(), saved(1, 0, 1));
        assert_eq!(a.store(KEY, &body("9f2c", 1..=2), T0 + 6000).unwrap(), saved(0, 0, 2));
        for no in ["", "nope", "[]", "{\"run\":\"9f2c4e10a7b3d852\"}"] {
            assert!(matches!(a.store(KEY, no.as_bytes(), T0), Err(Failed::Unread(_))), "{no}");
        }
        let seen = |a: &Links| {
            let v = a.view(&[KEY.to_string()], T0 + 7000).unwrap();
            (v.last.unwrap().seq, v.recent.len(), v.state)
        };
        assert_eq!(seen(&a), (4, 5, Is::Ok));
        drop(a);
        let a = open(dir.path(), roomy());
        assert_eq!(seen(&a), (4, 5, Is::Ok));
        assert_eq!(a.store(KEY, &body(RUN, 1..=5), T0 + 7000).unwrap(), saved(0, 5, 0));
        // another car's key has none of it
        assert_eq!(a.view(&["other".to_string()], T0).unwrap().state, Is::None);
        for f in std::fs::read_dir(dir.path().join("data/link").join(KEY)).unwrap() {
            let raw = std::fs::read(f.unwrap().path()).unwrap();
            assert!(!raw.windows(4).any(|w| w == b"wifi"));
        }
    }

    #[test]
    fn the_oldest_go_first_by_size_and_by_age() {
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path(), Limits { part_bytes: 1000, max_bytes: 6000, ..roomy() });
        for s in 1..=80 {
            a.store(KEY, &body(RUN, s..=s), T0 + s * 1000).unwrap();
        }
        let folder = dir.path().join("data/link").join(KEY);
        let bytes: u64 = std::fs::read_dir(&folder).unwrap().map(|f| f.unwrap().metadata().unwrap().len()).sum();
        assert!(bytes <= 6000, "{bytes}");
        let v = a.view(&[KEY.to_string()], T0 + 81_000).unwrap();
        assert!(v.recent.len() > 5 && v.recent.len() < 80, "{}", v.recent.len());
        assert_eq!(v.last.unwrap().seq, 80);
        assert_eq!(a.clean(T0 + 7 * DAY).unwrap(), 0);
        assert_eq!(a.clean(T0 + 8 * DAY).unwrap(), 1);
        assert!(!folder.exists());
        assert_eq!(a.view(&[KEY.to_string()], T0 + 8 * DAY).unwrap().state, Is::None);
    }

    #[test]
    fn a_full_disk_stores_nothing_and_they_can_come_again() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static FREE: AtomicU64 = AtomicU64::new(0);
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path(), Limits { free_space: |_| FREE.load(Ordering::Relaxed), ..limits() });
        assert!(matches!(a.store(KEY, &body(RUN, 1..=1), T0), Err(Failed::Full)));
        assert!(!dir.path().join("data/link").exists());
        FREE.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(a.store(KEY, &body(RUN, 1..=1), T0).unwrap().saved, 1, "not taken for a duplicate");
    }
}
