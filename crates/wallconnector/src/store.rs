//! The Wall Connectors on disk, sealed with the vault in `<data>/wall-connector/`:
//!
//! - `connectors.json`: every connector an admin added ([`Connector`]): its name, address, cars and place, and what
//!   it said it is (firmware, part and serial number).
//! - `sessions/<id>.json`: each connector's session log ([`Session`]), [`MAX_SESSIONS`] at most: past them the ones
//!   that never charged go first, then the oldest. The open session is written too (every few minutes and when it
//!   ends), so a restart goes on with it.
//!
//! No secret is in either (the connector has no password); they are sealed because the serial number is the
//! connector's identity and the sessions say when someone was home.

use crate::api::Market;
use crate::session::Session;
use model::{CarId, PlaceId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use vault::Vault;

/// Sessions kept per connector at most (some 27 years of a charge a day; without their curves they are under 1 kB each,
/// so the file stays under 10 MB).
pub const MAX_SESSIONS: usize = 10_000;

/// The newest sessions that keep their curve; older ones keep their totals only (the log stays small).
pub const CURVES_KEPT: usize = 60;

/// Connectors at most.
pub const MAX_CONNECTORS: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("no such Wall Connector")]
    NotFound,
    #[error("the Wall Connector was changed meanwhile; read it again")]
    Stale,
    #[error("there are {MAX_CONNECTORS} Wall Connectors already")]
    TooMany,
    #[error("the file could not be read or written: {0}")]
    Vault(#[from] vault::Error),
    #[error("the file could not be read or written: {0}")]
    Io(#[from] std::io::Error),
    #[error("the file is damaged")]
    Damaged,
}

impl StoreError {
    /// Whether the disk had no room for it.
    pub fn is_full(&self) -> bool {
        matches!(self, StoreError::Vault(vault::Error::Io(e)) | StoreError::Io(e) if vault::disk::is_full(e))
    }

    /// Whether a file is there that can't be read, now or later (not a passing error of the disk).
    pub fn is_damage(&self) -> bool {
        matches!(self, StoreError::Damaged | StoreError::Vault(vault::Error::Damaged | vault::Error::NotSealed))
    }
}

/// A Wall Connector as an admin set it up, and what it said it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Connector {
    /// `wc1`, `wc2`, ...
    pub id: String,
    /// The admin's own name for it.
    pub name: String,
    /// Its IP address or host name on the owner's network.
    pub host: String,
    /// The cars it charges (empty: whichever car charges at its place).
    #[serde(default)]
    pub cars: Vec<CarId>,
    /// The place it is at.
    #[serde(default)]
    pub place: Option<PlaceId>,
    #[serde(default)]
    pub paused: bool,
    pub added_ms: u64,
    /// Bumped by every change an admin makes.
    pub version: u64,
    /// What it said it is (`/api/1/version`). The serial number is its identity: for admins only, never in a plain
    /// export ([`Connector::for_export`]).
    #[serde(default)]
    pub identity: Identity,
    /// The lifetime count of thermal foldbacks when it was first read (or when the counter started again): the ones
    /// after it are those since it was added.
    #[serde(default)]
    pub foldbacks_seen: Option<u64>,
    /// The market its part number said last. A new address forgets the part number until the unit there says it
    /// again, and the sessions already saved were recorded by the unit before: they are read by this meanwhile
    /// ([`Connector::session_market`]).
    #[serde(default)]
    pub known_market: Market,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Identity {
    pub firmware_version: Option<String>,
    pub part_number: Option<String>,
    pub serial_number: Option<String>,
    /// Its count of thermal foldbacks as last read, for the notice (a new address starts it again, as the rest).
    #[serde(default)]
    pub foldbacks: Option<Foldbacks>,
}

/// The lifetime count of thermal foldbacks as last read, and when it last rose here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Foldbacks {
    pub count: u64,
    /// When it was last read higher than before.
    #[serde(default)]
    pub rose_ms: Option<u64>,
    /// By how much it rose, in the days a notice of it stays.
    #[serde(default)]
    pub rose_by: u64,
}

impl Foldbacks {
    /// Whether it rose within `days_ms` of `now_ms` (either way: the clock may have been set back since).
    pub fn rose_within(&self, now_ms: u64, days_ms: u64) -> bool {
        self.rose_ms.is_some_and(|t| now_ms.abs_diff(t) < days_ms)
    }
}

impl Connector {
    /// The lifetime count of thermal foldbacks read as `n` at `now_ms`. The first count read is what was there before
    /// (also the first one read after an update of a server that kept none); one below what was there is a counter
    /// that started again.
    pub(crate) fn count_foldbacks(&mut self, n: u64, now_ms: u64) {
        self.foldbacks_seen = Some(self.foldbacks_seen.map_or(n, |seen| seen.min(n)));
        self.identity.foldbacks = Some(match self.identity.foldbacks {
            Some(f) if n > f.count => {
                let before = if f.rose_within(now_ms, crate::FOLDBACK_NOTICE_MS) { f.rose_by } else { 0 };
                Foldbacks { count: n, rose_ms: Some(now_ms), rose_by: before + (n - f.count) }
            }
            Some(f) if n == f.count => f,
            _ => Foldbacks { count: n, ..Foldbacks::default() },
        });
    }

    /// The connector without its serial number: what a plain export may carry.
    pub fn for_export(&self) -> Connector {
        let mut c = self.clone();
        c.identity.serial_number = None;
        c
    }

    /// What its part number says about the supply it is sold for ([`Market`]); not known until it is read.
    pub fn market(&self) -> Market {
        Market::of_part(self.identity.part_number.as_deref())
    }

    /// The market its saved sessions are read by ([`Session::for_market`]): its part number's while that is read,
    /// else the last one it said ([`Connector::known_market`], when a new address has not answered yet).
    pub fn session_market(&self) -> Market {
        match self.market() {
            Market::Unknown => self.known_market,
            m => m,
        }
    }

    /// Writes down the market now said, or, with none said, the one `before` said, so that a change that forgets
    /// the part number keeps what the sessions were recorded under.
    fn remember_market(&mut self, before: Market) {
        self.known_market = match self.market() {
            Market::Unknown if before != Market::Unknown => before,
            Market::Unknown => self.known_market,
            m => m,
        };
    }

    /// Whether it charges `car` (every car when no car is named).
    pub fn charges(&self, car: CarId) -> bool {
        self.cars.is_empty() || self.cars.contains(&car)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ConnectorsFile {
    #[serde(default)]
    next: u32,
    #[serde(default)]
    items: Vec<Connector>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SessionsFile {
    #[serde(default)]
    sessions: Vec<Session>,
}

const DIR: &str = "wall-connector";

fn id_ok(id: &str) -> bool {
    id.strip_prefix("wc").is_some_and(|n| !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The files of one server.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    vault: Arc<Vault>,
    /// One writer at a time.
    lock: Mutex<()>,
    /// Each connector's sessions without their curves, read once (every charge's detail looks them up).
    summaries: Mutex<HashMap<String, Arc<Vec<Session>>>>,
}

/// Takes the sessions over `most` out of a log: those that never charged first, then the charged ones, the oldest of
/// each first; never the session `keep` (the one being written) nor one that goes on. How many charged ones went.
fn trim(sessions: &mut Vec<Session>, most: usize, keep: u64) -> usize {
    let mut charged_gone = 0;
    for charged in [false, true] {
        let mut over = sessions.len().saturating_sub(most);
        sessions.retain(|s| {
            let its = s.charged || s.energy_wh.is_some_and(|wh| wh > 0.0);
            let goes = over > 0 && its == charged && s.id != keep && !s.is_open();
            if goes {
                over -= 1;
                charged_gone += usize::from(charged);
            }
            !goes
        });
    }
    charged_gone
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Store {
    pub fn new(data: &Path, vault: Arc<Vault>) -> Store {
        Store {
            inner: Arc::new(Inner {
                dir: data.join(DIR),
                vault,
                lock: Mutex::new(()),
                summaries: Mutex::new(HashMap::new()),
            }),
        }
    }

    fn connectors_path(&self) -> (PathBuf, String) {
        (self.inner.dir.join("connectors.json"), format!("{DIR}/connectors.json"))
    }

    fn sessions_path(&self, id: &str) -> (PathBuf, String) {
        (self.inner.dir.join("sessions").join(format!("{id}.json")), format!("{DIR}/sessions/{id}.json"))
    }

    /// Whether any connector was ever added (no file: nothing starts).
    pub fn exists(&self) -> bool {
        self.connectors_path().0.exists()
    }

    fn read<T: for<'de> Deserialize<'de> + Default>(&self, path: &Path, label: &str) -> Result<T, StoreError> {
        match self.inner.vault.read_file(path, label)? {
            None => Ok(T::default()),
            Some(b) => serde_json::from_slice(&b).map_err(|_| StoreError::Damaged),
        }
    }

    fn write<T: Serialize>(&self, path: &Path, label: &str, v: &T) -> Result<(), StoreError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec(v).map_err(|_| StoreError::Damaged)?;
        self.inner.vault.write_file(path, label, &bytes)?;
        Ok(())
    }

    fn file(&self) -> Result<ConnectorsFile, StoreError> {
        let (p, l) = self.connectors_path();
        self.read(&p, &l)
    }

    fn save(&self, f: &ConnectorsFile) -> Result<(), StoreError> {
        let (p, l) = self.connectors_path();
        self.write(&p, &l, f)
    }

    /// Every connector, oldest first.
    pub fn list(&self) -> Result<Vec<Connector>, StoreError> {
        Ok(self.file()?.items)
    }

    pub fn get(&self, id: &str) -> Result<Connector, StoreError> {
        self.list()?.into_iter().find(|c| c.id == id).ok_or(StoreError::NotFound)
    }

    /// Adds `c` under a new id (the id, version and added time given are replaced).
    pub fn add(&self, mut c: Connector, now_ms: u64) -> Result<Connector, StoreError> {
        let _g = lock(&self.inner.lock);
        let mut f = self.file()?;
        if f.items.len() >= MAX_CONNECTORS {
            return Err(StoreError::TooMany);
        }
        let n = f.next.max(f.items.iter().filter_map(|c| c.id[2..].parse::<u32>().ok()).max().unwrap_or(0)) + 1;
        f.next = n;
        c.id = format!("wc{n}");
        c.version = 1;
        c.added_ms = now_ms;
        f.items.push(c.clone());
        self.save(&f)?;
        Ok(c)
    }

    /// Changes connector `id` with `change` if its version is `version` (an admin's change: the version goes up).
    pub fn change(
        &self,
        id: &str,
        version: u64,
        change: impl FnOnce(&mut Connector),
    ) -> Result<(Connector, Connector), StoreError> {
        let _g = lock(&self.inner.lock);
        let mut f = self.file()?;
        let c = f.items.iter_mut().find(|c| c.id == id).ok_or(StoreError::NotFound)?;
        if c.version != version {
            return Err(StoreError::Stale);
        }
        let before = c.clone();
        change(c);
        c.remember_market(before.market());
        c.version += 1;
        let after = c.clone();
        self.save(&f)?;
        if after.session_market() != before.session_market() {
            lock(&self.inner.summaries).remove(id);
        }
        Ok((before, after))
    }

    /// Writes what the connector said it is (not an admin's change: the version stays).
    pub fn note(&self, id: &str, note: impl FnOnce(&mut Connector)) -> Result<(), StoreError> {
        let _g = lock(&self.inner.lock);
        let mut f = self.file()?;
        let Some(c) = f.items.iter_mut().find(|c| c.id == id) else { return Err(StoreError::NotFound) };
        let before = c.clone();
        note(c);
        c.remember_market(before.market());
        let market_changed = c.session_market() != before.session_market();
        let saved = if *c != before { self.save(&f) } else { Ok(()) };
        // (a new part number reads the saved sessions another way: they are read again)
        if market_changed {
            lock(&self.inner.summaries).remove(id);
        }
        saved
    }

    /// Removes connector `id` (at `version`) and its session log.
    pub fn remove(&self, id: &str, version: u64) -> Result<Connector, StoreError> {
        let _g = lock(&self.inner.lock);
        let mut f = self.file()?;
        let i = f.items.iter().position(|c| c.id == id).ok_or(StoreError::NotFound)?;
        if f.items[i].version != version {
            return Err(StoreError::Stale);
        }
        let c = f.items.remove(i);
        self.save(&f)?;
        if id_ok(id) {
            let _ = std::fs::remove_file(self.sessions_path(id).0);
        }
        lock(&self.inner.summaries).remove(id);
        Ok(c)
    }

    /// Connector `id`'s sessions, oldest first, as they are read for its part number ([`Session::for_market`]): for
    /// views and reports, never to be written back (the poller reads [`Store::sessions_saved`]).
    pub fn sessions(&self, id: &str) -> Result<Vec<Session>, StoreError> {
        let market = self.market_of(id);
        Ok(self.sessions_saved(id)?.into_iter().map(|s| s.for_market(market)).collect())
    }

    /// Connector `id`'s sessions, oldest first, as saved (but for temperatures that are no
    /// reading, [`Session::mend_temps`]). What the poller goes on from and writes again
    /// (an open session after a restart, the curve on a stop), so that reading them for a part number never
    /// rewrites what was saved.
    pub(crate) fn sessions_saved(&self, id: &str) -> Result<Vec<Session>, StoreError> {
        if !id_ok(id) {
            return Err(StoreError::NotFound);
        }
        let (p, l) = self.sessions_path(id);
        Ok(self.sessions_read(&p, &l)?.0.sessions)
    }

    /// A connector's log, its temperatures that are no reading taken out ([`Session::mend_temps`]): every read of the
    /// file goes through here, so none is ever shown, and whatever is written next leaves them out. And whether
    /// any was.
    fn sessions_read(&self, path: &Path, label: &str) -> Result<(SessionsFile, bool), StoreError> {
        let mut f: SessionsFile = self.read(path, label)?;
        let mut mended = false;
        for s in &mut f.sessions {
            mended |= s.mend_temps();
        }
        Ok((f, mended))
    }

    /// Writes connector `id`'s log again without the temperatures a version before kept that are no reading, when it
    /// has any. Nothing is written otherwise. Whether it was.
    pub fn mend(&self, id: &str) -> Result<bool, StoreError> {
        if !id_ok(id) {
            return Err(StoreError::NotFound);
        }
        let _g = lock(&self.inner.lock);
        let (p, l) = self.sessions_path(id);
        let (f, mended) = self.sessions_read(&p, &l)?;
        if mended {
            self.write(&p, &l, &f)?;
        }
        Ok(mended)
    }

    /// What connector `id`'s part number says about its supply (not known for one that is not there).
    fn market_of(&self, id: &str) -> Market {
        self.file()
            .ok()
            .and_then(|f| f.items.into_iter().find(|c| c.id == id))
            .map(|c| c.session_market())
            .unwrap_or_default()
    }

    /// `sessions` of connector `id` without their curves, read as [`Store::sessions`] reads them.
    fn summaries_of(&self, id: &str, sessions: &[Session]) -> Arc<Vec<Session>> {
        let market = self.market_of(id);
        Arc::new(sessions.iter().map(|s| s.summary_for_market(market)).collect())
    }

    /// Says which car session `session` of connector `id` charged (`None`: not said; worked out again). The car
    /// before.
    pub fn assign(&self, id: &str, session: u64, car: Option<CarId>) -> Result<Option<CarId>, StoreError> {
        let said = car.map_or(crate::Said::NotSaid, crate::Said::Car);
        self.say(id, session, said).map(|(car, _)| car)
    }

    /// Says what session `session` of connector `id` charged: a car, none of the cars here (a guest's), or nothing
    /// said (worked out again). The car and whether an admin had said it, before.
    pub fn say(&self, id: &str, session: u64, said: crate::Said) -> Result<(Option<CarId>, bool), StoreError> {
        if !id_ok(id) {
            return Err(StoreError::NotFound);
        }
        // read, changed and written under the lock, so a poller's write in between (an end, its totals, its
        // curve) is never rolled back: only the car and `assigned` change
        let _g = lock(&self.inner.lock);
        if !self.file()?.items.iter().any(|c| c.id == id) {
            return Err(StoreError::NotFound);
        }
        let (p, l) = self.sessions_path(id);
        let mut f = self.sessions_read(&p, &l)?.0;
        let x = f.sessions.iter_mut().find(|x| x.id == session).ok_or(StoreError::NotFound)?;
        // (the car said or kept before: taking a kept car back is a change too)
        let before = (x.car, x.assigned);
        (x.car, x.assigned) = match said {
            crate::Said::Car(car) => (Some(car), true),
            crate::Said::NoneOfOurs => (None, true),
            crate::Said::NotSaid => (None, false),
        };
        // (a word, or a car worked out again, leaves no car found before it)
        (x.auto_car, x.auto_charged) = (None, false);
        self.write(&p, &l, &f)?;
        lock(&self.inner.summaries).insert(id.to_string(), self.summaries_of(id, &f.sessions));
        Ok(before)
    }

    /// Keeps the car session `session` of connector `id` was found to charge (`assigned` stays false: not an admin's
    /// word), unless an admin said a car or a car was kept already. Whether it was kept.
    pub fn remember(&self, id: &str, session: u64, car: CarId) -> Result<bool, StoreError> {
        if !id_ok(id) {
            return Err(StoreError::NotFound);
        }
        let _g = lock(&self.inner.lock);
        if !self.file()?.items.iter().any(|c| c.id == id) {
            return Err(StoreError::NotFound);
        }
        let (p, l) = self.sessions_path(id);
        let mut f = self.sessions_read(&p, &l)?.0;
        let x = f.sessions.iter_mut().find(|x| x.id == session).ok_or(StoreError::NotFound)?;
        if x.assigned || x.car.is_some() {
            return Ok(false);
        }
        x.car = Some(car);
        (x.auto_car, x.auto_charged) = (None, false);
        self.write(&p, &l, &f)?;
        lock(&self.inner.summaries).insert(id.to_string(), self.summaries_of(id, &f.sessions));
        Ok(true)
    }

    /// Writes down the car found for session `session` of connector `id` while it goes on ([`Session::auto_car`]), so
    /// that a restart does not lose it, with whether it was found with a charge of its own ([`Session::auto_charged`]).
    /// The car noted already stays noted, and is marked as found with a charge once it is (never the other way). Not for
    /// a session an admin said a car for or one a car was kept for. Whether anything was written.
    pub fn note_auto(&self, id: &str, session: u64, car: CarId, charged: bool) -> Result<bool, StoreError> {
        if !id_ok(id) {
            return Err(StoreError::NotFound);
        }
        let _g = lock(&self.inner.lock);
        if !self.file()?.items.iter().any(|c| c.id == id) {
            return Err(StoreError::NotFound);
        }
        let (p, l) = self.sessions_path(id);
        let mut f = self.sessions_read(&p, &l)?.0;
        let x = f.sessions.iter_mut().find(|x| x.id == session).ok_or(StoreError::NotFound)?;
        if x.assigned || x.car.is_some() {
            return Ok(false);
        }
        let charged = charged || (x.auto_car == Some(car) && x.auto_charged);
        if x.auto_car == Some(car) && x.auto_charged == charged {
            return Ok(false);
        }
        (x.auto_car, x.auto_charged) = (Some(car), charged);
        self.write(&p, &l, &f)?;
        lock(&self.inner.summaries).insert(id.to_string(), self.summaries_of(id, &f.sessions));
        Ok(true)
    }

    /// Takes a removed car out: out of every connector's cars, and its sessions become none of ours (their energy
    /// stays). A connector that named only this car is paused as well: with no car named it would charge every car
    /// here, and so would its sessions no car was said for, which become none of ours too. Safe to do again.
    /// Whether anything was written.
    pub fn forget_car(&self, car: CarId) -> Result<bool, StoreError> {
        let _g = lock(&self.inner.lock);
        if !self.exists() {
            return Ok(false);
        }
        let mut f = self.file()?;
        let (mut wrote, mut damaged) = (false, None);
        // the sessions first: until they are done the list still says which connector was this car's alone
        for c in &f.items {
            if !id_ok(&c.id) {
                continue;
            }
            let alone = !c.cars.is_empty() && c.cars.iter().all(|x| *x == car);
            let (p, l) = self.sessions_path(&c.id);
            let mut s = match self.sessions_read(&p, &l) {
                Ok((s, _)) => s,
                // (what can be read first)
                Err(e) if e.is_damage() => {
                    damaged = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            };
            let mut changed = false;
            for x in &mut s.sessions {
                let its = match (x.car, x.auto_car) {
                    (Some(c), _) | (None, Some(c)) => c == car,
                    (None, None) => alone && !x.assigned,
                };
                if its {
                    (x.car, x.assigned, x.auto_car, x.auto_charged) = (None, true, None, false);
                    changed = true;
                } else if x.auto_car == Some(car) {
                    // (kept as another car's since)
                    (x.auto_car, x.auto_charged) = (None, false);
                    changed = true;
                }
            }
            if changed {
                self.write(&p, &l, &s)?;
                wrote = true;
            }
        }
        let mut changed = false;
        for c in f.items.iter_mut().filter(|c| c.cars.contains(&car)) {
            c.cars.retain(|x| *x != car);
            c.paused |= c.cars.is_empty();
            c.version += 1;
            changed = true;
        }
        if changed {
            self.save(&f)?;
        }
        lock(&self.inner.summaries).clear();
        damaged.map_or(Ok(wrote || changed), Err)
    }

    /// Connector `id`'s sessions without their curves, oldest first (kept in memory once read).
    pub fn summaries(&self, id: &str) -> Result<Arc<Vec<Session>>, StoreError> {
        if let Some(s) = lock(&self.inner.summaries).get(id) {
            return Ok(s.clone());
        }
        // read and kept under the store's lock, as `note` and `change` put the cache right under it: a list read for
        // a part number that was not said yet is never kept after the part number was
        let _g = lock(&self.inner.lock);
        if let Some(s) = lock(&self.inner.summaries).get(id) {
            return Ok(s.clone());
        }
        let all: Arc<Vec<Session>> = Arc::new(self.sessions(id)?.iter().map(Session::summary).collect());
        lock(&self.inner.summaries).insert(id.to_string(), all.clone());
        Ok(all)
    }

    /// Writes `s` into its connector's log (in place of a session with the same id), [`MAX_SESSIONS`] kept at most
    /// (those that never charged go first), the curves of the newest [`CURVES_KEPT`] only. Nothing for a connector that
    /// was removed meanwhile.
    pub fn put_session(&self, s: &Session) -> Result<(), StoreError> {
        if !id_ok(&s.connector) {
            return Err(StoreError::NotFound);
        }
        let _g = lock(&self.inner.lock);
        if !self.file()?.items.iter().any(|c| c.id == s.connector) {
            return Err(StoreError::NotFound);
        }
        let mut s = s.clone();
        s.mend_temps();
        let (p, l) = self.sessions_path(&s.connector);
        let mut f = self.sessions_read(&p, &l)?.0;
        match f.sessions.iter_mut().find(|x| x.id == s.id) {
            Some(x) => {
                // an admin's word on the car stays (the poller's copy of an open session does not carry it), and so
                // does the car found while it went on
                let (car, assigned) = if s.assigned { (s.car, true) } else { (x.car, x.assigned) };
                let (auto_car, auto_charged) =
                    if s.auto_car.is_some() { (s.auto_car, s.auto_charged) } else { (x.auto_car, x.auto_charged) };
                *x = s.clone();
                x.car = car;
                x.assigned = assigned;
                (x.auto_car, x.auto_charged) = (auto_car, auto_charged);
            }
            None => {
                f.sessions.push(s.clone());
                f.sessions.sort_by_key(|x| x.start_ms);
            }
        }
        // a session left open by a stop that never came back (another one started after it) is closed at its last
        // reading
        let newest = f.sessions.last().map(|x| x.id);
        for x in f.sessions.iter_mut().filter(|x| x.is_open() && Some(x.id) != newest) {
            let at = x.last_ms;
            x.end(at);
        }
        let gone = trim(&mut f.sessions, MAX_SESSIONS, s.id);
        if gone > 0 {
            tracing::warn!(connector = %s.connector, gone, "the wall connector's log is full: its oldest charges went");
        }
        let old = f.sessions.len().saturating_sub(CURVES_KEPT);
        for x in &mut f.sessions[..old] {
            x.points = Vec::new();
        }
        self.write(&p, &l, &f)?;
        let summaries = self.summaries_of(&s.connector, &f.sessions);
        lock(&self.inner.summaries).insert(s.connector.clone(), summaries);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Point;

    fn store() -> (tempfile::TempDir, Store) {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &t.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        (t, Store::new(&data, Arc::new(v)))
    }

    fn connector() -> Connector {
        Connector {
            id: String::new(),
            name: "Garage".into(),
            host: "127.0.0.1".into(),
            cars: Vec::new(),
            place: None,
            paused: false,
            added_ms: 0,
            version: 0,
            identity: Identity::default(),
            foldbacks_seen: None,
            known_market: Market::Unknown,
        }
    }

    #[test]
    fn a_thermal_foldback_is_told_for_some_days() {
        const DAY: u64 = 86_400_000;
        let told = |c: &Connector, now: u64| {
            c.identity.foldbacks.filter(|f| f.rose_within(now, crate::FOLDBACK_NOTICE_MS)).map(|f| f.rose_by)
        };
        let mut c = connector();
        // saved by an older server, which kept the count it was added with and told of every one since for good: what
        // is there at the update is taken as seen
        c.foldbacks_seen = Some(2);
        let mut c: Connector = serde_json::from_value(serde_json::to_value(&c).unwrap()).unwrap();
        c.count_foldbacks(5, 100 * DAY);
        assert_eq!((told(&c, 100 * DAY), c.foldbacks_seen), (None, Some(2)));
        // two more, then another one three days on: told together, until a week after the last
        c.count_foldbacks(7, 101 * DAY);
        assert_eq!(told(&c, 101 * DAY), Some(2));
        c.count_foldbacks(8, 104 * DAY);
        c.count_foldbacks(8, 105 * DAY);
        assert_eq!(told(&c, 110 * DAY), Some(3));
        assert_eq!(told(&c, 112 * DAY), None);
        // the counter started again: counted from there
        c.count_foldbacks(1, 113 * DAY);
        assert_eq!((told(&c, 113 * DAY), c.foldbacks_seen), (None, Some(1)));
        c.count_foldbacks(2, 114 * DAY);
        assert_eq!(told(&c, 114 * DAY), Some(1));
    }

    /// A session as a version before kept it.
    fn kept(id: &str, start: u64, handle_max: f64, pcba_max: f64, curve: &[f64]) -> Session {
        let mut s = Session::start(id, start);
        (s.handle_temp_max_c, s.pcba_temp_max_c) = (Some(handle_max), Some(pcba_max));
        s.energy_wh = Some(4_000.0);
        s.points = (0u64..)
            .zip(curve)
            .map(|(i, c)| Point { t_ms: start + i * 5_000, handle_temp_c: Some(*c), ..Point::default() })
            .collect();
        s.end(start + 60_000);
        s
    }

    #[test]
    fn what_a_version_before_kept_is_mended_once_and_only_where_it_is_wrong() {
        let (_t, st) = store();
        let id = st.add(connector(), 1).unwrap().id;
        assert!(!st.mend(&id).unwrap(), "no log: nothing to mend");
        let (path, label) = st.sessions_path(&id);
        assert!(!path.exists(), "and nothing written");
        let sessions = vec![
            kept(&id, 1_000, 255.0, 255.0, &[]),
            kept(&id, 100_000, 255.0, 41.5, &[28.0, 255.0, 33.5, 31.0]),
            kept(&id, 200_000, 34.0, 44.0, &[30.0, 34.0]),
        ];
        // (as the file was on the disk before the update)
        st.write(&path, &label, &SessionsFile { sessions: sessions.clone() }).unwrap();
        let maxima = |s: &[Session]| -> Vec<(Option<f64>, Option<f64>)> {
            s.iter().map(|s| (s.handle_temp_max_c, s.pcba_temp_max_c)).collect()
        };
        let right = [(None, None), (Some(33.5), Some(41.5)), (Some(34.0), Some(44.0))];
        // every read gives them right, before anything is written
        assert_eq!(maxima(&st.sessions(&id).unwrap()), right);
        assert_eq!(maxima(&st.summaries(&id).unwrap()), right);
        assert!(st.mend(&id).unwrap());
        let on_disk: SessionsFile = st.read(&path, &label).unwrap();
        assert_eq!(maxima(&on_disk.sessions), right);
        let curve: Vec<_> = on_disk.sessions[1].points.iter().map(|p| p.handle_temp_c).collect();
        assert_eq!(curve, [Some(28.0), None, Some(33.5), Some(31.0)]);
        // nothing else of a session changes, and a right one not at all
        assert_eq!(on_disk.sessions[1].energy_wh, Some(4_000.0));
        assert_eq!(on_disk.sessions[2], sessions[2]);
        // the next start finds nothing to do
        let bytes = std::fs::read(&path).unwrap();
        assert!(!st.mend(&id).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    /// A full log loses the sessions that never charged before any that did, and never the one being written.
    #[test]
    fn a_full_log_keeps_the_sessions_that_charged() {
        // the sessions 1 to 8, the even ones never charged; the last one goes on
        let log = || -> Vec<Session> {
            (1..=8u64)
                .map(|i| {
                    let mut s = Session::start("wc1", i * 1_000);
                    s.charged = i % 2 == 1;
                    if i < 8 {
                        s.end(i * 1_000 + 500);
                    }
                    s
                })
                .collect()
        };
        let left = |most: usize, keep: u64| {
            let mut l = log();
            let gone = trim(&mut l, most, keep * 1_000);
            (l.iter().map(|s| s.id / 1_000).collect::<Vec<u64>>(), gone)
        };
        assert_eq!(left(8, 8), (vec![1, 2, 3, 4, 5, 6, 7, 8], 0));
        assert_eq!(left(6, 8), (vec![1, 3, 5, 6, 7, 8], 0), "the oldest that never charged");
        assert_eq!(left(4, 8), (vec![3, 5, 7, 8], 1), "then the oldest charge, not the session that goes on");
        assert_eq!(left(6, 2), (vec![1, 2, 3, 5, 7, 8], 0), "not the one being written");
        // a session with energy counted charged, whatever an older server noted
        let mut l = log();
        l[1].energy_wh = Some(4_000.0);
        assert_eq!(trim(&mut l, 7, 8_000), 0);
        assert_eq!(l.iter().map(|s| s.id / 1_000).collect::<Vec<u64>>(), [1, 2, 3, 5, 6, 7, 8]);
    }

    #[test]
    fn a_removed_car_leaves_its_sessions_to_no_other_car() {
        let (_t, st) = store();
        assert!(!st.forget_car(1).unwrap());
        assert!(!st.connectors_path().0.exists(), "nothing added: nothing written");
        let named = |cars: Vec<CarId>| Connector { cars, ..connector() };
        let alone = st.add(named(vec![1]), 1).unwrap().id;
        let both = st.add(named(vec![1, 10]), 1).unwrap().id;
        let every = st.add(named(vec![]), 1).unwrap().id;
        let of = |id: &str, start: u64, car: Option<CarId>, auto: Option<CarId>| {
            let mut s = kept(id, start, 30.0, 40.0, &[]);
            (s.car, s.auto_car, s.auto_charged) = (car, auto, auto.is_some());
            s
        };
        for id in [&alone, &both, &every] {
            let sessions = vec![
                of(id, 1_000, Some(1), None),
                of(id, 100_000, None, Some(1)),
                of(id, 200_000, Some(10), None),
                of(id, 300_000, None, None),
                of(id, 400_000, None, Some(10)),
                of(id, 500_000, Some(10), Some(1)),
            ];
            let (path, label) = st.sessions_path(id);
            st.write(&path, &label, &SessionsFile { sessions }).unwrap();
        }
        assert_eq!(st.summaries(&both).unwrap()[0].car, Some(1));
        assert!(st.forget_car(1).unwrap());
        let said = |id: &str| -> Vec<(Option<CarId>, bool, Option<CarId>)> {
            st.summaries(id).unwrap().iter().map(|s| (s.car, s.assigned, s.auto_car)).collect()
        };
        let gone: (Option<CarId>, bool, Option<CarId>) = (None, true, None);
        let other = (Some(10), false, None);
        let (none, found) = ((None, false, None), (None, false, Some(10)));
        // (no car was said for the fourth: the first connector was this car's alone)
        assert_eq!(said(&alone), [gone, gone, other, gone, found, other]);
        assert_eq!(said(&both), [gone, gone, other, none, found, other]);
        assert_eq!(said(&every), [gone, gone, other, none, found, other]);
        assert_eq!(st.sessions(&alone).unwrap()[0].energy_wh, Some(4_000.0), "the energy stays");
        let c = |id: &str| st.get(id).unwrap();
        assert_eq!((c(&alone).cars, c(&alone).paused), (vec![], true), "never every car");
        assert_eq!((c(&both).cars, c(&both).paused), (vec![10], false));
        assert_eq!((c(&every).paused, c(&every).version), (false, 1));
        assert!(!st.forget_car(1).unwrap(), "done before");
    }
}
