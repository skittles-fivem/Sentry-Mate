//! The logs of the Sentry USB (the Pi in the car), as it sends them by itself (`docs/sentry-usb-logs.md`): what is kept
//! of them, how far each file is confirmed, and reading them back as lines, as versions and whole.
//!
//! The web side checks an upload's signature and its parts and hands them to [`PiLogs::store`]; this module knows
//! nothing of the wire. Nothing here writes a line's text into the server's own log.
//!
//! # On the disk
//!
//! `<data>/pi-logs/<car>/<kid>/` (the kid of the Pi's key: a new key counts its uploads from 1 again) holds
//!
//! - parts `<YYYY-MM-DD>.<nnnn>.<name>.part`: the day the server received what is in them, a number that goes up from
//!   part to part, and the one file of the Pi they belong to, so that reading one file never opens the others. Sealed
//!   ([`vault::Records`]), labelled with their path under the data folder. A record is a head as JSON, a line feed, and
//!   up to 60 KiB of raw bytes. A part grows to about [`Limits::part_bytes`] within its day, then the next begins.
//!   Nothing is rewritten: parts are deleted whole, by age and by size (then old versions of state files go first).
//! - `state.sealed`: the highest upload number taken, each file's kind, and how far each generation is confirmed. It is
//!   written after the records of an upload, so after a crash the records can be ahead of it: each names its upload's
//!   number, and what they hold is added again as the car is read (all of it, when this file can't be read). It
//!   outlives the parts, so that lines deleted here, by age or by an admin, are not asked for again.
//!
//! What the parts hold (never their text) is in memory for the cars used lately, read from them once when not: that
//! holds the lock of that one car, so the other cars' uploads go on. Reading takes a list of parts under the car's
//! lock and reads them without it, one in memory at a time, so a long search holds up no upload.

use crate::cache::{KeyLocks, Lru};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use trust::name::{civil_from_days, days_from_civil};
use vault::Vault;

/// The folder under the data folder.
pub const DIR: &str = "pi-logs";
/// How long a car's logs are kept (whole days), and how many bytes of them on the disk.
pub const KEEP_DAYS: u64 = 90;
pub const MAX_BYTES: u64 = 500 * 1024 * 1024;
/// Nothing more is stored with less than this free, so that these logs never take an upload's room.
pub const MIN_FREE: u64 = crate::app_logs::MIN_FREE;
/// A shown line's longest text (characters); a download has all of it.
pub const MAX_TEXT: usize = 8000;
/// The most versions of a state file that are listed (and known of each part); older ones are the first to go when a
/// car has more than [`MAX_BYTES`].
pub const MAX_VERSIONS: usize = 200;

/// The raw bytes of a record at most: with its [`Head`] it fits a sealed record (64 KiB).
const RAW: usize = 60 * 1024;
/// The longest boot id kept (they are 32 hex digits; the rest of a [`Head`] is bounded by its types).
const MAX_BOOT: usize = 64;
/// Generations of a file whose mark is kept, the newest. An older one is answered as old: it has newer ones here.
const KEPT_GENS: usize = 32;
/// The file names one Pi key may ever use: their marks are kept for good, so there must be an end to them.
const MAX_NAMES: usize = 256;
/// Cars whose [`Index`] is kept in memory.
const CACHED: usize = 64;
/// A line is joined over parts up to this many bytes; a longer one is shown in pieces.
const MAX_CARRY: usize = 1024 * 1024;
/// A download is handed on in pieces of this size.
const PIECE: usize = 64 * 1024;
/// The name of the marks' file, and how a part's name ends (never as a temporary file's, whatever the Pi's file is
/// called: an export leaves those out).
const STATE: &str = "state.sealed";
const PART: &str = ".part";
const SECOND: i64 = 1000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: u64 = 24 * 60 * 60 * 1000;
/// 2026-12-19, counted from 1970-01-01: no part is older than this feature. A day before it is that of a wrong clock.
const FIRST_DAY: i64 = 20_806;

/// A log that grows, or a small file written whole each time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Log,
    State,
}

/// What an upload says of the Pi itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct About {
    /// The Pi's clock, Unix ms: it can be wrong.
    pub at_ms: u64,
    /// That clock is set from the network.
    pub synced: bool,
    pub boot: String,
    /// Minutes its local time is ahead of UTC.
    pub tz_min: i32,
    /// It has more to send after this one.
    pub more: bool,
}

/// A part of an upload, unpacked and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub name: String,
    pub kind: Kind,
    pub gen_no: u64,
    /// The boot its bytes were written in.
    pub boot: Option<String>,
    pub from: u64,
    pub to: u64,
    /// The Pi no longer has what comes before: of this generation, or of those before it when `from` is 0.
    pub lost: bool,
    /// `None`: they came damaged.
    pub bytes: Option<Vec<u8>>,
}

/// What became of a part, as the contract's answer says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Answer {
    pub name: String,
    #[serde(rename = "gen")]
    pub gen_no: u64,
    /// The end of the last byte taken of that generation, after the whole upload.
    pub confirmed: u64,
    /// `ok`, `duplicate`, `gap`, `bad_part` or `old_gen`.
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_gen: Option<u64>,
}

/// Why nothing of an upload was stored.
#[derive(Debug)]
pub enum Failed {
    /// Its number is not higher than this one, the last taken ([`PiLogs::gens`] has what else the answer says).
    Old(u64),
    /// The disk has too little room.
    Full,
    Io(io::Error),
}

impl From<io::Error> for Failed {
    fn from(e: io::Error) -> Failed {
        if vault::disk::is_full(&e) { Failed::Full } else { Failed::Io(e) }
    }
}

/// A file of the Pi, over all its generations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileInfo {
    pub name: String,
    pub kind: Kind,
    /// The bytes kept of it (as the Pi wrote them, not as they are sealed).
    pub bytes: u64,
    /// The times of its first and last line or version, by the Pi's clock; when received, for lines without any.
    pub first_ms: Option<u64>,
    pub last_ms: Option<u64>,
    pub last_received_ms: u64,
    /// Something is missing between what is kept.
    pub parts_lost: bool,
    /// The versions kept of a state file, the generations kept of a log.
    pub versions: u64,
}

/// What a car has of its Sentry USB's logs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Overview {
    /// Of the last upload: when it came, the Pi's clock then, whether that was set, and whether more was to come.
    /// `None` when there was none (since the logs were deleted).
    pub last_received_ms: Option<u64>,
    pub last_pi_ms: Option<u64>,
    pub synced: Option<bool>,
    pub more: Option<bool>,
    /// On the disk, what [`MAX_BYTES`] counts.
    pub bytes: u64,
    /// The one received last first.
    pub files: Vec<FileInfo>,
}

/// Which lines to show: those of the log `name`.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub name: String,
    /// In the line, upper and lower case alike.
    pub text: Option<String>,
    /// From this time on, and before that one.
    pub from_ms: Option<u64>,
    pub to_ms: Option<u64>,
}

impl Filter {
    /// Whether a line is shown (`text` in lower case already).
    fn shows(&self, line: &str, at_ms: u64) -> bool {
        self.from_ms.is_none_or(|t| at_ms >= t)
            && self.to_ms.is_none_or(|t| at_ms < t)
            && self.text.as_ref().is_none_or(|t| line.to_lowercase().contains(t))
    }
}

/// A line's place: the Pi's key, the generation, and where the line starts in it. It stays the same whatever arrives or
/// is deleted around it, so it names the line and says where a page goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub kid: String,
    pub gen_no: u64,
    pub at: u64,
}

impl Cursor {
    /// `<kid>-<generation>-<place>`.
    pub fn word(&self) -> String {
        format!("{}-{}-{}", self.kid, self.gen_no, self.at)
    }

    /// Reads what [`Cursor::word`] wrote.
    pub fn parse(word: &str) -> Option<Cursor> {
        let (kid, rest) = word.split_once('-')?;
        let (gen_no, at) = rest.split_once('-')?;
        if !valid_kid(kid) {
            return None;
        }
        Some(Cursor { kid: kid.to_string(), gen_no: gen_no.parse().ok()?, at: at.parse().ok()? })
    }
}

/// Where a line's time is from: the line itself, a line before it, or when it was received.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AtFrom {
    Line,
    Before,
    Received,
}

/// A line of a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Shown {
    pub id: String,
    pub at_ms: u64,
    pub at_from: AtFrom,
    pub received_ms: u64,
    pub text: String,
    pub boot: Option<String>,
    /// What lies between this line and the next older one shown, lines the filter hides included: `boot` (another start
    /// of the Pi), `new_file` (another generation), `lost` (missing bytes), `clock` (sent while the Pi's clock was not
    /// set).
    pub marks: Vec<&'static str>,
}

/// A page of lines, newest first, and where the next one goes on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Page {
    pub items: Vec<Shown>,
    pub next: Option<Cursor>,
}

/// A version of a state file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VersionInfo {
    pub version: String,
    pub received_ms: u64,
    pub at_ms: u64,
    pub bytes: u64,
}

/// A state file at one version, and the versions there are (newest first, at most [`MAX_VERSIONS`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StateView {
    pub name: String,
    pub version: String,
    pub at_ms: u64,
    pub received_ms: u64,
    pub boot: Option<String>,
    pub text: String,
    pub versions: Vec<VersionInfo>,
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
            part_bytes: 2 * 1024 * 1024,
            max_bytes: MAX_BYTES,
            keep_days: KEEP_DAYS,
            min_free: MIN_FREE,
            free_space: crate::store::free_space,
        }
    }
}

/// The head of a record: what its bytes are.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Head {
    #[serde(rename = "gen")]
    gen_no: u64,
    kind: Kind,
    /// Where its bytes begin, and where the part of the upload they came in ends (for a state file: its length).
    from: u64,
    to: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    boot: Option<String>,
    /// Bytes before `from` are missing (before 0: of the generations before).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    lost: bool,
    /// The number of its upload, and what that said of the Pi.
    n: u64,
    at_ms: u64,
    synced: bool,
    tz_min: i32,
    more: bool,
    received: u64,
}

/// The last upload of a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Last {
    received: u64,
    at_ms: u64,
    synced: bool,
    more: bool,
}

/// What a Pi's key was told (`state.sealed`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Marks {
    /// The highest upload number taken.
    n: u64,
    /// When the key's first upload came: the keys of a car go by it.
    since: Option<u64>,
    /// The highest number of a part.
    part: u64,
    last: Option<Last>,
    /// What each file is: that never changes.
    kinds: BTreeMap<String, Kind>,
    /// File -> generation -> confirmed up to.
    files: BTreeMap<String, BTreeMap<u64, u64>>,
}

impl Marks {
    fn confirmed(&self, name: &str, gen_no: u64) -> u64 {
        self.files.get(name).and_then(|g| g.get(&gen_no)).copied().unwrap_or(0)
    }

    fn newest(&self, name: &str) -> Option<u64> {
        self.files.get(name).and_then(|g| g.last_key_value()).map(|(g, _)| *g)
    }

    fn raise(&mut self, name: &str, gen_no: u64, to: u64) {
        let confirmed = self.files.entry(name.to_string()).or_default().entry(gen_no).or_default();
        *confirmed = (*confirmed).max(to);
    }

    /// Whether a generation is refused: there is a newer one, and nothing was ever taken of this one.
    fn is_old(&self, name: &str, gen_no: u64) -> bool {
        self.newest(name).is_some_and(|newest| gen_no < newest) && self.confirmed(name, gen_no) == 0
    }

    /// What becomes of a part (the contract's sections 3 and 4): its code, and from where on its bytes are stored
    /// (`true` with it: something before them is missing). What is stored is confirmed here at once, so the next part
    /// of the same upload goes on from it.
    fn judge(&mut self, p: &Piece) -> (&'static str, Option<(u64, bool)>) {
        let known = self.kinds.get(&p.name);
        if known.is_some_and(|k| *k != p.kind) || (known.is_none() && self.kinds.len() >= MAX_NAMES) {
            return ("bad_part", None);
        }
        if self.is_old(&p.name, p.gen_no) {
            return ("old_gen", None);
        }
        let whole = p.bytes.as_ref().is_some_and(|b| !b.is_empty() && p.from.checked_add(b.len() as u64) == Some(p.to));
        if !whole {
            return ("bad_part", None);
        }
        let confirmed = self.confirmed(&p.name, p.gen_no);
        // (whole generations never came. Kept with the bytes: it is known still when those before are deleted)
        let skipped = confirmed == 0 && self.newest(&p.name).is_some_and(|g| p.gen_no > g.saturating_add(1));
        let (from, lost) = match p.kind {
            // (a state file comes whole: the web side refuses an upload with such a part before it gets here)
            Kind::State if p.from > 0 => return ("bad_part", None),
            _ if p.to <= confirmed => return ("duplicate", None),
            Kind::State => (0, false),
            Kind::Log if p.from > confirmed && !p.lost => return ("gap", None),
            // (`lost` changes nothing at or below what is held. At the very start it speaks of the generations before)
            Kind::Log => {
                let missing = p.lost && (p.from > confirmed || confirmed == 0);
                (p.from.max(confirmed), missing || skipped)
            }
        };
        self.kinds.insert(p.name.clone(), p.kind);
        self.raise(&p.name, p.gen_no, p.to);
        ("ok", Some((from, lost)))
    }

    /// Forgets the oldest generations' marks.
    fn trim(&mut self) {
        for gens in self.files.values_mut() {
            while gens.len() > KEPT_GENS {
                gens.pop_first();
            }
        }
    }
}

/// What a part holds of a generation of a log.
#[derive(Debug, Clone)]
struct Span {
    from: u64,
    to: u64,
    /// Bytes are missing before its first one, and between its own.
    first_lost: bool,
    lost: bool,
    /// The first and the last time its lines name.
    first_ms: Option<u64>,
    last_ms: Option<u64>,
    /// The next byte begins a line.
    clean: bool,
}

impl Span {
    fn add(&mut self, h: &Head, raw: &[u8]) {
        if h.from != self.to {
            (self.lost, self.clean) = (true, true);
        }
        // (a line begun in the record before has its time there)
        let lines = if self.clean {
            raw
        } else {
            raw.iter().position(|b| *b == b'\n').and_then(|i| raw.get(i + 1..)).unwrap_or_default()
        };
        let read = |l: &[u8]| line_time(l, h.tz_min, h.received);
        if self.first_ms.is_none() {
            self.first_ms = lines.split(|b| *b == b'\n').find_map(read);
        }
        self.last_ms = lines.rsplit(|b| *b == b'\n').find_map(read).or(self.last_ms);
        self.to = h.from.saturating_add(raw.len() as u64);
        self.clean = raw.last() == Some(&b'\n');
    }
}

/// A whole version of a state file in a part.
#[derive(Debug, Clone, Copy)]
struct Version {
    gen_no: u64,
    received: u64,
    at_ms: u64,
    bytes: u64,
}

/// What a part holds.
#[derive(Debug, Clone)]
struct Part {
    name: String,
    day: String,
    /// Its size on the disk, and of the Pi's bytes in it.
    bytes: u64,
    raw: u64,
    /// `None`: none of its records can be read.
    kind: Option<Kind>,
    first_received: u64,
    last_received: u64,
    /// Of a log, by generation.
    spans: BTreeMap<u64, Span>,
    /// Of a state file: the newest, how many there are, and the one being read (its generation, and how far).
    versions: Vec<Version>,
    count: u64,
    open: Option<(u64, u64)>,
}

impl Part {
    fn new(name: &str, day: &str) -> Part {
        Part {
            name: name.to_string(),
            day: day.to_string(),
            bytes: 0,
            raw: 0,
            kind: None,
            first_received: 0,
            last_received: 0,
            spans: BTreeMap::new(),
            versions: Vec::new(),
            count: 0,
            open: None,
        }
    }

    /// Notes a record: how far it confirms its generation (a state file's only with the record that makes it whole).
    fn note(&mut self, h: &Head, raw: &[u8]) -> Option<u64> {
        if self.kind.is_none() {
            (self.kind, self.first_received) = (Some(h.kind), h.received);
        }
        self.raw += raw.len() as u64;
        self.last_received = h.received;
        let end = h.from.saturating_add(raw.len() as u64);
        match h.kind {
            Kind::Log => {
                let span = self.spans.entry(h.gen_no).or_insert_with(|| Span {
                    from: h.from,
                    to: h.from,
                    first_lost: h.lost,
                    lost: false,
                    first_ms: None,
                    last_ms: None,
                    clean: h.from == 0,
                });
                span.add(h, raw);
                Some(end)
            }
            Kind::State => {
                if h.from == 0 {
                    self.open = Some((h.gen_no, 0));
                }
                if self.open != Some((h.gen_no, h.from)) {
                    self.open = None;
                    return None;
                }
                if end < h.to {
                    self.open = Some((h.gen_no, end));
                    return None;
                }
                self.open = None;
                self.count += 1;
                if self.versions.len() >= MAX_VERSIONS {
                    self.versions.remove(0);
                }
                self.versions.push(Version { gen_no: h.gen_no, received: h.received, at_ms: h.at_ms, bytes: end });
                Some(end)
            }
        }
    }
}

/// What a key of a car has here.
#[derive(Debug, Clone, Default)]
struct Kid {
    marks: Marks,
    /// By number.
    parts: BTreeMap<u64, Part>,
    /// The parts with records the marks on the disk know nothing of (a crash, or a write that failed): they may be in
    /// the system's memory alone, and the marks are to be written.
    ahead: BTreeSet<u64>,
}

/// What a car has here, by key.
#[derive(Debug, Clone, Default)]
struct Index {
    kids: BTreeMap<String, Kid>,
}

impl Index {
    /// The keys, the oldest first.
    fn in_order(&self) -> Vec<(&String, &Kid)> {
        let mut kids: Vec<_> = self.kids.iter().collect();
        kids.sort_by_key(|(kid, k)| (k.marks.since.unwrap_or(u64::MAX), *kid));
        kids
    }

    /// What there is of the log `name`, as it is read: by key, generation and place.
    fn chunks(&self, name: &str) -> Vec<Chunk> {
        let mut out = Vec::new();
        for (rank, (kid, k)) in self.in_order().into_iter().enumerate() {
            for (no, p) in k.parts.iter().filter(|(_, p)| p.name == name && p.kind == Some(Kind::Log)) {
                for (gen_no, s) in &p.spans {
                    out.push(Chunk {
                        rank,
                        file: FileAt::of(kid, *no, p),
                        gen_no: *gen_no,
                        from: s.from,
                        to: s.to,
                        hole: s.first_lost,
                        holes_within: s.lost,
                        first_ms: s.first_ms,
                        last_ms: s.last_ms,
                        clean: s.clean,
                    });
                }
            }
        }
        out.sort_by_key(|c| (c.rank, c.gen_no, c.from, c.file.no));
        let mut before: Option<(usize, u64, u64)> = None;
        for c in &mut out {
            // (nothing is said of what is missing before the first: the oldest parts were deleted)
            c.hole |= match before {
                Some((rank, gen_no, to)) if (rank, gen_no) == (c.rank, c.gen_no) => to != c.from,
                // (whole generations between them can't be read)
                Some((rank, gen_no, _)) if rank == c.rank => c.from > 0 || c.gen_no > gen_no.saturating_add(1),
                Some(_) => c.from > 0,
                None => false,
            };
            before = Some((c.rank, c.gen_no, c.to));
        }
        out
    }

    /// The versions of the state file `name`, the newest first.
    fn versions(&self, name: &str) -> Vec<(FileAt, Version)> {
        let mut out = Vec::new();
        for (rank, (kid, k)) in self.in_order().into_iter().enumerate() {
            for (no, p) in k.parts.iter().filter(|(_, p)| p.name == name) {
                out.extend(p.versions.iter().map(|v| (rank, FileAt::of(kid, *no, p), *v)));
            }
        }
        out.sort_by_key(|(rank, _, v)| (*rank, v.gen_no));
        out.reverse();
        // (of a version that came twice, the later one)
        out.dedup_by_key(|(rank, _, v)| (*rank, v.gen_no));
        out.into_iter().take(MAX_VERSIONS).map(|(_, f, v)| (f, v)).collect()
    }
}

/// A part's file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileAt {
    kid: String,
    no: u64,
    day: String,
    name: String,
}

impl FileAt {
    fn of(kid: &str, no: u64, p: &Part) -> FileAt {
        FileAt { kid: kid.to_string(), no, day: p.day.clone(), name: p.name.clone() }
    }

    fn file_name(&self) -> String {
        format!("{}.{:04}.{}{PART}", self.day, self.no, self.name)
    }
}

/// What a part has of one generation of a log, as it is read.
#[derive(Debug, Clone)]
struct Chunk {
    /// The place of its key among the car's.
    rank: usize,
    file: FileAt,
    gen_no: u64,
    from: u64,
    to: u64,
    /// Something is missing between the chunk before and this one, and within it.
    hole: bool,
    holes_within: bool,
    first_ms: Option<u64>,
    last_ms: Option<u64>,
    /// It ends with a whole line.
    clean: bool,
}

impl Chunk {
    fn same_gen(&self, other: &Chunk) -> bool {
        (self.rank, self.gen_no) == (other.rank, other.gen_no)
    }

    /// Its last line goes on in `next`, the chunk after it.
    fn goes_on_in(&self, next: &Chunk) -> bool {
        !self.clean && !next.hole && self.same_gen(next)
    }
}

/// `<YYYY-MM-DD>.<nnnn>.<name>.part`.
fn part_of(file: &str) -> Option<(String, u64, String)> {
    let (day, rest) = file.strip_suffix(PART)?.split_once('.')?;
    let (no, name) = rest.split_once('.')?;
    let b = day.as_bytes();
    let ok = b.len() == 10
        && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
        && no.len() >= 4
        && no.bytes().all(|c| c.is_ascii_digit())
        && valid_name(name);
    if !ok {
        return None;
    }
    Some((day.to_string(), no.parse().ok()?, name.to_string()))
}

fn valid_car(car: &str) -> bool {
    car.len() <= 20 && car.strip_prefix('c').is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

fn valid_kid(kid: &str) -> bool {
    kid.len() == 16 && kid.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// The contract's rule for a file's name (it is a part of a path here).
fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name.bytes().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-'))
        && !name.contains("..")
}

/// A part's day (`YYYY-MM-DD`, as [`part_of`] checked it), counted from 1970-01-01.
fn day_number(day: &str) -> i64 {
    let mut words = day.split('-').map(|w| w.parse::<i64>().unwrap_or(0));
    let mut next = || words.next().unwrap_or(0);
    let (y, m, d) = (next(), next(), next());
    days_from_civil(y, m, d)
}

/// The UTC day of `ms`.
fn day_of(ms: u64) -> String {
    crate::store::day_of(i64::try_from(ms).unwrap_or(i64::MAX))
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

/// An empty file only its owner can read (the sealed file's header is written as it is opened).
fn new_file(path: &Path) -> io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path).map(drop)
}

/// What decides which parts go.
struct Weighed {
    kid: String,
    no: u64,
    /// Counted from 1970-01-01.
    day: i64,
    bytes: u64,
    /// For a part of a state file: how many newer versions of that file are in the parts after it.
    newer: Option<u64>,
    goes: bool,
}

/// What an upload adds: by file, its records' heads and bytes.
type Writes<'a> = BTreeMap<(&'a str, Kind), Vec<(Head, &'a [u8])>>;

/// The cars' Sentry USB logs. Every method that reads or writes files blocks.
pub struct PiLogs {
    dir: PathBuf,
    vault: Arc<Vault>,
    /// The data folder's write gate: whoever calls [`PiLogs::store`], [`PiLogs::clean`] or [`PiLogs::remove`] goes
    /// through it first.
    pub gate: gate::Gate,
    limits: Limits,
    locks: KeyLocks<Mutex<()>>,
    cars: Mutex<Lru<Index>>,
}

impl PiLogs {
    /// The logs in `<data>/pi-logs` (made with the first upload, not before).
    pub fn new(data: &Path, vault: Arc<Vault>, gate: gate::Gate) -> Arc<PiLogs> {
        PiLogs::with_limits(data, vault, gate, Limits::default())
    }

    pub fn with_limits(data: &Path, vault: Arc<Vault>, gate: gate::Gate, limits: Limits) -> Arc<PiLogs> {
        Arc::new(PiLogs {
            dir: data.join(DIR),
            vault,
            gate,
            limits,
            locks: KeyLocks::new(),
            cars: Mutex::new(Lru::new(CACHED)),
        })
    }

    fn folder(&self, car: &str, kid: &str) -> PathBuf {
        self.dir.join(car).join(kid)
    }

    /// The keys of a car and their parts with their sizes, as the folder has them.
    fn listing(&self, car: &str) -> io::Result<BTreeMap<String, Vec<(FileAt, u64)>>> {
        let mut out = BTreeMap::new();
        if !valid_car(car) {
            return Ok(out);
        }
        let kids = match std::fs::read_dir(self.dir.join(car)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            r => r?,
        };
        for k in kids {
            let k = k?;
            let Some(kid) = k.file_name().to_str().filter(|k| valid_kid(k)).map(str::to_string) else { continue };
            let mut parts = Vec::new();
            for f in std::fs::read_dir(k.path())? {
                let f = f?;
                let Some((day, no, name)) = f.file_name().to_str().and_then(part_of) else { continue };
                parts.push((FileAt { kid: kid.clone(), no, day, name }, f.metadata()?.len()));
            }
            parts.sort_by_key(|(f, _)| f.no);
            out.insert(kid, parts);
        }
        Ok(out)
    }

    /// Calls `each` with a part's records in order. Damaged ones are left out, and a part deleted meanwhile is empty.
    fn read_part(&self, car: &str, f: &FileAt, mut each: impl FnMut(Head, &[u8])) -> io::Result<()> {
        let name = f.file_name();
        let label = format!("{DIR}/{car}/{}/{name}", f.kid);
        let mut r = match self.vault.records_read(&self.folder(car, &f.kid).join(&name), &label) {
            Ok(r) => r,
            Err(vault::Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(vault::Error::Io(e)) => return Err(e),
            Err(e) => {
                tracing::warn!("a file of a Sentry USB's logs can't be opened, it is left out: {e}");
                return Ok(());
            }
        };
        let read = r.read_lenient(|record| {
            let mut halves = record.unwrap_or_default().splitn(2, |b| *b == b'\n');
            if let (Some(head), Some(raw)) = (halves.next(), halves.next())
                && let Ok(head) = serde_json::from_slice::<Head>(head)
            {
                each(head, raw);
            }
            Ok(())
        });
        match read {
            // (the records after a damaged length can't be reached)
            Err(e) if matches!(e.kind(), io::ErrorKind::Other | io::ErrorKind::UnexpectedEof) => {
                tracing::warn!("the end of a file of a Sentry USB's logs can't be read, it is left out: {e}");
                Ok(())
            }
            r => r,
        }
    }

    fn read_marks(&self, car: &str, kid: &str) -> io::Result<Marks> {
        let label = format!("{DIR}/{car}/{kid}/{STATE}");
        let read = match self.vault.read_file(&self.folder(car, kid).join(STATE), &label) {
            Ok(None) => return Ok(Marks::default()),
            Err(vault::Error::Io(e)) => return Err(e),
            Ok(Some(b)) => serde_json::from_slice::<Marks>(&b).map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        Ok(read.unwrap_or_else(|e| {
            tracing::warn!("how far a Sentry USB's logs came can't be read, it is worked out from them: {e}");
            Marks::default()
        }))
    }

    fn write_marks(&self, car: &str, kid: &str, marks: &Marks) -> io::Result<()> {
        let json = serde_json::to_vec(marks).map_err(io::Error::other)?;
        let label = format!("{DIR}/{car}/{kid}/{STATE}");
        self.vault.write_file(&self.folder(car, kid).join(STATE), &label, &json).map_err(io_err)
    }

    /// What the car has: from memory (taken out), or read from its parts. The caller holds the car's lock.
    fn index(&self, car: &str) -> io::Result<Index> {
        if let Some(i) = lock(&self.cars).take(car) {
            return Ok(i);
        }
        let mut index = Index::default();
        for (kid, files) in self.listing(car)? {
            let mut marks = self.read_marks(car, &kid)?;
            let written = marks.n;
            let mut k = Kid::default();
            for (f, bytes) in files {
                let mut p = Part::new(&f.name, &f.day);
                p.bytes = bytes;
                self.read_part(car, &f, |h, raw| {
                    let confirms = p.note(&h, raw);
                    if h.n <= written {
                        return;
                    }
                    k.ahead.insert(f.no);
                    if let Some(to) = confirms {
                        marks.raise(&f.name, h.gen_no, to);
                    }
                    marks.since = Some(marks.since.map_or(h.received, |s| s.min(h.received)));
                    if h.n > marks.n {
                        marks.n = h.n;
                        marks.last =
                            Some(Last { received: h.received, at_ms: h.at_ms, synced: h.synced, more: h.more });
                    }
                })?;
                marks.part = marks.part.max(f.no);
                if let Some(kind) = p.kind {
                    marks.kinds.entry(f.name.clone()).or_insert(kind);
                }
                k.parts.insert(f.no, p);
            }
            marks.trim();
            k.marks = marks;
            index.kids.insert(kid, k);
        }
        Ok(index)
    }

    fn keep(&self, car: &str, index: Index) {
        if !index.kids.is_empty() {
            lock(&self.cars).put(car.to_string(), index);
        }
    }

    /// Where the records are ahead of the marks on the disk: puts both there for certain.
    fn settle(&self, car: &str, index: &mut Index) -> io::Result<()> {
        for (kid, k) in index.kids.iter_mut().filter(|(_, k)| !k.ahead.is_empty()) {
            let dir = self.folder(car, kid);
            for (no, p) in k.parts.iter().filter(|(no, _)| k.ahead.contains(*no)) {
                vault::disk::sync_file(&dir.join(FileAt::of(kid, *no, p).file_name()))?;
            }
            vault::disk::sync_dir(&dir)?;
            self.write_marks(car, kid, &k.marks)?;
            k.ahead.clear();
        }
        Ok(())
    }

    /// What `read` makes of what the car has.
    fn with_index<T>(&self, car: &str, read: impl FnOnce(&Index) -> T) -> io::Result<T> {
        let held = self.locks.get(car);
        let _held = lock(&held);
        let index = self.index(car)?;
        let out = read(&index);
        self.keep(car, index);
        Ok(out)
    }

    /// Stores the parts of upload `n` of the Pi with the key `kid`, received at `now` (Unix ms): what became of each,
    /// in their order. When it returns, what it says is on the disk, the upload's number included. Goes through the
    /// gate first.
    pub fn store(
        &self,
        car: &str,
        kid: &str,
        n: u64,
        about: &About,
        pieces: Vec<Piece>,
        now: u64,
    ) -> Result<Vec<Answer>, Failed> {
        if !valid_car(car) || !valid_kid(kid) || !pieces.iter().all(|p| valid_name(&p.name)) {
            return Err(Failed::Io(io::Error::new(io::ErrorKind::InvalidInput, "not a car, a key or a log's name")));
        }
        let held = self.locks.get(car);
        let _held = lock(&held);
        // (on an error the index is let go, and read again from the disk)
        let mut index = self.index(car)?;
        self.settle(car, &mut index)?;
        let mut marks = index.kids.get(kid).map(|k| k.marks.clone()).unwrap_or_default();
        if n <= marks.n {
            self.keep(car, index);
            return Err(Failed::Old(marks.n));
        }
        let mut answers = Vec::with_capacity(pieces.len());
        let mut writes = Writes::new();
        for p in &pieces {
            let (code, kept) = marks.judge(p);
            let newest_gen = if code == "old_gen" { marks.newest(&p.name) } else { None };
            answers.push(Answer { name: p.name.clone(), gen_no: p.gen_no, confirmed: 0, code, newest_gen });
            let (Some((from, lost)), Some(bytes)) = (kept, p.bytes.as_deref()) else { continue };
            // (the bytes held already are left out)
            let skip = usize::try_from(from.saturating_sub(p.from)).unwrap_or(usize::MAX);
            let fresh = bytes.get(skip..).unwrap_or_default();
            let records = writes.entry((p.name.as_str(), p.kind)).or_default();
            let mut at = from;
            for raw in fresh.chunks(RAW) {
                let head = Head {
                    gen_no: p.gen_no,
                    kind: p.kind,
                    from: at,
                    to: p.to,
                    boot: p.boot.clone().filter(|b| b.len() <= MAX_BOOT),
                    lost: lost && at == from,
                    n,
                    at_ms: about.at_ms,
                    synced: about.synced,
                    tz_min: about.tz_min,
                    more: about.more,
                    received: now,
                };
                at += raw.len() as u64;
                records.push((head, raw));
            }
        }
        for a in &mut answers {
            a.confirmed = marks.confirmed(&a.name, a.gen_no);
        }
        if !writes.is_empty() && (self.limits.free_space)(&self.dir) < self.limits.min_free {
            self.keep(car, index);
            return Err(Failed::Full);
        }
        marks.n = n;
        marks.since = marks.since.or(Some(now));
        marks.last = Some(Last { received: now, at_ms: about.at_ms, synced: about.synced, more: about.more });
        marks.trim();
        vault::disk::make_dirs(&self.folder(car, kid))?;
        let k = index.kids.entry(kid.to_string()).or_default();
        for (file, records) in &writes {
            marks.part = self.append(car, kid, k, *file, records, marks.part)?;
        }
        self.write_marks(car, kid, &marks)?;
        k.marks = marks;
        match self.prune(car, &mut index, now) {
            Ok(()) => self.keep(car, index),
            Err(e) => tracing::warn!("a Sentry USB's old logs could not be deleted: {e}"),
        }
        Ok(answers)
    }

    /// Adds records of a file to its newest part, or to a new one numbered after `last`; the highest number then.
    fn append(
        &self,
        car: &str,
        kid: &str,
        k: &mut Kid,
        (name, kind): (&str, Kind),
        records: &[(Head, &[u8])],
        last: u64,
    ) -> io::Result<u64> {
        let Some((first, _)) = records.first() else { return Ok(last) };
        let day = day_of(first.received);
        let mut items = Vec::with_capacity(records.len());
        for (h, raw) in records {
            let mut r = serde_json::to_vec(h).map_err(io::Error::other)?;
            r.push(b'\n');
            r.extend_from_slice(raw);
            items.push(r);
        }
        let dir = self.folder(car, kid);
        let newest = k.parts.iter().rev().find(|(_, p)| p.name == name);
        let open = newest
            .filter(|(_, p)| p.kind == Some(kind) && p.day == day && p.bytes < self.limits.part_bytes)
            .map(|(no, _)| *no);
        let (mut no, mut fresh) = open.map_or((last + 1, true), |no| (no, false));
        loop {
            let f = FileAt { kid: kid.to_string(), no, day: day.clone(), name: name.to_string() };
            let path = dir.join(f.file_name());
            if fresh {
                new_file(&path)?;
            }
            let mut out = match self.vault.records(&path, &format!("{DIR}/{car}/{kid}/{}", f.file_name())) {
                Ok(out) => out,
                // a damaged part is left as it is, the records go to the next
                Err(e) if !fresh && !matches!(e, vault::Error::Io(_)) => {
                    (no, fresh) = (last + 1, true);
                    continue;
                }
                Err(e) => return Err(io_err(e)),
            };
            let before = std::fs::metadata(&path)?.len();
            if let Err(e) = out.append_each(&items) {
                // (nothing of a write that failed stays, if that can be helped: it comes again)
                drop(out);
                if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path) {
                    let _ = f.set_len(before).and_then(|()| f.sync_all());
                }
                return Err(e);
            }
            if fresh {
                vault::disk::sync_dir(&dir)?;
            }
            let p = k.parts.entry(no).or_insert_with(|| Part::new(name, &day));
            p.bytes = std::fs::metadata(&path)?.len();
            for (h, raw) in records {
                p.note(h, raw);
            }
            return Ok(last.max(no));
        }
    }

    /// The parts of a car that are over the limits at `now`: those too old, and while there are too many bytes first
    /// the parts with old versions of state files alone, then the oldest of the logs, then the oldest there are.
    /// Whether any goes does not depend on [`Weighed::newer`].
    fn over(&self, mut parts: Vec<Weighed>, now: u64) -> Vec<Weighed> {
        let today = i64::try_from(now / DAY).unwrap_or(i64::MAX);
        let keep = i64::try_from(self.limits.keep_days).unwrap_or(i64::MAX);
        parts.sort_by(|a, b| (&a.kid, a.no).cmp(&(&b.kid, b.no)));
        for key in parts.chunk_by_mut(|a, b| a.kid == b.kid) {
            // (the numbers say what came first, also when the server's clock was wrong. A part made while it was far
            // behind is no older than the one before it: else it would go at once, and the Pi never sends it again)
            let mut before: Option<i64> = None;
            for p in key.iter_mut().filter(|p| p.day <= today) {
                if let Some(b) = before.filter(|b| p.day < b.saturating_sub(keep)) {
                    p.day = b;
                }
                before = Some(p.day);
            }
            // (one made while the clock was ahead is no newer than the one after it, nor than today: else it would
            // stay too long. One with no possible day has that of the one after it too. Every other part keeps its
            // own day: a wrong one after it must never take it along)
            let mut after = today;
            for p in key.iter_mut().rev() {
                if p.day > today || p.day < FIRST_DAY {
                    p.day = after;
                }
                after = p.day;
            }
        }
        parts.sort_by(|a, b| (a.day, a.no, &a.kid).cmp(&(b.day, b.no, &b.kid)));
        let oldest = today.saturating_sub(keep);
        for p in &mut parts {
            p.goes = p.day < oldest;
        }
        let mut bytes: u64 = parts.iter().filter(|p| !p.goes).map(|p| p.bytes).sum();
        let turns: [fn(&Weighed) -> bool; 3] =
            [|p| p.newer.is_some_and(|n| n >= MAX_VERSIONS as u64), |p| p.newer.is_none(), |_| true];
        // (the newest part stays, whatever its size)
        let older = parts.len().saturating_sub(1);
        for turn in turns {
            for p in parts.iter_mut().take(older) {
                if bytes <= self.limits.max_bytes {
                    break;
                }
                if !p.goes && turn(p) {
                    p.goes = true;
                    bytes -= p.bytes;
                }
            }
        }
        parts.retain(|p| p.goes);
        parts
    }

    /// Deletes the car's parts over the limits. The marks on the disk are up to date, and stay.
    fn prune(&self, car: &str, index: &mut Index, now: u64) -> io::Result<()> {
        let mut parts = Vec::new();
        // from the newest back: the versions of each state file seen so far
        let mut seen: BTreeMap<&str, u64> = BTreeMap::new();
        for (kid, k) in index.in_order().into_iter().rev() {
            for (no, p) in k.parts.iter().rev() {
                let newer = (p.kind == Some(Kind::State)).then(|| {
                    let count = seen.entry(p.name.as_str()).or_default();
                    let newer = *count;
                    *count += p.count;
                    newer
                });
                let (kid, day) = (kid.clone(), day_number(&p.day));
                parts.push(Weighed { kid, no: *no, day, bytes: p.bytes, newer, goes: false });
            }
        }
        let mut folders = BTreeSet::new();
        for w in self.over(parts, now) {
            if let Some(k) = index.kids.get_mut(&w.kid)
                && let Some(p) = k.parts.remove(&w.no)
            {
                let dir = self.folder(car, &w.kid);
                vault::disk::remove_file(&dir.join(FileAt::of(&w.kid, w.no, &p).file_name()))?;
                folders.insert(dir);
            }
        }
        for dir in &folders {
            vault::disk::sync_dir(dir)?;
        }
        Ok(())
    }

    /// Deletes every car's parts over the limits. Called now and then, through the gate.
    pub fn clean(&self, now: u64) -> io::Result<()> {
        let cars = match std::fs::read_dir(&self.dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            r => r?,
        };
        for f in cars.flatten() {
            let Some(car) = f.file_name().to_str().filter(|c| valid_car(c)).map(str::to_string) else { continue };
            if let Err(e) = self.clean_car(&car, now) {
                tracing::warn!("a Sentry USB's old logs could not be deleted: {e}");
            }
        }
        Ok(())
    }

    fn clean_car(&self, car: &str, now: u64) -> io::Result<()> {
        let held = self.locks.get(car);
        let _held = lock(&held);
        // (the folder alone says whether anything goes: the parts of a car with nothing to delete are not read)
        let mut parts = Vec::new();
        for (f, bytes) in self.listing(car)?.into_values().flatten() {
            let day = day_number(&f.day);
            parts.push(Weighed { kid: f.kid, no: f.no, day, bytes, newer: None, goes: false });
        }
        if self.over(parts, now).is_empty() {
            return Ok(());
        }
        let mut index = self.index(car)?;
        self.settle(car, &mut index)?;
        self.prune(car, &mut index, now)?;
        self.keep(car, index);
        Ok(())
    }

    /// Deletes all logs of the car; how many bytes they took on the disk. What was confirmed and the uploads' numbers
    /// stay, so nothing deleted is asked for again, nor taken from a recorded upload. Through the gate.
    pub fn remove(&self, car: &str) -> io::Result<u64> {
        let held = self.locks.get(car);
        let _held = lock(&held);
        let mut index = self.index(car)?;
        let mut bytes = 0;
        for (kid, k) in &mut index.kids {
            // (the marks first: the records may be ahead of them)
            k.marks.last = None;
            self.write_marks(car, kid, &k.marks)?;
            k.ahead.clear();
            let dir = self.folder(car, kid);
            while let Some((no, p)) = k.parts.pop_first() {
                vault::disk::remove_file(&dir.join(FileAt::of(kid, no, &p).file_name()))?;
                bytes += p.bytes;
            }
            vault::disk::sync_dir(&dir)?;
        }
        self.keep(car, index);
        Ok(bytes)
    }

    /// The number of the last upload taken from the key (0: none).
    pub fn last_n(&self, car: &str, kid: &str) -> io::Result<u64> {
        self.with_index(car, |i| i.kids.get(kid).map_or(0, |k| k.marks.n))
    }

    /// The newest generation ever taken of each file from the key, also of what was deleted since: what a Pi that lost
    /// its marks is told, so that it goes on above them.
    pub fn gens(&self, car: &str, kid: &str) -> io::Result<BTreeMap<String, u64>> {
        self.with_index(car, |i| {
            let Some(k) = i.kids.get(kid) else { return BTreeMap::new() };
            let names = k.marks.files.keys();
            names.filter_map(|name| Some((name.clone(), k.marks.newest(name)?))).collect()
        })
    }

    /// The names of the files there is something of.
    pub fn names(&self, car: &str) -> io::Result<Vec<String>> {
        self.with_index(car, |i| {
            let parts = i.kids.values().flat_map(|k| k.parts.values());
            let names: BTreeSet<&String> = parts.filter(|p| p.kind.is_some()).map(|p| &p.name).collect();
            names.into_iter().cloned().collect()
        })
    }

    /// What the car has.
    pub fn overview(&self, car: &str) -> io::Result<Overview> {
        self.with_index(car, overview_of)
    }

    /// Lines of a log, newest first in the order of the file, at most `limit`, from `after` on.
    pub fn lines(&self, car: &str, f: &Filter, after: Option<&Cursor>, limit: usize) -> io::Result<Page> {
        let text = f.text.as_ref().map(|t| t.to_lowercase()).filter(|t| !t.is_empty());
        let filter = Filter { text, ..f.clone() };
        let (chunks, rank) = self.with_index(car, |i| {
            let rank = after.and_then(|a| i.in_order().iter().position(|(kid, _)| **kid == a.kid));
            (i.chunks(&filter.name), rank)
        })?;
        let until = match (after, rank) {
            (None, _) => None,
            (Some(a), Some(rank)) => Some((rank, a.gen_no, a.at)),
            // (a key that is gone with all it sent: nothing is older)
            (Some(_), None) => return Ok(Page::default()),
        };
        let mut walk = Walk::start(Loader { logs: self, car, have: None }, chunks, until)?;
        let mut items: Vec<Shown> = Vec::new();
        let mut boot: Option<String> = None;
        while let Some(line) = walk.head.take() {
            let text = String::from_utf8_lossy(&line.raw);
            let shows = filter.shows(&text, line.at_ms);
            if shows && items.len() >= limit.max(1) {
                return Ok(Page { items, next: Some(line.at) });
            }
            walk.head = walk.pull()?;
            // (lines whose start the Pi can't tell are no start of their own: the ones around them are compared)
            boot = line.boot.clone().or(boot);
            let mut marks = Vec::new();
            if let Some(older) = &walk.head {
                if older.boot.as_ref().is_some_and(|o| boot.as_ref().is_some_and(|b| b != o)) {
                    marks.push("boot");
                }
                if (&older.at.kid, older.at.gen_no) != (&line.at.kid, line.at.gen_no) {
                    marks.push("new_file");
                }
            }
            if line.hole {
                marks.push("lost");
            }
            if !line.synced {
                marks.push("clock");
            }
            if shows {
                items.push(Shown {
                    id: line.at.word(),
                    at_ms: line.at_ms,
                    at_from: line.at_from,
                    received_ms: line.received,
                    text: text.chars().take(MAX_TEXT).collect(),
                    boot: line.boot.clone(),
                    marks,
                });
            } else if let Some(last) = items.last_mut() {
                for m in marks {
                    if !last.marks.contains(&m) {
                        last.marks.push(m);
                    }
                }
            }
        }
        Ok(Page { items, next: None })
    }

    /// The bytes and the boot of a version, when they can still be read.
    fn read_version(&self, car: &str, f: &FileAt, v: &Version) -> io::Result<Option<(Vec<u8>, Option<String>)>> {
        let mut bytes: Vec<u8> = Vec::new();
        let mut whole = None;
        self.read_part(car, f, |h, raw| {
            if h.gen_no != v.gen_no || h.kind != Kind::State {
                return;
            }
            if h.from == 0 {
                bytes.clear();
            }
            if h.from == bytes.len() as u64 {
                bytes.extend_from_slice(raw);
                if h.to == bytes.len() as u64 {
                    whole = Some((std::mem::take(&mut bytes), h.boot));
                }
            }
        })?;
        Ok(whole)
    }

    /// A state file at a version (as [`VersionInfo::version`] names it), or at its newest. `None`: no such file or
    /// version.
    pub fn state(&self, car: &str, name: &str, version: Option<&str>) -> io::Result<Option<StateView>> {
        let found = self.with_index(car, |i| i.versions(name))?;
        let word = |f: &FileAt, v: &Version| format!("{}-{}", f.kid, v.gen_no);
        for (f, v) in &found {
            let this = word(f, v);
            if version.is_some_and(|want| want != this) {
                continue;
            }
            // (one damaged since it was listed: the one before it)
            let Some((bytes, boot)) = self.read_version(car, f, v)? else { continue };
            let mut versions = Vec::with_capacity(found.len());
            for (f, v) in &found {
                let version = word(f, v);
                versions.push(VersionInfo { version, received_ms: v.received, at_ms: v.at_ms, bytes: v.bytes });
            }
            return Ok(Some(StateView {
                name: name.to_string(),
                version: this,
                at_ms: v.at_ms,
                received_ms: v.received,
                boot,
                text: String::from_utf8_lossy(&bytes).into_owned(),
                versions,
            }));
        }
        Ok(None)
    }

    /// Gives `sink` a file's bytes, until it says false: a log's generations oldest first (each begins on a line of its
    /// own, as does what follows missing bytes), a state file's newest version.
    pub fn each_raw(&self, car: &str, name: &str, sink: &mut dyn FnMut(&[u8]) -> bool) -> io::Result<()> {
        let (chunks, versions) = self.with_index(car, |i| (i.chunks(name), i.versions(name)))?;
        if chunks.is_empty() {
            for (f, v) in &versions {
                if let Some((bytes, _)) = self.read_version(car, f, v)? {
                    for piece in bytes.chunks(PIECE) {
                        if !sink(piece) {
                            break;
                        }
                    }
                    return Ok(());
                }
            }
            return Ok(());
        }
        let mut loader = Loader { logs: self, car, have: None };
        let mut before: Option<Chunk> = None;
        let mut ended = true;
        for c in chunks {
            let data = loader.get(&c)?;
            let anew = c.hole || before.as_ref().is_some_and(|b| !b.same_gen(&c));
            for (i, r) in data.recs.iter().enumerate() {
                let end = data.recs.get(i + 1).map_or(data.bytes.len(), |n| n.pos);
                if (r.hole || (i == 0 && anew)) && !ended && !sink(b"\n") {
                    return Ok(());
                }
                let raw = data.bytes.get(r.pos..end).unwrap_or_default();
                for piece in raw.chunks(PIECE) {
                    if !sink(piece) {
                        return Ok(());
                    }
                }
                ended = raw.last() == Some(&b'\n');
            }
            before = Some(c);
        }
        Ok(())
    }
}

fn overview_of(i: &Index) -> Overview {
    let last = i.kids.values().filter_map(|k| k.marks.last).max_by_key(|l| l.received);
    let mut out = Overview {
        last_received_ms: last.map(|l| l.received),
        last_pi_ms: last.map(|l| l.at_ms),
        synced: last.map(|l| l.synced),
        more: last.map(|l| l.more),
        ..Overview::default()
    };
    let mut by_name: BTreeMap<&str, Vec<&Part>> = BTreeMap::new();
    for (_, k) in i.in_order() {
        for p in k.parts.values() {
            out.bytes += p.bytes;
            if p.kind.is_some() {
                by_name.entry(p.name.as_str()).or_default().push(p);
            }
        }
    }
    for (name, parts) in by_name {
        let Some(first) = parts.first() else { continue };
        let Some(newest) = parts.iter().max_by_key(|p| p.last_received) else { continue };
        let Some(kind) = newest.kind else { continue };
        let mut info = FileInfo {
            name: name.to_string(),
            kind,
            bytes: parts.iter().map(|p| p.raw).sum(),
            first_ms: Some(first.first_received),
            last_ms: Some(newest.last_received),
            last_received_ms: newest.last_received,
            parts_lost: false,
            versions: 0,
        };
        match kind {
            Kind::Log => {
                let chunks = i.chunks(name);
                info.first_ms = chunks.iter().find_map(|c| c.first_ms).or(info.first_ms);
                info.last_ms = chunks.iter().rev().find_map(|c| c.last_ms).or(info.last_ms);
                info.parts_lost = chunks.iter().any(|c| c.hole || c.holes_within);
                let gens: BTreeSet<(usize, u64)> = chunks.iter().map(|c| (c.rank, c.gen_no)).collect();
                info.versions = gens.len() as u64;
            }
            Kind::State => {
                info.first_ms = parts.iter().find_map(|p| p.versions.first()).map(|v| v.at_ms).or(info.first_ms);
                info.last_ms = parts.iter().rev().find_map(|p| p.versions.last()).map(|v| v.at_ms).or(info.last_ms);
                info.versions = parts.iter().map(|p| p.count).sum();
            }
        }
        out.files.push(info);
    }
    out.files.sort_by(|a, b| (b.last_received_ms, &a.name).cmp(&(a.last_received_ms, &b.name)));
    out
}

/// A record's bytes within a [`Data`].
#[derive(Debug, Clone)]
struct Rec {
    /// Where they begin in it, and in the generation.
    pos: usize,
    at: u64,
    boot: Option<String>,
    received: u64,
    tz_min: i32,
    synced: bool,
    /// Something is missing before them.
    hole: bool,
}

/// Bytes of a generation, and the records they came in.
#[derive(Debug, Clone, Default)]
struct Data {
    recs: Vec<Rec>,
    bytes: Vec<u8>,
}

impl Data {
    fn start(&self) -> u64 {
        self.recs.first().map_or(0, |r| r.at)
    }

    fn end(&self) -> u64 {
        self.recs.last().map_or(0, |r| r.at + self.bytes.len().saturating_sub(r.pos) as u64)
    }

    /// Adds what comes after it.
    fn append(&mut self, mut later: Data) {
        let apart = !self.recs.is_empty() && self.end() != later.start();
        if let Some(r) = later.recs.first_mut() {
            r.hole |= apart;
        }
        let by = self.bytes.len();
        self.recs.extend(later.recs.into_iter().map(|r| Rec { pos: r.pos + by, ..r }));
        self.bytes.append(&mut later.bytes);
    }

    /// Where the line it begins in ends (its line feed included); `None` when that is too far to join it.
    fn first_line(&self) -> Option<usize> {
        let end = self.recs.iter().skip(1).find(|r| r.hole).map_or(self.bytes.len(), |r| r.pos);
        let line = self.bytes.get(..end).unwrap_or_default();
        let end = line.iter().position(|b| *b == b'\n').map_or(end, |i| i + 1);
        (end <= MAX_CARRY).then_some(end)
    }

    /// Cuts it at `k`: it keeps what is before, and gives the rest.
    fn split_off(&mut self, k: usize) -> Data {
        let all = self.bytes.len();
        let k = k.min(all);
        let mut later = Data { recs: Vec::new(), bytes: self.bytes.split_off(k) };
        let recs = std::mem::take(&mut self.recs);
        for (i, r) in recs.iter().enumerate() {
            let end = recs.get(i + 1).map_or(all, |n| n.pos);
            if end > k {
                let skip = k.saturating_sub(r.pos);
                let (pos, at) = (r.pos + skip - k, r.at + skip as u64);
                later.recs.push(Rec { pos, at, hole: r.hole && skip == 0, ..r.clone() });
            }
            if r.pos < k {
                self.recs.push(r.clone());
            }
        }
        later
    }

    /// Its lines, oldest first; `before` is the time of the line before it. What is missing ends a line.
    fn lines(&self, before: Option<u64>) -> Vec<Cut> {
        let mut out = Vec::new();
        let mut latest = before;
        let mut cut = |(start, rec, hole): (usize, usize, bool), end: usize| {
            let Some(r) = self.recs.get(rec) else { return };
            let own = line_time(self.bytes.get(start..end).unwrap_or_default(), r.tz_min, r.received);
            let (at_ms, at_from) = match (own, latest) {
                (Some(t), _) => (t, AtFrom::Line),
                (None, Some(t)) => (t, AtFrom::Before),
                (None, None) => (r.received, AtFrom::Received),
            };
            latest = own.or(latest);
            out.push(Cut { start, end, rec, hole, at_ms, at_from });
        };
        // the line begun and not ended yet: where, in which record, and whether something is missing before it
        let mut open: Option<(usize, usize, bool)> = None;
        for (i, r) in self.recs.iter().enumerate() {
            let end = self.recs.get(i + 1).map_or(self.bytes.len(), |n| n.pos);
            if r.hole
                && let Some(o) = open.take()
            {
                cut(o, r.pos);
            }
            let mut pos = r.pos;
            while pos < end {
                let line = open.take().unwrap_or((pos, i, r.hole && pos == r.pos));
                let rest = self.bytes.get(pos..end).unwrap_or_default();
                if let Some(n) = rest.iter().position(|b| *b == b'\n') {
                    cut(line, pos + n);
                    pos += n + 1;
                } else {
                    open = Some(line);
                    pos = end;
                }
            }
        }
        if let Some(o) = open {
            cut(o, self.bytes.len());
        }
        out
    }
}

/// A line within a [`Data`].
#[derive(Debug, Clone, Copy)]
struct Cut {
    start: usize,
    end: usize,
    /// The record it begins in.
    rec: usize,
    hole: bool,
    at_ms: u64,
    at_from: AtFrom,
}

/// Reads chunks, the part read last kept (several generations can be in one).
struct Loader<'a> {
    logs: &'a PiLogs,
    car: &'a str,
    have: Option<(FileAt, BTreeMap<u64, Data>)>,
}

impl Loader<'_> {
    /// The bytes of a chunk: none when its part was deleted meanwhile, more when it has grown.
    fn get(&mut self, c: &Chunk) -> io::Result<Data> {
        if let Some((f, gens)) = &mut self.have
            && *f == c.file
            && let Some(data) = gens.remove(&c.gen_no)
        {
            return Ok(data);
        }
        self.have = None;
        let mut gens: BTreeMap<u64, Data> = BTreeMap::new();
        self.logs.read_part(self.car, &c.file, |h, raw| {
            if h.kind != Kind::Log || raw.is_empty() {
                return;
            }
            let rec = Rec {
                pos: 0,
                at: h.from,
                boot: h.boot,
                received: h.received,
                tz_min: h.tz_min,
                synced: h.synced,
                hole: h.lost,
            };
            gens.entry(h.gen_no).or_default().append(Data { recs: vec![rec], bytes: raw.to_vec() });
        })?;
        let data = gens.remove(&c.gen_no).unwrap_or_default();
        self.have = Some((c.file.clone(), gens));
        Ok(data)
    }
}

/// A line on its way to a page.
struct Line {
    at: Cursor,
    raw: Vec<u8>,
    boot: Option<String>,
    received: u64,
    synced: bool,
    hole: bool,
    at_ms: u64,
    at_from: AtFrom,
}

/// A walk back through a log's lines, a part in memory at a time.
struct Walk<'a> {
    loader: Loader<'a>,
    /// What is older than `data`, the next last.
    chunks: Vec<Chunk>,
    /// The end of a line that begins in the next chunk, with the chunk it was cut from.
    carry: Option<(Chunk, Data)>,
    /// What is being given, its key and generation, and its lines up to the newest not given yet.
    data: Data,
    kid: String,
    gen_no: u64,
    lines: Vec<Cut>,
    /// Lines after this place (the key's, the generation, the start) are not given: where a page ended.
    until: Option<(usize, u64, u64)>,
    /// The next line to give.
    head: Option<Line>,
}

impl<'a> Walk<'a> {
    fn start(loader: Loader<'a>, mut chunks: Vec<Chunk>, until: Option<(usize, u64, u64)>) -> io::Result<Walk<'a>> {
        if let Some(until) = until {
            let mut n = chunks.partition_point(|c| (c.rank, c.gen_no, c.from) <= until);
            // (the first line given may go on in the chunks after its own)
            while let (Some(a), Some(b)) = (n.checked_sub(1).and_then(|i| chunks.get(i)), chunks.get(n))
                && a.goes_on_in(b)
            {
                n += 1;
            }
            chunks.truncate(n);
        }
        let (kid, lines) = (String::new(), Vec::new());
        let mut w =
            Walk { loader, chunks, carry: None, data: Data::default(), kid, gen_no: 0, lines, until, head: None };
        w.head = w.pull()?;
        Ok(w)
    }

    /// Reads what is older than `data`; false when there is nothing.
    fn load(&mut self) -> io::Result<bool> {
        let (chunk, data) = match (self.carry.take(), self.chunks.pop()) {
            (None, None) => return Ok(false),
            (Some(carried), None) => carried,
            (carried, Some(chunk)) => {
                let mut data = self.loader.get(&chunk)?;
                if let Some(r) = data.recs.first_mut() {
                    r.hole = chunk.hole;
                }
                // a line begun in an older chunk waits for it (unless the records it goes on in can't be read)
                let goes_back = self.chunks.last().is_some_and(|older| older.goes_on_in(&chunk))
                    && !data.recs.is_empty()
                    && data.start() == chunk.from;
                if let Some((_, later)) = carried {
                    data.append(later);
                }
                let cut = if goes_back { data.first_line() } else { None };
                if let Some(k) = cut {
                    let later = data.split_off(k);
                    self.carry = Some((chunk.clone(), data));
                    data = later;
                }
                (chunk, data)
            }
        };
        self.lines = data.lines(self.chunks.iter().rev().find_map(|c| c.last_ms));
        if let Some(until) = self.until {
            self.lines.retain(|l| {
                let at = data.recs.get(l.rec).map_or(0, |r| place(r, l));
                (chunk.rank, chunk.gen_no, at) <= until
            });
        }
        (self.data, self.kid, self.gen_no) = (data, chunk.file.kid, chunk.gen_no);
        Ok(true)
    }

    fn pull(&mut self) -> io::Result<Option<Line>> {
        loop {
            while let Some(l) = self.lines.pop() {
                let Some(r) = self.data.recs.get(l.rec) else { continue };
                let raw = self.data.bytes.get(l.start..l.end).unwrap_or_default();
                let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
                return Ok(Some(Line {
                    at: Cursor { kid: self.kid.clone(), gen_no: self.gen_no, at: place(r, &l) },
                    raw: raw.to_vec(),
                    boot: r.boot.clone(),
                    received: r.received,
                    synced: r.synced,
                    hole: l.hole,
                    at_ms: l.at_ms,
                    at_from: l.at_from,
                }));
            }
            if !self.load()? {
                return Ok(None);
            }
        }
    }
}

/// Where a line that begins in the record `r` starts in its generation.
fn place(r: &Rec, l: &Cut) -> u64 {
    r.at + l.start.saturating_sub(r.pos) as u64
}

/// The time at the start of a line, Unix ms: ISO 8601, `date`'s own in both orders, and syslog's. One that names no
/// zone, or names it by letters other than `UTC`, `GMT` and `Z`, is `tz_min` minutes ahead of UTC; one without a year
/// is the last such day before the line was `received` (a day's grace for a clock that is ahead).
pub fn line_time(line: &[u8], tz_min: i32, received: u64) -> Option<u64> {
    let start = line.get(..line.len().min(80))?;
    let ascii = start.iter().position(|b| !b.is_ascii()).unwrap_or(start.len());
    let s = std::str::from_utf8(start.get(..ascii)?).ok()?.trim_start();
    let s = s.strip_prefix('[').unwrap_or(s);
    match s.bytes().next()? {
        b'0'..=b'9' => iso_time(s, i64::from(tz_min)),
        b'A'..=b'Z' => worded_time(s, i64::from(tz_min), received),
        _ => None,
    }
}

/// The number in the `n` digits at `at` (a few: no date has more than four in a row).
fn digits(b: &[u8], at: usize, n: usize) -> Option<i64> {
    b.get(at..at + n)?.iter().try_fold(0, |v, c| c.is_ascii_digit().then(|| v * 10 + i64::from(c - b'0')))
}

/// No word goes on at `at`.
fn ends(b: &[u8], at: usize) -> bool {
    b.get(at).is_none_or(|c| !c.is_ascii_alphanumeric())
}

/// `HH:MM:SS`, with a fraction or not: the milliseconds since midnight, and where it ends.
fn time_of_day(b: &[u8]) -> Option<(i64, usize)> {
    let (h, m, s) = (digits(b, 0, 2)?, digits(b, 3, 2)?, digits(b, 6, 2)?);
    if b.get(2) != Some(&b':') || b.get(5) != Some(&b':') || h > 23 || m > 59 || s > 60 {
        return None;
    }
    let (mut ms, mut end) = (0, 8);
    if matches!(b.get(8), Some(b'.' | b',')) && digits(b, 9, 1).is_some() {
        end = 9;
        // (the first three digits count)
        let mut worth = 100;
        while let Some(d) = digits(b, end, 1) {
            ms += d * worth;
            worth /= 10;
            end += 1;
        }
    }
    // (a leap second is the one before it)
    Some((h * HOUR + m * MINUTE + s.min(59) * SECOND + ms, end))
}

/// The minutes ahead of UTC a zone names (`Z`, `UTC`, `GMT`, `-0600`, `+05:30`, `-06`): after a space, where a message
/// can begin too, only with its minutes.
fn zone(s: &str) -> Option<i64> {
    let word = s.trim_start_matches(' ');
    let b = word.as_bytes();
    let sign = match b.first()? {
        b'Z' | b'z' if ends(b, 1) => return Some(0),
        b'U' | b'G' if (word.starts_with("UTC") || word.starts_with("GMT")) && ends(b, 3) => return Some(0),
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let h = digits(b, 1, 2)?;
    let (m, end) = if b.get(3) == Some(&b':') {
        (digits(b, 4, 2)?, 6)
    } else if let Some(m) = digits(b, 3, 2) {
        (m, 5)
    } else if word.len() == s.len() {
        (0, 3)
    } else {
        return None;
    };
    (ends(b, end) && h <= 24 && m < 60).then_some(sign * (h * 60 + m))
}

/// The Unix ms of a time of day on a date (year, month, day), in a zone; `None` for a date there is not.
fn moment((y, m, d): (i64, i64, i64), of_day: i64, zone: i64) -> Option<u64> {
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    // (30 February would be a day of March)
    if i64::from(civil_from_days(days).2) != d {
        return None;
    }
    u64::try_from(days * 24 * HOUR + of_day - zone * MINUTE).ok()
}

/// `2026-12-19T18:29:04.123456-0600`, a space in place of the `T`, or no zone.
fn iso_time(s: &str, tz_min: i64) -> Option<u64> {
    let b = s.as_bytes();
    let date = (digits(b, 0, 4)?, digits(b, 5, 2)?, digits(b, 8, 2)?);
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') || !matches!(b.get(10), Some(b'T' | b't' | b' ')) {
        return None;
    }
    let (of_day, end) = time_of_day(b.get(11..)?)?;
    moment(date, of_day, s.get(11 + end..).and_then(zone).unwrap_or(tz_min))
}

fn month_of(word: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    (1..).zip(MONTHS).find(|(_, m)| *m == word).map(|(i, _)| i)
}

fn day_in_month(word: &str) -> Option<i64> {
    if matches!(word.len(), 1 | 2) { digits(word.as_bytes(), 0, word.len()) } else { None }
}

fn year_of(word: &str) -> Option<i64> {
    let word = word.trim_end_matches([':', ',', ']']);
    if word.len() == 4 { digits(word.as_bytes(), 0, 4) } else { None }
}

/// `Sat Dec 19 18:29:04 CST 2026`, `Sat 19 Dec 18:29:04 CST 2026`, the same with the year before the time or with AM
/// and PM (as some locales have `date` write it), and syslog's `Dec 19 18:29:04`.
fn worded_time(s: &str, tz_min: i64, received: u64) -> Option<u64> {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let mut words = s.split_ascii_whitespace().peekable();
    let dated = words.next_if(|w| DAYS.contains(&w.trim_end_matches(','))).is_some();
    let (a, b) = (words.next()?, words.next()?);
    let (m, d) = match (month_of(a), day_in_month(b)) {
        (Some(m), Some(d)) => (m, d),
        _ if dated => (month_of(b)?, day_in_month(a)?),
        _ => return None,
    };
    let mut y = words.peek().and_then(|w| year_of(w));
    if y.is_some() {
        words.next();
    }
    let time = words.next()?.as_bytes();
    let (mut of_day, end) = time_of_day(time)?;
    if !ends(time, end) {
        return None;
    }
    let mut named = None;
    // (after syslog's comes the host, whatever it is called)
    if dated {
        if let Some(half) = words.next_if(|w| matches!(*w, "AM" | "PM")) {
            if !(1..=12).contains(&(of_day / HOUR)) {
                return None;
            }
            of_day = of_day % (12 * HOUR) + if half == "PM" { 12 * HOUR } else { 0 };
        }
        let year_next = words.peek().and_then(|w| year_of(w));
        if y.is_some() || year_next.is_none() {
            named = words.next().and_then(zone);
            y = y.or_else(|| words.peek().and_then(|w| year_of(w)));
        } else {
            y = year_next;
        }
    }
    let zone = named.unwrap_or(tz_min);
    if let Some(y) = y {
        return moment((y, m, d), of_day, zone);
    }
    let next = civil_from_days(i64::try_from(received / DAY).ok()?).0 + 1;
    let latest = received.saturating_add(DAY);
    // (far enough back for a 29 February)
    (0..=9).find_map(|back| moment((next - back, m, d), of_day, zone).filter(|t| *t <= latest))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 2026-12-20 00:29:04 UTC, which is 18:29:04 on the 19th six hours behind.
    const T: u64 = 1_797_726_544_000;
    const CST: i32 = -360;

    fn at(line: &str) -> Option<u64> {
        line_time(line.as_bytes(), CST, T + 5000)
    }

    #[test]
    fn iso_times() {
        for s in [
            "2026-12-19T18:29:04-0600 host unit[1]: up",
            "2026-12-19T18:29:04-06:00 up",
            "2026-12-19T18:29:04-06",
            "2026-12-20T00:29:04Z up",
            "2026-12-20t00:29:04z",
            "2026-12-20 00:29:04 UTC: up",
            "2026-12-20 00:29:04 GMT",
            "2026-12-20T05:59:04+05:30 up",
            "2026-12-19 18:29:04 -0600 up",
            "2026-12-19 18:29:04",
            "2026-12-19 18:29:04 CST up",
            "2026-12-19 18:29:04: up",
            "[2026-12-19 18:29:04] up",
            "  2026-12-19T18:29:04 up",
            // (a message, no zone)
            "2026-12-19 18:29:04 -61 dBm",
            "2026-12-19 18:29:04 Zone 3 is up",
        ] {
            assert_eq!(at(s), Some(T), "{s}");
        }
        assert_eq!(at("2026-12-19T18:29:04.123456-0600 up"), Some(T + 123));
        assert_eq!(at("2026-12-19 18:29:04,5 up"), Some(T + 500));
        assert_eq!(at("2026-12-19 18:29:04.07 up"), Some(T + 70));
        assert_eq!(at("2026-12-19T18:29:60-0600"), Some(T + 55_000), "a leap second");
        assert_eq!(line_time("2026-12-20 00:29:04 sp\u{e4}ter".as_bytes(), 0, 0), Some(T), "not only ASCII after it");
        assert_eq!(line_time(b"2028-02-29T00:00:00Z", 0, 0), Some(1_835_395_200_000));
        assert_eq!(line_time(b"1970-01-01T00:00:07Z", 0, 0), Some(7000), "a clock never set");
    }

    #[test]
    fn times_as_date_writes_them() {
        for s in [
            "Sat Dec 19 18:29:04 CST 2026",
            "Sat Dec 19 18:29:04 CST 2026: up",
            "Sat 19 Dec 18:29:04 CST 2026 up",
            "Sun Dec 20 00:29:04 UTC 2026 up",
            "Sun 20 Dec 00:29:04 GMT 2026 up",
            "Sun Dec 20 05:59:04 +0530 2026 up",
            "Sat Dec 19 21:29:04 -03 2026 up",
            "Sat Dec 19 18:29:04 2026 up",
            "Sat 19 Dec 2026 06:29:04 PM CST up",
            "Sat Dec 19 06:29:04 PM CST 2026 up",
            "Sun 20 Dec 2026 12:29:04 AM UTC up",
            // (no year at all: as syslog's)
            "Sat Dec 19 18:29:04 up",
        ] {
            assert_eq!(at(s), Some(T), "{s}");
        }
    }

    #[test]
    fn syslogs_times_get_the_year_they_were_received_in() {
        assert_eq!(at("Dec 19 18:29:04 sentryusb kernel: up"), Some(T));
        // (the host's name is no zone)
        assert_eq!(at("Dec 19 18:29:04 UTC up"), Some(T));
        let day = |line: &str, received: &str| {
            let received = line_time(received.as_bytes(), 0, 0).unwrap();
            day_of(line_time(line.as_bytes(), 0, received).unwrap())
        };
        assert_eq!(day("Dec  9 01:00:00 x", "2026-12-19T00:00:00Z"), "2026-12-09");
        assert_eq!(day("Dec 31 23:59:00 x", "2027-01-01T00:01:00Z"), "2026-12-31");
        assert_eq!(day("Jan  1 00:01:00 x", "2026-12-31T23:59:00Z"), "2027-01-01", "a clock a little ahead");
        assert_eq!(day("Dec 25 00:00:00 x", "2026-12-19T00:00:00Z"), "2025-12-25");
        assert_eq!(day("Feb 29 12:00:00 x", "2027-03-01T00:00:00Z"), "2024-02-29");
        assert_eq!(day("Feb 29 12:00:00 x", "2028-02-29T13:00:00Z"), "2028-02-29");
    }

    #[test]
    fn what_is_no_time() {
        for s in [
            "",
            " ",
            "up",
            "[    4.214006] usb 1-1: up",
            "2026-12-19",
            "2026-12-19 18:29",
            "2026-12-19T18:29:0",
            "2026-13-01 00:00:00",
            "2026-02-30 00:00:00",
            "2026-12-19 24:00:00",
            "2026-12-19 18:61:00",
            "2026/12/19 18:29:04",
            "99999999999999999999999999999999999999",
            "Dec 19",
            "Dec 32 18:29:04 x",
            "Dec 99999999999999999999999999 18:29:04 x",
            "19 Dec 18:29:04 x",
            "Dec 19 18:29:04x up",
            "Sat Dec 19 13:29:04 PM CST 2026",
            "Sat up Dec 19",
            "Decide 19 18:29:04",
            "\u{e4}2026-12-19 18:29:04",
        ] {
            assert_eq!(at(s), None, "{s}");
        }
    }

    #[test]
    fn a_car_being_read_holds_up_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::open_or_create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let limits = Limits { free_space: |_| u64::MAX, ..Limits::default() };
        let logs = PiLogs::with_limits(&data, Arc::new(v), gate::Gate::memory(), limits);
        // (what is held while the first car's index is made from its parts)
        let held = logs.locks.get("c1");
        let _held = lock(&held);
        let about = About { at_ms: T, synced: true, boot: String::new(), tz_min: 0, more: false };
        let (name, bytes) = ("kernel.log".to_string(), Some(b"up\n".to_vec()));
        let p = Piece { name, kind: Kind::Log, gen_no: 1, boot: None, from: 0, to: 3, lost: false, bytes };
        let r = logs.store("c2", "0123456789abcdef", 1, &about, vec![p], T).unwrap();
        assert_eq!((r[0].code, r[0].confirmed), ("ok", 3));
    }

    #[test]
    fn names_keys_and_cars() {
        for ok in ["archiveloop.log", "a", "9.txt", "wifi-health-latest.txt", "storage_health.json"] {
            assert!(valid_name(ok), "{ok}");
        }
        for no in ["", ".log", "-a", "a..b", "A.log", "a/b", "a b", "a\\b", &"a".repeat(65)] {
            assert!(!valid_name(no), "{no}");
        }
        assert!(valid_car("c1") && valid_car("c12"));
        for no in ["", "c", "1", "c1/..", "cx", "C1"] {
            assert!(!valid_car(no), "{no}");
        }
        assert!(valid_kid("0123456789abcdef"));
        assert!(!valid_kid("0123456789ABCDEF") && !valid_kid("0123") && !valid_kid("../456789abcdefg"));
        let f = FileAt { kid: String::new(), no: 12, day: "2026-12-19".into(), name: "kernel.log".into() };
        assert_eq!((day_number("1970-01-02"), day_number(&f.day)), (1, FIRST_DAY));
        assert_eq!(f.file_name(), "2026-12-19.0012.kernel.log.part");
        assert_eq!(part_of(&f.file_name()), Some((f.day, f.no, f.name)));
        for no in ["state.sealed", "2026-12-19.0012.part", "2026-12-19.12.a.part", "2026-12-19.0012.a.log"] {
            assert_eq!(part_of(no), None, "{no}");
        }
        let c = Cursor { kid: "0123456789abcdef".into(), gen_no: 3, at: 70 };
        assert_eq!(c.word(), "0123456789abcdef-3-70");
        assert_eq!(Cursor::parse(&c.word()), Some(c));
        for no in ["", "x-1-2", "0123456789abcdef-1", "0123456789abcdef-1-2-3", "0123456789abcdef--1-2"] {
            assert_eq!(Cursor::parse(no), None, "{no}");
        }
    }

    #[test]
    fn cut_and_joined_again_it_is_the_same() {
        let rec = |pos, at, hole| Rec { pos, at, boot: None, received: 1, tz_min: 0, synced: true, hole };
        let recs = vec![rec(0, 10, true), rec(4, 14, false), rec(7, 30, true)];
        let whole = Data { recs, bytes: b"ab\ncde\nfg".to_vec() };
        let lines = |d: &Data| {
            let text = |c: &Cut| String::from_utf8_lossy(&d.bytes[c.start..c.end]).into_owned();
            d.lines(None).iter().map(|c| (text(c), c.hole)).collect::<Vec<_>>()
        };
        let want = vec![("ab".to_string(), true), ("cde".to_string(), false), ("fg".to_string(), true)];
        assert_eq!(lines(&whole), want);
        assert_eq!(whole.first_line(), Some(3));
        for k in 0..=whole.bytes.len() {
            let mut front = whole.clone();
            let later = front.split_off(k);
            assert_eq!((front.bytes.len(), later.bytes.len()), (k, whole.bytes.len() - k));
            if k < 9 {
                assert_eq!(later.start(), if k < 7 { 10 + k as u64 } else { 23 + k as u64 }, "{k}");
            }
            front.append(later);
            assert_eq!(lines(&front), want, "{k}");
        }
    }
}
