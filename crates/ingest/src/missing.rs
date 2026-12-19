//! The logs the server should have but no longer does, so it can ask the CAN Bridge app to send them again.
//!
//! A log stays known after its file is gone: its trust record (with the SHA-256 and length it was stored with, and
//! whether it had a sidecar) and, for a signed log, the next log's chain link (`prev_name`, `prev_sha256`). The scan
//! ([`Judge::scan_missing`]) compares those with what is on disk, per car key:
//!
//! - a log with a record whose stored file is gone, or whose sidecar is gone while the record says it had one;
//! - a chain gap: a verified log names a previous log the server has no record or file of, while older logs of the
//!   same signing key are here (a chain received from its middle is not a gap: its first log's previous one was never
//!   sent here).
//!
//! What it finds is kept sealed per car key, with when it was found:
//!
//! ```text
//! <can>/<vehicleKey>/missing.json    the logs and sidecars missing on the server, and when it last looked
//!                                    (sealed; no file: never looked, none known)
//! ```
//!
//! `GET /api/can/logs/ping` lists them as `wanted` (at most [`WANTED_MAX`], oldest first) for the car its token is
//! tied to. A name leaves the list once it arrives again and is judged with the SHA-256 it was stored with (an upload
//! of a wanted name with other bytes is refused, `409 wanted_mismatch`, unless that SHA-256 was never known), when the
//! scan finds its file back, or when nothing names it any more. (The sidecar of a log that came back without it stays
//! listed while the log has a record, though that names no sidecar now.) The app says which it no longer holds
//! (`not_held` of `POST /api/can/logs/status`): those stay listed for the owner (lost for good), and are no longer
//! asked for. See `docs/can-bridge-wanted.md`.
//!
//! A log "is here" when its stored form exists ([`crate::store::Store::exists`]: the finished file under its name);
//! [`Judge::verify_stored`] hashes it against its record when asked (not during the scan: the scan reads no log but
//! the few whose bad copy is in `quarantine/`).
//!
//! A log whose day pack can't be read is not missing: the pack may hold it, and the store takes nothing over a damaged
//! pack, so the car is not asked for it. Its day is told instead ([`Missing::unreadable_days`]), for the owner to put
//! the pack back from a backup; a name listed before stays listed, not asked for, until its pack reads or is gone.
//!
//! The scan also looks the other way, from the files to the records: a log that was stored but whose judging failed or
//! was cut off (a full disk, a power cut) has no verdict, or an old one ([`Scan::unjudged`]), and is judged then. So is
//! one whose wrong verdict could not be put right while its files did not read ([`crate::again`]), once they do.
//! Every change is made with the car key held (its lock and lock file, as the trust records are), so the server, the
//! scan and an owner's command never write over each other's changes.

use crate::again::LostSidecar;
use crate::judge::{Judge, Record, Status, blocking};
use crate::ledger::{self, Head, Ledger, valid_key};
use crate::store::{Look, PACKS, Store, day_of, now_ms};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::ops::ControlFlow;
use std::path::PathBuf;
use trust::LogName;

/// Names a ping's `wanted` holds at most.
pub const WANTED_MAX: usize = 500;
/// The file of a car key's missing logs.
pub const FILE: &str = "missing.json";
/// How often the server looks for missing logs (and once at start-up).
pub const SCAN_EVERY_MS: u64 = 24 * 3600 * 1000;

/// How a missing log is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Known {
    /// Its trust record: it was stored here.
    Record,
    /// Only from the next log's chain link: it never arrived here, or its record is gone too.
    Chain,
}

/// One log (or sidecar) missing on the server.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MissingLog {
    /// When the scan first found it missing.
    pub found_ms: u64,
    pub known: Known,
    /// The SHA-256 and length it was stored with (a chain gap: the SHA-256 the next log names), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<u64>,
    /// Its log's verdict when it was found missing (`None`: known from the chain only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Status>,
    /// When a ping first asked the car for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_ms: Option<u64>,
    /// When the app last asked about it (`POST /api/can/logs/status`): it still holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_ms: Option<u64>,
    /// When the app said it no longer holds it either: lost for good, no longer asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone_ms: Option<u64>,
    /// Its day's pack can't be read now, so whether it is missing can't be told: not asked for and not counted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unreadable: bool,
}

/// A car key's missing logs.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Missing {
    pub v: u32,
    /// When the scan last looked at this key.
    #[serde(default)]
    pub scanned_ms: Option<u64>,
    /// By name (a log's, or a sidecar's `<log>.json`).
    #[serde(default)]
    pub logs: BTreeMap<String, MissingLog>,
    /// The UTC days (`YYYY-MM-DD`) whose pack the scan could not read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unreadable_days: Vec<String>,
}

/// What a scan of one key found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    /// Names found missing by this scan that were not on the list before, oldest first.
    pub new: Vec<String>,
    /// On the list now and still asked for.
    pub wanted: usize,
    /// On the list now, and the car no longer has them either.
    pub gone: usize,
    /// The UTC days (`YYYY-MM-DD`) whose pack can't be read, that the scan before could.
    pub unreadable: Vec<String>,
    /// Stored logs (or their sidecars) that were never judged, or whose wrong verdict can be put right now, oldest
    /// first: for [`Judge::judge_left`].
    pub unjudged: Vec<String>,
}

/// The counts the owner's pages show of a car key's missing logs.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Counts {
    /// Still asked for.
    pub wanted: u64,
    /// The car no longer has them either.
    pub gone: u64,
    /// The start (from its name) of the oldest still asked for, and of the oldest gone.
    pub oldest_ms: Option<u64>,
    pub gone_oldest_ms: Option<u64>,
    /// When the first of those still asked for was found missing, and first asked for.
    pub found_ms: Option<u64>,
    pub asked_ms: Option<u64>,
    /// When the scan last looked.
    pub scanned_ms: Option<u64>,
}

impl Missing {
    /// The names still asked for, oldest first (by their start, then their sequence; a log before its sidecar).
    pub fn wanted(&self) -> Vec<String> {
        let asked = |m: &MissingLog| m.gone_ms.is_none() && !m.unreadable;
        let mut v: Vec<&String> = self.logs.iter().filter(|(_, m)| asked(m)).map(|(n, _)| n).collect();
        v.sort_by_key(|n| order(n));
        v.into_iter().take(WANTED_MAX).cloned().collect()
    }

    pub fn counts(&self) -> Counts {
        let mut c = Counts { scanned_ms: self.scanned_ms, ..Counts::default() };
        for (name, m) in self.logs.iter().filter(|(_, m)| !m.unreadable) {
            let start = LogName::parse(name).and_then(|n| u64::try_from(n.started_ms).ok());
            let min = |a: Option<u64>, b: Option<u64>| match (a, b) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            match m.gone_ms {
                Some(_) => {
                    c.gone += 1;
                    c.gone_oldest_ms = min(c.gone_oldest_ms, start);
                }
                None => {
                    c.wanted += 1;
                    c.oldest_ms = min(c.oldest_ms, start);
                    c.found_ms = min(c.found_ms, Some(m.found_ms));
                    c.asked_ms = min(c.asked_ms, m.asked_ms);
                }
            }
        }
        c
    }
}

/// A name's place in "oldest first".
fn order(name: &str) -> (i64, u32, bool, String) {
    match LogName::parse(name) {
        Some(n) => (n.started_ms, n.seq, n.sidecar, name.to_string()),
        None => (i64::MAX, u32::MAX, true, name.to_string()),
    }
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn bad_key() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not a CAN Bridge key")
}

/// The stored files of a car key as a scan sees them, one UTC day after the other (its records come in name order):
/// each day's pack is opened once for all its names, also one that can't be read.
struct Stored<'a> {
    store: &'a Store,
    key: &'a str,
    /// The day the scan is at, and the names in its pack.
    day: Option<String>,
    pack: HashSet<String>,
    /// The days looked at so far, and those whose pack can't be read.
    days: HashSet<String>,
    unreadable: BTreeSet<String>,
    unjudged: BTreeSet<String>,
}

impl<'a> Stored<'a> {
    fn new(store: &'a Store, key: &'a str) -> Stored<'a> {
        Stored {
            store,
            key,
            day: None,
            pack: HashSet::new(),
            days: HashSet::new(),
            unreadable: BTreeSet::new(),
            unjudged: BTreeSet::new(),
        }
    }

    /// The scan comes to `day`. `known`: the logs with a record met so far.
    fn turn_to(&mut self, day: &str, known: &HashSet<Box<str>>) {
        if self.day.as_deref() == Some(day) {
            return;
        }
        self.leave(known);
        match self.store.pack_names(self.key, day) {
            Ok(names) => self.pack = names,
            Err(e) => {
                tracing::error!("CAN logs: the logs packed on {day} of a car can't be read: {e}");
                self.unreadable.insert(day.to_string());
            }
        }
        self.days.insert(day.to_string());
        self.day = Some(day.to_string());
    }

    /// The records of the day are all met: the logs in its pack that have none were never judged.
    fn leave(&mut self, known: &HashSet<Box<str>>) {
        let names = std::mem::take(&mut self.pack);
        self.unjudged.extend(names.into_iter().filter(|n| no_record(n, known)));
    }

    /// Every record is met: the packs of days with no record, and the car's folder.
    fn finish(&mut self, known: &HashSet<Box<str>>) {
        for (day, _) in self.store.pack_sizes(self.key) {
            if !self.days.contains(&day) {
                self.turn_to(&day, known);
            }
        }
        self.leave(known);
        let names = self.store.folder_names(self.key);
        self.unjudged.extend(names.into_iter().filter(|n| no_record(n, known)));
    }

    fn look(&mut self, name: &str) -> Look {
        if self.store.in_folder(name) {
            return Look::Here;
        }
        let Some(day) = LogName::parse(name).map(|n| day_of(n.started_ms)) else { return Look::Gone };
        if self.unreadable.contains(&day) {
            return Look::Unreadable;
        }
        if self.day.as_deref() == Some(day.as_str()) && self.pack.contains(name) {
            return Look::Here;
        }
        // (asked of the pack as it is now: the file may have been packed since the day's names were read)
        let look = self.store.look(name);
        if look == Look::Unreadable {
            self.unreadable.insert(day);
        }
        look
    }
}

/// Whether a stored file is a log with no record among `known`.
fn no_record(name: &str, known: &HashSet<Box<str>>) -> bool {
    !known.contains(name) && LogName::parse(name).is_some_and(|n| !n.sidecar)
}

/// Whether a log judged without its sidecar `side`, which is here now, is to be judged again with it. An unsigned one
/// is used as it is: only when the sidecar is signed (with another one nothing is gained, and a car paired since would
/// have its data refused).
fn worth_judging(store: &Store, r: &Record, side: &str) -> bool {
    if r.status != Status::Unsigned {
        return true;
    }
    let json = store.read_here(side).ok().flatten().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    json.is_some_and(|v| v["integrity"]["signed"] == true)
}

/// One key's missing-logs file.
pub(crate) struct File {
    path: PathBuf,
    label: String,
    vault: std::sync::Arc<vault::Vault>,
}

impl File {
    fn read(&self) -> io::Result<Missing> {
        match self.vault.read_file(&self.path, &self.label).map_err(other)? {
            Some(b) => serde_json::from_slice(&b).map_err(other),
            None => Ok(Missing::default()),
        }
    }

    /// Writes it (sealed, whole or not at all); an empty list that was never scanned leaves no file.
    fn write(&self, m: &Missing) -> io::Result<()> {
        if m.logs.is_empty() && m.scanned_ms.is_none() {
            return ledger::remove_if_there(&self.path);
        }
        let mut m = m.clone();
        m.v = 1;
        let bytes = serde_json::to_vec(&m).map_err(other)?;
        ledger::write_sealed(&self.vault, &self.path, &self.label, |w| w.write_all(&bytes))
    }
}

impl Judge {
    pub(crate) fn missing_file(&self, key: &str) -> File {
        File {
            path: self.dir.join(key).join(FILE),
            label: format!("can/{key}/{FILE}"),
            vault: self.store.vault().clone(),
        }
    }

    /// Whether a car key may have missing logs at all (its file is there): a stat, for the upload path.
    fn may_miss(&self, key: &str) -> bool {
        valid_key(key) && self.dir.join(key).join(FILE).exists()
    }

    /// A car key's missing logs as last written (none: an empty list).
    pub async fn missing(&self, key: &str) -> io::Result<Missing> {
        if !valid_key(key) {
            return Err(bad_key());
        }
        if !self.may_miss(key) {
            return Ok(Missing::default());
        }
        let f = self.missing_file(key);
        blocking(move || f.read()).await
    }

    /// [`Judge::missing`] on this thread (a blocking one).
    pub fn missing_here(&self, key: &str) -> io::Result<Missing> {
        if !valid_key(key) {
            return Err(bad_key());
        }
        if !self.may_miss(key) {
            return Ok(Missing::default());
        }
        self.missing_file(key).read()
    }

    /// Changes a key's missing logs with the key held: `change` says whether it changed anything (only then is the
    /// file written).
    async fn change_missing(
        &self,
        key: &str,
        change: impl FnOnce(&mut Missing) -> bool + Send + 'static,
    ) -> io::Result<Missing> {
        let _held = self.hold(key).await?;
        let f = self.missing_file(key);
        blocking(move || {
            let mut m = f.read()?;
            if change(&mut m) {
                f.write(&m)?;
            }
            Ok(m)
        })
        .await
    }

    /// The names to put in a ping's `wanted` for a car key, oldest first, at most [`WANTED_MAX`]. The first time a
    /// name is asked for is written down.
    pub async fn wanted(&self, key: &str) -> io::Result<Vec<String>> {
        let m = self.missing(key).await?;
        let wanted = m.wanted();
        if wanted.iter().all(|n| m.logs.get(n).is_some_and(|l| l.asked_ms.is_some())) {
            return Ok(wanted);
        }
        let now = now_ms();
        let m = self
            .change_missing(key, move |m| {
                let mut changed = false;
                for n in m.wanted() {
                    if let Some(l) = m.logs.get_mut(&n).filter(|l| l.asked_ms.is_none()) {
                        l.asked_ms = Some(now);
                        changed = true;
                    }
                }
                changed
            })
            .await?;
        Ok(m.wanted())
    }

    /// What a status question told of a car key's missing logs: `asked` names the app holds (it asked about them),
    /// `not_held` names it no longer has. Nothing is read or written for a key with none missing.
    pub async fn told_status(&self, key: &str, asked: &[String], not_held: &[String]) -> io::Result<()> {
        if !self.may_miss(key) || (asked.is_empty() && not_held.is_empty()) {
            return Ok(());
        }
        let m = self.missing(key).await?;
        let held: Vec<String> = asked.iter().filter(|n| m.logs.contains_key(*n)).cloned().collect();
        let gone: Vec<String> =
            not_held.iter().filter(|n| m.logs.get(*n).is_some_and(|l| l.gone_ms.is_none())).cloned().collect();
        if held.is_empty() && gone.is_empty() {
            return Ok(());
        }
        let now = now_ms();
        self.change_missing(key, move |m| {
            let mut changed = false;
            for n in &held {
                if let Some(l) = m.logs.get_mut(n) {
                    // it still has it: asked for again even if it once said otherwise
                    l.held_ms = Some(now);
                    l.gone_ms = None;
                    changed = true;
                }
            }
            for n in &gone {
                if let Some(l) = m.logs.get_mut(n).filter(|l| l.gone_ms.is_none()) {
                    l.gone_ms = Some(now);
                    changed = true;
                }
            }
            changed
        })
        .await?;
        Ok(())
    }

    /// The SHA-256 an upload of `name` must have, when it is a wanted name whose original SHA-256 is known: an
    /// upload with another one is refused (`409 wanted_mismatch`). `None`: not wanted, or its SHA-256 never known.
    pub async fn wanted_sha256(&self, name: &str) -> Option<String> {
        let n = LogName::parse(name)?;
        let m = self.missing(n.vehicle_key).await.ok()?;
        m.logs.get(name).and_then(|l| l.sha256.clone())
    }

    /// Hashes a stored log (or sidecar) against what its record says it was stored with: `Some(true)` it matches,
    /// `Some(false)` it differs, `None` not here or nothing recorded to compare with.
    pub async fn verify_stored(&self, name: &str) -> io::Result<Option<bool>> {
        let Some(n) = LogName::parse(name) else { return Ok(None) };
        if !self.store.exists(name) {
            return Ok(None);
        }
        let log = name.strip_suffix(".json").unwrap_or(name);
        let Some(rec) = self.record(n.vehicle_key, log).await else { return Ok(None) };
        let want = if n.sidecar { rec.sidecar_sha256.clone() } else { rec.original().0.map(str::to_string) };
        let Some(want) = want else { return Ok(None) };
        let (sha, _) = self.store.hash(name).await.map_err(|e| other(e.to_string()))?;
        Ok(Some(sha.eq_ignore_ascii_case(&want)))
    }

    /// The car keys with records or stored logs here, in name order.
    pub async fn keys(&self) -> io::Result<Vec<String>> {
        let dir = self.dir.clone();
        blocking(move || {
            let mut v = Vec::new();
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let Some(k) = e.file_name().to_str().filter(|k| valid_key(k)).map(str::to_string) else { continue };
                // any of its trust files (a key's first records are in its journal, before a head is written), or a
                // log (one whose judging was cut off has no record yet)
                let ours = |n: &str| {
                    (n.starts_with("trust") && n != ledger::LOCK_FILE)
                        || n == PACKS
                        || LogName::parse(n).is_some_and(|l| !l.sidecar)
                };
                let mut files = std::fs::read_dir(e.path()).into_iter().flatten().flatten();
                if files.any(|f| f.file_name().to_str().is_some_and(ours)) {
                    v.push(k);
                }
            }
            v.sort_unstable();
            Ok(v)
        })
        .await
    }

    /// Judges a stored log that has no verdict, or not one of its files as they are ([`Scan::unjudged`]: the log's
    /// name, or its sidecar's), as when it arrives. Once it verifies, its bad copy (if it was sent again in place of
    /// one) is no longer kept.
    pub async fn judge_left(&self, name: &str) -> io::Result<Option<Record>> {
        let rec = self.arrived(name).await?;
        if rec.as_ref().is_some_and(|r| r.status == Status::Verified) {
            self.store.drop_quarantined(name.strip_suffix(".json").unwrap_or(name)).await;
        }
        Ok(rec)
    }

    /// Looks for a car key's missing logs (see the module): one pass over its records, a stat per log and sidecar,
    /// no log read (but one whose bad copy is kept). `uploading`: its names still arriving (not a gap). The list
    /// written is what is missing now; a name that was on it keeps when it was found and asked for. Nothing is judged
    /// here: the stored logs without a verdict are told ([`Scan::unjudged`]).
    pub async fn scan_missing(&self, key: &str, uploading: HashSet<String>) -> io::Result<Scan> {
        if !valid_key(key) {
            return Err(bad_key());
        }
        let sent_again = self.store.quarantined(key).await;
        let held = self.hold(key).await?;
        let head = self.take_head(key).await?;
        let (ctx, h, store, f) = (self.ctx(), head.clone(), self.store.clone(), self.missing_file(key));
        let key_s = key.to_string();
        let now = now_ms();
        // a chain gap is one once the log that names it has been here as long as a log waits for its sidecar (the
        // one before may still be coming)
        let gap_after = self.wait_ms;
        let r = blocking(move || {
            let mut known: HashSet<Box<str>> = HashSet::new();
            let mut lowest: HashMap<String, u64> = HashMap::new();
            // (prev name, prev SHA-256, signing key, index, arrived) of each verified log that names one
            let mut links: Vec<(String, String, String, u64, u64)> = Vec::new();
            let mut found: BTreeMap<String, MissingLog> = BTreeMap::new();
            let mut stored = Stored::new(&store, &key_s);
            // the records of the files sent again in place of a bad copy
            let mut replaced: Vec<(String, Record)> = Vec::new();
            let entry = |r: &Record, sha: Option<String>, length: Option<u64>| MissingLog {
                found_ms: now,
                known: Known::Record,
                sha256: sha,
                length,
                verdict: Some(r.status.clone()),
                asked_ms: None,
                held_ms: None,
                gone_ms: None,
                unreadable: false,
            };
            // (the key's records in memory when they are kept there)
            ctx.view(&key_s, &h, |v| {
                v.for_each(|name, r| {
                    if let Some(n) = LogName::parse(name) {
                        stored.turn_to(&day_of(n.started_ms), &known);
                    }
                    known.insert(name.into());
                    let log = stored.look(name);
                    if log == Look::Gone {
                        let (sha, len) = r.original();
                        found.insert(name.to_string(), entry(r, sha.map(str::to_string), len));
                    }
                    // its verdict is still to be put right, by what is kept with it: once its files read
                    if r.before.is_some() && r.status != Status::Waiting && log == Look::Here {
                        let side = format!("{name}.json");
                        if !r.had_sidecar() || store.read_here(&side).is_ok_and(|b| b.is_some()) {
                            stored.unjudged.insert(name.to_string());
                        }
                    }
                    // a sidecar that came after the log was judged without it is looked for too
                    let late = r.sidecar_sha256.is_none() && !matches!(r.status, Status::Verified | Status::Waiting);
                    if r.had_sidecar() || late {
                        let side = format!("{name}.json");
                        match stored.look(&side) {
                            Look::Gone if r.had_sidecar() => {
                                found.insert(side, entry(r, r.sidecar_sha256.clone(), None));
                            }
                            Look::Here if late && log == Look::Here && worth_judging(&store, r, &side) => {
                                stored.unjudged.insert(side);
                            }
                            _ => {}
                        }
                    }
                    if let Some(l) = r.link.as_ref() {
                        let e = lowest.entry(l.key_fingerprint.clone()).or_insert(l.index);
                        *e = (*e).min(l.index);
                        if r.status == Status::Verified && l.prev_name != "-" {
                            links.push((
                                l.prev_name.clone(),
                                l.prev_sha256.clone(),
                                l.key_fingerprint.clone(),
                                l.index,
                                r.arrived_ms,
                            ));
                        }
                    }
                    ControlFlow::Continue(())
                })?;
                for name in &sent_again {
                    if let Some(r) = v.lookup(name.strip_suffix(".json").unwrap_or(name))? {
                        replaced.push((name.clone(), r));
                    }
                }
                Ok(())
            })?;
            stored.finish(&known);
            // sent again in place of a bad copy, but the verdict is still the bad copy's
            for (name, r) in replaced {
                let judged = |sha: &str| r.status == Status::Waiting || r.judged_with(name.ends_with(".json"), sha);
                if store.hash_here(&name).is_ok_and(|(sha, _)| !judged(&sha)) {
                    stored.unjudged.insert(name);
                }
            }
            for (prev, prev_sha, fp, index, arrived_ms) in links {
                let ours = LogName::parse(&prev).is_some_and(|n| n.vehicle_key == key_s && !n.sidecar);
                let older_here = lowest.get(&fp).is_some_and(|&i| i < index);
                if !ours
                    || !older_here
                    || known.contains(prev.as_str())
                    || found.contains_key(&prev)
                    || uploading.contains(&prev)
                    || now.saturating_sub(arrived_ms) < gap_after
                    || stored.look(&prev) != Look::Gone
                {
                    continue;
                }
                found.insert(
                    prev,
                    MissingLog {
                        found_ms: now,
                        known: Known::Chain,
                        sha256: Some(prev_sha.to_ascii_lowercase()),
                        length: None,
                        verdict: None,
                        asked_ms: None,
                        held_ms: None,
                        gone_ms: None,
                        unreadable: false,
                    },
                );
            }
            let before = f.read()?;
            let mut new: Vec<String> = Vec::new();
            for (name, m) in found.iter_mut() {
                match before.logs.get(name) {
                    Some(b) => {
                        m.found_ms = b.found_ms;
                        m.asked_ms = b.asked_ms;
                        m.held_ms = b.held_ms;
                        m.gone_ms = b.gone_ms;
                        // what it was stored with stays what it must match (a record judged again keeps it too)
                        if b.sha256.is_some() {
                            m.sha256 = b.sha256.clone();
                            m.length = b.length.or(m.length);
                        }
                        m.verdict = b.verdict.clone().or(m.verdict.take());
                        // found only now: its day's pack could not be read before
                        if b.unreadable {
                            new.push(name.clone());
                        }
                    }
                    None => new.push(name.clone()),
                }
            }
            new.sort_by_key(|n| order(n));
            for (name, b) in &before.logs {
                if found.contains_key(name) {
                    continue;
                }
                // (a log that came back without its sidecar has a record that names none: it is still missing)
                let side_of_known = || name.strip_suffix(".json").is_some_and(|log| known.contains(log));
                match stored.look(name) {
                    Look::Unreadable => {
                        found.insert(name.clone(), MissingLog { unreadable: true, ..b.clone() });
                    }
                    Look::Gone if side_of_known() => {
                        found.insert(name.clone(), MissingLog { unreadable: false, ..b.clone() });
                    }
                    _ => {}
                }
            }
            let Stored { unreadable, unjudged, .. } = stored;
            let unreadable_days: Vec<String> = unreadable.into_iter().collect();
            let unreadable = unreadable_days.iter().filter(|d| !before.unreadable_days.contains(d)).cloned().collect();
            let after = Missing { v: 1, scanned_ms: Some(now), logs: found, unreadable_days };
            let counts = after.counts();
            // (written when nothing is missing too: when the server last looked is shown)
            f.write(&after)?;
            Ok(Scan {
                new,
                wanted: counts.wanted as usize,
                gone: counts.gone as usize,
                unreadable,
                unjudged: unjudged.into_iter().collect(),
            })
        })
        .await;
        self.put_head(key, head);
        drop(held);
        r
    }

    /// Logs or sidecars finished arriving (the key held, the record of each just written when both are here), or logs
    /// that waited for their sidecar were judged without it: off the missing list once each is what was stored (its
    /// SHA-256, when known) and judged. A log that came back from a chain gap may name another one before it the
    /// server never had: that one is asked for next.
    pub(crate) async fn missing_arrived(&self, key: &str, came: Vec<(String, Option<Record>)>) -> io::Result<()> {
        if came.is_empty() || !self.may_miss(key) {
            return Ok(());
        }
        let (f, store, ledger) = (self.missing_file(key), self.store.clone(), self.ledger(key));
        let (key_s, head) = (key.to_string(), self.take_head(key).await?);
        let (head, r) = blocking(move || {
            let r = settle_missing(&f, &store, &ledger, &head, &key_s, &came);
            Ok((head, r))
        })
        .await?;
        self.put_head(key, head);
        r
    }
}

/// Puts sidecars that logs had before they were sent again on a key's list (the key held), those that are not here nor
/// on it: a scan of a version before this took them off.
pub(crate) fn ask_for_sidecars(f: &File, store: &Store, lost: &[LostSidecar]) -> io::Result<()> {
    if lost.is_empty() {
        return Ok(());
    }
    let mut m = f.read()?;
    let mut changed = false;
    for l in lost {
        let side = format!("{}.json", l.log);
        let look = store.look(&side);
        // (another file of the log's name is here now: that sidecar is not its own)
        let other = || store.hash_here(&l.log).is_ok_and(|(sha, _)| !sha.eq_ignore_ascii_case(&l.log_sha256));
        if m.logs.contains_key(&side) || look == Look::Here || other() {
            continue;
        }
        m.logs.insert(
            side,
            MissingLog {
                found_ms: now_ms(),
                known: Known::Record,
                sha256: l.sha256.clone(),
                length: None,
                verdict: Some(l.verdict.clone()),
                asked_ms: None,
                held_ms: None,
                gone_ms: None,
                unreadable: look == Look::Unreadable,
            },
        );
        changed = true;
    }
    if changed {
        f.write(&m)?;
    }
    Ok(())
}

/// [`Judge::missing_arrived`] on a blocking thread: the list is read and written once for them all.
fn settle_missing(
    f: &File,
    store: &Store,
    ledger: &Ledger,
    head: &Head,
    key: &str,
    came: &[(String, Option<Record>)],
) -> io::Result<()> {
    let mut m = f.read()?;
    let mut changed = false;
    for (name, rec) in came {
        let log = name.strip_suffix(".json").unwrap_or(name);
        let judged = rec.as_ref().filter(|r| r.status != Status::Waiting);
        // the names this arrival may settle: the file itself, and its log or sidecar (now judged together)
        let side = format!("{log}.json");
        for n in [log, side.as_str()] {
            let Some(l) = m.logs.get(n) else { continue };
            if !store.exists(n) {
                continue;
            }
            let back = if n == log {
                judged.is_some_and(|r| match (&l.sha256, r.sha256.as_deref()) {
                    (Some(want), Some(got)) => want.eq_ignore_ascii_case(got),
                    (Some(_), None) => false,
                    (None, _) => true,
                })
            } else {
                match (&l.sha256, judged.and_then(|r| r.sidecar_sha256.as_deref())) {
                    (Some(want), Some(got)) => want.eq_ignore_ascii_case(got),
                    (Some(_), None) => false,
                    (None, _) => judged.is_some() || n == name.as_str(),
                }
            };
            if !back {
                continue;
            }
            let was = m.logs.remove(n);
            changed = true;
            if n != log || was.is_none_or(|w| w.known != Known::Chain) {
                continue;
            }
            // the log before a log back from a gap, when nothing of it is here
            let Some(prev) = rec.as_ref().and_then(|r| r.link.as_ref()) else { continue };
            // (the first log of a chain names `-`, no log)
            let ours = LogName::parse(&prev.prev_name).is_some_and(|n| n.vehicle_key == key && !n.sidecar);
            if !ours
                || m.logs.contains_key(&prev.prev_name)
                || ledger.lookup(head, &prev.prev_name)?.is_some()
                || store.look(&prev.prev_name) != Look::Gone
            {
                continue;
            }
            m.logs.insert(
                prev.prev_name.clone(),
                MissingLog {
                    found_ms: now_ms(),
                    known: Known::Chain,
                    sha256: Some(prev.prev_sha256.to_ascii_lowercase()),
                    length: None,
                    verdict: None,
                    asked_ms: None,
                    held_ms: None,
                    gone_ms: None,
                    unreadable: false,
                },
            );
        }
    }
    if changed {
        f.write(&m)?;
    }
    Ok(())
}
