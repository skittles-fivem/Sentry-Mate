//! The Tesla Owner API as an input: a Tesla account signed in by its owner, its cars read without ever waking one,
//! and the readings handed to a [`Sink`] (the engine) tagged as coming from the Tesla API.
//!
//! Off until an admin adds an account: with no account file, [`Service::start`] starts no task and builds no
//! client, so the server never looks up or connects to a Tesla host. It talks only to Tesla's own hosts
//! ([`hosts`]), over TLS 1.3 with rustls, sends only the token requests, the two reads and the streaming
//! subscription, keeps the tokens sealed in the vault ([`store`]) and never logs or returns them ([`Secret`]).
//! It never wakes a car on its own and never sends one a command: the one wake-up it can send is an admin's "Wake
//! and read" ([`pull`], [`Service::pull`]).

pub mod api;
pub mod auth;
pub mod convert;
pub mod hosts;
pub mod http;
pub mod invoice_pdf;
pub mod invoices;
pub mod poller;
pub mod pull;
pub mod secret;
pub mod store;
pub mod stream;

pub use api::{ApiError, CarState, Client, Tesla, Vehicle};
pub use auth::{AuthError, Redirect, SignIn, Tokens};
pub use convert::{Activity, ApiMeta, Reading};
pub use hosts::{Endpoints, Region};
pub use http::{Http, HttpError, Proxy};
pub use poller::{
    AccountStatus, ApiFact, ApiState, Cadence, CarStatus, Clock, Intervals, Mode, NewCar, Poller, Sink, SinkError,
    SystemClock,
};
pub use pull::{MIN_PULL_GAP_MS, PullDesk, PullOutcome, PullState, Ticket};
pub use secret::{FullVin, Secret};
pub use store::{Account, AccountCar, AccountState, Credentials, ErrorInfo, Location, Match, Store, StoreError};
pub use stream::{StreamHandle, StreamTiming, Streamer, WsStreamer};

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use vault::Vault;

/// Open sign-ins at most (each waits [`auth::SIGN_IN_TTL_MS`]).
pub const MAX_SIGN_INS: usize = 20;

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("no such Tesla account")]
    NoSuchAccount,
    #[error("no such sign-in (it expired or was used)")]
    NoSuchSignIn,
    #[error("no such vehicle on this account")]
    NoSuchVehicle,
    #[error("too many sign-ins are open; finish or wait for one")]
    TooManySignIns,
    #[error("the account was changed meanwhile; read it again")]
    Stale,
    #[error("these cars are already on another Tesla account here: give that account its token instead")]
    AccountExists,
    #[error("that token is of another Tesla account: none of this account's cars are on it")]
    OtherAccount,
    #[error("that car is already matched to another Tesla vehicle")]
    CarTaken,
    /// A pull of an account that is paused, needs a new sign-in or has no poller, or of a vehicle not matched to a car.
    #[error("this car is not read now")]
    NotReading,
    #[error("{0}")]
    Auth(AuthError),
    #[error("{0}")]
    Api(ApiError),
    #[error("{0}")]
    Http(HttpError),
    #[error("{0}")]
    Store(StoreError),
    /// The server stopped in the middle of it.
    #[error("the work was cut off")]
    CutOff,
}

impl ServiceError {
    /// The API error code: `tesla_refused` (422), `tesla_unreachable` (502), `account_exists` / `other_account` /
    /// `car_taken` (409) ...
    pub fn code(&self) -> &'static str {
        match self {
            ServiceError::NoSuchAccount => "no_such_tesla_account",
            ServiceError::NoSuchSignIn => "no_such_sign_in",
            ServiceError::NoSuchVehicle => "no_such_vehicle",
            ServiceError::TooManySignIns => "too_many_sign_ins",
            ServiceError::Stale => "stale",
            ServiceError::AccountExists => "account_exists",
            ServiceError::OtherAccount => "other_account",
            ServiceError::CarTaken => "car_taken",
            ServiceError::NotReading => "not_reading",
            ServiceError::Auth(AuthError::BadPaste(_) | AuthError::WrongState) => "invalid",
            ServiceError::Auth(AuthError::Expired) => "no_such_sign_in",
            ServiceError::Auth(AuthError::Refused) | ServiceError::Api(ApiError::Unauthorized) => "tesla_refused",
            ServiceError::Api(ApiError::Forbidden) => "tesla_refused",
            ServiceError::Auth(_) | ServiceError::Api(_) | ServiceError::Http(_) => "tesla_unreachable",
            ServiceError::Store(StoreError::NotFound) => "no_such_tesla_account",
            ServiceError::Store(StoreError::Stale) => "stale",
            ServiceError::Store(_) => "storage",
            ServiceError::CutOff => "cut_off",
        }
    }
}

impl From<StoreError> for ServiceError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::NotFound => ServiceError::NoSuchAccount,
            StoreError::Stale => ServiceError::Stale,
            e => ServiceError::Store(e),
        }
    }
}

type EndpointsFor = Arc<dyn Fn(Region) -> Endpoints + Send + Sync>;

/// How the service connects and how often it polls.
#[derive(Clone)]
pub struct Options {
    /// The owner's HTTP proxy (`/settings` `outbound.proxy`), else direct.
    pub proxy: Option<Proxy>,
    pub cadence: Cadence,
    pub stream: StreamTiming,
    endpoints: EndpointsFor,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            proxy: None,
            cadence: Cadence::default(),
            stream: StreamTiming::default(),
            endpoints: Arc::new(Endpoints::for_region),
        }
    }
}

impl Options {
    /// Every account talks to `e` (a fake Tesla). Not in a normal build.
    #[cfg(feature = "test-endpoints")]
    pub fn with_endpoints(mut self, e: Endpoints) -> Options {
        self.endpoints = Arc::new(move |_| e.clone());
        self
    }
}

/// A sign-in that was started: the address to open, and until when it waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInStarted {
    pub id: String,
    pub url: String,
    pub expires_ms: u64,
}

/// Changes to an account other than its token and its cars.
#[derive(Debug, Clone, Default)]
pub struct Change {
    pub label: Option<String>,
    pub paused: Option<bool>,
    pub location: Option<Location>,
}

struct Task {
    wake: Arc<Notify>,
    status: Arc<Mutex<Option<AccountStatus>>>,
    /// The admins' pulls waiting for this account's poller (kept when the poller starts again).
    pulls: PullDesk,
    join: tokio::task::JoinHandle<()>,
}

struct Inner<S: Sink> {
    store: Store,
    sink: Arc<S>,
    opts: std::sync::RwLock<Options>,
    tasks: Mutex<HashMap<String, Task>>,
    sign_ins: Mutex<HashMap<String, (Region, SignIn)>>,
    clients: AtomicUsize,
}

/// The Tesla API input of one server.
pub struct Service<S: Sink> {
    inner: Arc<Inner<S>>,
}

impl<S: Sink> Clone for Service<S> {
    fn clone(&self) -> Self {
        Service { inner: self.inner.clone() }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Runs `work`, which spends a sign-in or a refresh token, in a task of its own: who asked may go away meanwhile (a
/// browser tab closed), and what Tesla gave is still stored and the work still ends.
async fn to_the_end<T: Send + 'static>(
    work: impl Future<Output = Result<T, ServiceError>> + Send + 'static,
) -> Result<T, ServiceError> {
    tokio::spawn(work).await.unwrap_or(Err(ServiceError::CutOff))
}

fn clean_label(label: &str) -> String {
    let l: String = label.trim().chars().filter(|c| !c.is_control()).take(64).collect();
    if l.is_empty() { "Tesla account".to_string() } else { l }
}

/// Whether two vehicles of two accounts are the same car: the same tag, or `o` is a car whose tag was left behind (a
/// plain export restored here) of the same VIN prefix.
fn same_vehicle(o: &AccountCar, c: &AccountCar) -> bool {
    (c.vin_tag.is_some() && o.vin_tag == c.vin_tag)
        || (o.vin_tag.is_none() && o.vin_prefix.is_some() && o.vin_prefix == c.vin_prefix)
}

impl<S: Sink> Service<S> {
    /// Builds nothing that talks to the network.
    pub fn new(data: &Path, vault: Arc<Vault>, sink: Arc<S>, opts: Options) -> Service<S> {
        Service {
            inner: Arc::new(Inner {
                store: Store::new(data, vault),
                sink,
                opts: std::sync::RwLock::new(opts),
                tasks: Mutex::new(HashMap::new()),
                sign_ins: Mutex::new(HashMap::new()),
                clients: AtomicUsize::new(0),
            }),
        }
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    fn opts(&self) -> Options {
        self.inner.opts.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The cadence the pollers use now.
    pub fn cadence(&self) -> Cadence {
        self.opts().cadence
    }

    /// A new proxy or cadence (a settings change): every running poller starts again with it, on a new client (the
    /// proxy is part of the connection). Accounts that are not running stay so.
    pub fn reconfigure(&self, proxy: Option<Proxy>, cadence: Cadence) {
        {
            let mut o = self.inner.opts.write().unwrap_or_else(|p| p.into_inner());
            if o.proxy == proxy && o.cadence == cadence {
                return;
            }
            o.proxy = proxy;
            o.cadence = cadence;
        }
        let running: Vec<String> = lock(&self.inner.tasks).keys().cloned().collect();
        for id in running {
            if let Err(e) = self.spawn(&id, None) {
                tracing::warn!(account = %id, error = %e, "a Tesla account could not be started again");
            }
        }
    }

    /// Sign-ins started and not finished or run out yet.
    pub fn open_sign_ins(&self, now_ms: u64) -> usize {
        let mut open = lock(&self.inner.sign_ins);
        open.retain(|_, (_, s)| s.expires_ms() >= now_ms);
        open.len()
    }

    /// Whether a poller runs for the account.
    pub fn running(&self, id: &str) -> bool {
        lock(&self.inner.tasks).contains_key(id)
    }

    /// Starts a poller for every stored account (call inside the server's runtime). With no account: nothing.
    pub fn start(&self) {
        for id in self.inner.store.ids() {
            if let Err(e) = self.spawn(&id, None) {
                tracing::warn!(account = %id, error = %e, "a Tesla account could not be started");
            }
        }
    }

    /// Stops every poller at once. A token refresh under way still stores what Tesla answers while the runtime lives:
    /// before the process ends or another server takes the data, [`Service::stop_and_settle`].
    pub fn stop(&self) {
        for (_, t) in lock(&self.inner.tasks).drain() {
            t.join.abort();
        }
    }

    /// Stops every poller (shutdown, or before a move switches servers) and waits, `wait` at most, for a token refresh
    /// under way: its answer holds the only refresh token Tesla still takes. New tokens whose save failed are tried
    /// once more. `false`: one was still out after `wait`, or could not be stored.
    pub async fn stop_and_settle(&self, wait: Duration) -> bool {
        let tasks: Vec<Task> = lock(&self.inner.tasks).drain().map(|(_, t)| t).collect();
        for t in &tasks {
            t.join.abort();
        }
        let store = &self.inner.store;
        let settled = async {
            // (ended first: one in the middle of a step may send its refresh just now)
            for t in tasks {
                let _ = t.join.await;
            }
            let mut ok = true;
            for (id, renewal) in store.renewals() {
                let _turn = renewal.turn.clone().lock_owned().await;
                ok &= !matches!(store.save_unsaved(&renewal, &id), Some(Err(_)));
            }
            ok
        };
        tokio::time::timeout(wait, settled).await.unwrap_or(false)
    }

    /// Clients built so far: 0 means this server has not made a single connection to Tesla.
    pub fn clients_built(&self) -> usize {
        self.inner.clients.load(Ordering::Relaxed)
    }

    fn client(&self, region: Region) -> Result<Arc<Http>, ServiceError> {
        let opts = self.opts();
        let http = Http::new((opts.endpoints)(region), opts.proxy).map_err(ServiceError::Http)?;
        self.inner.clients.fetch_add(1, Ordering::Relaxed);
        Ok(Arc::new(http))
    }

    fn spawn(&self, id: &str, http: Option<Arc<Http>>) -> Result<(), ServiceError> {
        let account = self.inner.store.get(id)?;
        let http = match http {
            Some(h) => h,
            None => self.client(account.region)?,
        };
        let opts = self.opts();
        let streamer = WsStreamer { http: http.clone(), timing: opts.stream };
        // the asks waiting for the poller this one replaces go on with this one
        let pulls = lock(&self.inner.tasks).get(id).map(|t| t.pulls.clone()).unwrap_or_default();
        let poller = Poller::new(
            self.inner.store.clone(),
            id,
            Client::new(http),
            self.inner.sink.clone(),
            streamer,
            opts.cadence,
        )?
        .with_pulls(pulls.clone());
        let wake = Arc::new(Notify::new());
        let status = Arc::new(Mutex::new(Some(poller.status())));
        let join = tokio::spawn(poller.run(SystemClock, wake.clone(), status.clone()));
        if let Some(old) = lock(&self.inner.tasks).insert(id.to_string(), Task { wake, status, pulls, join }) {
            old.join.abort();
        }
        Ok(())
    }

    /// An admin's "Pull now" of `vehicle` (`tv1`) of account `id`: read now, without waking the car, or with `wake`
    /// ("Wake and read") woken first when it sleeps. Done by the account's poller between its own requests
    /// ([`pull`]): the answer now (`Done`: the last pull's outcome within [`MIN_PULL_GAP_MS`], or busy), or one to
    /// wait for; with whether this ask started a pull or turned one not started into a wake (false: it joined one
    /// already asked for, or was answered at once; see [`PullDesk::ask_started`]). `NotReading`: the account is
    /// paused or needs a new sign-in, no poller runs for it, or the vehicle is not matched to a car here.
    pub fn pull(&self, id: &str, vehicle: &str, wake: bool, now_ms: u64) -> Result<(Ticket, bool), ServiceError> {
        let a = self.inner.store.get(id)?;
        let c = a.cars.iter().find(|c| c.vehicle == vehicle).ok_or(ServiceError::NoSuchVehicle)?;
        if !matches!(c.matched, Some(Match::Car { .. })) || a.paused || a.state == AccountState::SignInNeeded {
            return Err(ServiceError::NotReading);
        }
        let desk = lock(&self.inner.tasks).get(id).map(|t| t.pulls.clone()).ok_or(ServiceError::NotReading)?;
        let (ticket, started) = desk.ask_started(vehicle, wake, now_ms);
        if matches!(ticket, Ticket::Waiting(_)) {
            self.wake(id);
        }
        Ok((ticket, started))
    }

    fn wake(&self, id: &str) {
        if let Some(t) = lock(&self.inner.tasks).get(id) {
            t.wake.notify_one();
        }
    }

    /// Every host the stored accounts may connect to (empty when there is no account).
    pub fn hosts(&self) -> Vec<String> {
        let opts = self.opts();
        let mut h: Vec<String> = self
            .accounts()
            .iter()
            .flat_map(|a| {
                let e = (opts.endpoints)(a.region);
                let mut h = e.hosts();
                if opts.cadence.invoices {
                    h.extend(e.invoice_hosts());
                }
                h
            })
            .collect();
        h.sort();
        h.dedup();
        h
    }

    pub fn accounts(&self) -> Vec<Account> {
        self.inner.store.list()
    }

    /// How far an account's Supercharger invoices are read (saved by its poller after each request).
    pub fn invoice_progress(&self, id: &str) -> Result<invoices::Progress, ServiceError> {
        Ok(self.inner.store.invoice_progress(id)?)
    }

    /// Whether an account's region has a host for the charging history (China has none).
    pub fn invoices_available(&self, region: Region) -> bool {
        (self.opts().endpoints)(region).ownership.is_some()
    }

    pub fn account(&self, id: &str) -> Result<Account, ServiceError> {
        Ok(self.inner.store.get(id)?)
    }

    /// What each running poller is doing.
    pub fn status(&self) -> Vec<AccountStatus> {
        let tasks = lock(&self.inner.tasks);
        let mut out: Vec<AccountStatus> = tasks.values().filter_map(|t| lock(&t.status).clone()).collect();
        out.sort_by(|a, b| a.account.cmp(&b.account));
        out
    }

    /// Adds an account from a refresh token made elsewhere: refreshed once at once (which checks it and rotates
    /// it; the other app's copy stops working within a day), then the vehicle list is read. Goes on to its end when the
    /// caller goes away.
    pub async fn add_with_refresh_token(
        &self,
        label: &str,
        region: Region,
        refresh_token: Secret,
        now_ms: u64,
    ) -> Result<Account, ServiceError> {
        if refresh_token.is_empty() || refresh_token.expose().len() > 8192 {
            return Err(ServiceError::Auth(AuthError::Refused));
        }
        let http = self.client(region)?;
        let (me, label) = (self.clone(), label.to_string());
        to_the_end(async move {
            let tokens = auth::refresh(&http, &refresh_token).await.map_err(ServiceError::Auth)?;
            let refresh = tokens.refresh.clone().unwrap_or(refresh_token);
            me.add(&label, region, Redirect::default(), tokens, refresh, http, now_ms).await
        })
        .await
    }

    /// Starts a sign-in: the address of Tesla's page to open in the browser.
    pub fn sign_in_start(
        &self,
        region: Region,
        redirect: Redirect,
        now_ms: u64,
    ) -> Result<SignInStarted, ServiceError> {
        let mut open = lock(&self.inner.sign_ins);
        open.retain(|_, (_, s)| s.expires_ms() >= now_ms);
        if open.len() >= MAX_SIGN_INS {
            return Err(ServiceError::TooManySignIns);
        }
        let e = (self.opts().endpoints)(region);
        let (s, url) = SignIn::start(&e, redirect, now_ms).map_err(ServiceError::Auth)?;
        let mut idb = [0u8; 12];
        getrandom::fill(&mut idb).map_err(|_| ServiceError::Auth(AuthError::BadAnswer))?;
        let id = format!("si_{}", hex::encode(idb));
        let expires_ms = s.expires_ms();
        open.insert(id.clone(), (region, s));
        Ok(SignInStarted { id, url, expires_ms })
    }

    /// Finishes a sign-in with the pasted callback address. A sign-in is used once. Goes on to its end when the
    /// caller goes away.
    pub async fn sign_in_finish(
        &self,
        id: &str,
        pasted: &str,
        label: &str,
        now_ms: u64,
    ) -> Result<Account, ServiceError> {
        let (region, mut s) = {
            let mut open = lock(&self.inner.sign_ins);
            let Some((region, s)) = open.get(id) else { return Err(ServiceError::NoSuchSignIn) };
            let e = (self.opts().endpoints)(*region);
            // A bad paste leaves the sign-in open for another try; a good one takes it.
            s.code_from(&e, pasted, now_ms).map_err(ServiceError::Auth)?;
            open.remove(id).ok_or(ServiceError::NoSuchSignIn)?
        };
        let http = self.client(region)?;
        let code = s.code_from(http.endpoints(), pasted, now_ms).map_err(ServiceError::Auth)?;
        let (me, label) = (self.clone(), label.to_string());
        to_the_end(async move {
            let tokens = s.finish(&http, &code).await.map_err(ServiceError::Auth)?;
            let Some(refresh) = tokens.refresh.clone() else {
                return Err(ServiceError::Auth(AuthError::BadAnswer));
            };
            me.add(&label, region, s.redirect, tokens, refresh, http, now_ms).await
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn add(
        &self,
        label: &str,
        region: Region,
        redirect: Redirect,
        tokens: Tokens,
        refresh: Secret,
        http: Arc<Http>,
        now_ms: u64,
    ) -> Result<Account, ServiceError> {
        let store = &self.inner.store;
        let creds = Credentials {
            refresh,
            access: Some(tokens.access.clone()),
            access_expires_ms: now_ms + tokens.expires_in_s * 1000,
        };
        // Stored first: the refresh token it replaced is spent.
        let account = store.add(
            Account {
                id: String::new(),
                label: clean_label(label),
                region,
                redirect,
                added_ms: now_ms,
                version: 0,
                paused: false,
                location: Location::default(),
                state: AccountState::Checking,
                last_ok_ms: None,
                last_error: None,
                cars: Vec::new(),
            },
            &creds,
        )?;
        let client = Client::new(http.clone());
        let list = match client.products(&tokens.access).await {
            Ok(l) => l,
            Err(e) => {
                let _ = store.remove(&account.id);
                return Err(ServiceError::Api(e));
            }
        };
        let mut cars = poller::account_cars(&list, store);
        let others: Vec<Account> = store.list().into_iter().filter(|a| a.id != account.id).collect();
        let on = |a: &Account, c: &AccountCar| a.cars.iter().any(|o| same_vehicle(o, c));
        if !cars.is_empty() && cars.iter().all(|c| others.iter().any(|a| on(a, c))) {
            // every car is on another account here. When that is the one account Tesla stopped taking the sign-in of,
            // this is its new sign-in; an account that works keeps its tokens (give it its token instead)
            let holders: Vec<&Account> = others.iter().filter(|a| cars.iter().any(|c| on(a, c))).collect();
            let r = match holders.as_slice() {
                [a] if a.state == AccountState::SignInNeeded && a.region == region => {
                    self.take_tokens(&a.id, creds, Some(redirect), http)
                }
                _ => Err(ServiceError::AccountExists),
            };
            let _ = store.remove(&account.id);
            return r;
        }
        // a vehicle whose whole VIN is that of exactly one car here (a car no other account's vehicle is matched to,
        // and not a vehicle an admin left out on another account) is matched to it at once; the others wait for an
        // admin. The other accounts are read again under the store's lock, so a poller matching the same vehicle
        // meanwhile is seen.
        let fresh = poller::fresh_matches(&[], &list, self.inner.sink.as_ref());
        let (account, auto) = store.update_with_others(&account.id, None, |a, _, others| {
            let mut elsewhere = poller::elsewhere(others);
            let auto = poller::auto_match_new(&mut cars, &fresh, &mut elsewhere);
            a.cars = cars;
            a.state = AccountState::Ok;
            a.last_ok_ms = Some(now_ms);
            auto
        })?;
        tracing::info!(account = %account.id, cars = account.cars.len(), auto = auto.len(), "tesla account added");
        for v in &auto {
            if let Some(c) = account.cars.iter().find(|c| &c.vehicle == v) {
                self.inner.sink.auto_matched(&account, c);
            }
        }
        self.spawn(&account.id, Some(http))?;
        Ok(account)
    }

    /// Stores an account's new tokens (whatever its version is now: the old ones are spent) and reads its cars with
    /// them. `redirect`: how it was signed in, when it was.
    fn take_tokens(
        &self,
        id: &str,
        creds: Credentials,
        redirect: Option<Redirect>,
        http: Arc<Http>,
    ) -> Result<Account, ServiceError> {
        let (a, ()) = self.inner.store.update(id, None, |a, c| {
            *c = creds;
            a.redirect = redirect.unwrap_or(a.redirect);
            a.state = AccountState::Ok;
            a.last_error = None;
        })?;
        if self.running(id) {
            self.wake(id);
        } else {
            self.spawn(id, Some(http))?;
        }
        tracing::info!(account = %id, "a Tesla account has new tokens");
        Ok(a)
    }

    /// Whether `list`, the vehicles a token gives, is of another Tesla account than the one with `cars`: neither is
    /// empty and they have no vehicle in common.
    fn of_another(&self, cars: &[AccountCar], list: &[Vehicle]) -> bool {
        let given = poller::account_cars(list, &self.inner.store);
        let known = |g: &AccountCar| cars.iter().any(|c| c.tesla_id == g.tesla_id || same_vehicle(c, g));
        !cars.is_empty() && !given.is_empty() && !given.iter().any(known)
    }

    /// A new refresh token for an account (after `sign_in_needed`): checked by one refresh, and by the vehicles it
    /// gives (a token of another Tesla account is not taken), before it is stored. Goes on to its end when the caller
    /// goes away.
    pub async fn replace_token(
        &self,
        id: &str,
        version: u64,
        refresh_token: Secret,
        now_ms: u64,
    ) -> Result<Account, ServiceError> {
        let account = self.inner.store.get(id)?;
        if account.version != version {
            return Err(ServiceError::Stale);
        }
        let http = self.client(account.region)?;
        let (me, id) = (self.clone(), id.to_string());
        to_the_end(async move {
            let tokens = auth::refresh(&http, &refresh_token).await.map_err(ServiceError::Auth)?;
            // (vehicles that can't be read now tell nothing: the token is taken, as Tesla took it)
            if let Ok(list) = Client::new(http.clone()).products(&tokens.access).await
                && me.of_another(&account.cars, &list)
            {
                return Err(ServiceError::OtherAccount);
            }
            let creds = Credentials {
                refresh: tokens.refresh.clone().unwrap_or(refresh_token),
                access: Some(tokens.access),
                access_expires_ms: now_ms + tokens.expires_in_s * 1000,
            };
            me.take_tokens(&id, creds, None, http)
        })
        .await
    }

    pub fn update(&self, id: &str, version: u64, change: Change) -> Result<Account, ServiceError> {
        let (a, ()) = self.inner.store.update(id, Some(version), |a, _| {
            if let Some(l) = &change.label {
                a.label = clean_label(l);
            }
            if let Some(p) = change.paused {
                a.paused = p;
                if !p && a.state == AccountState::Paused {
                    a.state = AccountState::Ok;
                }
            }
            if let Some(l) = change.location {
                a.location = l;
            }
        })?;
        self.wake(id);
        Ok(a)
    }

    /// Says which car each vehicle is. A car may be matched to one Tesla vehicle only.
    pub fn set_matches(
        &self,
        id: &str,
        version: u64,
        matches: &[(String, Option<Match>)],
    ) -> Result<Account, ServiceError> {
        let store = &self.inner.store;
        let account = store.get(id)?;
        if account.version != version {
            return Err(ServiceError::Stale);
        }
        let mut taken: Vec<model::CarId> = store
            .list()
            .into_iter()
            .filter(|a| a.id != id)
            .flat_map(|a| a.cars.into_iter())
            .filter_map(|c| match c.matched {
                Some(Match::Car { car }) => Some(car),
                _ => None,
            })
            .collect();
        let changing: Vec<&str> = matches.iter().map(|(v, _)| v.as_str()).collect();
        taken.extend(account.cars.iter().filter(|c| !changing.contains(&c.vehicle.as_str())).filter_map(|c| {
            match c.matched {
                Some(Match::Car { car }) => Some(car),
                _ => None,
            }
        }));
        for (v, m) in matches {
            if !account.cars.iter().any(|c| &c.vehicle == v) {
                return Err(ServiceError::NoSuchVehicle);
            }
            if let Some(Match::Car { car }) = m {
                if taken.contains(car) {
                    return Err(ServiceError::CarTaken);
                }
                taken.push(*car);
            }
        }
        // a new car chosen for a vehicle that was not waiting for one: another than any made for it before
        for c in account.cars.iter().filter(|c| c.matched != Some(Match::New)) {
            if matches.iter().any(|(v, m)| v == &c.vehicle && *m == Some(Match::New)) {
                self.inner.sink.new_car_done(&store::new_car_ask(id, account.added_ms, &c.vehicle));
            }
        }
        let (a, ()) = store.update(id, Some(version), |a, _| {
            for (v, m) in matches {
                if let Some(c) = a.cars.iter_mut().find(|c| &c.vehicle == v) {
                    c.matched = *m;
                }
            }
        })?;
        // a vehicle moved off a car: the whole VIN it reported is no longer counted for that car
        let after: Vec<(&str, Option<Match>)> = a.cars.iter().map(|c| (c.vehicle.as_str(), c.matched)).collect();
        for car in store::lost_matches(account.cars.iter().map(|c| (c.vehicle.as_str(), c.matched)), &after) {
            self.inner.sink.unmatched(car);
        }
        self.wake(id);
        Ok(a)
    }

    /// Forgets the account at once (its sealed file and tokens). History already stored stays.
    pub fn remove(&self, id: &str) -> Result<(), ServiceError> {
        let before = self.inner.store.get(id).map(|a| a.cars).unwrap_or_default();
        self.inner.store.remove(id)?;
        for car in store::lost_matches(before.iter().map(|c| (c.vehicle.as_str(), c.matched)), &[]) {
            self.inner.sink.unmatched(car);
        }
        if let Some(t) = lock(&self.inner.tasks).remove(id) {
            t.join.abort();
        }
        // its ring of what came in goes with it: a new account may take the same id
        model::feed::forget(&format!("tesla:{id}"));
        tracing::info!(account = %id, "tesla account removed");
        Ok(())
    }
}
