//! The audit log: who did what, when and from where (sign-ins, account changes, and the other parts' trust, token,
//! delete and setting changes). Append-only and sealed; never holds a password, token or code.
//!
//! ```text
//! <dir>/<yyyy-mm>.<nnnn>.log    one part: sealed records (vault::records), one JSON line per entry
//! ```
//!
//! A new part starts each month (UTC) and whenever the current one reaches [`PART_ENTRIES`] entries, so no file ever
//! becomes huge and reading a page costs at most a part or two, however long the server has run. Listing goes
//! newest first, a page at a time, with a cursor (`<part>:<entry>`) for the next page.
//!
//! A part that does not read as it was written (a power cut can leave its last record, or its header, with other
//! contents) is never changed, moved or deleted: it keeps its name, nothing is added to it any more, and the next part
//! is started, so what must be written before it is done (a sign-in) works at once. Its entries that read are still
//! listed, and the part is told ([`Audit::damaged`], [`Audit::on_damage`]).

use crate::error::{Error, Result, corrupt};
use crate::journal::{self, Journal};
use crate::{Clock, lock, one_line};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use vault::Vault;
use vault::records::Condition;

/// Entries per part at most (about 200 bytes each: a part stays around 2 MB).
pub const PART_ENTRIES: u64 = 10_000;
/// The most entries one page returns.
pub const MAX_PAGE: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    /// When, ms since 1970 UTC.
    pub t_ms: u64,
    /// The account that did it (its name), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The client's address, if it came from a request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// What was done, e.g. `sign-in`, `account-created`, `token-revoked`.
    pub action: String,
    /// What it was done to and how, in words.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub details: String,
}

/// An entry with the cursor of the entries older than it.
pub type Placed = (String, Entry);

/// A page of entries, newest first; `next` is the cursor for the page after it (`None`: that was the oldest).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Page {
    pub entries: Vec<Entry>,
    pub next: Option<String>,
}

/// A part of the log that does not read whole. It is kept as it is.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DamagedPart {
    /// The file, under the data folder (`audit/2026-11.0001.log`).
    pub file: String,
    /// What is wrong with it, in words.
    pub why: &'static str,
    /// When it was last written, ms since 1970 UTC.
    pub since_ms: Option<u64>,
}

/// What is known of the parts nothing is added to.
#[derive(Default)]
struct Looked {
    good: BTreeSet<String>,
    damaged: BTreeMap<String, DamagedPart>,
    /// Parts the disk did not give when they were looked at: tried again after those not looked at yet.
    unread: BTreeSet<String>,
}

/// How many parts one [`Audit::damaged`] looks at (each up to about 2 MB to read).
const LOOK_AT_ONCE: usize = 4;

struct Current {
    stem: String,
    journal: Journal,
}

/// Told of each damaged part once.
type OnDamage = Box<dyn Fn(&DamagedPart) + Send + Sync>;

pub struct Audit {
    dir: PathBuf,
    vault: Arc<Vault>,
    clock: Clock,
    current: Mutex<Option<Current>>,
    /// (`current` is never waited for while this is held)
    looked: Mutex<Looked>,
    on_damage: OnceLock<OnDamage>,
}

/// Year and month (UTC) of a time (Howard Hinnant's civil_from_days).
pub(crate) fn year_month(t_ms: u64) -> (i64, u32) {
    let z = (t_ms / 86_400_000) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m)
}

fn month_of(t_ms: u64) -> String {
    let (y, m) = year_month(t_ms);
    format!("{y:04}-{m:02}")
}

/// `yyyy-mm.nnnn`.
fn valid_stem(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 12
        && b[4] == b'-'
        && b[7] == b'.'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn label(stem: &str) -> String {
    format!("audit/{stem}")
}

/// The bytes the shortest entry there can be takes in a part.
fn shortest_entry() -> u64 {
    let (action, details) = (String::new(), String::new());
    let e = Entry { t_ms: 1_000_000_000_000, account: None, address: None, action, details };
    serde_json::to_vec(&e).map_or(0, |line| line.len() as u64 + 1)
}

impl Audit {
    /// Opens the audit log kept in `dir` (made when needed). One `Audit` per folder at a time: the server's parts share
    /// it with an `Arc`.
    pub fn open(dir: impl Into<PathBuf>, vault: Arc<Vault>, clock: Clock) -> Result<Audit> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        // a copy a crash left while the vault wrote a part again in its newer format (the part itself is whole): a
        // part of an earlier month is never opened to add to again, so nothing else would remove it
        for e in std::fs::read_dir(&dir)?.flatten() {
            let name = e.file_name();
            let stem = name.to_str().and_then(|n| n.strip_suffix(vault::records::CONVERTING)?.strip_suffix(".log"));
            if stem.is_some_and(valid_stem) {
                let _ = std::fs::remove_file(e.path());
            }
        }
        Ok(Audit { dir, vault, clock, current: Mutex::new(None), looked: Mutex::default(), on_damage: OnceLock::new() })
    }

    fn path(&self, stem: &str) -> PathBuf {
        self.dir.join(format!("{stem}.log"))
    }

    /// The parts there are, oldest first.
    fn parts(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(&self.dir)? {
            let name = e?.file_name();
            if let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".log")).filter(|s| valid_stem(s)) {
                out.push(stem.to_string());
            }
        }
        out.sort_unstable();
        Ok(out)
    }

    fn open_part(&self, stem: &str) -> Result<Journal> {
        Journal::open(&self.vault, &self.path(stem), &label(stem), |_| {})
    }

    /// Tells `say` of each damaged part when it is found (for the server's log). The first one given stays.
    pub fn on_damage(&self, say: impl Fn(&DamagedPart) + Send + Sync + 'static) {
        self.on_damage.get_or_init(|| Box::new(say));
    }

    /// What is wrong with a part, if anything. Nothing is changed.
    fn look(&self, stem: &str) -> Result<Option<&'static str>> {
        let (found, _) = journal::examine(&self.vault, &self.path(stem), &label(stem), |_| {})?;
        Ok(match found {
            Condition::Whole | Condition::Empty => None,
            // (too short for a whole entry with a damaged length: an append that never ended, cut off as it is opened)
            Condition::Short { room, .. } if room < shortest_entry() => None,
            Condition::Short { .. } => Some("its last entry is cut short"),
            Condition::Header => Some("its start is not that of a file of this server"),
            Condition::Middle => Some("an entry before its end does not read"),
            Condition::Tail { .. } => Some("its end does not read"),
        })
    }

    /// Notes a damaged part (told once).
    fn note(&self, stem: &str, why: &'static str) {
        let since_ms = std::fs::metadata(self.path(stem))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64);
        let part = DamagedPart { file: format!("{}.log", label(stem)), why, since_ms };
        let mut looked = lock(&self.looked);
        if looked.damaged.contains_key(stem) {
            return;
        }
        looked.damaged.insert(stem.to_string(), part.clone());
        drop(looked);
        if let Some(say) = self.on_damage.get() {
            say(&part);
        }
    }

    /// The damaged parts known, oldest first. Each call looks at a few parts nothing is added to any more that were not
    /// looked at since the start, newest first, so a few calls after a start all of them are known. A part the disk does
    /// not give is not called damaged: it is an error while no damaged part is known, and never hides those that are.
    pub fn damaged(&self) -> Result<Vec<DamagedPart>> {
        let current = lock(&self.current).as_ref().map(|c| c.stem.clone());
        let parts = self.parts()?;
        let new: Vec<&String> = {
            let looked = lock(&self.looked);
            let known = |s: &&String| looked.good.contains(*s) || looked.damaged.contains_key(*s);
            let mut new: Vec<&String> =
                parts.iter().rev().filter(|s| current.as_ref() != Some(*s) && !known(s)).collect();
            new.sort_by_key(|s| looked.unread.contains(*s));
            new.truncate(LOOK_AT_ONCE);
            new
        };
        let mut failed = None;
        for stem in new {
            match self.look(stem) {
                Ok(Some(why)) => self.note(stem, why),
                Ok(None) => {
                    lock(&self.looked).good.insert(stem.clone());
                }
                Err(e) => {
                    lock(&self.looked).unread.insert(stem.clone());
                    failed = Some(e);
                }
            }
        }
        let looked = lock(&self.looked);
        let known = looked.damaged.iter().filter(|(stem, _)| parts.contains(stem));
        let known: Vec<DamagedPart> = known.map(|(_, d)| d.clone()).collect();
        match failed {
            Some(e) if known.is_empty() => Err(e),
            _ => Ok(known),
        }
    }

    /// Whether the log shows for sure that a setup code was made and nobody has used an account yet: every part reads
    /// whole, an entry says a code was made, and none is an account's.
    pub(crate) fn only_a_setup_code(&self) -> Result<bool> {
        let (mut code, mut account) = (false, false);
        for stem in self.parts()? {
            if self.look(&stem)?.is_some() {
                return Ok(false);
            }
            self.read_part(&stem, |e| {
                code |= e.action == "setup-code-made";
                account |= e.account.is_some();
            })?;
        }
        Ok(code && !account)
    }

    /// The newest entry of `action`, and whether every part read to find it (every part there is, when there is none)
    /// reads whole. A damaged part, or one the disk does not give, is passed over; it is not noted here
    /// ([`Audit::damaged`] finds it).
    pub(crate) fn newest(&self, action: &str) -> Result<(Option<Entry>, bool)> {
        let mut whole = true;
        for stem in self.parts()?.iter().rev() {
            let mut found = None;
            let read = journal::read_lines(&self.vault, &self.path(stem), &label(stem), |line| {
                if let Ok(e) = serde_json::from_slice::<Entry>(line)
                    && e.action == action
                {
                    found = Some(e);
                }
            });
            whole &= matches!(read, Ok(true)) && matches!(self.look(stem), Ok(None));
            if found.is_some() {
                return Ok((found, whole));
            }
        }
        Ok((None, whole))
    }

    /// The part of `month` to add to: its newest while that has room, else the next one. A newest part that is damaged
    /// is left as it is and noted, and the next one is started. A disk that can't be read or written is an error.
    fn part_to_add_to(&self, month: &str) -> Result<Current> {
        let stem = match self.parts()?.into_iter().rev().find(|s| s.starts_with(month)) {
            None => format!("{month}.0001"),
            Some(newest) => {
                match self.look(&newest)? {
                    Some(why) => self.note(&newest, why),
                    None => {
                        let journal = self.open_part(&newest)?;
                        if journal.lines() < PART_ENTRIES {
                            return Ok(Current { stem: newest, journal });
                        }
                    }
                }
                let n: u32 = newest[8..].parse().map_err(corrupt)?;
                format!("{month}.{:04}", n + 1)
            }
        };
        let journal = self.open_part(&stem)?;
        Ok(Current { stem, journal })
    }

    /// Adds an entry (synced before it returns). Text is cut to one line of a sensible length.
    pub fn record(&self, account: Option<&str>, address: Option<IpAddr>, action: &str, details: &str) -> Result<()> {
        let t_ms = (self.clock)();
        let entry = Entry {
            t_ms,
            account: account.map(|a| one_line(a, 80)),
            address: address.map(|a| crate::net::canonical(a).to_string()),
            action: one_line(action, 64),
            details: one_line(details, 2000),
        };
        let month = month_of(t_ms);
        let mut cur = lock(&self.current);
        let mut again = true;
        loop {
            let fits = |c: &Current| c.stem.starts_with(&month) && c.journal.lines() < PART_ENTRIES;
            if !cur.as_ref().is_some_and(fits) {
                *cur = Some(self.part_to_add_to(&month)?);
            }
            let Some(c) = cur.as_mut() else { return Err(corrupt("no audit part")) };
            match c.journal.append(&self.vault, std::slice::from_ref(&entry)) {
                // (opened again after a write that failed, the part no longer reads: looked at anew, once)
                Err(e) if e.is_damage() && again => {
                    again = false;
                    *cur = None;
                }
                written => return written,
            }
        }
    }

    /// A page of entries, newest first: `limit` of them (at most [`MAX_PAGE`]) from where `cursor` (a page's
    /// `next`) says, or from the newest.
    pub fn list(&self, limit: usize, cursor: Option<&str>) -> Result<Page> {
        let (entries, next) = self.list_at(limit, cursor)?;
        Ok(Page { entries: entries.into_iter().map(|(_, e)| e).collect(), next })
    }

    /// The same, each entry with the cursor of the entries older than it (to carry on just after it, for a list
    /// that keeps only some entries), and the page's `next`.
    pub fn list_at(&self, limit: usize, cursor: Option<&str>) -> Result<(Vec<Placed>, Option<String>)> {
        let limit = limit.clamp(1, MAX_PAGE);
        let (start_stem, mut end) = match cursor {
            Some(c) => {
                let (s, i) = c.split_once(':').ok_or(Error::BadInput("That is not an audit cursor."))?;
                let i: u64 = i.parse().map_err(|_| Error::BadInput("That is not an audit cursor."))?;
                if !valid_stem(s) {
                    return Err(Error::BadInput("That is not an audit cursor."));
                }
                (Some(s.to_string()), Some(i))
            }
            None => (None, None),
        };
        let parts = self.parts()?;
        let mut out = Vec::with_capacity(limit);
        for stem in parts.iter().rev().filter(|s| start_stem.as_ref().is_none_or(|start| *s <= start)) {
            // entries before `end` in this part (all of them for older parts)
            let before = if start_stem.as_deref() == Some(stem.as_str()) { end.take() } else { None };
            if before == Some(0) {
                continue;
            }
            // keep only what this page needs from this part, as it is read: the newest `limit - out.len()` entries
            // before `before`
            let need = limit - out.len();
            let mut tail: VecDeque<(u64, Entry)> = VecDeque::with_capacity(need);
            let mut i = 0u64;
            self.read_part(stem, |e| {
                if before.is_none_or(|b| i < b) {
                    if tail.len() == need {
                        tail.pop_front();
                    }
                    tail.push_back((i, e));
                }
                i += 1;
            })?;
            let first_taken = tail.front().map(|(i, _)| *i);
            out.extend(tail.into_iter().rev().map(|(i, e)| (format!("{stem}:{i}"), e)));
            if out.len() == limit {
                let at = first_taken.unwrap_or(0);
                let older = at > 0 || parts.iter().any(|s| s < stem);
                return Ok((out, older.then(|| format!("{stem}:{at}"))));
            }
        }
        Ok((out, None))
    }

    /// Hands each entry of a part to `each`, oldest first. In a damaged part those that read are given, and the part is
    /// noted.
    fn read_part(&self, stem: &str, mut each: impl FnMut(Entry)) -> Result<()> {
        let mut keep = |line: &[u8]| {
            if let Ok(e) = serde_json::from_slice::<Entry>(line) {
                each(e);
            }
        };
        // the part being added to is read through the writer's own handle, under its lock; any other is opened to read
        // only, which never cuts or changes it
        let mut cur = lock(&self.current);
        let all = match cur.as_mut().filter(|c| c.stem == stem) {
            Some(c) => c.journal.read(&mut keep),
            None => journal::read_lines(&self.vault, &self.path(stem), &label(stem), &mut keep),
        }?;
        drop(cur);
        if !all {
            self.note(stem, "an entry in it does not read");
        }
        Ok(())
    }

    /// Where the log is kept.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}
