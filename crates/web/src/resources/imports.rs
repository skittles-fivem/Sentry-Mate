//! Imports (docs/ui-api.md, "Import"): `/imports[/{import}[/cars|/start]]`, admin only (the guard's list). Three
//! kinds, told apart by the file itself once it is in: a TeslaMate backup (`kind: "teslamate"`, SQL, plain, gzip or
//! xz); TeslaFi's data download (`kind: "teslafi"`, its monthly CSVs: one, several in a `.zip`, gzip or xz; known by
//! the CSV's header, [`import::teslafi::sniff`]); and Sentry Six Manager's CAN export (`kind: "sentry_manager_can"`,
//! the `.zip` of its `GET /api/can/export/bundle`): the car's own signed CAN Bridge logs, each checked, stored and
//! judged as an upload is ([`engine::query::can_import`]); its cars follow from the logs' car keys, so it has no cars
//! to match. The first signed log of a car key is taken only from an account that sees the key's car ([`may_pair`]).
//!
//! 1. **Upload**: `POST /imports` `{ name, bytes_total, compression? }` (or an `Upload-Length` header) answers 201
//!    with the job, `upload_url` and `chunk_max_bytes`; each `PATCH /imports/{import}` is the next chunk
//!    (`application/offset+octet-stream`, `Upload-Offset`, `Upload-Length`, `Upload-SHA256` in hex or base64). The
//!    file is sealed with the vault as it arrives (`web/imports/<id>/backup`, sealed records), never stored in the
//!    clear. A wrong offset is `409 wrong_offset` with the offset to send from; a chunk that is not its SHA-256 is
//!    `422 checksum_mismatch`. One import at a time (`409 import_running`).
//! 2. **Check** (pass 1, `checking`): once the last byte is in, the whole file is read as the import would read it,
//!    storing nothing ([`engine::query::imports::check`]): its cars, what each brings, the report, and the car here
//!    with the same VIN prefix (suggested, and matched at first). Then `ready`, or `failed` with `error`.
//! 3. **Cars**: `GET /imports/{import}/cars`, `PUT` `{ items: [{ tm_car, match: car | "new" | "leave_out" }] }`.
//! 4. **Start** (pass 2, `importing`): `POST /imports/{import}/start` `{ currency? }` (what TeslaMate's charge costs
//!    are in; TeslaMate keeps none, so costs are taken only with it). A TeslaFi import also takes `time_zone` (TeslaFi
//!    writes local time without a zone: the check read it in the matched car's, which the report names),
//!    `distance_unit` (`mi`, `km`) and `temperature_unit` (`c`, `f`) for its base columns when what the check
//!    worked out from the file is wrong. Then `done` with the report, or `failed`.
//!
//! A TeslaMate import started without a currency can be told one once it is done: `POST /imports/{import}/currency`
//! `{ currency }`. Its charges' costs come from the rows stored, its places' prices from the kept upload, in the
//! background ([`price_due`]; a stop leaves the rest to the next start); `GET` says how many charges wait for it.
//!
//! A job is kept sealed (`web/imports/<id>/job`); a restart picks up a check again, a CAN import cut off by one
//! starts again by itself (it skips the logs it stored; [`MAX_RESUMES`] times, then it fails), and another import cut
//! off by one goes back to `ready` with the reason in `error` (running it again replaces what it stored, never doubles
//! it). `DELETE` discards a job at any step (a running pass stops at its next read); history already imported stays.
//!
//! One import at a time, and nothing holds that slot for good: a running CAN import is watched (its progress) and
//! fails `stalled` when it does not move on for [`STALL_MS`] (counted by the watchdog's own looks, so a jump of the
//! clock neither fails it nor delays that); a TeslaMate or TeslaFi pass has no such watchdog (a TeslaFi pass reads its
//! whole file before it writes, so no count tells a slow write from a stuck one): a restart cuts it off and it goes
//! back to `ready`. A check or CAN import that can't start again after a restart fails (`resume_failed`). An import
//! left `uploading` or `ready` for [`ABANDONED_MS`] gives its place to the next `POST /imports` (it fails,
//! `abandoned`; a chunk sent to it after is `409 not_uploading`).
//!
//! The uploaded file is kept until the import is discarded. Once the import is over (`done` or `failed`),
//! compaction packs it ([`Imports::kept_step`], the `kept` crate): `backup` becomes `backup.pack`, a few percent of
//! a plain dump's size, and gives back the same bytes. Whatever reads an upload reads either form.

use crate::ctx::{read_body, target};
use crate::{Admin, ApiError, ApiResult, AppState, JsonBody, Params};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use engine::Engine;
use engine::query::can_import as can;
use engine::query::imports::{self as im, BackupCar, TeslafiSettings};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The largest chunk a PATCH may carry (just under the 1 MiB body limit).
pub const CHUNK_MAX: usize = (1 << 20) - 1024;
/// The largest backup taken.
pub const MAX_FILE: u64 = 64 << 30;
const COMPRESSIONS: [&str; 4] = ["plain", "gzip", "xz", "zip"];
/// The kinds of import, known once the file is checked.
pub const KIND_TESLAMATE: &str = "teslamate";
pub const KIND_CAN: &str = can::KIND;
pub const KIND_TESLAFI: &str = import::teslafi::KIND;
const UNFINISHED: [&str; 4] = ["uploading", "checking", "ready", "importing"];
/// Times a CAN import cut off by a restart starts again by itself; cut off once more, it fails
/// (`too_many_interruptions`) and gives the one import slot back.
pub const MAX_RESUMES: u32 = 3;
/// A running CAN import that has not moved on for this long (no entry read, no log stored, none of its logs taken by
/// the engine) is stopped and fails (`stalled`), giving the slot back.
pub const STALL_MS: u64 = 20 * 60_000;
/// An import left `uploading` (no chunk) or `ready` (not started) for this long is abandoned: a new import replaces
/// it (it fails, `abandoned`; its upload stays until it is discarded).
pub const ABANDONED_MS: u64 = 2 * 3_600_000;
/// How often the watchdog looks at a running CAN import.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(30);
/// The watchdog's looks without a move that a stall takes ([`stalled`]): [`STALL_MS`] of them at [`WATCH_EVERY`].
const STALL_LOOKS: u64 = STALL_MS / WATCH_EVERY.as_millis() as u64;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/imports", get(list).post(create))
        .route("/api/v1/imports/{import}", get(one).patch(chunk).delete(discard))
        .route("/api/v1/imports/{import}/files/{index}", axum::routing::patch(chunk_file))
        .route("/api/v1/imports/{import}/cars", get(cars).put(match_cars))
        .route("/api/v1/imports/{import}/start", post(start))
        .route("/api/v1/imports/{import}/currency", get(currency).post(set_currency))
        .route("/api/v1/import-holds", get(holds).post(assign_holds))
        .route("/api/v1/import-holds/{hold}", post(assign_hold))
}

/// The imports of this server (a service the program hands the frame; one per server).
#[derive(Default)]
pub struct Imports {
    state: Mutex<Jobs>,
    /// One chunk of an upload at a time, per import: held from the offset check to the job's save, so a chunk sent
    /// again while the first try is still being stored gets `409 wrong_offset`, never a half-written job. It holds
    /// the upload's file, opened to add to it once and kept open between chunks: opening it walks every record
    /// already there, so opening it per chunk made each chunk cost more than the one before (an upload that started
    /// fast got slower and slower as the file grew).
    chunks: Mutex<HashMap<String, Arc<Mutex<Option<vault::Records>>>>>,
    /// Times an upload's file was opened to add to it (tests: once per upload, not once per chunk).
    upload_opens: AtomicU64,
    /// The data folder's write gate, which a CAN export's logs are stored through (as uploads are).
    gate: std::sync::OnceLock<gate::Gate>,
    /// One per import whose kept files compaction packs or a discard removes: whoever holds its lock works in the
    /// import's folder, and its flag asks a pack under way to stop at its next block (see [`KeptStep`]).
    packing: Mutex<HashMap<String, Arc<Packing>>>,
    /// Uploads found packed already (gzip, xz, zip): left as they are, not looked at again until a restart.
    as_uploaded: Mutex<std::collections::HashSet<String>>,
    /// For tests of what a crash leaves: where the next pack stops.
    kept_stop: Mutex<Option<kept::Stop>>,
    /// For tests: while set, an import's run that ended waits before its outcome is looked at (counted in
    /// `held_runs`), so a stop or a discard can land right after its last batch.
    hold_runs: AtomicBool,
    held_runs: AtomicU64,
    /// For tests: how often the watchdog looks (ms; 0: [`WATCH_EVERY`]).
    watch_every_ms: AtomicU64,
    /// For tests: while set, a CAN import's run can't start (as when its job can't be saved: a full disk).
    fail_starts: AtomicBool,
    /// For tests: the next chunk stored is not saved in its job (the server killed between the two).
    lose_chunk_save: AtomicBool,
    /// For tests: the next check or import's run panics (a fault in it).
    panic_next: AtomicBool,
    /// While set, the start-up pass dates TeslaFi rows an older server read as UTC again ([`repair_teslafi_times`]) or
    /// remembers TeslaFi months an older server lost ([`remember_teslafi_stretches`]): no import starts (it would read
    /// and write the cars' import states beside it).
    repairing: AtomicBool,
    /// Held by whoever set `repairing`.
    holding_off: Mutex<()>,
    /// Held while the TeslaFi months a car's import state lacks are looked for ([`remember_teslafi_stretches`]), and
    /// whether another look waits to begin.
    remembering: Mutex<()>,
    look_asked: AtomicBool,
    /// Held while imports told their currency afterwards get their costs ([`price_due`]).
    pricing: Mutex<()>,
    /// TeslaFi and TeslaMate imports begun since the server started: a look for other cars' rows that waited
    /// ([`set_foreign_aside_later`]) does not count for what one brought meanwhile.
    brought: AtomicU64,
}

#[derive(Default)]
struct Packing {
    lock: Mutex<()>,
    discarded: AtomicBool,
}

#[derive(Default)]
struct Jobs {
    loaded: bool,
    /// The imports whose job file is there and could not be read at the load (left out of `jobs`): what their kept
    /// uploads hold is not known, so a repair can't look at the imports' uploads ([`replay`]).
    unreadable: Vec<String>,
    jobs: BTreeMap<String, Job>,
    live: HashMap<String, Live>,
    /// Lots of TeslaFi rows given a car since the server started ([`look_again`]).
    given: u64,
    /// Discarded jobs whose pass is still on its thread (told to stop, it may be writing its batch or its end): still
    /// counted as running until that thread ends, so nothing waiting for the imports to end (a restart, a move) goes
    /// on beside it.
    discarded: std::collections::HashSet<String>,
}

impl Jobs {
    /// A pass's thread ends: no longer counted as running (as live, or as discarded and still writing).
    fn ended(&mut self, id: &str) -> Option<Live> {
        self.discarded.remove(id);
        self.live.remove(id)
    }
}

/// A pass running now: the bytes it has read (a TeslaMate pass reads the file twice, a CAN export's once) and its
/// stop.
#[derive(Clone)]
struct Live {
    read: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    reads: u64,
    /// A CAN import's run: how far it is (its phase, and a count that grows as it moves on).
    progress: Option<Arc<can::Progress>>,
    /// When the pass last moved on as the watchdog saw it (the server's clock), and what it saw then (`moves`, bytes
    /// read).
    progress_ms: Arc<AtomicU64>,
    seen: Arc<Mutex<(u64, u64)>>,
    /// The watchdog's looks since it last saw it move on (each [`WATCH_EVERY`] apart on the monotonic clock).
    quiet_looks: Arc<AtomicU64>,
}

impl Live {
    fn new(reads: u64) -> Live {
        Live {
            read: Arc::new(AtomicU64::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            reads: reads.max(1),
            progress: None,
            progress_ms: Arc::new(AtomicU64::new(0)),
            seen: Arc::default(),
            quiet_looks: Arc::default(),
        }
    }

    /// A CAN import's run, watched from `now` on.
    fn watched(now: u64) -> Live {
        let l = Live { progress: Some(Arc::default()), ..Live::new(1) };
        l.progress_ms.store(now, Ordering::Relaxed);
        l
    }
}

impl Imports {
    pub fn new() -> Imports {
        Imports::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Jobs> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The lock of one import's chunks, with its file once opened (a discarded import's goes with it).
    fn chunk_lock(&self, id: &str) -> Arc<Mutex<Option<vault::Records>>> {
        let mut m = self.chunks.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(id.to_string()).or_default().clone()
    }

    fn forget_chunks(&self, id: &str) {
        let part = format!("{id}/");
        self.chunks.lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| k != id && !k.starts_with(&part));
    }

    /// Times an upload's file has been opened to add to it since the server started (once per upload, again only
    /// after a restart or a failed write).
    pub fn upload_opens(&self) -> u64 {
        self.upload_opens.load(Ordering::Relaxed)
    }

    fn packing_of(&self, id: &str) -> Arc<Packing> {
        self.packing.lock().unwrap_or_else(|e| e.into_inner()).entry(id.to_string()).or_default().clone()
    }

    /// The step of compaction that packs the kept uploads of finished imports (the engine runs it in every pass:
    /// [`Engine::compact_step`]). `dir` is the web side's folder, `vault` what its files are sealed with.
    pub fn kept_step(self: &Arc<Self>, dir: &std::path::Path, vault: Arc<vault::Vault>) -> Arc<KeptStep> {
        Arc::new(KeptStep { all: self.clone(), dir: dir.join("imports"), vault })
    }

    /// For tests: the next pack stops there, as if the server died.
    #[doc(hidden)]
    pub fn kept_stop_at(&self, at: Option<kept::Stop>) {
        *self.kept_stop.lock().unwrap_or_else(|e| e.into_inner()) = at;
    }

    /// For tests: while `on`, an import's run (TeslaMate, TeslaFi or CAN) that ended, its last batch written, waits
    /// there before its outcome is looked at; off lets those waiting go on.
    #[doc(hidden)]
    pub fn hold_runs_for_tests(&self, on: bool) {
        self.hold_runs.store(on, Ordering::SeqCst);
    }

    /// For tests: how many runs have waited at [`Imports::hold_runs_for_tests`].
    #[doc(hidden)]
    pub fn held_runs(&self) -> u64 {
        self.held_runs.load(Ordering::SeqCst)
    }

    /// For tests: a pass counted as running (`on`) whose thread has not ended yet (mid-batch, not seen its stop
    /// yet), until it is `on` no more ([`Imports::running`]).
    #[doc(hidden)]
    pub fn running_for_tests(&self, id: &str, on: bool) {
        let mut st = self.lock();
        if on {
            st.discarded.insert(id.to_string());
        } else {
            st.discarded.remove(id);
        }
    }

    /// For tests: the watchdog of the CAN imports started from now on looks every `every` (a stall takes [`STALL_LOOKS`]
    /// looks; looks this fast leave [`STALL_MS`] by the server's clock, which a test moves on, to decide: [`stalled`]).
    #[doc(hidden)]
    pub fn watch_every_for_tests(&self, every: std::time::Duration) {
        self.watch_every_ms.store(every.as_millis().max(1) as u64, Ordering::SeqCst);
    }

    /// For tests: while `on`, as while the start-up repair of TeslaFi times runs ([`repair_teslafi_times`]).
    #[doc(hidden)]
    pub fn repairing_for_tests(&self, on: bool) {
        self.repairing.store(on, Ordering::SeqCst);
    }

    /// For tests: while `on`, a CAN import's run fails to start, as when its job can't be saved (a full disk).
    #[doc(hidden)]
    pub fn fail_starts_for_tests(&self, on: bool) {
        self.fail_starts.store(on, Ordering::SeqCst);
    }

    /// For tests: the next check, or the next TeslaMate or TeslaFi run as it ends, panics as a fault in it would.
    #[doc(hidden)]
    pub fn panic_next_for_tests(&self) {
        self.panic_next.store(true, Ordering::SeqCst);
    }

    #[allow(clippy::panic)] // (only a test sets it off: [`Self::panic_next_for_tests`])
    fn panics(&self) {
        if self.panic_next.swap(false, Ordering::SeqCst) {
            std::panic::panic_any("a fault in the import (a test)");
        }
    }

    /// For tests: the next chunk is stored in the upload's file but its job is not saved, the file closed and the
    /// request failed, as when the server is killed between the two.
    #[doc(hidden)]
    pub fn lose_next_chunk_save_for_tests(&self) {
        self.lose_chunk_save.store(true, Ordering::SeqCst);
    }

    fn watch_every(&self) -> std::time::Duration {
        match self.watch_every_ms.load(Ordering::SeqCst) {
            0 => WATCH_EVERY,
            ms => std::time::Duration::from_millis(ms),
        }
    }

    fn held(&self) {
        if !self.hold_runs.load(Ordering::SeqCst) {
            return;
        }
        self.held_runs.fetch_add(1, Ordering::SeqCst);
        while self.hold_runs.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// For tests: forgets the jobs in memory, as a restart does (the next request reads them from the disk).
    #[doc(hidden)]
    pub fn forget_jobs(&self) {
        let mut st = self.lock();
        st.loaded = false;
        st.unreadable.clear();
        st.jobs.clear();
        st.live.clear();
    }

    /// The data folder's write gate (the server gives it once; without one, as in tests, nothing is paused for).
    pub fn set_gate(&self, g: gate::Gate) {
        let _ = self.gate.set(g);
    }

    /// The server stops, restarts or its data moved to another server: every check and import under way stops at its
    /// next read or batch of rows and writes nothing more. Its job stays as it was saved: the next start starts a cut
    /// CAN import again, puts another cut import back to `ready` (interrupted; after `move undo`, and on the new
    /// server too) and checks a cut check again. How many were under way.
    pub fn stop_all(&self) -> usize {
        let st = self.lock();
        for l in st.live.values() {
            l.stop.store(true, Ordering::Relaxed);
        }
        st.live.len()
    }

    /// The checks and imports running now, those discarded whose thread has not ended yet too.
    pub fn running(&self) -> usize {
        let st = self.lock();
        st.live.len() + st.discarded.len()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JobError {
    code: String,
    message: String,
}

/// The match of a car of the file whose rows go with another car of the file (it takes that car's match).
const WITH: &str = "with";
/// The match of rows that wait for a car (held, then given one in Settings: Import).
const NEEDS_CAR: &str = "needs_car";

/// Where a backup car goes at first: with the car of the file its rows carry on from; for rows that need a car, the
/// car of their name their odometer and time fit, else held; else the car here with its whole VIN or VIN prefix,
/// else left out when it holds no drive and no charge (nothing would be imported for it), else not chosen yet.
fn first_match(car: &engine::query::imports::BackupCar) -> Option<String> {
    if car.joins.is_some() {
        return Some(WITH.into());
    }
    if car.needs_car {
        return Some(car.suggested.map_or_else(|| NEEDS_CAR.into(), crate::ids::car));
    }
    match car.suggested {
        Some(c) => Some(crate::ids::car(c)),
        None if car.drives == 0 && car.charges == 0 => Some("leave_out".into()),
        None => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CarRow {
    car: BackupCar,
    /// `c<n>`, `new`, `leave_out`, or `None` while not matched.
    matched: Option<String>,
}

/// One uploaded file of an import of several (TeslaFi's monthly CSVs, uploaded side by side).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Part {
    name: String,
    bytes_total: u64,
    uploaded_bytes: u64,
}

/// The sealed file of upload `k` (the first is `backup`, as for an import of one file).
fn backup_file(k: usize) -> String {
    if k == 0 { "backup".into() } else { format!("backup.{k}") }
}

/// Which chunk lock upload `k` of import `id` takes ([`Imports::chunk_lock`]).
fn chunk_key(id: &str, k: usize) -> String {
    if k == 0 { id.to_string() } else { format!("{id}/{k}") }
}

/// The most files one import takes.
const MAX_FILES: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Job {
    id: String,
    name: String,
    compression: String,
    status: String,
    pass: u8,
    bytes_total: u64,
    uploaded_bytes: u64,
    /// `bytes_read` of the last pass that ended.
    bytes_read: u64,
    started_ms: u64,
    checked_ms: Option<u64>,
    finished_ms: Option<u64>,
    error: Option<JobError>,
    cars: Vec<CarRow>,
    report: Option<Value>,
    /// `teslamate`, `teslafi` or `sentry_manager_can`, once checked (`None` before).
    #[serde(default)]
    kind: Option<String>,
    /// A TeslaFi import's time zone and units, as the start said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    teslafi: Option<TeslafiSettings>,
    /// The files, when several were uploaded as one import (empty: one file, the job's own name and sizes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    files: Vec<Part>,
    /// Rows of this import moved from one car to another or to wait for a car, newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    moves: Vec<Value>,
    /// The lots of its rows that wait for a car (or waited), as [`lot_view`] writes them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    holds: Vec<Value>,
    /// The version of the matching its rows were last checked against ([`REHOME_VERSION`]).
    #[serde(default)]
    rehomed: u32,
    /// The car each car of the file went to when it ran (by its id in the file): a car matched as `new` is only
    /// known by this. Not in the job's view; what reading the kept upload again for a car needs
    /// ([`replay`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    went: BTreeMap<i64, model::CarId>,
    /// The cars a run made for cars of the file matched as `new` (by their id in the file), kept as each is made: a
    /// run cut part way and started again puts their rows on the same car rather than make another. Not in the view.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    made: BTreeMap<i64, model::CarId>,
    /// Times a restart cut this import off and it started again by itself (since it was last started by hand).
    #[serde(default)]
    resumes: u32,
    /// The last time an admin or a restart did something with it (a chunk, a match, a cut): with `started_ms` and
    /// `checked_ms`, what tells an abandoned import ([`ABANDONED_MS`]).
    #[serde(default)]
    active_ms: u64,
    /// The account that started the upload (`None`: an older server's job). Not in the view: an admin of some cars
    /// keeps seeing their own import, whatever cars its rows went to ([`import_seen`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<accounts::AccountId>,
    /// The account that last started a CAN import by hand (`None`: not started, or by an older server). Not in the
    /// view: what the run may pair is asked of it, also once a restart cut it off ([`may_pair`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started_by: Option<accounts::AccountId>,
    /// What a TeslaMate import's costs and place prices are in, as its start said or [`set_currency`] since (`None`:
    /// not said, or by an older server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    currency: Option<String>,
    /// The currency was told once the import was done: its costs are still to be put in ([`price_due`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    currency_due: bool,
}

/// The version of TeslaFi's matching (whole VINs; rows without a VIN only where they plainly carry on): a done import
/// matched by an older one has its rows checked again once, from its kept files.
const REHOME_VERSION: u32 = 1;

impl Job {
    fn is_can(&self) -> bool {
        self.kind.as_deref() == Some(KIND_CAN)
    }

    fn is_teslafi(&self) -> bool {
        self.kind.as_deref() == Some(KIND_TESLAFI)
    }

    /// Its files: several, or the one of an import of one file.
    fn parts(&self) -> Vec<Part> {
        if self.files.is_empty() {
            vec![Part { name: self.name.clone(), bytes_total: self.bytes_total, uploaded_bytes: self.uploaded_bytes }]
        } else {
            self.files.clone()
        }
    }

    /// The report without the cars left out (not in its cars, not in its counts).
    fn report_view(&self) -> Option<Value> {
        let mut r = self.report.clone()?;
        let left: Vec<String> = self
            .cars
            .iter()
            .filter(|c| c.matched.as_deref() == Some("leave_out"))
            .map(|c| c.car.tm_car.to_string())
            .collect();
        im::without_left_out(&mut r, &left);
        Some(r)
    }

    fn view(&self, live: Option<&Live>) -> Value {
        let read = live.map_or(self.bytes_read, |l| (l.read.load(Ordering::Relaxed) / l.reads).min(self.bytes_total));
        let cars_to_match: Value = if self.cars.is_empty() && matches!(self.status.as_str(), "uploading" | "checking") {
            Value::Null
        } else {
            json!(self.cars.iter().filter(|c| c.matched.is_none()).count())
        };
        json!({
            "id": self.id,
            "name": self.name,
            "compression": self.compression,
            "kind": self.kind,
            "status": self.status,
            "pass": self.pass,
            "bytes_read": read,
            "bytes_total": self.bytes_total,
            "uploaded_bytes": self.uploaded_bytes,
            "started_ms": self.started_ms,
            "checked_ms": self.checked_ms,
            "finished_ms": self.finished_ms,
            "error": self.error,
            "report": self.report_view(),
            "currency": self.currency,
            "cars_to_match": cars_to_match,
            "files": self.parts().iter().enumerate().map(|(k, p)| json!({
                "index": k, "name": p.name, "bytes_total": p.bytes_total, "uploaded_bytes": p.uploaded_bytes,
                "upload_url": format!("/api/v1/imports/{}/files/{k}", self.id),
            })).collect::<Vec<_>>(),
            "moves": self.moves,
            "needs_car": self.holds,
            "resumes": self.resumes,
            "phase": live.and_then(|l| l.progress.as_ref()).map(|p| p.phase().as_str()),
            "progress_ms": live.filter(|l| l.progress.is_some()).map(|l| l.progress_ms.load(Ordering::Relaxed)),
            "logs_stored": live.and_then(|l| l.progress.as_ref()).map(|p| p.stored()),
            "logs_pending": live
                .and_then(|l| l.progress.as_ref())
                .filter(|p| p.phase() == can::Phase::Settling)
                .map(|p| p.pending()),
        })
    }

    fn unfinished(&self) -> bool {
        UNFINISHED.contains(&self.status.as_str())
    }

    /// Left as it is (`uploading` with no chunk, `ready` not started) for [`ABANDONED_MS`] at `now`.
    fn abandoned(&self, now: u64) -> bool {
        let last = self.started_ms.max(self.checked_ms.unwrap_or(0)).max(self.active_ms);
        matches!(self.status.as_str(), "uploading" | "ready") && now.saturating_sub(last) >= ABANDONED_MS
    }

    fn fail(&mut self, now: u64, code: &str, message: String) {
        self.status = "failed".into();
        self.finished_ms = Some(now);
        self.error = Some(JobError { code: code.into(), message });
    }
}

fn folder(app: &AppState, id: &str) -> PathBuf {
    app.dir.join("imports").join(id)
}

/// Labels are the files' paths under the data folder (the web side's folder is `<data>/web`).
fn label(id: &str, file: &str) -> String {
    format!("web/imports/{id}/{file}")
}

fn save(app: &AppState, j: &Job) -> ApiResult<()> {
    let dir = folder(app, &j.id);
    std::fs::create_dir_all(&dir).map_err(|e| ApiError::server(format!("the import's folder: {e}")))?;
    let bytes = serde_json::to_vec(j).map_err(ApiError::server)?;
    app.vault
        .write_file(&dir.join("job"), &label(&j.id, "job"), &bytes)
        .map_err(|e| ApiError::server(format!("saving the import: {e}")))
}

fn imports(app: &AppState) -> ApiResult<Arc<Imports>> {
    app.service::<Imports>()
}

/// Reads the jobs from disk once (blocking): a check a restart cut off starts again, an import cut off goes back to
/// `ready` with why. Read once only when the whole folder read: an error part way (the folder can't be listed, a job
/// cut off can't be saved) is said and the next call reads it again. A job file that is there and can't be read is
/// left out of the list and noted ([`Jobs::unreadable`]): its import's kept upload can't be looked at.
fn load(app: &AppState, all: &Imports) -> ApiResult<()> {
    let mut again = Vec::new();
    let mut resume = Vec::new();
    // (a cut CAN import starts again here; not on a server whose data moved away, which writes nothing)
    let engine = app.service::<Engine>().ok().filter(|_| !crate::moving::data_moved(app));
    // a check or a CAN import is started again only on a runtime: read on a thread with none (an engine's repair
    // that asks before the server's start reached here), the jobs are read as they are on disk and not marked
    // loaded, so the next read, on a runtime, starts them (a cut CAN import stays `importing` meanwhile)
    let runtime = tokio::runtime::Handle::try_current().is_ok();
    let now = app.now();
    {
        let mut st = all.lock();
        if st.loaded {
            return Ok(());
        }
        let rd = match std::fs::read_dir(app.dir.join("imports")) {
            Ok(rd) => rd,
            // (no import yet)
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                st.unreadable.clear();
                st.loaded = true;
                return Ok(());
            }
            Err(e) => return Err(ApiError::server(format!("the imports' folder: {e}"))),
        };
        let mut unreadable = Vec::new();
        for d in rd {
            let d = d.map_err(|e| ApiError::server(format!("the imports' folder: {e}")))?;
            // (only a folder is an import: a file beside them, a desktop's own `.DS_Store`, `Thumbs.db` or `._name`,
            // is none, and no import whose job can't be read)
            if !d.file_type().map_err(|e| ApiError::server(format!("the imports' folder: {e}")))?.is_dir() {
                continue;
            }
            let id = d.file_name().to_string_lossy().into_owned();
            let raw = match app.vault.read_file(&d.path().join("job"), &label(&id, "job")) {
                Ok(Some(raw)) => raw,
                // (a folder with no job is no import, its job is saved before anything else is put there: a discard
                // cut off part way, or one an older server let a chunk write again after. Nothing lists what is left
                // in it, so it goes now)
                Ok(None) => {
                    let job = d.path().join("job").symlink_metadata();
                    if engine.is_some() && job.is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
                        tracing::info!("the discarded import {id} left files behind: removed");
                        let _ = std::fs::remove_dir_all(d.path());
                    }
                    continue;
                }
                Err(e) => {
                    tracing::warn!("the import {id}'s job can't be read: {e}");
                    unreadable.push(id);
                    continue;
                }
            };
            let mut j = match serde_json::from_slice::<Job>(&raw) {
                Ok(j) => j,
                Err(e) => {
                    tracing::warn!("the import {id}'s job can't be read: {e}");
                    unreadable.push(id);
                    continue;
                }
            };
            match j.status.as_str() {
                "checking" if runtime => again.push(j.id.clone()),
                "importing" if j.is_can() && engine.is_some() && !runtime => {}
                // a CAN import starts again by itself (it skips the logs it stored), a few times at most
                "importing" if j.is_can() && engine.is_some() => {
                    j.resumes += 1;
                    j.active_ms = now;
                    if j.resumes > MAX_RESUMES {
                        tracing::warn!("import {id}: cut off by a restart {} times, failed", j.resumes);
                        j.fail(
                            now,
                            "too_many_interruptions",
                            format!(
                                "The server stopped during this import {} times (it started again by itself after \
                                 each). The logs it stored are kept: start a new import of the same file to import \
                                 the rest.",
                                j.resumes
                            ),
                        );
                    } else {
                        tracing::info!("import {id}: cut off by a restart, resumes ({} of {MAX_RESUMES})", j.resumes);
                        resume.push(j.id.clone());
                    }
                    save(app, &j)?;
                }
                "importing" => {
                    j.active_ms = now;
                    j.status = "ready".into();
                    j.pass = 1;
                    let message = if j.is_can() {
                        "The server stopped during the import. Start it again: the logs it stored are skipped, the \
                         rest are imported."
                    } else {
                        "The server stopped during the import. Start it again: what it stored is replaced, not doubled."
                    };
                    j.error = Some(JobError { code: "interrupted".into(), message: message.into() });
                    save(app, &j)?;
                }
                _ => {}
            }
            st.jobs.insert(j.id.clone(), j);
        }
        st.unreadable = unreadable;
        st.loaded = runtime;
    }
    // (each started on its own: one that can't start fails, which gives the slot back, and the rest still start)
    for id in again {
        if let Err(x) = spawn_check(app, &id) {
            restart_failed(app, all, &id, "check", &x.message);
        }
    }
    if let Some(e) = engine {
        for id in resume {
            if let Err(x) = start_can(app, all, e.clone(), &id, "importing", None) {
                restart_failed(app, all, &id, "import", &x.message);
            }
        }
    }
    Ok(())
}

/// A check or a CAN import cut off by a restart could not start again (`what` it was, the error): `failed`
/// (`resume_failed`) in memory at once, so it holds the import slot no longer, and saved if it can be (if not, the next
/// start reads it cut off again and tries again).
fn restart_failed(app: &AppState, all: &Imports, id: &str, what: &str, error: &str) {
    tracing::warn!("import {id}: its {what} could not start again after the restart: {error}");
    let now = app.now();
    let mut st = all.lock();
    st.live.remove(id);
    let Some(j) = st.jobs.get_mut(id) else { return };
    j.fail(
        now,
        "resume_failed",
        format!(
            "The server stopped during this {what} and could not start it again ({error}). What it stored is kept: \
             start a new import of the same file."
        ),
    );
    if let Err(e) = save(app, j) {
        tracing::warn!("import {id}: {}", e.message);
    }
}

/// The cars here an import names: those its rows went to, are matched to or fit, those its rows were moved off or to,
/// and those its report names (a CAN export's logs go by their keys).
fn named_cars(j: &Job) -> std::collections::BTreeSet<model::CarId> {
    let id = |v: &Value| v.as_str().and_then(crate::ids::parse_car);
    let mut cars = job_cars(j);
    cars.extend(j.cars.iter().filter_map(|c| c.car.suggested));
    for x in j.moves.iter().chain(&j.holds) {
        cars.extend(id(&x["from_car"]));
        cars.extend(id(&x["to_car"]));
    }
    for c in report_cars(j) {
        cars.extend(id(&c["match"]));
        cars.extend(id(&c["car"]));
    }
    cars
}

/// The cars of an import's report.
fn report_cars(j: &Job) -> &[Value] {
    j.report.as_ref().and_then(|r| r["cars"].as_array()).map(Vec::as_slice).unwrap_or_default()
}

/// Whether an admin may know of an import. One of some cars knows of their own imports, and of another's only once it
/// names cars they see and no other: not while its cars are not known, nor when a car of it has no car here yet,
/// goes to a new one or is left out with none here it fits. Any other import answers as one that does not exist.
fn import_seen(v: &crate::ctx::Viewer, j: &Job) -> bool {
    if v.sees_every_car() || j.by == Some(v.id()) {
        return true;
    }
    let placed = |c: &CarRow| match c.matched.as_deref() {
        None => false,
        Some("new") => j.went.contains_key(&c.car.tm_car) || j.made.contains_key(&c.car.tm_car),
        // (left out with no car here it fits: one they are not told of, unless it holds nothing)
        Some("leave_out") => c.car.suggested.is_some() || (c.car.drives == 0 && c.car.charges == 0),
        Some(_) => true,
    };
    let cars = named_cars(j);
    !cars.is_empty()
        && cars.iter().all(|c| v.sees(*c))
        && j.holds.iter().all(|h| h["off_removed"] != true)
        && j.cars.iter().all(placed)
        && (!j.is_can() || report_cars(j).iter().all(|c| c["car"].is_string()))
}

/// The import as an admin who may know of it reads it: all of it, or (their own, when they see only some cars)
/// without what is of a car they do not see: a match, a suggestion or a report's car that names one is null, a move
/// or a lot off or to one is left out.
fn shown_to<'a>(v: &crate::ctx::Viewer, j: &'a Job) -> Cow<'a, Job> {
    if v.sees_every_car() {
        return Cow::Borrowed(j);
    }
    let hidden = |c: &Value| c.as_str().and_then(crate::ids::parse_car).is_some_and(|c| !v.sees(c));
    let mut j = j.clone();
    for c in &mut j.cars {
        if c.matched.as_deref().and_then(crate::ids::parse_car).is_some_and(|m| !v.sees(m)) {
            c.matched = None;
        }
        c.car.suggested = c.car.suggested.filter(|s| v.sees(*s));
    }
    for rows in [&mut j.moves, &mut j.holds] {
        // (nor a lot off a car that was removed since: they may never have seen that one)
        rows.retain(|x| x["off_removed"] != true && !hidden(&x["from_car"]) && !hidden(&x["to_car"]));
    }
    if let Some(r) = &mut j.report {
        for c in r.get_mut("cars").and_then(Value::as_array_mut).into_iter().flatten() {
            if hidden(&c["match"]) {
                c["match"] = Value::Null;
            }
            if hidden(&c["car"]) {
                // (a CAN export's: the chain is of every log the car has here)
                for k in ["car", "car_name", "chain", "chain_gaps", "chain_forks"] {
                    c[k] = Value::Null;
                }
            }
        }
        if let Some(cars) = r.pointer_mut("/time_zone_corrected/cars").and_then(Value::as_array_mut) {
            cars.retain(|c| !hidden(c));
        }
    }
    Cow::Owned(j)
}

/// What an import has of a car that is being removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Has {
    Nothing,
    /// The car and other history: its file stays, and never brings the car back.
    Shared,
    /// Nothing but the car: its file goes with it.
    Only,
}

/// The cars of the file (their ids in it) whose rows are `car`'s: matched to it, gone to it as a new one, not matched
/// yet but fitting it, or going with such a one.
fn rows_of(j: &Job, car: model::CarId) -> std::collections::BTreeSet<i64> {
    let slug = crate::ids::car(car);
    let put = |tm: i64| j.went.get(&tm) == Some(&car) || j.made.get(&tm) == Some(&car);
    let mut mine: std::collections::BTreeSet<i64> = j
        .cars
        .iter()
        .filter(|c| match c.matched.as_deref() {
            Some("new") => put(c.car.tm_car),
            None => put(c.car.tm_car) || c.car.suggested == Some(car),
            Some(m) => m == slug,
        })
        .map(|c| c.car.tm_car)
        .collect();
    // (one may go with one that goes with another)
    loop {
        let with: Vec<i64> = j
            .cars
            .iter()
            .filter(|c| c.matched.as_deref() == Some(WITH) && !mine.contains(&c.car.tm_car))
            .filter(|c| c.car.joins.is_some_and(|to| mine.contains(&to)))
            .map(|c| c.car.tm_car)
            .collect();
        if with.is_empty() {
            return mine;
        }
        mine.extend(with);
    }
}

/// What import `j` has of `car` (`keys`: the CAN keys that are its own). When in doubt it is [`Has::Shared`]: a file
/// is only taken for the car's alone when every row of it is.
fn has(j: &Job, car: model::CarId, keys: &[String]) -> Has {
    let slug = crate::ids::car(car);
    let own_key = |c: &Value| c["key"].as_str().is_some_and(|k| keys.iter().any(|x| x == k));
    if j.is_can() {
        let rows = report_cars(j);
        return match rows.iter().filter(|c| own_key(c)).count() {
            0 if rows.iter().any(|c| c["car"].as_str() == Some(slug.as_str())) => Has::Shared,
            0 => Has::Nothing,
            n if n == rows.len() => Has::Only,
            _ => Has::Shared,
        };
    }
    let mine = rows_of(j, car);
    let here = |x: &Value| x.as_str() == Some(slug.as_str());
    let named = named_cars(j).contains(&car) || j.made.values().any(|c| *c == car);
    if mine.is_empty() {
        return if named { Has::Shared } else { Has::Nothing };
    }
    let empty = |c: &CarRow| {
        c.car.drives == 0
            && c.car.charges == 0
            && c.car.rows == 0
            && !c.car.needs_car
            && matches!(c.matched.as_deref(), None | Some("leave_out"))
    };
    let of_others = |x: &Value| !x.is_null() && !here(x);
    // (rows that were moved to another car, or that wait for one, are not this car's any more)
    let only = j.cars.iter().all(|c| mine.contains(&c.car.tm_car) || empty(c))
        && j.moves.iter().all(|m| here(&m["to_car"]) && !of_others(&m["from_car"]))
        && j.holds.iter().all(|h| here(&h["to_car"]) && !of_others(&h["from_car"]))
        && j.went.iter().chain(&j.made).all(|(_, c)| *c == car);
    if only { Has::Only } else { Has::Shared }
}

/// Takes `car` out of an import whose file stays: none of its rows go to a car from it again. Rows moved off another
/// car to this one stay noted as moved off that one, or a later reading of the file would put them back there.
fn scrub(j: &mut Job, car: model::CarId, keys: &[String], now: u64) {
    let slug = crate::ids::car(car);
    let own_key = |c: &Value| c["key"].as_str().is_some_and(|k| keys.iter().any(|x| x == k));
    let here = |x: &Value| x.as_str() == Some(slug.as_str());
    // (a CAN file makes the car of each key it holds: one not done yet is not gone on with)
    if j.is_can() && j.unfinished() {
        let why = "A car of this file was removed from the server. To import the other cars of it, start a new import \
                   of the same file: the removed car comes back with it.";
        j.fail(now, "car_removed", why.into());
    }
    let mut mine = rows_of(j, car);
    // (rows without a VIN that the import itself held, all of a car of the file, and that were given to it)
    let held = j.holds.iter().filter(|h| here(&h["to_car"]) && h["from_car"].is_null());
    let held: Vec<i64> = held.filter_map(|h| h["tm_car"].as_str()?.parse().ok()).collect();
    let waits = |c: &&CarRow| c.matched.as_deref() == Some(NEEDS_CAR) && held.contains(&c.car.tm_car);
    mine.extend(j.cars.iter().filter(waits).map(|c| c.car.tm_car));
    for c in &mut j.cars {
        // (one that goes with another of the file goes on doing so, nowhere now: rows of both that were moved to
        // another car are read again by it)
        if mine.contains(&c.car.tm_car) && c.matched.as_deref() != Some(WITH) {
            c.matched = Some("leave_out".into());
        }
        c.car.suggested = c.car.suggested.filter(|s| *s != car);
    }
    j.went.retain(|_, c| *c != car);
    j.made.retain(|_, c| *c != car);
    j.moves.retain(|m| !here(&m["from_car"]));
    for m in j.moves.iter_mut().filter(|m| here(&m["to_car"])) {
        m["to_car"] = Value::Null;
        m["to_name"] = Value::Null;
    }
    j.holds.retain(|h| !here(&h["to_car"]));
    for h in j.holds.iter_mut().filter(|h| here(&h["from_car"])) {
        h["from_car"] = Value::Null;
        h["off_removed"] = json!(true);
    }
    let Some(r) = &mut j.report else { return };
    if let Some(cars) = r.get_mut("cars").and_then(Value::as_array_mut) {
        cars.retain(|c| !own_key(c));
        for c in cars {
            let tm = c["tm_car"].as_str().and_then(|t| t.parse::<i64>().ok());
            if here(&c["match"]) || tm.is_some_and(|t| mine.contains(&t)) {
                c["match"] = json!("leave_out");
            }
            // (a key that went to another car since)
            if here(&c["car"]) {
                for k in ["car", "car_name", "chain", "chain_gaps", "chain_forks"] {
                    c[k] = Value::Null;
                }
            }
        }
    }
    if let Some(cars) = r.pointer_mut("/time_zone_corrected/cars").and_then(Value::as_array_mut) {
        cars.retain(|c| !here(c));
    }
    if let Some(logs) = r.get_mut("refused_logs").and_then(Value::as_array_mut) {
        logs.retain(|l| {
            let key = l["name"].as_str().and_then(|n| n.split_once('/')).map(|(k, _)| k);
            !key.is_some_and(|k| keys.iter().any(|x| x == k))
        });
    }
    let made_for = r.pointer("/manifest/vehicle_key").and_then(Value::as_str);
    if made_for.is_some_and(|k| keys.iter().any(|x| x == k)) {
        r["manifest"] = Value::Null;
    }
}

/// Every import's folder and job under the web folder `dir`, with nothing running (`None`: a job that does not read).
fn jobs_on_disk(dir: &std::path::Path, vault: &vault::Vault) -> Result<Vec<(PathBuf, Option<Job>)>, vault::Error> {
    let rd = match std::fs::read_dir(dir.join("imports")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        rd => rd?,
    };
    let mut out = Vec::new();
    for d in rd {
        let d = d?;
        if !d.file_type()?.is_dir() {
            continue;
        }
        let id = d.file_name().to_string_lossy().into_owned();
        match vault.read_file(&d.path().join("job"), &label(&id, "job")) {
            Ok(Some(raw)) => out.push((d.path(), serde_json::from_slice(&raw).ok())),
            // (what a discard that was cut off left: [`load`] removes it)
            Ok(None) => {}
            Err(vault::Error::Damaged | vault::Error::NotSealed) => out.push((d.path(), None)),
            Err(e) => return Err(e),
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Removes an import's folder, its job last: cut off part way, it is still known what the rest is of.
fn remove_folder(dir: &std::path::Path) -> io::Result<()> {
    for f in std::fs::read_dir(dir)? {
        let f = f?;
        if f.file_name() == "job" {
            continue;
        }
        if f.file_type()?.is_dir() {
            std::fs::remove_dir_all(f.path())?;
        } else {
            std::fs::remove_file(f.path())?;
        }
    }
    vault::disk::sync_dir(dir)?;
    std::fs::remove_file(dir.join("job"))?;
    std::fs::remove_dir(dir)?;
    vault::disk::sync_dir(dir.parent().unwrap_or(dir))
}

/// A car is being removed, and the server is starting (nothing here is open): an import of only that car goes with its
/// file, and one with other history stays without the car ([`scrub`]). `dir` is the web side's folder, `keys` the CAN
/// keys that are the car's own. The ids of the imports whose job does not read: what their files hold is not known,
/// and they are left as they are.
pub(crate) fn forget_car(
    dir: &std::path::Path,
    vault: &vault::Vault,
    car: model::CarId,
    keys: &[String],
    now: u64,
) -> Result<Vec<String>, vault::Error> {
    let mut unread = Vec::new();
    for (folder, job) in jobs_on_disk(dir, vault)? {
        let id = folder.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let Some(mut j) = job else {
            unread.push(id);
            continue;
        };
        match has(&j, car, keys) {
            Has::Nothing => {}
            Has::Only => remove_folder(&folder)?,
            Has::Shared => {
                scrub(&mut j, car, keys, now);
                let bytes = serde_json::to_vec(&j).map_err(io::Error::other)?;
                vault.write_file(&folder.join("job"), &label(&id, "job"), &bytes)?;
            }
        }
    }
    Ok(unread)
}

/// What removing `car` would find among the imports: whether one runs now, and the names of those whose files stay,
/// as they hold other history too.
pub(crate) fn before_removal(app: &AppState, car: model::CarId, keys: &[String]) -> ApiResult<(bool, Vec<String>)> {
    let Ok(all) = imports(app) else { return Ok((false, Vec::new())) };
    load(app, &all)?;
    let running = all.running() > 0 || all.repairing.load(Ordering::SeqCst);
    let st = all.lock();
    let shared = st.jobs.values().filter(|j| has(j, car, keys) == Has::Shared).map(|j| j.name.clone()).collect();
    Ok((running, shared))
}

/// How many imports' jobs do not read: what their files hold is not known.
pub(crate) fn unreadable(app: &AppState) -> usize {
    let Ok(all) = imports(app) else { return 0 };
    if let Err(e) = load(app, &all) {
        tracing::warn!("reading the imports: {}", e.message);
    }
    all.lock().unreadable.len()
}

/// An import by id as it is now (`404 no_such_import`, also for one `v` may not know of: [`import_seen`]).
fn seen_job(st: &Jobs, v: &crate::ctx::Viewer, id: &str) -> ApiResult<Job> {
    let j = st.jobs.get(id).filter(|j| import_seen(v, j));
    j.cloned().ok_or_else(|| ApiError::not_found("no_such_import"))
}

fn view_of(all: &Imports, v: &crate::ctx::Viewer, j: &Job) -> Value {
    let st = all.lock();
    shown_to(v, j).view(st.live.get(&j.id))
}

/// Runs account-free work off the async threads with the jobs loaded.
async fn with_jobs<R: Send + 'static>(
    app: &AppState,
    f: impl FnOnce(&AppState, &Imports) -> ApiResult<R> + Send + 'static,
) -> ApiResult<R> {
    let all = imports(app)?;
    app.blocking(move |app| {
        load(app, &all)?;
        f(app, &all)
    })
    .await
}

/// The id of the import that is not finished yet (uploading, checked or importing), if any: `/setup/status` says
/// so. `None` also where there are no imports to ask.
pub async fn unfinished(app: &AppState) -> Option<String> {
    with_jobs(app, |_, all| Ok(all.lock().jobs.values().find(|j| j.unfinished()).map(|j| j.id.clone())))
        .await
        .ok()
        .flatten()
}

/// `GET /imports`: the imports, newest first (an admin of some cars gets only those they may know of: [`import_seen`]).
async fn list(State(app): State<AppState>, Admin(v): Admin, p: Params) -> ApiResult<Response> {
    let rows = with_jobs(&app, move |_, all| {
        let st = all.lock();
        let mut rows: Vec<(u64, String, Value)> = st
            .jobs
            .values()
            .filter(|j| import_seen(&v, j))
            .map(|j| (j.started_ms, j.id.clone(), shown_to(&v, j).view(st.live.get(&j.id))))
            .collect();
        rows.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
        Ok(rows)
    })
    .await?;
    if p.wants_csv()? {
        let items: Vec<Value> = rows.into_iter().map(|r| r.2).collect();
        return Ok(crate::csv::response("imports", crate::csv::rows(&items, p.zones())));
    }
    let page = app.page(&p, rows, |r| (u64::MAX - r.0, r.1.clone()))?;
    let items: Vec<Value> = page.items.into_iter().map(|r| r.2).collect();
    Ok(Json(json!({ "items": items, "next": page.next })).into_response())
}

fn random_id() -> ApiResult<String> {
    let mut b = [0u8; 6];
    getrandom::fill(&mut b).map_err(|e| ApiError::server(format!("an id: {e}")))?;
    Ok(format!("im{}", hex::encode(b)))
}

pub(crate) fn header_u64(h: &HeaderMap, name: &str) -> ApiResult<Option<u64>> {
    match h.get(name) {
        None => Ok(None),
        Some(v) => v
            .to_str()
            .ok()
            .and_then(|s| crate::ids::number(s.trim()))
            .map(Some)
            .ok_or_else(|| ApiError::bad_input(name, "Must be a whole number of bytes.")),
    }
}

async fn create(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Response> {
    body.only(&["name", "bytes_total", "compression", "files"])?;
    let mut parts: Vec<Part> = Vec::new();
    if let Some(f) = body.get("files") {
        let Value::Array(items) = f else { return Err(ApiError::bad_input("files", "Send [{ name, bytes_total }].")) };
        if items.is_empty() || items.len() > MAX_FILES {
            return Err(ApiError::invalid("files", "Between 1 and 500 files."));
        }
        for (i, x) in items.iter().enumerate() {
            let size = x.get("bytes_total").and_then(Value::as_u64).filter(|n| (1..=MAX_FILE).contains(n));
            let size =
                size.ok_or_else(|| ApiError::invalid(&format!("files.{i}.bytes_total"), "Between 1 byte and 64 GB."))?;
            let name: String = x.get("name").and_then(Value::as_str).unwrap_or("").trim().chars().take(200).collect();
            if engine::query::not_plain_text(&name) {
                return Err(ApiError::invalid(&format!("files.{i}.name"), "No control characters."));
            }
            let name = if name.is_empty() { format!("file-{}", i + 1) } else { name };
            parts.push(Part { name, bytes_total: size, uploaded_bytes: 0 });
        }
    }
    let total = match body.u64("bytes_total")? {
        _ if !parts.is_empty() => parts.iter().map(|p| p.bytes_total).sum(),
        Some(n) => n,
        None => header_u64(&headers, "Upload-Length")?.ok_or_else(|| {
            ApiError::bad_input("bytes_total", "Required: the size of the whole file in bytes (or Upload-Length).")
        })?,
    };
    if !(1..=MAX_FILE).contains(&total) {
        return Err(ApiError::invalid("bytes_total", "Between 1 byte and 64 GB."));
    }
    let name: String = body.str("name")?.unwrap_or("teslamate-backup.sql").trim().chars().take(200).collect();
    if engine::query::not_plain_text(&name) {
        return Err(ApiError::invalid("name", "No control characters."));
    }
    let name = if name.is_empty() { "teslamate-backup.sql".to_string() } else { name };
    let name = match parts.as_slice() {
        [] => name,
        [one] => one.name.clone(),
        [first, more @ ..] => format!("{} and {} more files", first.name, more.len()),
    };
    // one file of several is one import of one file
    if parts.len() == 1 {
        parts.clear();
    }
    let compression = match body.str("compression")? {
        Some(c) => c.to_string(),
        None if name.to_ascii_lowercase().ends_with(".zip") => "zip".into(),
        None if name.to_ascii_lowercase().ends_with(".xz") => "xz".into(),
        None if name.to_ascii_lowercase().ends_with(".gz") => "gzip".into(),
        None => "plain".into(),
    };
    if !COMPRESSIONS.contains(&compression.as_str()) {
        return Err(ApiError::invalid("compression", "Must be plain, gzip, xz or zip."));
    }
    let now = app.now();
    let (n2, c2, by) = (name.clone(), compression.clone(), v.id());
    let made = with_jobs(&app, move |app, all| {
        let mut st = all.lock();
        // an import left uploading or ready for long gives its place to this one (it fails, kept until discarded)
        for j in st.jobs.values_mut().filter(|j| j.abandoned(now)) {
            tracing::info!("import {}: left {} since long, abandoned for a new import", j.id, j.status);
            let was = std::mem::take(&mut j.status);
            j.fail(
                now,
                "abandoned",
                format!(
                    "This import was left {was} for over {} hours, so a new import took its place. Its upload is kept \
                     until it is discarded.",
                    ABANDONED_MS / 3_600_000
                ),
            );
            save(app, j)?;
        }
        if st.jobs.values().any(Job::unfinished) {
            return Err(ApiError::conflict(
                "import_running",
                "Another import is not finished. Wait for it or discard it first.",
            ));
        }
        let j = Job {
            id: random_id()?,
            name: n2,
            compression: c2,
            status: "uploading".into(),
            pass: 0,
            bytes_total: total,
            uploaded_bytes: 0,
            bytes_read: 0,
            started_ms: now,
            checked_ms: None,
            finished_ms: None,
            error: None,
            cars: Vec::new(),
            report: None,
            kind: None,
            teslafi: None,
            files: parts,
            moves: Vec::new(),
            holds: Vec::new(),
            rehomed: REHOME_VERSION,
            went: BTreeMap::new(),
            made: BTreeMap::new(),
            resumes: 0,
            active_ms: now,
            by: Some(by),
            started_by: None,
            currency: None,
            currency_due: false,
        };
        save(app, &j)?;
        st.jobs.insert(j.id.clone(), j.clone());
        Ok(j)
    })
    .await?;
    v.audit(&app, "import-created", Some(&target("import", None, &made.id)), &format!("Started uploading {name}."))
        .await?;
    let mut out = made.view(None);
    if let Value::Object(m) = &mut out {
        m.insert("upload_url".into(), json!(format!("/api/v1/imports/{}", made.id)));
        m.insert("chunk_max_bytes".into(), json!(CHUNK_MAX));
    }
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

async fn one(State(app): State<AppState>, Admin(v): Admin, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    with_jobs(&app, move |_, all| {
        let j = seen_job(&all.lock(), &v, &id)?;
        Ok(Json(view_of(all, &v, &j)))
    })
    .await
}

/// `Upload-SHA256` in hex or base64.
fn sha_header(h: &HeaderMap) -> ApiResult<[u8; 32]> {
    match sha_header_opt(h) {
        Ok(Some(sha)) => Ok(sha),
        _ => Err(ApiError::bad_input("Upload-SHA256", "Required: the chunk's SHA-256 (hex or base64).")),
    }
}

/// `Upload-SHA256` in hex or base64, when it is sent.
pub(crate) fn sha_header_opt(h: &HeaderMap) -> ApiResult<Option<[u8; 32]>> {
    let bad = || ApiError::bad_input("Upload-SHA256", "The chunk's SHA-256, hex or base64.");
    let Some(v) = h.get("Upload-SHA256") else { return Ok(None) };
    let v = v.to_str().map_err(|_| bad())?.trim();
    let raw = if v.len() == 64 {
        hex::decode(v).map_err(|_| bad())?
    } else {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode(v).map_err(|_| bad())?
    };
    raw.try_into().map(Some).map_err(|_| bad())
}

/// `PATCH /imports/{import}`: the next chunk of the file (of the first file, of an import of several).
async fn chunk(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    req: Request,
) -> ApiResult<Json<Value>> {
    chunk_of(app, v, id, 0, req).await
}

/// `PATCH /imports/{import}/files/{index}`: the next chunk of one file of an import of several (files go up side by
/// side; each file's chunks in turn).
async fn chunk_file(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path((id, index)): Path<(String, String)>,
    req: Request,
) -> ApiResult<Json<Value>> {
    let k: usize = index.parse().map_err(|_| ApiError::not_found("no_such_file"))?;
    chunk_of(app, v, id, k, req).await
}

async fn chunk_of(app: AppState, v: crate::ctx::Viewer, id: String, k: usize, req: Request) -> ApiResult<Json<Value>> {
    let headers = req.headers().clone();
    let ct = headers.get(http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !ct.is_empty()
        && !ct.starts_with("application/offset+octet-stream")
        && !ct.starts_with("application/octet-stream")
    {
        return Err(ApiError::bad_input("Content-Type", "Send the chunk as application/offset+octet-stream."));
    }
    let offset = header_u64(&headers, "Upload-Offset")?
        .ok_or_else(|| ApiError::bad_input("Upload-Offset", "Required: where this chunk starts, in bytes."))?;
    let length = header_u64(&headers, "Upload-Length")?;
    let want = sha_header(&headers)?;
    let bytes = read_body(req, CHUNK_MAX).await?;
    if bytes.is_empty() {
        return Err(ApiError::bad_input("body", "Send the chunk's bytes."));
    }
    let seer = v.clone();
    let (done, out) = with_jobs(&app, move |app, all| {
        let one = all.chunk_lock(&chunk_key(&id, k));
        let mut held = one.lock().unwrap_or_else(|e| e.into_inner());
        let j = seen_job(&all.lock(), &seer, &id)?;
        if j.status != "uploading" {
            return Err(ApiError::conflict(
                "not_uploading",
                format!("This import is {}; it takes no chunks.", j.status),
            ));
        }
        let part = j.parts().get(k).cloned().ok_or_else(|| ApiError::not_found("no_such_file"))?;
        if length.is_some_and(|l| l != part.bytes_total) {
            return Err(ApiError::invalid("Upload-Length", &format!("This upload is {} bytes.", part.bytes_total)));
        }
        let wrong = |at: u64| {
            ApiError::new(409, "wrong_offset", format!("The upload is at byte {at}; send from there."))
                .with("offset", at)
                .header(http::HeaderName::from_static("upload-offset"), &at.to_string())
        };
        if offset != part.uploaded_bytes {
            return Err(wrong(part.uploaded_bytes));
        }
        if Sha256::digest(&bytes).as_slice() != want {
            return Err(ApiError::new(
                422,
                "checksum_mismatch",
                "The chunk does not match its SHA-256. Send it again.",
            )
            .with_fields(Map::from_iter([("Upload-SHA256".to_string(), json!("Does not match the bytes sent."))])));
        }
        if offset + bytes.len() as u64 > part.bytes_total {
            return Err(ApiError::invalid("body", "More bytes than the upload's length."));
        }
        let rec = match &mut *held {
            Some(rec) => rec,
            slot => {
                let dir = folder(app, &j.id);
                std::fs::create_dir_all(&dir).map_err(|e| ApiError::server(format!("the import's folder: {e}")))?;
                all.upload_opens.fetch_add(1, Ordering::Relaxed);
                let rec = app
                    .vault
                    .records(&dir.join(backup_file(k)), &label(&j.id, &backup_file(k)))
                    .map_err(|e| ApiError::server(format!("opening the upload: {e}")))?;
                slot.insert(rec)
            }
        };
        // the job as it is now (another file's chunk may have changed it meanwhile), with this file at `len`
        let put = |len: u64| -> ApiResult<(Job, bool)> {
            let mut st = all.lock();
            let j = st.jobs.get_mut(&id).ok_or_else(|| ApiError::not_found("no_such_import"))?;
            // (abandoned meanwhile: a new import took its place)
            if j.status != "uploading" {
                return Err(ApiError::conflict(
                    "not_uploading",
                    format!("This import is {}; it takes no chunks.", j.status),
                ));
            }
            j.active_ms = app.now();
            if j.files.is_empty() {
                j.uploaded_bytes = len;
            } else if let Some(p) = j.files.get_mut(k) {
                p.uploaded_bytes = len;
                j.uploaded_bytes = j.files.iter().map(|p| p.uploaded_bytes).sum();
            }
            j.bytes_read = j.uploaded_bytes;
            let done = j.status == "uploading" && j.uploaded_bytes == j.bytes_total;
            if done {
                j.status = "checking".into();
                j.pass = 1;
                j.bytes_read = 0;
            }
            save(app, j)?;
            Ok((j.clone(), done))
        };
        if rec.plain_len() != part.uploaded_bytes {
            // what is on disk is what counts (a write the job's record missed: killed between a chunk's append and
            // its job's save). Whole so, the import goes on to its check as when its last chunk is stored
            let at = rec.plain_len();
            if at == part.bytes_total {
                *held = None;
            }
            let (j, done) = put(at)?;
            if done {
                spawn_check(app, &j.id)?;
            }
            return Ok((done.then(|| j.id.clone()), Err(wrong(at))));
        }
        if let Err(e) = rec.append(&bytes) {
            // opened again for the next chunk, which cuts off whatever this write left
            *held = None;
            return Err(ApiError::server(format!("storing the chunk: {e}")));
        }
        if all.lose_chunk_save.swap(false, Ordering::SeqCst) {
            *held = None;
            return Err(ApiError::server("killed after the chunk was stored, before its job was saved (a test)"));
        }
        let len = rec.plain_len();
        if len == part.bytes_total {
            // this file is whole; no more chunks come for it
            *held = None;
        }
        let (j, done) = put(len)?;
        if done {
            spawn_check(app, &j.id)?;
        }
        let mut out = view_of(all, &seer, &j);
        if let Value::Object(m) = &mut out {
            m.insert("offset".into(), json!(len));
        }
        Ok((done.then(|| j.id.clone()), Ok(out)))
    })
    .await?;
    match done {
        Some(id) => {
            v.audit(
                &app,
                "import-uploaded",
                Some(&target("import", None, &id)),
                "Uploaded the whole file; checking it.",
            )
            .await?
        }
        // a chunk on its way: the upload's entries are `import-created` and, once whole, `import-uploaded`
        None if out.is_ok() => v.mark_audited(),
        None => {}
    }
    Ok(Json(out?))
}

/// The uploaded file read back in order: from the sealed records it arrived in (a thread reads them; at most a few
/// records wait), or from its pack once compaction packed it. The same bytes either way.
struct Backup {
    rx: std::sync::mpsc::Receiver<io::Result<Vec<u8>>>,
    buf: Vec<u8>,
    pos: usize,
    packed: Option<Box<kept::Reader>>,
}

impl Read for Backup {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if let Some(p) = &mut self.packed {
            return p.read(out);
        }
        while self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(Ok(b)) => {
                    self.buf = b;
                    self.pos = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn opener(app: &AppState, id: &str) -> impl FnMut() -> io::Result<Backup> + use<> {
    opener_of(app, id, 0)
}

/// Opens file `k` of the import.
fn opener_of(app: &AppState, id: &str, k: usize) -> impl FnMut() -> io::Result<Backup> + use<> {
    let (vault, path, label) = (app.vault.clone(), folder(app, id).join(backup_file(k)), label(id, &backup_file(k)));
    move || {
        let (tx, rx) = std::sync::mpsc::sync_channel::<io::Result<Vec<u8>>>(4);
        // the upload as it arrived wins while it is there; without it, its pack
        let mut r = match vault.records_read(&path, &label) {
            Ok(r) => r,
            Err(e) if e.is_not_found() && kept::packed_path(&path).exists() => {
                let packed = kept::Reader::open(&vault, &kept::packed_path(&path), &kept::packed_label(&label))?;
                return Ok(Backup { rx, buf: Vec::new(), pos: 0, packed: Some(Box::new(packed)) });
            }
            Err(e) => return Err(io::Error::other(e.to_string())),
        };
        std::thread::Builder::new().name("import-read".into()).spawn(move || {
            let r2 = r.read_all(|rec| tx.send(Ok(rec.to_vec())).map_err(|_| io::Error::other("the reader stopped")));
            if let Err(e) = r2 {
                let _ = tx.send(Err(e));
            }
        })?;
        Ok(Backup { rx, buf: Vec::new(), pos: 0, packed: None })
    }
}

/// Compaction's step for the kept uploads: every upload of an import that is over (`done`, `failed`) is packed
/// ([`kept::pack`]: written beside it, read back and compared, renamed into place, and only then is the upload
/// removed). Uploads still arriving and imports not yet over are not touched; an upload that is packed already
/// (gzip, xz, zip) stays as it was uploaded.
///
/// Whether an import is over is read from its job on the disk (a state an import never leaves), so the step works
/// after a restart before anyone opened the imports. A discard and this step never work in one import's folder at
/// the same time: each holds the import's lock while it does, and a discard first asks a pack under way to stop,
/// which it does after the block it is on.
pub struct KeptStep {
    all: Arc<Imports>,
    dir: PathBuf,
    vault: Arc<vault::Vault>,
}

/// The uploads in an import's folder, by their names as uploaded (`backup`, `backup.1` ...), whichever form is there.
fn kept_names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        let base = name.strip_suffix(".pack.tmp").or_else(|| name.strip_suffix(".pack")).unwrap_or(&name);
        let numbered =
            base.strip_prefix("backup.").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if (base == "backup" || numbered) && !names.iter().any(|n| n == base) {
            names.push(base.to_string());
        }
    }
    names.sort();
    names
}

/// Whether every uploaded file of an import is still kept, as uploaded or packed.
fn upload_kept(app: &AppState, j: &Job) -> bool {
    let names = kept_names(&folder(app, &j.id));
    (0..j.parts().len()).all(|k| names.contains(&backup_file(k)))
}

impl KeptStep {
    /// The imports that are over, by what their jobs on the disk say.
    fn over(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for d in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let id = d.file_name().to_string_lossy().into_owned();
            let Ok(Some(raw)) = self.vault.read_file(&d.path().join("job"), &label(&id, "job")) else { continue };
            let Ok(j) = serde_json::from_slice::<Job>(&raw) else { continue };
            // what the server knows now counts too (a job saved a moment ago)
            let unfinished = j.unfinished() || self.all.lock().jobs.get(&id).is_some_and(Job::unfinished);
            if !unfinished {
                ids.push(id);
            }
        }
        ids.sort();
        ids
    }

    fn left_as_uploaded(&self, label: &str) -> bool {
        self.all.as_uploaded.lock().unwrap_or_else(|e| e.into_inner()).contains(label)
    }
}

impl engine::compact::Step for KeptStep {
    fn name(&self) -> &'static str {
        "imports"
    }

    fn dir(&self) -> PathBuf {
        self.dir.clone()
    }

    fn pending(&self) -> u64 {
        let mut n = 0;
        for id in self.over() {
            let dir = self.dir.join(&id);
            let waiting = |f: &&String| dir.join(f).exists() && !self.left_as_uploaded(&label(&id, f));
            n += kept_names(&dir).iter().filter(waiting).count() as u64;
        }
        n
    }

    fn run(&self, next: &dyn Fn() -> bool, done: &dyn Fn()) -> engine::compact::StepDone {
        let mut out = engine::compact::StepDone::default();
        let stop_at = *self.all.kept_stop.lock().unwrap_or_else(|e| e.into_inner());
        for id in self.over() {
            let packing = self.all.packing_of(&id);
            let _held = packing.lock.lock().unwrap_or_else(|e| e.into_inner());
            let dir = self.dir.join(&id);
            // discarded while this waited: its folder is gone, or going
            if packing.discarded.load(Ordering::SeqCst) || !dir.join("job").exists() {
                continue;
            }
            for file in kept_names(&dir) {
                let label = label(&id, &file);
                if self.left_as_uploaded(&label) {
                    continue;
                }
                let gave_way = std::cell::Cell::new(false);
                let stop = || {
                    if packing.discarded.load(Ordering::SeqCst) {
                        return true;
                    }
                    gave_way.set(next());
                    gave_way.get()
                };
                match kept::pack(
                    &self.vault,
                    &dir.join(&file),
                    &label,
                    &kept::Options { stop_at, ..kept::Options::new(&stop) },
                ) {
                    Ok(kept::Outcome::Packed { .. }) => {
                        out.units += 1;
                        done();
                    }
                    Ok(kept::Outcome::AsUploaded) => {
                        self.all.as_uploaded.lock().unwrap_or_else(|e| e.into_inner()).insert(label);
                    }
                    Ok(kept::Outcome::Nothing) => {}
                    Ok(kept::Outcome::Stopped) if gave_way.get() => {
                        out.stopped = true;
                        return out;
                    }
                    // discarded meanwhile: the rest of its files go with it
                    Ok(kept::Outcome::Stopped) => break,
                    Err(kept::Error::TestStop) => {
                        out.stopped = true;
                        return out;
                    }
                    Err(e @ kept::Error::Damaged { .. }) => out.problems.push(e.to_string()),
                    Err(e) => out.problems.push(format!("{label}: {e}")),
                }
            }
        }
        out
    }
}

/// Puts a finished pass's outcome into the job (unless it was discarded meanwhile).
fn finish(app: &AppState, all: &Imports, id: &str, f: impl FnOnce(&mut Job)) {
    let mut st = all.lock();
    let read = st.ended(id).map(|l| l.read.load(Ordering::Relaxed) / l.reads.max(1));
    if let Some(j) = st.jobs.get_mut(id) {
        j.bytes_read = read.unwrap_or(j.bytes_read).min(j.bytes_total);
        f(j);
        if let Err(e) = save(app, j) {
            tracing::warn!("import {id}: {}", e.message);
        }
    }
}

/// Ends a pass whose thread panics (a fault in it): its import fails and no longer counts as running, also when it was
/// discarded meanwhile, so what waits for the imports to end (a restart, a move, the start-up pass) goes on. A pass
/// that ends by itself is not touched.
struct Ends {
    app: AppState,
    all: Arc<Imports>,
    id: String,
}

impl Drop for Ends {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        tracing::error!("import {}: a fault in the import itself ended it", self.id);
        let now = self.app.now();
        finish(&self.app, &self.all, &self.id, |j| {
            j.fail(now, "internal_error", "A fault in the import itself ended it. What it stored is kept.".into());
        });
    }
}

/// Whether the upload is TeslaFi's export (its first CSV's header; only the start of the file is read).
fn sniff_of(app: &AppState, id: &str) -> io::Result<import::teslafi::Sniff> {
    import::teslafi::sniff(opener(app, id)()?)
}

/// The first bytes of the upload (to tell a zip from a TeslaMate backup).
fn head_of(app: &AppState, id: &str) -> io::Result<Vec<u8>> {
    let mut r = opener(app, id)()?;
    let mut head = vec![0u8; 4];
    let mut got = 0;
    while got < head.len() {
        match r.read(&mut head[got..])? {
            0 => break,
            n => got += n,
        }
    }
    head.truncate(got);
    Ok(head)
}

/// The files of an import of several, each opened when it is its turn, its reads counted into `live`.
fn several_files(
    app: &AppState,
    id: &str,
    parts: &[Part],
    live: &Live,
) -> im::TeslafiFiles<im::Counted<Backup>, impl Iterator<Item = io::Result<(String, im::Counted<Backup>)>> + use<>> {
    let (app, id, live) = (app.clone(), id.to_string(), live.clone());
    let names: Vec<String> = parts.iter().map(|p| p.name.clone()).collect();
    im::TeslafiFiles::Several(names.into_iter().enumerate().map(move |(k, name)| {
        let mut open = im::counted(opener_of(&app, &id, k), live.read.clone(), live.stop.clone());
        open().map(|r| (name, r))
    }))
}

/// Where a CAN export's pass keeps a log too big for memory while it is read (sealed; removed after).
fn spool_of(app: &AppState, id: &str) -> PathBuf {
    folder(app, id).join("spool")
}

/// What a CAN import of the account `who` may pair ([`can::Pass::may_pair`]): the keys of the cars it sees as an
/// admin, asked anew for each key, so a right taken away (or the account) counts at once. `None` for an import of a
/// server that did not keep the account: it pairs as it did there.
fn may_pair(app: &AppState, who: Option<accounts::AccountId>) -> Option<can::MayPair> {
    let (id, app) = (who?, app.clone());
    Some(Arc::new(move |car: model::CarId| {
        app.accounts.account(id).is_some_and(|a| a.role == accounts::Role::Admin)
            && app.accounts.car_access(id).is_ok_and(|cars| cars.allows(car))
    }))
}

/// Starts the check of a whole upload in the background.
fn spawn_check(app: &AppState, id: &str) -> ApiResult<()> {
    let all = imports(app)?;
    let e = app.service::<Engine>()?;
    let (compression, parts, by) =
        all.lock().jobs.get(id).map(|j| (j.compression.clone(), j.parts(), j.by)).unwrap_or_default();
    let live = Live::new(2);
    all.lock().live.insert(id.to_string(), live.clone());
    let (app, id) = (app.clone(), id.to_string());
    tokio::task::spawn_blocking(move || {
        let _ends = Ends { app: app.clone(), all: all.clone(), id: id.clone() };
        all.panics();
        let head = head_of(&app, &id);
        let zip = head.as_ref().is_ok_and(|h| import::zip::is_zip(h));
        let teslafi = head.is_ok() && sniff_of(&app, &id).is_ok_and(|s| s != import::teslafi::Sniff::Other);
        enum Outcome {
            Tm(Result<im::Checked, import::Error>),
            Tf(Result<im::Checked, import::Error>),
            Can(Result<Value, can::CanImportError>),
            Failed(&'static str, String),
        }
        // several files: TeslaFi's, read as one; anything else is imported on its own
        let several = parts.len() > 1;
        let not_teslafi = || {
            (1..parts.len()).find(|&k| {
                !import::teslafi::sniff(match opener_of(&app, &id, k)() {
                    Ok(r) => r,
                    Err(_) => return true,
                })
                .is_ok_and(|s| s != import::teslafi::Sniff::Other)
            })
        };
        let r = match head {
            Err(err) => Outcome::Failed("read_failed", format!("reading the upload: {err}")),
            Ok(_) if several && !teslafi => Outcome::Failed(
                "one_file_only",
                format!(
                    "{} is not TeslaFi's export. Several files are taken for TeslaFi's monthly CSVs only; a TeslaMate \
                     backup or a CAN export is imported on its own: upload it alone.",
                    parts[0].name
                ),
            ),
            Ok(_) if several => match not_teslafi() {
                Some(k) => Outcome::Failed(
                    "not_a_teslafi_export",
                    format!(
                        "{} is not one of TeslaFi's CSV files (or a zip of them). Upload TeslaFi's files only, or a \
                         TeslaMate backup on its own.",
                        parts[k].name
                    ),
                ),
                None => {
                    if let Some(l) = all.lock().live.get_mut(&id) {
                        l.reads = 1;
                    }
                    Outcome::Tf(im::teslafi_check_files(
                        &e,
                        several_files(&app, &id, &parts, &live),
                        &TeslafiSettings::default(),
                    ))
                }
            },
            Ok(_) if teslafi => {
                if let Some(l) = all.lock().live.get_mut(&id) {
                    l.reads = 1;
                }
                let mut open = im::counted(opener(&app, &id), live.read.clone(), live.stop.clone());
                Outcome::Tf(
                    open()
                        .map_err(import::Error::Io)
                        .and_then(|r| im::teslafi_check(&e, r, &TeslafiSettings::default())),
                )
            }
            Ok(_) if zip => {
                if let Some(l) = all.lock().live.get_mut(&id) {
                    l.reads = 1;
                }
                let mut open = im::counted(opener(&app, &id), live.read.clone(), live.stop.clone());
                let pass = can::Pass {
                    store: false,
                    spool: spool_of(&app, &id),
                    gate: None,
                    stop: live.stop.clone(),
                    may_pair: may_pair(&app, by),
                    ..can::Pass::default()
                };
                Outcome::Can(can::guarded(|| {
                    open().map_err(can::CanImportError::from).and_then(|r| can::check(&e, r, &pass))
                }))
            }
            Ok(_) if compression == "zip" => Outcome::Failed(
                "unreadable",
                "This file is not a zip. For a TeslaMate backup upload the .sql (or .sql.gz, .sql.xz) itself; from \
                 TeslaFi, its CSV files (one, or several in a .zip); from Sentry Six Manager, its CAN export bundle \
                 (.zip) as it was downloaded."
                    .into(),
            ),
            Ok(_) => {
                let open = im::counted(opener(&app, &id), live.read.clone(), live.stop.clone());
                Outcome::Tm(im::check(&e, open))
            }
        };
        // (a check cut by the server stopping is checked again at the next start)
        if live.stop.load(Ordering::Relaxed) || e.is_stopping() {
            all.lock().ended(&id);
            return;
        }
        let now = app.now();
        finish(&app, &all, &id, |j| {
            let fail = |j: &mut Job, code: &str, message: String| {
                j.status = "failed".into();
                j.finished_ms = Some(now);
                j.error = Some(JobError { code: code.into(), message });
            };
            match r {
                Outcome::Tm(Ok(c)) => {
                    j.kind = Some(KIND_TESLAMATE.into());
                    j.status = "ready".into();
                    j.checked_ms = Some(now);
                    j.bytes_read = j.bytes_total;
                    j.cars = c
                        .cars
                        .into_iter()
                        .map(|car| {
                            let matched = first_match(&car);
                            CarRow { car, matched }
                        })
                        .collect();
                    j.report = Some(c.report);
                }
                Outcome::Tm(Err(err)) => {
                    j.kind = Some(KIND_TESLAMATE.into());
                    let (code, message) = im::error_of(&err);
                    fail(j, code, message);
                }
                Outcome::Tf(Ok(c)) => {
                    j.kind = Some(KIND_TESLAFI.into());
                    j.status = "ready".into();
                    j.checked_ms = Some(now);
                    j.bytes_read = j.bytes_total;
                    j.cars = c
                        .cars
                        .into_iter()
                        .map(|car| {
                            let matched = first_match(&car);
                            CarRow { car, matched }
                        })
                        .collect();
                    j.report = Some(c.report);
                }
                Outcome::Tf(Err(err)) => {
                    j.kind = Some(KIND_TESLAFI.into());
                    let (code, message) = im::error_of(&err);
                    fail(j, code, message);
                }
                Outcome::Can(Ok(report)) => {
                    j.kind = Some(KIND_CAN.into());
                    j.status = "ready".into();
                    j.checked_ms = Some(now);
                    j.bytes_read = j.bytes_total;
                    j.cars = Vec::new();
                    j.report = Some(report);
                }
                Outcome::Can(Err(err)) => {
                    j.kind = Some(KIND_CAN.into());
                    let (code, message) = can::error_of(&err);
                    fail(j, code, message);
                }
                Outcome::Failed(code, message) => fail(j, code, message),
            }
        });
    });
    Ok(())
}

async fn discard(State(app): State<AppState>, Admin(v): Admin, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let (id2, seer) = (id.clone(), v.clone());
    let (name, status) = with_jobs(&app, move |app, all| {
        // (before anything is told to stop: not an import this account may not know of)
        seen_job(&all.lock(), &seer, &id2)?;
        // compaction packing one of its files stops at its next block and lets go of the folder
        let packing = all.packing_of(&id2);
        packing.discarded.store(true, Ordering::SeqCst);
        let _folder = packing.lock.lock().unwrap_or_else(|e| e.into_inner());
        // a chunk being stored finishes first, of any of its files (it would put the job, or the folder, back), and
        // none is stored until the job is gone
        let files = all.lock().jobs.get(&id2).map_or(1, |j| j.parts().len());
        let locks: Vec<_> = (0..files).map(|k| all.chunk_lock(&chunk_key(&id2, k))).collect();
        let mut held: Vec<_> = locks.iter().map(|l| l.lock().unwrap_or_else(|e| e.into_inner())).collect();
        let mut st = all.lock();
        let j = st.jobs.remove(&id2).ok_or_else(|| ApiError::not_found("no_such_import"))?;
        if let Some(l) = st.live.remove(&id2) {
            // its thread goes on until its next batch or read (or to its end): counted as running until then
            l.stop.store(true, Ordering::Relaxed);
            st.discarded.insert(id2.clone());
        }
        drop(st);
        for h in &mut held {
            **h = None;
        }
        all.forget_chunks(&j.id);
        let _ = std::fs::remove_dir_all(folder(app, &j.id));
        all.packing.lock().unwrap_or_else(|e| e.into_inner()).remove(&j.id);
        Ok((j.name, j.status))
    })
    .await?;
    let summary = format!("Discarded the import {name} ({status}). History already imported stays.");
    v.audit(&app, "import-discarded", Some(&target("import", None, &id)), &summary).await?;
    Ok(Json(json!({ "deleted": true, "id": id, "status": status })))
}

/// The car an earlier run of this import made for the imported car `tm` (cut part way), while that car is here: the
/// cut run's rows are on it whatever the imported car is matched to now.
fn made_car(app: &AppState, j: &Job, tm: i64) -> Option<model::CarId> {
    j.made.get(&tm).copied().filter(|id| app.car_exists(*id))
}

/// The car here an imported car is matched to, as an id (not `new`, left out or held).
fn matched_car(m: Option<&str>) -> Option<&str> {
    m.filter(|m| !matches!(*m, "new" | "leave_out" | WITH | NEEDS_CAR))
}

/// The car here two imported cars go on, `(car, first, second)`, if any (one car here takes at most one imported
/// car; rows that need a car may go to one that has another's). The car an earlier run of this import made for an
/// imported car (cut part way) holds some of its rows, so that imported car claims it as a match to it would, whatever
/// it is matched to now (`new`, that car, or left out).
fn twice_matched(app: &AppState, j: &Job) -> Option<(String, i64, i64)> {
    let mut seen: HashMap<String, i64> = HashMap::new();
    for c in j.cars.iter().filter(|c| !c.car.needs_car) {
        let made = made_car(app, j, c.car.tm_car).map(crate::ids::car);
        let to = matched_car(c.matched.as_deref()).filter(|m| made.as_deref() != Some(*m)).map(str::to_string);
        for m in made.into_iter().chain(to) {
            if let Some(other) = seen.insert(m.clone(), c.car.tm_car) {
                return Some((m, other, c.car.tm_car));
            }
        }
    }
    None
}

/// An imported car an earlier run of this import made a car for (cut part way) but now matched to another car here
/// or set to wait for a car (rows without a VIN), `(imported car, made car, its match)`, if any: its rows would be on
/// both cars. Only `new`, left out or the made car itself go on (a car joined to another can't be matched again).
fn made_elsewhere(app: &AppState, j: &Job) -> Option<(i64, String, String)> {
    j.cars.iter().find_map(|c| {
        let made = crate::ids::car(made_car(app, j, c.car.tm_car)?);
        let to = c.matched.as_deref().filter(|m| !matches!(*m, "new" | "leave_out" | WITH) && *m != made)?;
        Some((c.car.tm_car, made, to.to_string()))
    })
}

/// Whether a message to `v` may name the car here `id` (as text, `c7`): only when the account sees it (an account
/// never learns the id of a car it can't see, such as one a cut run made for another admin).
fn names(v: &crate::ctx::Viewer, id: &str) -> bool {
    crate::ids::parse_car(id).is_some_and(|c| v.sees(c))
}

fn car_rows(j: &Job) -> Vec<Value> {
    j.cars
        .iter()
        .filter(|c| c.matched.as_deref() != Some(WITH))
        .map(|c| {
            json!({
                "tm_car": c.car.tm_car.to_string(),
                "name": c.car.name,
                "vin_prefix": c.car.vin_prefix,
                "drives": c.car.drives,
                "charges": c.car.charges,
                "first_ms": c.car.first_ms,
                "last_ms": c.car.last_ms,
                "match": c.matched,
                "suggested": c.car.suggested.map(crate::ids::car),
                "needs_car": c.car.needs_car,
                "rows": c.car.rows,
                "odometer_km": match (c.car.first_odo_km, c.car.last_odo_km) {
                    (Some(a), Some(b)) => json!([a.round(), b.round()]),
                    _ => Value::Null,
                },
            })
        })
        .collect()
}

fn checked(j: &Job) -> ApiResult<()> {
    if j.cars.is_empty() && matches!(j.status.as_str(), "uploading" | "checking") {
        return Err(ApiError::conflict(
            "not_checked",
            "The cars are known once the whole file is uploaded and checked.",
        ));
    }
    Ok(())
}

async fn cars(State(app): State<AppState>, Admin(v): Admin, Path(id): Path<String>, q: Params) -> ApiResult<Response> {
    q.wants_csv()?;
    with_jobs(&app, move |_, all| {
        let j = seen_job(&all.lock(), &v, &id)?;
        checked(&j)?;
        let items = car_rows(&shown_to(&v, &j));
        crate::csv::answer(&q, "import-cars", json!({ "import": j.id, "items": items, "next": null }))
    })
    .await
}

/// A TeslaMate car number, as text or a number.
fn tm_car(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

/// `PUT /imports/{import}/cars` `{ items: [{ tm_car, match }] }`: changes only the cars it names.
async fn match_cars(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["items"])?;
    let Some(Value::Array(items)) = body.get("items") else {
        return Err(ApiError::bad_input("items", "Send { items: [{ tm_car, match }] }."));
    };
    // each match, a car checked against the account as every car of a body is
    let mut wanted: Vec<(i64, String)> = Vec::new();
    for (i, x) in items.iter().enumerate() {
        let Value::Object(m) = x else { return Err(ApiError::bad_input(&format!("items.{i}"), "Must be an object.")) };
        let one = JsonBody(m.clone());
        one.only(&["tm_car", "match"])
            .map_err(|_| ApiError::bad_input(&format!("items.{i}"), "Only tm_car and match."))?;
        let tm = tm_car(m.get("tm_car"))
            .ok_or_else(|| ApiError::bad_input(&format!("items.{i}.tm_car"), "A TeslaMate car number."))?;
        let word = match m.get("match") {
            Some(Value::String(s)) if s == "new" || s == "leave_out" || s == NEEDS_CAR => s.clone(),
            Some(Value::String(_)) => match one.car(&app, &v, "match") {
                Ok(Some(c)) => crate::ids::car(c),
                Ok(None) | Err(_) => {
                    return Err(ApiError::invalid(&format!("items.{i}.match"), "A car id, \"new\" or \"leave_out\"."));
                }
            },
            _ => return Err(ApiError::bad_input(&format!("items.{i}.match"), "A car id, \"new\" or \"leave_out\".")),
        };
        wanted.push((tm, word));
    }
    let summary = format!(
        "Matched imported cars: {}.",
        wanted.iter().map(|(t, m)| format!("{t} -> {m}")).collect::<Vec<_>>().join(", ")
    );
    let seer = v.clone();
    let out = with_jobs(&app, move |app, all| {
        // read, changed, saved and put back under the one lock, so another change (a match, a start, a discard) comes
        // before it or after it, never in between
        let mut st = all.lock();
        let mut j = seen_job(&st, &seer, &id)?;
        checked(&j)?;
        if !matches!(j.status.as_str(), "checking" | "ready") {
            return Err(ApiError::conflict(
                "not_matchable",
                format!("This import is {}; cars can't be matched now.", j.status),
            ));
        }
        for (i, (tm, m)) in wanted.iter().enumerate() {
            let Some(c) = j.cars.iter().find(|c| c.car.tm_car == *tm) else {
                return Err(ApiError::invalid(&format!("items.{i}.tm_car"), "Not a car in this file."));
            };
            if c.matched.as_deref() == Some(WITH) {
                return Err(ApiError::invalid(
                    &format!("items.{i}.tm_car"),
                    "Its rows go with another car of the file: match that one.",
                ));
            }
            if m == NEEDS_CAR && !c.car.needs_car {
                return Err(ApiError::invalid(&format!("items.{i}.match"), "Only rows without a VIN wait for a car."));
            }
        }
        for (tm, m) in &wanted {
            if let Some(c) = j.cars.iter_mut().find(|c| c.car.tm_car == *tm) {
                c.matched = Some(m.clone());
            }
        }
        // one car here takes at most one imported car (rows that need a car may go to one that has another's)
        if let Some((m, other, tm)) = twice_matched(app, &j) {
            let i = wanted.iter().position(|(t, _)| *t == tm || *t == other).unwrap_or(0);
            let words = if names(&seer, &m) {
                format!("Car {m} is already matched to imported car {other}.")
            } else {
                format!("Imported cars {other} and {tm} would go on one car: match each to a car of its own.")
            };
            return Err(ApiError::invalid(&format!("items.{i}.match"), &words));
        }
        // an imported car whose cut run made its car goes on that car again (or is left out), never on a second one
        if let Some((tm, made, _)) = made_elsewhere(app, &j) {
            let i = wanted.iter().position(|(t, _)| *t == tm).unwrap_or(0);
            let made = if names(&seer, &made) { format!("car {made}") } else { "a car".to_string() };
            return Err(ApiError::invalid(
                &format!("items.{i}.match"),
                &format!(
                    "Imported car {tm} already has rows on {made}, made by a stopped run: match it new or leave it out."
                ),
            ));
        }
        j.active_ms = app.now();
        save(app, &j)?;
        st.jobs.insert(j.id.clone(), j.clone());
        drop(st);
        Ok(json!({ "import": j.id, "items": car_rows(&shown_to(&seer, &j)), "next": null }))
    })
    .await?;
    let iid = out["import"].as_str().unwrap_or_default().to_string();
    v.audit(&app, "import-cars", Some(&target("import", None, &iid)), &summary).await?;
    Ok(Json(out))
}

/// `POST /imports/{import}/start` `{ currency?, time_zone?, distance_unit?, temperature_unit? }` (the last three for
/// a TeslaFi import only).
async fn start(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["currency", "time_zone", "distance_unit", "temperature_unit"])?;
    let currency = currency_code(&body)?;
    let time_zone = body.str("time_zone")?.map(|z| z.trim().to_string()).filter(|z| !z.is_empty());
    if time_zone.as_deref().is_some_and(|z| !import::teslafi::valid_time_zone(z)) {
        return Err(ApiError::invalid("time_zone", "An IANA time zone such as Europe/Berlin."));
    }
    let distance_unit = match body.str("distance_unit")? {
        None => None,
        Some(w) => Some(
            import::teslafi::Distance::from_word(w).ok_or_else(|| ApiError::invalid("distance_unit", "mi or km."))?,
        ),
    };
    let temperature_unit = match body.str("temperature_unit")? {
        None => None,
        Some(w) => Some(
            import::teslafi::Temperature::from_word(w)
                .ok_or_else(|| ApiError::invalid("temperature_unit", "c or f."))?,
        ),
    };
    let tf = TeslafiSettings { distance_unit, temperature_unit, time_zone };
    let e = app.service::<Engine>()?;
    let seer = v.clone();
    let (out, name) = with_jobs(&app, move |app, all| {
        let all2 = imports(app)?;
        // looked at and claimed under the one lock: of two starts at once the second finds it importing, a match made
        // meanwhile is in it or comes after it, and the start-up repair (which takes the lock to begin) waits for it
        let mut st = all.lock();
        let mut j = seen_job(&st, &seer, &id)?;
        startable(&st, &j, "ready")?;
        if !j.is_teslafi() && tf != TeslafiSettings::default() {
            let field = if tf.time_zone.is_some() {
                "time_zone"
            } else if tf.distance_unit.is_some() {
                "distance_unit"
            } else {
                "temperature_unit"
            };
            return Err(ApiError::invalid(field, "Only for a TeslaFi import."));
        }
        if j.is_can() {
            drop(st);
            let j = start_can(app, all, e, &id, "ready", Some(seer.id()))?;
            return Ok((view_of(all, &seer, &j), j.name));
        }
        // (a match to a car this account does not see is none to it: it chooses one, or an admin who sees that car
        // starts the import)
        if shown_to(&seer, &j).cars.iter().any(|c| c.matched.is_none()) {
            return Err(ApiError::conflict(
                "cars_unmatched",
                "Match every imported car first (a car, new, or leave out).",
            ));
        }
        // one car here takes at most one imported car (as PUT /cars checks: a job matched before, or by an older
        // server's suggestion, is checked again here)
        if let Some((m, other, tm)) = twice_matched(app, &j) {
            let m = if names(&seer, &m) { format!("Car {m}") } else { "One car".to_string() };
            return Err(ApiError::conflict(
                "cars_unmatched",
                format!("{m} is matched to imported cars {other} and {tm}: match each to a car of its own."),
            ));
        }
        if let Some((tm, made, to)) = made_elsewhere(app, &j) {
            let to = if to == NEEDS_CAR {
                "set to wait for a car".to_string()
            } else if names(&seer, &to) {
                format!("matched to car {to}")
            } else {
                "matched to another car".to_string()
            };
            let made = if names(&seer, &made) { format!("car {made}") } else { "a car".to_string() };
            return Err(ApiError::conflict(
                "cars_unmatched",
                format!(
                    "Imported car {tm} is {to} but already has rows on {made}, made by a stopped run: match it new or \
                     leave it out."
                ),
            ));
        }
        let mut m = im::Matches { hold_import: Some(j.id.clone()), ..im::Matches::default() };
        for c in &j.cars {
            if let Some(to) = c.car.joins.filter(|_| c.matched.as_deref() == Some(WITH)) {
                m.joins.insert(c.car.tm_car, to);
                continue;
            }
            match c.matched.as_deref() {
                Some("leave_out") => m.leave_out.push(c.car.tm_car),
                Some(NEEDS_CAR) => m.hold.push(c.car.tm_car),
                Some("new") => {
                    // the car an earlier run of this import made (cut part way): its rows go on it again, not on
                    // another new car (no other car of the file is matched to it: `twice_matched`)
                    m.to.insert(c.car.tm_car, made_car(app, &j, c.car.tm_car));
                }
                Some(car) => {
                    let id = crate::ids::parse_car(car).filter(|c| app.car_exists(*c)).ok_or_else(|| {
                        ApiError::conflict(
                            "cars_unmatched",
                            format!("Car {car} is no longer here: match that car again."),
                        )
                    })?;
                    m.to.insert(c.car.tm_car, Some(id));
                }
                None => {}
            }
        }
        // (no TeslaFi or TeslaMate import starts while the start-up repair of TeslaFi times runs, nor into a car whose
        // repair is stored: both write the rows and the import state it moves)
        if all.repairing.load(Ordering::SeqCst) || job_cars(&j).into_iter().any(|c| e.teslafi_utc_pending(c)) {
            return Err(repairing_now());
        }
        // a zone the start says only as the check's default did, a zone that reads as UTC (the Import page fills its
        // box with the check's zone: a job an older server checked keeps UTC, its default, which reads a car's local
        // times hours off) is no choice: the import reads each car where it was, as an import saying none does
        let mut tf = tf;
        if j.is_teslafi() && default_utc(j.report.as_ref(), tf.time_zone.as_deref()) {
            tf.time_zone = None;
        }
        j.status = "importing".into();
        j.pass = 2;
        j.error = None;
        j.bytes_read = 0;
        if j.is_teslafi() {
            j.teslafi = Some(tf.clone());
        } else {
            j.currency.clone_from(&currency);
        }
        save(app, &j)?;
        let live = Live::new(if j.is_teslafi() { 1 } else { 2 });
        st.jobs.insert(j.id.clone(), j.clone());
        st.live.insert(j.id.clone(), live.clone());
        drop(st);
        let (app2, id2) = (app.clone(), j.id.clone());
        let tables_before: Vec<CarRow> =
            j.cars.iter().filter(|c| c.matched.as_deref() != Some(WITH)).cloned().collect();
        let teslafi = j.is_teslafi();
        let parts = j.parts();
        // (ended between two batches of rows too, not only at its next read: a TeslaFi run reads its whole file first)
        m.stop = Some(live.stop.clone());
        // each car made kept in the job at once, before any row goes on it (a discarded job keeps nothing)
        let (app3, id3, all3) = (app.clone(), j.id.clone(), all2.clone());
        m.on_made = Some(im::MadeHook(Arc::new(move |tm_car, car| {
            let mut st = all3.lock();
            let Some(j) = st.jobs.get_mut(&id3) else { return Ok(()) };
            j.made.insert(tm_car, car);
            save(&app3, j).map_err(|e| e.message)
        })));
        tokio::task::spawn_blocking(move || {
            let _ends = Ends { app: app2.clone(), all: all2.clone(), id: id2.clone() };
            // (noted before its first row is stored: cut off, the next start looks at the cars)
            let brought = all2.brought.fetch_add(1, Ordering::SeqCst) + 1;
            let looked = engine::foreign::look_again(e.db()).unwrap_or_else(|x| {
                tracing::warn!("import {id2}: noting that its rows are to be checked: {x}");
                false
            });
            let mut open = im::counted(opener(&app2, &id2), live.read.clone(), live.stop.clone());
            let pairs: Vec<(BackupCar, Value)> =
                tables_before.iter().map(|c| (c.car.clone(), json!(c.matched))).collect();
            let mut went: BTreeMap<i64, model::CarId> = BTreeMap::new();
            let mut note = |cars: &[import::CarReport]| {
                // (rows held for a car to be chosen are on a stand-in car far above any real one)
                went = cars
                    .iter()
                    .filter_map(|c| c.car.filter(|id| *id < 0xFE00_0000).map(|id| (c.tm_car_id, id)))
                    .collect();
            };
            let r = if teslafi && parts.len() > 1 {
                im::teslafi_run_files(&e, several_files(&app2, &id2, &parts, &live), &m, &tf).map(|done| {
                    note(&done.cars);
                    im::teslafi_report_json(&done.report, &done.cars, &pairs, true)
                })
            } else if teslafi {
                open().map_err(import::Error::Io).and_then(|r| im::teslafi_run(&e, r, &m, &tf)).map(|done| {
                    note(&done.cars);
                    im::teslafi_report_json(&done.report, &done.cars, &pairs, true)
                })
            } else {
                im::run(&e, open, &m, currency).map(|done| {
                    note(&done.cars);
                    im::report_json(&done.report, &done.cars, &pairs, true)
                })
            };
            all2.held();
            all2.panics();
            // cut by its stop or the server stopping, between two batches with rows left: the job stays `importing`,
            // which the next start makes `ready` (interrupted), never `failed`. A run that ended (its last batch
            // written before the stop came) is saved `done` as any: thrown away, it would be run again for nothing
            if r.is_err() && (live.stop.load(Ordering::Relaxed) || e.is_stopping()) {
                all2.lock().ended(&id2);
                return;
            }
            let mut cars: std::collections::BTreeSet<model::CarId> = went.values().copied().collect();
            cars.extend(all2.lock().jobs.get(&id2).map(job_cars).into_iter().flatten());
            check_imported(&app2, &all2, &e, cars, looked, brought);
            let now = app2.now();
            let lots = engine::rehome::held_of_import(e.db(), &id2).unwrap_or_default();
            finish(&app2, &all2, &id2, |j| match r {
                Ok(report) => {
                    j.status = "done".into();
                    j.finished_ms = Some(now);
                    j.bytes_read = j.bytes_total;
                    j.report = Some(report);
                    j.holds = lots.iter().map(lot_view).collect();
                    j.rehomed = REHOME_VERSION;
                    j.went = went;
                }
                Err(err) => {
                    let (code, message) = im::error_of(&err);
                    j.status = "failed".into();
                    j.finished_ms = Some(now);
                    j.error = Some(JobError { code: code.into(), message });
                }
            });
        });
        let view = view_of(all, &seer, &j);
        Ok((view, j.name))
    })
    .await?;
    let iid = out["id"].as_str().unwrap_or_default().to_string();
    v.audit(&app, "import-started", Some(&target("import", None, &iid)), &format!("Started importing {name}.")).await?;
    Ok(Json(out))
}

/// The `currency` of a body: three letters, as capitals.
fn currency_code(body: &JsonBody) -> ApiResult<Option<String>> {
    let currency = body.str("currency")?.map(|c| c.trim().to_ascii_uppercase());
    if currency.as_deref().is_some_and(|c| c.len() != 3 || !c.chars().all(|x| x.is_ascii_uppercase())) {
        return Err(ApiError::invalid("currency", "A currency code such as EUR."));
    }
    Ok(currency)
}

/// `GET /imports/{import}/currency`: [`currency_view`].
async fn currency(State(app): State<AppState>, Admin(v): Admin, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    with_jobs(&app, move |app, all| {
        let j = seen_job(&all.lock(), &v, &id)?;
        Ok(Json(currency_view(app, &v, &j)?))
    })
    .await
}

/// Whether an import takes a currency once it is done: a TeslaMate backup's.
fn takes_currency(j: &Job) -> bool {
    j.status == "done" && !j.is_can() && !j.is_teslafi()
}

/// `{ import, currency, charges, working }`: what an import's TeslaMate costs are in (null: not known), how many
/// charges on its cars (those `v` sees) came with a cost and have none of it for want of a currency, and whether
/// they are being put in.
fn currency_view(app: &AppState, v: &crate::ctx::Viewer, j: &Job) -> ApiResult<Value> {
    let e = app.service::<Engine>()?;
    let (mut known, mut charges) = (j.currency.clone(), 0);
    if takes_currency(j) {
        for car in job_cars(j).into_iter().filter(|c| v.sees_existing(app, *c)) {
            let x = engine::importer::without_currency(&e, car).map_err(ApiError::server)?;
            charges += x.charges;
            known = known.or(x.known);
        }
    }
    Ok(json!({ "import": j.id, "currency": known, "charges": charges, "working": j.currency_due }))
}

/// `POST /imports/{import}/currency` `{ currency }`: what a done TeslaMate import's costs and place prices are in, when
/// its start did not say. A cost or price typed here, or one the import has already, is never written over.
async fn set_currency(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["currency"])?;
    let currency =
        currency_code(&body)?.ok_or_else(|| ApiError::bad_input("currency", "A currency code such as EUR."))?;
    let (seer, cur) = (v.clone(), currency.clone());
    let (out, j) = with_jobs(&app, move |app, all| {
        let j = {
            let mut st = all.lock();
            let mut j = seen_job(&st, &seer, &id)?;
            if !takes_currency(&j) {
                return Err(ApiError::conflict(
                    "not_ready",
                    "Only a TeslaMate import that is done takes its currency.",
                ));
            }
            // (the costs in the one it has are never written over: another would only be said, not true)
            if j.currency.as_ref().is_some_and(|c| *c != cur) {
                return Err(ApiError::conflict("not_ready", "This import has its currency already."));
            }
            if !job_cars(&j).into_iter().all(|c| seer.sees(c)) {
                return Err(ApiError::new(
                    403,
                    "not_allowed",
                    "Only an admin who sees every car of this import can say its currency.".to_string(),
                ));
            }
            j.currency = Some(cur);
            j.currency_due = true;
            save(app, &j)?;
            st.jobs.insert(j.id.clone(), j.clone());
            j
        };
        let out = currency_view(app, &seer, &j)?;
        let app2 = app.clone();
        tokio::task::spawn_blocking(move || {
            // (none once the history is stopping: the next start does it)
            let Ok(Some(_writer)) = app2.history_writer() else { return };
            price_due(&app2);
        });
        Ok((out, j))
    })
    .await?;
    let said = format!("Costs and place prices of the import {} are in {currency}.", j.name);
    v.audit(&app, "import-currency", Some(&target("import", None, &j.id)), &said).await?;
    Ok(Json(out))
}

/// Puts in the costs and place prices of the TeslaMate imports told their currency once they were done, noted in each
/// job until it is through: a stop part way leaves the rest to the next start.
fn price_due(app: &AppState) {
    let (Ok(all), Ok(e)) = (imports(app), app.service::<Engine>()) else { return };
    let _one = all.pricing.lock().unwrap_or_else(|e| e.into_inner());
    let due: Vec<Job> = all.lock().jobs.values().filter(|j| j.currency_due).cloned().collect();
    for j in due {
        let Some(currency) = j.currency.as_deref() else { continue };
        if let Err(x) = price_import(app, &e, &j, currency) {
            tracing::warn!("import {}: its costs in {currency}: {x}", j.id);
            continue;
        }
        let mut st = all.lock();
        // (discarded meanwhile: nothing to note)
        if let Some(job) = st.jobs.get_mut(&j.id).filter(|k| k.currency == j.currency) {
            job.currency_due = false;
            if let Err(x) = save(app, job) {
                tracing::warn!("import {}: {}", j.id, x.message);
            }
        }
    }
}

/// The costs of an import's charges (from the rows stored), then the prices of its places (from its kept upload), in
/// `currency`. An error is one worth trying again at the next start.
fn price_import(app: &AppState, e: &Engine, j: &Job, currency: &str) -> Result<(), String> {
    for car in job_cars(j).into_iter().filter(|c| app.car_exists(*c)) {
        let n = engine::importer::price_teslamate_charges(e, car, currency).map_err(|x| x.to_string())?;
        tracing::info!(car, "import {}: {n} charges given their cost in {currency}", j.id);
    }
    if !upload_kept(app, j) {
        return Ok(());
    }
    let mut open = opener(app, &j.id);
    let read = || open().map(|inner| UntilStopped { inner, engine: e });
    match engine::importer::price_teslamate_places(e, read, currency) {
        Ok(n) => tracing::info!("import {}: {n} places given their price in {currency}", j.id),
        Err(x) if e.is_stopping() || matches!(x, import::Error::Sink(_)) => return Err(x.to_string()),
        Err(x) => tracing::warn!("import {}: its places' prices could not be read again: {x}", j.id),
    }
    Ok(())
}

/// A kept upload read until the server stops (the stop would else wait for the whole file).
struct UntilStopped<'a, R> {
    inner: R,
    engine: &'a Engine,
}

impl<R: Read> Read for UntilStopped<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.engine.is_stopping() {
            return Err(io::Error::other("the server is stopping"));
        }
        self.inner.read(buf)
    }
}

/// `409 not_ready` unless the import stands at `was` and no pass of it runs (asked under the lock that then claims it).
fn startable(st: &Jobs, j: &Job, was: &str) -> ApiResult<()> {
    if j.status != was || st.live.contains_key(&j.id) {
        return Err(ApiError::conflict(
            "not_ready",
            format!("This import is {}; it can start once the whole file is checked.", j.status),
        ));
    }
    Ok(())
}

/// Pass 2 of a CAN export: each log checked, stored and judged as an upload is (a run started again skips what an
/// earlier one stored). `was`: `ready` for a start by hand (by the account `starter`), `importing` for one a restart
/// cut off.
fn start_can(
    app: &AppState,
    all: &Imports,
    e: Arc<Engine>,
    id: &str,
    was: &str,
    starter: Option<accounts::AccountId>,
) -> ApiResult<Job> {
    let all2 = imports(app)?;
    if all.fail_starts.load(Ordering::SeqCst) {
        return Err(ApiError::server("saving the import: refused for the test"));
    }
    let live = Live::watched(app.now());
    let j = {
        let mut st = all.lock();
        let mut j = st.jobs.get(id).cloned().ok_or_else(|| ApiError::not_found("no_such_import"))?;
        startable(&st, &j, was)?;
        if was == "ready" {
            // (started by hand: the restarts it may take by itself are counted from here)
            j.resumes = 0;
            j.active_ms = app.now();
        }
        if starter.is_some() {
            j.started_by = starter;
        }
        j.status = "importing".into();
        j.pass = 2;
        j.error = None;
        j.bytes_read = 0;
        save(app, &j)?;
        st.jobs.insert(j.id.clone(), j.clone());
        st.live.insert(j.id.clone(), live.clone());
        j
    };
    tracing::info!("import {}: CAN import started (resumed {} times)", j.id, j.resumes);
    let (app2, id2) = (app.clone(), j.id.clone());
    let may_pair = may_pair(app, j.started_by.or(j.by));
    spawn_watchdog(app, &all2, &j.id);
    tokio::task::spawn_blocking(move || {
        let _ends = Ends { app: app2.clone(), all: all2.clone(), id: id2.clone() };
        let gate = all2.gate.get().cloned();
        let pass = can::Pass {
            store: true,
            spool: spool_of(&app2, &id2),
            gate: gate.as_ref(),
            stop: live.stop.clone(),
            progress: live.progress.clone().unwrap_or_default(),
            may_pair,
            ..can::Pass::default()
        };
        let mut open = im::counted(opener(&app2, &id2), live.read.clone(), live.stop.clone());
        let r = can::guarded(|| open().map_err(can::CanImportError::from).and_then(|r| can::run(&e, r, &pass)));
        all2.held();
        let _ = std::fs::remove_dir_all(spool_of(&app2, &id2));
        // stopped, or cut by the server stopping (its engine no longer stores nor decodes): the job stays `importing`,
        // which the next start starts again (or, once too often, fails). Stopped by the watchdog, it is `failed`
        // (`stalled`) already. A run that ended before the stop came is saved `done` as any, unless it was discarded.
        // The server closes the write gate (`restarting`) before it tells the imports to stop and the engine that it
        // is stopping: a run waiting at the gate then ends at once with the gate's refusal, its own stop not yet set.
        // A closed gate is the server going away all the same (a stop, a restart, a switch or a move): cut off too
        let gate_closed = gate.as_ref().is_some_and(|g| g.closed().is_some());
        let stopped = live.stop.load(Ordering::Relaxed) || e.is_stopping() || gate_closed;
        if let Err(x) = &r {
            tracing::info!("import {id2}: CAN import stopped: {x}");
        }
        if stopped && (r.is_err() || !all2.lock().jobs.contains_key(&id2)) {
            // discarded: its folder went with it (unless the spool came back meanwhile: then it goes now)
            if !all2.lock().jobs.contains_key(&id2) {
                let _ = std::fs::remove_dir(folder(&app2, &id2));
            }
            all2.lock().ended(&id2);
            return;
        }
        let now = app2.now();
        finish(&app2, &all2, &id2, |j| match r {
            Ok(report) => {
                j.status = "done".into();
                j.finished_ms = Some(now);
                j.bytes_read = j.bytes_total;
                j.report = Some(report);
            }
            Err(err) => {
                let (code, message) = can::error_of(&err);
                j.status = "failed".into();
                j.finished_ms = Some(now);
                j.error = Some(JobError { code: code.into(), message });
            }
        });
    });
    Ok(j)
}

/// Looks at a running CAN import every [`Imports::watch_every`] until it no longer runs ([`watch_once`]).
fn spawn_watchdog(app: &AppState, all: &Arc<Imports>, id: &str) {
    let (app, all, id) = (app.clone(), all.clone(), id.to_string());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(all.watch_every()).await;
            let (app, all, id) = (app.clone(), all.clone(), id.clone());
            let on = tokio::task::spawn_blocking(move || watch_once(&app, &all, &id)).await;
            if !matches!(on, Ok(true)) {
                return;
            }
        }
    });
}

/// One look of the watchdog at the running CAN import `id`: moved on since the last look (an entry read, a log
/// stored, one of its logs taken by the engine), noted (`progress_ms`, the server's clock, shown); not for
/// [`STALL_MS`], it is told to stop and fails (`stalled`), which gives the import slot back at once (its thread ends
/// at its next step). Not for [`STALL_MS`] is told by [`stalled`]. `false` once it no longer runs.
fn watch_once(app: &AppState, all: &Imports, id: &str) -> bool {
    let now = app.now();
    let mut st = all.lock();
    let Some(l) = st.live.get(id).cloned() else { return false };
    let Some(p) = l.progress.clone() else { return false };
    let saw = (p.moves(), l.read.load(Ordering::Relaxed));
    {
        let mut seen = l.seen.lock().unwrap_or_else(|e| e.into_inner());
        if *seen != saw {
            *seen = saw;
            l.progress_ms.store(now, Ordering::Relaxed);
            l.quiet_looks.store(0, Ordering::Relaxed);
            return true;
        }
    }
    let looks = l.quiet_looks.fetch_add(1, Ordering::Relaxed) + 1;
    let since = l.progress_ms.load(Ordering::Relaxed);
    let every_ms = all.watch_every().as_millis() as u64;
    if !stalled(looks, every_ms, now, since) {
        return true;
    }
    let Some(j) = st.jobs.get_mut(id).filter(|j| j.status == "importing") else { return false };
    let phase = p.phase().as_str();
    let quiet_s = now.saturating_sub(since).max(looks.saturating_mul(every_ms)) / 1000;
    tracing::warn!("import {id}: no progress for {quiet_s} s ({phase}), stopped as stalled");
    l.stop.store(true, Ordering::Relaxed);
    j.fail(
        now,
        "stalled",
        format!(
            "The import did not move on for over {} minutes (it was {}), so it was stopped. The logs it stored are \
             kept: start a new import of the same file to import the rest.",
            STALL_MS / 60_000,
            phase.replace('_', " ")
        ),
    );
    if let Err(e) = save(app, j) {
        tracing::warn!("import {id}: {}", e.message);
    }
    false
}

/// Whether a run the watchdog saw not move on for `looks` looks in a row (each `every_ms` apart on the monotonic
/// clock), last moved at `since` by the server's clock, which reads `now`, is stalled: at least [`STALL_LOOKS`] looks,
/// and [`STALL_MS`] gone by the looks themselves or by the server's clock. The looks decide at the watchdog's own pace
/// ([`WATCH_EVERY`], [`STALL_LOOKS`] of which make [`STALL_MS`]): the wall clock jumps (WSL2 sets it right in steps
/// after the host slept), and a jump forward alone never fails a run in a quiet wait, nor does one back delay it. Only
/// a test's faster looks leave the server's clock to decide.
fn stalled(looks: u64, every_ms: u64, now: u64, since: u64) -> bool {
    looks >= STALL_LOOKS && (looks.saturating_mul(every_ms) >= STALL_MS || now.saturating_sub(since) >= STALL_MS)
}

/// Whether an admin may know of a lot: it came off and went to no car the admin does not see (an admin limited to some
/// cars is never told of another car's rows, by a list, an answer or an error). `GET /import-holds` lists only these;
/// the POSTs answer any other lot as one that does not exist.
fn lot_seen(v: &crate::ctx::Viewer, h: &engine::rehome::Held) -> bool {
    // (off a car that was removed since: whoever saw not every car may never have seen that one)
    (!h.off_removed || v.sees_every_car()) && [h.from_car, h.to_car].into_iter().flatten().all(|c| v.sees(c))
}

/// A lot of rows that waits for a car, as `/imports` and `/import-holds` write it.
fn lot_view(h: &engine::rehome::Held) -> Value {
    let mut x = json!({
        "hold": h.id,
        "import": h.import,
        "tm_car": h.tm_car.map(|t| t.to_string()),
        "name": h.name,
        "source": h.source.site().map(model::ImportSite::word),
        "status": h.status,
        "why": h.why,
        "from_car": h.from_car.map(crate::ids::car),
        "to_car": h.to_car.map(crate::ids::car),
        "rows": h.held.rows,
        "drives": h.held.drives,
        "charges": h.held.charges,
        "first_ms": h.held.first_ms,
        "last_ms": h.held.last_ms,
        "odometer_km": match (h.first_odo_km, h.last_odo_km) {
            (Some(a), Some(b)) => json!([a.round(), b.round()]),
            _ => Value::Null,
        },
    });
    if h.off_removed {
        x["off_removed"] = json!(true);
    }
    x
}

/// A move as `/imports` lists it: where the rows went (`to_car` a car, or null with `hold`: they wait for one).
fn move_view(e: &Engine, m: &engine::rehome::Move, kind: &str) -> Value {
    let name = |c: Option<model::CarId>| c.and_then(|c| e.db().car(c).ok().flatten()).map(|c| c.name);
    json!({
        "kind": kind,
        "at_ms": m.at_ms,
        "from_car": m.from_car.map(crate::ids::car),
        "from_name": name(m.from_car),
        "to_car": m.to_car.map(crate::ids::car),
        "to_name": name(m.to_car),
        "hold": m.held,
        "rows": m.moved.rows,
        "drives": m.moved.drives,
        "charges": m.moved.charges,
        "owner_entries": m.moved.owner_entries,
        "first_ms": m.moved.first_ms,
        "last_ms": m.moved.last_ms,
    })
}

/// The sentence of a move's audit entry.
fn move_said(e: &Engine, m: &engine::rehome::Move, why: &str) -> String {
    let name = |c: model::CarId| e.db().car(c).ok().flatten().map_or_else(|| crate::ids::car(c), |c| c.name);
    let what = m.moved.words();
    let owner = match m.moved.owner_entries {
        0 => String::new(),
        n => format!(
            ", with the {n} cost{} and purpose{} entered on them",
            if n == 1 { "" } else { "s" },
            if n == 1 { "" } else { "s" }
        ),
    };
    match (m.from_car, m.to_car) {
        (Some(f), Some(t)) => format!("Moved {what}{owner} from {} to {}: {why}.", name(f), name(t)),
        (Some(f), None) => format!("Moved {what}{owner} off {} to wait for a car: {why}.", name(f)),
        (None, Some(t)) => format!("Gave {what} that waited for a car to {}.", name(t)),
        (None, None) => format!("Moved {what}: {why}."),
    }
}

/// `GET /import-holds`: every lot of imported rows that waits for a car (or waited), oldest first, each with the one
/// car its rows fit by odometer and time (`suggest`: `{ car, why: "odometer" }`, else null). Nothing is assigned by it.
/// An admin limited to some cars gets only the lots of no car or of its cars.
async fn holds(State(app): State<AppState>, Admin(v): Admin, q: Params) -> ApiResult<Response> {
    q.wants_csv()?;
    let e = app.service::<Engine>()?;
    let items = app
        .blocking(move |app| {
            let held = engine::rehome::held_all(e.db()).map_err(|x| ApiError::server(x.to_string()))?;
            // an admin limited to some cars is never told of another: no lot that came off or went to a car it does
            // not see (its id, name, odometer and dates are that car's), and no such car suggested
            let sees = |c: model::CarId| v.sees_existing(app, c);
            let fits = engine::rehome::suggest_cars(&e, &sees).map_err(|x| ApiError::server(x.to_string()))?;
            Ok(held
                .iter()
                .filter(|h| lot_seen(&v, h))
                .map(|h| {
                    let mut v = lot_view(h);
                    v["suggest"] = match fits.get(&h.id) {
                        Some(c) => json!({ "car": crate::ids::car(*c), "why": "odometer" }),
                        None => Value::Null,
                    };
                    v
                })
                .collect::<Vec<_>>())
        })
        .await?;
    crate::csv::answer(&q, "import-holds", json!({ "items": items, "next": null }))
}

/// `POST /import-holds/{hold}` `{ match: car | "new" | "ignore" | "wait" }`: gives the lot's rows a car (a new one,
/// named as the rows are, with `new`), leaves them aside (`ignore`: kept, not shown in any car) or takes them back to
/// wait (`wait`). A car's rows that moved are rebuilt with it.
async fn assign_hold(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(hold): Path<String>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["match"])?;
    let word = body.req_str("match")?.to_string();
    let to = match word.as_str() {
        "new" | "ignore" | "wait" => None,
        _ => Some(
            body.car(&app, &v, "match")?
                .ok_or_else(|| ApiError::invalid("match", "A car id, \"new\", \"ignore\" or \"wait\"."))?,
        ),
    };
    let e = app.service::<Engine>()?;
    let all = imports(&app)?;
    let (e2, h2, v2) = (e.clone(), hold.clone(), v.clone());
    let (lot, mv) = with_jobs(&app, move |app, all| {
        let _one = hold_changes();
        let db = e2.db();
        let h = engine::rehome::held(db, &h2)
            .map_err(|x| ApiError::server(x.to_string()))?
            .filter(|h| lot_seen(&v2, h))
            .ok_or_else(|| ApiError::not_found("no_such_hold"))?;
        if h.status == "assigned" {
            return Err(ApiError::conflict("already_assigned", "These rows went to a car already."));
        }
        if !matches!(word.as_str(), "ignore" | "wait") {
            none_hidden(app, &e2, &v2, std::slice::from_ref(&h2))?;
            times_busy(&e2, to)?;
        }
        let mv = match (word.as_str(), to) {
            ("ignore" | "wait", _) => {
                engine::rehome::set_ignored(db, &h2, word == "ignore").map_err(|x| ApiError::server(x.to_string()))?;
                None
            }
            (_, car) => {
                let car = match car {
                    Some(c) => c,
                    None => {
                        let name =
                            h.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "Imported car".into());
                        engine::rehome::new_car(&e2, &name).map_err(|x| ApiError::server(x.to_string()))?
                    }
                };
                let teslafi = h.source == model::Source::Teslafi;
                if teslafi {
                    look_again(all, &e2);
                }
                let m = engine::rehome::assign(&e2, &h2, car).map_err(assign_failed)?;
                if teslafi {
                    look_again(all, &e2);
                }
                if let Err(x) = e2.rebuild_because(
                    engine::Scope::car(car),
                    engine::jobs::What::WHOLE,
                    engine::versions::Cause::import_moved(),
                    true,
                ) {
                    tracing::warn!("rebuild after a move: {x}");
                }
                Some(m)
            }
        };
        let lot = engine::rehome::held(db, &h2).map_err(|x| ApiError::server(x.to_string()))?.unwrap_or(h);
        // the import it came from lists it as it is now, and the move
        if let Some(id) = lot.import.clone() {
            let mut st = all.lock();
            if let Some(j) = st.jobs.get_mut(&id) {
                j.holds = engine::rehome::held_of_import(db, &id).unwrap_or_default().iter().map(lot_view).collect();
                if let Some(m) = &mv {
                    j.moves.push(move_view(&e2, m, "assigned"));
                }
                // (under the lock: a discard meanwhile would have its job put back)
                save(app, j)?;
            }
        }
        if mv.is_some() && lot.source == model::Source::Teslafi {
            remember_soon(app, all);
        }
        Ok((lot, mv))
    })
    .await?;
    drop(all);
    let target = target("import-hold", None, &hold);
    match &mv {
        Some(m) => {
            let said = move_said(&e, m, "an admin chose their car");
            v.audit(&app, "import-rows-moved", None, &said).await?;
        }
        None => {
            let said = if lot.status == "ignored" {
                format!("Left aside {} that wait for a car (kept).", lot.held.words())
            } else {
                format!("Took back {} to wait for a car.", lot.held.words())
            };
            v.audit(&app, "import-rows-ignored", Some(&target), &said).await?;
        }
    }
    Ok(Json(json!({ "hold": lot_view(&lot), "move": mv.as_ref().map(|m| move_view(&e, m, "assigned")) })))
}

/// Most lots one bulk change takes.
const MOST_LOTS: usize = 1000;

/// One change of lots at a time (one lot or many): what a request checks (a lot not given a car yet, the car it
/// fits) holds until its moves are done, so two admins or two tabs never give one lot twice.
static HOLD_CHANGES: Mutex<()> = Mutex::new(());

fn hold_changes() -> std::sync::MutexGuard<'static, ()> {
    HOLD_CHANGES.lock().unwrap_or_else(|e| e.into_inner())
}

/// `403 not_allowed` when an admin of some cars would put on a car rows whose odometer fits only a car it does not
/// see (the list suggests no car for them to it): those rows are that car's, not its to take. No car is named.
fn none_hidden(app: &AppState, e: &Engine, v: &crate::ctx::Viewer, ids: &[String]) -> ApiResult<()> {
    if v.sees_every_car() {
        return Ok(());
    }
    let fits = engine::rehome::suggest_cars(e, &|_| true).map_err(|x| ApiError::server(x.to_string()))?;
    if ids.iter().any(|id| fits.get(id).is_some_and(|&c| !v.sees_existing(app, c))) {
        return Err(ApiError::new(
            403,
            "not_allowed",
            "The odometer of some of these rows fits a car this account does not see. An admin of every car can give \
             them a car.",
        ));
    }
    Ok(())
}

/// `POST /import-holds` `{ holds: [hold], match: car | "new" | "ignore" | "wait", suggested?: bool }`: [`assign_hold`]
/// for many lots at once. The checks are all or none (a lot that is not there, or went to a car already, stops it
/// before anything changes); with `suggested: true`, so is a lot whose rows do not now fit `match` alone (`409
/// not_suggested`, the fit weighed again as `GET /import-holds` weighs it, naming no car). One car takes them all (one
/// new car, named as the first lot's rows are, with `new`), rebuilt once; one audit entry tells the count. An admin
/// of some cars gets `403 not_allowed` for rows whose odometer fits only a car it does not see. A lot that fails while
/// the rows move stops the rest: those moved are kept, told in the audit log and on their imports, the car rebuilt
/// (the lot that failed may have put some of its rows on it: given that car again they are not doubled), and the
/// answer is `500 partly_moved` with `count` (no rollback: the store has no transaction). Only for `ignore` and
/// `wait`, one write a lot, does a first lot that fails change nothing (`500 server_error`). Once a lot is done, a
/// later step that fails (saving an import it came from, the audit entry) hides nothing: every step left is still
/// tried, and the answer is `500 partly_moved` with the count all the same.
async fn assign_holds(State(app): State<AppState>, Admin(v): Admin, body: JsonBody) -> ApiResult<Json<Value>> {
    body.only(&["holds", "match", "suggested"])?;
    let ids: Vec<String> = match body.get("holds") {
        Some(Value::Array(a)) if !a.is_empty() && a.len() <= MOST_LOTS => a
            .iter()
            .map(|x| x.as_str().map(String::from))
            .collect::<Option<_>>()
            .ok_or_else(|| ApiError::bad_input("holds", "Must be a list of lot ids."))?,
        _ => return Err(ApiError::bad_input("holds", &format!("Must be a list of 1 to {MOST_LOTS} lot ids."))),
    };
    if ids.iter().collect::<std::collections::BTreeSet<_>>().len() != ids.len() {
        return Err(ApiError::bad_input("holds", "Each lot may be named once."));
    }
    let word = body.req_str("match")?.to_string();
    let to = match word.as_str() {
        "new" | "ignore" | "wait" => None,
        _ => Some(
            body.car(&app, &v, "match")?
                .ok_or_else(|| ApiError::invalid("match", "A car id, \"new\", \"ignore\" or \"wait\"."))?,
        ),
    };
    let suggested = body.bool("suggested")?.unwrap_or(false);
    if suggested && to.is_none() {
        return Err(ApiError::invalid("suggested", "Only with a car in match."));
    }
    let e = app.service::<Engine>()?;
    let all = imports(&app)?;
    let e2 = e.clone();
    let word2 = word.clone();
    let v2 = v.clone();
    let (lots, mv, total, failed, mut later) = with_jobs(&app, move |app, all| {
        // the checks below hold until the last move is done
        let _one = hold_changes();
        let db = e2.db();
        let mut lots = Vec::with_capacity(ids.len());
        for id in &ids {
            let h = engine::rehome::held(db, id)
                .map_err(|x| ApiError::server(x.to_string()))?
                .filter(|h| lot_seen(&v2, h))
                .ok_or_else(|| ApiError::not_found("no_such_hold"))?;
            lots.push(h);
        }
        if lots.iter().any(|h| h.status == "assigned") {
            return Err(ApiError::conflict("already_assigned", "Some of these rows went to a car already."));
        }
        // the car each lot fits now, as the list weighs it for this admin (a car it does not see is never named)
        if suggested {
            let sees = |c: model::CarId| v2.sees_existing(app, c);
            let fits = engine::rehome::suggest_cars(&e2, &sees).map_err(|x| ApiError::server(x.to_string()))?;
            if ids.iter().any(|id| fits.get(id).copied() != to) {
                return Err(ApiError::conflict(
                    "not_suggested",
                    "The odometer of some of these rows no longer fits that car alone. Load the list again.",
                ));
            }
        }
        if !matches!(word2.as_str(), "ignore" | "wait") {
            none_hidden(app, &e2, &v2, &ids)?;
            times_busy(&e2, to)?;
        }
        // (before the first lot moves: a refusal changes nothing; a lot that cannot be read holds up no other: giving it
        // fails by itself, and is told)
        if let Some(c) = to {
            for id in &ids {
                if matches!(engine::rehome::in_the_way(db, id, c), Ok(true)) {
                    return Err(ApiError::conflict("rows_in_the_way", engine::rehome::OTHER_ROWS_THERE));
                }
            }
        }
        let mut total = engine::rehome::Moved::default();
        let mut moves = Vec::new();
        let mut car = None;
        if !matches!(word2.as_str(), "ignore" | "wait") {
            car = Some(match to {
                Some(c) => c,
                None => {
                    let name = lots
                        .first()
                        .and_then(|h| h.name.clone())
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| "Imported car".into());
                    engine::rehome::new_car(&e2, &name).map_err(|x| ApiError::server(x.to_string()))?
                }
            });
        }
        let teslafi = car.is_some() && lots.iter().any(|h| h.source == model::Source::Teslafi);
        if teslafi {
            look_again(all, &e2);
        }
        // a lot that fails stops the rest; those done before it stay done and are told below (no rollback: the
        // store has no transaction)
        let mut done = 0;
        let mut failed = None;
        for id in &ids {
            let r = match car {
                Some(c) => engine::rehome::assign(&e2, id, c).map(|m| {
                    total.add(&m.moved);
                    moves.push(m);
                }),
                None => engine::rehome::set_ignored(db, id, word2 == "ignore").map(drop),
            };
            if let Err(x) = r {
                tracing::error!("import-holds: lot {id} failed after {done} of {}: {x}", ids.len());
                failed = Some(done);
                break;
            }
            done += 1;
        }
        lots.truncate(done);
        if car.is_none() {
            for h in &lots {
                total.add(&h.held);
            }
        }
        // a lot that failed may have put some of its rows on the car before it stopped: rebuilt too
        if let Some(c) = car
            && (done > 0 || failed.is_some())
            && let Err(x) = e2.rebuild_because(
                engine::Scope::car(c),
                engine::jobs::What::WHOLE,
                engine::versions::Cause::import_moved(),
                true,
            )
        {
            tracing::warn!("rebuild after a move: {x}");
        }
        // each import the lots came from lists them as they are now, and the moves, saved once. Lots are done by now:
        // an import that can't be saved stops nothing (the next is still saved), its error is told with the count
        let mut later: Option<ApiError> = None;
        let mut touched: Vec<String> = lots.iter().filter_map(|h| h.import.clone()).collect();
        touched.sort();
        touched.dedup();
        for id in touched {
            let mut st = all.lock();
            if let Some(j) = st.jobs.get_mut(&id) {
                j.holds = engine::rehome::held_of_import(db, &id).unwrap_or_default().iter().map(lot_view).collect();
                for (h, m) in lots.iter().zip(&moves) {
                    if h.import.as_deref() == Some(id.as_str()) {
                        j.moves.push(move_view(&e2, m, "assigned"));
                    }
                }
                if let Err(x) = save(app, j) {
                    tracing::error!("import-holds: saving import {id} after {done} lots: {}", x.message);
                    later.get_or_insert(x);
                }
            }
        }
        if teslafi && done > 0 {
            look_again(all, &e2);
            remember_soon(app, all);
        }
        let now: Vec<Value> = ids[..done]
            .iter()
            .filter_map(|id| engine::rehome::held(db, id).ok().flatten())
            .map(|h| lot_view(&h))
            .collect();
        let mv = car.map(|c| engine::rehome::Move {
            from_car: None,
            to_car: Some(c),
            held: None,
            moved: total.clone(),
            at_ms: moves.last().map_or(0, |m| m.at_ms),
        });
        Ok((now, mv, total, failed, later))
    })
    .await?;
    drop(all);
    // ignore or wait whose first lot failed: one write a lot, so nothing changed, the error alone. With a car, a first
    // lot that failed may have put some rows on it (and `new` made the car): told below as any other failure.
    if failed == Some(0) && mv.is_none() {
        return Err(ApiError::server("import-holds: the first lot failed; nothing changed"));
    }
    let n = lots.len();
    let lots_said = format!("{n} lot{}", if n == 1 { "" } else { "s" });
    let what = total.words();
    let made = word == "new";
    let mut to_name = String::new();
    match &mv {
        Some(m) => {
            let to = m.to_car.and_then(|c| e.db().car(c).ok().flatten()).map_or_else(|| "a car".into(), |c| c.name);
            let new = if made { " (a new car, made for them)" } else { "" };
            let mut said = if n > 0 {
                format!("Gave {what} in {lots_said} that waited for a car to {to}{new}.")
            } else {
                format!("Gave no lot that waited for a car to {to}{new}: the first failed.")
            };
            if failed.is_some() {
                said.push_str(&format!(
                    " The lot it stopped at may have put some of its rows on {to}; given {to} again, they are not doubled."
                ));
            }
            to_name = to;
            if let Err(x) = v.audit(&app, "import-rows-moved", None, &said).await {
                tracing::error!("import-holds: the audit entry for {n} lots: {}", x.message);
                later.get_or_insert(x);
            }
        }
        None => {
            let said = if word == "ignore" {
                format!("Left aside {what} in {lots_said} that wait for a car (kept).")
            } else {
                format!("Took back {what} in {lots_said} to wait for a car.")
            };
            // the entry names the first lot; its words tell how many
            let first = lots.first().and_then(|l| l["hold"].as_str()).unwrap_or_default();
            if let Err(x) = v.audit(&app, "import-rows-ignored", Some(&target("import-hold", None, first)), &said).await
            {
                tracing::error!("import-holds: the audit entry for {n} lots: {}", x.message);
                later.get_or_insert(x);
            }
        }
    }
    // a lot that failed, or (every lot done) a later step that failed: what was done is told with its count
    if failed.is_some() || later.is_some() {
        let message = match (&mv, failed) {
            (None, Some(_)) => format!(
                "The server had a problem part way: {lots_said} of these were done and are kept; the rest are as they \
                 were. Load the list again and try the rest."
            ),
            (None, None) => format!(
                "The server had a problem once they were done: {lots_said} of these were done and are kept. Load the \
                 list again."
            ),
            (Some(_), _) => {
                let new = if made { format!(" A new car, {to_name}, was made for them.") } else { String::new() };
                let done = if n > 0 {
                    format!("{lots_said} of these went to {to_name} and stay there")
                } else {
                    "no lot went".into()
                };
                if failed.is_some() {
                    format!(
                        "The server had a problem part way: {done}.{new} The lot it stopped at may have put some of \
                         its rows on {to_name}; given {to_name} again, they are not doubled. Load the list again and \
                         give the rest."
                    )
                } else {
                    format!("The server had a problem once the rows moved: {done}.{new} Load the list again.")
                }
            }
        };
        return Err(ApiError::new(500, "partly_moved", message).with("count", n));
    }
    let mv = mv.as_ref().map(|m| move_view(&e, m, "assigned"));
    Ok(Json(json!({ "holds": lots, "count": n, "move": mv })))
}

/// Checks the rows of every done TeslaFi import against today's matching, once (in the background at start): each
/// import's kept files are read again (nothing is read into a car) and rows an earlier server put on the wrong car
/// are moved to the right one, or to wait for a car; without the files, a car's own odometer tells which imported
/// drives can't be its own. Nothing is deleted; each move is in the audit log (`import-rows-moved`, in the server's
/// name) and on the import; each car that lost or got rows is rebuilt.
pub fn spawn_rehome(app: &AppState) -> tokio::task::JoinHandle<()> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        // a server whose data moved away writes nothing
        if crate::moving::data_moved(&app) {
            return;
        }
        // it moves rows between cars and asks for their rebuilds: it holds a writer of the history throughout (a stop
        // waits for it, and it ends before its next import), none once the history is stopping (the next start does it)
        let Ok(Some(_writer)) = app.history_writer() else { return };
        if let Err(e) = rehome(&app) {
            tracing::warn!("checking imported rows' cars: {}", e.message);
        }
        // (before the times are repaired, which finds only stretches remembered; after it, for a car whose repair was
        // under way)
        if let Err(e) = remember_teslafi_stretches(&app) {
            tracing::warn!("remembering TeslaFi months again: {}", e.message);
        }
        if let Err(e) = repair_teslafi_times(&app) {
            tracing::warn!("dating TeslaFi rows read as UTC again: {}", e.message);
        }
        if let Err(e) = remember_teslafi_stretches(&app) {
            tracing::warn!("remembering TeslaFi months again: {}", e.message);
        }
        // (after the times are right: a row hours off may seem to come before the ones it is weighed against)
        let left = set_foreign_aside(&app).unwrap_or_else(|e| {
            tracing::warn!("looking for other cars' rows by the odometer: {}", e.message);
            None
        });
        if let Err(e) = put_back_teslafi_updates(&app) {
            tracing::warn!("putting back TeslaFi updates: {}", e.message);
        }
        if let Err(e) = put_back_teslamate_factors(&app) {
            tracing::warn!("reading TeslaMate's consumption factors: {}", e.message);
        }
        // (a currency told for an import and cut off by a stop)
        price_due(&app);
        // (after it: the costs a local TeslaMate's catch-ups brought since an import was told its currency)
        let Ok(e) = app.service::<Engine>() else { return };
        match e.price_caught_up_charges() {
            Ok(0) => {}
            Ok(n) => tracing::info!("{n} charges of a local TeslaMate given their cost"),
            // (the server stopped: the next start does the rest)
            Err(_) if e.is_stopping() => {}
            Err(x) => tracing::warn!("the costs of a local TeslaMate's charges: {x}"),
        }
        // (the cars a rebuild held off above, once each is made again: beside what follows, which must not wait for the
        // rebuild of another car)
        let later = left.map(|left| {
            let app = app.clone();
            tokio::task::spawn_blocking(move || set_foreign_aside_later(&app, left, false))
        });
        // (last: it waits for a rebuild of its car; the imports it compares with are put right by now)
        if let Err(e) = super::teslafi::repair_live_times(&app) {
            tracing::warn!("looking at the times of live TeslaFi data: {}", e.message);
        }
        // (the writer above is held until it ends too)
        if let Some(later) = later
            && let Err(x) = tokio::runtime::Handle::current().block_on(later)
        {
            tracing::warn!("looking for other cars' rows after a rebuild: {x}");
        }
    })
}

/// `409 import_running` for a TeslaFi or TeslaMate import asked to start while a start-up repair runs, or into a
/// car whose repair is stored (one a rebuild held off, or an error or a restart cut off: tried again every few
/// minutes, and at the next start).
fn repairing_now() -> ApiError {
    ApiError::conflict(
        "import_running",
        "The server is putting stored TeslaFi rows right: what an older version stored wrong (it tries again every few \
         minutes until it is done, and at each start), or rows just given a car. Start the import again once it is \
         done.",
    )
}

/// `409 import_running` while TeslaFi rows are being dated again ([`repair_teslafi_times`]) and the car's rows (`to`;
/// `None`: a new car) would be written: a held lot is not given a car meanwhile (its rows would land among the rows
/// the repair moves, and be taken off with them).
fn times_busy(e: &Engine, to: Option<model::CarId>) -> ApiResult<()> {
    if to.map_or_else(|| e.teslafi_utc_running(), |c| e.teslafi_utc_busy(c)) {
        return Err(ApiError::conflict("import_running", engine::import_rezone::TESLAFI_UTC_BUSY));
    }
    Ok(())
}

/// `409 import_running` for what the owner enters on an imported TeslaFi drive or charge (a purpose, a note, a cost)
/// while the car's TeslaFi rows are being dated again: the row is taken off and written again under a new id.
pub(crate) fn row_times_busy(app: &AppState, car: model::CarId, id: u64) -> ApiResult<()> {
    let e = app.service::<Engine>()?;
    if engine::importer::is_teslafi_id(id) && e.teslafi_utc_busy(car) {
        return Err(ApiError::conflict("import_running", engine::import_rezone::TESLAFI_UTC_BUSY));
    }
    Ok(())
}

/// A held lot that could not be given its car: `409 import_running` when TeslaFi rows were being dated again, `409
/// rows_in_the_way` when it would have replaced other rows of the car (nothing changed).
fn assign_failed(x: engine::Error) -> ApiError {
    let why = x.to_string();
    if why == engine::import_rezone::TESLAFI_UTC_BUSY {
        ApiError::conflict("import_running", why)
    } else if why == engine::rehome::OTHER_ROWS_THERE {
        ApiError::conflict("rows_in_the_way", why)
    } else {
        ApiError::server(why)
    }
}

impl Imports {
    /// Whether the start-up repair of TeslaFi times runs now ([`repair_teslafi_times`]).
    pub fn repairing(&self) -> bool {
        self.repairing.load(Ordering::SeqCst)
    }
}

/// How many times in a row the start-up pass tries a car's repair that failed with an error, and how long it waits
/// between (in all: the first and two more).
const REPAIR_TRIES: u32 = 3;
const REPAIR_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// How long the pass waits before it tries again a car a rebuild held off, or whose tries all failed (the imports
/// it holds back are let in meanwhile).
const REPAIR_LATER: std::time::Duration = std::time::Duration::from_secs(300);

/// The cars a job's rows went to (matched, made, as the run noted them, or given a lot of them that waited).
fn job_cars(j: &Job) -> std::collections::BTreeSet<model::CarId> {
    let given = j.holds.iter().filter(|h| h["status"] == "assigned");
    j.cars
        .iter()
        .filter_map(|c| c.matched.as_deref().and_then(crate::ids::parse_car))
        .chain(j.went.values().copied())
        .chain(j.made.values().copied())
        .chain(given.filter_map(|h| h["to_car"].as_str().and_then(crate::ids::parse_car)))
        .collect()
}

/// Rows of an import's file that are on a car here: those of these cars of the file (by their id in it).
#[derive(Debug, Clone, PartialEq)]
struct OnCar {
    mine: Vec<i64>,
    /// When the rows of the lots they came in are (none: matched to the car, the import put them on it).
    lots: Vec<(u64, u64)>,
    /// Only those that start in the lots' time (the others are on another car), not all of them.
    part: bool,
}

impl OnCar {
    /// Whether a row that starts then came in one of the lots.
    fn in_lots(&self, start_ms: u64) -> bool {
        self.lots.iter().any(|s| (s.0..=s.1).contains(&start_ms))
    }
}

/// The cars of an import's file matched to `car`, or that went to it when it ran.
fn matched_to(j: &Job, car: model::CarId) -> Vec<i64> {
    let me = crate::ids::car(car);
    let mine = |c: &&CarRow| c.matched.as_deref() == Some(me.as_str()) || j.went.get(&c.car.tm_car) == Some(&car);
    j.cars.iter().filter(mine).map(|c| c.car.tm_car).collect()
}

/// When the rows of a lot are.
fn lot_span(h: &engine::rehome::Held) -> Option<(u64, u64)> {
    h.held.first_ms.zip(h.held.last_ms)
}

/// Which rows of an import's file are on `car`: those of the cars matched to it, then those of its lots that waited for
/// a car and were given it (`lots`: [`engine::rehome::held_all`]), all of a car of the file when the import held them,
/// else (moved off another car first) those of the lot's time. A lot that names no car it left, of a car of the
/// file that is left out, was moved off a car that was removed since ([`scrub`]): the rest of that car's rows is not
/// `car`'s.
fn on_car(j: &Job, lots: &[engine::rehome::Held], car: model::CarId) -> Vec<OnCar> {
    let matched = OnCar { mine: matched_to(j, car), lots: Vec::new(), part: false };
    let mut whole = OnCar { mine: Vec::new(), lots: Vec::new(), part: false };
    let mut part = OnCar { mine: Vec::new(), lots: Vec::new(), part: true };
    let given = |h: &&engine::rehome::Held| h.status == "assigned" && h.to_car == Some(car);
    let left_out = |tm: i64| j.cars.iter().any(|c| c.car.tm_car == tm && c.matched.as_deref() == Some("leave_out"));
    for h in lots.iter().filter(given).filter(|h| h.import.as_deref() == Some(j.id.as_str())) {
        if let Some(tm) = h.tm_car {
            let to = if h.from_car.is_none() && !left_out(tm) { &mut whole } else { &mut part };
            to.mine.push(tm);
            to.lots.extend(lot_span(h));
        }
    }
    [matched, whole, part].into_iter().filter(|o| !o.mine.is_empty()).collect()
}

/// Of the rows an import put on another car: those that car's odometer showed not to be its own (moved off it into a
/// lot of no import) and `car` was given.
fn strays_on_car(j: &Job, lots: &[engine::rehome::Held], car: model::CarId) -> Vec<OnCar> {
    let mut by_car: BTreeMap<model::CarId, Vec<(u64, u64)>> = BTreeMap::new();
    for h in lots.iter().filter(|h| h.status == "assigned" && h.to_car == Some(car) && h.import.is_none()) {
        if let (Some(from), Some(span)) = (h.from_car.filter(|f| *f != car), lot_span(h))
            && h.source == job_source(j)
        {
            by_car.entry(from).or_default().push(span);
        }
    }
    let mut out = Vec::new();
    for (from, spans) in by_car {
        let meets = |c: &CarRow| {
            let at = c.car.first_ms.zip(c.car.last_ms);
            at.is_none_or(|(a, b)| spans.iter().any(|s| s.0 <= b && s.1 >= a))
        };
        let there = matched_to(j, from);
        let mine: Vec<i64> =
            j.cars.iter().filter(|c| there.contains(&c.car.tm_car) && meets(c)).map(|c| c.car.tm_car).collect();
        if !mine.is_empty() {
            out.push(OnCar { mine, lots: spans, part: true });
        }
    }
    out
}

/// The source an import's rows are stored as (not a CAN export's).
fn job_source(j: &Job) -> model::Source {
    if j.is_teslafi() { model::Source::Teslafi } else { model::Source::Teslamate }
}

fn utc_like(z: &str) -> bool {
    engine::tz::plain_utc(z) == "UTC"
}

/// Whether a TeslaFi start's zone (`said`) is only the check's default zone, one reading as UTC (see [`start`]).
fn default_utc(report: Option<&Value>, said: Option<&str>) -> bool {
    let Some(r) = report else { return false };
    let (name, from) = (r["time_zone"]["name"].as_str(), r["time_zone"]["from"].as_str());
    from == Some("default") && said.is_some_and(utc_like) && name.is_some_and(utc_like)
}

/// The zones an import's rows may have been read in: the one its report names (several when the repair of times gave
/// its stretches different ones), the one its start said, then the car's own when its owner set it. Each with where it
/// came from, as a stretch keeps it: none for one reading as UTC, which is how an older server kept a stretch read in
/// its default zone (the repair of times then still finds it).
fn zones_read(e: &Engine, j: &Job, car: model::CarId) -> Vec<(String, Option<String>)> {
    let said = j.report.as_ref().map_or(&Value::Null, |r| &r["time_zone"]);
    let from = said["from"].as_str().unwrap_or("setting");
    let mut all: Vec<(String, &str)> =
        said["name"].as_str().into_iter().flat_map(|n| n.split(", ")).map(|z| (z.to_string(), from)).collect();
    all.extend(j.teslafi.as_ref().and_then(|t| t.time_zone.clone()).map(|z| (z, "setting")));
    let car = e.db().car(car).ok().flatten();
    all.extend(car.as_ref().and_then(|c| c.typed_zone()).map(|z| (z.to_string(), "car")));
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    for (zone, from) in all {
        if import::teslafi::valid_time_zone(&zone) && !out.iter().any(|o| o.0 == zone) {
            let from = (!utc_like(&zone)).then(|| from.to_string());
            out.push((zone, from));
        }
    }
    out
}

/// Reads an import's kept files again for what `car`'s import state lost of the cars of the file `mine`, in each zone
/// they may have been read in until the rows the car holds are the ones they give.
fn remember_import(
    app: &AppState,
    e: &Engine,
    j: &Job,
    car: model::CarId,
    mine: &[i64],
) -> Result<engine::importer::Remembered, import::Error> {
    use engine::importer::{Remembered, teslafi_remember};
    let parts = j.parts();
    let live = Live::new(1);
    for (zone, from) in zones_read(e, j, car) {
        let tf = TeslafiSettings { time_zone: Some(zone), ..j.teslafi.clone().unwrap_or_default() };
        let (from, plan) = (from.as_deref(), replay_plan(j, car, mine));
        let found = if parts.len() > 1 {
            teslafi_remember(e, several_files(app, &j.id, &parts, &live), &tf, from, plan)?
        } else {
            let one = opener(app, &j.id)()?;
            let one = im::TeslafiFiles::<_, Vec<io::Result<(String, Backup)>>>::One(one);
            teslafi_remember(e, one, &tf, from, plan)?
        };
        if found != Remembered::Otherwise {
            return Ok(found);
        }
    }
    Ok(Remembered::Otherwise)
}

/// TeslaFi stretches a car's import state lacks, put into it at the start, once, and each time a lot of TeslaFi rows
/// that waited for a car is given one (the lot holds the rows only: until the import is read again for them the car
/// does not know these months, and the next one does not join on). An older server's TeslaMate import that
/// ran beside a TeslaFi one wrote back the state it had read before it, so the next month did not join on (a drive
/// over the month's end in two, the update between the two not listed). Each done import whose rows the car still
/// holds in no stretch remembered is read again from its kept files ([`engine::importer::teslafi_remember`]: rows
/// held already are left as they are, none is stored twice). Left alone, and said in the server's log: an import whose
/// files are not kept, one some rows of which were moved off the car, and one whose files give other rows than the car
/// holds. No TeslaFi or TeslaMate import starts while it writes. It is noted done once every import was looked at;
/// before that (a stop, an error, a car whose repair of times is stored) the next call or start looks again.
fn remember_teslafi_stretches(app: &AppState) -> ApiResult<()> {
    use engine::importer::{Remembered, TESLAFI_STRETCHES, teslafi_unremembered};
    let all = imports(app)?;
    let e = app.service::<Engine>()?;
    load(app, &all)?;
    // (one at a time: a lot given a car meanwhile asks for another look, [`look_again`])
    let _one = all.remembering.lock().unwrap_or_else(|e| e.into_inner());
    all.look_asked.store(false, Ordering::SeqCst);
    let given = all.lock().given;
    // (as the repair of times: a server no one has set up yet notes nothing)
    if app.accounts.needs_setup() && engine::rehome::car_ids(&e).map_err(ApiError::server)?.is_empty() {
        return Ok(());
    }
    if engine::rehome::done_once(e.db(), TESLAFI_STRETCHES).map_err(ApiError::server)? {
        return Ok(());
    }
    let (mut jobs, mut looked) = {
        let st = all.lock();
        let jobs: Vec<Job> = st.jobs.values().filter(|j| j.is_teslafi() && j.status == "done").cloned().collect();
        (jobs, st.unreadable.is_empty())
    };
    // (in the order they were imported)
    jobs.sort_by_key(|j| (j.finished_ms.unwrap_or(j.started_ms), j.id.clone()));
    let lots = engine::rehome::held_all(e.db()).map_err(ApiError::server)?;
    let mut held_off = None;
    for j in &jobs {
        let span = j.report.as_ref().map_or(&Value::Null, |r| &r["span"]);
        let (Some(a), Some(b)) = (span["from_ms"].as_u64(), span["to_ms"].as_u64()) else { continue };
        for car in job_cars(j) {
            if e.is_stopping() {
                return Ok(());
            }
            if !app.car_exists(car) {
                continue;
            }
            match teslafi_unremembered(&e, car, a, b) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(x) => {
                    tracing::warn!(car, "looking for TeslaFi months no longer remembered: {x}");
                    looked = false;
                    continue;
                }
            }
            let me = crate::ids::car(car);
            if j.moves.iter().any(|m| m["from_car"].as_str() == Some(me.as_str())) {
                tracing::info!(car, "import {}: some of its rows were moved off the car: left as it is", j.id);
                continue;
            }
            if !upload_kept(app, j) {
                tracing::info!(car, "import {}: its months are no longer remembered, its files are not kept", j.id);
                continue;
            }
            if e.teslafi_utc_pending(car) {
                looked = false;
                continue;
            }
            if held_off.is_none() {
                held_off = hold_imports_off(&all, &e);
                if held_off.is_none() {
                    return Ok(());
                }
            }
            // (each on its own: a lot's rows may have been read in another zone than the car's)
            for on in on_car(j, &lots, car) {
                match remember_import(app, &e, j, car, &on.mine) {
                    Ok(Remembered::Back(n)) => {
                        tracing::info!(car, "import {}: {n} TeslaFi months remembered again", j.id);
                    }
                    Ok(Remembered::Nothing) => {}
                    Ok(Remembered::Otherwise) => tracing::info!(
                        car,
                        "import {}: its files give other rows than the car holds: left as it is",
                        j.id
                    ),
                    // (the database's, a stop's, a write of the car under way: looked at again)
                    Err(import::Error::Sink(x)) => {
                        tracing::warn!(car, "import {}: remembering its months again: {x}", j.id);
                        looked = false;
                    }
                    Err(x) => tracing::warn!(car, "import {}: its files could not be read again: {x}", j.id),
                }
            }
        }
    }
    // (under the lock a lot given a car is noted under: one given since is not in what was looked at)
    let st = all.lock();
    if looked && st.given == given && !e.is_stopping() {
        engine::rehome::mark_done(e.db(), TESLAFI_STRETCHES).map_err(ApiError::server)?;
    }
    Ok(())
}

/// A lot of TeslaFi rows is about to be given a car, or was: [`remember_teslafi_stretches`] has something to look at,
/// at the next start too.
fn look_again(all: &Imports, e: &Engine) {
    let mut st = all.lock();
    st.given += 1;
    if let Err(x) = engine::importer::teslafi_look_again(e.db()) {
        tracing::warn!("TeslaFi months given a car are not noted to be remembered: {x}");
    }
}

/// Runs [`remember_teslafi_stretches`] in the background, once however many lots were given a car meanwhile. A stop
/// before it is done leaves it to the next start.
fn remember_soon(app: &AppState, all: &Imports) {
    if all.look_asked.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let Ok(Some(_writer)) = app.history_writer() else { return };
        if let Err(e) = remember_teslafi_stretches(&app) {
            tracing::warn!("remembering TeslaFi months given a car: {}", e.message);
            // (it may have ended before it began: the next lot asks again)
            if let Ok(all) = imports(&app) {
                all.look_asked.store(false, Ordering::SeqCst);
            }
        }
    });
}

/// The software updates between two TeslaFi months that an older server lost or left with an old start, put back at the
/// start, once ([`engine::importer::teslafi_updates_lost`]): what each car's import state keeps tells them, no file is
/// read. No TeslaFi or TeslaMate import starts while it writes; it is noted done once every car was looked at.
fn put_back_teslafi_updates(app: &AppState) -> ApiResult<()> {
    use engine::importer::{TESLAFI_UPDATES, teslafi_updates_back, teslafi_updates_lost};
    let all = imports(app)?;
    let e = app.service::<Engine>()?;
    load(app, &all)?;
    let cars = engine::rehome::car_ids(&e).map_err(ApiError::server)?;
    // (as the other passes: a server no one has set up yet notes nothing)
    if app.accounts.needs_setup() && cars.is_empty() {
        return Ok(());
    }
    if engine::rehome::done_once(e.db(), TESLAFI_UPDATES).map_err(ApiError::server)? {
        return Ok(());
    }
    let (mut looked, mut held_off) = (true, None);
    for car in cars {
        if e.is_stopping() {
            return Ok(());
        }
        // (nothing is held back for a car that lost none: asked again once the imports are)
        let back = teslafi_updates_lost(&e, car).and_then(|lost| {
            if lost.is_empty() {
                return Ok(0);
            }
            if held_off.is_none() {
                held_off = hold_imports_off(&all, &e);
            }
            if held_off.is_none() { Err(engine::Error::NotStarted) } else { teslafi_updates_back(&e, car) }
        });
        match back {
            Ok(0) => {}
            Ok(n) => tracing::info!(car, "{n} software updates between TeslaFi months put back"),
            Err(x) => {
                tracing::warn!(car, "putting back TeslaFi updates: {x}");
                looked = false;
            }
        }
    }
    if looked && !e.is_stopping() {
        engine::rehome::mark_done(e.db(), TESLAFI_UPDATES).map_err(ApiError::server)?;
    }
    Ok(())
}

/// TeslaMate's consumption factor for the cars an older server's import left without one (it gave it only to a car it
/// made, and kept none behind the owner's own figure), at the start, once: from the kept backups, the newest first, each
/// read up to its cars only.
fn put_back_teslamate_factors(app: &AppState) -> ApiResult<()> {
    use engine::importer::{TESLAMATE_FACTORS, fill_factor, teslamate_factors};
    let all = imports(app)?;
    let e = app.service::<Engine>()?;
    load(app, &all)?;
    // (as the other passes: a server no one has set up yet notes nothing)
    if app.accounts.needs_setup() && engine::rehome::car_ids(&e).map_err(ApiError::server)?.is_empty() {
        return Ok(());
    }
    if engine::rehome::done_once(e.db(), TESLAMATE_FACTORS).map_err(ApiError::server)? {
        return Ok(());
    }
    let (mut jobs, mut looked) = {
        let st = all.lock();
        let teslamate = |j: &&Job| j.status == "done" && !j.is_can() && !j.is_teslafi();
        let jobs: Vec<Job> = st.jobs.values().filter(teslamate).cloned().collect();
        (jobs, st.unreadable.is_empty())
    };
    jobs.sort_by_key(|j| std::cmp::Reverse((j.finished_ms.unwrap_or(j.started_ms), j.id.clone())));
    for j in jobs {
        // the cars of the file, each with the car here its rows went to that lacks one
        let mut mine: Vec<(i64, model::CarId)> = Vec::new();
        for car in job_cars(&j) {
            if engine::query::fleet::lacks_factor(&e, car).map_err(ApiError::server)? {
                mine.extend(matched_to(&j, car).into_iter().map(|tm| (tm, car)));
            }
        }
        if mine.is_empty() || !upload_kept(app, &j) {
            continue;
        }
        if e.is_stopping() {
            return Ok(());
        }
        let ids: Vec<i64> = mine.iter().map(|m| m.0).collect();
        let mut open = opener(app, &j.id);
        let read = || open().map(|inner| UntilStopped { inner, engine: &e });
        let found = match teslamate_factors(read, &ids) {
            Ok(f) => f,
            Err(x) => {
                tracing::warn!("import {}: its backup could not be read again: {x}", j.id);
                continue;
            }
        };
        for (tm, car) in mine {
            match fill_factor(&e, car, found.get(&tm).copied()) {
                Ok(true) => tracing::info!(car, "import {}: TeslaMate's consumption factor taken", j.id),
                Ok(false) => {}
                Err(x) => {
                    tracing::warn!(car, "import {}: TeslaMate's consumption factor: {x}", j.id);
                    looked = false;
                }
            }
        }
    }
    if looked && !e.is_stopping() {
        engine::rehome::mark_done(e.db(), TESLAMATE_FACTORS).map_err(ApiError::server)?;
    }
    Ok(())
}

/// No TeslaFi or TeslaMate import starts while it is held ([`Imports::repairing`]).
struct HeldOff<'a> {
    flag: &'a AtomicBool,
    /// (one holds them off at a time: the flag of the first to end would let them in beside the other)
    _one: std::sync::MutexGuard<'a, ()>,
}

impl Drop for HeldOff<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

/// Waits until no TeslaFi or TeslaMate import runs and holds new ones off (one that starts later looks at the flag
/// under the same lock). `None`: the server is stopping.
fn hold_imports_off<'a>(all: &'a Imports, e: &Engine) -> Option<HeldOff<'a>> {
    let one = all.holding_off.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if e.is_stopping() {
            return None;
        }
        {
            let st = all.lock();
            let busy = st.live.keys().chain(st.discarded.iter()).any(|id| st.jobs.get(id).is_none_or(|j| !j.is_can()));
            if !busy {
                all.repairing.store(true, Ordering::SeqCst);
                return Some(HeldOff { flag: &all.repairing, _one: one });
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// TeslaFi rows an older server read as UTC (a car with no zone of its own on a server whose default zone was still
/// UTC), dated again where the car was, at the start, once: no one imports again ([`engine::import_rezone`]). What an
/// import's start said is no sign of a choice of UTC (the import page always sent the zone its check read, the
/// default). No TeslaFi or TeslaMate import starts while it runs (`409 import_running`), and it begins only once none
/// runs; a car's repair an error cut off is tried again (3 tries in all, 10 s apart), and a car a rebuild held off or
/// whose tries all failed is tried again every 5 minutes while the server runs (the imports let in between), and at
/// the next start; while its repair stays stored no such import starts for that car. Each car's repair is an audit
/// entry in the server's name (`import-times-corrected`) and is written on the reports of the imports it corrected
/// (`time_zone_corrected`), each once, also after a restart cut the pass between the two.
fn repair_teslafi_times(app: &AppState) -> ApiResult<()> {
    let all = imports(app)?;
    let e = app.service::<Engine>()?;
    load(app, &all)?;
    // a server no one has set up yet, with no car, has nothing to correct and notes nothing (as the re-homing above:
    // the pass is noted done once its first admin is made)
    if app.accounts.needs_setup() && engine::rehome::car_ids(&e).map_err(ApiError::server)?.is_empty() {
        return Ok(());
    }
    loop {
        let Some(pass) = repair_round(app, &all, &e)? else { return Ok(()) };
        if pass.deferred.is_empty() && pass.failed.is_empty() {
            return Ok(());
        }
        for (car, why) in &pass.failed {
            tracing::error!(
                car,
                "TeslaFi rows read as UTC: their correction failed ({why}); the car's TeslaFi rows may be missing \
                 until it is done: tried again in 5 minutes, and at the next start"
            );
        }
        for car in &pass.deferred {
            tracing::info!(car, "TeslaFi rows read as UTC: a rebuild of the car holds them; tried again in 5 minutes");
        }
        let until = std::time::Instant::now() + REPAIR_LATER;
        while std::time::Instant::now() < until {
            if e.is_stopping() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}

/// One round of [`repair_teslafi_times`]: the pass (the imports held back while it runs), a car that failed tried
/// again, and what follows each car's repair. `None`: the server is stopping.
fn repair_round(app: &AppState, all: &Imports, e: &Engine) -> ApiResult<Option<engine::import_rezone::UtcPass>> {
    // with a car to correct, it begins once no TeslaFi or TeslaMate import runs (one that starts later waits for the
    // pass: it looks at the flag under the same lock); without one, the pass only notes itself done, beside any import
    let needed = e.teslafi_utc_needed().map_err(ApiError::server)?;
    let _held_off = if needed {
        let Some(held) = hold_imports_off(all, e) else { return Ok(None) };
        Some(held)
    } else {
        None
    };
    let jobs: Vec<Job> = all.lock().jobs.values().filter(|j| j.is_teslafi()).cloned().collect();
    let mut pass = e.teslafi_utc_repair().map_err(ApiError::server)?;
    // a car whose repair failed with an error (its rows taken off may be stored in its job only): tried again
    let mut tries = 1;
    while !pass.failed.is_empty() && tries < REPAIR_TRIES {
        let until = std::time::Instant::now() + REPAIR_WAIT;
        while std::time::Instant::now() < until && !e.is_stopping() {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        if e.is_stopping() {
            break;
        }
        for (car, why) in &pass.failed {
            tracing::warn!(car, "TeslaFi rows read as UTC: their correction failed ({why}); trying again");
        }
        let again = e.teslafi_utc_repair().map_err(ApiError::server)?;
        // (a car repaired in an earlier try stays repaired)
        pass.repaired.extend(again.repaired);
        pass.left.extend(again.left);
        (pass.failed, pass.deferred) = (again.failed, again.deferred);
        tries += 1;
    }
    for (car, why) in &pass.left {
        tracing::info!(car, "TeslaFi rows read as UTC left as they are: {why}");
    }
    // the charges moved now may find their invoices: their prices (and the one-time tax reprice, which waits for the
    // repair) are worked out again, after the pass let go of its flag
    if !pass.repaired.is_empty() {
        e.invoice_prices_soon();
    }
    // what follows each car's repair, once (a restart between the repair and this does it at the next start)
    for done in e.teslafi_utc_repaired().map_err(ApiError::server)? {
        if done.followed_up {
            continue;
        }
        follow_up(app, all, e, &jobs, &done)?;
    }
    Ok((!e.is_stopping()).then_some(pass))
}

/// What follows a car's repair: the reports of the imports it corrected, and its audit entry.
fn follow_up(
    app: &AppState,
    all: &Imports,
    e: &Engine,
    jobs: &[Job],
    done: &engine::import_rezone::UtcRepaired,
) -> ApiResult<()> {
    let car_id = crate::ids::car(done.car);
    let mut names = Vec::new();
    for j in jobs {
        let Some(report) = &j.report else { continue };
        let span = (report["span"]["from_ms"].as_u64(), report["span"]["to_ms"].as_u64());
        let (Some(a), Some(b)) = span else { continue };
        let overlaps = if done.zones.is_empty() {
            a <= done.old_to_ms && b >= done.old_from_ms
        } else {
            done.zones.iter().any(|z| a <= z.1 && b >= z.0)
        };
        // (read as UTC, or corrected for another car of it already)
        let read_utc = report["time_zone"]["name"].as_str().is_some_and(utc_like)
            || report["time_zone"]["from"].as_str() == Some("repair");
        if j.status != "done" || !job_cars(j).contains(&done.car) || !overlaps || !read_utc {
            continue;
        }
        names.push(j.name.clone());
        // the zone its stretches are read in now (each stretch's own)
        let to = done.zone_over(a, b).to_string();
        let mut st = all.lock();
        let Some(job) = st.jobs.get_mut(&j.id) else { continue };
        let Some(r) = job.report.as_mut().and_then(Value::as_object_mut) else { continue };
        let was = r.get("time_zone_corrected").cloned().unwrap_or(Value::Null);
        // (once each car: done again after a restart cut it off before the car was noted followed up)
        if was["cars"].as_array().is_some_and(|c| c.iter().any(|c| c.as_str() == Some(car_id.as_str()))) {
            continue;
        }
        // (the cars of one import corrected one after the other: their zones and counts together)
        let mut zones: Vec<String> =
            was["to"].as_str().map(|t| t.split(", ").map(String::from).collect()).unwrap_or_default();
        if !zones.contains(&to) {
            zones.push(to.clone());
        }
        let mut cars: Vec<Value> = was["cars"].as_array().cloned().unwrap_or_default();
        cars.push(json!(car_id));
        let mut gaps: Vec<Value> = was["gaps"].as_array().cloned().unwrap_or_default();
        gaps.extend(done.gaps.iter().filter(|g| g.0 <= b && g.1 >= a).map(|g| json!({ "from_ms": g.0, "to_ms": g.1 })));
        let n = |k: &str| was[k].as_u64().unwrap_or(0);
        let corrected = json!({
            "from": done.from, "to": zones.join(", "), "zone_from": done.zone_from, "how": done.how,
            "at_ms": done.at_ms, "cars": cars, "gaps": gaps,
            "drives": n("drives") + done.drives, "charges": n("charges") + done.charges,
            "rows": n("rows") + done.drives + done.charges + done.states + done.updates,
        });
        r.insert("time_zone_corrected".into(), corrected);
        if let Some(z) = r.get_mut("time_zone").and_then(Value::as_object_mut) {
            z.insert("name".into(), json!(zones.join(", ")));
            z.insert("from".into(), json!("repair"));
        }
        // the times it reports dated again as the rows were (its kept files keep the zone its start said: a repair
        // reading the car's drives from them again dates them as the rows were, each stretch in its own zone)
        if let Some(s) = r.get_mut("span").and_then(Value::as_object_mut) {
            for k in ["from_ms", "to_ms"] {
                if let Some(t) = s.get(k).and_then(Value::as_u64) {
                    s.insert(k.into(), json!(done.redate(t)));
                }
            }
        }
        for c in r.get_mut("cars").and_then(Value::as_array_mut).into_iter().flatten() {
            if c["match"].as_str().and_then(crate::ids::parse_car) != Some(done.car) {
                continue;
            }
            for k in ["first_ms", "last_ms"] {
                if let Some(t) = c[k].as_u64() {
                    c[k] = json!(done.redate(t));
                }
            }
        }
        save(app, job)?;
    }
    let car = e.db().car(done.car).ok().flatten().map_or_else(|| car_id.clone(), |c| c.name);
    let imports = match names.as_slice() {
        [] => String::new(),
        [one] => format!(" (import {one})"),
        many => format!(" (imports {})", many.join(", ")),
    };
    let gaps = if done.gaps.is_empty() {
        String::new()
    } else {
        " Hours at the end of a month imported right before them may be missing (the older version cut them off): \
         import that month again to bring them back."
            .to_string()
    };
    let summary = format!(
        "Corrected the times of {car}'s TeslaFi rows{imports}: an older version read them as UTC; they are read in {} \
         now ({} drive{}, {} charge{}).{gaps}",
        done.to,
        done.drives,
        if done.drives == 1 { "" } else { "s" },
        done.charges,
        if done.charges == 1 { "" } else { "s" },
    );
    let details = crate::ctx::audit_details(None, &summary);
    if let Err(x) = app.accounts.audit().record(None, None, "import-times-corrected", &details) {
        tracing::warn!("audit: {x}");
        return Ok(());
    }
    if let Err(x) = e.teslafi_utc_followed_up(done.car) {
        tracing::warn!("car {}: noting its TeslaFi repair followed up: {x}", done.car);
    }
    Ok(())
}

/// The first admin was made: the start's one-time pass over imported rows, which notes nothing on a server no one
/// has set up (such a server writes nothing of its own to the database), is noted done now, with nothing to check.
pub(crate) fn first_admin_made(app: &AppState) {
    if app.service::<Imports>().is_ok() && app.service::<Engine>().is_ok() {
        drop(spawn_rehome(app));
    }
}

fn rehome(app: &AppState) -> ApiResult<()> {
    let all = imports(app)?;
    let e = app.service::<Engine>()?;
    load(app, &all)?;
    // a move names no one item (rows of an import, from one car to another or to wait): the sentence names them
    let audit = |summary: &str| {
        let details = crate::ctx::audit_details(None, summary);
        if let Err(x) = app.accounts.audit().record(None, None, "import-rows-moved", &details) {
            tracing::warn!("audit: {x}");
        }
    };
    let mut touched: std::collections::BTreeSet<model::CarId> = std::collections::BTreeSet::new();
    // a move off a car that was cut off is finished before any other of that car begins; where it can't be now (a
    // rebuild of the car is under way, its TeslaFi times are being repaired), the car's rows are left for the next start
    let mut cut_off: std::collections::BTreeSet<model::CarId> = std::collections::BTreeSet::new();
    for car in engine::rehome::car_ids(&e).unwrap_or_default() {
        if e.is_stopping() {
            break;
        }
        let finished = engine::rehome::move_cut_off(e.db(), car).and_then(|cut| {
            if !cut {
                return Ok(None);
            }
            if engine::foreign::under_rebuild(&e, car)? {
                return Ok(Some(false));
            }
            engine::rehome::finish_move(&e, car).map(Some)
        });
        match finished {
            Ok(None) => {}
            Ok(Some(true)) => {
                touched.insert(car);
            }
            Ok(Some(false)) => {
                cut_off.insert(car);
            }
            Err(x) => {
                tracing::warn!("car {car}: finishing a move of its rows that was cut off: {x}");
                cut_off.insert(car);
            }
        }
    }
    let todo: Vec<Job> = all
        .lock()
        .jobs
        .values()
        .filter(|j| j.is_teslafi() && j.status == "done" && j.rehomed < REHOME_VERSION)
        .cloned()
        .collect();
    // (the history stopping ends it before its next import: each import's pass is saved once done, so the next start
    // does the rest; the cars moved so far are still asked for their rebuild below, marked for the next start)
    let mut stopped = false;
    for j in todo {
        if e.is_stopping() {
            stopped = true;
            break;
        }
        let cars: Vec<model::CarId> =
            j.cars.iter().filter_map(|c| c.matched.as_deref().and_then(crate::ids::parse_car)).collect();
        let parts = j.parts();
        if !upload_kept(app, &j) || cars.is_empty() || cars.iter().any(|c| cut_off.contains(c)) {
            continue;
        }
        let tf = j.teslafi.clone().unwrap_or_default();
        let live = Live::new(1);
        let r = if parts.len() > 1 {
            im::teslafi_rehome(&e, several_files(app, &j.id, &parts, &live), &tf, &cars, &j.id)
        } else {
            match opener(app, &j.id)() {
                Ok(r) => im::teslafi_rehome(
                    &e,
                    im::TeslafiFiles::<_, Vec<io::Result<(String, Backup)>>>::One(r),
                    &tf,
                    &cars,
                    &j.id,
                ),
                Err(x) => Err(import::Error::Io(x)),
            }
        };
        let (checked, moves) = match r {
            Ok(x) => x,
            Err(x) => {
                tracing::warn!("import {}: its files could not be read again: {x}", j.id);
                continue;
            }
        };
        let views: Vec<Value> = moves.iter().map(|m| move_view(&e, m, "rehomed")).collect();
        for m in &moves {
            touched.extend(m.from_car.into_iter().chain(m.to_car));
            audit(&move_said(&e, m, &format!("the import {} matched them to the wrong car", j.name)));
        }
        // the import's cars as the rows tell them now, each with the match it had (by its VIN prefix), else as a
        // check would start it
        let old: HashMap<Option<String>, Option<String>> =
            j.cars.iter().filter(|c| !c.car.needs_car).map(|c| (c.car.vin_prefix.clone(), c.matched.clone())).collect();
        let lots = engine::rehome::held_of_import(e.db(), &j.id).unwrap_or_default();
        let mut st = all.lock();
        if let Some(job) = st.jobs.get_mut(&j.id) {
            job.cars = checked
                .cars
                .into_iter()
                .map(|car| {
                    let matched = match old.get(&car.vin_prefix) {
                        Some(m) if car.vin_prefix.is_some() && !car.needs_car && car.joins.is_none() => m.clone(),
                        _ => first_match(&car),
                    };
                    CarRow { car, matched }
                })
                .collect();
            job.moves.extend(views);
            job.holds = lots.iter().map(lot_view).collect();
            job.rehomed = REHOME_VERSION;
            save(app, job)?;
        }
    }
    // without an import's files: what each car's own odometer says. A server no one has set up yet, with no car,
    // has nothing to check and notes nothing: it wrote nothing of its own to the database, so a move or a restore
    // into it still finds it new (the pass is noted done once its first admin is made, `/setup/fresh`)
    let cars = engine::rehome::car_ids(&e).unwrap_or_default();
    let unused = cars.is_empty() && app.accounts.needs_setup();
    if !stopped && !unused && !engine::rehome::done_once(e.db(), "strays-v1").unwrap_or(true) {
        let mut looked = true;
        for car in cars {
            // (noted done only once every car was looked at)
            if e.is_stopping() {
                stopped = true;
                break;
            }
            // (its logged drives may be away: the next start looks)
            if cut_off.contains(&car) || engine::foreign::under_rebuild(&e, car).unwrap_or(true) {
                looked = false;
                continue;
            }
            match engine::rehome::rehome_strays(&e, car) {
                Ok(moves) => {
                    for m in &moves {
                        touched.insert(car);
                        audit(&move_said(&e, m, "their odometer reads above the car's own later drives"));
                    }
                }
                Err(x) => tracing::warn!("car {car}: checking its imported drives: {x}"),
            }
        }
        if looked && !stopped {
            let _ = engine::rehome::mark_done(e.db(), "strays-v1");
        }
    }
    for car in touched {
        if let Err(x) = e.rebuild_because(
            engine::Scope::car(car),
            engine::jobs::What::WHOLE,
            engine::versions::Cause::import_moved(),
            false,
        ) {
            tracing::warn!("car {car}: rebuild after its rows moved: {x}");
        }
    }
    Ok(())
}

/// The audit entry of a move of imported rows, in the server's name.
fn audit_move(app: &AppState, summary: &str) {
    let details = crate::ctx::audit_details(None, summary);
    if let Err(x) = app.accounts.audit().record(None, None, "import-rows-moved", &details) {
        tracing::warn!("audit: {x}");
    }
}

/// What a look for other cars' rows did ([`engine::foreign`]).
struct Looked {
    /// No car failed.
    ok: bool,
    /// The cars it could not look at yet: a rebuild of theirs is under way or asked for.
    waits: Vec<model::CarId>,
}

/// Moves the rows of `cars` that their own odometer shows to be another car's ([`engine::foreign`]) to wait for a car,
/// and on to theirs where that is sure; each car that lost or got rows is rebuilt. No TeslaFi or TeslaMate import
/// starts meanwhile (the caller's own, or held off by it). A car being made again is left as it is.
fn set_aside_of(
    app: &AppState,
    all: &Imports,
    e: &Engine,
    cars: impl IntoIterator<Item = model::CarId>,
    settle: bool,
) -> Looked {
    let mut looked = Looked { ok: true, waits: Vec::new() };
    let mut touched: std::collections::BTreeSet<model::CarId> = std::collections::BTreeSet::new();
    for car in cars {
        if e.is_stopping() {
            looked.ok = false;
            break;
        }
        // (a move the last run was cut off at first: its rows are in a lot, some still on the car)
        let moves = engine::foreign::look(e, car).and_then(|look| {
            if look == engine::foreign::Look::Waits {
                return Ok(None);
            }
            if engine::rehome::finish_move(e, car)? {
                touched.insert(car);
            }
            let moves = engine::foreign::set_aside(e, car)?;
            // (one that began meanwhile ended it early)
            if engine::foreign::under_rebuild(e, car)? {
                looked.waits.push(car);
            }
            Ok(Some(moves))
        });
        let moves = match moves {
            Ok(Some(m)) => m,
            Ok(None) => {
                looked.waits.push(car);
                continue;
            }
            Err(x) => {
                tracing::warn!("car {car}: looking for another car's rows on it: {x}");
                looked.ok = false;
                // (some may have moved before it failed: the rebuild that was noted for them)
                if let Err(x) = e.ask_again(car) {
                    tracing::warn!("car {car}: rebuild after its rows moved: {x}");
                }
                continue;
            }
        };
        for m in &moves {
            touched.insert(car);
            audit_move(app, &move_said(e, m, "their odometer reads above the car's own later drives and charges"));
            let Some(lot) = &m.held else { continue };
            // (one change of lots at a time: an admin may be giving it a car)
            let _one = hold_changes();
            let given = engine::foreign::sure_car(e, lot).and_then(|to| {
                let Some(to) = to else { return Ok(None) };
                look_again(all, e);
                engine::rehome::assign(e, lot, to).map(Some)
            });
            match given {
                Ok(None) => {}
                Ok(Some(m)) => {
                    touched.extend(m.to_car);
                    audit_move(app, &move_said(e, &m, "their odometer fits its own"));
                    look_again(all, e);
                    remember_soon(app, all);
                }
                // (it waits for an admin)
                Err(x) => tracing::warn!("lot {lot}: giving it the car its odometer fits: {x}"),
            }
        }
    }
    for car in touched {
        if let Err(x) = e.rebuild_because(
            engine::Scope::car(car),
            engine::jobs::What::WHOLE,
            engine::versions::Cause::import_moved(),
            settle,
        ) {
            tracing::warn!("car {car}: rebuild after its rows moved: {x}");
        }
    }
    looked
}

/// What an import that just ended brought to `cars`, looked at as [`set_foreign_aside`] does at the start; `was`:
/// every car had been looked at before it ([`engine::foreign::look_again`]), so all are again now; `brought`:
/// [`Imports::brought`] as the import began. A car being made again is looked at in the background once that is done.
fn check_imported(
    app: &AppState,
    all: &Imports,
    e: &Engine,
    cars: std::collections::BTreeSet<model::CarId>,
    was: bool,
    brought: u64,
) {
    // (the server stopping: the next start looks)
    let Ok(Some(_writer)) = app.history_writer() else { return };
    let cars = cars.into_iter().filter(|c| e.db().car(*c).is_ok_and(|c| c.is_some()));
    let looked = set_aside_of(app, all, e, cars, true);
    let ok = looked.ok && was;
    if !looked.waits.is_empty() {
        let left = StillToLook { cars: looked.waits, ok, brought };
        let app = app.clone();
        tokio::task::spawn_blocking(move || {
            let Ok(Some(_writer)) = app.history_writer() else { return };
            set_foreign_aside_later(&app, left, true);
        });
    } else if ok
        && all.brought.load(Ordering::SeqCst) == brought
        && !e.is_stopping()
        && let Err(x) = engine::rehome::mark_done(e.db(), engine::foreign::FOREIGN_ROWS)
    {
        tracing::warn!("noting the imported rows checked: {x}");
    }
}

/// Cars [`set_foreign_aside`] or [`check_imported`] could not look at: a rebuild of theirs was under way.
struct StillToLook {
    cars: Vec<model::CarId>,
    /// Every other car was looked at: with these all are.
    ok: bool,
    /// [`Imports::brought`] as the look began.
    brought: u64,
}

/// The first wait of [`set_foreign_aside_later`]; each is twice the one before, up to [`REPAIR_LATER`].
const LOOK_FIRST: std::time::Duration = std::time::Duration::from_millis(250);

/// Looks at the cars a rebuild held off once it is done, however long that takes: looked at again after longer and
/// longer waits, the imports let in between them. A rebuild asked for that no job is there for is asked for again, so
/// none is waited for that nobody does. A stop ends it: the pass is not noted done, and the next start looks.
fn set_foreign_aside_later(app: &AppState, left: StillToLook, settle: bool) {
    let (Ok(all), Ok(e)) = (imports(app), app.service::<Engine>()) else { return };
    let StillToLook { mut cars, mut ok, brought } = left;
    let mut wait = LOOK_FIRST;
    if !cars.is_empty() {
        tracing::info!("looking for other cars' rows on {} cars once they are rebuilt", cars.len());
    }
    while !cars.is_empty() {
        let until = std::time::Instant::now() + wait;
        while std::time::Instant::now() < until {
            if e.is_stopping() {
                return;
            }
            std::thread::sleep(LOOK_FIRST);
        }
        for car in engine::rehome::car_ids(&e).unwrap_or_default() {
            if let Err(x) = e.ask_again(car) {
                tracing::warn!("car {car}: asking again for its rebuild: {x}");
            }
        }
        // (one removed meanwhile is not waited for)
        cars.retain(|c| !matches!(e.db().car(*c), Ok(None)));
        let n = cars.len();
        let Some(looked) = foreign_round(app, &all, &e, cars, settle) else { return };
        ok &= looked.ok;
        cars = looked.waits;
        wait = if cars.len() < n { LOOK_FIRST } else { (wait * 2).min(REPAIR_LATER) };
    }
    // (what an import brought meanwhile is not among what was looked at: the next start notes it)
    if !ok || all.brought.load(Ordering::SeqCst) != brought {
        return;
    }
    let Some(_held_off) = hold_imports_off(&all, &e) else { return };
    if all.brought.load(Ordering::SeqCst) == brought
        && let Err(x) = engine::rehome::mark_done(e.db(), engine::foreign::FOREIGN_ROWS)
    {
        tracing::warn!("noting the imported rows checked: {x}");
    }
}

/// One look at `cars` for other cars' rows, the imports held off from the first car that has some to the end of it.
/// `None`: the server is stopping.
fn foreign_round(app: &AppState, all: &Imports, e: &Engine, cars: Vec<model::CarId>, settle: bool) -> Option<Looked> {
    let mut looked = Looked { ok: true, waits: Vec::new() };
    let mut held_off = None;
    for car in cars {
        if e.is_stopping() {
            return None;
        }
        // (nothing is held back for a car with none: asked again once the imports are)
        match engine::foreign::look(e, car) {
            Ok(engine::foreign::Look::Nothing) => continue,
            Ok(engine::foreign::Look::Found) => {}
            Ok(engine::foreign::Look::Waits) => {
                looked.waits.push(car);
                continue;
            }
            Err(x) => {
                tracing::warn!("car {car}: looking for another car's rows on it: {x}");
                looked.ok = false;
                continue;
            }
        }
        if held_off.is_none() {
            held_off = Some(hold_imports_off(all, e)?);
        }
        let one = set_aside_of(app, all, e, [car], settle);
        looked.ok &= one.ok;
        looked.waits.extend(one.waits);
    }
    if e.is_stopping() { None } else { Some(looked) }
}

/// Imported drives and charges, a single one too, that a car's own odometer shows to be another car's
/// ([`engine::foreign`]): moved off it at the start, once, and again for what each import brings
/// ([`check_imported`]). It is noted done once every car was looked at; an import cut off before its end has the next
/// start look again. What it answers is still to be looked at, by [`set_foreign_aside_later`]: cars being made again.
fn set_foreign_aside(app: &AppState) -> ApiResult<Option<StillToLook>> {
    let all = imports(app)?;
    let e = app.service::<Engine>()?;
    load(app, &all)?;
    let cars = engine::rehome::car_ids(&e).map_err(ApiError::server)?;
    // (as the other passes: a server no one has set up yet notes nothing)
    if app.accounts.needs_setup() && cars.is_empty() {
        return Ok(None);
    }
    if engine::rehome::done_once(e.db(), engine::foreign::FOREIGN_ROWS).map_err(ApiError::server)? {
        return Ok(None);
    }
    let brought = all.brought.load(Ordering::SeqCst);
    let Some(looked) = foreign_round(app, &all, &e, cars, false) else { return Ok(None) };
    // (an import running beside it looks at its own cars at its end: the next start notes it)
    let st = all.lock();
    let running = st.live.keys().chain(st.discarded.iter()).any(|id| st.jobs.get(id).is_none_or(|j| !j.is_can()));
    let ok = looked.ok && !running && all.brought.load(Ordering::SeqCst) == brought;
    if !looked.waits.is_empty() {
        return Ok(Some(StillToLook { cars: looked.waits, ok, brought }));
    }
    if ok {
        engine::rehome::mark_done(e.db(), engine::foreign::FOREIGN_ROWS).map_err(ApiError::server)?;
    }
    Ok(None)
}

/// Every import as `/imports/{import}` gives it now, `(id, view)` (the live stream's `job` events of kind `import`).
pub(crate) fn views_now(app: &AppState) -> Vec<(String, Value)> {
    let Ok(all) = imports(app) else { return Vec::new() };
    if load(app, &all).is_err() {
        return Vec::new();
    }
    let st = all.lock();
    st.jobs.values().map(|j| (j.id.clone(), j.view(st.live.get(&j.id)))).collect()
}

/// How a damaged drives table gets its imported rows back: the kept uploads of the imports are read again, for one
/// car, nothing stored (see [`engine::repair`]). Register it with [`Engine::set_import_replay`] at the server's start.
/// It holds the state weakly: the state holds the engine (its cars), and the engine holds this, so a strong hold would
/// keep both (and their open files) for good once the server started again; with the state gone it can't look
/// ([`engine::repair::Unavailable::Stopping`]: a repair then writes nothing, as at a stop). When the imports' jobs
/// can't all be read (the imports' folder, a job's file), what the kept uploads hold is not known either
/// ([`engine::repair::Unavailable::Unreadable`]: the repair fails and says what can't be read).
pub fn replay(app: &AppState) -> Arc<dyn engine::repair::ImportReplay> {
    Arc::new(Replay { app: app.downgrade() })
}

/// How an import's file is read again for the rows of its cars `mine`, which are on `car` ([`on_car`]).
fn replay_plan(j: &Job, car: model::CarId, mine: &[i64]) -> engine::importer::ReplayPlan {
    let joins = j.cars.iter().filter(|c| c.matched.as_deref() == Some(WITH));
    engine::importer::ReplayPlan {
        car,
        mine: mine.to_vec(),
        joins: joins.filter_map(|c| c.car.joins.map(|to| (c.car.tm_car, to))).collect(),
    }
}

struct Replay {
    app: crate::WeakAppState,
}

impl Replay {
    /// The drives of an import's file that came to a car as `on` says, read again from its kept files.
    fn drives_of(
        app: &AppState,
        e: &Engine,
        j: &Job,
        car: model::CarId,
        on: &OnCar,
    ) -> Result<Vec<model::Drive>, String> {
        let plan = replay_plan(j, car, &on.mine);
        if on.lots.is_empty() || !j.is_teslafi() {
            let drives = Replay::read(app, e, j, plan, None)?;
            return Ok(drives.into_iter().filter(|d| !on.part || on.in_lots(d.start_ms)).collect());
        }
        // rows that waited for a car were read without one, in the zone the import had then, not this car's: the zone
        // its import state remembers these months in, else one the import may have been read in, in which the drives
        // are when the lots' rows are
        let state = engine::importer::import_state(e.db(), car).map_err(|x| x.to_string())?.unwrap_or_default();
        let known = state.teslafi.unwrap_or_default().pieces.into_iter();
        let mut zones: Vec<String> = known
            .filter(|p| on.lots.iter().any(|s| s.0 <= p.last_ms && s.1 >= p.first_ms))
            .filter_map(|p| p.zone)
            .chain(zones_read(e, j, car).into_iter().map(|z| z.0))
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        zones.retain(|z| seen.insert(z.clone()));
        for zone in zones {
            let drives = Replay::read(app, e, j, plan.clone(), Some(zone))?;
            let (there, outside): (Vec<_>, Vec<_>) = drives.into_iter().partition(|d| on.in_lots(d.start_ms));
            if outside.is_empty() || (on.part && !there.is_empty()) {
                return Ok(there);
            }
        }
        Err("the rows that waited for a car are not at the times they were stored at".into())
    }

    /// One import's drives of a car, read again from its kept files (`zone`: a TeslaFi file's, instead of the one the
    /// import would take).
    fn read(
        app: &AppState,
        e: &Engine,
        j: &Job,
        plan: engine::importer::ReplayPlan,
        zone: Option<String>,
    ) -> Result<Vec<model::Drive>, String> {
        let parts = j.parts();
        let live = Live::new(1);
        let r = if j.is_teslafi() {
            let mut tf = j.teslafi.clone().unwrap_or_default();
            if zone.is_some() {
                tf.time_zone = zone;
            }
            if parts.len() > 1 {
                im::replay_teslafi_drives(e, several_files(app, &j.id, &parts, &live), &tf, plan)
            } else {
                match opener(app, &j.id)() {
                    Ok(r) => im::replay_teslafi_drives(
                        e,
                        im::TeslafiFiles::<_, Vec<io::Result<(String, Backup)>>>::One(r),
                        &tf,
                        plan,
                    ),
                    Err(x) => Err(import::Error::Io(x)),
                }
            }
        } else {
            im::replay_drives(e, opener(app, &j.id), plan)
        };
        r.map_err(|x| x.to_string())
    }
}

impl engine::repair::ImportReplay for Replay {
    fn drives(&self, e: &Engine, car: model::CarId) -> Result<engine::repair::Replayed, engine::repair::Unavailable> {
        self.read_again(e, car, false)
    }

    fn updates(&self, e: &Engine, car: model::CarId) -> Result<(), engine::repair::Unavailable> {
        self.read_again(e, car, true).map(drop)
    }
}

impl Replay {
    /// What the kept uploads give of `car` (`teslafi`: TeslaFi's alone, for what is kept as they are read; a
    /// TeslaMate backup can be gigabytes, and tells nothing of that).
    fn read_again(
        &self,
        e: &Engine,
        car: model::CarId,
        teslafi: bool,
    ) -> Result<engine::repair::Replayed, engine::repair::Unavailable> {
        use engine::repair::{Gone, HeldOut, Unavailable};
        let mut out = engine::repair::Replayed::default();
        let app = &self.app.upgrade().ok_or(Unavailable::Stopping)?;
        // (the imports not known, or a job of one that can't be read: what their kept uploads hold is not known, so
        // said so, with what can't be read. An empty answer would have a repair write the table without their rows
        // and say them lost, "no kept upload holds them")
        let unreadable = |why: String| {
            tracing::warn!("a repair can't look at the imports' kept uploads: {why}");
            Unavailable::Unreadable { why }
        };
        let all = imports(app).map_err(|e| unreadable(format!("the imports are not known: {}", e.message)))?;
        if let Err(e) = load(app, &all) {
            return Err(unreadable(e.message));
        }
        let mut jobs: Vec<Job> = {
            let st = all.lock();
            if !st.unreadable.is_empty() {
                return Err(unreadable(format!(
                    "the job of the import {} can't be read (web/imports/<id>/job)",
                    st.unreadable.join(", ")
                )));
            }
            let wanted = |j: &&Job| j.status == "done" && !j.is_can() && (!teslafi || j.is_teslafi());
            st.jobs.values().filter(wanted).cloned().collect()
        };
        let lots = engine::rehome::held_all(e.db())
            .map_err(|x| unreadable(format!("the imported rows that waited for a car can't be read: {x}")))?;
        // newest first: where two imports hold the same time, the newer one is what the car has
        jobs.sort_by_key(|j| std::cmp::Reverse((j.started_ms, j.id.clone())));
        let mut sets: Vec<Vec<model::Drive>> = Vec::new();
        let me = crate::ids::car(car);
        for j in jobs {
            // (the server stopping: no further file; the next start reads them all)
            if teslafi && e.is_stopping() {
                return Err(Unavailable::Stopping);
            }
            let source = job_source(&j);
            // the rows of the file that are on this car: of its cars matched to it, or made for it (`new`), and of
            // the lots it was given
            let mut on = on_car(&j, &lots, car);
            on.extend(strays_on_car(&j, &lots, car));
            if on.is_empty() {
                continue;
            }
            let mut times: Vec<(u64, u64)> = Vec::new();
            for o in &on {
                times.extend(&o.lots);
                if o.lots.is_empty() {
                    let mine = j.cars.iter().filter(|c| o.mine.contains(&c.car.tm_car));
                    times.extend(mine.filter_map(|c| c.car.first_ms.zip(c.car.last_ms)));
                }
            }
            let from_ms = times.iter().map(|t| t.0).min();
            let to_ms = times.iter().map(|t| t.1).max();
            let gone = |why: String| Gone { source, name: j.name.clone(), from_ms, to_ms, why };
            if !upload_kept(app, &j) {
                out.gone.push(gone("its upload is not kept".into()));
                continue;
            }
            let inside =
                |spans: &[(u64, u64)], d: &model::Drive| spans.iter().any(|s| (s.0..=s.1).contains(&d.start_ms));
            let mut drives: Vec<model::Drive> = Vec::new();
            for o in &on {
                match Replay::drives_of(app, e, &j, car, o) {
                    Ok(d) => drives.extend(d),
                    Err(why) => out.gone.push(gone(format!("its upload can't be read: {why}"))),
                }
            }
            // rows moved off this car are not put back (they went to another car, or wait for one): by the import's
            // moves, and by what the car's odometer showed (a lot of no import); unless a lot brought them back
            let mut moved: Vec<(u64, u64)> = j
                .moves
                .iter()
                .filter(|m| m["from_car"].as_str() == Some(me.as_str()))
                .filter_map(|m| Some((m["first_ms"].as_u64()?, m["last_ms"].as_u64()?)))
                .collect();
            let of_no_import = |h: &&engine::rehome::Held| h.import.is_none() && h.source == source;
            moved.extend(lots.iter().filter(of_no_import).filter(|h| h.from_car == Some(car)).filter_map(lot_span));
            let back: Vec<(u64, u64)> = lots
                .iter()
                .filter(|h| h.status == "assigned" && h.to_car == Some(car))
                .filter(|h| of_no_import(h) || h.import.as_deref() == Some(j.id.as_str()))
                .filter_map(lot_span)
                .collect();
            let (held, kept): (Vec<_>, Vec<_>) =
                drives.into_iter().partition(|d| inside(&moved, d) && !inside(&back, d));
            if !held.is_empty() {
                out.held_out.push(HeldOut {
                    source,
                    name: j.name.clone(),
                    rows: held.len() as u64,
                    from_ms: held.iter().map(|d| d.start_ms).min(),
                    to_ms: held.iter().map(|d| d.end_ms).max(),
                });
            }
            sets.push(kept);
        }
        out.drives = newest_wins(sets);
        Ok(out)
    }
}

/// The drives of several imports' kept uploads, the newest import's set first: a drive of an older import is left out
/// where a newer import has a drive of the same source over the same time (a newer file replaced it, or took it
/// away), and a row id comes once.
fn newest_wins(sets: Vec<Vec<model::Drive>>) -> Vec<model::Drive> {
    let mut out: Vec<model::Drive> = Vec::new();
    let mut ids = std::collections::HashSet::new();
    // (start, end) of what newer sets hold, by source, sorted by start
    let mut spans: HashMap<model::Source, Vec<(u64, u64)>> = HashMap::new();
    for set in sets {
        let mut mine: Vec<(model::Source, u64, u64)> = Vec::new();
        for d in set {
            let (a, b) = (d.start_ms, d.end_ms.max(d.start_ms + 1));
            let covered = spans.get(&d.source).is_some_and(|v| {
                let i = v.partition_point(|x| x.0 < b);
                v[i.saturating_sub(8)..i].iter().any(|x| a < x.1)
            });
            if covered || !ids.insert(d.id) {
                continue;
            }
            mine.push((d.source, a, b));
            out.push(d);
        }
        for (s, a, b) in mine {
            let v = spans.entry(s).or_default();
            let i = v.partition_point(|x| x.0 < a);
            v.insert(i, (a, b));
        }
    }
    out
}

#[cfg(test)]
mod replay_tests {
    use super::{STALL_LOOKS, STALL_MS, WATCH_EVERY, newest_wins, stalled};
    use model::Source;

    fn d(id: u64, start: u64, end: u64, source: Source) -> model::Drive {
        model::Drive {
            id,
            car: 1,
            start_ms: start,
            end_ms: end,
            start: None,
            end: None,
            start_place: None,
            end_place: None,
            start_address: None,
            end_address: None,
            start_odometer_km: None,
            end_odometer_km: None,
            distance_km: None,
            speed_max_kmh: None,
            power_max_kw: None,
            power_min_kw: None,
            energy_used_kwh: None,
            start_soc: None,
            end_soc: None,
            start_range_km: None,
            end_range_km: None,
            outside_temp_avg_c: None,
            inside_temp_avg_c: None,
            ascent_m: None,
            descent_m: None,
            source,
            inputs: model::Inputs::NONE,
            rules_version: 0,
        }
    }

    #[test]
    fn a_newer_import_wins_where_two_hold_the_same_time() {
        let tm = Source::Teslamate;
        // the newer import (first) holds drive 2 over 1000..2000 and no longer holds drive 1 (it was joined into 2)
        let newer = vec![d(2, 1000, 2000, tm), d(9, 5000, 6000, tm)];
        let older =
            vec![d(1, 1100, 1900, tm), d(2, 1000, 1500, tm), d(3, 8000, 9000, tm), d(4, 1500, 1800, Source::Teslafi)];
        let got: Vec<u64> = newest_wins(vec![newer, older]).iter().map(|x| x.id).collect();
        assert_eq!(got, [2, 9, 3, 4], "the older drive 1 is the newer drive 2's; ids once; another site's stays");
    }

    #[test]
    fn a_stall_is_counted_by_the_watchdogs_looks_whatever_the_clock_does() {
        let every = WATCH_EVERY.as_millis() as u64;
        let t = 1_000_000_000;
        // the looks short of a stall: not stalled, even with the clock jumped far forward
        assert!(!stalled(STALL_LOOKS - 1, every, t + 10 * STALL_MS, t));
        // the looks enough: stalled, with the clock where it should be, jumped back past `since`, or not moved at all
        assert!(stalled(STALL_LOOKS, every, t + STALL_MS, t));
        assert!(stalled(STALL_LOOKS, every, t - 3_600_000, t));
        assert!(stalled(STALL_LOOKS, every, t, t));
        // a test's fast looks: the server's clock decides
        assert!(!stalled(STALL_LOOKS * 10, 10, t + STALL_MS - 60_000, t));
        assert!(stalled(STALL_LOOKS * 10, 10, t + STALL_MS, t));
    }
}

#[cfg(test)]
mod zone_tests {
    use super::default_utc;
    use serde_json::json;

    /// A start's UTC that is only the check's default (a job an older server checked, its box filled with it) is no
    /// choice; one the check found elsewhere, or another zone, is.
    #[test]
    fn a_start_saying_only_the_checks_default_utc_is_no_choice() {
        let old = json!({ "time_zone": { "name": "UTC", "from": "default" } });
        assert!(default_utc(Some(&old), Some("UTC")));
        assert!(default_utc(Some(&old), Some("Etc/UTC")));
        assert!(!default_utc(Some(&old), Some("America/Chicago")), "another zone typed");
        assert!(!default_utc(Some(&old), None));
        let car = json!({ "time_zone": { "name": "UTC", "from": "car" } });
        assert!(!default_utc(Some(&car), Some("UTC")), "the car's own zone");
        let chicago = json!({ "time_zone": { "name": "America/Chicago", "from": "default" } });
        assert!(!default_utc(Some(&chicago), Some("UTC")), "a default other than UTC: UTC typed is a choice");
        assert!(!default_utc(None, Some("UTC")));
    }
}

#[cfg(test)]
mod removal_tests {
    #![allow(clippy::unwrap_used)]
    use super::{Has, Job, forget_car, has, label, on_car, replay_plan, scrub};
    use serde_json::{Value, json};

    /// A made-up TeslaMate import: `cars` are `(its id in the file, its match, the car it fits)`.
    fn job(id: &str, cars: &[(i64, Option<&str>, Option<u32>)]) -> Job {
        let cars: Vec<Value> = cars
            .iter()
            .map(|(tm, matched, fits)| {
                json!({ "matched": matched,
                        "car": { "tm_car": tm, "name": format!("Made up {tm}"), "vin_prefix": null, "drives": 3,
                                 "charges": 1, "first_ms": 1, "last_ms": 2, "suggested": fits } })
            })
            .collect();
        serde_json::from_value(json!({
            "id": id, "name": format!("{id}.sql"), "compression": "none", "status": "done", "pass": 2,
            "bytes_total": 10, "uploaded_bytes": 10, "bytes_read": 10, "started_ms": 1, "checked_ms": 2,
            "finished_ms": 3, "error": null, "cars": cars, "report": null, "kind": "teslamate",
        }))
        .unwrap()
    }

    #[test]
    fn an_import_is_a_cars_alone_only_when_every_row_of_it_is() {
        let only = job("a", &[(1, Some("c1"), Some(1))]);
        assert_eq!(has(&only, 1, &[]), Has::Only);
        assert_eq!(has(&only, 10, &[]), Has::Nothing, "car 1 is not car 10");
        assert_eq!(has(&job("b", &[(1, Some("c10"), Some(10))]), 1, &[]), Has::Nothing);
        assert_eq!(has(&job("c", &[(1, Some("c1"), None), (2, Some("c2"), None)]), 1, &[]), Has::Shared);
        // a car left out of the import, or matched to none yet, may still be imported from the file
        assert_eq!(has(&job("d", &[(1, Some("c1"), None), (2, Some("leave_out"), None)]), 1, &[]), Has::Shared);
        assert_eq!(has(&job("e", &[(1, Some("c1"), None), (2, None, None)]), 1, &[]), Has::Shared);
        // one that went to a new car
        let mut made = job("f", &[(1, Some("new"), None)]);
        assert_eq!(has(&made, 1, &[]), Has::Nothing);
        made.went.insert(1, 1);
        assert_eq!(has(&made, 1, &[]), Has::Only);
        // rows of it that went on to another car
        let mut moved = only.clone();
        moved.moves.push(json!({ "from_car": "c1", "to_car": "c2", "to_name": "Red" }));
        assert_eq!(has(&moved, 1, &[]), Has::Shared);
        // rows that wait for a car, though nothing of the file is matched to it
        let mut held = job("g", &[(1, Some("c2"), None)]);
        held.holds.push(json!({ "from_car": null, "to_car": "c1", "status": "assigned" }));
        assert_eq!(has(&held, 1, &[]), Has::Shared);
        held.holds[0]["tm_car"] = json!("1");
        scrub(&mut held, 1, &[], 9);
        assert_eq!(has(&held, 1, &[]), Has::Nothing);
        assert_eq!(held.cars[0].matched.as_deref(), Some("c2"), "c2 keeps its own");
        // the import held them itself: with the car gone they go nowhere
        let mut waited = job("h", &[(1, Some("needs_car"), None), (2, Some("c2"), None)]);
        waited.holds.push(json!({ "from_car": null, "to_car": "c1", "status": "assigned", "tm_car": "1" }));
        scrub(&mut waited, 1, &[], 9);
        let matched: Vec<_> = waited.cars.iter().map(|c| c.matched.as_deref().unwrap()).collect();
        assert_eq!(matched, ["leave_out", "c2"]);
    }

    #[test]
    fn a_can_files_logs_are_told_by_their_keys() {
        let mut can = job("a", &[]);
        can.kind = Some("sentry_manager_can".into());
        can.report = Some(json!({ "cars": [{ "key": "key-blue", "car": "c1" }, { "key": "key-red", "car": "c2" }] }));
        let blue = ["key-blue".to_string()];
        assert_eq!(has(&can, 1, &blue), Has::Shared);
        assert_eq!(has(&can, 3, &["key-other".to_string()]), Has::Nothing);
        scrub(&mut can, 1, &blue, 9);
        assert_eq!(can.report.as_ref().unwrap()["cars"], json!([{ "key": "key-red", "car": "c2" }]));
        assert_eq!((has(&can, 1, &blue), can.status.as_str()), (Has::Nothing, "done"));
        let both = ["key-blue".to_string(), "key-red".to_string()];
        can.report = Some(json!({ "cars": [{ "key": "key-blue", "car": "c1" }, { "key": "key-red", "car": "c1" }] }));
        assert_eq!(has(&can, 1, &both), Has::Only);
    }

    #[test]
    fn a_shared_import_never_brings_the_car_back_and_keeps_the_others() {
        let mut j = job("a", &[(1, Some("c1"), Some(1)), (2, Some("c2"), Some(2)), (3, Some("with"), None)]);
        j.cars[2].car.joins = Some(1);
        j.went = [(1, 1), (2, 2)].into();
        j.moves = vec![
            json!({ "from_car": "c1", "to_car": "c2", "to_name": "Red" }),
            json!({ "from_car": "c2", "to_car": "c1", "to_name": "Blue" }),
            json!({ "from_car": "c2", "to_car": "c3", "to_name": "Grey" }),
        ];
        scrub(&mut j, 1, &[], 9);
        let matched: Vec<_> = j.cars.iter().map(|c| c.matched.as_deref().unwrap()).collect();
        assert_eq!(matched, ["leave_out", "c2", "with"]);
        assert_eq!((j.cars[0].car.suggested, j.cars[1].car.suggested), (None, Some(2)));
        assert_eq!(j.went, std::collections::BTreeMap::from([(2, 2)]));
        assert_eq!(
            j.moves,
            [
                json!({ "from_car": "c2", "to_car": null, "to_name": null }),
                json!({ "from_car": "c2", "to_car": "c3", "to_name": "Grey" }),
            ]
        );
        assert_eq!(has(&j, 1, &[]), Has::Nothing);
        assert_eq!(has(&j, 2, &[]), Has::Shared);
    }

    #[test]
    fn the_cars_own_file_goes_the_others_stay_and_an_unreadable_one_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let web = dir.path().join("data").join("web");
        std::fs::create_dir_all(&web).unwrap();
        let (v, _) =
            vault::Vault::create(&dir.path().join("data"), &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS)
                .unwrap();
        let keep = |j: &Job| {
            let at = web.join("imports").join(&j.id);
            std::fs::create_dir_all(&at).unwrap();
            v.write_file(&at.join("job"), &label(&j.id, "job"), &serde_json::to_vec(j).unwrap()).unwrap();
            std::fs::write(at.join("backup"), b"made up").unwrap();
        };
        keep(&job("own", &[(1, Some("c1"), Some(1))]));
        keep(&job("shared", &[(1, Some("c1"), Some(1)), (2, Some("c2"), None)]));
        keep(&job("other", &[(1, Some("c10"), Some(10))]));
        let bad = web.join("imports").join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("job"), b"not sealed").unwrap();
        let read = |id: &str| std::fs::read(web.join("imports").join(id).join("job")).unwrap();
        let other = read("other");
        for _ in 0..2 {
            assert_eq!(forget_car(&web, &v, 1, &[], 9).unwrap(), ["bad"]);
            assert!(!web.join("imports").join("own").exists());
            assert!(web.join("imports").join("shared").join("backup").exists());
            assert_eq!(read("other"), other, "another car's import is not even written");
            assert_eq!(read("bad"), b"not sealed");
        }
        let raw = v.read_file(&web.join("imports").join("shared").join("job"), &label("shared", "job")).unwrap();
        let j: Job = serde_json::from_slice(&raw.unwrap()).unwrap();
        assert_eq!((has(&j, 1, &[]), j.cars[1].matched.as_deref()), (Has::Nothing, Some("c2")));
        // a server with no imports
        assert!(forget_car(dir.path(), &v, 1, &[], 9).unwrap().is_empty());
    }

    /// Rows of the removed car's part of a file that another car was given: a repair of that car reads those again, and
    /// nothing else of the removed car.
    #[test]
    fn another_car_gets_only_its_own_rows_back_from_a_file_the_car_was_taken_out_of() {
        let mut j = job("a", &[(1, Some("c1"), Some(1)), (2, Some("c2"), Some(2)), (3, Some("with"), None)]);
        j.cars[2].car.joins = Some(1);
        // some rows of c1 were given to c2 before; with c1 gone the lot names no car it left
        let lot: engine::rehome::Held = serde_json::from_value(json!({
            "id": "h1", "import": "a", "tm_car": 1, "source": model::Source::Teslamate, "name": null, "from_car": 1,
            "status": "assigned", "to_car": 2, "parts": 1,
            "held": { "rows": 1, "drives": 1, "charges": 0, "owner_entries": 0, "first_ms": 10, "last_ms": 20 },
            "first_odo_km": null, "last_odo_km": null, "why": "odometer", "at_ms": 5,
        }))
        .unwrap();
        let before = on_car(&j, std::slice::from_ref(&lot), 2);
        scrub(&mut j, 1, &[], 9);
        let after = on_car(&j, &[engine::rehome::Held { from_car: None, ..lot.clone() }], 2);
        assert_eq!(before, after);
        assert!(after.iter().any(|o| o.mine == [1] && o.part && o.in_lots(15) && !o.in_lots(30)), "{after:?}");
        assert_eq!(replay_plan(&j, 2, &[1]).joins, std::collections::HashMap::from([(3, 1)]));
        // a lot the import itself held for a car is all of that car of the file, as before
        let held = job("a", &[(1, Some("needs_car"), None)]);
        let after = on_car(&held, &[engine::rehome::Held { from_car: None, ..lot }], 2);
        assert!(after.len() == 1 && !after[0].part, "{after:?}");
    }
}
