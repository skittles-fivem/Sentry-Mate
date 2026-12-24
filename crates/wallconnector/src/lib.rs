//! A Tesla Wall Connector (Gen 3) on the owner's own network as a read-only input: the charger's side of a charge
//! (the energy from the wall, its current, voltage and phases, its temperatures), read from its local HTTP API.
//!
//! Off until an admin adds a connector: with no connectors file, [`Service::start`] starts no task. Each connector
//! is read by its own task ([`poller`]), only with the four `GET`s of [`api::Read`] (never a `POST`, nothing that
//! changes the connector), over plain HTTP to the address the admin named, which must be on the local network
//! ([`http`]). No password or token exists or is sent.
//!
//! What is kept ([`store`]): the connectors as set up, and each one's session log ([`session`]), sealed with the
//! vault. In memory: each connector's status and a ring of its recent reads ([`poller::RING`]), for the
//! integration's incoming-data view ([`Service::readings`]).
//!
//! What it is used for: a session the web side attributes to a car's charge at the connector's place gives that
//! charge its energy from the wall ([`WallEnergy::of`], [`overlaps`]), and the car's "Charging now" card the live amps, volts and phases
//! ([`Service::live_for`]). Its readings are labelled [`model::Origin::WallConnector`] ("Data from the Wall
//! Connector").

pub mod api;
pub mod http;
pub mod poller;
pub mod session;
pub mod store;
pub mod temps;

pub use api::{Lifetime, Market, Read, Version, Vitals, Wifi};
pub use http::{Http, HttpError, Timeouts};
pub use poller::{ErrorInfo, Pace, ReadError, Reading, State, Status, now_ms};
pub use session::{EnergySource, Said, Session};
pub use store::{Connector, Foldbacks, Identity, Store, StoreError};

use model::{CarId, PlaceId};
use poller::{Poller, Shared, lock};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use vault::Vault;

/// A handle temperature above this is a notice (°C). The handle runs warm while charging; this is well above that.
pub const HANDLE_HOT_C: f64 = 60.0;

/// Vitals older than this are not shown as live (ms).
pub const LIVE_MS: u64 = 120_000;

/// Vitals older than this no longer say that an alert is on or the handle hot (ms): the connector has not answered
/// since, which is a notice of its own from then on.
pub const ALERT_MS: u64 = 600_000;

/// A notice of new thermal foldbacks stays this long after the last one was seen (ms).
pub const FOLDBACK_NOTICE_MS: u64 = 7 * 86_400_000;

/// A charge and a session must overlap this long to be the same (ms).
pub const MIN_OVERLAP_MS: u64 = 60_000;

/// A charging efficiency outside this is not given (the two energies cannot be the same charge's).
pub const EFFICIENCY_RANGE: (f64, f64) = (0.5, 1.02);

/// The longest name taken.
pub const MAX_NAME: usize = 64;

/// A pull within this of the last one gets that one's outcome again, nothing read (ms).
pub const MIN_PULL_GAP_MS: u64 = 15_000;

/// What an admin's "Pull now" of a connector answers ([`Service::pull`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pulled {
    /// `read`, `failed`, or `busy` (still under way when the wait ended: ask again to join it).
    pub state: &'static str,
    pub at_ms: u64,
    /// When the vitals were read (`read`).
    pub data_ms: Option<u64>,
    pub code: Option<String>,
    pub message: Option<String>,
    /// The outcome of a pull less than [`MIN_PULL_GAP_MS`] ago, given again (nothing was read).
    pub repeated: bool,
    /// Still under way (`busy`).
    pub pending: bool,
}

impl Pulled {
    fn new(state: &'static str, at_ms: u64) -> Pulled {
        Pulled { state, at_ms, data_ms: None, code: None, message: None, repeated: false, pending: false }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("no such Wall Connector")]
    NotFound,
    #[error("the Wall Connector was changed meanwhile; read it again")]
    Stale,
    #[error("not an IP address or host name")]
    BadHost,
    #[error("that address is already added")]
    HostTaken,
    #[error("there are {} Wall Connectors already", store::MAX_CONNECTORS)]
    TooMany,
    /// A pull of a connector that is paused, or while the service does not read.
    #[error("this Wall Connector is not read now")]
    NotReading,
    #[error("{0}")]
    Store(StoreError),
}

impl ServiceError {
    pub fn code(&self) -> &'static str {
        match self {
            ServiceError::NotFound => "no_such_wall_connector",
            ServiceError::Stale => "stale",
            ServiceError::BadHost => "invalid_host",
            ServiceError::HostTaken => "host_taken",
            ServiceError::TooMany => "too_many",
            ServiceError::NotReading => "not_reading",
            ServiceError::Store(_) => "storage",
        }
    }
}

impl From<StoreError> for ServiceError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::NotFound => ServiceError::NotFound,
            StoreError::Stale => ServiceError::Stale,
            StoreError::TooMany => ServiceError::TooMany,
            e => ServiceError::Store(e),
        }
    }
}

/// How the service connects and how often it reads.
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub http: Http,
    pub pace: Pace,
}

/// A connector as an admin adds it.
#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub name: String,
    pub host: String,
    pub cars: Vec<CarId>,
    pub place: Option<PlaceId>,
}

/// Changes to a connector; `None` leaves that as it is.
#[derive(Debug, Clone, Default)]
pub struct Change {
    pub name: Option<String>,
    pub host: Option<String>,
    pub cars: Option<Vec<CarId>>,
    /// `Some(None)`: no place.
    pub place: Option<Option<PlaceId>>,
    pub paused: Option<bool>,
}

/// What the connector shows now, for the car charging at it ("Charging now").
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Live {
    pub connector: String,
    pub name: String,
    pub at_ms: u64,
    pub contactor_closed: bool,
    pub vehicle_connected: bool,
    pub current_a: Option<f64>,
    pub voltage_v: Option<f64>,
    pub phases: Option<u8>,
    pub power_kw: Option<f64>,
    /// The session's energy from the wall so far, kWh.
    pub session_energy_kwh: Option<f64>,
    pub session_start_ms: Option<u64>,
    pub handle_temp_c: Option<f64>,
    /// "Data from the Wall Connector".
    pub source: String,
}

/// A charge's energy from the wall: the sessions of one connector that overlap it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WallEnergy {
    pub connector: String,
    pub name: String,
    /// The sessions' ids.
    pub sessions: Vec<u64>,
    pub energy_kwh: f64,
    pub energy_source: EnergySource,
    pub current_peak_a: Option<f64>,
    pub current_avg_a: Option<f64>,
    pub voltage_avg_v: Option<f64>,
    pub phases: Option<u8>,
    pub handle_temp_max_c: Option<f64>,
    pub pcba_temp_max_c: Option<f64>,
    /// Whether a session is still going on.
    pub in_progress: bool,
    pub source: String,
}

impl WallEnergy {
    /// The charging efficiency: `pack_kwh` (into the pack) over the energy from the wall, when it is a sensible one
    /// ([`EFFICIENCY_RANGE`]).
    pub fn efficiency(&self, pack_kwh: Option<f64>) -> Option<f64> {
        let p = pack_kwh?;
        if self.energy_kwh <= 0.0 || p <= 0.0 {
            return None;
        }
        let e = p / self.energy_kwh;
        (EFFICIENCY_RANGE.0..=EFFICIENCY_RANGE.1).contains(&e).then_some(e)
    }
}

/// Something about a connector an admin should know.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Problem {
    pub connector: String,
    pub name: String,
    pub kind: ProblemKind,
    pub since_ms: Option<u64>,
    /// The alert's text, the temperature, the count, or the error code.
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// It cannot be read (unreachable, an error).
    Unreachable,
    /// It has no API (Gen 2, or another device).
    NoApi,
    /// It reports an alert now.
    Alert,
    /// It reported a thermal foldback (charging slowed for heat) in the last days ([`FOLDBACK_NOTICE_MS`]).
    ThermalFoldback,
    /// Its handle is above [`HANDLE_HOT_C`].
    HandleHot,
}

struct Task {
    shared: Arc<Shared>,
    join: Option<tokio::task::JoinHandle<()>>,
}

impl Task {
    fn new() -> Task {
        Task { shared: Arc::new(Shared::new()), join: None }
    }
}

struct Inner {
    store: Store,
    opts: Options,
    tasks: Mutex<HashMap<String, Task>>,
    started: std::sync::atomic::AtomicBool,
    /// Reads the connectors again after a start that could not ([`Service::start_later`]).
    starting: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// The Wall Connector input of one server.
#[derive(Clone)]
pub struct Service {
    inner: Arc<Inner>,
}

fn clean_name(name: &str) -> String {
    let n: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    if n.is_empty() { "Wall Connector".to_string() } else { n }
}

fn cars_clean(mut cars: Vec<CarId>) -> Vec<CarId> {
    cars.sort_unstable();
    cars.dedup();
    cars.truncate(16);
    cars
}

impl Service {
    pub fn new(data: &Path, vault: Arc<Vault>, opts: Options) -> Service {
        Service {
            inner: Arc::new(Inner {
                store: Store::new(data, vault),
                opts,
                tasks: Mutex::new(HashMap::new()),
                started: std::sync::atomic::AtomicBool::new(false),
                starting: Mutex::new(None),
            }),
        }
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    /// Starts a task per connector (inside a tokio runtime). Nothing without a connectors file. One that is there but
    /// can't be read now is read again until it can.
    pub fn start(&self) {
        let mut starting = lock(&self.inner.starting);
        if let Some(j) = starting.take() {
            j.abort();
        }
        self.inner.started.store(true, std::sync::atomic::Ordering::SeqCst);
        match self.inner.store.list() {
            Ok(all) => all.iter().for_each(|c| self.spawn(&c.id)),
            Err(e) => {
                tracing::warn!("the Wall Connectors' settings could not be read, trying again: {e}");
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    *starting = Some(rt.spawn(self.clone().start_later()));
                }
            }
        }
    }

    /// Reads the connectors again until they can be read, and starts their tasks. The waits: as after a failed read, at
    /// most [`Pace::idle`].
    async fn start_later(self) {
        let pace = self.inner.opts.pace;
        let mut unread: u32 = 1;
        loop {
            tokio::time::sleep(pace.after_error(unread).min(pace.idle)).await;
            if let Ok(all) = self.inner.store.list() {
                tracing::info!("the Wall Connectors' settings can be read again");
                all.iter().for_each(|c| self.spawn(&c.id));
                return;
            }
            unread = unread.saturating_add(1);
        }
    }

    /// Whether its tasks run (after [`Service::start`], before [`Service::stop`]).
    pub fn running(&self) -> bool {
        self.inner.started.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stops every task, the open sessions written first.
    pub fn stop(&self) {
        {
            let mut starting = lock(&self.inner.starting);
            self.inner.started.store(false, std::sync::atomic::Ordering::SeqCst);
            if let Some(j) = starting.take() {
                j.abort();
            }
        }
        let mut tasks = lock(&self.inner.tasks);
        for t in tasks.values_mut() {
            Poller::flush(&t.shared, &self.inner.store);
            if let Some(j) = t.join.take() {
                j.abort();
            }
        }
    }

    fn shared(&self, id: &str) -> Arc<Shared> {
        lock(&self.inner.tasks).entry(id.to_string()).or_insert_with(Task::new).shared.clone()
    }

    fn spawn(&self, id: &str) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        // (looked at under the tasks' lock: a stop or a removal that lands meanwhile ends the task this starts, or this
        // sees it and starts none)
        let mut tasks = lock(&self.inner.tasks);
        if !self.running() || matches!(self.inner.store.get(id), Err(StoreError::NotFound)) {
            return;
        }
        let t = tasks.entry(id.to_string()).or_insert_with(Task::new);
        if let Some(old) = t.join.take() {
            old.abort();
        }
        let poller = Poller {
            id: id.to_string(),
            store: self.inner.store.clone(),
            http: self.inner.opts.http.clone(),
            pace: self.inner.opts.pace,
            shared: t.shared.clone(),
        };
        t.join = Some(tokio::spawn(poller.run()));
    }

    /// Every connector with its status, oldest first (its open session read for its part number,
    /// [`Service::status_for`]).
    pub fn list(&self) -> Vec<(Connector, Status)> {
        self.inner
            .store
            .list()
            .unwrap_or_default()
            .into_iter()
            .map(|c| {
                let st = self.status_for(&c);
                (c, st)
            })
            .collect()
    }

    pub fn get(&self, id: &str) -> Result<(Connector, Status), ServiceError> {
        let c = self.inner.store.get(id)?;
        let st = self.status_for(&c);
        Ok((c, st))
    }

    /// `c`'s status as a view shows it: its open session read for its part number ([`Service::open_as_read`]). The
    /// task's own status ([`Service::status`]) keeps it as it goes on from what was saved. For `c` as it is now (a
    /// route that has just changed or added it answers with this, as [`Service::get`] does).
    pub fn status_for(&self, c: &Connector) -> Status {
        let mut st = self.status(&c.id);
        st.session = st.session.take().map(|open| self.open_as_read(c, open));
        st
    }

    /// The open session `open` of connector `c` (without its curve) as it is read for its part number
    /// ([`Session::for_market`]). The poller goes on from the session as it was saved, so one open across an upgrade
    /// still has the 3 phases, the peak power and the summed energy the version before saved, and a view would show
    /// them until it ends. One that reads the same (every session the poller began itself) is returned as it is; for
    /// one that does not, its curve is read from the log, so that its summed energy is put right step by step as the
    /// session detail puts it, not estimated.
    fn open_as_read(&self, c: &Connector, open: Session) -> Session {
        let market = c.session_market();
        if market != Market::NorthAmerica || open.clone().for_market(market) == open {
            return open;
        }
        let points = self
            .inner
            .store
            .sessions_saved(&c.id)
            .ok()
            .and_then(|all| all.into_iter().find(|s| s.id == open.id))
            .map(|s| s.points)
            .unwrap_or_default();
        let mut full = open;
        full.points = points;
        full.summary_for_market(market)
    }

    /// An admin's "Pull now" of connector `id`: its vitals read now (the task's wait cut short; the same four `GET`s
    /// as ever). A pull under way is joined; one within [`MIN_PULL_GAP_MS`] of the last gets that one's outcome
    /// again. Waits up to `wait` for the read; after that, `busy` with `pending` (ask again to join it).
    /// `NotReading`: the connector is paused, or the service does not read.
    pub async fn pull(&self, id: &str, wait: std::time::Duration) -> Result<Pulled, ServiceError> {
        let c = self.inner.store.get(id)?;
        if c.paused || !self.running() {
            return Err(ServiceError::NotReading);
        }
        let shared = lock(&self.inner.tasks)
            .get(id)
            .filter(|t| t.join.is_some())
            .map(|t| t.shared.clone())
            .ok_or(ServiceError::NotReading)?;
        let now = now_ms();
        let started = {
            let mut p = lock(&shared.pull);
            if let Some(last) = p.last.as_ref().filter(|l| now >= l.at_ms && now < l.at_ms + MIN_PULL_GAP_MS)
                && p.started_ms.is_none()
            {
                let mut o = last.clone();
                o.repeated = true;
                return Ok(o);
            }
            match p.started_ms {
                Some(t) => t,
                None => {
                    p.started_ms = Some(now);
                    shared.wake.notify_one();
                    now
                }
            }
        };
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if let Some(o) = Self::pulled(&shared, started) {
                let mut p = lock(&shared.pull);
                if p.started_ms == Some(started) {
                    p.started_ms = None;
                    p.last = Some(o.clone());
                }
                return Ok(o);
            }
            if tokio::time::Instant::now() >= deadline {
                let mut o = Pulled::new("busy", now_ms());
                o.pending = true;
                return Ok(o);
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// The outcome of the pull since `started`, once a read after it is done (the vitals, or an error).
    fn pulled(shared: &Shared, started: u64) -> Option<Pulled> {
        let st = lock(&shared.status);
        if let Some(t) = st.vitals_ms.filter(|t| *t >= started) {
            let mut o = Pulled::new("read", now_ms());
            o.data_ms = Some(t);
            return Some(o);
        }
        let e = st.last_error.as_ref().filter(|e| e.at_ms >= started)?;
        let mut o = Pulled::new("failed", now_ms());
        o.code = Some(e.code.clone());
        o.message = Some(e.message.clone());
        Some(o)
    }

    /// The task's own status of connector `id`: its open session as the poller goes on with it (as saved, never read
    /// for a part number; [`Service::get`] and [`Service::list`] give the one a view shows).
    pub fn status(&self, id: &str) -> Status {
        let shared = lock(&self.inner.tasks).get(id).map(|t| t.shared.clone());
        shared.map(|s| lock(&s.status).clone()).unwrap_or_default()
    }

    /// The recent reads of connector `id`, oldest first (the incoming-data view).
    pub fn readings(&self, id: &str) -> Result<Vec<Reading>, ServiceError> {
        self.inner.store.get(id)?;
        let shared = lock(&self.inner.tasks).get(id).map(|t| t.shared.clone());
        Ok(shared.map(|s| lock(&s.ring).iter().cloned().collect()).unwrap_or_default())
    }

    /// Connector `id`'s sessions without their curves, newest first; the open one with its newest totals.
    pub fn sessions(&self, id: &str) -> Result<Vec<Session>, ServiceError> {
        let conn = self.inner.store.get(id)?;
        let mut all: Vec<Session> = self.inner.store.summaries(id)?.as_ref().clone();
        if let Some(open) = self.status(id).session
            && let Some(s) = all.iter_mut().find(|s| s.id == open.id)
        {
            let said = (s.car, s.assigned, s.auto_car, s.auto_charged);
            // (the open one is read for the part number like the saved ones: it may be one saved by the version before)
            *s = self.open_as_read(&conn, open);
            // (the poller's copy carries no car: the saved one has the word, the car kept and the car found)
            (s.car, s.assigned, s.auto_car, s.auto_charged) = said;
        }
        all.reverse();
        Ok(all)
    }

    /// Says which car session `session` of connector `id` charged (`None`: worked out from the charges again).
    /// The car said before.
    pub fn assign(&self, id: &str, session: u64, car: Option<CarId>) -> Result<Option<CarId>, ServiceError> {
        Ok(self.say(id, session, car.map_or(Said::NotSaid, Said::Car))?.0)
    }

    /// Says what a session charged ([`Store::say`]): a car, none of the cars here, or nothing. The car and whether an
    /// admin had said it, before.
    pub fn say(&self, id: &str, session: u64, said: Said) -> Result<(Option<CarId>, bool), ServiceError> {
        self.inner.store.get(id)?;
        let before = self.inner.store.say(id, session, said)?;
        // the open session in the status takes it too
        let shared = lock(&self.inner.tasks).get(id).map(|t| t.shared.clone());
        if let Some(sh) = shared
            && let Some(s) = lock(&sh.status).session.as_mut().filter(|s| s.id == session)
        {
            (s.car, s.assigned) = match said {
                Said::Car(car) => (Some(car), true),
                Said::NoneOfOurs => (None, true),
                Said::NotSaid => (None, false),
            };
        }
        Ok(before)
    }

    /// Keeps the car a closed session was found to charge ([`store::Store::remember`]): it no longer follows the cars'
    /// charges (a charge dated again by a rebuild does not move it), and stays distinct from an admin's word.
    pub fn remember(&self, id: &str, session: u64, car: CarId) -> Result<bool, ServiceError> {
        Ok(self.inner.store.remember(id, session, car)?)
    }

    /// Notes the car found for the session going on ([`Store::note_auto`]), and whether it was found with a charge of its
    /// own: the server's upkeep does it, so that a restart does not lose it. Whether it was written.
    pub fn note_auto(&self, id: &str, session: u64, car: CarId, charged: bool) -> Result<bool, ServiceError> {
        Ok(self.inner.store.note_auto(id, session, car, charged)?)
    }

    /// One session with its curve (`id` its start time), with the car as the list gives it (the word, the car kept,
    /// the car found).
    pub fn session(&self, connector: &str, id: u64) -> Result<Session, ServiceError> {
        let conn = self.inner.store.get(connector)?;
        // as saved: the open session's totals (as the poller goes on from the saved one) are read for the part number
        // together with its saved curve, so that a summed energy is put right from both
        let mut s = self
            .inner
            .store
            .sessions_saved(connector)?
            .into_iter()
            .find(|s| s.id == id)
            .ok_or(ServiceError::NotFound)?;
        if let Some(open) = self.status(connector).session.filter(|o| o.id == id) {
            let (points, said) = (std::mem::take(&mut s.points), (s.car, s.assigned, s.auto_car, s.auto_charged));
            s = open;
            s.points = points;
            // (the poller's copy of the open session carries no car: the saved one does)
            (s.car, s.assigned, s.auto_car, s.auto_charged) = said;
        }
        Ok(s.for_market(conn.session_market()))
    }

    fn check_host(&self, host: &str, except: Option<&str>) -> Result<String, ServiceError> {
        let h = http::host_ok(host).ok_or(ServiceError::BadHost)?;
        if self.inner.store.list()?.iter().any(|c| c.host == h && Some(c.id.as_str()) != except) {
            return Err(ServiceError::HostTaken);
        }
        Ok(h)
    }

    /// Adds a connector and starts reading it.
    pub fn add(&self, d: Draft) -> Result<Connector, ServiceError> {
        let host = self.check_host(&d.host, None)?;
        let c = Connector {
            id: String::new(),
            name: clean_name(&d.name),
            host,
            cars: cars_clean(d.cars),
            place: d.place,
            paused: false,
            added_ms: 0,
            version: 0,
            identity: Identity::default(),
            foldbacks_seen: None,
            known_market: Default::default(),
        };
        let c = self.inner.store.add(c, now_ms())?;
        self.spawn(&c.id);
        Ok(c)
    }

    /// Changes connector `id` (at `version`): before and after. A new address forgets what the old one said it is.
    pub fn change(&self, id: &str, version: u64, ch: Change) -> Result<(Connector, Connector), ServiceError> {
        let host = ch.host.as_deref().map(|h| self.check_host(h, Some(id))).transpose()?;
        let (before, after) = self.inner.store.change(id, version, |c| {
            if let Some(n) = &ch.name {
                c.name = clean_name(n);
            }
            if let Some(h) = &host
                && *h != c.host
            {
                c.host = h.clone();
                c.identity = Identity::default();
                c.foldbacks_seen = None;
            }
            if let Some(cars) = &ch.cars {
                c.cars = cars_clean(cars.clone());
            }
            if let Some(p) = ch.place {
                c.place = p;
            }
            if let Some(p) = ch.paused {
                c.paused = p;
            }
        })?;
        if before.host != after.host {
            // a new address: its status starts again
            let s = self.shared(id);
            *lock(&s.status) = Status::default();
            lock(&s.ring).clear();
        }
        if before.paused && !after.paused || before.host != after.host {
            self.spawn(id);
        } else {
            self.shared(id).wake.notify_one();
        }
        Ok((before, after))
    }

    /// Removes connector `id` (at `version`) and its sessions; its task stops.
    pub fn remove(&self, id: &str, version: u64) -> Result<Connector, ServiceError> {
        let c = self.inner.store.remove(id, version)?;
        if let Some(mut t) = lock(&self.inner.tasks).remove(id)
            && let Some(j) = t.join.take()
        {
            j.abort();
        }
        // its feed of what came in goes with it: a new connector may take the same id
        model::feed::forget(&poller::feed_id(id));
        Ok(c)
    }

    /// Reads `/api/1/version` from `host` once (an admin's test before saving).
    pub async fn test(&self, host: &str) -> Result<Version, ReadError> {
        let h = http::host_ok(host).ok_or(ReadError::Http(HttpError::BadHost))?;
        let body = poller::fetch(&self.inner.opts.http, &h, Read::Version).await?;
        Version::parse(&body).map_err(ReadError::Parse)
    }

    /// What the connector at `at` (the car's place now) shows, for `car`, when its vitals are fresh and a car is
    /// connected, at `at` (the car's place now) or with no place of its own (it could be anywhere: the caller then
    /// needs the session found to be `car`'s), never one that does not charge `car`, nor one whose open session an
    /// admin said is another car's. Whether `car` itself is plugged in
    /// or charging there, and whether another car charging there now has the session instead, is the caller's to
    /// check (it knows the cars).
    pub fn live_for(&self, car: CarId, at: Option<PlaceId>) -> Option<Live> {
        self.lives_for(car, at).into_iter().next()
    }

    /// Every connector [`Service::live_for`] could give, best first: those at `at` before those with no place, then
    /// the freshest (the caller tries each until one's session is found to be `car`'s).
    pub fn lives_for(&self, car: CarId, at: Option<PlaceId>) -> Vec<Live> {
        let now = now_ms();
        let mut out: Vec<(bool, Live)> = self
            .list()
            .into_iter()
            .filter(|(c, _)| !c.paused && c.charges(car) && (c.place.is_none() || (at.is_some() && c.place == at)))
            .filter(|(c, st)| {
                // (the poller's open session never carries an admin's word: the saved one does)
                let said = st.session.as_ref().and_then(|open| {
                    let saved = self.inner.store.summaries(&c.id).ok()?;
                    saved.iter().find(|x| x.id == open.id && x.assigned).map(|x| x.car)
                });
                said.is_none_or(|said| said == Some(car))
            })
            .filter_map(|(c, st)| {
                let v = st.vitals.as_ref()?;
                let at_ms = st.vitals_ms?;
                let here = c.place.is_some();
                let market = c.market();
                (now.saturating_sub(at_ms) <= LIVE_MS && v.in_session()).then(|| {
                    (
                        here,
                        Live {
                            connector: c.id.clone(),
                            name: c.name.clone(),
                            at_ms,
                            contactor_closed: v.contactor_closed == Some(true),
                            vehicle_connected: v.vehicle_connected == Some(true),
                            current_a: if v.contactor_closed == Some(true) { v.current() } else { Some(0.0) },
                            voltage_v: v.voltage(),
                            phases: v.phases(market),
                            power_kw: if v.contactor_closed == Some(true) { v.power_kw(market) } else { Some(0.0) },
                            session_energy_kwh: st.session.as_ref().and_then(Session::energy_kwh),
                            session_start_ms: st.session.as_ref().map(|s| s.start_ms),
                            handle_temp_c: v.handle_temp_c,
                            source: model::Origin::WallConnector.label(),
                        },
                    )
                })
            })
            .collect();
        out.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.at_ms.cmp(&a.1.at_ms)));
        out.into_iter().map(|(_, l)| l).collect()
    }

    /// What an admin should know about every connector now.
    pub fn problems(&self) -> Vec<Problem> {
        let mut out = Vec::new();
        let now = now_ms();
        for (c, st) in self.list() {
            if c.paused {
                continue;
            }
            let p = |kind, since_ms, detail: String| Problem {
                connector: c.id.clone(),
                name: c.name.clone(),
                kind,
                since_ms,
                detail,
            };
            match st.state {
                State::NoApi => out.push(p(ProblemKind::NoApi, st.failing_since_ms, "no_api".into())),
                // one failed read is no problem: one that lasts 10 minutes is
                State::Unreachable | State::Error
                    if st.failing_since_ms.is_some_and(|t| now.saturating_sub(t) >= 600_000) =>
                {
                    let code = st.last_error.as_ref().map_or("error".to_string(), |e| e.code.clone());
                    out.push(p(ProblemKind::Unreachable, st.failing_since_ms, code));
                }
                _ => {}
            }
            let fresh = st.vitals_ms.is_some_and(|t| now.abs_diff(t) < ALERT_MS);
            if let Some(v) = st.vitals.as_ref().filter(|_| fresh) {
                for a in &v.current_alerts {
                    out.push(p(ProblemKind::Alert, st.vitals_ms, a.clone()));
                }
                let hot = v.handle_temp_c.filter(|t| *t > HANDLE_HOT_C);
                let hot = hot.or(st.session.as_ref().and_then(|s| s.handle_temp_max_c).filter(|t| *t > HANDLE_HOT_C));
                if let Some(t) = hot {
                    out.push(p(ProblemKind::HandleHot, st.vitals_ms, format!("{t:.0}")));
                }
            }
            if let Some(f) = c.identity.foldbacks.filter(|f| f.rose_within(now, FOLDBACK_NOTICE_MS)) {
                out.push(p(ProblemKind::ThermalFoldback, f.rose_ms, f.rose_by.to_string()));
            }
        }
        out
    }
}

impl WallEnergy {
    /// The energy from the wall of `over` (sessions of connector `c` that charged one charge, from `from_ms` to
    /// `to_ms`): `None` without a session, or when one has no energy. `energy_kwh` is the whole of the sessions': a
    /// caller that knows of other charges they gave sets this one's share.
    pub fn of(c: &Connector, over: &[&Session], from_ms: u64, to_ms: u64) -> Option<WallEnergy> {
        if over.is_empty() {
            return None;
        }
        let energy = over.iter().map(|s| s.energy_kwh()).sum::<Option<f64>>()?;
        let max_of = |f: fn(&Session) -> Option<f64>| over.iter().filter_map(|s| f(s)).reduce(f64::max);
        let weighted = |f: fn(&Session) -> Option<f64>| {
            let (sum, w) = over.iter().fold((0.0, 0u64), |(sum, w), s| match f(s) {
                Some(x) => (sum + x * s.overlap_ms(from_ms, to_ms) as f64, w + s.overlap_ms(from_ms, to_ms)),
                None => (sum, w),
            });
            (w > 0).then_some(sum / w as f64)
        };
        Some(WallEnergy {
            connector: c.id.clone(),
            name: c.name.clone(),
            sessions: over.iter().map(|s| s.id).collect(),
            energy_kwh: energy,
            energy_source: if over.iter().all(|s| s.energy_source == EnergySource::Connector) {
                EnergySource::Connector
            } else {
                EnergySource::Summed
            },
            current_peak_a: max_of(|s| s.current_peak_a),
            current_avg_a: weighted(|s| s.current_avg_a),
            voltage_avg_v: weighted(|s| s.voltage_avg_v),
            phases: over.iter().filter_map(|s| s.phases).max(),
            handle_temp_max_c: max_of(|s| s.handle_temp_max_c),
            pcba_temp_max_c: max_of(|s| s.pcba_temp_max_c),
            in_progress: over.iter().any(|s| s.is_open()),
            source: model::Origin::WallConnector.label(),
        })
    }
}

/// Whether session `s` and the time `from_ms`..`to_ms` overlap enough to be the same charge: by
/// [`MIN_OVERLAP_MS`], or most of the shorter of the two.
pub fn overlaps(s: &Session, from_ms: u64, to_ms: u64) -> Option<u64> {
    let o = s.overlap_ms(from_ms, to_ms);
    let shorter = to_ms.saturating_sub(from_ms).min(s.overlap_ms(0, u64::MAX));
    (o > 0 && o >= MIN_OVERLAP_MS.min(shorter / 2)).then_some(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The owner's 48 A charge as the version that added the three channels up saved it while it was still open: 3
    /// phases, 15.0 kW, an energy with no count from the connector summed from it (a step of the curve, 5 min, 1250 Wh).
    fn saved_open(connector: &str) -> Session {
        let mut x = Session::start(connector, 1_000);
        x.charged = true;
        x.energy_source = EnergySource::Summed;
        x.current_peak_a = Some(48.5);
        x.voltage_avg_v = Some(238.7);
        x.phases = Some(3);
        x.power_peak_kw = Some(15.0);
        for i in 0..4u64 {
            let (kw, amps) = if i < 3 { (15.0, 48.5) } else { (0.0, 0.0) };
            x.points.push(session::Point {
                t_ms: 1_000 + i * 300_000,
                current_a: Some(amps),
                voltage_v: Some(238.7),
                power_kw: Some(kw),
                energy_wh: Some(i as f64 * 1250.0),
                handle_temp_c: None,
            });
        }
        x.last_ms = 901_000;
        x.energy_wh = Some(3750.0);
        x
    }

    /// An alert and a hot handle are said while the vitals that told them are fresh, not until the connector answers
    /// again.
    #[test]
    fn an_old_reading_is_no_alert_of_now() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &t.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let svc = Service::new(&data, Arc::new(v), Options::default());
        let c = svc.add(Draft { host: "192.0.2.40".into(), ..Draft::default() }).unwrap();
        let read_at = |ago: u64| {
            let shared = svc.shared(&c.id);
            let mut st = lock(&shared.status);
            st.vitals = Some(Vitals {
                current_alerts: vec!["made_up_alert".into()],
                handle_temp_c: Some(71.0),
                ..Vitals::default()
            });
            st.vitals_ms = Some(now_ms() - ago);
        };
        read_at(60_000);
        let kinds: Vec<ProblemKind> = svc.problems().iter().map(|p| p.kind).collect();
        assert_eq!(kinds, [ProblemKind::Alert, ProblemKind::HandleHot]);
        read_at(ALERT_MS + 60_000);
        assert!(svc.problems().is_empty(), "{:?}", svc.problems());
    }

    /// A connector removed while a change of it was about to start its task: no task is left reading it.
    #[tokio::test]
    async fn a_removed_connector_gets_no_task() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &t.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let svc = Service::new(&data, Arc::new(v), Options::default());
        let c = svc.add(Draft { host: "192.0.2.40".into(), ..Draft::default() }).unwrap();
        svc.store().remove(&c.id, c.version).unwrap();
        svc.start();
        svc.spawn(&c.id);
        assert!(svc.running() && lock(&svc.inner.tasks).is_empty());
    }

    #[test]
    fn an_open_session_from_an_old_save_is_read_for_the_part_number_in_every_view() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &t.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let svc = Service::new(&data, Arc::new(v), Options::default());
        let c =
            svc.add(Draft { name: "Garage".into(), host: "127.0.0.1".into(), cars: vec![1], place: Some(7) }).unwrap();
        let x = saved_open(&c.id);
        svc.store().put_session(&x).unwrap();
        // what the poller holds after it went on from the saved session (the maxima keep the saved 3 phases and
        // 15.0 kW), and a reading of a car that charges now
        {
            let shared = svc.shared(&c.id);
            let mut st = lock(&shared.status);
            st.session = Some(x.summary());
            st.vitals =
                Some(Vitals { contactor_closed: Some(true), vehicle_connected: Some(true), ..Vitals::default() });
            st.vitals_ms = Some(now_ms());
        }
        let right_kw: f64 = 48.5 * 238.7 / 1000.0;
        let right_wh = 3750.0 * right_kw / 15.0;
        let shows =
            |s: &Session| (s.phases, s.power_peak_kw.map(|p| (p * 1e6).round()), s.energy_wh.map(|e| e.round()));
        let as_saved = (Some(3), Some(15.0e6), Some(3750.0));
        let as_read = (Some(1), Some((right_kw * 1e6).round()), Some(right_wh.round()));
        let live_kwh = |svc: &Service| svc.live_for(1, Some(7)).and_then(|l| l.session_energy_kwh);
        let views = |svc: &Service| {
            let listed = svc.sessions(&c.id).unwrap().into_iter().find(|s| s.id == x.id).unwrap();
            let shown = svc.get(&c.id).unwrap().1.session.unwrap();
            let all = svc.list().into_iter().next().unwrap().1.session.unwrap();
            let one = svc.session(&c.id, x.id).unwrap();
            (shows(&listed), shows(&shown), shows(&all), shows(&one), one)
        };

        // the part number is not known yet: everything as saved
        let (listed, shown, all, one, _) = views(&svc);
        assert_eq!([listed, shown, all, one], [as_saved; 4]);
        assert_eq!(live_kwh(&svc), Some(3.75));

        // read for a North American connector: the open session says what the curve and the stored ones say
        svc.store().note(&c.id, |c| c.identity.part_number = Some("1457768-02-H".into())).unwrap();
        let (listed, shown, all, one, full) = views(&svc);
        assert_eq!([listed, shown, all, one], [as_read; 4]);
        assert!((live_kwh(&svc).unwrap() - right_wh / 1000.0).abs() < 1e-6, "{:?}", live_kwh(&svc));
        // (the detail's totals and its curve agree, and the curve is the corrected one)
        assert_eq!(full.energy_wh, full.points.last().unwrap().energy_wh);
        assert_eq!(full.points.len(), 4);
        assert!((full.points[1].power_kw.unwrap() - right_kw).abs() < 1e-9);
        // the saved copy and the task's own status stay as they were: only what is read is put right
        assert_eq!(shows(&svc.store().sessions_saved(&c.id).unwrap()[0]), as_saved);
        assert_eq!(shows(&svc.status(&c.id).session.unwrap()), as_saved);

        // the poller counted on after it saved (it saves an open session every few minutes, its totals are newer than the
        // curve): the 772 Wh past the curve's last point are the car's power already, so every view adds them as they are
        let mut ahead = x.summary();
        ahead.energy_wh = Some(3750.0 + 772.0);
        lock(&svc.shared(&c.id).status).session = Some(ahead);
        let ahead_wh = (right_wh + 772.0).round();
        let (listed, shown, all, one, full) = views(&svc);
        for energy in [listed.2, shown.2, all.2, one.2] {
            assert_eq!(energy, Some(ahead_wh), "{energy:?}");
        }
        assert!((full.energy_wh.unwrap() - (right_wh + 772.0)).abs() < 1e-6, "{:?}", full.energy_wh);
        assert!((live_kwh(&svc).unwrap() - (right_wh + 772.0) / 1000.0).abs() < 1e-6, "{:?}", live_kwh(&svc));
        // (and the task's own status is still as the poller has it)
        assert_eq!(svc.status(&c.id).session.unwrap().energy_wh, Some(4522.0));

        // a session that reads the same already (one the poller began) is not changed by reading it again
        let right = svc.get(&c.id).unwrap().1.session.unwrap();
        lock(&svc.shared(&c.id).status).session = Some(right.clone());
        assert_eq!(svc.get(&c.id).unwrap().1.session, Some(right));

        // another part number reads it as it was saved
        lock(&svc.shared(&c.id).status).session = Some(x.summary());
        svc.store().note(&c.id, |c| c.identity.part_number = Some("TEST-PART-01".into())).unwrap();
        let (listed, shown, all, one, _) = views(&svc);
        assert_eq!([listed, shown, all, one], [as_saved; 4]);
    }
}
