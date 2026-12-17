//! The SMO app's own log (its errors, stalls, restarts and status), on the upload port:
//!
//! `POST /api/can/app-logs`, `Content-Type: application/x-ndjson`, at most [`MAX_BODY`] bytes, one JSON object a line:
//! `{ run, seq, t, level, tag, msg, build?, data? }`. `run` (16 hex digits, new at each start of the app) and `seq`
//! (counts up from 1 within it) identify a line of a car. Answers `{ ok, saved, duplicates, bad }` once the lines are
//! on the disk; the app then deletes its copy.
//!
//! It shares the uploads' port, TLS and tokens and nothing else: it is no CAN log. Its lines are in a folder of their
//! own (`<data>/app-logs/<car key>/`, never `can/`, where a folder alone makes a car key known), the judge, the
//! missing logs, the contacts and the engine hear nothing of it, its requests count in a window of their own
//! ([`MAX_REQUESTS`]), and it stops storing while the disk still has room for the uploads ([`MIN_FREE`]).
//!
//! # On the disk
//!
//! Parts `<YYYY-MM-DD>.<nnnn>.log` (the day the server received their lines; the number goes on from part to part and
//! gives their order, so a server clock set back or ahead mixes nothing up), sealed ([`vault::Records`]), labelled
//! with their path under the data folder; a record holds whole lines ([`Line`] as JSON, one a line). A part grows to
//! about [`Limits::part_bytes`], then the next begins. Nothing is rewritten: the oldest parts are deleted whole, once
//! the car has more than [`MAX_BYTES`] or a part's day is more than [`KEEP_DAYS`] days past.
//!
//! What a car's parts hold of each run (for telling a line sent again), its tags and its error counts are in memory
//! for the cars used lately, read from the parts when not.

use crate::api::{Conn, TokenShown, Uploads};
use crate::cache::{KeyLocks, Lru};
use crate::error::ApiError;
use axum::Json;
use axum::extract::{Request, State};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use vault::Vault;

/// The path of the app log's route.
pub const PATH: &str = "/api/can/app-logs";
/// The version of the lines' format a ping names.
pub const VERSION: u32 = 1;
/// The most bytes of a request's body.
pub const MAX_BODY: usize = 256 * 1024;
/// Requests per token in [`crate::api::WINDOW`] (10 minutes), counted apart from the uploads'.
pub const MAX_REQUESTS: usize = 120;
/// How long a car's lines are kept (whole days), and how many bytes of them on the disk.
pub const KEEP_DAYS: u64 = 30;
pub const MAX_BYTES: u64 = 50 * 1024 * 1024;
/// Nothing more is stored with less than this free: more than the biggest upload asks for (twice its size and
/// [`crate::store::MIN_FREE`]), so the app's log stops first and never takes an upload's room.
pub const MIN_FREE: u64 = crate::store::MIN_FREE + 2 * crate::store::MAX_FILE + (256 << 20);
/// The folder under the data folder.
pub const DIR: &str = "app-logs";

/// The longest message (characters) and the biggest `data` (bytes of JSON) kept. A longer message is cut, a bigger
/// `data` replaced by `{ "tooLarge": <its bytes> }`: the line itself is kept.
const MAX_MSG: usize = 4000;
const MAX_DATA: usize = 8 * 1024;
const MAX_TAG: usize = 32;
/// The latest time a line may name (the last one a browser can show).
const MAX_T: u64 = 8_640_000_000_000_000;
/// The highest `seq` and `build` (whole numbers a browser reads exactly).
const MAX_INT: u64 = (1 << 53) - 1;
/// Lines are packed into records up to this big (a sealed record holds 64 KiB; the longest line is well under it).
const RECORD: usize = 56 * 1024;
/// A silence between two lines longer than this is shown: what a freeze of the app looks like.
pub const GAP_MS: u64 = 10 * 60 * 1000;
/// Cars whose [`CarState`] is kept in memory.
const CACHED: usize = 512;
/// The runs and ranges of numbers one car's state holds at most (an app that sends its lines in order has one range a
/// run). Past it the oldest are forgotten: a line of theirs sent again would be stored again, and nothing else changes.
const MAX_HELD: usize = 20_000;
/// How long the rest of a refused request's body is read, and how much of it, so that the sender gets the answer (a
/// connection closed with its bytes unread is reset, and the answer and its `Retry-After` lost).
const DRAIN: std::time::Duration = std::time::Duration::from_secs(5);
const DRAIN_BYTES: usize = 2 * MAX_BODY;
/// Runs a summary lists at most (the newest), and tags.
const MAX_RUNS: usize = 200;
const MAX_TAGS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub const WORDS: [&'static str; 4] = ["debug", "info", "warn", "error"];

    pub fn parse(s: &str) -> Option<Level> {
        Some(match s {
            "debug" => Level::Debug,
            "info" => Level::Info,
            "warn" => Level::Warn,
            "error" => Level::Error,
            _ => return None,
        })
    }

    pub fn word(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// One line as it is stored and downloaded: as the app sent it, with `received` (when the server got it, Unix ms).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub run: String,
    pub seq: u64,
    /// The app's clock, Unix ms: it can be wrong.
    pub t: u64,
    pub received: u64,
    pub level: Level,
    pub tag: String,
    pub msg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Map<String, serde_json::Value>>,
}

impl Line {
    /// A line of a request; `None` when it can't be read.
    fn parse(bytes: &[u8], received: u64) -> Option<Line> {
        let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let o = v.as_object()?;
        let run = o.get("run")?.as_str()?;
        if run.len() != 16 || !run.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let seq = o.get("seq")?.as_u64().filter(|n| (1..=MAX_INT).contains(n))?;
        let t = o.get("t")?.as_u64().filter(|t| *t <= MAX_T)?;
        let level = Level::parse(o.get("level")?.as_str()?)?;
        // (no comma: a search names several tags with commas between)
        let tag = o.get("tag")?.as_str()?.trim().to_lowercase().replace(',', "_");
        let tag: String = tag.chars().take(MAX_TAG).collect();
        if tag.is_empty() {
            return None;
        }
        let msg: String = o.get("msg")?.as_str()?.chars().take(MAX_MSG).collect();
        let build = o.get("build").and_then(serde_json::Value::as_u64).filter(|b| *b <= MAX_INT);
        let data =
            o.get("data").and_then(|d| d.as_object()).filter(|d| !d.is_empty()).map(|d| {
                match serde_json::to_vec(d).map(|b| b.len()) {
                    Ok(n) if n <= MAX_DATA => d.clone(),
                    n => serde_json::Map::from_iter([("tooLarge".to_string(), n.unwrap_or(0).into())]),
                }
            });
        Some(Line { run: run.to_ascii_lowercase(), seq, t, received, level, tag, msg, build, data })
    }
}

/// Which lines to show. Empty or `None`: all.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub levels: Vec<Level>,
    pub tags: Vec<String>,
    pub run: Option<String>,
    /// In the message or the data, upper and lower case alike.
    pub text: Option<String>,
}

impl Filter {
    fn lowered(&self) -> Filter {
        Filter {
            levels: self.levels.clone(),
            tags: self.tags.iter().map(|t| t.to_lowercase()).collect(),
            run: self.run.as_ref().map(|r| r.to_ascii_lowercase()),
            text: self.text.as_ref().map(|t| t.to_lowercase()).filter(|t| !t.is_empty()),
        }
    }

    fn of_run(&self, l: &Line) -> bool {
        self.run.as_ref().is_none_or(|r| *r == l.run)
    }

    fn shows(&self, l: &Line) -> bool {
        (self.levels.is_empty() || self.levels.contains(&l.level))
            && (self.tags.is_empty() || self.tags.contains(&l.tag))
            && self.of_run(l)
            && self.text.as_ref().is_none_or(|t| {
                l.msg.to_lowercase().contains(t)
                    || l.data
                        .as_ref()
                        .is_some_and(|d| serde_json::to_string(d).is_ok_and(|s| s.to_lowercase().contains(t)))
            })
    }
}

/// A line of a page (newest first), and what lies between it and the next older line shown (lines the filter hides
/// included, so a filter never hides a freeze).
#[derive(Debug, Clone, Serialize)]
pub struct Shown {
    #[serde(flatten)]
    pub line: Line,
    /// The app started: this line, or a hidden one since the line before, is the first of another run.
    pub run_start: bool,
    /// The longest silence of more than [`GAP_MS`], by the app's clock.
    pub gap_ms: Option<u64>,
}

/// What the lines a filter hides hold since the newest line it shows (as a [`Shown`]'s own marks).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Marks {
    pub run_start: bool,
    pub gap_ms: Option<u64>,
}

/// Where a page ended: per car key, the part's number and the line within it the next page begins before.
pub type Cursor = BTreeMap<String, (u32, usize)>;

/// A page of lines ([`AppLogs::page`]).
#[derive(Debug, Default)]
pub struct Page {
    pub items: Vec<Shown>,
    pub next: Option<Cursor>,
    /// Newer than the first of `items` and hidden.
    pub newer: Marks,
}

/// A start of the app.
#[derive(Debug, Clone, Serialize)]
pub struct Run {
    pub run: String,
    /// Its first and last line, by the app's clock.
    pub first_ms: u64,
    pub last_ms: u64,
    pub lines: u64,
    pub build: Option<u64>,
}

/// What a car has of the app's log.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub lines: u64,
    pub bytes: u64,
    pub last_received_ms: Option<u64>,
    /// The app's build, as the line received last says.
    pub build: Option<u64>,
    /// Lines of level `error` received in the last 24 hours.
    pub errors_24h: u64,
    pub tags: Vec<String>,
    /// Newest first, at most 200.
    pub runs: Vec<Run>,
}

/// What became of a request's lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Saved {
    pub saved: u64,
    pub duplicates: u64,
    pub bad: u64,
}

/// Why lines were not stored.
#[derive(Debug)]
pub enum Failed {
    /// The disk has too little room.
    Full,
    Io(io::Error),
}

impl From<io::Error> for Failed {
    fn from(e: io::Error) -> Failed {
        if vault::disk::is_full(&e) { Failed::Full } else { Failed::Io(e) }
    }
}

/// The cars of the app logs (set by the server; none in a test: every tied car key has a car).
pub trait Cars: Send + Sync {
    /// Whether the car key belongs to a car here. Off the async threads.
    fn has_car(&self, key: &str) -> bool;
    /// Lines of the car key were stored (or all deleted). Quick.
    fn changed(&self, _key: &str) {}
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub part_bytes: u64,
    pub max_bytes: u64,
    pub keep_days: u64,
    pub min_free: u64,
    pub free_space: fn(&Path) -> u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            part_bytes: 512 * 1024,
            max_bytes: MAX_BYTES,
            keep_days: KEEP_DAYS,
            min_free: MIN_FREE,
            free_space: crate::store::free_space,
        }
    }
}

/// A run as the parts hold it.
#[derive(Debug, Clone, Default)]
struct RunState {
    /// The `seq`s held, as ranges (first -> last) that never touch: a run sent in order is one.
    held: BTreeMap<u64, u64>,
    first_t: u64,
    last_t: u64,
    lines: u64,
    build: Option<u64>,
    /// The number of the line that came last: the newest run has the highest.
    at: u64,
}

impl RunState {
    /// Notes `seq`: false when it is held already.
    fn add(&mut self, seq: u64) -> bool {
        let before = self.held.range(..=seq).next_back().map(|(a, b)| (*a, *b));
        if before.is_some_and(|(_, last)| last >= seq) {
            return false;
        }
        let last = self.held.remove(&(seq + 1)).unwrap_or(seq);
        let first = before.filter(|(_, last)| last + 1 == seq).map_or(seq, |(first, _)| first);
        self.held.insert(first, last);
        true
    }
}

#[derive(Debug, Clone, Default)]
struct CarState {
    runs: HashMap<String, RunState>,
    tags: std::collections::BTreeSet<String>,
    /// Errors received, by minute (the last day's).
    errors: BTreeMap<u64, u64>,
    lines: u64,
    last_received: Option<u64>,
    build: Option<u64>,
    /// Runs and ranges held, about (counted again when past [`MAX_HELD`]).
    held: usize,
    /// Its parts were synced since they were read: what it holds is on the disk for certain.
    synced: bool,
}

const MINUTE: u64 = 60_000;
const DAY: u64 = 24 * 60 * MINUTE;

impl CarState {
    /// Notes a line: false when its run and number are held already.
    fn add(&mut self, l: &Line) -> bool {
        let r = self.runs.entry(l.run.clone()).or_insert_with(|| RunState {
            first_t: l.t,
            last_t: l.t,
            ..RunState::default()
        });
        if !r.add(l.seq) {
            return false;
        }
        self.lines += 1;
        r.first_t = r.first_t.min(l.t);
        r.last_t = r.last_t.max(l.t);
        r.lines += 1;
        r.build = l.build.or(r.build);
        r.at = self.lines;
        self.held += 1;
        if self.held > MAX_HELD {
            self.forget();
        }
        if self.tags.len() < MAX_TAGS && !self.tags.contains(&l.tag) {
            self.tags.insert(l.tag.clone());
        }
        if l.level == Level::Error {
            *self.errors.entry(l.received / MINUTE).or_default() += 1;
            // (only the last day's are asked for)
            let from = (l.received / MINUTE).saturating_sub(DAY / MINUTE);
            while self.errors.first_key_value().is_some_and(|(m, _)| *m < from) {
                self.errors.pop_first();
            }
        }
        self.last_received = self.last_received.max(Some(l.received));
        self.build = l.build.or(self.build);
        true
    }

    /// Counts what is held, and forgets the oldest of it while that is more than three quarters of [`MAX_HELD`].
    fn forget(&mut self) {
        const DOWN_TO: usize = MAX_HELD * 3 / 4;
        self.held = self.runs.values().map(|r| 1 + r.held.len()).sum();
        if self.held <= DOWN_TO {
            return;
        }
        let mut oldest: Vec<(u64, String)> = self.runs.iter().map(|(k, r)| (r.at, k.clone())).collect();
        oldest.sort_unstable();
        // (the newest run stays, with its highest numbers)
        oldest.pop();
        for (_, run) in oldest {
            if self.held <= DOWN_TO {
                return;
            }
            self.held -= self.runs.remove(&run).map_or(0, |r| 1 + r.held.len());
        }
        for r in self.runs.values_mut() {
            while self.held > DOWN_TO && r.held.len() > 1 {
                r.held.pop_first();
                self.held -= 1;
            }
        }
    }
}

/// A part's file.
#[derive(Debug, Clone)]
struct Part {
    day: String,
    n: u32,
    path: PathBuf,
    bytes: u64,
}

/// `<YYYY-MM-DD>.<nnnn>.log`.
fn part_of(name: &str) -> Option<(String, u32)> {
    let (day, n) = name.strip_suffix(".log")?.split_once('.')?;
    let b = day.as_bytes();
    let ok = b.len() == 10
        && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() });
    (ok && n.len() >= 4 && n.bytes().all(|c| c.is_ascii_digit())).then(|| Some((day.to_string(), n.parse().ok()?)))?
}

/// The UTC day of `ms`.
fn day_of(ms: u64) -> String {
    // (civil from days: Howard Hinnant's algorithm, days from 1970 on)
    let z = ms / DAY + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn io_err(e: vault::Error) -> io::Error {
    match e {
        vault::Error::Io(e) => e,
        e => io::Error::other(e),
    }
}

/// The cars' app logs. Every method that reads or writes files blocks.
pub struct AppLogs {
    dir: PathBuf,
    vault: Arc<Vault>,
    /// The data folder's write gate: whoever calls [`AppLogs::store`], [`AppLogs::clean`] or [`AppLogs::remove`] goes
    /// through it first ([`crate::api::enter_gate`]).
    pub gate: gate::Gate,
    limits: Limits,
    locks: KeyLocks<Mutex<()>>,
    cars: Mutex<Lru<CarState>>,
    /// The car keys with a request being answered ([`Busy`]).
    busy: Mutex<std::collections::HashSet<String>>,
    owner: RwLock<Option<Arc<dyn Cars>>>,
}

impl AppLogs {
    /// The app logs in `<data>/app-logs` (made with the first line stored, not before).
    pub fn new(data: &Path, vault: Arc<Vault>, gate: gate::Gate) -> Arc<AppLogs> {
        AppLogs::with_limits(data, vault, gate, Limits::default())
    }

    pub fn with_limits(data: &Path, vault: Arc<Vault>, gate: gate::Gate, limits: Limits) -> Arc<AppLogs> {
        Arc::new(AppLogs {
            dir: data.join(DIR),
            vault,
            gate,
            limits,
            locks: KeyLocks::new(),
            cars: Mutex::new(Lru::new(CACHED)),
            busy: Mutex::new(std::collections::HashSet::new()),
            owner: RwLock::new(None),
        })
    }

    /// The server's cars, from now on.
    pub fn set_cars(&self, cars: Arc<dyn Cars>) {
        *self.owner.write().unwrap_or_else(PoisonError::into_inner) = Some(cars);
    }

    fn owner(&self) -> Option<Arc<dyn Cars>> {
        self.owner.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn folder(&self, key: &str) -> PathBuf {
        self.dir.join(key)
    }

    fn label(key: &str, p: &Part) -> String {
        format!("{DIR}/{key}/{}.{:04}.log", p.day, p.n)
    }

    /// The car key's parts, oldest first.
    fn parts(&self, key: &str) -> io::Result<Vec<Part>> {
        if !crate::ledger::valid_key(key) {
            return Ok(Vec::new());
        }
        let rd = match std::fs::read_dir(self.folder(key)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            r => r?,
        };
        let mut out = Vec::new();
        for f in rd {
            let f = f?;
            let Some((day, n)) = f.file_name().to_str().and_then(part_of) else { continue };
            let bytes = match f.metadata() {
                // (deleted meanwhile)
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                m => m?.len(),
            };
            out.push(Part { day, n, path: f.path(), bytes });
        }
        out.sort_by(|a, b| (a.n, &a.day).cmp(&(b.n, &b.day)));
        Ok(out)
    }

    /// Calls `each` with a part's lines in order. Damaged records are left out (the rest is still shown), a part
    /// deleted meanwhile is empty.
    fn read_part(&self, key: &str, p: &Part, mut each: impl FnMut(Line)) -> io::Result<()> {
        let mut r = match self.vault.records_read(&p.path, &AppLogs::label(key, p)) {
            Ok(r) => r,
            Err(vault::Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(vault::Error::Io(e)) => return Err(e),
            Err(e) => {
                tracing::warn!("an SMO app log's file can't be opened, its lines are left out: {e}");
                return Ok(());
            }
        };
        r.read_lenient(|record| {
            for l in record.unwrap_or_default().split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                if let Ok(l) = serde_json::from_slice(l) {
                    each(l);
                }
            }
            Ok(())
        })
    }

    /// The car's state: the one in memory (taken out), or read from its parts. The caller holds the car's lock.
    fn state(&self, key: &str) -> io::Result<CarState> {
        if let Some(s) = lock(&self.cars).take(key) {
            return Ok(s);
        }
        let mut s = CarState::default();
        for p in self.parts(key)? {
            self.read_part(key, &p, |l| {
                s.add(&l);
            })?;
        }
        Ok(s)
    }

    fn keep(&self, key: &str, s: CarState) {
        lock(&self.cars).put(key.to_string(), s);
    }

    /// The car's newest part and its folder on the disk for certain (a write a crash or a failed sync cut short may
    /// have left lines only the system's memory holds: they read back, and a power cut would still lose them).
    fn sync(&self, key: &str) -> io::Result<()> {
        if let Some(p) = self.parts(key)?.last() {
            vault::disk::sync_file(&p.path)?;
            vault::disk::sync_dir(&self.folder(key))?;
        }
        Ok(())
    }

    /// Stores the lines of a request's `body`, received at `now` (Unix ms), for the car key `key`: on the disk when it
    /// returns. Lines held already are counted and not stored again, ones that can't be read are counted and skipped.
    pub fn store(&self, key: &str, body: &[u8], now: u64) -> Result<Saved, Failed> {
        if !crate::ledger::valid_key(key) {
            return Err(Failed::Io(io::Error::other("not a car key")));
        }
        let held = self.locks.get(key);
        let held = lock(&held);
        let mut state = self.state(key)?;
        if !state.synced {
            self.sync(key)?;
            state.synced = true;
        }
        let mut out = Saved::default();
        let mut records: Vec<Vec<u8>> = Vec::new();
        for raw in body.split(|b| *b == b'\n').map(<[u8]>::trim_ascii).filter(|l| !l.is_empty()) {
            let Some(l) = Line::parse(raw, now) else {
                out.bad += 1;
                continue;
            };
            if !state.add(&l) {
                out.duplicates += 1;
                continue;
            }
            let json = serde_json::to_vec(&l).map_err(io::Error::other)?;
            match records.last_mut() {
                Some(r) if r.len() + json.len() < RECORD => {
                    r.push(b'\n');
                    r.extend_from_slice(&json);
                }
                _ => records.push(json),
            }
            out.saved += 1;
        }
        if out.saved > 0 {
            // (a write that fails: the state, which counts its lines, is let go and read again from the disk)
            if (self.limits.free_space)(&self.dir) < self.limits.min_free {
                return Err(Failed::Full);
            }
            self.append(key, &records, now)?;
        }
        // (the oldest parts over the limits go, and the state with them: what it held of them is no longer there)
        let dropped = out.saved > 0
            && self.prune(key, now).unwrap_or_else(|e| {
                tracing::warn!("an SMO app log's old lines could not be deleted: {e}");
                true
            });
        if !dropped {
            self.keep(key, state);
        }
        drop(held);
        if out.saved > 0
            && let Some(o) = self.owner()
        {
            o.changed(key);
        }
        Ok(out)
    }

    /// Adds the records to the newest part, or a new one.
    fn append(&self, key: &str, records: &[Vec<u8>], now: u64) -> io::Result<()> {
        let dir = self.folder(key);
        vault::disk::make_dirs(&dir)?;
        let day = day_of(now);
        let (mut n, mut fresh) = match self.parts(key)?.last() {
            Some(p) if p.day == day && p.bytes < self.limits.part_bytes => (p.n, false),
            Some(p) => (p.n + 1, true),
            None => (1, true),
        };
        loop {
            let name = format!("{day}.{n:04}.log");
            let p = Part { day: day.clone(), n, path: dir.join(&name), bytes: 0 };
            if fresh {
                new_file(&p.path)?;
            }
            let mut f = match self.vault.records(&p.path, &AppLogs::label(key, &p)) {
                Ok(f) => f,
                // a damaged part is left as it is, the lines go to the next
                Err(e) if !fresh && !matches!(e, vault::Error::Io(_)) => {
                    (n, fresh) = (n + 1, true);
                    continue;
                }
                Err(e) => return Err(io_err(e)),
            };
            let before = std::fs::metadata(&p.path)?.len();
            if let Err(e) = f.append_each(records) {
                // nothing of a write that failed stays: its lines are sent again, and then they must not look held
                drop(f);
                if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&p.path) {
                    let _ = f.set_len(before).and_then(|()| f.sync_all());
                }
                return Err(e);
            }
            if fresh {
                vault::disk::sync_dir(&dir)?;
            }
            return Ok(());
        }
    }

    /// Deletes the car key's oldest parts over the limits; whether any went. The caller holds the car's lock.
    fn prune(&self, key: &str, now: u64) -> io::Result<bool> {
        let mut parts = self.parts(key)?;
        // (a part made while the server's clock was ahead is no newer than the parts after it, nor than today)
        let mut latest = day_of(now);
        for p in parts.iter_mut().rev() {
            if p.day > latest {
                p.day.clone_from(&latest);
            }
            latest.clone_from(&p.day);
        }
        let oldest = day_of(now.saturating_sub(self.limits.keep_days * DAY));
        let mut bytes: u64 = parts.iter().map(|p| p.bytes).sum();
        let mut gone = 0;
        for p in &parts {
            // (the part being written stays, whatever its size)
            let over = bytes > self.limits.max_bytes && gone + 1 < parts.len();
            if p.day >= oldest && !over {
                break;
            }
            vault::disk::remove_file(&p.path)?;
            bytes -= p.bytes;
            gone += 1;
        }
        if gone > 0 {
            vault::disk::sync_dir(&self.folder(key))?;
        }
        if gone > 0 && gone == parts.len() {
            // (an empty folder: nothing is left to keep it for)
            let _ = std::fs::remove_dir(self.folder(key));
        }
        Ok(gone > 0)
    }

    /// Deletes every car's lines past their days; how many cars had some. Called now and then, through the gate.
    pub fn clean(&self, now: u64) -> io::Result<usize> {
        let rd = match std::fs::read_dir(&self.dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            r => r?,
        };
        let mut cars = 0;
        for f in rd.flatten() {
            let Some(key) = f.file_name().to_str().filter(|k| crate::ledger::valid_key(k)).map(str::to_string) else {
                continue;
            };
            let held = self.locks.get(&key);
            let _held = lock(&held);
            match self.prune(&key, now) {
                Ok(false) => {}
                Ok(true) => {
                    lock(&self.cars).remove(&key);
                    cars += 1;
                }
                Err(e) => {
                    lock(&self.cars).remove(&key);
                    tracing::warn!("an SMO app log's old lines could not be deleted: {e}");
                }
            }
        }
        Ok(cars)
    }

    /// Deletes all lines of the car keys; how many there were. Through the gate.
    pub fn remove(&self, keys: &[String]) -> io::Result<u64> {
        let mut lines = 0;
        for key in keys.iter().filter(|k| crate::ledger::valid_key(k)) {
            let held = self.locks.get(key);
            let held = lock(&held);
            let state = self.state(key)?;
            let parts = self.parts(key)?;
            for p in &parts {
                vault::disk::remove_file(&p.path)?;
            }
            if !parts.is_empty() {
                vault::disk::sync_dir(&self.folder(key))?;
                let _ = std::fs::remove_dir(self.folder(key));
            }
            lines += state.lines;
            drop(held);
            if !parts.is_empty()
                && let Some(o) = self.owner()
            {
                o.changed(key);
            }
        }
        Ok(lines)
    }

    /// What the car keys (a car's) have, at `now`.
    pub fn summary(&self, keys: &[String], now: u64) -> io::Result<Summary> {
        let mut out = Summary::default();
        let mut runs: Vec<(u64, u64, Run)> = Vec::new();
        for key in keys {
            let held = self.locks.get(key);
            let _held = lock(&held);
            let s = self.state(key)?;
            out.bytes += self.parts(key)?.iter().map(|p| p.bytes).sum::<u64>();
            out.lines += s.lines;
            if s.last_received > out.last_received_ms {
                (out.last_received_ms, out.build) = (s.last_received, s.build);
            }
            let last_day = now.saturating_sub(DAY) / MINUTE..=now / MINUTE;
            out.errors_24h += s.errors.range(last_day).map(|(_, n)| n).sum::<u64>();
            out.tags.extend(s.tags.iter().cloned());
            runs.extend(s.runs.iter().map(|(run, r)| {
                let words =
                    Run { run: run.clone(), first_ms: r.first_t, last_ms: r.last_t, lines: r.lines, build: r.build };
                (s.last_received.unwrap_or(0), r.at, words)
            }));
            if s.lines > 0 {
                self.keep(key, s);
            }
        }
        out.tags.sort_unstable();
        out.tags.dedup();
        runs.sort_by_key(|r| std::cmp::Reverse((r.0, r.1)));
        runs.truncate(MAX_RUNS);
        out.runs = runs.into_iter().map(|r| r.2).collect();
        Ok(out)
    }

    /// Lines of the car keys (a car's), newest first, at most `limit`, from `after` on.
    pub fn page(&self, keys: &[String], filter: &Filter, after: Option<&Cursor>, limit: usize) -> io::Result<Page> {
        let mut items = Vec::new();
        let (next, newer) = self.walk(keys, filter, after, limit, |s| {
            items.push(s);
            true
        })?;
        Ok(Page { items, next, newer })
    }

    /// Gives `each` the lines of a page ([`AppLogs::page`]) one by one, until it says false: where the next page goes
    /// on, when there is one, and what is hidden before the first line.
    pub fn walk(
        &self,
        keys: &[String],
        filter: &Filter,
        after: Option<&Cursor>,
        limit: usize,
        mut each: impl FnMut(Shown) -> bool,
    ) -> io::Result<(Option<Cursor>, Marks)> {
        let filter = filter.lowered();
        let mut keys: Vec<&String> = keys.iter().filter(|k| crate::ledger::valid_key(k)).collect();
        keys.sort_unstable();
        keys.dedup();
        let mut walks = Vec::new();
        for key in keys {
            walks.push(Walk::start(self, key, after.map(|c| c.get(key)))?);
        }
        // the line shown last waits for what is hidden between it and the next
        let (mut last, mut given, mut newer): (Option<Shown>, usize, Marks) = (None, 0, Marks::default());
        // (a car has one key as a rule; with more, their lines go by when they came)
        let newest = |walks: &[Walk<'_>]| {
            (0..walks.len())
                .filter(|i| walks[*i].head.is_some())
                .max_by_key(|i| walks[*i].head.as_ref().map(|h| h.received))
        };
        while let Some(i) = newest(&walks) {
            let Some((shows, counts)) = walks[i].head.as_ref().map(|l| (filter.shows(l), filter.of_run(l))) else {
                break;
            };
            if shows && given >= limit.max(1) {
                let next = walks.iter().map(|w| (w.key.to_string(), w.position())).collect();
                if let Some(s) = last.take() {
                    each(s);
                }
                return Ok((Some(next), newer));
            }
            let Some((line, older)) = walks[i].step()? else { continue };
            let gap_ms = older.as_ref().and_then(|o| line.t.checked_sub(o.t)).filter(|g| *g > GAP_MS);
            let run_start = older.map_or(line.seq == 1, |o| o.run != line.run);
            if shows {
                given += 1;
                if let Some(s) = last.replace(Shown { line, run_start, gap_ms })
                    && !each(s)
                {
                    return Ok((None, newer));
                }
            } else if counts && let Some(last) = &mut last {
                last.run_start |= run_start;
                last.gap_ms = last.gap_ms.max(gap_ms);
            } else if counts && after.is_none() {
                newer.run_start |= run_start;
                newer.gap_ms = newer.gap_ms.max(gap_ms);
            }
        }
        if let Some(s) = last {
            each(s);
        }
        Ok((None, newer))
    }

    /// Calls `each` with the car keys' lines that `filter` shows, oldest first, until it says false.
    pub fn each(&self, keys: &[String], filter: &Filter, mut each: impl FnMut(&Line) -> bool) -> io::Result<()> {
        let filter = filter.lowered();
        for key in keys {
            for p in self.parts(key)? {
                let mut on = true;
                self.read_part(key, &p, |l| {
                    if on && filter.shows(&l) {
                        on = each(&l);
                    }
                })?;
                if !on {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// An empty file only its owner can read (the sealed file's header is written as it is opened).
fn new_file(path: &Path) -> io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path).map(drop)
}

/// A walk back through a car key's lines, a part in memory at a time.
struct Walk<'a> {
    logs: &'a AppLogs,
    key: &'a str,
    /// The parts older than the one in `lines`, the next one last.
    parts: Vec<Part>,
    /// The part being read and its lines up to the newest not given yet.
    part: Option<Part>,
    lines: Vec<Line>,
    /// The next line to give (the last of `lines`, taken out).
    head: Option<Line>,
}

impl<'a> Walk<'a> {
    /// From the newest line on, or from where a page ended (`Some(None)`: a page ended and knew nothing of this key,
    /// whose lines all came since).
    fn start(logs: &'a AppLogs, key: &'a str, after: Option<Option<&(u32, usize)>>) -> io::Result<Walk<'a>> {
        let mut w = Walk { logs, key, parts: logs.parts(key)?, part: None, lines: Vec::new(), head: None };
        match after {
            None => {}
            Some(None) => w.parts.clear(),
            Some(Some((n, count))) => {
                w.parts.retain(|p| p.n <= *n);
                w.load()?;
                if w.part.as_ref().is_some_and(|p| p.n == *n) {
                    w.lines.truncate(*count);
                }
            }
        }
        w.head = w.pull()?;
        Ok(w)
    }

    /// Reads the next older part; false when there is none.
    fn load(&mut self) -> io::Result<bool> {
        let Some(p) = self.parts.pop() else { return Ok(false) };
        self.lines.clear();
        let lines = &mut self.lines;
        self.logs.read_part(self.key, &p, |l| lines.push(l))?;
        self.part = Some(p);
        Ok(true)
    }

    fn pull(&mut self) -> io::Result<Option<Line>> {
        loop {
            if let Some(l) = self.lines.pop() {
                return Ok(Some(l));
            }
            if !self.load()? {
                return Ok(None);
            }
        }
    }

    /// Gives the head and the line before it, which becomes the head.
    fn step(&mut self) -> io::Result<Option<(Line, Option<Line>)>> {
        let Some(line) = self.head.take() else { return Ok(None) };
        self.head = self.pull()?;
        Ok(Some((line, self.head.clone())))
    }

    /// The cursor whose walk begins with the head again.
    fn position(&self) -> (u32, usize) {
        match (&self.part, &self.head) {
            (Some(p), Some(_)) => (p.n, self.lines.len() + 1),
            // (nothing left of this key: before its first part)
            _ => (0, 0),
        }
    }
}

/// A car's request being answered: it takes one at a time, so a slow one never holds more than one of the threads the
/// uploads write on too.
struct Busy(Arc<AppLogs>, String);

impl Drop for Busy {
    fn drop(&mut self) {
        lock(&self.0.busy).remove(&self.1);
    }
}

/// Whether a request of a valid token is taken: its car's key.
async fn admit(up: &Uploads, token: crate::tokens::Token, conn: Conn) -> Result<(String, Busy), ApiError> {
    up.app_log_request(&token.id)?;
    crate::api::open_for_uploads(up, &token, conn)?;
    let no_car = || ApiError::new(409, "no_car", "This token's car is gone, or it has none yet.");
    let key = token.vehicle_key.ok_or_else(no_car)?;
    if let Some(cars) = up.app_logs.owner() {
        let k = key.clone();
        if !tokio::task::spawn_blocking(move || cars.has_car(&k)).await.map_err(ApiError::server)? {
            return Err(no_car());
        }
    }
    if !lock(&up.app_logs.busy).insert(key.clone()) {
        return Err(
            ApiError::new(429, "slow_down", "Another app log request of this car is being answered.").retry_after(5)
        );
    }
    let busy = Busy(up.app_logs.clone(), key.clone());
    Ok((key, busy))
}

/// `POST /api/can/app-logs`.
pub(crate) async fn receive(State(up): State<Arc<Uploads>>, req: Request) -> Result<Json<serde_json::Value>, ApiError> {
    let conn = crate::api::conn_of(req.extensions().get::<Conn>())?;
    let shown = req.extensions().get::<TokenShown>().cloned();
    // (no contact of the bridge and no request of its uploads: the app's log counts apart)
    let token = match crate::api::given_token(req.headers()) {
        Some(t) => up.tokens.find(&t).await,
        None => None,
    };
    let Some(token) = token else {
        up.live_bad_token(conn.ip).map_err(|e| e.retry_after(60))?;
        return Err(ApiError::new(401, "bad_token", "No token, or not one in use: ask the owner for a new one."));
    };
    if let Some(TokenShown(shown)) = shown {
        shown();
    }
    let too_large = || ApiError::new(413, "too_large", format!("Send at most {MAX_BODY} bytes at a time."));
    let declared = crate::api::header_u64(req.headers(), "content-length");
    let body = req.into_body();
    let admitted = match admit(&up, token, conn).await {
        Ok(_) if declared.is_some_and(|n| n > MAX_BODY as u64) => Err(too_large()),
        r => r,
    };
    let (key, busy) = match admitted {
        Ok(a) => a,
        Err(e) => {
            let _ = tokio::time::timeout(DRAIN, axum::body::to_bytes(body, DRAIN_BYTES)).await;
            return Err(e);
        }
    };
    let logs = up.app_logs.clone();
    let body = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => b,
        // (a body whose length fits and that did not all come was cut on its way)
        Err(_) if declared.is_some() => {
            return Err(ApiError::new(400, "bad_request", "The request was cut short; send it again."));
        }
        Err(_) => return Err(too_large()),
    };
    // the lines are here: only now the gate, as for an upload, in a task that keeps the pass to its end
    let pass = crate::api::enter_gate(&up.gate, up.gate_wait()).await?;
    let saved = tokio::task::spawn_blocking(move || {
        let (_pass, _busy) = (pass, busy);
        logs.store(&key, &body, crate::store::now_ms())
    })
    .await
    .map_err(ApiError::server)?
    .map_err(|e| match e {
        Failed::Full => ApiError::new(
            503,
            "no_space",
            "This server's disk is nearly full: the app's log is not stored until there is room.",
        )
        .retry_after(600),
        Failed::Io(e) => {
            tracing::error!("an SMO app log could not be stored: {e}");
            ApiError::new(503, "not_stored", "The lines could not be stored; send them again later.").retry_after(60)
        }
    })?;
    Ok(Json(serde_json::json!({
        "ok": true, "saved": saved.saved, "duplicates": saved.duplicates, "bad": saved.bad,
    })))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const T0: u64 = 1_797_530_400_000;
    const KEY: &str = "abcdef123456";
    const RUN: &str = "9f2c4e10a7b3d852";
    const RUN2: &str = "0123456789abcdef";

    fn open(dir: &Path, limits: Limits) -> Arc<AppLogs> {
        let data = dir.join("data");
        let keys = dir.join("keys");
        std::fs::create_dir_all(&data).unwrap();
        let v = match Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS) {
            Ok((v, _)) => v,
            Err(_) => Vault::open(&data, &keys).unwrap(),
        };
        AppLogs::with_limits(&data, Arc::new(v), gate::Gate::memory(), limits)
    }

    fn roomy() -> Limits {
        Limits { free_space: |_| u64::MAX, ..Limits::default() }
    }

    fn line(run: &str, seq: u64, t: u64, level: &str, tag: &str, msg: &str) -> String {
        serde_json::json!({ "run": run, "seq": seq, "t": t, "level": level, "tag": tag, "msg": msg, "build": 180 })
            .to_string()
    }

    fn keys() -> Vec<String> {
        vec![KEY.to_string()]
    }

    fn seqs(v: &[Shown]) -> Vec<u64> {
        v.iter().map(|s| s.line.seq).collect()
    }

    #[test]
    fn days_and_part_names() {
        assert_eq!(day_of(0), "1970-01-01");
        assert_eq!(day_of(951_782_400_000), "2000-02-29");
        assert_eq!(day_of(1_798_761_599_999), "2026-12-31");
        assert_eq!(day_of(1_798_761_600_000), "2027-01-01");
        assert_eq!(part_of("2026-12-31.0002.log"), Some(("2026-12-31".into(), 2)));
        for no in ["2026-12-31.log", "2026-12-31.2.log", "2026_12_31.0002.log", "x.0001.log", "2026-12-31.0001.tmp"] {
            assert_eq!(part_of(no), None, "{no}");
        }
    }

    #[test]
    fn a_runs_numbers_are_held_as_ranges() {
        let mut r = RunState::default();
        for s in [5, 3, 4, 1, 9] {
            assert!(r.add(s));
        }
        let held = |r: &RunState| r.held.iter().map(|(a, b)| (*a, *b)).collect::<Vec<_>>();
        assert_eq!(held(&r), [(1, 1), (3, 5), (9, 9)]);
        for s in [1, 3, 4, 5, 9] {
            assert!(!r.add(s), "{s}");
        }
        assert!(r.add(2) && r.add(10) && r.add(8));
        assert_eq!(held(&r), [(1, 5), (8, 10)]);
        assert!(r.add(7) && r.add(6));
        assert_eq!(held(&r), [(1, 10)]);
    }

    #[test]
    fn what_is_held_of_a_car_stays_bounded() {
        let l = |run: String, seq| Line {
            run,
            seq,
            t: T0,
            received: T0,
            level: Level::Info,
            tag: "app".into(),
            msg: String::new(),
            build: None,
            data: None,
        };
        // one run with a hole after every number, sent backwards
        let mut s = CarState::default();
        for i in (1..=60_000u64).rev() {
            assert!(s.add(&l(RUN.into(), 2 * i)));
        }
        assert!(s.held <= MAX_HELD && s.runs[RUN].held.len() <= MAX_HELD, "{}", s.held);
        assert_eq!(s.lines, 60_000);
        // a new run for every line: the newest are the ones kept
        let mut s = CarState::default();
        for i in 1..=60_000u64 {
            assert!(s.add(&l(format!("{i:016x}"), 1)));
        }
        assert!(s.runs.len() <= MAX_HELD, "{}", s.runs.len());
        assert!(!s.add(&l(format!("{:016x}", 60_000), 1)), "the newest is known");
    }

    #[test]
    fn what_a_line_may_be() {
        let ok = |s: &str| Line::parse(s.as_bytes(), 7);
        let l =
            ok(r#"{"run":"9F2C4E10A7B3D852","seq":1,"t":5,"level":"warn","tag":"New-Thing","msg":"a\nb","extra":[1]}"#);
        let l = l.unwrap();
        assert_eq!((l.run.as_str(), l.tag.as_str(), l.msg.as_str(), l.received), (RUN, "new-thing", "a\nb", 7));
        assert_eq!((l.build, l.data), (None, None));
        for no in [
            "",
            "[]",
            "nope",
            r#"{"run":"9f2c","seq":1,"t":5,"level":"warn","tag":"a","msg":""}"#,
            r#"{"run":"9f2c4e10a7b3d85z","seq":1,"t":5,"level":"warn","tag":"a","msg":""}"#,
            r#"{"run":"9f2c4e10a7b3d852","seq":0,"t":5,"level":"warn","tag":"a","msg":""}"#,
            r#"{"run":"9f2c4e10a7b3d852","seq":1.5,"t":5,"level":"warn","tag":"a","msg":""}"#,
            r#"{"run":"9f2c4e10a7b3d852","seq":1,"t":-5,"level":"warn","tag":"a","msg":""}"#,
            r#"{"run":"9f2c4e10a7b3d852","seq":1,"t":5,"level":"loud","tag":"a","msg":""}"#,
            r#"{"run":"9f2c4e10a7b3d852","seq":1,"t":5,"level":"warn","tag":"","msg":""}"#,
            r#"{"run":"9f2c4e10a7b3d852","seq":1,"t":5,"level":"warn","tag":"a"}"#,
        ] {
            assert!(ok(no).is_none(), "{no}");
        }
        // too long: cut, and still kept; the longest line fits a sealed record
        let msg = "\u{1}".repeat(9000);
        let data = serde_json::json!({ "x": "y".repeat(MAX_DATA) });
        let big = serde_json::json!({ "run": RUN, "seq": 1, "t": 1, "level": "error", "tag": "t".repeat(99), "msg": msg, "data": data });
        let l = ok(&big.to_string()).unwrap();
        assert_eq!((l.msg.chars().count(), l.tag.len()), (MAX_MSG, MAX_TAG));
        assert_eq!(l.data.as_ref().unwrap()["tooLarge"], MAX_DATA + 8);
        let full = serde_json::json!({ "x": "y".repeat(MAX_DATA - 8) });
        let l = Line { data: full.as_object().cloned(), ..l };
        assert!(serde_json::to_vec(&l).unwrap().len() < RECORD);
    }

    #[test]
    fn sent_again_they_are_duplicates_after_a_restart_too() {
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path(), roomy());
        let body = format!(
            "{}\nnot json\n\n{}\r\n{}\n",
            line(RUN, 1, T0, "info", "app", "started"),
            line(RUN, 2, T0 + 1000, "error", "can", "no CAN frames for 60 s"),
            line(RUN, 2, T0 + 1000, "error", "can", "no CAN frames for 60 s"),
        );
        assert_eq!(a.store(KEY, body.as_bytes(), T0 + 5000).unwrap(), Saved { saved: 2, duplicates: 1, bad: 1 });
        assert_eq!(a.store(KEY, body.as_bytes(), T0 + 6000).unwrap(), Saved { saved: 0, duplicates: 3, bad: 1 });
        drop(a);
        let a = open(dir.path(), roomy());
        assert_eq!(a.store(KEY, body.as_bytes(), T0 + 7000).unwrap(), Saved { saved: 0, duplicates: 3, bad: 1 });
        let s = a.summary(&keys(), T0 + 8000).unwrap();
        assert_eq!((s.lines, s.errors_24h, s.build, s.last_received_ms), (2, 1, Some(180), Some(T0 + 5000)));
        assert_eq!(s.tags, ["app", "can"]);
        assert_eq!(a.summary(&keys(), T0 + 3 * DAY).unwrap().errors_24h, 0);
        // another car's key has none of it, and nothing is in the clear
        assert_eq!(a.summary(&["other".to_string()], T0).unwrap().lines, 0);
        let folder = dir.path().join("data/app-logs").join(KEY);
        for f in std::fs::read_dir(&folder).unwrap() {
            let f = f.unwrap();
            let raw = std::fs::read(f.path()).unwrap();
            assert!(!raw.windows(6).any(|w| w == b"frames"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            }
        }
    }

    #[test]
    fn pages_go_newest_first_with_starts_and_silences_whatever_the_filter_hides() {
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path(), Limits { part_bytes: 400, ..roomy() });
        let min = 60_000;
        let body = [
            line(RUN, 1, T0, "info", "app", "started"),
            line(RUN, 2, T0 + min, "error", "can", "First error"),
            line(RUN, 3, T0 + 2 * min, "info", "can", "ok"),
            // a freeze of 13 hours, then a new start
            line(RUN2, 1, T0 + 782 * min, "info", "app", "started"),
            line(RUN2, 2, T0 + 783 * min, "error", "net", "second ERROR"),
        ];
        for (i, l) in body.iter().enumerate() {
            a.store(KEY, l.as_bytes(), T0 + 800 * min + i as u64).unwrap();
        }
        assert!(a.parts(KEY).unwrap().len() > 1, "in several parts");
        let all = Filter::default();
        let Page { items: p, next, newer } = a.page(&keys(), &all, None, 50).unwrap();
        assert!(next.is_none() && newer == Marks::default());
        assert_eq!(seqs(&p), [2, 1, 3, 2, 1]);
        let marks: Vec<_> = p.iter().map(|s| (s.run_start, s.gap_ms)).collect();
        assert_eq!(marks, [(false, None), (true, Some(780 * min)), (false, None), (false, None), (true, None)]);
        // page by page, the same
        let (mut got, mut after) = (Vec::new(), None);
        loop {
            let p = a.page(&keys(), &all, after.as_ref(), 2).unwrap();
            got.extend(seqs(&p.items));
            match p.next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        assert_eq!(got, [2, 1, 3, 2, 1]);
        // a filter: the hidden lines' start and silence are on the line after them
        let errors = Filter { levels: vec![Level::Error], ..Filter::default() };
        let p = a.page(&keys(), &errors, None, 50).unwrap();
        let marks: Vec<_> = p.items.iter().map(|s| (s.line.msg.as_str(), s.run_start, s.gap_ms)).collect();
        assert_eq!(marks, [("second ERROR", true, Some(780 * min)), ("First error", true, None)]);
        // (the first page ends at the limit and still knows what lies before its last line)
        let p = a.page(&keys(), &errors, None, 1).unwrap();
        assert_eq!((p.items[0].gap_ms, p.next.is_some()), (Some(780 * min), true));
        // a freeze newer than the newest line shown is told of beside them
        let warm = Filter { text: Some("ok".into()), ..Filter::default() };
        let p = a.page(&keys(), &warm, None, 50).unwrap();
        assert_eq!((seqs(&p.items), p.newer), (vec![3], Marks { run_start: true, gap_ms: Some(780 * min) }));
        let one = |f: Filter| a.page(&keys(), &f, None, 50).unwrap().items.len();
        assert_eq!(one(Filter { text: Some("eRRor".into()), ..Filter::default() }), 2);
        assert_eq!(one(Filter { tags: vec!["net".into(), "app".into()], ..Filter::default() }), 3);
        assert_eq!(one(Filter { run: Some(RUN.into()), ..Filter::default() }), 3);
        let mut down = Vec::new();
        a.each(&keys(), &all, |l| {
            down.push((l.run.clone(), l.seq));
            down.len() < 4
        })
        .unwrap();
        assert_eq!(down.iter().map(|d| d.1).collect::<Vec<_>>(), [1, 2, 3, 1], "oldest first, until told to stop");
        assert_eq!(a.summary(&keys(), T0).unwrap().runs.iter().map(|r| &r.run).collect::<Vec<_>>(), [RUN2, RUN]);
    }

    #[test]
    fn the_oldest_go_first_by_size_and_by_age() {
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path(), Limits { part_bytes: 1000, max_bytes: 6000, ..roomy() });
        for s in 1..=60 {
            a.store(KEY, line(RUN, s, T0 + s, "info", "app", &"x".repeat(100)).as_bytes(), T0 + s).unwrap();
        }
        let s = a.summary(&keys(), T0).unwrap();
        assert!(s.bytes <= 6000, "{}", s.bytes);
        let got = seqs(&a.page(&keys(), &Filter::default(), None, 500).unwrap().items);
        assert!(got.len() > 5 && got.len() < 60, "{got:?}");
        assert_eq!(got, (61 - got.len() as u64..=60).rev().collect::<Vec<_>>(), "the newest, with no hole");
        assert_eq!(s.lines as usize, got.len(), "what was deleted is not counted");
        // by age: a day at a time, 30 days later
        a.store(KEY, line(RUN, 61, T0, "info", "app", "later").as_bytes(), T0 + 2 * DAY).unwrap();
        assert_eq!(a.clean(T0 + 30 * DAY).unwrap(), 0);
        assert_eq!(a.clean(T0 + 31 * DAY).unwrap(), 1);
        assert_eq!(seqs(&a.page(&keys(), &Filter::default(), None, 500).unwrap().items), [61]);
        assert_eq!(a.clean(T0 + 33 * DAY).unwrap(), 1);
        assert!(!dir.path().join("data/app-logs").join(KEY).exists());
        assert_eq!(a.summary(&keys(), T0).unwrap().lines, 0);
    }

    #[test]
    fn a_server_clock_ahead_for_a_while_keeps_the_order_and_the_age() {
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path(), roomy());
        let put = |seq, at| a.store(KEY, line(RUN, seq, T0, "error", "app", "x").as_bytes(), at).unwrap();
        put(1, T0);
        put(2, T0 + 20 * DAY);
        put(3, T0 + 1000);
        put(4, T0 + 5 * DAY);
        let all = || seqs(&a.page(&keys(), &Filter::default(), None, 50).unwrap().items);
        assert_eq!(all(), [4, 3, 2, 1]);
        let errors = a.summary(&keys(), T0 + 5 * DAY + 2000).unwrap().errors_24h;
        assert_eq!(errors, 1, "the day ahead is no part of the last one");
        assert_eq!(a.clean(T0 + 31 * DAY).unwrap(), 1);
        assert_eq!(all(), [4], "the part of the day ahead went with the ones around it");
    }

    #[test]
    fn a_full_disk_stores_nothing_and_the_lines_can_come_again() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static FREE: AtomicU64 = AtomicU64::new(0);
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path(), Limits { free_space: |_| FREE.load(Ordering::Relaxed), ..Limits::default() });
        let l = line(RUN, 1, T0, "info", "app", "started");
        assert!(matches!(a.store(KEY, l.as_bytes(), T0), Err(Failed::Full)));
        FREE.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(a.store(KEY, l.as_bytes(), T0).unwrap().saved, 1, "not taken for a duplicate");
    }

    #[test]
    fn delete_all_deletes_one_cars_lines_only() {
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path(), roomy());
        let l = line(RUN, 1, T0, "info", "app", "started");
        for k in [KEY, "other"] {
            a.store(k, l.as_bytes(), T0).unwrap();
        }
        assert_eq!(a.remove(&keys()).unwrap(), 1);
        assert_eq!(a.remove(&keys()).unwrap(), 0);
        assert_eq!(a.summary(&keys(), T0).unwrap().lines, 0);
        assert_eq!(a.summary(&["other".to_string()], T0).unwrap().lines, 1);
        // what comes later is stored again
        assert_eq!(a.store(KEY, l.as_bytes(), T0).unwrap().saved, 1);
    }
}
