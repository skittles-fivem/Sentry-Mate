//! Trimming old CAN logs in the background, when the owner turned it on (off by default): a log older than the setting
//! says (30 days at least) keeps only the messages Sentry Mate can identify ([`timeline::trim`]), its place in the store
//! changed in one step ([`ingest::Store::trim_loose`], [`ingest::Store::trim_pack`]). **What is taken out is gone for
//! good**, so a log is only trimmed once nothing is in doubt, and everything else is left whole:
//!
//! - it began, and it came to this server, longer ago than the setting says: the first is by the clock of the device
//!   that recorded it, the second by the server's own;
//! - its check verified it, it was signed, and no new verdict is owed;
//! - the car's own frames said its VIN, its DBC set is made for that model, and no other was chosen by hand: which
//!   messages are known is certain;
//! - its data is in the car's history, made by this version's rules, and no rebuild of the car waits or runs;
//! - its sidecar is here, is the one it was judged with, and names every bus the log has frames on;
//! - the bytes here are the ones it was judged with;
//! - the trimmed log, read back, holds every line it must and gives the same history ([`timeline::trim::trim`]).
//!
//! One log at a time on a thread of the lowest priority, resting twice as long as it worked after each. While anything
//! else goes on ([`Engine::trim_blocked`]: an upload, a rebuild, an import, an export, a move, a repair, compaction) it
//! waits, holding nothing; the write gate is held for one swap at a time. A stop, a crash or a restart at any point
//! leaves each log whole or trimmed, never between, and the next pass goes on.
//!
//! What it did is kept a month at a time (`trim/<key>/<YYYY-MM>`), so a day is not looked at again while nothing in it
//! changed. That is a cache: the truth is the note each trimmed log carries. A server that never had it on writes
//! nothing.

use crate::records::{self, DAY_MS, LogEntry, NS, Outcome};
use crate::{Engine, Result, lock, now_ms};
use ingest::TrimNote;
use ingest::store::{PackError, Swap, Version};
use model::{Car, CarId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use timeline::trim::Whole;

/// The fewest days a log is left whole.
pub const MIN_DAYS: u64 = 30;
/// The first pass after the server started, and the time between two.
const FIRST: Duration = Duration::from_secs(600);
const EVERY: Duration = Duration::from_secs(6 * 3600);
/// How often it is looked at whether a pass is due.
const LOOK: Duration = Duration::from_secs(5);
/// While something else goes on, looked at again this often.
const WAIT: Duration = Duration::from_secs(1);
/// Every wait goes in steps this long, a stop looked at after each.
const STEP: Duration = Duration::from_millis(100);
/// The rest after a log is twice the time it took, this long at most.
const REST_MAX: Duration = Duration::from_secs(5);
/// A log larger than this is left whole. (The bridge closes one at 48 MB, before it is packed.)
const MAX_LOG: usize = 64 << 20;

/// Why a log is left whole that is looked at again at every pass: the others stay whole until the list of messages
/// changes. (`not_read`, `not_written`: a disk that failed once may do later.)
const AGAIN: [&str; 6] = ["too_new", "not_verified", "not_decoded", "no_sidecar", "not_read", "not_written"];

/// What else goes on that trimming waits for (`import`, `export`, `move`, `clock`): the web side's to say. Asked before
/// every log and again before every swap.
pub type TrimBlocker = Arc<dyn Fn() -> Option<&'static str> + Send + Sync>;

/// Trimming as it is now, for the Storage panel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CanTrim {
    pub enabled: bool,
    pub days: u64,
    /// `off`, `waiting` (between two passes, or for what `why` says) or `running`.
    pub state: &'static str,
    /// What a pass under way waits for: `starting`, `moved`, `rebuild`, `repair`, `compaction`, `busy`, `import`,
    /// `export`, `move` or `clock`.
    pub why: Option<&'static str>,
    pub trimmed_logs: u64,
    /// The bytes of the logs trimmed, as they were uploaded and as they are now.
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub saved_bytes: u64,
    /// Logs old enough and not looked at yet, and the bytes of their days on disk (`None`: not counted yet).
    pub left_logs: Option<u64>,
    pub left_bytes: Option<u64>,
    /// Logs old enough that were left whole, and how many for which reason.
    pub whole_logs: u64,
    pub whole: BTreeMap<String, u64>,
    /// When the last log was trimmed or left whole.
    pub progress_ms: Option<u64>,
    /// When the last pass got to its end (since the server started).
    pub finished_ms: Option<u64>,
    pub last_error: Option<String>,
}

/// One day of a CAN key's logs, as a pass left it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TrimDay {
    /// The files of its own the day had in the key's folder, and all its bytes on disk: while both are the same, nothing
    /// came or went ([`UNFINISHED`]: the pass was not done with it).
    files: u64,
    bytes: u64,
    /// The list of messages it was trimmed to.
    set: String,
    trimmed: u64,
    before: u64,
    after: u64,
    frames_before: u64,
    frames_after: u64,
    /// The logs left whole, by the reason.
    whole: BTreeMap<String, Vec<String>>,
}

const UNFINISHED: u64 = u64::MAX;

type Month = BTreeMap<String, TrimDay>;

impl TrimDay {
    fn trimmed(&mut self, n: &TrimNote) {
        self.trimmed += 1;
        self.before += n.length;
        self.after += n.trimmed_length;
        self.frames_before += n.frames_before;
        self.frames_after += n.frames_after;
    }

    fn whole(&mut self, name: &str, why: &str) {
        self.whole.entry(why.to_string()).or_default().push(name.to_string());
    }

    /// The logs that are not looked at again while the list of messages is the same, each with why.
    fn settled(&self) -> impl Iterator<Item = (&str, &str)> {
        self.whole
            .iter()
            .filter(|(why, _)| !AGAIN.contains(&why.as_str()))
            .flat_map(|(why, names)| names.iter().map(move |n| (n.as_str(), why.as_str())))
    }
}

/// A month's days added up.
#[derive(Debug, Clone, Default)]
struct Sums {
    trimmed: u64,
    before: u64,
    after: u64,
    whole: BTreeMap<String, u64>,
}

fn sums(m: &Month) -> Sums {
    let mut s = Sums::default();
    for d in m.values() {
        s.trimmed += d.trimmed;
        s.before += d.before;
        s.after += d.after;
        for (why, names) in &d.whole {
            *s.whole.entry(why.clone()).or_default() += names.len() as u64;
        }
    }
    s
}

/// The setting, and the pass under way.
#[derive(Default)]
pub(crate) struct Trim {
    /// Whether it is on, and after how many days (`None`: the web side has not said yet).
    setting: Option<(bool, u64)>,
    blocker: Option<TrimBlocker>,
    /// Turned on, or changed, since the last pass began: one is due at once.
    asked: bool,
    running: bool,
    why: Option<&'static str>,
    finished: Option<Instant>,
    finished_ms: Option<u64>,
    progress_ms: Option<u64>,
    last_error: Option<String>,
    /// The kept months' sums, by their key (`None`: not read yet).
    months: Option<BTreeMap<String, Sums>>,
    /// Old logs of cars whose DBC set is not certain.
    unknown: u64,
    left: Option<(u64, u64)>,
    /// For tests: the time it is (`None`: the server's clock).
    clock: Option<u64>,
}

/// A day to look at.
struct Due {
    car: CarId,
    key: String,
    day: String,
    logs: u64,
    bytes: u64,
}

/// What a log is trimmed to: the set's name, and the short name of its list of messages.
#[derive(Clone, PartialEq, Eq)]
struct Set {
    profile: &'static str,
    name: String,
}

/// What a log is to a pass.
enum One {
    /// Trimmed already.
    Already(Box<TrimNote>),
    Whole(&'static str),
    Ready(Box<TrimNote>, Vec<u8>),
}

/// How a swap went.
enum Swapped {
    Done,
    /// Something changed meanwhile, or a log turned out too young: another pass.
    Changed,
    /// Its new file could not be made or did not read back: the logs stay whole, and are tried again.
    Refused,
    /// The pass ends here.
    Stop,
}

/// The pass is over, however its thread ends.
struct Running(Engine);

impl Drop for Running {
    fn drop(&mut self) {
        let mut t = lock(&self.0.inner.trim);
        t.running = false;
        t.why = None;
    }
}

/// The word of a reason kept by an earlier pass.
fn kept_word(why: &str) -> &'static str {
    match why {
        "bus_unknown" => "bus_unknown",
        "too_large" => "too_large",
        "not_worth" => "not_worth",
        "not_same" => "not_same",
        _ => "unreadable",
    }
}

fn month_key(key: &str, day: &str) -> String {
    format!("trim/{key}/{}", &day[..7])
}

/// The number of a day named `YYYY-MM-DD` (as the store gives them), as records count them.
fn day_number(day: &str) -> Option<u32> {
    let ms = trust::name::parse_stamp(&format!("{}T000000Z", day.replace('-', "")))?;
    Some(records::day_of(u64::try_from(ms).ok()?))
}

/// The DBC set a car's logs are trimmed for: only when the car itself said which it is (its VIN came in its frames, and
/// the set is made for that model), and nobody chose another by hand.
fn certain(c: &Car) -> bool {
    c.vin.as_ref().is_some_and(|v| v.profile_sure() && c.profile_setting.is_none_or(|p| p == v.profile()))
}

/// Whether a log is older than `days` by both clocks: the one of the device that recorded it (the start in its name)
/// and the server's own (when it came). A device whose clock was behind makes a new log look old.
fn old_enough(name: &str, arrived_ms: u64, days: u64, now: u64) -> bool {
    let started = trust::LogName::parse(name).and_then(|n| u64::try_from(n.started_ms).ok());
    let long = days.max(MIN_DAYS).saturating_mul(DAY_MS);
    started.is_some_and(|t| t.max(arrived_ms).saturating_add(long) <= now)
}

fn set_of(c: &Car) -> Set {
    let profile = c.profile().dbc_name();
    let text = timeline::identified::set_text(dbc::Profile::from_name(profile));
    Set { profile, name: hex::encode(Sha256::digest(text.as_bytes()))[..16].to_string() }
}

impl Engine {
    /// The setting `can_trim`: whether logs older than `days` are trimmed (never under [`MIN_DAYS`]). Turned on, or
    /// changed while on, a pass begins within seconds; turned off, one under way ends before its next swap. The first
    /// call is the server's start telling what is set.
    pub fn set_can_trim(&self, enabled: bool, days: u64) {
        let new = (enabled, days.max(MIN_DAYS));
        let mut t = lock(&self.inner.trim);
        t.asked = enabled && (t.asked || t.setting.is_some_and(|was| was != new));
        t.setting = Some(new);
    }

    /// Gives the engine what else goes on in the server that trimming waits for ([`TrimBlocker`]). Until it is given,
    /// nothing is trimmed. One given later replaces it (a web side started again).
    pub fn set_trim_blocker(&self, f: TrimBlocker) {
        lock(&self.inner.trim).blocker = Some(f);
    }

    /// For tests: the time it is for the logs' ages (`None`: the server's clock). The store's own least age goes by the
    /// server's clock whatever is set here.
    #[doc(hidden)]
    pub fn set_trim_clock_for_tests(&self, now: Option<u64>) {
        lock(&self.inner.trim).clock = now;
    }

    fn trim_clock(&self) -> u64 {
        lock(&self.inner.trim).clock.unwrap_or_else(now_ms)
    }

    /// What keeps logs from being trimmed now (`None`: nothing).
    pub fn trim_blocked(&self) -> Option<&'static str> {
        let (on, blocker) = {
            let t = lock(&self.inner.trim);
            (t.setting.is_some_and(|s| s.0), t.blocker.clone())
        };
        if !on {
            return Some("off");
        }
        let Some(blocker) = blocker else { return Some("starting") };
        if self.is_moved_away() {
            return Some("moved");
        }
        // (a rebuild's record that doesn't read counts as one)
        if self.full_worker_running()
            || self.job_running()
            || self.full_rebuild_status().map_or(true, |r| r.is_some_and(|r| r.running()))
        {
            return Some("rebuild");
        }
        if !lock(&self.inner.repairing).is_empty() {
            return Some("repair");
        }
        if self.compact_running() {
            return Some("compaction");
        }
        if self.queued() > 0 || self.store().receiving() {
            return Some("busy");
        }
        blocker()
    }

    /// The kept months' sums, read from the store the first time.
    fn trim_months(&self) -> Result<()> {
        if lock(&self.inner.trim).months.is_some() {
            return Ok(());
        }
        let mut all = BTreeMap::new();
        for k in self.db().kv().keys(NS)?.into_iter().filter(|k| k.starts_with("trim/")) {
            if let Some(m) = records::kept::<Month>(self.db(), NS, &k)? {
                all.insert(k, sums(&m));
            }
        }
        // (one read meanwhile stands: a pass may have added to it since)
        lock(&self.inner.trim).months.get_or_insert(all);
        Ok(())
    }

    /// Trimming as it is now. Writes nothing.
    pub fn can_trim(&self) -> CanTrim {
        if let Err(e) = self.trim_months() {
            tracing::debug!("trimming CAN logs: what was done so far did not read: {e}");
        }
        let t = lock(&self.inner.trim);
        let (enabled, days) = t.setting.unwrap_or((false, MIN_DAYS));
        let mut out = CanTrim {
            enabled,
            days,
            state: match (enabled, t.running && t.why.is_none()) {
                (false, _) => "off",
                (true, true) => "running",
                (true, false) => "waiting",
            },
            why: t.why.filter(|_| enabled && t.running),
            left_logs: t.left.map(|l| l.0),
            left_bytes: t.left.map(|l| l.1),
            progress_ms: t.progress_ms,
            finished_ms: t.finished_ms,
            last_error: t.last_error.clone(),
            ..CanTrim::default()
        };
        for s in t.months.iter().flat_map(|m| m.values()) {
            out.trimmed_logs += s.trimmed;
            out.before_bytes += s.before;
            out.after_bytes += s.after;
            for (why, n) in &s.whole {
                *out.whole.entry(why.clone()).or_default() += n;
            }
        }
        if t.unknown > 0 {
            out.whole.insert("profile_unknown".into(), t.unknown);
        }
        out.whole_logs = out.whole.values().sum();
        out.saved_bytes = out.before_bytes.saturating_sub(out.after_bytes);
        out
    }

    /// Starts the passes (call once, inside the engine's runtime): the first [`FIRST`] after the start, then one every
    /// [`EVERY`], and one at once when the setting is turned on or changed.
    pub fn trim_automatically(&self) {
        let Ok(rt) = self.handle() else { return };
        let e = self.clone();
        rt.spawn(async move {
            let began = Instant::now();
            loop {
                tokio::time::sleep(LOOK).await;
                let due = {
                    let t = lock(&e.inner.trim);
                    let since = t.finished.map_or(began.elapsed() >= FIRST, |f| f.elapsed() >= EVERY);
                    t.setting.is_some_and(|s| s.0) && !t.running && (t.asked || since)
                };
                if due {
                    e.trim_start();
                }
            }
        });
    }

    /// Starts a pass on a thread of its own, unless one runs or the engine is stopping.
    fn trim_start(&self) {
        // (it writes the data folder: a stop of the server waits for it, and it ends at its next step)
        let Some(writer) = self.writer() else { return };
        let Some(running) = self.trim_begin() else { return };
        let spawned = std::thread::Builder::new().name("can-trim".into()).spawn(move || {
            let _writer = writer;
            // the lowest priority (this thread's only): the system gives its disk work the lowest too
            #[cfg(unix)]
            let _ = rustix::process::nice(19);
            let running = running;
            running.0.trim_and_note(true);
        });
        if let Err(e) = spawned {
            tracing::warn!("trimming CAN logs: not started: {e}");
        }
    }

    fn trim_begin(&self) -> Option<Running> {
        let mut t = lock(&self.inner.trim);
        if t.running {
            return None;
        }
        t.running = true;
        t.asked = false;
        t.why = None;
        Some(Running(self.clone()))
    }

    /// One pass here and now, without the rests between two logs (tests). Whether it got to its end.
    #[doc(hidden)]
    pub fn trim_now(&self) -> bool {
        self.trim_begin().is_some_and(|r| r.0.trim_and_note(false))
    }

    /// Runs a pass and notes how it went. Whether it got to its end.
    fn trim_and_note(&self, rest: bool) -> bool {
        let r = self.trim_pass(rest);
        let mut t = lock(&self.inner.trim);
        match r {
            // turned off, changed or stopping
            Ok(false) => false,
            Ok(true) => {
                (t.finished, t.finished_ms) = (Some(Instant::now()), Some(now_ms()));
                true
            }
            Err(e) => {
                // (nothing was lost: a log whose swap failed is still whole)
                tracing::warn!("trimming CAN logs stopped: {e}; it is tried again later");
                (t.finished, t.last_error) = (Some(Instant::now()), Some(e.to_string()));
                false
            }
        }
    }

    /// Waits until nothing else goes on. `false`: the pass ends (turned off, the days changed, the engine stopping).
    fn trim_go(&self, days: u64) -> bool {
        loop {
            if self.is_stopping() || lock(&self.inner.trim).setting != Some((true, days)) {
                return false;
            }
            let why = self.trim_blocked();
            if why == Some("off") {
                return false;
            }
            lock(&self.inner.trim).why = why;
            if why.is_none() {
                return true;
            }
            self.trim_sleep(WAIT);
        }
    }

    /// Sleeps in steps, a stop ending it.
    fn trim_sleep(&self, long: Duration) {
        let until = Instant::now() + long;
        while !self.is_stopping() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            std::thread::sleep(left.min(STEP));
        }
    }

    fn trim_pass(&self, rest: bool) -> Result<bool> {
        let Some((true, days)) = lock(&self.inner.trim).setting else { return Ok(false) };
        let Some(data) = self.store().dir().parent().map(Path::to_path_buf) else { return Ok(false) };
        let gate = gate::Gate::open(&data).map_err(|e| crate::Error::Store(format!("the write gate: {e}")))?;
        self.trim_months()?;
        let Some(due) = self.trim_plan(days)? else { return Ok(false) };
        // (said once a pass went well: what failed before this one is over)
        lock(&self.inner.trim).last_error = None;
        for d in due {
            if !self.trim_day(&gate, &d, days, rest)? {
                return Ok(false);
            }
            let mut t = lock(&self.inner.trim);
            t.left = t.left.map(|(n, b)| (n.saturating_sub(d.logs), b.saturating_sub(d.bytes)));
        }
        Ok(true)
    }

    /// The days old enough that have something to look at, car by car and key by key, oldest first; what is left to do
    /// is counted on the way. `None`: the pass ends.
    fn trim_plan(&self, days: u64) -> Result<Option<Vec<Due>>> {
        let (mut due, mut left, mut unknown) = (Vec::new(), (0u64, 0u64), 0u64);
        for car in crate::query::all_cars(self).map_err(|e| crate::Error::Store(e.to_string()))? {
            if !self.trim_go(days) {
                return Ok(None);
            }
            // (only now, and for each car: the wait may have been for the clock to be set)
            let before_ms = self.trim_clock().saturating_sub(days.saturating_mul(DAY_MS));
            let Some(c) = self.db().car(car)? else { continue };
            let sure = certain(&c);
            let set = set_of(&c);
            let settled = self.trim_car_settled(car)?;
            for key in &c.vehicle_keys {
                let mut month: (String, Month) = Default::default();
                for (day, files, bytes) in self.store().days(key, before_ms) {
                    let decoded = |e: &&LogEntry| e.key == *key && matches!(e.outcome, Outcome::Decoded { .. });
                    let logs = || -> Result<u64> {
                        let Some(n) = day_number(&day) else { return Ok(0) };
                        Ok(records::day_shared(self.db(), car, n)?.logs.values().filter(decoded).count() as u64)
                    };
                    if !sure {
                        unknown += logs()?;
                        continue;
                    }
                    let mk = month_key(key, &day);
                    if month.0 != mk {
                        month = (mk.clone(), records::kept(self.db(), NS, &mk)?.unwrap_or_default());
                    }
                    let noted = month.1.get(&day).filter(|d| d.set == set.name);
                    if let Some(d) = noted
                        && (d.files, d.bytes) == (files, bytes)
                        && !self.trim_again(&c, key, d, days)?
                    {
                        continue;
                    }
                    let done = noted.map_or(0, |d| d.trimmed + d.settled().count() as u64);
                    let logs = logs()?.saturating_sub(done);
                    left = (left.0 + logs, left.1 + bytes);
                    // (a car whose history is being made again is another pass's)
                    if settled {
                        due.push(Due { car, key: key.clone(), day, logs, bytes });
                    }
                }
            }
        }
        let mut t = lock(&self.inner.trim);
        t.left = Some(left);
        t.unknown = unknown;
        Ok(Some(due))
    }

    /// Whether nothing of the car's history is owed: no rebuild asked for or under way, no window to build, nothing
    /// made by another version's rules.
    fn trim_car_settled(&self, car: CarId) -> Result<bool> {
        let db = self.db();
        Ok(!self.version_held(car)
            && records::dirty(db, car)?.is_empty()
            && records::rebuild_asked(db, car)?.is_empty()
            && records::rebuild_mark(db, car)?.is_none())
    }

    /// Whether a log of the day that was left whole for something that can change may be trimmed now.
    fn trim_again(&self, c: &Car, key: &str, d: &TrimDay, days: u64) -> Result<bool> {
        for name in AGAIN.iter().filter_map(|why| d.whole.get(*why)).flatten() {
            if self.trim_may(c, key, name, days)?.is_ok() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a log's age and records allow it to be trimmed: its sidecar, or why it is left whole. Cheap to say no.
    fn trim_may(
        &self,
        c: &Car,
        key: &str,
        name: &str,
        days: u64,
    ) -> Result<std::result::Result<serde_json::Value, &'static str>> {
        let Some(r) = self.judge().record_here(key, name) else { return Ok(Err("not_verified")) };
        if r.status != ingest::judge::Status::Verified || r.link.is_none() || r.before.is_some() {
            return Ok(Err("not_verified"));
        }
        if !old_enough(name, r.arrived_ms, days, self.trim_clock()) {
            return Ok(Err("too_new"));
        }
        let profile = c.profile().dbc_name();
        let made = records::entry(self.db(), c.id, name)?.is_some_and(|e| {
            matches!(e.outcome, Outcome::Decoded { .. })
                && crate::pipeline::fresh(&e, &r, profile)
                && !self.log_to_redo(name, &e, &r)
        });
        if !made {
            return Ok(Err("not_decoded"));
        }
        let Ok(Some(side)) = self.store().read_here(&format!("{name}.json")) else { return Ok(Err("no_sidecar")) };
        let sha = hex::encode(Sha256::digest(side.as_slice()));
        if r.sidecar_sha256.as_ref().is_some_and(|s| !s.eq_ignore_ascii_case(&sha)) {
            return Ok(Err("no_sidecar"));
        }
        Ok(serde_json::from_slice(&side).map_err(|_| "no_sidecar"))
    }

    /// Why a log that did not read stays whole: it is damaged (reading it again gives the same), or the read failed.
    fn trim_unread(&self, name: &str) -> &'static str {
        if matches!(self.store().read_found_here(name), Ok(None)) { "unreadable" } else { "not_read" }
    }

    /// Reads one log and trims it in memory. `settled`: the logs an earlier pass left whole for good.
    fn trim_one(
        &self,
        c: &Car,
        key: &str,
        name: &str,
        set: &Set,
        days: u64,
        settled: &BTreeMap<String, String>,
    ) -> Result<One> {
        match self.store().trimmed(name) {
            Ok(Some(n)) => return Ok(One::Already(Box::new(n))),
            Ok(None) => {}
            Err(_) => return Ok(One::Whole(self.trim_unread(name))),
        }
        if let Some(why) = settled.get(name) {
            return Ok(One::Whole(kept_word(why)));
        }
        let side = match self.trim_may(c, key, name, days)? {
            Ok(side) => side,
            Err(why) => return Ok(One::Whole(why)),
        };
        let Ok(Some(xz)) = self.store().read_here(name) else { return Ok(One::Whole(self.trim_unread(name))) };
        if xz.len() > MAX_LOG {
            return Ok(One::Whole("too_large"));
        }
        // the very bytes its check was made of
        let sha = hex::encode(Sha256::digest(xz.as_slice()));
        let same = self.judge().record_here(key, name).is_some_and(|r| {
            let (was, len) = r.original();
            was.is_some_and(|w| w.eq_ignore_ascii_case(&sha)) && len.is_none_or(|l| l == xz.len() as u64)
        });
        if !same {
            return Ok(One::Whole("not_verified"));
        }
        let profile = dbc::Profile::from_name(set.profile);
        let t = match timeline::trim::trim(&xz, &side, profile, self.options().sample, self.gps_layout(c.id)?) {
            Ok(t) => t,
            Err(why) => {
                if let Whole::NotSame(what) = why {
                    // (not the name: it holds the car's key, and the server's log is kept in the clear)
                    tracing::warn!("trimming CAN logs: a log of car {} stays whole, its proof failed: {what}", c.id);
                }
                return Ok(One::Whole(why.word()));
            }
        };
        let note = TrimNote {
            sha256: sha,
            length: xz.len() as u64,
            trimmed_sha256: hex::encode(Sha256::digest(&t.xz)),
            trimmed_length: t.xz.len() as u64,
            trimmed_ms: now_ms(),
            profile: set.profile.to_string(),
            set: set.name.clone(),
            frames_before: t.frames_before,
            frames_after: t.frames_after,
        };
        Ok(One::Ready(Box::new(note), t.xz))
    }

    /// Inside the write gate, once nothing else goes on. `None`: the pass ends.
    fn trim_pass_in(&self, gate: &gate::Gate, days: u64) -> Option<gate::Pass> {
        loop {
            if !self.trim_go(days) {
                return None;
            }
            // (in short steps, a stop looked at between: the server's stop pauses the gate first)
            match gate.enter(STEP) {
                // what began while it waited is given way to
                Ok(p) if self.trim_blocked().is_none() => return Some(p),
                Ok(_) | Err(gate::Refused::Busy) => {}
                Err(gate::Refused::Closed(_) | gate::Refused::Io(_)) => return None,
            }
        }
    }

    /// Puts trimmed logs in place, inside the write gate, after a last look at what allowed it.
    #[allow(clippy::too_many_arguments)]
    fn trim_swap(
        &self,
        gate: &gate::Gate,
        days: u64,
        car: CarId,
        key: &str,
        set: &Set,
        names: &[&str],
        swap: impl FnOnce() -> Result<Swap, PackError>,
    ) -> Result<Swapped> {
        let Some(_pass) = self.trim_pass_in(gate, days) else { return Ok(Swapped::Stop) };
        let Some(c) = self.db().car(car)?.filter(|c| certain(c) && set_of(c) == *set) else {
            return Ok(Swapped::Changed);
        };
        if !self.trim_car_settled(car)? {
            return Ok(Swapped::Changed);
        }
        for name in names {
            if self.trim_may(&c, key, name, days)?.is_err() {
                return Ok(Swapped::Changed);
            }
        }
        match swap() {
            Ok(Swap::Done { .. }) => Ok(Swapped::Done),
            Ok(Swap::Changed) | Err(PackError::TooYoung) => Ok(Swapped::Changed),
            // a disk that is full or fails: the pass ends, every log as it was
            Err(PackError::Io(e)) => Err(e.into()),
            Err(e) => {
                tracing::warn!("trimming CAN logs: {} log(s) of car {car} stay whole: {e}", names.len());
                lock(&self.inner.trim).last_error = Some(e.to_string());
                Ok(Swapped::Refused)
            }
        }
    }

    /// The day as it was left, kept with its month (and in the sums).
    fn trim_note(&self, key: &str, day: &str, d: TrimDay) -> Result<()> {
        let mk = month_key(key, day);
        let mut m: Month = records::kept(self.db(), NS, &mk)?.unwrap_or_default();
        if m.insert(day.to_string(), d.clone()) != Some(d) {
            records::put(self.db(), NS, &mk, &m)?;
        }
        let mut t = lock(&self.inner.trim);
        t.months.get_or_insert_default().insert(mk, sums(&m));
        t.progress_ms = Some(now_ms());
        Ok(())
    }

    /// Looks at one day's logs. `false`: the pass ends.
    fn trim_day(&self, gate: &gate::Gate, due: &Due, days: u64, rest: bool) -> Result<bool> {
        let (key, day) = (due.key.as_str(), due.day.as_str());
        let Some(c) = self.db().car(due.car)?.filter(certain) else { return Ok(true) };
        let set = set_of(&c);
        let was_pack = self.store().pack_version(key, day);
        let logs = match self.store().day_logs(key, day) {
            Ok(l) => l,
            // a day pack that doesn't open is left exactly as it is
            Err(e) => {
                lock(&self.inner.trim).last_error = Some(e.to_string());
                return Ok(true);
            }
        };
        let kept: Month = records::kept(self.db(), NS, &month_key(key, day))?.unwrap_or_default();
        let settled: BTreeMap<String, String> = kept
            .get(day)
            .filter(|d| d.set == set.name)
            .map(|d| d.settled().map(|(n, why)| (n.to_string(), why.to_string())).collect())
            .unwrap_or_default();
        let mut d = TrimDay { set: set.name.clone(), ..TrimDay::default() };
        let (mut stopped, mut changed) = (false, false);
        // the logs with files of their own: each swapped as soon as it is made
        for (name, _) in &logs.loose {
            if !self.trim_go(days) {
                stopped = true;
                break;
            }
            let began = Instant::now();
            let Some(was) = self.store().version(name) else {
                changed = true;
                continue;
            };
            match self.trim_one(&c, key, name, &set, days, &settled)? {
                One::Already(n) => d.trimmed(&n),
                One::Whole(why) => d.whole(name, why),
                One::Ready(note, xz) => {
                    let swap = || self.store().trim_loose(name, was, &note, &xz);
                    match self.trim_swap(gate, days, c.id, key, &set, &[name.as_str()], swap)? {
                        Swapped::Done => d.trimmed(&note),
                        Swapped::Changed => changed = true,
                        Swapped::Refused => d.whole(name, "not_written"),
                        Swapped::Stop => {
                            stopped = true;
                            break;
                        }
                    }
                }
            }
            self.trim_rest(began, rest);
        }
        // the packed ones: kept in memory until all are made, and the pack written anew once
        let mut new: Vec<(String, TrimNote, Vec<u8>)> = Vec::new();
        for (name, _) in &logs.packed {
            if stopped || !self.trim_go(days) {
                stopped = true;
                break;
            }
            let began = Instant::now();
            match self.trim_one(&c, key, name, &set, days, &settled)? {
                One::Already(n) => d.trimmed(&n),
                One::Whole(why) => d.whole(name, why),
                One::Ready(note, xz) => new.push((name.clone(), *note, xz)),
            }
            self.trim_rest(began, rest);
        }
        if !stopped && let (Some(was), false) = (was_pack, new.is_empty()) {
            let notes: Vec<(String, TrimNote)> = new.iter().map(|(n, note, _)| (n.clone(), note.clone())).collect();
            let names: Vec<&str> = notes.iter().map(|(n, _)| n.as_str()).collect();
            let swap = || self.trim_pack_file(key, day, was, new);
            match self.trim_swap(gate, days, c.id, key, &set, &names, swap)? {
                Swapped::Done => notes.iter().for_each(|(_, n)| d.trimmed(n)),
                Swapped::Changed => changed = true,
                Swapped::Refused => names.iter().for_each(|n| d.whole(n, "not_written")),
                Swapped::Stop => stopped = true,
            }
        }
        // what was done is noted also when the pass ends here (inside the gate; a server that is stopping notes nothing:
        // the next pass reads it from the logs' own notes)
        let Some(_pass) = self.trim_note_gate(gate) else { return Ok(false) };
        (d.files, d.bytes) = (UNFINISHED, 0);
        if !stopped && !changed {
            let now = self.store().days(key, now_ms());
            if let Some((_, files, bytes)) = now.into_iter().find(|(x, _, _)| x == day) {
                (d.files, d.bytes) = (files, bytes);
            }
        }
        self.trim_note(key, day, d)?;
        Ok(!stopped)
    }

    fn trim_pack_file(
        &self,
        key: &str,
        day: &str,
        was: Version,
        logs: Vec<(String, TrimNote, Vec<u8>)>,
    ) -> Result<Swap, PackError> {
        self.store().trim_pack(key, day, was, logs)
    }

    /// The write gate for the note of a day alone, also when trimming was just turned off.
    fn trim_note_gate(&self, gate: &gate::Gate) -> Option<gate::Pass> {
        while !self.is_stopping() && !self.is_moved_away() {
            match gate.enter(STEP) {
                Ok(p) => return Some(p),
                Err(gate::Refused::Busy) => {}
                Err(gate::Refused::Closed(_) | gate::Refused::Io(_)) => return None,
            }
        }
        None
    }

    /// Rests twice as long as the work since `began` took.
    fn trim_rest(&self, began: Instant, rest: bool) {
        lock(&self.inner.trim).progress_ms = Some(now_ms());
        if rest {
            self.trim_sleep((began.elapsed() * 2).min(REST_MAX));
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn days_and_their_months() {
        assert_eq!(day_number("1970-01-02"), Some(1));
        assert_eq!(day_number("2026-01-01"), Some((1_767_225_600_000 / DAY_MS) as u32));
        assert_eq!(day_number("not-a-day"), None);
        assert_eq!(month_key("k1", "2026-01-31"), "trim/k1/2026-01");
    }

    /// Every reason a log stays whole for good reads back as itself from the kept month.
    #[test]
    fn a_kept_reason_is_the_same_reason() {
        for w in [
            Whole::Unreadable,
            Whole::LongLines,
            Whole::BusUnknown,
            Whole::TooLarge,
            Whole::NotWorth,
            Whole::NotSame(""),
        ] {
            assert_eq!(kept_word(w.word()), w.word());
            assert!(!AGAIN.contains(&w.word()));
        }
    }

    /// A log is old by the later of its own start and the day it came here.
    #[test]
    fn a_log_is_old_by_both_clocks() {
        const START: u64 = 1_767_225_600_000;
        let (name, long) = ("k1_20260101T000000Z_1.log.xz", 45 * DAY_MS);
        assert!(old_enough(name, START, 45, START + long));
        assert!(!old_enough(name, START, 45, START + long - 1));
        // it came later than it says it began, or its device's clock was ahead
        assert!(!old_enough(name, START + 1, 45, START + long));
        assert!(old_enough(name, 0, 45, START + long) && !old_enough(name, 0, 45, START + long - 1));
        // never under 30 days, and no time without a name that says one
        assert!(!old_enough(name, START, 0, START + 29 * DAY_MS));
        assert!(!old_enough("x", 0, 45, u64::MAX));
    }

    #[test]
    fn a_month_adds_up() {
        let mut a = TrimDay { before: 100, after: 40, trimmed: 2, ..TrimDay::default() };
        a.whole("x", "not_worth");
        a.whole("y", "not_verified");
        let b = TrimDay { before: 10, after: 5, trimmed: 1, ..TrimDay::default() };
        assert_eq!(a.settled().collect::<Vec<_>>(), [("x", "not_worth")]);
        let s = sums(&Month::from([("2026-01-01".into(), a), ("2026-01-02".into(), b)]));
        assert_eq!((s.trimmed, s.before, s.after, s.whole.values().sum::<u64>()), (3, 110, 45, 2));
    }
}
