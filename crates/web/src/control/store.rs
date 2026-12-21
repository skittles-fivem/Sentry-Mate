//! What car control keeps of what was sent and what came back (docs/car-control.md, J.5), in the database's key/value
//! store. Nothing is in it until a first command is sent or a first message of a paired Sentry USB came.
//!
//! - `car-commands`: the commands ([`Row`]), an hour of a car's in one record (`c1/00497222`, hours since 1970). A
//!   command's id says when it was made, so its record is found without an index.
//! - `car-pi-log`: the Pi's own log ([`PiEntry`]), [`BLOCK`] entries in one record (`c1/000001/0000000012`: the log's
//!   segment, the block).
//! - `car-links`: what is remembered of each car's link ([`LinkRecord`]: the last connection that was verified, the
//!   takeovers, how far the Pi's log is held).
//!
//! Commands and log entries are kept [`KEEP_MS`]. No password, code, PIN or car code is ever in any of them.

use crate::{ApiError, ApiResult};
use db::Db;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::sync::Mutex;

const COMMANDS: &str = "car-commands";
const PI_LOG: &str = "car-pi-log";
const LINKS: &str = "car-links";

/// What belongs to the pairings: not in an export without secrets, as they are not either.
pub const OF_PAIRINGS: [&str; 2] = [PI_LOG, LINKS];

/// Commands and the Pi's log entries are kept this long.
pub const KEEP_MS: u64 = 400 * 86_400_000;
const HOUR_MS: u64 = 3_600_000;
/// Entries of the Pi's log in one record.
pub const BLOCK: u64 = 64;

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A new command id (a ULID): the time, and 80 random bits.
pub fn new_id(now_ms: u64) -> ApiResult<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b[6..]).map_err(|e| ApiError::server(format!("no random numbers: {e}")))?;
    b[..6].copy_from_slice(&now_ms.to_be_bytes()[2..]);
    let mut n = u128::from_be_bytes(b);
    let mut out = [0u8; 26];
    for c in out.iter_mut().rev() {
        *c = CROCKFORD[(n & 31) as usize];
        n >>= 5;
    }
    Ok(out.iter().map(|b| *b as char).collect())
}

/// When a command id was made (`None`: not an id).
pub fn time_of(id: &str) -> Option<u64> {
    if !carlink::enc::is_ulid(id) {
        return None;
    }
    id.bytes().take(10).try_fold(0u64, |n, b| {
        let v = CROCKFORD.iter().position(|c| *c == b)? as u64;
        Some((n << 5) | v)
    })
}

/// Who a command is of.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    #[default]
    Person,
    /// Sentry Mate's own scheduler (J.10).
    Schedule,
    /// Sentry Mate itself (`ping`, `cancel`, `log-sync`, `log-push-now`) or an admin's change of the keys: never in the
    /// history.
    System,
}

/// What is known of the effect (H.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Confirm {
    /// `waiting`, `already`, `confirmed`, `reported` (by the Pi), `unconfirmed`, `in_pi_list`, `changed_again`.
    pub state: String,
    /// `can`, `pi`; none while waiting or unconfirmed.
    pub source: Option<String>,
    pub at_ms: u64,
}

/// A CAN signal as it stood when a command was sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Before {
    pub signal: String,
    pub value: f64,
    /// When its frame came here.
    pub recv_ms: u64,
}

/// A command.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub id: String,
    pub car: String,
    /// The account it is of (a scheduled one: whose schedule it is; none for Sentry Mate's own).
    pub account: Option<u64>,
    pub origin: Origin,
    /// The scheduled command's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    /// As the envelope named who asked (`u-...`, `sched-...`, `sys`).
    pub actor: String,
    pub verb: String,
    /// Without PINs.
    pub args: Map<String, Value>,
    pub tier: u8,
    pub group: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idem: Option<String>,
    /// A hash of what was asked (route, verb and the args as kept here), for the same `Idempotency-Key` after a
    /// restart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    /// The id of the last try at the Pi, when the first one was answered `busy`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_as: Option<String>,
    /// This is no command, only the id of a later try of one: which.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub try_of: Option<String>,
    pub seq: u64,
    pub issued_ms: u64,
    pub exec_deadline_ms: u64,
    /// When it was handed to the broker.
    pub sent_ms: u64,
    pub accepted_ms: Option<u64>,
    pub final_ms: Option<u64>,
    /// `queued`, `accepted`, `done`, `refused`, `failed`, `expired`, `cancelled`, `unknown`.
    pub status: String,
    /// `queued`, and not sent yet: another command of the car runs first.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
    pub code: Option<String>,
    pub msg: Option<String>,
    /// What the Pi answered after the command was cancelled here (its status), when it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub late: Option<String>,
    /// Why it was cancelled here: `control_off`, `permission`, `pairing`, or `superseded` (it waited, and a later press
    /// took its place).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_why: Option<String>,
    /// Whether the Pi was told of it (`None`: it did not have to be).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_told: Option<bool>,
    pub took_ms: Option<u64>,
    pub woke: Option<bool>,
    pub attempts: Option<u64>,
    pub before: Option<Map<String, Value>>,
    pub after: Option<Map<String, Value>>,
    pub log_n: Option<u64>,
    pub confirm: Option<Confirm>,
    /// Its effect is still being looked for.
    pub looking: bool,
    /// When a frame of the car showed the effect, once one did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_at: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub baseline: Vec<Before>,
    /// What the signals to look at depend on ([`super::confirm::shown`]): the driver's side and how the warm-up heats.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_hand: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warm_up: Option<String>,
    /// The list version and item of an answer to an S verb (D.6 `sched`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sched: Option<Map<String, Value>>,
    /// The signed answers as they came (base64).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signed_accepted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signed_final: Option<String>,
    /// A second final that says otherwise, kept beside the first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signed_conflict: Option<String>,
    /// Its entry in the Pi's own log came.
    pub logged: bool,
    /// When something of it last changed.
    pub at_ms: u64,
}

impl Row {
    /// Neither answered nor given up (sent, or still waiting to be).
    pub fn in_flight(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "accepted")
    }

    /// The id it has at the Pi.
    pub fn wire_id(&self) -> &str {
        self.sent_as.as_deref().unwrap_or(&self.id)
    }

    /// Whether it ever went out: one that waited for another command and was given up did not.
    pub fn was_sent(&self) -> bool {
        self.seq > 0
    }
}

/// An entry of the Pi's log, as it wrote it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PiEntry {
    pub n: u64,
    pub recv_ms: u64,
    pub line: String,
}

/// Something about the Pi's log that an admin should see.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    pub seg: u32,
    /// `new_log`, `gap`, `rotated`.
    pub kind: String,
    pub from_n: u64,
    pub to_n: u64,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogMeta {
    /// The log's segment: a new one at each pairing.
    pub seg: u32,
    /// The entries of the segment held (0: none).
    pub first_n: u64,
    pub last_n: u64,
    pub last_hash: String,
    pub gaps: Vec<Gap>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Takeover {
    pub at_ms: u64,
    pub ip: Option<String>,
    /// The Pi itself came after it and showed that it is the Pi: shown, but not counted toward turning control off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub passed: bool,
    /// The broker's connection (of this run of the server).
    #[serde(skip)]
    pub conn: Option<u64>,
}

/// An automatic relock of the Pi that failed or was dropped (D.8 `relock`): the car may be unlocked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Relock {
    /// The command it was about (the unlock).
    pub id: String,
    /// When the Pi wrote it, by this server's clock.
    pub at_ms: u64,
    /// The same as the Pi's entry says it: unlike `at_ms`, it is the same each time the entry is read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said_ms: Option<u64>,
    /// `master_off`, `unpaired` or `restart` for one that ended without a try for that reason.
    pub dropped: Option<String>,
}

/// How far the time of an entry may be off when it is read again: how late a status came counts as its clock's error.
const READ_AGAIN_MS: u64 = 5000;

impl Relock {
    /// Whether the entry of `said_ms` (`at_ms` by this server's clock) is the one held as (`at`, `said`), or older.
    pub fn held(at: u64, said: Option<u64>, at_ms: u64, said_ms: u64) -> bool {
        said == Some(said_ms) || at_ms <= at.saturating_add(if said.is_none() { READ_AGAIN_MS } else { 0 })
    }
}

/// A cancel the car's Pi has still to be told of (G.5), until it answered one or nothing of it can run any more.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Owed {
    /// Everything at the Pi ends.
    pub all: bool,
    /// Only these commands.
    pub ids: BTreeSet<String>,
    /// When the last of it was asked.
    pub at_ms: u64,
}

impl Owed {
    pub fn none(&self) -> bool {
        !self.all && self.ids.is_empty()
    }
}

/// What is remembered of a car's link over a restart.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkRecord {
    /// The pairing all of this is of.
    pub pairing: String,
    /// The `conn` of the last status that was verified (C.2).
    pub conn: Option<String>,
    /// The ones before it, the newest last: the Pi may name any of them as its last one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conns: Vec<String>,
    pub takeovers: Vec<Takeover>,
    /// An admin put the takeovers up to then away: they are not shown, and still count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub takeover_seen_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relock: Option<Relock>,
    /// The relock entries up to then were put away, or the car was seen locked after them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relock_seen_ms: Option<u64>,
    /// The time in the entry itself of the last of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relock_seen_said_ms: Option<u64>,
    /// When something came that the pinned key did not sign, until an admin acknowledges it.
    pub bad_signature_ms: Option<u64>,
    /// When the last verified status came, about (kept now and then: for "last heard" after a restart).
    pub heard_ms: Option<u64>,
    /// Commands in the Pi's log that are not in the history here, and when that was seen.
    pub strangers: std::collections::BTreeMap<String, u64>,
    /// Those an admin looked at: still marked in the log, no notice any more.
    pub seen_strangers: std::collections::BTreeSet<String>,
    pub log: LogMeta,
    /// Whether the car's control was on when last looked at: turned off since, everything at the Pi ends.
    pub on: bool,
    pub owed: Owed,
}

fn failed<E: std::fmt::Display>(what: &'static str) -> impl Fn(E) -> ApiError {
    move |e| ApiError::server(format!("{what}: {e}"))
}

/// A record that is damaged counts as none (said once in the log): it can't come back, and must not stop what is not
/// damaged. A disk that does not answer is an error.
fn read<T: DeserializeOwned>(db: &Db, ns: &str, key: &str) -> ApiResult<Option<T>> {
    let why = match db.kv().get(ns, key) {
        Ok(None) => return Ok(None),
        Ok(Some(b)) => match serde_json::from_slice(&b) {
            Ok(v) => return Ok(Some(v)),
            Err(e) => e.to_string(),
        },
        Err(e @ (db::Error::Damaged { .. } | db::Error::Corrupt(_))) => e.to_string(),
        Err(e) => return Err(failed("reading what car control keeps")(e)),
    };
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let mut said = SAID.lock().unwrap_or_else(|p| p.into_inner());
    if said.len() < 1000 && said.insert(format!("{ns}/{key}")) {
        tracing::error!("car control: the record {ns}/{key} can't be read, so it counts as none: {why}");
    }
    Ok(None)
}

fn write(db: &Db, ns: &str, key: &str, v: &impl Serialize) -> ApiResult<()> {
    db.kv().put(ns, key, &serde_json::to_vec(v)?).map_err(failed("keeping what car control did"))
}

/// The hours with commands, by car, as the database has them (read once).
#[derive(Default)]
pub struct Hours(Option<BTreeSet<(String, u64)>>);

impl Hours {
    fn all(&mut self, db: &Db) -> ApiResult<&mut BTreeSet<(String, u64)>> {
        if self.0.is_none() {
            let keys = db.kv().keys_readable(COMMANDS).map_err(failed("reading the commands"))?;
            let hour = |k: &String| k.split_once('/').and_then(|(c, h)| Some((c.to_string(), h.parse().ok()?)));
            self.0 = Some(keys.iter().filter_map(hour).collect());
        }
        Ok(self.0.get_or_insert_default())
    }

    /// A car's hours with commands up to `hour`, the newest first.
    fn of(&mut self, db: &Db, car: &str, hour: u64) -> ApiResult<Vec<u64>> {
        let range = (car.to_string(), 0)..=(car.to_string(), hour);
        Ok(self.all(db)?.range(range).rev().map(|(_, h)| *h).collect())
    }
}

fn hour_key(car: &str, hour: u64) -> String {
    format!("{car}/{hour:08}")
}

/// The commands of one hour, the oldest first.
pub fn rows(db: &Db, car: &str, hour: u64) -> ApiResult<Vec<Row>> {
    Ok(read(db, COMMANDS, &hour_key(car, hour))?.unwrap_or_default())
}

/// What stands before every command of an hour, as a `before` of [`list_some`].
fn before_hour(hour: u64) -> String {
    let mut n = u128::from(hour * HOUR_MS) << 80;
    let mut out = [b'0'; 26];
    for c in out.iter_mut().rev() {
        *c = CROCKFORD[(n & 31) as usize];
        n >>= 5;
    }
    out.iter().map(|b| *b as char).collect()
}

/// The hour of a command id, as [`logged_in`] takes it.
pub fn hour_of(id: &str) -> Option<u64> {
    Some(time_of(id)? / HOUR_MS)
}

/// The commands of an hour whose entry in the Pi's own log came.
pub fn logged_in(db: &Db, car: &str, hour: u64) -> ApiResult<BTreeSet<String>> {
    Ok(rows(db, car, hour)?.into_iter().filter(|r| r.logged).map(|r| r.id).collect())
}

/// Keeps a command, in the place of what was kept of it.
pub fn put(db: &Db, hours: &mut Hours, row: &Row) -> ApiResult<()> {
    let hour = time_of(&row.id).ok_or_else(|| ApiError::server("a command without an id"))? / HOUR_MS;
    let mut all = rows(db, &row.car, hour)?;
    match all.binary_search_by(|r| r.id.cmp(&row.id)) {
        Ok(i) => all[i] = row.clone(),
        Err(i) => all.insert(i, row.clone()),
    }
    write(db, COMMANDS, &hour_key(&row.car, hour), &all)?;
    hours.all(db)?.insert((row.car.clone(), hour));
    Ok(())
}

/// Takes a command out (one that could not be sent after all).
pub fn remove(db: &Db, hours: &mut Hours, car: &str, id: &str) -> ApiResult<()> {
    let Some(hour) = time_of(id).map(|t| t / HOUR_MS) else { return Ok(()) };
    let mut all = rows(db, car, hour)?;
    all.retain(|r| r.id != id);
    if all.is_empty() {
        db.kv().delete(COMMANDS, &hour_key(car, hour)).map_err(failed("removing a command"))?;
        hours.all(db)?.remove(&(car.to_string(), hour));
        return Ok(());
    }
    write(db, COMMANDS, &hour_key(car, hour), &all)
}

pub fn get(db: &Db, car: &str, id: &str) -> ApiResult<Option<Row>> {
    let Some(at) = time_of(id) else { return Ok(None) };
    Ok(rows(db, car, at / HOUR_MS)?.into_iter().find(|r| r.id == id))
}

/// A car's commands that `which` wants, the newest first, at most `limit`, those before the command `before`.
pub fn list(
    db: &Db,
    hours: &mut Hours,
    car: &str,
    before: Option<&str>,
    limit: usize,
    which: impl Fn(&Row) -> bool,
) -> ApiResult<Vec<Row>> {
    list_since(db, hours, car, (0, before), limit, which)
}

/// [`list`] of those made since `since_ms`: the hours before it are not read.
pub fn list_since(
    db: &Db,
    hours: &mut Hours,
    car: &str,
    (since_ms, before): (u64, Option<&str>),
    limit: usize,
    which: impl Fn(&Row) -> bool,
) -> ApiResult<Vec<Row>> {
    let newest = before.and_then(time_of).map_or(u64::MAX, |t| t / HOUR_MS);
    let which = |r: &Row| time_of(&r.id).is_some_and(|t| t >= since_ms) && which(r);
    let mut out = Vec::new();
    for hour in hours.of(db, car, newest)?.into_iter().take_while(|h| *h >= since_ms / HOUR_MS) {
        let all = rows(db, car, hour)?;
        out.extend(all.into_iter().rev().filter(|r| before.is_none_or(|b| r.id.as_str() < b) && which(r)));
        if out.len() >= limit {
            out.truncate(limit);
            break;
        }
    }
    Ok(out)
}

/// [`list`] that reads at most `most` hours with commands: they, and the `before` to go on with (`None`: that was all).
pub fn list_some(
    db: &Db,
    hours: &mut Hours,
    car: &str,
    before: Option<&str>,
    (limit, most): (usize, usize),
    which: impl Fn(&Row) -> bool,
) -> ApiResult<(Vec<Row>, Option<String>)> {
    let newest = before.and_then(time_of).map_or(u64::MAX, |t| t / HOUR_MS);
    let mut out = Vec::new();
    for (i, hour) in hours.of(db, car, newest)?.into_iter().enumerate() {
        if i >= most {
            return Ok((out, Some(before_hour(hour + 1))));
        }
        let all = rows(db, car, hour)?;
        // (one more than wanted: whether there is more is known then)
        out.extend(all.into_iter().rev().filter(|r| before.is_none_or(|b| r.id.as_str() < b) && which(r)));
        if out.len() > limit {
            out.truncate(limit);
            let next = out.last().map(|r| r.id.clone());
            return Ok((out, next));
        }
    }
    Ok((out, None))
}

/// The commands of the last hours that still wait for something (read as the server starts).
pub fn unsettled(db: &Db, hours: &mut Hours) -> ApiResult<Vec<Row>> {
    let cars: BTreeSet<String> = hours.all(db)?.iter().map(|(c, _)| c.clone()).collect();
    let mut out = Vec::new();
    for car in cars {
        for hour in hours.of(db, &car, u64::MAX)?.into_iter().take(3) {
            out.extend(rows(db, &car, hour)?.into_iter().filter(|r| r.in_flight() || r.looking));
        }
    }
    Ok(out)
}

// ---- the link

pub fn link(db: &Db, car: &str) -> ApiResult<Option<LinkRecord>> {
    read(db, LINKS, car)
}

pub fn put_link(db: &Db, car: &str, r: &LinkRecord) -> ApiResult<()> {
    write(db, LINKS, car, r)
}

// ---- the Pi's log

fn block_key(car: &str, seg: u32, block: u64) -> String {
    format!("{car}/{seg:06}/{block:010}")
}

fn block(db: &Db, car: &str, seg: u32, block: u64) -> ApiResult<Vec<PiEntry>> {
    Ok(read(db, PI_LOG, &block_key(car, seg, block))?.unwrap_or_default())
}

/// The entry `n` of a segment.
pub fn pi_entry(db: &Db, car: &str, seg: u32, n: u64) -> ApiResult<Option<PiEntry>> {
    Ok(block(db, car, seg, n / BLOCK)?.into_iter().find(|e| e.n == n))
}

/// Keeps entries (consecutive, in order).
pub fn put_pi_entries(db: &Db, car: &str, seg: u32, new: &[PiEntry]) -> ApiResult<()> {
    for part in new.chunk_by(|a, b| a.n / BLOCK == b.n / BLOCK) {
        let Some(at) = part.first().map(|e| e.n / BLOCK) else { continue };
        let mut all = block(db, car, seg, at)?;
        all.retain(|e| !part.iter().any(|p| p.n == e.n));
        all.extend_from_slice(part);
        all.sort_by_key(|e| e.n);
        write(db, PI_LOG, &block_key(car, seg, at), &all)?;
    }
    Ok(())
}

/// Entries of the Pi's log with the segment each is in.
pub type Found = Vec<(u32, PiEntry)>;

/// Where the log goes on from: the segment, and the entry after the last one wanted.
pub type Mark = (u32, u64);

/// The entries that `which` wants before `from`, the newest first, at most `limit`, looking at `look` at most: they,
/// and where to go on (`None`: that was all). Only records that are there are read, however far apart their numbers
/// are.
pub fn pi_entries(
    db: &Db,
    car: &str,
    from: Mark,
    limit: usize,
    look: u64,
    mut which: impl FnMut(&PiEntry) -> bool,
) -> ApiResult<(Found, Option<Mark>)> {
    let (mut out, mut looked) = (Vec::new(), 0u64);
    if from.1 <= 1 && from.0 <= 1 {
        return Ok((out, None));
    }
    let start = format!("{car}/");
    let keys = db.kv().keys_readable(PI_LOG).map_err(failed("reading the Pi's log"))?;
    let of = |k: &String| {
        let (seg, at) = k.strip_prefix(&start)?.split_once('/')?;
        Some((seg.parse::<u32>().ok()?, at.parse::<u64>().ok()?))
    };
    let first = (from.0, from.1.saturating_sub(1) / BLOCK);
    let mut blocks: Vec<(u32, u64)> = keys.iter().filter_map(of).filter(|b| *b <= first).collect();
    blocks.sort_unstable();
    for (seg, at) in blocks.into_iter().rev() {
        for e in block(db, car, seg, at)?.into_iter().rev().filter(|e| (seg, e.n) < from) {
            // (there is this one more)
            if out.len() >= limit || looked >= look {
                return Ok((out, Some((seg, e.n + 1))));
            }
            looked += 1;
            if which(&e) {
                out.push((seg, e));
            }
        }
    }
    Ok((out, None))
}

/// The newest segment of a car's log that is held (0: none).
pub fn newest_segment(db: &Db, car: &str) -> ApiResult<u32> {
    let start = format!("{car}/");
    let keys = db.kv().keys_readable(PI_LOG).map_err(failed("reading the Pi's log"))?;
    Ok(keys.iter().filter_map(|k| k.strip_prefix(&start)?.split('/').next()?.parse().ok()).max().unwrap_or(0))
}

// ---- how long

/// Removes what is older than [`KEEP_MS`], and what is remembered of the link of a car that is not `paired` any more
/// once nothing of its Pi's log is left.
pub fn tidy(db: &Db, hours: &mut Hours, now: u64, paired: impl Fn(&str) -> bool) -> ApiResult<()> {
    let Some(oldest) = now.checked_sub(KEEP_MS) else { return Ok(()) };
    let old: Vec<(String, u64)> = hours.all(db)?.iter().filter(|(_, h)| (h + 1) * HOUR_MS <= oldest).cloned().collect();
    for (car, hour) in old {
        db.kv().delete(COMMANDS, &hour_key(&car, hour)).map_err(failed("removing old commands"))?;
        hours.all(db)?.remove(&(car, hour));
    }
    let mut keys = db.kv().keys_readable(PI_LOG).map_err(failed("reading the Pi's log"))?;
    keys.sort_unstable();
    // the cars of which something stays
    let mut left: BTreeSet<&str> = BTreeSet::new();
    for key in &keys {
        // (oldest first within a car: what follows one that stays is younger, and is not read)
        let car = key.split('/').next().unwrap_or_default();
        if left.contains(car) {
            continue;
        }
        // (one that can't be read says no time: it goes with the one after it, or stays with it)
        match read::<Vec<PiEntry>>(db, PI_LOG, key)?.and_then(|b| b.last().map(|e| e.recv_ms)) {
            Some(t) if t <= oldest => {
                db.kv().delete(PI_LOG, key).map_err(failed("removing the Pi's old log entries"))?;
            }
            Some(_) => {
                left.insert(car);
            }
            None => {}
        }
    }
    for car in db.kv().keys_readable(LINKS).map_err(failed("reading the links"))? {
        if !left.contains(&*car) && !paired(&car) {
            db.kv().delete(LINKS, &car).map_err(failed("removing an old link"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const NOW: u64 = 1_790_000_000_000;

    fn db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let db = Db::open(&data, Arc::new(v), db::Options::default()).unwrap();
        (dir, db)
    }

    fn row(car: &str, at: u64, status: &str) -> Row {
        Row { id: new_id(at).unwrap(), car: car.into(), status: status.into(), ..Row::default() }
    }

    #[test]
    fn an_id_is_a_ulid_that_says_its_time() {
        let id = new_id(NOW).unwrap();
        assert!(carlink::enc::is_ulid(&id), "{id}");
        assert_eq!(time_of(&id), Some(NOW));
        assert_eq!(time_of("not an id"), None);
        assert!(new_id(NOW + 1).unwrap() > id && new_id(NOW).unwrap() != id);
    }

    #[test]
    fn commands_are_found_listed_and_go_after_their_time() {
        let (_d, db) = db();
        let mut h = Hours::default();
        let all: Vec<Row> = (0..5).map(|i| row("c1", NOW + i * 40 * 60_000, "done")).collect();
        for r in &all {
            put(&db, &mut h, r).unwrap();
        }
        let other = row("c2", NOW, "queued");
        put(&db, &mut h, &other).unwrap();
        let mut changed = all[1].clone();
        changed.status = "failed".into();
        put(&db, &mut h, &changed).unwrap();
        assert_eq!(get(&db, "c1", &all[1].id).unwrap(), Some(changed.clone()));
        assert_eq!(get(&db, "c2", &all[1].id).unwrap(), None);
        // (as after a restart too)
        for h in [&mut h, &mut Hours::default()] {
            let ids = |rows: Vec<Row>| rows.into_iter().map(|r| r.id).collect::<Vec<_>>();
            let of = |i: &[usize]| i.iter().map(|i| all[*i].id.clone()).collect::<Vec<_>>();
            assert_eq!(ids(list(&db, h, "c1", None, 2, |_| true).unwrap()), of(&[4, 3]));
            assert_eq!(ids(list(&db, h, "c1", Some(&all[3].id), 9, |_| true).unwrap()), of(&[2, 1, 0]));
            assert_eq!(ids(list(&db, h, "c1", None, 9, |r| r.status == "failed").unwrap()), of(&[1]));
            assert_eq!(unsettled(&db, h).unwrap(), std::slice::from_ref(&other));
        }
        remove(&db, &mut h, "c2", &other.id).unwrap();
        assert_eq!(list(&db, &mut h, "c2", None, 9, |_| true).unwrap(), []);
        tidy(&db, &mut h, NOW + KEEP_MS + 2 * HOUR_MS, |_| true).unwrap();
        let left = list(&db, &mut h, "c1", None, 9, |_| true).unwrap();
        assert!(!left.is_empty() && left.len() < 5, "{}", left.len());
        tidy(&db, &mut h, NOW + KEEP_MS + 24 * HOUR_MS, |_| true).unwrap();
        assert_eq!(list(&db, &mut Hours::default(), "c1", None, 9, |_| true).unwrap(), []);
    }

    /// The file that changed or came with `f`, its middle turned around.
    fn damage(dir: &std::path::Path, f: impl FnOnce()) {
        fn all(d: &std::path::Path, out: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>) {
            for e in std::fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    all(&p, out);
                } else {
                    out.insert(p.clone(), std::fs::read(&p).unwrap());
                }
            }
        }
        let files = || {
            let mut out = std::collections::BTreeMap::new();
            all(&dir.join("data"), &mut out);
            out
        };
        let before = files();
        f();
        let kv = |p: &std::path::Path| p.extension().is_some_and(|x| x == "kv");
        let (p, mut b) = files().into_iter().find(|(p, b)| kv(p) && before.get(p) != Some(b)).unwrap();
        let mid = b.len() / 2;
        b[mid] ^= 0xff;
        // (a change in the very tick of the write, as no other program makes, could not be told from it)
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(p, b).unwrap();
    }

    #[test]
    fn a_damaged_record_hides_no_other() {
        let (d, db) = db();
        let mut h = Hours::default();
        let (old, new) = (row("c1", NOW, "queued"), row("c1", NOW + 2 * HOUR_MS, "queued"));
        damage(d.path(), || put(&db, &mut h, &old).unwrap());
        put(&db, &mut h, &new).unwrap();
        let e = |n: u64| PiEntry { n, recv_ms: NOW + n, line: "{}".into() };
        damage(d.path(), || put_pi_entries(&db, "c1", 1, &[e(1)]).unwrap());
        put_pi_entries(&db, "c1", 2, &[e(1)]).unwrap();
        damage(d.path(), || put_link(&db, "c1", &LinkRecord::default()).unwrap());
        for h in [&mut h, &mut Hours::default()] {
            assert_eq!(list(&db, h, "c1", None, 9, |_| true).unwrap(), std::slice::from_ref(&new));
            assert_eq!(unsettled(&db, h).unwrap(), std::slice::from_ref(&new));
            assert_eq!(get(&db, "c1", &old.id).unwrap(), None);
            tidy(&db, h, NOW + 1, |_| true).unwrap();
        }
        assert_eq!(link(&db, "c1").unwrap(), None);
        assert_eq!(newest_segment(&db, "c1").unwrap(), 2);
        // and it can be written again
        put(&db, &mut h, &old).unwrap();
        put_link(&db, "c1", &LinkRecord::default()).unwrap();
        assert_eq!(get(&db, "c1", &old.id).unwrap(), Some(old));
        assert!(link(&db, "c1").unwrap().is_some());
    }

    #[test]
    fn the_hours_before_the_ones_wanted_are_not_read() {
        let (_d, db) = db();
        let mut h = Hours::default();
        for i in 0..20 {
            put(&db, &mut h, &row("c1", NOW + i * HOUR_MS, "done")).unwrap();
        }
        let before = db.kv().reads();
        let since = NOW + 18 * HOUR_MS;
        assert_eq!(list_since(&db, &mut h, "c1", (since, None), 999, |_| true).unwrap().len(), 2);
        assert!(db.kv().reads() - before <= 2, "{}", db.kv().reads() - before);
    }

    #[test]
    fn the_link_of_a_car_not_paired_any_more_goes_with_the_last_of_its_log() {
        let (_d, db) = db();
        let e = |n: u64| PiEntry { n, recv_ms: NOW + n, line: "{}".into() };
        for car in ["c1", "c2"] {
            put_pi_entries(&db, car, 1, &[e(1)]).unwrap();
            put_link(&db, car, &LinkRecord::default()).unwrap();
        }
        let is_there = |car: &str| link(&db, car).unwrap().is_some();
        tidy(&db, &mut Hours::default(), NOW + 2 + KEEP_MS / 2, |c| c == "c1").unwrap();
        assert!(is_there("c1") && is_there("c2"), "its log is still held");
        tidy(&db, &mut Hours::default(), NOW + 2 + KEEP_MS, |c| c == "c1").unwrap();
        assert!(is_there("c1") && !is_there("c2"));
        assert_eq!(newest_segment(&db, "c2").unwrap(), 0);
    }

    /// A log with a hole of millions of numbers, and one asked for from the highest number there is.
    #[test]
    fn a_hole_in_the_pis_log_is_stepped_over() {
        let (_d, db) = db();
        let e = |n: u64| PiEntry { n, recv_ms: NOW, line: "{}".into() };
        const FAR: u64 = 9_000_000_000_000_000;
        put_pi_entries(&db, "c1", 1, &[e(1), e(2)]).unwrap();
        put_pi_entries(&db, "c1", 1, &[e(FAR)]).unwrap();
        put_pi_entries(&db, "c1", 2, &[e(5)]).unwrap();
        let reads = db.kv().reads();
        let (got, next) = pi_entries(&db, "c1", (2, i64::MAX as u64), 10, 1000, |_| true).unwrap();
        assert_eq!(got.iter().map(|(s, e)| (*s, e.n)).collect::<Vec<_>>(), [(2, 5), (1, FAR), (1, 2), (1, 1)]);
        assert_eq!(next, None);
        assert!(db.kv().reads() - reads <= 8, "{}", db.kv().reads() - reads);
    }

    #[test]
    fn a_long_history_is_read_a_part_at_a_time() {
        let (_d, db) = db();
        let mut h = Hours::default();
        for i in 0..10 {
            put(&db, &mut h, &row("c1", NOW + i * HOUR_MS, if i == 0 { "failed" } else { "done" })).unwrap();
        }
        // (what is wanted is in the oldest hour only)
        let wanted = |r: &Row| r.status == "failed";
        let (mut before, mut asked, mut found) = (None, 0, Vec::new());
        loop {
            let (got, next) = list_some(&db, &mut h, "c1", before.as_deref(), (5, 4), wanted).unwrap();
            asked += 1;
            found.extend(got);
            before = next;
            if before.is_none() {
                break;
            }
            assert!(carlink::enc::is_ulid(before.as_ref().unwrap()));
        }
        assert_eq!((found.len(), asked), (1, 3));
        let (got, next) = list_some(&db, &mut h, "c1", None, (4, 100), |_| true).unwrap();
        assert_eq!((got.len(), next.as_ref()), (4, got.last().map(|r| &r.id)));
        let (got, next) = list_some(&db, &mut h, "c1", next.as_deref(), (6, 100), |_| true).unwrap();
        assert_eq!((got.len(), next), (6, None), "the last ones");
    }

    #[test]
    fn the_pis_log_is_read_back_over_its_segments() {
        let (_d, db) = db();
        let e = |n: u64| PiEntry { n, recv_ms: NOW + n, line: format!("{{\"n\":{n}}}") };
        put_pi_entries(&db, "c1", 1, &(60..80).map(e).collect::<Vec<_>>()).unwrap();
        put_pi_entries(&db, "c1", 2, &(1..4).map(e).collect::<Vec<_>>()).unwrap();
        assert_eq!(pi_entry(&db, "c1", 1, 64).unwrap(), Some(e(64)));
        assert_eq!(pi_entry(&db, "c1", 2, 64).unwrap(), None);
        let ns = |v: &[(u32, PiEntry)]| v.iter().map(|(s, e)| (*s, e.n)).collect::<Vec<_>>();
        let (got, next) = pi_entries(&db, "c1", (2, 4), 5, 1000, |_| true).unwrap();
        assert_eq!((ns(&got), next), (vec![(2, 3), (2, 2), (2, 1), (1, 79), (1, 78)], Some((1, 78))));
        let (got, next) = pi_entries(&db, "c1", (1, 78), 100, 1000, |e| e.n < 62).unwrap();
        assert_eq!((ns(&got), next), (vec![(1, 61), (1, 60)], None));
        let (got, next) = pi_entries(&db, "c1", (2, 4), 100, 4, |_| true).unwrap();
        assert_eq!((got.len(), next), (4, Some((1, 79))), "no more than so many are looked at");
        // exactly all of them: nothing more is promised
        let (got, next) = pi_entries(&db, "c1", (1, 80), 20, 1000, |_| true).unwrap();
        assert_eq!((got.len(), next), (20, None));
        tidy(&db, &mut Hours::default(), NOW + KEEP_MS + 70, |_| true).unwrap();
        assert_eq!(ns(&pi_entries(&db, "c1", (1, 80), 100, 1000, |_| true).unwrap().0).len(), 16, "a block at a time");
    }
}
