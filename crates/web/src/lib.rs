//! Sentry Mate's web side: the HTTPS server for the UI packs and the `/api/v1` JSON API (docs/ui-api.md), on its own
//! port ([`PORT`], 10101, beside the upload port 10100). TLS 1.3 only with the server's own certificate (the same
//! one the upload port uses), HTTP/2 or HTTP/1.1.
//!
//! # The frame every endpoint shares
//!
//! - **One guard for every API route** ([`policy`]): TLS only, a request rate per address, the CSRF header
//!   (`X-Sentry-Mate: 1`) on every change, the session from the `__Host-sentry-mate` cookie ([`accounts`]), the
//!   role, and every car a request names (the `{car}` in its path, `cars=` and `car=` in its query) checked against
//!   the account's car list, all before a handler runs. Changes are admin-only unless the route is on the short list
//!   a watch account may use, so a new route can't forget it. A hidden car and an unknown car give the same
//!   `404 no_such_car`. A car in a JSON body is read with [`JsonBody::car`] / [`JsonBody::cars_checked`], which
//!   check it the same way (`422 invalid` on the field, the same for a hidden and an unknown car); never read a
//!   car id from a body any other way.
//! - **Extractors** ([`ctx`]): [`Viewer`] (the signed-in account), [`Admin`], [`CarParam`] (the checked car of the
//!   path), [`CarsParam`] (`cars=`), [`Params`] (the query, with typed getters that answer `400 bad_input` with
//!   `fields`), [`JsonBody`] (a JSON object of at most 1 MB).
//! - **Answers**: [`ApiError`] is the one error shape; lists page with opaque, signed cursors ([`query`]); CSV with
//!   [`csv`]; the audit log with [`Viewer::audit`] (every change a handler does not record itself is recorded as a
//!   plain entry); security headers on every answer; `X-Sentry-Mate-Now-Ms` on every API answer; `X-Sentry-Mate-Build` (the UI packs' build) on every answer.
//! - **Live stream** ([`events`]): `/api/v1/events`, server-sent events from [`Events`], filtered per account.
//! - **UI packs** ([`packs`]): the built-in packs embedded at build time, uploaded packs from a checked zip (sealed),
//!   the pack chosen for everyone and each person's own, `/original`, a strict CSP.
//!
//! # Adding endpoints
//!
//! Each resource group has its own module in [`resources`] with a `routes()` that returns a `Router<AppState>`; its
//! routes are written with their full path (`/api/v1/cars/{car}/drives`):
//!
//! ```ignore
//! pub fn routes() -> Router<AppState> {
//!     Router::new().route("/api/v1/cars/{car}/drives", get(list))
//! }
//!
//! async fn list(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam, q: Params) -> ApiResult<Json<Value>> {
//!     let period = q.period(app.now(), None)?;
//!     let paging = q.paging()?;
//!     let after: Option<u64> = app.cursor(&q)?;
//!     // ... read rows from the service the program gave: app.service::<MyEngine>()?
//!     Ok(Json(json!({ "car": ids::car(car), "items": [], "next": null })))
//! }
//! ```
//!
//! Engine parts (the database, the timeline) are handed to the frame as services ([`Builder::service`]) and read
//! back with [`AppState::service`], so resource modules don't change this file.

// An error answer is built once per failed request; its size doesn't matter, and every handler returns one.
#![allow(clippy::result_large_err)]

pub mod accounts_admin;
pub mod audit_codes;
pub mod auth;
pub mod broker;
pub mod control;
pub mod csv;
pub mod ctx;
pub mod delivery;
pub mod error;
pub mod events;
pub mod heavy;
pub mod ids;
pub mod live;
pub mod moving;
pub mod packs;
pub mod plain;
pub mod policy;
pub mod prefs;
pub mod query;
pub mod recovery;
pub mod removal;
pub mod resources;
pub mod restore;
pub mod server;
pub mod sw;
#[cfg(feature = "testkit")]
pub mod testkit;
#[doc(hidden)]
pub mod thermal_feed;
pub mod units;
pub mod writes;

pub use ctx::{Admin, CarParam, CarsParam, JsonBody, Viewer};
pub use error::{ApiError, ApiResult, Fields};
pub use events::{Event, Events, FleetChange};
pub use query::{Page, Params};
pub use server::{Conn, serve, serve_with};
pub use writes::{WebWrite, WebWrites};

use accounts::{Accounts, Clock};
use axum::Router;
use axum::routing::get;
use model::CarId;
use std::any::Any;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use vault::Vault;

/// The web port's default (the upload port is 10100).
pub const PORT: u16 = 10101;
/// The API version the server speaks (the `api` a UI pack's `ui.json` names).
pub const API_VERSION: u32 = 1;
/// Request bodies at most (JSON; less on the routes open without a session, [`policy::public_body`]); a pack upload
/// has its own limit ([`packs::MAX_ZIP_BYTES`]).
pub const MAX_BODY: usize = 1 << 20;

/// Which cars exist, for the access check of every car a request names. The engine provides it; until then
/// [`NoCars`] (no car exists) keeps every car-scoped route at `404 no_such_car`.
pub trait CarDirectory: Send + Sync + 'static {
    fn exists(&self, car: CarId) -> bool;

    /// Every car that exists now, by id, or `None` when this directory cannot list them (whoever asks then treats
    /// the set as not known: it never assumes a link covers every car).
    fn all(&self) -> Option<Vec<CarId>> {
        None
    }
}

/// No cars at all.
pub struct NoCars;

impl CarDirectory for NoCars {
    fn exists(&self, _car: CarId) -> bool {
        false
    }

    fn all(&self) -> Option<Vec<CarId>> {
        Some(Vec::new())
    }
}

/// A fixed set of cars (tests, and a server before its engine is wired in).
pub struct FixedCars(pub std::collections::HashSet<CarId>);

impl CarDirectory for FixedCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.contains(&car)
    }

    fn all(&self) -> Option<Vec<CarId>> {
        let mut all: Vec<CarId> = self.0.iter().copied().collect();
        all.sort_unstable();
        Some(all)
    }
}

/// The server's state, shared by every request (cheap to clone).
#[derive(Clone)]
pub struct AppState(Arc<Inner>);

pub struct Inner {
    pub accounts: Arc<Accounts>,
    pub vault: Arc<Vault>,
    /// The web side's own folder (preferences, uploaded packs, the pack chosen for everyone).
    pub dir: PathBuf,
    pub clock: Clock,
    pub events: Events,
    pub cars: Arc<dyn CarDirectory>,
    pub packs: packs::Packs,
    pub prefs: prefs::Prefs,
    /// Server-wide defaults of everyone's preferences (the settings module keeps them in step with `/settings`).
    pub defaults: RwLock<units::Defaults>,
    /// Origins (`https://tile.example.org`) the pages may load map tiles from, besides the server itself; part of
    /// the packs' CSP. The settings module sets it from the chosen tile server.
    pub tile_origins: RwLock<Vec<String>>,
    /// Where the one-time setup code is written for the owner (`/keys/SETUP-CODE.txt`).
    pub setup_code_file: Option<PathBuf>,
    pub(crate) cursor_key: [u8; 32],
    pub(crate) rate: policy::RateLimit,
    /// How long a request body may take to arrive ([`ctx::read_body`]).
    pub(crate) body_timeout: std::time::Duration,
    /// The answers that decode stored logs: a few at a time ([`heavy`]).
    pub heavy: heavy::Heavy,
    /// The release check ([`resources::release`]); off until the settings turn it on.
    pub release: Arc<resources::release::Checker>,
    /// The connections overview's hourly counters and problem log ([`resources::overview`]), saved in `dir`.
    pub overview: resources::overview::Tracker,
    /// The Stream Deck link ([`resources::stream_deck`]): its sealed file in `dir`, its answers and counters.
    pub deck: resources::stream_deck::Deck,
    /// The cars' live stream switches ([`resources::live_link`]): their sealed file in `dir`.
    pub live_streams: resources::live_link::LiveStreams,
    /// The Thermal page's readings pushed to the pages that show them ([`thermal_feed`]).
    pub thermal: thermal_feed::ThermalFeed,
    /// What car control signs with ([`control::keys`]): in the data folder (`dir`'s parent), nothing before a pairing.
    pub control_keys: control::keys::KeyStore,
    /// The car commands under way and what is known of the cars' links ([`control::service`]).
    pub control: control::service::Service,
    /// What the schedules of the cars and their Pis keep in memory ([`control::sched`]).
    pub control_sched: control::sched::Scheds,
    /// When the ready-by plans are looked at next ([`control::ready`]).
    pub control_ready: control::ready::Ready,
    /// The uploads of the cars' Sentry USBs being taken now, and each one's rate ([`resources::pi_logs`]).
    pub pi_uploads: resources::pi_logs::Taking,
    /// The web side's own writes to the data folder under way ([`writes`]): a stop of the web side waits for them.
    pub web_writes: WebWrites,
    services: HashMap<std::any::TypeId, Arc<dyn Any + Send + Sync>>,
}

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

/// An [`AppState`] held without keeping it alive: for what the state's own parts hold (the engine's import replay, the
/// uploads' live sink),
/// so that a server started again in the same process lets the last start's state and engine go.
#[derive(Clone)]
pub struct WeakAppState(std::sync::Weak<Inner>);

impl AppState {
    pub fn downgrade(&self) -> WeakAppState {
        WeakAppState(Arc::downgrade(&self.0))
    }
}

impl WeakAppState {
    /// The state, while something else still holds it.
    pub fn upgrade(&self) -> Option<AppState> {
        self.0.upgrade().map(AppState)
    }
}

/// Builds an [`AppState`].
pub struct Builder {
    accounts: Arc<Accounts>,
    vault: Arc<Vault>,
    dir: PathBuf,
    clock: Clock,
    cars: Arc<dyn CarDirectory>,
    events: Events,
    defaults: units::Defaults,
    tile_origins: Vec<String>,
    setup_code_file: Option<PathBuf>,
    requests_per_minute: u32,
    body_timeout: std::time::Duration,
    heavy: (usize, std::time::Duration),
    release: Option<(Arc<dyn release::Fetch>, release::Build)>,
    this_build: release::Build,
    web_writes: WebWrites,
    thermal_watch: std::time::Duration,
    services: HashMap<std::any::TypeId, Arc<dyn Any + Send + Sync>>,
}

impl Builder {
    pub fn cars(mut self, cars: Arc<dyn CarDirectory>) -> Builder {
        self.cars = cars;
        self
    }

    pub fn clock(mut self, clock: Clock) -> Builder {
        self.clock = clock;
        self
    }

    /// The broadcast the engine publishes live values into (else a new one; [`AppState::events`] gives it).
    pub fn events(mut self, events: Events) -> Builder {
        self.events = events;
        self
    }

    pub fn defaults(mut self, d: units::Defaults) -> Builder {
        self.defaults = d;
        self
    }

    pub fn tile_origins(mut self, origins: Vec<String>) -> Builder {
        self.tile_origins = origins;
        self
    }

    /// Where [`AppState::announce_setup`] writes the setup code.
    pub fn setup_code_file(mut self, file: PathBuf) -> Builder {
        self.setup_code_file = Some(file);
        self
    }

    /// API requests one address may make per minute (bursts up to a fifth of it at once).
    pub fn requests_per_minute(mut self, n: u32) -> Builder {
        self.requests_per_minute = n.max(10);
        self
    }

    /// How long a JSON request body may take to arrive (default [`server::BODY_TIMEOUT`]; `408 timeout` and the
    /// connection closed beyond). A pack upload has its own, longer limit ([`packs::UPLOAD_TIMEOUT`]).
    pub fn body_timeout(mut self, d: std::time::Duration) -> Builder {
        self.body_timeout = d;
        self
    }

    /// Answers that decode stored logs running at once, and how long one more waits for its turn (default
    /// [`heavy::RUNNING`], [`heavy::WAIT`]).
    pub fn log_queries(mut self, running: usize, wait: std::time::Duration) -> Builder {
        self.heavy = (running, wait);
        self
    }

    /// The build the release check asks about, when it asks GitHub's API (default [`release::Build::local`]): the
    /// binary passes its own, with the image build's number, commit and date (crates/sentry-mate/build.rs).
    pub fn this_build(mut self, build: release::Build) -> Builder {
        self.this_build = build;
        self
    }

    /// What the release check asks through, and the build it asks about (default: GitHub's API host, the build
    /// [`Builder::this_build`] gave).
    /// For tests: a stand-in that never reaches the network.
    pub fn release_check(mut self, fetch: Arc<dyn release::Fetch>, build: release::Build) -> Builder {
        self.release = Some((fetch, build));
        self
    }

    /// The count of the web side's own writes to the data folder (default: a new one), shared with what writes for
    /// the web side outside it (the inputs' audit hooks).
    pub fn web_writes(mut self, w: WebWrites) -> Builder {
        self.web_writes = w;
        self
    }

    /// How long a read of `/thermal?watch=1` has its session sent the car's changes (default
    /// [`thermal_feed::WATCH_FOR`]).
    pub fn thermal_watch(mut self, d: std::time::Duration) -> Builder {
        self.thermal_watch = d;
        self
    }

    /// Hands the frame an engine part (one per type) that handlers read back with [`AppState::service`].
    pub fn service<T: Send + Sync + 'static>(mut self, s: Arc<T>) -> Builder {
        self.services.insert(std::any::TypeId::of::<T>(), s);
        self
    }

    pub fn build(mut self) -> std::io::Result<AppState> {
        let control = control::service::Service::default();
        // (before the broker starts. A test's own command service stands alone: the real one tells the schedules nothing)
        if !self.services.contains_key(&std::any::TypeId::of::<control::sched::commands::Link>()) {
            control.set_onward(Arc::new(control::sched::link::Joined));
            self = self.service(Arc::new(control::sched::link::commands()));
        }
        std::fs::create_dir_all(&self.dir)?;
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(std::io::Error::other)?;
        let packs = packs::Packs::open(self.dir.join("packs"), self.vault.clone())?;
        let prefs = prefs::Prefs::open(self.dir.join("prefs"), self.vault.clone())?;
        let (fetch, build) = match self.release {
            Some(r) => r,
            None => (
                Arc::new(release::Http::github().map_err(std::io::Error::other)?) as Arc<dyn release::Fetch>,
                self.this_build,
            ),
        };
        let release = Arc::new(resources::release::Checker::new(fetch, build, self.clock.clone()));
        let overview = resources::overview::Tracker::open(&self.dir, self.vault.clone());
        let deck = resources::stream_deck::Deck::open(&self.dir, self.vault.clone());
        let live_streams = resources::live_link::LiveStreams::open(&self.dir, self.vault.clone());
        let data = self.dir.parent().unwrap_or(&self.dir);
        let control_keys = control::keys::KeyStore::new(data, self.vault.clone());
        Ok(AppState(Arc::new(Inner {
            accounts: self.accounts,
            vault: self.vault,
            dir: self.dir,
            clock: self.clock,
            events: self.events,
            cars: self.cars,
            packs,
            prefs,
            defaults: RwLock::new(self.defaults),
            tile_origins: RwLock::new(self.tile_origins),
            setup_code_file: self.setup_code_file,
            cursor_key: key,
            rate: policy::RateLimit::new(self.requests_per_minute),
            body_timeout: self.body_timeout,
            heavy: heavy::Heavy::new(self.heavy.0, self.heavy.1),
            release,
            overview,
            deck,
            live_streams,
            thermal: thermal_feed::ThermalFeed::new(self.thermal_watch),
            control_keys,
            control,
            control_sched: control::sched::Scheds::default(),
            control_ready: control::ready::Ready::default(),
            pi_uploads: resources::pi_logs::Taking::default(),
            web_writes: self.web_writes,
            services: self.services,
        })))
    }
}

impl AppState {
    /// A state for the accounts in `accounts`, keeping its own files in `dir` (sealed with `vault`).
    pub fn builder(accounts: Arc<Accounts>, vault: Arc<Vault>, dir: impl Into<PathBuf>) -> Builder {
        Builder {
            accounts,
            vault,
            dir: dir.into(),
            clock: accounts::system_clock(),
            cars: Arc::new(NoCars),
            events: Events::new(),
            defaults: units::Defaults::default(),
            // no outside tile server until the settings turn one on
            tile_origins: Vec::new(),
            setup_code_file: None,
            requests_per_minute: 1200,
            body_timeout: server::BODY_TIMEOUT,
            heavy: (heavy::RUNNING, heavy::WAIT),
            release: None,
            this_build: release::Build::local(),
            web_writes: WebWrites::default(),
            thermal_watch: thermal_feed::WATCH_FOR,
            services: HashMap::new(),
        }
    }

    /// The time now, ms since 1970 UTC.
    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    /// An engine part handed over with [`Builder::service`]; `503 not_ready` when there is none.
    pub fn service<T: Send + Sync + 'static>(&self) -> ApiResult<Arc<T>> {
        self.services
            .get(&std::any::TypeId::of::<T>())
            .and_then(|s| s.clone().downcast::<T>().ok())
            .ok_or_else(|| ApiError::unavailable(std::any::type_name::<T>()))
    }

    /// A car's name for a sentence (the audit log's): its own name, else `car c3`. Reads the database: call it off
    /// the async threads ([`AppState::blocking`]) where it can wait.
    pub fn car_name(&self, car: CarId) -> String {
        self.service::<engine::Engine>()
            .ok()
            .and_then(|e| e.db().car(car).ok().flatten())
            .map(|c| c.name)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| format!("car {}", ids::car(car)))
    }

    /// [`AppState::car_name`] from an async handler.
    pub async fn car_name_now(&self, car: CarId) -> String {
        self.blocking_reads(move |app| Ok(app.car_name(car))).await.unwrap_or_else(|_| format!("car {}", ids::car(car)))
    }

    /// Whether a car exists (not whether someone may see it: [`Viewer::sees`]).
    pub fn car_exists(&self, car: CarId) -> bool {
        self.cars.exists(car)
    }

    /// Every car that exists now, by id (`None`: the directory cannot list them).
    pub fn cars_existing(&self) -> Option<Vec<CarId>> {
        self.cars.all()
    }

    /// Runs work off the async threads: an engine query, an edit, a setting saved. When the history runs (the engine
    /// is a service), the work holds one of its writers while it runs ([`engine::Engine::hold_writer`]): it may write
    /// the db or the data folder (an edit, a read that keeps what it worked out), and a stop of the history waits for
    /// it before the data folder may change (a restart, an import switched to, a move). Once the history is stopping
    /// it is not run: `503 stopping` with `Retry-After`. The writer is taken as the work starts and given back as it
    /// ends: nothing waits for it, and it is never held while waiting for a lock the stop holds (the stop holds none
    /// while it waits).
    ///
    /// It is counted among the web side's own writes as well ([`AppState::blocking_writes`]): it may write the web
    /// side's files too, and with no history running here nothing else would wait for it.
    ///
    /// Work that writes nothing of the history's and must answer while the history stops: [`AppState::blocking_writes`]
    /// (signing in and the accounts, the audit log, the preferences, the packs, the move's own pages), or
    /// [`AppState::blocking_reads`] when it writes nothing at all (the live Now, the event stream, the Stream Deck).
    pub async fn blocking<R: Send + 'static>(
        &self,
        f: impl FnOnce(&AppState) -> ApiResult<R> + Send + 'static,
    ) -> ApiResult<R> {
        let writer = self.history_writer()?;
        let write = self.web_write()?;
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            // (given back once the work ended, however it ended)
            let (_writer, _write) = (writer, write);
            f(&me)
        })
        .await
        .map_err(|e| ApiError::server(format!("a task failed: {e}")))?
    }

    /// [`AppState::blocking`] for work that never writes the db of the history but may write the data folder for the
    /// web side (account work: a sign-in writes its session, password hashing takes a few hundred ms on purpose; the
    /// audit log; the preferences; the packs; the move's pages): it holds no writer of the history, a stop of the
    /// history does not wait for it, and it runs while the history stops. It is counted among the web side's own
    /// writes ([`writes`]): a stop of the web side waits for it before the data folder may change (a restart, an
    /// import switched to), and once the web side stopped it is not run (`503 restarting`, never a wait).
    pub async fn blocking_writes<R: Send + 'static>(
        &self,
        f: impl FnOnce(&AppState) -> ApiResult<R> + Send + 'static,
    ) -> ApiResult<R> {
        let write = self.web_write()?;
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            // (given back once the work ended, however it ended)
            let _write = write;
            f(&me)
        })
        .await
        .map_err(|e| ApiError::server(format!("a task failed: {e}")))?
    }

    /// A place among the web side's own writes for a write about to start ([`writes::WebWrites::begin`]): `503
    /// restarting` once the web side stopped. Never waits.
    pub fn web_write(&self) -> ApiResult<WebWrite> {
        self.web_writes.begin()
    }

    /// [`AppState::blocking`] for work that writes nothing at all, neither the db nor the data folder (the live Now;
    /// the event stream; the Stream Deck's reads; the overview's view): it holds no writer and
    /// is counted nowhere, a stop waits for none of it, and it runs while the history stops.
    pub async fn blocking_reads<R: Send + 'static>(
        &self,
        f: impl FnOnce(&AppState) -> ApiResult<R> + Send + 'static,
    ) -> ApiResult<R> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || f(&me))
            .await
            .map_err(|e| ApiError::server(format!("a task failed: {e}")))?
    }

    /// A writer of the history for work about to start ([`AppState::blocking`]): `None` when no history runs here;
    /// `503 stopping` once it is stopping. On a server whose data moved away the history stopped for good with the
    /// move and every change is refused before it gets here (`409 moved`): what is left are reads, which run without a
    /// writer (`None`), so the web UI there still shows the data, read only, as the move's page says.
    pub fn history_writer(&self) -> ApiResult<Option<engine::HeldWriter>> {
        match self.service::<engine::Engine>() {
            Ok(e) => match e.hold_writer() {
                Some(w) => Ok(Some(w)),
                None if moving::data_moved(self) => Ok(None),
                None => Err(ApiError::stopping()),
            },
            Err(_) => Ok(None),
        }
    }

    /// The cursor `after` of a list request, as the key of the last row it was given (`None`: the first page). A
    /// cursor made for other filters or another sort, or not made by this server, is `400` on `after`.
    pub fn cursor<K: serde::de::DeserializeOwned>(&self, q: &Params) -> ApiResult<Option<K>> {
        query::read_cursor(&self.cursor_key, q)
    }

    /// The `next` cursor after the row whose key is `key`.
    pub fn next_cursor<K: serde::Serialize>(&self, q: &Params, key: &K) -> ApiResult<String> {
        query::make_cursor(&self.cursor_key, q, key)
    }

    /// Pages through rows already in the list's order, by a key that grows along it ([`Page`]).
    pub fn page<T, K>(&self, q: &Params, rows: impl IntoIterator<Item = T>, key: impl Fn(&T) -> K) -> ApiResult<Page<T>>
    where
        K: serde::Serialize + serde::de::DeserializeOwned + PartialOrd,
    {
        query::page(self, q, rows, key)
    }

    /// If no account exists yet: makes the one-time setup code, writes it to the setup code file, and prints it in
    /// the log, for the first admin to type on the setup page. `None` when setup is done.
    pub fn announce_setup(&self) -> ApiResult<Option<String>> {
        if !self.accounts.needs_setup() {
            return Ok(None);
        }
        let file = self.setup_code_file.clone().unwrap_or_else(|| self.dir.join("SETUP-CODE.txt"));
        let code = self.accounts.start_setup(&file)?;
        tracing::warn!(
            "No account yet: open the web page and type this one-time code there (valid 24 hours, also in {}). \
             first-run set-up code: {}",
            file.display(),
            code.code.as_str()
        );
        Ok(Some(code.code.to_string()))
    }

    /// The pack CSP's tile origins.
    pub fn tiles(&self) -> Vec<String> {
        self.tile_origins.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Sets the tile origins (from the tile server setting); only `https://host[:port]` origins are kept.
    pub fn set_tiles(&self, origins: Vec<String>) {
        let ok: Vec<String> = origins.into_iter().filter(|o| packs::valid_origin(o)).collect();
        *self.tile_origins.write().unwrap_or_else(|e| e.into_inner()) = ok;
    }

    /// The defaults of everyone's preferences.
    pub fn defaults(&self) -> units::Defaults {
        self.defaults.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Sets the defaults (from `/settings`) and tells every open stream to send its person's preferences again.
    pub fn set_defaults(&self, d: units::Defaults) {
        *self.defaults.write().unwrap_or_else(|e| e.into_inner()) = d;
        self.events.publish(Event::DefaultsChanged);
    }
}

/// The whole web side: the API under `/api/v1` (behind the guard), `/health`, `/robots.txt`, `/original`, `/sw.js`,
/// `/sw-reset`, and the UI pack for every other path. Serve it with [`serve`].
pub fn router(app: AppState) -> Router {
    router_with(app, Router::new())
}

/// [`router`] with more API routes behind the same guard (the program's own, or a probe in a test).
pub fn router_with(app: AppState, extra: Router<AppState>) -> Router {
    let api = Router::new()
        .merge(extra)
        .merge(auth::routes())
        .merge(accounts_admin::routes())
        .merge(prefs::routes())
        .merge(events::routes())
        .merge(packs::routes())
        .merge(moving::routes())
        .merge(recovery::routes())
        .merge(removal::routes())
        .merge(control::routes())
        .merge(resources::routes())
        // (an integration's settings changed: the engine reads again which API inputs each car has set up)
        .route_layer(axum::middleware::from_fn_with_state(app.clone(), resources::fleet::after_integration_change))
        .route_layer(axum::middleware::from_fn_with_state(app.clone(), policy::guard))
        .route_layer(axum::middleware::from_fn(delivery::layer));
    Router::new()
        .merge(api)
        .route("/health", get(|| async { axum::http::StatusCode::OK }))
        .route("/robots.txt", get(policy::robots))
        .route("/original", get(packs::original_on))
        .route("/original/off", get(packs::original_off))
        .route("/sw.js", get(sw::script))
        .route(sw::RESET, get(sw::reset))
        .fallback(packs::fallback)
        .method_not_allowed_fallback(policy::method_not_allowed)
        .layer(axum::middleware::from_fn_with_state(app.clone(), policy::headers))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
        .with_state(app)
}
