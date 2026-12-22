//! Sentry Six Manager's CAN export for `/imports`: the `.zip` its `GET /api/can/export/bundle` streams (each log of a
//! car key as the CAN Bridge uploaded and signed it, `<key>/<name>.log.xz`, its sidecar `<key>/<name>.log.xz.json`,
//! with `candump=1` a candump text copy `<key>/<name>.log` beside it, then `ids.csv` and `manifest.json`).
//!
//! Each log goes the way a live upload goes: into the same store ([`ingest::Store::receive`]: its size limits, the
//! car's log count, the free space, the whole file's SHA-256, the sidecar read as JSON), then judged by the same judge
//! ([`ingest::Judge::arrived`]: signature, pairing, chain) and told to the engine, which decodes it as it decodes an
//! uploaded log (its rows are the car's own CAN data, source `can`). Its car is found the way a new key's is today:
//! a key a car has goes to that car, a new one follows [`crate::NewKeys`] (a new car, the only car, or waiting for an
//! admin on Settings → Cars).
//!
//! Before a log is stored it is checked as the judge will check it, against the key its car key is paired with:
//! only a log signed and unchanged since (by the paired key, or the first signed log of a new key) is stored. A log
//! that is unsigned, has no sidecar beside it, was changed, is signed for another car key or by another key is
//! refused and counted with why; it is never stored. A log already here (the same name and SHA-256) is counted, not
//! stored again (one stored but never judged, as a stop between the two leaves it, is judged now); a different file
//! under a name already here is refused. The first signed log of a car key pairs the key, so whoever imports it needs
//! a say over the key's car ([`Pass::may_pair`]); without it the log is refused. A sidecar for a log here without one
//! is checked the same way before it is stored (one signed by another key is refused and counted). Stopping part way
//! loses nothing: a run started again skips what is here and finishes a log left part way from where it stopped.
//! The check counts as the run would: a log twice in the zip once, and the key's chain with the logs here.
//!
//! The zip is read once per pass, as a stream ([`import::zip::ZipStream`]), holding at most one log (up to
//! [`ingest::store::MAX_CHUNK`] in memory, sealed to `spool` beyond) and a few sidecars that came before their logs.

use crate::Engine;
use import::zip::{ZipError, ZipStream};
use ingest::judge::{Judged, Status};
use ingest::store::{MAX_CHUNK, MAX_FILE, MAX_SIDECAR, State};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use trust::{Check, LogName, Verdict};

/// What the report calls this kind of import.
pub const KIND: &str = "sentry_manager_can";
/// Sidecars kept while waiting for their log (a zip made by another tool may put them first).
const MAX_EARLY_SIDECARS: usize = 64;
/// Refused logs listed by name in the report (all are counted).
const MAX_LISTED: usize = 100;
/// Work the engine has waiting before the import waits for it.
const MAX_QUEUED: u64 = 256;
/// How long the wait at the end of a run goes on while none of the logs it stored moves on (the default of
/// [`Pass::settle`]): then the run ends and its report lists the logs still waiting in their cars' lanes.
pub const SETTLE: Duration = Duration::from_secs(60);
/// The longest the wait at the end of a run goes on, however its logs move.
const SETTLE_MAX: Duration = Duration::from_secs(30 * 60);
/// How often the wait at the end looks at the logs the engine has not taken yet. Each look holds the engine's
/// `told` lock (which every live upload takes) while it scans the import's keys' queues: seldom, so a long queue
/// never slows the live uploads; `idle` is far longer, so nothing is missed.
const SETTLE_POLL: Duration = Duration::from_millis(300);
/// The longest a run waits for the engine (more than [`MAX_QUEUED`] waiting) or for the data folder's write gate
/// before it gives up with an error saying so (the default of [`Pass::wait_limit`]).
pub const WAIT_LIMIT: Duration = Duration::from_secs(15 * 60);
/// How long one try at the write gate waits before the stop is looked at again.
const GATE_STEP: Duration = Duration::from_millis(500);

#[derive(Debug, thiserror::Error)]
pub enum CanImportError {
    #[error("{0}")]
    Zip(#[from] ZipError),
    #[error(
        "this zip is not a Sentry Six Manager CAN export: it has no manifest.json naming a car key and no CAN Bridge \
         logs, and no TeslaFi data download (TeslaFi's monthly CSVs) either. In Sentry Six Manager use the CAN export \
         bundle; for a TeslaMate backup, upload the .sql (or .sql.gz, .sql.xz) itself"
    )]
    NotCanExport,
    #[error("storing a log: {0}")]
    Store(String),
    #[error("{0}")]
    Stopped(String),
    /// A wait that went on past [`Pass::wait_limit`] (`engine_busy`, `writes_paused`): the run gave up there; what it
    /// stored stays, and a new import of the same file skips it.
    #[error("{1}")]
    GaveUp(&'static str, String),
    /// A fault in the import itself (it stopped: nothing stored by it is lost).
    #[error("the import stopped on an internal error: {0}")]
    Internal(String),
}

impl From<io::Error> for CanImportError {
    fn from(e: io::Error) -> CanImportError {
        CanImportError::Zip(ZipError::Io(e))
    }
}

/// A failure of a run: `(code, message)` for the job's `error`.
pub fn error_of(e: &CanImportError) -> (&'static str, String) {
    let code = match e {
        CanImportError::Zip(ZipError::Io(_)) => "read_failed",
        CanImportError::Zip(_) => "unreadable",
        CanImportError::NotCanExport => "not_a_can_export",
        CanImportError::Store(_) => "store_failed",
        CanImportError::Stopped(_) => "stopped",
        CanImportError::GaveUp(code, _) => code,
        CanImportError::Internal(_) => "internal_error",
    };
    (code, e.to_string())
}

/// Runs a pass so that a panic in it is an error of the pass ([`CanImportError::Internal`]), not a job left running.
pub fn guarded<T>(f: impl FnOnce() -> Result<T, CanImportError>) -> Result<T, CanImportError> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            let what = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic".into());
            Err(CanImportError::Internal(trust::one_line(&what, 200)))
        }
    }
}

/// Whether a pass may pair a key of this car ([`Pass::may_pair`]).
pub type MayPair = Arc<dyn Fn(model::CarId) -> bool + Send + Sync>;

/// How a pass goes.
pub struct Pass<'a> {
    /// `false`: the check (stores nothing).
    pub store: bool,
    /// Where a log too big for memory waits, sealed, while it is read (removed after).
    pub spool: PathBuf,
    /// The data folder's write gate, held while each log is stored (as an upload holds it).
    pub gate: Option<&'a gate::Gate>,
    pub stop: Arc<AtomicBool>,
    /// How long the wait at the end of a run goes on while none of its logs moves on ([`SETTLE`]).
    pub settle: Duration,
    /// How long a run waits for the engine or the write gate before it gives up ([`WAIT_LIMIT`]).
    pub wait_limit: Duration,
    /// Where the pass says how far it is (a watchdog reads it).
    pub progress: Arc<Progress>,
    /// Asked before a log pairs a car key that has no signing key yet, with the car the key has or would go to: no,
    /// and the log is refused (`needs_every_car_admin`). Not asked for a key that is paired, nor for one that gets a
    /// new car or waits for an admin. `None`: every key may be paired.
    pub may_pair: Option<MayPair>,
}

impl Default for Pass<'_> {
    fn default() -> Self {
        Pass {
            store: false,
            spool: PathBuf::new(),
            gate: None,
            stop: Arc::default(),
            settle: SETTLE,
            wait_limit: WAIT_LIMIT,
            progress: Arc::default(),
            may_pair: None,
        }
    }
}

impl Pass<'_> {
    /// The same pass (its gate, stop, limits, progress and what it may pair).
    fn again(&self) -> Pass<'_> {
        Pass {
            store: self.store,
            spool: self.spool.clone(),
            gate: self.gate,
            stop: self.stop.clone(),
            settle: self.settle,
            wait_limit: self.wait_limit,
            progress: self.progress.clone(),
            may_pair: self.may_pair.clone(),
        }
    }
}

/// What a pass is doing now ([`Progress::phase`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    /// Not begun yet.
    #[default]
    Starting,
    /// Reading the zip: checking each log, and in a run storing and judging it.
    Storing,
    /// Waiting for the engine to work through some of what it has waiting before storing the next log.
    WaitingForEngine,
    /// Waiting for the data folder's write gate (a pause: compaction, a backup).
    WaitingForGate,
    /// A run's wait at the end for the engine to take the logs it stored.
    Settling,
    Ended,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Starting => "starting",
            Phase::Storing => "storing",
            Phase::WaitingForEngine => "waiting_for_engine",
            Phase::WaitingForGate => "waiting_for_gate",
            Phase::Settling => "settling",
            Phase::Ended => "ended",
        }
    }
}

/// How far a pass is: its phase, a count that grows whenever it moves on (an entry read, a log stored, a log of
/// its taken by the engine), the logs it stored and, while it settles, those of them the engine has not taken yet.
#[derive(Debug, Default)]
pub struct Progress {
    moves: std::sync::atomic::AtomicU64,
    stored: std::sync::atomic::AtomicU64,
    pending: std::sync::atomic::AtomicU64,
    phase: std::sync::Mutex<Phase>,
}

impl Progress {
    /// Grows whenever the pass moves on: unchanged for long, the pass is stuck.
    pub fn moves(&self) -> u64 {
        self.moves.load(Ordering::Relaxed)
    }

    pub fn phase(&self) -> Phase {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Logs this run stored and told the engine of.
    pub fn stored(&self) -> u64 {
        self.stored.load(Ordering::Relaxed)
    }

    /// While settling: the logs it stored that the engine has not taken yet.
    pub fn pending(&self) -> u64 {
        self.pending.load(Ordering::Relaxed)
    }

    fn moved(&self) {
        self.moves.fetch_add(1, Ordering::Relaxed);
    }

    fn set(&self, p: Phase) {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = p;
    }
}

/// Sets a phase for as long as it is held, then the one before.
struct InPhase<'a>(&'a Progress, Phase);

impl<'a> InPhase<'a> {
    fn new(p: &'a Progress, now: Phase) -> InPhase<'a> {
        let was = p.phase();
        p.set(now);
        InPhase(p, was)
    }
}

impl Drop for InPhase<'_> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

#[derive(Default)]
struct KeyTally {
    logs: u64,
    imported: u64,
    already: u64,
    refused: u64,
    first_ms: Option<i64>,
    last_ms: Option<i64>,
    /// Signing keys of its logs whose signature checks out but that are not the paired key.
    other_keys: BTreeSet<String>,
    /// The zip's signed logs by the paired key (for the check's chain).
    links: Vec<trust::Entry>,
}

#[derive(Default)]
struct Tally {
    entries: u64,
    logs: u64,
    imported: u64,
    already: u64,
    sidecars_added: u64,
    refused: BTreeMap<&'static str, u64>,
    refused_list: Vec<Value>,
    candump_text: u64,
    other_files: u64,
    lone_sidecars: u64,
    ids_csv: bool,
    manifest: Option<Value>,
    log_bytes: u64,
    keys: BTreeMap<String, KeyTally>,
    /// The key each car key is paired with (as stored, or as this run pairs it).
    pins: HashMap<String, Option<String>>,
    warnings: Vec<String>,
    /// The logs this run told the engine of, per car key (what its wait at the end waits for).
    told: BTreeMap<String, Vec<String>>,
    /// Of those, the ones the engine had not taken yet when the wait at the end ended, per car key.
    pending: BTreeMap<String, u64>,
}

impl Tally {
    fn refuse(&mut self, key: &str, name: &str, code: &'static str, why: String) {
        *self.refused.entry(code).or_default() += 1;
        if let Some(k) = self.keys.get_mut(key) {
            k.refused += 1;
        }
        if self.refused_list.len() < MAX_LISTED {
            self.refused_list.push(json!({ "name": name, "reason": code, "message": why }));
        }
    }

    fn warn(&mut self, w: String) {
        if self.warnings.len() < 50 && !self.warnings.contains(&w) {
            self.warnings.push(w);
        }
    }
}

/// A log read from the zip: its digest, and its bytes when the pass stores.
struct Log {
    name: String,
    sha: String,
    len: u64,
    too_large: bool,
    body: Spool,
}

/// A log's bytes while it is read: in memory up to a chunk, sealed to a file beyond.
struct Spool {
    keep: bool,
    mem: Vec<u8>,
    file: Option<vault::Records>,
    path: PathBuf,
}

impl Spool {
    fn push(&mut self, e: &Engine, b: &[u8]) -> Result<(), CanImportError> {
        if !self.keep {
            return Ok(());
        }
        if self.file.is_none() && self.mem.len() + b.len() <= MAX_CHUNK as usize {
            self.mem.extend_from_slice(b);
            return Ok(());
        }
        if self.file.is_none() {
            let _ = std::fs::remove_file(&self.path);
            if let Some(d) = self.path.parent() {
                std::fs::create_dir_all(d)?;
            }
            let mut r = e
                .store()
                .vault()
                .records(&self.path, &spool_label(&self.path))
                .map_err(|x| CanImportError::Store(format!("the spool: {x}")))?;
            r.append(&self.mem)?;
            self.mem = Vec::new();
            self.file = Some(r);
        }
        if let Some(r) = &mut self.file {
            r.append(b)?;
        }
        Ok(())
    }

    fn clear(&mut self) {
        self.mem = Vec::new();
        if self.file.take().is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn spool_label(p: &std::path::Path) -> String {
    format!("import-spool/{}", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
}

fn rt(e: &Engine) -> Result<tokio::runtime::Handle, CanImportError> {
    e.handle().map_err(|x| CanImportError::Store(x.to_string()))
}

/// What a zip entry is, by its name.
enum Kind<'a> {
    Log(LogName<'a>),
    Sidecar,
    CandumpText,
    IdsCsv,
    Manifest,
    Folder,
    Other,
}

fn kind_of(path: &str) -> Kind<'_> {
    if path.ends_with('/') {
        return Kind::Folder;
    }
    let base = path.rsplit('/').next().unwrap_or(path);
    match base {
        "manifest.json" => return Kind::Manifest,
        "ids.csv" => return Kind::IdsCsv,
        _ => {}
    }
    match LogName::parse(base) {
        Some(n) if n.sidecar => Kind::Sidecar,
        Some(n) => Kind::Log(n),
        None => match base.strip_suffix(".log") {
            Some(b) if LogName::parse(&format!("{b}.log.xz")).is_some() => Kind::CandumpText,
            _ => Kind::Other,
        },
    }
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

struct Walk<'a, 'p, R> {
    e: &'a Engine,
    pass: &'a Pass<'p>,
    zip: ZipStream<R>,
    t: Tally,
    pending: Option<Log>,
    early: VecDeque<(String, Vec<u8>)>,
    spool_n: u64,
    /// The check: the logs it would store (name, SHA-256), so a log twice in the zip counts as the run counts it.
    would_store: HashMap<String, String>,
    /// The check: the logs here already whose sidecar it would add.
    would_add_sidecar: HashSet<String>,
}

/// Reads one pass of a zip.
fn walk<R: Read>(e: &Engine, r: R, pass: &Pass<'_>) -> Result<Tally, CanImportError> {
    let mut w = Walk {
        e,
        pass,
        zip: ZipStream::new(r),
        t: Tally::default(),
        pending: None,
        early: VecDeque::new(),
        spool_n: 0,
        would_store: HashMap::new(),
        would_add_sidecar: HashSet::new(),
    };
    let r = w.run();
    if let Some(mut p) = w.pending.take() {
        p.body.clear();
    }
    r?;
    if w.t.manifest.is_none() && w.t.logs == 0 {
        return Err(CanImportError::NotCanExport);
    }
    Ok(w.t)
}

impl<R: Read> Walk<'_, '_, R> {
    fn stopped(&self) -> Result<(), CanImportError> {
        if self.pass.stop.load(Ordering::Relaxed) {
            return Err(CanImportError::Stopped("the import was stopped".into()));
        }
        Ok(())
    }

    fn run(&mut self) -> Result<(), CanImportError> {
        while let Some(info) = self.zip.next_entry()? {
            self.stopped()?;
            self.pass.progress.moved();
            self.t.entries += 1;
            let path = info.name.clone();
            match kind_of(&path) {
                Kind::Log(n) => {
                    let key = n.vehicle_key.to_string();
                    self.flush()?;
                    self.read_log(&key, base(&path).to_string(), n.started_ms)?;
                    let name = self.pending.as_ref().map(|p| p.name.clone()).unwrap_or_default();
                    if let Some(i) = self.early.iter().position(|(s, _)| *s == format!("{name}.json")) {
                        let side = self.early.remove(i).map(|x| x.1).unwrap_or_default();
                        self.pair(Some(side))?;
                    }
                }
                Kind::Sidecar => {
                    let side_name = base(&path).to_string();
                    let side = self.read_small(MAX_SIDECAR)?;
                    let for_pending = self.pending.as_ref().is_some_and(|p| format!("{}.json", p.name) == side_name);
                    match side {
                        Some(b) if for_pending => self.pair(Some(b))?,
                        None if for_pending => {
                            let p = self.pending.take();
                            if let Some(mut p) = p {
                                p.body.clear();
                                let key = key_of(&p.name);
                                self.t.refuse(&key, &p.name, "bad_sidecar", "its sidecar is over 1 MB".into());
                            }
                        }
                        Some(b) => {
                            if self.early.len() >= MAX_EARLY_SIDECARS {
                                self.early.pop_front();
                                self.t.lone_sidecars += 1;
                            }
                            self.early.push_back((side_name, b));
                        }
                        None => self.t.lone_sidecars += 1,
                    }
                }
                Kind::CandumpText => self.t.candump_text += 1,
                Kind::IdsCsv => self.t.ids_csv = true,
                Kind::Manifest => {
                    let b = self.read_small(16 << 20)?;
                    self.manifest(b);
                }
                Kind::Folder => {}
                Kind::Other => self.t.other_files += 1,
            }
        }
        self.flush()?;
        self.t.lone_sidecars += self.early.len() as u64;
        self.early.clear();
        Ok(())
    }

    /// A log whose sidecar never came next to it: refused (unsigned as far as anyone can tell).
    fn flush(&mut self) -> Result<(), CanImportError> {
        if self.pending.is_some() {
            self.pair(None)?;
        }
        Ok(())
    }

    /// An entry's bytes, when at most `max`.
    fn read_small(&mut self, max: u64) -> Result<Option<Vec<u8>>, CanImportError> {
        let mut v = Vec::new();
        let mut b = [0u8; 64 * 1024];
        loop {
            let n = self.zip.read_entry(&mut b)?;
            if n == 0 {
                return Ok(Some(v));
            }
            if (v.len() + n) as u64 > max {
                while self.zip.read_entry(&mut b)? > 0 {}
                return Ok(None);
            }
            v.extend_from_slice(&b[..n]);
        }
    }

    fn read_log(&mut self, key: &str, name: String, started_ms: i64) -> Result<(), CanImportError> {
        self.t.logs += 1;
        let k = self.t.keys.entry(key.to_string()).or_default();
        k.logs += 1;
        k.first_ms = Some(k.first_ms.map_or(started_ms, |f| f.min(started_ms)));
        k.last_ms = Some(k.last_ms.map_or(started_ms, |l| l.max(started_ms)));
        self.spool_n += 1;
        let mut body = Spool {
            keep: self.pass.store,
            mem: Vec::new(),
            file: None,
            path: self.pass.spool.join(format!("log-{}", self.spool_n % 2)),
        };
        let mut h = Sha256::new();
        let mut len = 0u64;
        let mut too_large = false;
        let mut b = vec![0u8; 256 * 1024];
        loop {
            let n = self.zip.read_entry(&mut b)?;
            if n == 0 {
                break;
            }
            len += n as u64;
            if len > MAX_FILE {
                // refused whatever it holds: not read on (moving to the next entry skips the rest)
                body.clear();
                body.keep = false;
                too_large = true;
                break;
            }
            h.update(&b[..n]);
            body.push(self.e, &b[..n])?;
        }
        self.t.log_bytes += len;
        self.pending = Some(Log { name, sha: hex::encode(h.finalize()), len, too_large, body });
        Ok(())
    }

    fn manifest(&mut self, b: Option<Vec<u8>>) {
        let v = b.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let Some(v) = v.filter(|v| v.get("vehicleKey").and_then(Value::as_str).is_some() && v["logs"].is_array())
        else {
            self.t.warn("manifest.json is not the one Sentry Six Manager writes (no vehicleKey and logs)".into());
            return;
        };
        let listed = v["logs"].as_array().map_or(0, Vec::len);
        self.t.manifest = Some(json!({
            "vehicle_key": v["vehicleKey"],
            "from": v.get("from").cloned().unwrap_or(Value::Null),
            "to": v.get("to").cloned().unwrap_or(Value::Null),
            "made_at": v.get("madeAt").cloned().unwrap_or(Value::Null),
            "logs": listed,
        }));
    }

    /// The pin of a car key: as stored, or as this pass has paired it.
    fn pin_of(&mut self, key: &str) -> Result<Option<String>, CanImportError> {
        if let Some(p) = self.t.pins.get(key) {
            return Ok(p.clone());
        }
        let s = self.e.judge().summary_here(key);
        let p = s.and_then(|s| s.pin).map(|p| p.fingerprint);
        self.t.pins.insert(key.to_string(), p.clone());
        Ok(p)
    }

    /// Whether this pass may pair a car key that has no signing key yet ([`Pass::may_pair`]): asked of the car the key
    /// has, else of the one it would go to at its first log.
    fn may_pair(&self, key: &str) -> Result<bool, CanImportError> {
        let Some(may) = &self.pass.may_pair else { return Ok(true) };
        let failed = |x: crate::Error| CanImportError::Store(x.to_string());
        let mut car = self.e.db().car_for_key(key).map_err(|x| CanImportError::Store(x.to_string()))?;
        if car.is_none() {
            car = self.e.token_car(key).map_err(failed)?;
        }
        if car.is_none() {
            let waiting = crate::records::waiting_keys(self.e.db()).map_err(failed)?;
            car = new_key_goes(self.e, key, &waiting).1;
        }
        let Some(c) = car else { return Ok(true) };
        Ok(may(c))
    }

    /// The pending log with its sidecar (or none): checked, then stored and judged, or refused.
    fn pair(&mut self, side: Option<Vec<u8>>) -> Result<(), CanImportError> {
        let Some(mut log) = self.pending.take() else { return Ok(()) };
        let r = self.pair_in(&mut log, side);
        log.body.clear();
        r
    }

    fn pair_in(&mut self, log: &mut Log, side: Option<Vec<u8>>) -> Result<(), CanImportError> {
        let (e, name) = (self.e, log.name.clone());
        let key = key_of(&name);
        let side_name = format!("{name}.json");
        if log.too_large {
            self.t.refuse(&key, &name, "too_large", format!("a log can be at most {MAX_FILE} bytes"));
            return Ok(());
        }
        // already here (or, in the check, stored by this pass already): the same file is counted, a different one
        // refused
        let had = e.store().state_of_here(&name).map_err(|x| CanImportError::Store(x.message))?;
        let would = if self.pass.store { None } else { self.would_store.get(&name).cloned() };
        let here = match &would {
            Some(sha) => Some(*sha == log.sha),
            None if had.state == State::Complete => Some(
                // (a log trimmed since it came is the same one)
                e.store().same_as_uploaded(&name, log.len, &log.sha).map_err(|x| CanImportError::Store(x.message))?,
            ),
            None => None,
        };
        if let Some(same) = here {
            if !same {
                self.t.refuse(
                    &key,
                    &name,
                    "different_file_here",
                    "a different log with this name is already here".into(),
                );
                return Ok(());
            }
            // its sidecar never came by upload: it comes now, checked as any log's is, and the log is judged again
            // with it
            let side_here = would.is_some()
                || e.store().exists(&side_name)
                || (!self.pass.store && self.would_add_sidecar.contains(&name));
            if let Some(b) = side.filter(|_| !side_here) {
                match self.verify(&key, &name, log, &b)? {
                    Ok(link) => {
                        self.count_already(&key);
                        self.t.sidecars_added += 1;
                        if self.pass.store {
                            let _pass = self.enter()?;
                            self.store_sidecar_and_judge(&key, &name, b)?;
                        } else {
                            self.would_add_sidecar.insert(name.clone());
                            if let Some(k) = self.t.keys.get_mut(&key) {
                                k.links.push(trust::Entry { link, failed: None });
                            }
                        }
                    }
                    Err((code, why)) => self.t.refuse(
                        &key,
                        &name,
                        code,
                        format!("{why} (the log is here already without a sidecar: it stays so)"),
                    ),
                }
                return Ok(());
            }
            // stored but never judged (a run or an upload cut off between the two): judged now
            if self.pass.store && self.unjudged(&key, &name, &log.sha)? {
                self.wait_for_engine()?;
                let _pass = self.enter()?;
                self.judge(&key, &name)?;
            }
            self.count_already(&key);
            return Ok(());
        }
        // an upload of it stopped part way: the import goes on from there (unless it is another file's upload)
        let mut resume = 0;
        if had.state == State::Partial {
            if had.length != Some(log.len) {
                self.t.refuse(&key, &name, "being_uploaded", BEING_UPLOADED.into());
                return Ok(());
            }
            resume = had.received;
        }
        let Some(side_bytes) = side else {
            self.t.refuse(&key, &name, "no_sidecar", "no sidecar beside it in the zip: it is not signed".into());
            return Ok(());
        };
        let link = match self.verify(&key, &name, log, &side_bytes)? {
            Ok(link) => link,
            Err((code, why)) => {
                self.t.refuse(&key, &name, code, why);
                return Ok(());
            }
        };
        if !self.pass.store {
            self.would_store.insert(name.clone(), log.sha.clone());
            self.t.imported += 1;
            if let Some(k) = self.t.keys.get_mut(&key) {
                k.imported += 1;
                k.links.push(trust::Entry { link, failed: None });
            }
            return Ok(());
        }
        // stored as an upload is: through the gate, the log in chunks, then its sidecar, then judged
        self.wait_for_engine()?;
        let _pass = self.enter()?;
        let mut stored = self.receive(log, resume)?;
        if resume > 0 && matches!(&stored, Err((c, _)) if *c == "sha256_mismatch") {
            // what had arrived was not this file's start: the store dropped it, so the whole file goes again
            stored = self.receive(log, 0)?;
        }
        match stored {
            Ok(()) => {}
            Err(("busy" | "offset_mismatch" | "length_changed", _)) => {
                // an upload of it is under way after all
                self.t.refuse(&key, &name, "being_uploaded", BEING_UPLOADED.into());
                return Ok(());
            }
            Err((code, why)) => {
                self.t.refuse(&key, &name, code, why);
                return Ok(());
            }
        }
        if let Some(rec) = self.store_sidecar_and_judge(&key, &name, side_bytes)?
            && rec.status != Status::Verified
        {
            self.t.warn(format!("{name} was judged {:?} once stored", rec.status));
        }
        self.t.imported += 1;
        if let Some(k) = self.t.keys.get_mut(&key) {
            k.imported += 1;
        }
        Ok(())
    }

    /// Whether a log here already (its SHA-256 `sha`) has no verdict, or one that is not of it and its sidecar as
    /// they are stored.
    fn unjudged(&self, key: &str, name: &str, sha: &str) -> Result<bool, CanImportError> {
        let (e, side_name) = (self.e, format!("{name}.json"));
        let Some(rec) = e.judge().record_here(key, name) else { return Ok(true) };
        if !rec.judged_with(false, sha) {
            return Ok(true);
        }
        if !e.store().exists(&side_name) {
            return Ok(false);
        }
        let (side_sha, _) = e.store().hash_here(&side_name).map_err(|x| CanImportError::Store(x.message))?;
        Ok(!rec.judged_with(true, &side_sha))
    }

    fn count_already(&mut self, key: &str) {
        self.t.already += 1;
        if let Some(k) = self.t.keys.get_mut(key) {
            k.already += 1;
        }
    }

    /// A log's sidecar checked as the judge will check it, against the key its car key is paired with: its link
    /// when it is signed by that key (or, with no pairing yet, signed: this pass pairs that key, if it may), else why
    /// not.
    #[allow(clippy::type_complexity)]
    fn verify(
        &mut self,
        key: &str,
        name: &str,
        log: &Log,
        side_bytes: &[u8],
    ) -> Result<Result<trust::Link, (&'static str, String)>, CanImportError> {
        let Ok(side) = serde_json::from_slice::<Value>(side_bytes) else {
            return Ok(Err(("bad_sidecar", "its sidecar is not JSON".into())));
        };
        let check = trust::check(name, &log.sha, log.len, &side);
        let pin = self.pin_of(key)?;
        let verdict = trust::judge(&check, pin.as_deref());
        Ok(match (verdict, check) {
            (Verdict::Verified, Check::Signed(l)) => {
                if pin.is_none() {
                    if !self.may_pair(key)? {
                        return Ok(Err(("needs_every_car_admin", NEEDS_EVERY_CAR_ADMIN.into())));
                    }
                    self.t.pins.insert(key.to_string(), Some(l.key_fingerprint.clone()));
                }
                Ok(l)
            }
            (Verdict::Failed(r), Check::Signed(l)) => {
                if let Some(k) = self.t.keys.get_mut(key) {
                    k.other_keys.insert(l.key_fingerprint.clone());
                }
                Err(("signed_by_another_key", format!("{r}: not the key this car is paired with")))
            }
            (Verdict::Failed(r), check) => {
                Err((if matches!(check, Check::NotSigned { .. }) { "unsigned" } else { "failed_check" }, r))
            }
            (Verdict::CouldNotSign(r), _) => Err(("unsigned", r)),
            (Verdict::Unsigned, _) => Err(("unsigned", "not signed by the CAN Bridge".into())),
            (Verdict::Verified, _) => Err(("failed_check", "no signature".into())),
        })
    }

    /// Stores a log from its spool, from byte `from` on (what an upload of it that stopped part way left). `Err((code,
    /// why))`: the store refused it.
    #[allow(clippy::type_complexity)]
    fn receive(&mut self, log: &mut Log, from: u64) -> Result<Result<(), (&'static str, String)>, CanImportError> {
        let e = self.e;
        let refused = |x: ingest::ApiError| -> Result<Result<(), (&'static str, String)>, CanImportError> {
            // no room stops the import (nothing after it would fit either); the rest is this log's own
            match x.code {
                "no_space" => Err(CanImportError::Store(x.message)),
                _ if x.status.is_server_error() => Err(CanImportError::Store(x.message)),
                _ => Ok(Err((x.code, x.message))),
            }
        };
        let (name, len, sha) = (log.name.clone(), log.len, log.sha.clone());
        let Some(file) = log.body.file.as_mut() else {
            let at = (from as usize).min(log.body.mem.len());
            let body = log.body.mem[at..].to_vec();
            return match e.store().receive_here(&name, &body, at as u64, len, &sha) {
                Ok(_) => Ok(Ok(())),
                Err(x) => refused(x),
            };
        };
        let mut chunk: Vec<u8> = Vec::with_capacity(MAX_CHUNK as usize);
        let mut offset = from;
        let mut seen = 0u64;
        let mut failed: Option<ingest::ApiError> = None;
        let r = file.read_all(|piece| {
            // the bytes before `from` are here already
            let skip = from.saturating_sub(seen).min(piece.len() as u64) as usize;
            seen += piece.len() as u64;
            let piece = &piece[skip..];
            if piece.is_empty() {
                return Ok(());
            }
            chunk.extend_from_slice(piece);
            if chunk.len() as u64 >= MAX_CHUNK - 64 * 1024 {
                let body = std::mem::replace(&mut chunk, Vec::with_capacity(MAX_CHUNK as usize));
                let n = body.len() as u64;
                if let Err(x) = e.store().receive_here(&name, &body, offset, len, &sha) {
                    failed = Some(x);
                    return Err(io::Error::other("refused"));
                }
                offset += n;
            }
            Ok(())
        });
        if let Some(x) = failed {
            return refused(x);
        }
        r?;
        if (!chunk.is_empty() || offset < len)
            && let Err(x) = e.store().receive_here(&name, &chunk, offset, len, &sha)
        {
            return refused(x);
        }
        Ok(Ok(()))
    }

    /// Stores a log's sidecar and judges the log (the engine is told, as the uploads' judge tells it).
    fn store_sidecar_and_judge(
        &mut self,
        key: &str,
        name: &str,
        side: Vec<u8>,
    ) -> Result<Option<ingest::judge::Record>, CanImportError> {
        let e = self.e;
        let side_name = format!("{name}.json");
        if !e.store().exists(&side_name) {
            let sha = hex::encode(Sha256::digest(&side));
            let n = side.len() as u64;
            e.store().receive_here(&side_name, &side, 0, n, &sha).map_err(|x| CanImportError::Store(x.message))?;
        }
        self.judge(key, name)
    }

    /// Judges a stored log with its sidecar and tells the engine.
    fn judge(&mut self, key: &str, name: &str) -> Result<Option<ingest::judge::Record>, CanImportError> {
        let (e, rt) = (self.e, rt(self.e)?);
        let rec = rt.block_on(e.judge().judge_left(&format!("{name}.json")))?;
        if let Some(r) = &rec
            && r.status != Status::Waiting
        {
            // (behind the car's live logs: an import of months never keeps a new log waiting)
            (e.bulk_listener())(&Judged { key: key.to_string(), name: name.to_string(), record: r.clone() });
            self.t.told.entry(key.to_string()).or_default().push(name.to_string());
            self.pass.progress.stored.fetch_add(1, Ordering::Relaxed);
        }
        self.pass.progress.moved();
        Ok(rec)
    }

    /// Waits while the engine has much to do (the import never runs far ahead of the decoding).
    fn wait_for_engine(&self) -> Result<(), CanImportError> {
        if self.e.queued() <= MAX_QUEUED {
            return Ok(());
        }
        let _phase = InPhase::new(&self.pass.progress, Phase::WaitingForEngine);
        wait_for_engine(self.e, &self.pass.stop, self.pass.wait_limit)
    }

    /// Goes through the data folder's write gate (a pause waited out, the stop looked at every [`GATE_STEP`]), giving
    /// up after [`Pass::wait_limit`].
    fn enter(&self) -> Result<Option<gate::Pass>, CanImportError> {
        let Some(g) = self.pass.gate else { return Ok(None) };
        let since = Instant::now();
        let mut phase = None;
        loop {
            self.stopped()?;
            match g.enter(GATE_STEP) {
                Ok(p) => return Ok(Some(p)),
                Err(gate::Refused::Busy) => {}
                Err(gate::Refused::Closed(c)) => return Err(CanImportError::Stopped(c.message)),
                Err(gate::Refused::Io(x)) => return Err(x.into()),
            }
            phase.get_or_insert_with(|| InPhase::new(&self.pass.progress, Phase::WaitingForGate));
            if since.elapsed() >= self.pass.wait_limit {
                tracing::warn!(
                    "CAN import: the data folder's writes stayed paused for {:?}: giving up",
                    since.elapsed()
                );
                return Err(CanImportError::GaveUp(
                    "writes_paused",
                    format!(
                        "the data folder's writes stayed paused (compaction, a backup or a move) for over {} minutes, \
                         so the import gave up. What it stored stays: start a new import of the same file: it skips what is stored",
                        self.pass.wait_limit.as_secs().div_ceil(60)
                    ),
                ));
            }
        }
    }
}

/// The error of an import stopped, by its own stop or by the server stopping.
fn stopped_by(stop: &AtomicBool, e: &Engine) -> Result<(), CanImportError> {
    if stop.load(Ordering::Relaxed) {
        return Err(CanImportError::Stopped("the import was stopped".into()));
    }
    if e.is_stopping() {
        return Err(CanImportError::Stopped("the server is stopping".into()));
    }
    Ok(())
}

/// Waits while the engine has more than [`MAX_QUEUED`] to do, at most `limit` ([`CanImportError::GaveUp`]
/// `engine_busy` then). Ends with [`CanImportError::Stopped`] once the import is stopped or the engine is stopping: a
/// stopped engine's queue never drains, so the wait would never end.
fn wait_for_engine(e: &Engine, stop: &AtomicBool, limit: Duration) -> Result<(), CanImportError> {
    let since = Instant::now();
    while e.queued() > MAX_QUEUED {
        stopped_by(stop, e)?;
        if since.elapsed() >= limit {
            tracing::warn!("CAN import: the engine kept {} waiting for {:?}: giving up", e.queued(), since.elapsed());
            return Err(CanImportError::GaveUp(
                "engine_busy",
                format!(
                    "the server had more than {MAX_QUEUED} pieces of work waiting for over {} minutes, so the import \
                     gave up. What it stored stays: start a new import of the same file: it skips what is stored",
                    limit.as_secs().div_ceil(60)
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Of `own` (logs told to the engine, per car key), those it has not taken yet, per car key (only keys with some).
/// The engine takes a log off the logs told once its car's lane works on it (or its key turns out to wait for an
/// admin): from then on the log's car is known.
fn left_of(e: &Engine, own: &BTreeMap<String, HashSet<&str>>) -> BTreeMap<String, u64> {
    let told = crate::lock(&e.inner.told);
    own.iter()
        .filter_map(|(key, names)| {
            let queue = told.get(key).filter(|q| !q.is_empty())?;
            let n = queue.iter().filter(|n| names.contains(n.as_str())).count() as u64;
            (n > 0).then(|| (key.clone(), n))
        })
        .collect()
}

/// The wait at the end of a run: until the engine has taken every log the run told it of (`own`, per car key), not
/// for the rest of the engine's work (other cars' live logs, rebuilds), so a busy server never keeps an import
/// waiting. It ends once none of them has been taken for `idle` (the logs still waiting, per car key, are the
/// answer: the report lists them) or after [`SETTLE_MAX`]. Nothing told (a run started again that stored nothing
/// new): no wait. Ends with [`CanImportError::Stopped`] once the import is stopped or the engine is stopping.
fn settle(
    e: &Engine,
    stop: &AtomicBool,
    own: &BTreeMap<String, Vec<String>>,
    idle: Duration,
    progress: &Progress,
) -> Result<BTreeMap<String, u64>, CanImportError> {
    let own: BTreeMap<String, HashSet<&str>> =
        own.iter().map(|(k, v)| (k.clone(), v.iter().map(String::as_str).collect())).collect();
    let start = Instant::now();
    let (mut last, mut moved) = (u64::MAX, start);
    loop {
        stopped_by(stop, e)?;
        let left = left_of(e, &own);
        let n: u64 = left.values().sum();
        progress.pending.store(n, Ordering::Relaxed);
        if n == 0 {
            return Ok(left);
        }
        if n < last {
            (last, moved) = (n, Instant::now());
            progress.moved();
        }
        if moved.elapsed() >= idle || start.elapsed() >= SETTLE_MAX {
            return Ok(left);
        }
        std::thread::sleep(SETTLE_POLL.min(idle));
    }
}

/// Why a log an upload is bringing now is left to it.
const BEING_UPLOADED: &str = "the CAN Bridge is uploading this log now (or an upload of another file of this \
                              name stopped part way): that upload brings it";

/// Why the first signed log of a car key is refused to a pass that may not pair it (no car is named: the account may
/// not know of it).
const NEEDS_EVERY_CAR_ADMIN: &str = "the first signed log of this car key has to be imported by an admin of every car";

fn key_of(name: &str) -> String {
    LogName::parse(name).map(|n| n.vehicle_key.to_string()).unwrap_or_default()
}

/// A key this import brought logs of that no upload token is tied to: its logs are here now, so a token made for no
/// car is refused at its first upload of that key (a fresh token may not take a key with logs here: car keys are not
/// secret). The bridge's token has to be made on the key's car's page, which may take over that car's keys.
fn token_hints(e: &Engine, t: &mut Tally) {
    let tied: BTreeSet<String> = match (e.tokens(), e.handle()) {
        (Some(tokens), Ok(h)) => h.block_on(tokens.list()).into_iter().filter_map(|t| t.vehicle_key).collect(),
        _ => BTreeSet::new(),
    };
    let keys: Vec<String> =
        t.keys.iter().filter(|(k, v)| v.imported > 0 && !tied.contains(*k)).map(|(k, _)| k.clone()).collect();
    for key in keys {
        t.warn(format!(
            "No upload token is tied to car key {key} yet. Its logs are here now, so make the CAN Bridge's token \
             on its car (Settings → Cars: that car's upload tokens, or token new --car NAME --key {key}), not under \
             upload tokens for a new car: such a token is refused at its first upload of a car key with logs here"
        ));
    }
}

/// Where each car key goes: its car, or what happens to a key no car has.
/// Where the check expects a key no car has to go, as [`Engine::car_of_key`] decides at its first log (the import
/// has no token: a token made on a car's page names its car only for uploads): `("new_car", None)`, `("only_car",
/// Some(car))` (the one car, unless the key's VIN turns out to be another car's) or `("waiting", None)` (an admin
/// chooses on Settings → Cars).
fn new_key_goes(
    e: &Engine,
    key: &str,
    waiting: &BTreeMap<String, crate::records::WaitingKey>,
) -> (&'static str, Option<model::CarId>) {
    if waiting.get(key).is_some_and(|w| w.held) {
        return ("waiting", None);
    }
    let cars =
        e.db().fleet(&db::FleetQuery { search: None, limit: 2, after: None }).map(|f| f.cars).unwrap_or_default();
    match e.options().new_keys {
        crate::NewKeys::NewCar => ("new_car", None),
        crate::NewKeys::OnlyCarElseWait if cars.is_empty() => ("new_car", None),
        crate::NewKeys::OnlyCarElseWait if cars.len() == 1 => ("only_car", cars.first().map(|c| c.car.id)),
        crate::NewKeys::OnlyCarElseWait | crate::NewKeys::Wait => ("waiting", None),
    }
}

fn car_rows(e: &Engine, t: &Tally, imported: bool) -> Vec<Value> {
    let waiting = crate::records::waiting_keys(e.db()).unwrap_or_default();
    let rt = e.handle().ok();
    t.keys
        .iter()
        .map(|(key, k)| {
            let mut car = e.db().car_for_key(key).ok().flatten();
            let status = match (car, imported) {
                (Some(_), _) => "car",
                (None, true) if waiting.contains_key(key) => "waiting",
                (None, true) => "working",
                (None, false) => {
                    let (status, to) = new_key_goes(e, key, &waiting);
                    car = to;
                    status
                }
            };
            let name = car.and_then(|c| e.db().car(c).ok().flatten()).map(|c| c.name);
            // the key's whole chain as it is here, with (for the check) the zip's logs it would add
            let extra = if imported { Vec::new() } else { k.links.clone() };
            let pin = t.pins.get(key).cloned().flatten();
            let chain = rt.as_ref().map(|_| e.judge().chain_with_here(key, pin.as_deref(), extra)).map(|c| {
                json!({ "signing_key": c.signing_key, "count": c.report.count, "first": c.report.first,
                        "last": c.report.last, "issues": c.report.issues.iter().take(50).collect::<Vec<_>>(),
                        "restarts": c.report.restarts.len() })
            });
            let gaps = chain
                .as_ref()
                .and_then(|c| c["issues"].as_array())
                .map_or(0, |i| i.iter().filter(|x| x["kind"] == "gap").count());
            let forks = chain
                .as_ref()
                .and_then(|c| c["issues"].as_array())
                .map_or(0, |i| i.iter().filter(|x| x["kind"] == "duplicate").count());
            json!({
                "key": key,
                "logs": k.logs,
                "imported": k.imported,
                "already_here": k.already,
                "refused": k.refused,
                "first_ms": k.first_ms,
                "last_ms": k.last_ms,
                "car": car.map(|c| format!("c{c}")),
                "car_name": name,
                "status": status,
                "other_signing_keys": k.other_keys.iter().collect::<Vec<_>>(),
                "chain": chain,
                "chain_gaps": gaps,
                "chain_forks": forks,
                "pending_logs": t.pending.get(key).copied().unwrap_or(0),
            })
        })
        .collect()
}

fn report(e: &Engine, t: &Tally, imported: bool) -> Value {
    let refused_total: u64 = t.refused.values().sum();
    let span_from = t.keys.values().filter_map(|k| k.first_ms).min();
    let span_to = t.keys.values().filter_map(|k| k.last_ms).max();
    json!({
        "kind": KIND,
        "imported": imported,
        "logs": {
            "read": t.logs,
            "imported": if imported { t.imported } else { 0 },
            "to_import": if imported { 0 } else { t.imported },
            "already_here": t.already,
            "refused": refused_total,
            "sidecars_added": t.sidecars_added,
            "bytes": t.log_bytes,
            "pending": t.pending.values().sum::<u64>(),
        },
        "refused": t.refused.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<Map<_, _>>(),
        "refused_logs": t.refused_list,
        "cars": car_rows(e, t, imported),
        "span": { "from_ms": span_from, "to_ms": span_to },
        "manifest": t.manifest,
        "files": {
            "entries": t.entries,
            "candump_text": t.candump_text,
            "ids_csv": t.ids_csv,
            "sidecars_without_log": t.lone_sidecars,
            "other": t.other_files,
        },
        "warnings": t.warnings,
    })
}

/// The check (pass 1): reads the whole zip as the import would, stores nothing. Its report counts what would be
/// imported (`logs.to_import`), what is here already and what would be refused, per car key.
pub fn check<R: Read>(e: &Engine, r: R, pass: &Pass<'_>) -> Result<Value, CanImportError> {
    let p = Pass { store: false, gate: None, ..pass.again() };
    let t = walk(e, r, &p)?;
    Ok(report(e, &t, false))
}

/// The import (pass 2): each log checked, stored and judged as an upload is; then waits for the engine to take the
/// logs it stored ([`settle`]: never for the rest of the engine's work, and only while they move on), so the report
/// names each key's car; the logs still waiting then are counted (`logs.pending`, each car's `pending_logs`).
pub fn run<R: Read>(e: &Engine, r: R, pass: &Pass<'_>) -> Result<Value, CanImportError> {
    let p = Pass { store: true, ..pass.again() };
    let progress = &p.progress;
    let since = Instant::now();
    tracing::info!("CAN import: run started");
    progress.set(Phase::Storing);
    let walked = walk(e, r, &p);
    let _ = std::fs::remove_dir_all(&p.spool);
    let mut t = walked.inspect_err(|x| {
        progress.set(Phase::Ended);
        tracing::info!("CAN import: run ended while storing after {:?}: {x}", since.elapsed());
    })?;
    let told: usize = t.told.values().map(Vec::len).sum();
    tracing::info!(
        "CAN import: storing ended after {:?}: {} logs read, {} stored, {} already here, {told} told to the engine",
        since.elapsed(),
        t.logs,
        t.imported,
        t.already
    );
    let settled = Instant::now();
    progress.set(Phase::Settling);
    let settle_r = settle(e, &p.stop, &t.told, p.settle, progress);
    progress.set(Phase::Ended);
    t.pending = settle_r.inspect_err(|x| {
        tracing::info!("CAN import: run ended while settling after {:?}: {x}", since.elapsed());
    })?;
    let pending: u64 = t.pending.values().sum();
    tracing::info!(
        "CAN import: settle ended after {:?} ({pending} of its {told} logs not taken by the engine yet)",
        settled.elapsed()
    );
    if pending > 0 {
        let keys: Vec<&str> = t.pending.keys().map(String::as_str).collect();
        t.warn(format!(
            "{pending} of the logs stored are still waiting to be worked on (car keys {}): the server works on them \
             behind the cars' live logs, so their drives and charges appear later",
            keys.join(", ")
        ));
    }
    token_hints(e, &mut t);
    Ok(report(e, &t, true))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// An engine never started (its queue drains only when told), with `n` waiting in its queue.
    fn engine_with_queued(n: u64) -> (Engine, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let e = Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default());
        for _ in 0..n {
            e.inner.outstanding_add();
        }
        (e, dir)
    }

    /// `wait` run on a thread of its own: still waiting 200 ms on, then ended once the engine is stopping (within 20 s:
    /// its queue never drains, nor its limits come by then, so a wait that did not look at the stop would not end),
    /// with [`CanImportError::Stopped`]. A wait that does not end fails the test rather than hang it (the thread is
    /// left behind).
    fn ends_once_the_engine_stops(
        e: &Engine,
        wait: impl FnOnce(&Engine, &AtomicBool) -> Result<(), CanImportError> + Send + 'static,
    ) {
        let (e2, stop) = (e.clone(), Arc::new(AtomicBool::new(false)));
        let stop2 = stop.clone();
        let waiting = std::thread::spawn(move || wait(&e2, &stop2));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!waiting.is_finished(), "it waits while the engine works");
        let t = Instant::now();
        e.stopping();
        while !waiting.is_finished() {
            assert!(t.elapsed() < Duration::from_secs(20), "the wait did not end once the engine was stopping");
            std::thread::sleep(Duration::from_millis(10));
        }
        let r = waiting.join().unwrap();
        assert!(matches!(r, Err(CanImportError::Stopped(_))), "{r:?}");
    }

    /// A stopped engine's queue never drains: the wait before the next log ends once the engine is stopping, not
    /// only on the import's own stop.
    #[test]
    fn the_wait_for_the_engine_ends_when_the_engine_stops() {
        let (e, _dir) = engine_with_queued(MAX_QUEUED + 10);
        ends_once_the_engine_stops(&e, |e, stop| wait_for_engine(e, stop, WAIT_LIMIT));
        // and on the import's own stop, the engine running
        let (e, _dir) = engine_with_queued(MAX_QUEUED + 10);
        let stop = AtomicBool::new(true);
        assert!(matches!(wait_for_engine(&e, &stop, WAIT_LIMIT), Err(CanImportError::Stopped(_))));
        // a short queue is no wait
        let (e, _dir) = engine_with_queued(1);
        assert!(wait_for_engine(&e, &AtomicBool::new(false), WAIT_LIMIT).is_ok());
    }

    /// An engine that stays busy past the limit: the wait gives up with an error that says so, never loops on.
    #[test]
    fn the_wait_for_the_engine_gives_up_after_its_limit() {
        let (e, _dir) = engine_with_queued(MAX_QUEUED + 10);
        let t = Instant::now();
        let r = wait_for_engine(&e, &AtomicBool::new(false), Duration::from_millis(100));
        assert!(t.elapsed() < Duration::from_secs(5));
        let Err(err) = r else { panic!("no error") };
        assert_eq!(error_of(&err).0, "engine_busy");
        assert!(err.to_string().contains("start a new import of the same file"), "{err}");
    }

    /// `names` of `key` told to the engine and not taken yet; answers them as a run's own.
    fn told(e: &Engine, key: &str, names: &[&str]) -> BTreeMap<String, Vec<String>> {
        let own: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        crate::lock(&e.inner.told).entry(key.to_string()).or_default().extend(own.iter().cloned());
        BTreeMap::from([(key.to_string(), own)])
    }

    /// The wait at the end of a run ends once the engine is stopping.
    #[test]
    fn the_settle_at_the_end_ends_when_the_engine_stops() {
        let (e, _dir) = engine_with_queued(3);
        let own = told(&e, "k1", &["a", "b"]);
        let p = Arc::new(Progress::default());
        ends_once_the_engine_stops(&e, move |e, stop| settle(e, stop, &own, SETTLE, &p).map(|_| ()));
        let (e, _dir) = engine_with_queued(3);
        let own = told(&e, "k1", &["a"]);
        let r = settle(&e, &AtomicBool::new(true), &own, SETTLE, &Progress::default());
        assert!(matches!(r, Err(CanImportError::Stopped(_))));
    }

    /// The wait at the end is for the run's own logs only: the rest of the engine's work (here never done) is not
    /// waited for, nothing told is no wait, and logs of its that stand still end it after `idle`, counted.
    #[test]
    fn the_settle_at_the_end_waits_for_its_own_logs_only() {
        // generous: a loaded machine (a soak running) may be slow, and these bound only a wait that should not be
        let quick = Duration::from_secs(20);
        const IDLE: Duration = Duration::from_secs(60);
        // other work never done, nothing of its own: no wait
        let (e, _dir) = engine_with_queued(3);
        let t = Instant::now();
        let left = settle(&e, &AtomicBool::new(false), &BTreeMap::new(), SETTLE, &Progress::default()).unwrap();
        assert!(left.is_empty() && t.elapsed() < quick);
        // its own logs taken (another key's, and work never done, left): no wait
        let own = told(&e, "k1", &["a", "b"]);
        told(&e, "k2", &["x"]);
        crate::lock(&e.inner.told).remove("k1");
        let t = Instant::now();
        let left = settle(&e, &AtomicBool::new(false), &own, SETTLE, &Progress::default()).unwrap();
        assert!(left.is_empty() && t.elapsed() < quick, "{left:?}");
        // its own logs never taken: ended once they stood still for `idle`, and counted
        let own = told(&e, "k1", &["a", "b"]);
        let p = Progress::default();
        let t = Instant::now();
        let left = settle(&e, &AtomicBool::new(false), &own, Duration::from_millis(200), &p).unwrap();
        assert!(t.elapsed() >= Duration::from_millis(200) && t.elapsed() < quick);
        assert_eq!(left, BTreeMap::from([("k1".to_string(), 2)]));
        assert_eq!(p.pending(), 2);
        // one taken while it waits: a move, so it waits on (`idle` from then), and ends once the other is taken. Each
        // step waits for the wait's own look (its `pending`), not for a time, so a loaded machine can't race it.
        let (e2, own2, p) = (e.clone(), own.clone(), Arc::new(Progress::default()));
        let p2 = p.clone();
        let waiting = std::thread::spawn(move || settle(&e2, &AtomicBool::new(false), &own2, IDLE, &p2));
        let until = |want: u64| {
            let t = Instant::now();
            while p.pending() != want {
                assert!(t.elapsed() < quick, "pending {} not {want}", p.pending());
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        until(2);
        e.take_told("k1", "a");
        until(1);
        assert!(!waiting.is_finished(), "a log taken is a move: the wait goes on");
        e.take_told("k1", "b");
        let left = waiting.join().unwrap().unwrap();
        assert!(left.is_empty(), "{left:?}");
    }

    /// `n` one-minute logs of car key `key` (a made-up frame each), signed in order by a made-up bridge key, zipped
    /// as Sentry Six Manager's export is.
    fn export(key: &str, n: u64) -> Vec<u8> {
        const T0_MS: u64 = 1_767_225_600_000;
        let mut signer = synth::Signer::from_seed(b"settle test");
        let mut z = import::zip::ManagerZip::new(Vec::new());
        for i in 0..n {
            let start = T0_MS + i * 60_000;
            let text = format!("# canbridge v1 app=test\n({}.010000) can0 118#0000000000000000\n", start / 1000);
            let xz = synth::xz::pack(text.as_bytes(), 1).unwrap();
            let name = format!("{key}_20260101T00{i:02}00Z_{}.log.xz", i + 1);
            let side = json!({ "format": "canbridge-candump-xz/1", "start_wall_ms": start,
                               "end_wall_ms": start + 60_000, "closed_because": "rotate",
                               "integrity": signer.sign(key, &name, &xz) });
            z.entry(&format!("{key}/{name}"), &xz).unwrap();
            z.entry(&format!("{key}/{name}.json"), &serde_json::to_vec(&side).unwrap()).unwrap();
        }
        let manifest = json!({ "vehicleKey": key, "logs": [] });
        z.entry("manifest.json", manifest.to_string().as_bytes()).unwrap();
        z.finish().unwrap()
    }

    /// A started engine with work it never finishes (another car's, say: counted as waiting for good).
    fn busy_engine() -> (Engine, tempfile::TempDir, tokio::runtime::Runtime) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
        let e = Engine::new(db, store, crate::Options::default());
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async { e.start() }).unwrap();
        e.inner.outstanding_add();
        (e, dir, rt)
    }

    /// `run` on a thread of its own, failing the test (not hanging it) when it takes longer than `within`.
    fn run_within(e: &Engine, zip: Vec<u8>, pass: Pass<'static>, within: Duration) -> Value {
        let e2 = e.clone();
        let running = std::thread::spawn(move || run(&e2, std::io::Cursor::new(zip), &pass));
        let t = Instant::now();
        while !running.is_finished() {
            assert!(t.elapsed() < within, "the run still waits after {within:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        running.join().unwrap().unwrap()
    }

    /// The soak's stuck import: a server that always has other work (16 cars uploading, rebuilds) never reaches an
    /// empty queue, and the run's wait at the end waited for one (half an hour, again after each restart). It waits
    /// for its own logs only: done once the engine has taken them, its car named; a run again that stores nothing new
    /// does not wait at all.
    #[test]
    fn a_run_waits_for_its_own_logs_not_for_the_whole_engine() {
        let (e, dir, _rt) = busy_engine();
        let key = "abcdef012345";
        let zip = export(key, 3);
        let pass = || Pass { store: true, spool: dir.path().join("spool"), ..Pass::default() };
        let r = run_within(&e, zip.clone(), pass(), Duration::from_secs(20));
        assert_eq!(r["logs"]["imported"], 3, "{r:#}");
        assert_eq!(r["logs"]["pending"], 0, "{r:#}");
        assert_eq!(r["cars"][0]["pending_logs"], 0);
        let car = e.db().car_for_key(key).unwrap().expect("its car, found before the run ended");
        assert_eq!(r["cars"][0]["car"], format!("c{car}"), "{r:#}");
        assert!(e.queued() >= 1, "the other work is still there");
        let p = pass();
        let progress = p.progress.clone();
        let again = run_within(&e, zip, p, Duration::from_secs(5));
        assert_eq!(again["logs"]["already_here"], 3, "{again:#}");
        assert_eq!(progress.phase(), Phase::Ended);
        assert_eq!(progress.stored(), 0);
        e.stopping();
    }

    /// Its own logs held in their car's lane (behind live logs that never end, say): the run ends once they stood
    /// still for [`Pass::settle`], with the logs still waiting counted, not after half an hour.
    #[test]
    fn a_run_whose_logs_stand_still_ends_and_says_which_wait() {
        let (e, dir, _rt) = busy_engine();
        e.lane_bulk_permits_for_tests(Some(0));
        let key = "0123456789ab";
        let pass = Pass {
            store: true,
            spool: dir.path().join("spool"),
            settle: Duration::from_millis(300),
            ..Pass::default()
        };
        let progress = pass.progress.clone();
        let r = run_within(&e, export(key, 4), pass, Duration::from_secs(20));
        assert_eq!(r["logs"]["imported"], 4, "{r:#}");
        assert_eq!(r["logs"]["pending"], 4, "{r:#}");
        assert_eq!(r["cars"][0]["pending_logs"], 4, "{r:#}");
        assert!(r["warnings"].to_string().contains("still waiting"), "{r:#}");
        assert_eq!(progress.stored(), 4);
        assert_eq!(progress.pending(), 4);
        e.lane_bulk_permits_for_tests(None);
        e.stopping();
    }

    #[test]
    fn a_panic_in_a_pass_is_its_error() {
        let r: Result<(), _> = guarded(|| panic!("boom"));
        let e = r.unwrap_err();
        assert_eq!(error_of(&e).0, "internal_error");
        assert!(e.to_string().contains("boom"), "{e}");
        assert_eq!(guarded(|| Ok(7)).unwrap(), 7);
    }

    #[test]
    fn entries_are_told_apart_by_their_names() {
        let k = "feedc0ffee42";
        assert!(matches!(kind_of(&format!("{k}/{k}_20260101T000000Z_1.log.xz")), Kind::Log(_)));
        assert!(matches!(kind_of(&format!("{k}/{k}_20260101T000000Z_1.log.xz.json")), Kind::Sidecar));
        assert!(matches!(kind_of(&format!("{k}/{k}_20260101T000000Z_1.log")), Kind::CandumpText));
        assert!(matches!(kind_of("manifest.json"), Kind::Manifest));
        assert!(matches!(kind_of("ids.csv"), Kind::IdsCsv));
        assert!(matches!(kind_of("a/"), Kind::Folder));
        assert!(matches!(kind_of("notes.txt"), Kind::Other));
        assert!(matches!(kind_of(&format!("{k}/x.log")), Kind::Other));
        // a name a zip may carry, with a character wider than a byte where the time is: not a log, and no panic
        assert!(matches!(kind_of(&format!("{k}/{k}_202\u{e9}108T143000Z_1.log.xz")), Kind::Other));
        assert!(matches!(kind_of(&format!("{k}/{k}_20261\u{e9}8T143000Z_1.log")), Kind::Other));
    }
}
