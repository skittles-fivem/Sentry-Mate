//! The last contact of each car's CAN Bridge: when a request with its token was last accepted (a ping, a status
//! question or an upload chunk), per token and per car key, which kind of request it was, and when a log of the key
//! last arrived whole. What pages call "Last contact" and "Last upload": the bridge talks to the server every few
//! seconds while it is online, whatever the server is still working through.
//!
//! ```text
//! <data>/tokens/contacts.sealed   every token's and car key's last contact, each key's newest log arrival and the
//!                                 logs that arrived per hour in the last 7 days (sealed, one small JSON object),
//!                                 written by the server only
//! ```
//!
//! **Recorded** in memory where a request's token is accepted ([`crate::api`]): a mutex held for a map update, no
//! disk on the request path. A car key is recorded once the token is tied to it, and for a token not tied yet, the
//! key its first upload claims, once the claim is granted (never a key it was refused). The maps hold one entry per
//! token that was used and per key a token is tied to: as many as there are tokens.
//!
//! **Saved** at most every [`SAVE_EVERY_MS`] (and only when something changed) by a task of its own that goes
//! through the data folder's write gate like an upload does (a server whose data moved away writes nothing), then
//! writes the file off the async threads, and once more by a clean stop of the server ([`Contacts::save`]). Read back
//! when the tokens are opened, so a restart keeps the last contact (a kill loses up to the last minute's). The upload
//! server and the engine share one [`Contacts`]
//! ([`crate::Tokens::with_contacts`]); another instance over the same folder only reads the file, again whenever it
//! changed.
//!
//! **A clock that was ahead** (a server that starts before its time is set right) leaves times later than now, in the
//! file too. They are never shown (as if not known), and the next contact or log takes their place. They are not
//! dropped when the file is read: the clock may be the wrong one then (behind), and the times right.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};
use vault::Vault;

/// The file's name, in the tokens folder.
pub const FILE: &str = "contacts.sealed";
/// The file is written at most this often.
pub const SAVE_EVERY_MS: u64 = 60_000;
/// Hours of logs arrived per car key kept (7 days, as the connections overview keeps its counters).
pub const ARRIVAL_HOURS: u64 = 168;
const HOUR_MS: u64 = 3_600_000;
/// A time this much later than now is still taken as now (a clock moved by a little).
const AHEAD_MS: u64 = 60_000;

/// Whether `at_ms` is later than now: it was recorded while the server's clock was ahead.
pub fn ahead(at_ms: u64, now_ms: u64) -> bool {
    at_ms > now_ms.saturating_add(AHEAD_MS)
}

/// Which request it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Call {
    Ping,
    Status,
    Upload,
}

impl Call {
    pub fn word(self) -> &'static str {
        match self {
            Call::Ping => "ping",
            Call::Status => "status",
            Call::Upload => "upload",
        }
    }
}

/// A request whose token was accepted: when, and which.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    pub at_ms: u64,
    pub call: Call,
}

/// What the file holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Book {
    /// Token id → its last contact.
    #[serde(default)]
    tokens: HashMap<String, Contact>,
    /// Car key → its last contact.
    #[serde(default)]
    keys: HashMap<String, Contact>,
    /// Car key → when its newest log arrived whole.
    #[serde(default)]
    logs: HashMap<String, u64>,
    /// Car key → the logs that arrived whole per hour (hours since 1970), the last [`ARRIVAL_HOURS`] hours.
    #[serde(default)]
    arrivals: HashMap<String, BTreeMap<u64, u64>>,
}

fn newer(slot: &mut Option<Contact>, c: Contact) -> bool {
    if slot.is_none_or(|o| c.at_ms >= o.at_ms) {
        *slot = Some(c);
        true
    } else {
        false
    }
}

impl Book {
    /// Keeps `c` when it is newer than the one kept, or that one is from a clock that was [`ahead`].
    fn note(map: &mut HashMap<String, Contact>, who: &str, c: Contact, now_ms: u64) {
        match map.get_mut(who) {
            Some(o) if c.at_ms >= o.at_ms || ahead(o.at_ms, now_ms) => *o = c,
            Some(_) => {}
            None => {
                map.insert(who.to_string(), c);
            }
        }
    }
}

/// The file's size and time, to see another process's write.
type Stamp = Option<(u64, SystemTime)>;

fn stamp(file: &Path) -> Stamp {
    std::fs::metadata(file).ok().and_then(|m| Some((m.len(), m.modified().ok()?)))
}

struct Inner {
    book: Book,
    /// Something recorded since the last save.
    dirty: bool,
    /// When the file was last written (or the book opened): the next save is [`SAVE_EVERY_MS`] after.
    saved_ms: u64,
    /// Whether this instance has recorded anything: then its memory is newer than the file, never read again.
    recorded: bool,
    /// The file as last read.
    stamp: Stamp,
}

/// The last contacts (see the module): cheap to record, shared by the upload server and the engine.
pub struct Contacts {
    /// `None`: kept in memory only.
    file: Option<(PathBuf, String, Arc<Vault>)>,
    inner: Mutex<Inner>,
    /// A save task is waiting to run.
    scheduled: AtomicBool,
    /// The file is written at most this often ([`SAVE_EVERY_MS`]).
    every_ms: u64,
}

impl std::fmt::Debug for Contacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Contacts").field("file", &self.file.as_ref().map(|f| &f.0)).finish_non_exhaustive()
    }
}

fn other(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

impl Contacts {
    /// Kept in memory only (nothing saved).
    pub fn memory() -> Contacts {
        Contacts::with(None, Book::default(), None)
    }

    /// The contacts kept in `file` (sealed with `label`), read now: a file that is missing or does not open starts
    /// them empty (it is written again at the next save).
    pub fn open(file: impl Into<PathBuf>, label: impl Into<String>, vault: Arc<Vault>) -> Contacts {
        let (file, label) = (file.into(), label.into());
        let st = stamp(&file);
        let book = read(&vault, &file, &label).unwrap_or_else(|e| {
            tracing::warn!("CAN upload: the last contacts can't be read, starting without them: {e}");
            Book::default()
        });
        Contacts::with(Some((file, label, vault)), book, st)
    }

    fn with(file: Option<(PathBuf, String, Arc<Vault>)>, book: Book, stamp: Stamp) -> Contacts {
        Contacts {
            file,
            inner: Mutex::new(Inner { book, dirty: false, saved_ms: crate::store::now_ms(), recorded: false, stamp }),
            scheduled: AtomicBool::new(false),
            every_ms: SAVE_EVERY_MS,
        }
    }

    /// Saved at most every `ms` instead of [`SAVE_EVERY_MS`] (tests).
    pub fn save_every_ms(mut self, ms: u64) -> Contacts {
        self.every_ms = ms;
        self
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The book, read again first when another process wrote the file since (an instance that records never reads
    /// it again).
    fn read_lock(&self) -> MutexGuard<'_, Inner> {
        let mut g = self.lock();
        if let Some((file, label, vault)) = &self.file
            && !g.recorded
        {
            let st = stamp(file);
            if st != g.stamp {
                if let Ok(book) = read(vault, file, label) {
                    g.book = book;
                }
                g.stamp = st;
            }
        }
        g
    }

    /// A request with this token was accepted now; `key`: the car key it is tied to, if it is.
    pub fn seen(&self, token_id: &str, key: Option<&str>, call: Call) {
        self.seen_at(token_id, key, call, crate::store::now_ms());
    }

    pub fn seen_at(&self, token_id: &str, key: Option<&str>, call: Call, at_ms: u64) {
        let c = Contact { at_ms, call };
        let now = crate::store::now_ms();
        let mut g = self.lock();
        Book::note(&mut g.book.tokens, token_id, c, now);
        if let Some(k) = key {
            Book::note(&mut g.book.keys, k, c, now);
        }
        g.dirty = true;
        g.recorded = true;
    }

    /// A log of `key` arrived whole now.
    pub fn log_arrived(&self, key: &str) {
        self.log_arrived_at(key, crate::store::now_ms());
    }

    pub fn log_arrived_at(&self, key: &str, at_ms: u64) {
        let now = crate::store::now_ms();
        let mut g = self.lock();
        let t = g.book.logs.entry(key.to_string()).or_insert(at_ms);
        if at_ms > *t || ahead(*t, now) {
            *t = at_ms;
        }
        // counted in the hour it arrived, so a day of logs that the server works through later is still a day of
        // hours (those more than [`ARRIVAL_HOURS`] before this one are forgotten: not before the newest, which a clock
        // that was ahead may have put years on)
        let hour = at_ms / HOUR_MS;
        let hours = g.book.arrivals.entry(key.to_string()).or_default();
        *hours.entry(hour).or_default() += 1;
        let first = (hour + 1).saturating_sub(ARRIVAL_HOURS);
        if hours.keys().next().is_some_and(|&h| h < first) {
            *hours = hours.split_off(&first);
        }
        // (hours later than this one are kept: a clock that is behind now would make the right ones look so; as many
        // again at most)
        while hours.len() as u64 > 2 * ARRIVAL_HOURS {
            hours.pop_last();
        }
        g.dirty = true;
        g.recorded = true;
    }

    /// The logs that arrived whole per hour (hours since 1970; only hours with some) of any of `keys` (a car's), from
    /// the hour of `from_ms` on, as far as recorded here (none later than now).
    pub fn arrivals<'a>(&self, keys: impl IntoIterator<Item = &'a str>, from_ms: u64) -> BTreeMap<u64, u64> {
        let now = crate::store::now_ms();
        let g = self.read_lock();
        let mut out = BTreeMap::new();
        for k in keys {
            for (h, n) in g.book.arrivals.get(k).into_iter().flat_map(|m| m.range(from_ms / HOUR_MS..)) {
                if !ahead(h * HOUR_MS, now) {
                    *out.entry(*h).or_default() += n;
                }
            }
        }
        out
    }

    /// The last contact with this token.
    pub fn token(&self, token_id: &str) -> Option<Contact> {
        let now = crate::store::now_ms();
        self.read_lock().book.tokens.get(token_id).copied().filter(|c| !ahead(c.at_ms, now))
    }

    /// The last contact from this car key's bridge.
    pub fn key(&self, key: &str) -> Option<Contact> {
        let now = crate::store::now_ms();
        self.read_lock().book.keys.get(key).copied().filter(|c| !ahead(c.at_ms, now))
    }

    /// The newest last contact of any of `keys` (a car's).
    pub fn newest<'a>(&self, keys: impl IntoIterator<Item = &'a str>) -> Option<Contact> {
        let now = crate::store::now_ms();
        let g = self.read_lock();
        let mut out = None;
        for k in keys {
            if let Some(c) = g.book.keys.get(k).filter(|c| !ahead(c.at_ms, now)) {
                newer(&mut out, *c);
            }
        }
        out
    }

    /// When a log of this key last arrived whole (as far as recorded here).
    pub fn newest_log(&self, key: &str) -> Option<u64> {
        let now = crate::store::now_ms();
        self.read_lock().book.logs.get(key).copied().filter(|t| !ahead(*t, now))
    }

    /// Forgets the last contacts of these tokens and everything of these car keys (their car was removed), and writes
    /// the file now if it held any (blocking: off the async threads).
    pub fn forget(&self, token_ids: &[String], keys: &[String]) -> std::io::Result<()> {
        {
            let mut g = self.read_lock();
            let mut had = false;
            for id in token_ids {
                had |= g.book.tokens.remove(id).is_some();
            }
            for k in keys {
                had |= g.book.keys.remove(k).is_some();
                had |= g.book.logs.remove(k).is_some();
                had |= g.book.arrivals.remove(k).is_some();
            }
            if !had {
                return Ok(());
            }
            g.dirty = true;
            g.recorded = true;
        }
        self.save().map(drop)
    }

    /// Writes the file now when something changed since the last save (blocking: off the async threads). Returns
    /// whether it wrote.
    pub fn save(&self) -> std::io::Result<bool> {
        let Some((file, label, vault)) = &self.file else {
            return Ok(false);
        };
        let book = {
            let mut g = self.lock();
            if !g.dirty {
                return Ok(false);
            }
            g.dirty = false;
            g.saved_ms = crate::store::now_ms();
            g.book.clone()
        };
        let bytes = serde_json::to_vec(&book).map_err(other)?;
        if let Err(e) = vault.write_file(file, label, &bytes) {
            self.lock().dirty = true;
            // (the disk's own error as it is: a full one is told as one)
            return Err(match e {
                vault::Error::Io(e) => e,
                e => other(e),
            });
        }
        self.lock().stamp = stamp(file);
        Ok(true)
    }

    /// Saves what was recorded, at most every [`SAVE_EVERY_MS`] ([`Contacts::save_every_ms`]): a task waits until
    /// the next save is due, goes through `gate` (skipped when it is closed or stays paused) and writes the file off
    /// the async threads. At most one is waiting at a time; nothing happens outside a tokio runtime or for contacts
    /// kept in memory only.
    pub fn save_soon(self: &Arc<Self>, gate: &gate::Gate) {
        if self.file.is_none() || self.scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            self.scheduled.store(false, Ordering::Release);
            return;
        };
        let (me, gate) = (self.clone(), gate.clone());
        rt.spawn(async move {
            let due = me.lock().saved_ms.saturating_add(me.every_ms);
            // (never longer than that: the last save may be from a clock that was ahead)
            let wait = due.saturating_sub(crate::store::now_ms()).min(me.every_ms);
            if wait > 0 {
                tokio::time::sleep(Duration::from_millis(wait)).await;
            }
            // a contact recorded from here on schedules the next save (this one may not take it)
            me.scheduled.store(false, Ordering::Release);
            let Ok(pass) = crate::api::enter_gate(&gate, crate::api::GATE_WAIT).await else {
                return;
            };
            let m2 = me.clone();
            let r = tokio::task::spawn_blocking(move || {
                let _pass = pass;
                m2.save()
            })
            .await;
            match r {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!("CAN upload: the last contacts were not saved: {e}"),
                Err(e) => tracing::warn!("CAN upload: the last contacts were not saved: {e}"),
            }
        });
    }
}

fn read(vault: &Vault, file: &Path, label: &str) -> std::io::Result<Book> {
    match vault.read_file(file, label).map_err(other)? {
        Some(b) => serde_json::from_slice(&b).map_err(other),
        None => Ok(Book::default()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn vault() -> (tempfile::TempDir, Arc<Vault>, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("tokens")).unwrap();
        let (v, _) = Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        (dir, Arc::new(v), data.join("tokens").join(FILE))
    }

    #[test]
    fn the_newest_contact_wins_per_token_and_key() {
        let c = Contacts::memory();
        c.seen_at("t1", None, Call::Ping, 100);
        assert_eq!(c.token("t1"), Some(Contact { at_ms: 100, call: Call::Ping }));
        assert_eq!(c.key("k1"), None, "an untied token says nothing of a key");
        c.seen_at("t1", Some("k1"), Call::Upload, 300);
        c.seen_at("t2", Some("k2"), Call::Status, 200);
        // one that comes in late (an older request answered last) does not go back
        c.seen_at("t1", Some("k1"), Call::Status, 250);
        assert_eq!(c.key("k1"), Some(Contact { at_ms: 300, call: Call::Upload }));
        assert_eq!(c.newest(["k1", "k2", "k3"]), Some(Contact { at_ms: 300, call: Call::Upload }));
        assert_eq!(c.newest(["k2", "k3"]), Some(Contact { at_ms: 200, call: Call::Status }));
        assert_eq!(c.newest(["k3"]), None);
        c.log_arrived_at("k1", 290);
        c.log_arrived_at("k1", 280);
        assert_eq!(c.newest_log("k1"), Some(290));
        assert!(!c.save().unwrap(), "memory only");
    }

    #[test]
    fn logs_are_counted_in_the_hour_they_arrived_for_a_week() {
        let c = Contacts::memory();
        let h = |n: u64| (1_000 + n) * HOUR_MS;
        // a day of logs that came over several hours, two keys of one car, and another car's
        for (key, hour, n) in [("k1", 0, 3), ("k1", 5, 1), ("k2", 5, 2), ("k1", 23, 4), ("k9", 5, 7)] {
            for i in 0..n {
                c.log_arrived_at(key, h(hour) + i * 1_000);
            }
        }
        let got = c.arrivals(["k1", "k2"], 0);
        assert_eq!(got, BTreeMap::from([(1_000, 3), (1_005, 3), (1_023, 4)]));
        assert_eq!(
            c.arrivals(["k1", "k2"], h(5)),
            BTreeMap::from([(1_005, 3), (1_023, 4)]),
            "from the hour of the time"
        );
        assert_eq!(c.arrivals(["k1", "k2"], h(5) + 59 * 60_000), BTreeMap::from([(1_005, 3), (1_023, 4)]));
        assert_eq!(c.arrivals(["nobody"], 0), BTreeMap::new());
        // a log that arrives a week and more after the first drops the hours that are too old
        c.log_arrived_at("k1", h(ARRIVAL_HOURS + 10));
        let got = c.arrivals(["k1"], 0);
        assert_eq!(got, BTreeMap::from([(1_023, 4), (1_000 + ARRIVAL_HOURS + 10, 1)]), "the hours 0 and 5 are gone");
        assert!(got.len() as u64 <= ARRIVAL_HOURS);
    }

    #[test]
    fn times_from_a_clock_that_was_ahead_are_not_shown_and_the_next_ones_take_their_place() {
        const DAY_MS: u64 = 24 * HOUR_MS;
        let now = crate::store::now_ms();
        let (_d, v, file) = vault();
        for (i, wrong) in [now + 3 * HOUR_MS, now + 30 * DAY_MS, now + 3_000 * DAY_MS].into_iter().enumerate() {
            let c = Contacts::open(&file, "tokens/contacts.sealed", v.clone());
            let (tok, key) = (format!("t{i}"), format!("k{i}"));
            c.seen_at(&tok, Some(&key), Call::Upload, wrong);
            c.log_arrived_at(&key, wrong);
            assert!(c.save().unwrap());
            // a file an older server left so: nothing of it is shown, and another key's true contact is
            let c = Contacts::open(&file, "tokens/contacts.sealed", v.clone());
            assert_eq!((c.token(&tok), c.key(&key), c.newest_log(&key)), (None, None, None));
            assert_eq!(c.arrivals([key.as_str()], 0), BTreeMap::new());
            c.seen_at("other", Some("other"), Call::Status, now - HOUR_MS);
            let other = Some(Contact { at_ms: now - HOUR_MS, call: Call::Status });
            assert_eq!(c.newest([key.as_str(), "other"]), other);
            // the clock set right: the next contact and log count, and an older one still does not go back
            c.seen_at(&tok, Some(&key), Call::Ping, now);
            c.log_arrived_at(&key, now);
            c.seen_at(&tok, Some(&key), Call::Status, now - 50);
            c.log_arrived_at(&key, now - 50);
            let ping = Some(Contact { at_ms: now, call: Call::Ping });
            assert_eq!((c.token(&tok), c.key(&key), c.newest([key.as_str()])), (ping, ping, ping));
            assert_eq!(c.newest_log(&key), Some(now));
            assert_eq!(c.arrivals([key.as_str()], 0).values().sum::<u64>(), 2, "each counted in its own hour");
            assert!(c.save().unwrap());
        }
    }

    #[test]
    fn a_clock_behind_keeps_the_right_hours_and_the_hours_stay_bounded() {
        let c = Contacts::memory();
        let now = crate::store::now_ms();
        c.log_arrived_at("k1", now);
        // a server that starts in 1970 until its time is set
        c.log_arrived_at("k1", 5_000);
        assert_eq!(c.arrivals(["k1"], now), BTreeMap::from([(now / HOUR_MS, 1)]));
        c.log_arrived_at("k1", now);
        assert_eq!(c.arrivals(["k1"], 0), BTreeMap::from([(now / HOUR_MS, 2)]), "the hour of 1970 is gone");
        // however many hours a clock that was ahead left (its first log drops the hours long before it)
        for h in (1..=3 * ARRIVAL_HOURS).rev() {
            c.log_arrived_at("k1", now + h * HOUR_MS);
        }
        c.log_arrived_at("k1", now);
        assert!(c.lock().book.arrivals["k1"].len() as u64 <= 2 * ARRIVAL_HOURS);
        let got = c.arrivals(["k1"], 0);
        assert_eq!(got.get(&(now / HOUR_MS)), Some(&1));
        // (the next hour shows too when it begins within [`AHEAD_MS`])
        assert!(got.keys().all(|h| *h <= now / HOUR_MS + 1), "{got:?}");
    }

    #[tokio::test]
    async fn a_last_save_from_a_clock_that_was_ahead_does_not_hold_the_next() {
        let (_d, v, file) = vault();
        let c = Arc::new(Contacts::open(&file, "tokens/contacts.sealed", v).save_every_ms(0));
        c.lock().saved_ms = crate::store::now_ms() + 3 * HOUR_MS;
        c.seen("t1", Some("k1"), Call::Ping);
        c.save_soon(&gate::Gate::memory());
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !file.exists() && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(file.exists());
    }

    #[test]
    fn saved_sealed_and_read_back_and_seen_by_a_reader() {
        let (_d, v, file) = vault();
        let c = Contacts::open(&file, "tokens/contacts.sealed", v.clone());
        assert_eq!(c.key("k1"), None);
        assert!(!c.save().unwrap(), "nothing to save");
        assert!(!file.exists());
        c.seen_at("t1", Some("k1"), Call::Ping, 1_000);
        c.log_arrived_at("k1", 900);
        // another instance over the same file (the engine's, when not given this one) reads what was saved
        let reader = Contacts::open(&file, "tokens/contacts.sealed", v.clone());
        assert_eq!(reader.key("k1"), None, "not saved yet");
        assert!(c.save().unwrap());
        assert!(vault::is_sealed(&std::fs::read(&file).unwrap()));
        assert_eq!(reader.key("k1"), Some(Contact { at_ms: 1_000, call: Call::Ping }), "read again once written");
        // a restart reads them back
        let again = Contacts::open(&file, "tokens/contacts.sealed", v.clone());
        assert_eq!(again.key("k1"), Some(Contact { at_ms: 1_000, call: Call::Ping }));
        assert_eq!(again.token("t1"), Some(Contact { at_ms: 1_000, call: Call::Ping }));
        assert_eq!(again.newest_log("k1"), Some(900));
        // a file that does not open starts them empty
        std::fs::write(&file, b"not sealed").unwrap();
        assert_eq!(Contacts::open(&file, "tokens/contacts.sealed", v).key("k1"), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saved_at_most_once_a_while_through_the_gate() {
        let (_d, v, file) = vault();
        let c = Arc::new(Contacts::open(&file, "tokens/contacts.sealed", v.clone()).save_every_ms(400));
        let gate = gate::Gate::memory();
        c.seen("t1", Some("k1"), Call::Ping);
        c.save_soon(&gate);
        c.save_soon(&gate);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!file.exists(), "not before the wait since the start has passed");
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !file.exists() && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(file.exists());
        let again = Contacts::open(&file, "tokens/contacts.sealed", v.clone());
        assert_eq!(again.key("k1").map(|c| c.call), Some(Call::Ping));
        // a closed gate (a server whose data moved away) writes nothing
        let closed = tempfile::tempdir().unwrap();
        let file2 = closed.path().join(FILE);
        let c2 = Arc::new(Contacts::open(&file2, "tokens/contacts.sealed", v).save_every_ms(0));
        let gate = gate::Gate::memory();
        gate.close(gate::Closed { code: "moved", message: "Moved away.".into(), retry_after_s: 60 });
        c2.seen("t1", Some("k1"), Call::Upload);
        c2.save_soon(&gate);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!file2.exists());
    }
}
