//! One task per account that reads TeslaFi's polls of the car, politely, and never asks for anything else.
//!
//! | Mode | When | Reads |
//! |---|---|---|
//! | `off` | account paused, the token refused, no car matched yet (after the first look) | none |
//! | `driving` / `charging` | TeslaFi's last poll says so | the latest poll every 60 s (`often`: 15 s; `gentle`: 2 min) |
//! | `idle` | awake, parked | every 3 min (`often`: 1 min; `gentle`: 5 min) |
//! | `asleep` | TeslaFi says the car sleeps (or is offline) | every 10 min (`often`: 3 min; `gentle`: 20 min) |
//! | `backoff` | errors, TeslaFi's wait | 429: TeslaFi's wait (at least 60 s, else 5 min); others: 60 s doubling to 15 min |
//!
//! The waits are the [`Pace`] an admin chooses (`normal` above). `often` reads about as often as TeslaFi itself polls
//! the car while it drives or charges (TeslaFi's data changes no faster, so reading faster would only repeat it).
//! The pace never slows because SMO or the Tesla API is live for the car: every input keeps reading. This server sets no daily limit of its own: at most one request every 10 s per account, one at a
//! time, the checks of a token included (their requests are written into the pacing). TeslaFi does the limiting, and
//! its 429 is waited out as it asks; each new such wait is handed to the [`Sink`] ([`Sink::rate_limited`]) so the
//! admins are told, and the status says until when ([`AccountStatus::rate_limited_until_ms`]). The day's count
//! (`polls_today`, from midnight UTC) is kept only to be shown. TeslaFi's own poll time is the time of the data, and
//! a poll already handed on (the same `data_id`) is not handed on again.
//! A refused token stops the account until an admin gives a new one. The back-off, TeslaFi's wait and the day's
//! count are saved with the account, so a restart does not start asking again early.
//!
//! An admin's "Pull now" ([`tesla::pull`], [`crate::Service::pull`]) makes the next read of TeslaFi's latest poll due
//! at once: still after the 10 s gap since the last request, never during a back-off or TeslaFi's wait (then it is
//! answered `rate_limited` or `busy`), and the data is only as fresh as TeslaFi's own last poll of the car.

use crate::api::{Feed, FeedError, Read};
use crate::store::{
    Account, AccountCar, AccountState, ErrorInfo, Match, Pacing, Store, StoreError, car_of, next_vehicle,
};
use import::teslafi::CarState as FiState;
use import::teslafi::feed::{self, FeedPoll};
use model::{CarId, Sample};
use serde::Serialize;
use std::sync::Arc;
pub use tesla::{ApiFact, ApiState, Clock, NewCar, SinkError, SystemClock};
use tesla::{FullVin, PullOutcome, PullState, Secret};

/// The longest wait taken from TeslaFi's `retry-after`.
pub const MAX_WAIT_MS: u64 = 3_600_000;

/// The one key of an account's pulls (its polls are of one car at a time).
pub const PULL_KEY: &str = "teslafi";

/// A poll dated further ahead of the server's clock than this (ms) has a time that is none: more than a wall time read
/// in the wrong zone can be.
const AHEAD_MOST_MS: u64 = 26 * 3_600_000;

/// What a pull of an account that is not read is told.
const NOT_READING: &str = "The account is paused, its token was refused, or no car of it is matched: it is not read.";

/// Where the poller's data goes (the engine implements it).
pub trait Sink: Send + Sync + 'static {
    /// Makes a car for a TeslaFi car the admin chose to add as new.
    fn new_car(&self, car: &NewCar) -> Result<CarId, SinkError>;
    /// [`Sink::new_car`] for the choice `ask` names ([`tesla::store::new_car_ask`]): asked again with it (the match
    /// could not be saved, or the server stopped before it was) it gives the car made then, never a second one.
    fn new_car_for(&self, _ask: &str, car: &NewCar) -> Result<CarId, SinkError> {
        self.new_car(car)
    }
    /// The match to the car made for `ask` is saved, or an admin chooses a new car anew: the next ask makes another.
    fn new_car_done(&self, _ask: &str) {}
    /// Samples (by time) and what TeslaFi said about the car's state.
    fn points(&self, car: CarId, samples: &[Sample], facts: &[ApiFact]) -> Result<(), SinkError>;
    /// The values no CAN message carries, as a new poll (TeslaFi's time `at_ms`) gave them; only when it gave some.
    fn off_can(&self, car: CarId, at_ms: u64, values: &model::OffCan) -> Result<(), SinkError>;
    /// The account's state changed (for an audit entry or a notice).
    fn account_changed(&self, _account: &Account) {}
    /// TeslaFi started limiting the account's requests (a 429 after none): nothing is asked before `until_ms`. Once per
    /// episode; a 429 during one only moves the end (in the status).
    fn rate_limited(&self, _account: &Account, _until_ms: u64) {}
    /// The one car here whose whole VIN is known to be `vin` (none: no such car, or more than one). A TeslaFi car seen
    /// for the first time with that VIN is matched to it at once ([`tesla::store::Elsewhere::auto_match`]); a VIN
    /// prefix alone never is.
    fn car_for_vin(&self, _vin: &FullVin) -> Option<CarId> {
        None
    }
    /// A TeslaFi car matched to `car` (by an admin, by its VIN, or as a new car) has this whole VIN: the car keeps it
    /// (as a keyed tag, never the VIN), so a vehicle of that VIN another source sees first is matched to it at once
    /// ([`Sink::car_for_vin`]). Told once per car and run.
    fn whole_vin(&self, _car: CarId, _vin: &FullVin) {}
    /// A TeslaFi car is no longer matched to `car` (an admin matched it to another car, unmatched or left it out, or
    /// its account was removed): the whole VINs vehicles reported for `car` are no longer counted for it
    /// ([`Sink::whole_vin`]), so a match an admin got wrong does not leave the car marked with another car's VIN.
    fn unmatched(&self, _car: CarId) {}
    /// A TeslaFi car seen for the first time was matched to its car by its whole VIN (for an audit entry in the
    /// server's name). `account` is the account as saved with the match.
    fn auto_matched(&self, _account: &Account, _vehicle: &AccountCar) {}
    /// Charges with a cost from TeslaFi's log ([`crate::costs`]): kept, one per key. Returns how many were new.
    fn invoices(&self, _found: &[tesla::invoices::Found]) -> Result<u64, SinkError> {
        Ok(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    Asleep,
    Idle,
    Charging,
    Driving,
    Backoff,
}

/// The timing, ms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cadence {
    pub driving_ms: u64,
    pub charging_ms: u64,
    pub idle_ms: u64,
    pub asleep_ms: u64,
    pub min_gap_ms: u64,
    pub backoff_first_ms: u64,
    pub backoff_max_ms: u64,
    pub rate_limit_min_ms: u64,
    pub rate_limit_default_ms: u64,
    /// Two looks at the same state this close together make one span.
    pub fact_join_ms: u64,
    /// Read the costs TeslaFi lists for its charges ([`crate::costs`]): off until an admin turns them on.
    pub invoices: bool,
    pub invoice_check_ms: u64,
    pub invoice_after_charge_ms: u64,
    pub invoice_error_first_ms: u64,
    pub invoice_error_max_ms: u64,
}

impl Cadence {
    /// How far apart two looks at the same state may be and still make one span: [`Cadence::fact_join_ms`], or one
    /// and a half of the slowest read when that is slower (looks further apart than the join would all be
    /// zero-length, and the car would never be recorded asleep or online between them).
    pub fn join_ms(&self) -> u64 {
        let slowest = [self.asleep_ms, self.idle_ms, self.charging_ms, self.driving_ms].into_iter().max().unwrap_or(0);
        self.fact_join_ms.max(slowest.saturating_add(slowest / 2))
    }
}

impl Default for Cadence {
    fn default() -> Self {
        Cadence {
            driving_ms: 60_000,
            charging_ms: 60_000,
            idle_ms: 3 * 60_000,
            asleep_ms: 10 * 60_000,
            min_gap_ms: 10_000,
            backoff_first_ms: 60_000,
            backoff_max_ms: 15 * 60_000,
            rate_limit_min_ms: 60_000,
            rate_limit_default_ms: 5 * 60_000,
            fact_join_ms: 15 * 60_000,
            invoices: false,
            invoice_check_ms: 24 * 3_600_000,
            invoice_after_charge_ms: 30 * 60_000,
            invoice_error_first_ms: 30 * 60_000,
            invoice_error_max_ms: 24 * 3_600_000,
        }
    }
}

/// How often TeslaFi is read, as an admin chooses it (`/integrations/teslafi` `poll`). The gap between requests,
/// TeslaFi's `retry-after` and the back-off on errors stay as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Pace {
    /// As often as TeslaFi refreshes its data: driving or charging every 15 s, awake 1 min, asleep 3 min.
    Often,
    #[default]
    Normal,
    /// Fewer requests: driving or charging every 2 min, awake 5 min, asleep 20 min.
    Gentle,
}

impl Pace {
    pub const ALL: [Pace; 3] = [Pace::Often, Pace::Normal, Pace::Gentle];

    pub fn word(self) -> &'static str {
        match self {
            Pace::Often => "often",
            Pace::Normal => "normal",
            Pace::Gentle => "gentle",
        }
    }

    pub fn parse(s: &str) -> Option<Pace> {
        Pace::ALL.into_iter().find(|p| p.word() == s)
    }

    /// The cadence of this pace.
    pub fn cadence(self) -> Cadence {
        let n = Cadence::default();
        match self {
            Pace::Normal => n,
            Pace::Often => {
                Cadence { driving_ms: 15_000, charging_ms: 15_000, idle_ms: 60_000, asleep_ms: 3 * 60_000, ..n }
            }
            Pace::Gentle => {
                Cadence { driving_ms: 120_000, charging_ms: 120_000, idle_ms: 5 * 60_000, asleep_ms: 20 * 60_000, ..n }
            }
        }
    }
}

/// One account's polling, for the status page.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountStatus {
    pub account: String,
    pub state: AccountState,
    pub mode: Mode,
    /// The car TeslaFi's polls are of now (`fv1`), when known.
    pub vehicle: Option<String>,
    pub car: Option<CarId>,
    /// TeslaFi's word for what the car does (`Driving`, `Sleeping`...).
    pub car_state: Option<String>,
    /// Requests made since midnight UTC: information only (no cap).
    pub polls_today: u64,
    /// TeslaFi is limiting the account's requests (it answered 429): nothing is asked before this.
    pub rate_limited_until_ms: Option<u64>,
    pub last_request_ms: Option<u64>,
    pub next_request_ms: Option<u64>,
    /// TeslaFi's time of the newest poll handed on (the time of its data from the car, not of this server's read).
    pub last_data_ms: Option<u64>,
    /// When this server last read a poll TeslaFi had not given before (this server's clock).
    pub last_new_ms: Option<u64>,
    /// How far before the moment they were read (after it: below 0) TeslaFi's two newest new polls were dated, when
    /// both were dated as far within a few minutes ([`crate::health`]: a zone read wrong shifts every poll alike; data
    /// that is just old does not keep a steady distance from the clock).
    pub steady_offset_ms: Option<i64>,
    /// TeslaFi's newest poll says the car is awake (driving, charging or parked awake), not asleep or offline.
    pub awake: bool,
    pub last_ok_ms: Option<u64>,
    pub last_error: Option<ErrorInfo>,
    /// The TLS version of the last connection (`1.3`, or `1.2` when TeslaFi's host offered no 1.3).
    pub tls: Option<&'static str>,
}

fn err(code: &str, message: impl Into<String>, at_ms: u64) -> ErrorInfo {
    ErrorInfo { code: code.to_string(), message: message.into(), at_ms }
}

/// The poller of one account.
pub struct Poller<F: Feed, S: Sink> {
    id: String,
    store: Store,
    feed: F,
    sink: Arc<S>,
    cadence: Cadence,
    default_tz: chrono_tz::Tz,
    tls: Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
    account: Account,
    token: Secret,
    generation: u64,
    pacing: Pacing,
    saved_pacing: Pacing,
    mode: Mode,
    next_ms: u64,
    /// The car the polls are of now (index into the account's cars).
    current: Option<String>,
    car_state: Option<String>,
    last_seen: Option<(u64, ApiState)>,
    last_ok_ms: Option<u64>,
    last_error: Option<ErrorInfo>,
    last_ok_written_ms: u64,
    now_ms: u64,
    /// The account has no car yet and its latest poll named none: the next read asks for the last poll awake.
    last_good_due: bool,
    /// The last poll awake was asked for once by this poller: not again (the latest polls name the car once TeslaFi
    /// knows it).
    last_good_asked: bool,
    /// The newest new poll read: TeslaFi's time of it, and how far before the moment it was read it was dated.
    last_offset: Option<(u64, i64)>,
    /// See [`AccountStatus::steady_offset_ms`].
    steady_offset_ms: Option<i64>,
    /// The admins' pulls ([`tesla::pull`]).
    pulls: tesla::PullDesk,
    /// The car (vehicle, car) whose whole VIN was handed to the sink ([`Sink::whole_vin`]) in this run.
    vin_noted: Option<(String, CarId)>,
}

impl<F: Feed, S: Sink> Poller<F, S> {
    pub fn new(
        store: Store,
        id: &str,
        feed: F,
        sink: Arc<S>,
        cadence: Cadence,
        default_tz: chrono_tz::Tz,
    ) -> Result<Self, StoreError> {
        let generation = store.generation();
        let account = store.get(id)?;
        let token = store.token(id)?;
        let pacing = match store.pacing(id) {
            Ok(p) => p,
            Err(StoreError::NotFound) => return Err(StoreError::NotFound),
            Err(_) => Pacing::default(),
        };
        let mut pacing = pacing;
        // the wait until midnight of the daily cap older servers kept: not a wait any more
        if account.last_error.as_ref().is_some_and(|e| e.code == "daily_cap") {
            pacing.backoff_until_ms = 0;
        }
        let current = (account.cars.len() == 1).then(|| account.cars[0].vehicle.clone());
        Ok(Poller {
            id: id.to_string(),
            store,
            feed,
            sink,
            cadence,
            default_tz,
            tls: Arc::new(|| None),
            last_ok_ms: account.last_ok_ms,
            last_error: account.last_error.clone(),
            account,
            token,
            generation,
            saved_pacing: pacing.clone(),
            pacing,
            mode: Mode::Asleep,
            next_ms: 0,
            current,
            car_state: None,
            last_seen: None,
            last_ok_written_ms: 0,
            now_ms: 0,
            last_good_due: false,
            last_good_asked: false,
            last_offset: None,
            steady_offset_ms: None,
            pulls: tesla::PullDesk::default(),
            vin_noted: None,
        })
    }

    /// Where the status's TLS version comes from (the real client's last connection).
    pub fn with_tls(mut self, tls: Arc<dyn Fn() -> Option<&'static str> + Send + Sync>) -> Self {
        self.tls = tls;
        self
    }

    /// Takes the admins' pulls from `pulls` (the service's desk of this account).
    pub fn with_pulls(mut self, pulls: tesla::PullDesk) -> Self {
        self.pulls = pulls;
        self
    }

    /// The desk this poller takes pulls from.
    pub fn pulls(&self) -> tesla::PullDesk {
        self.pulls.clone()
    }

    /// What a pull is told while the account waits (after errors, or TeslaFi's 429).
    fn waiting_outcome(&self, now_ms: u64) -> PullOutcome {
        if self.pacing.rate_limited_until_ms > now_ms {
            let why = "TeslaFi is limiting this account's requests: nothing is asked before its wait ends.";
            let mut o = PullOutcome::new(PullState::RateLimited, now_ms, false).said("rate_limited", why);
            o.until_ms = Some(self.pacing.rate_limited_until_ms);
            return o;
        }
        let why = self.last_error.as_ref().map_or(String::new(), |e| format!(" ({})", e.message));
        let mut o = PullOutcome::new(PullState::Busy, now_ms, false)
            .said("waiting", format!("The account waits after an error{why} before it asks TeslaFi again."));
        o.until_ms = Some(self.pacing.backoff_until_ms);
        o
    }

    /// What a pull is told after its read: TeslaFi's newest poll (its own time), or what went wrong.
    fn pull_outcome(&self, now_ms: u64, ok: bool) -> PullOutcome {
        if !ok {
            if self.pacing.rate_limited_until_ms > now_ms {
                return self.waiting_outcome(now_ms);
            }
            let (code, message) = self
                .last_error
                .as_ref()
                .map_or(("teslafi_error", "TeslaFi could not be asked."), |e| (e.code.as_str(), e.message.as_str()));
            let mut o = PullOutcome::new(PullState::Failed, now_ms, false).said(code, message);
            o.until_ms = (self.pacing.backoff_until_ms > now_ms).then_some(self.pacing.backoff_until_ms);
            return o;
        }
        if let Some(e) = self.last_error.as_ref().filter(|e| e.at_ms == now_ms) {
            return PullOutcome::new(PullState::Failed, now_ms, false).said(&e.code, e.message.clone());
        }
        let mut o = PullOutcome::new(PullState::Read, now_ms, false);
        o.car_state = self.car_state.clone();
        o.data_ms = self.pacing.last_poll_ms;
        if self.pacing.last_new_ms == Some(now_ms) {
            o.code = Some("new_poll".into());
        } else {
            o.code = Some("same_poll".into());
            o.message = Some("TeslaFi has no newer poll of the car than the one read before.".into());
        }
        o
    }

    fn car_of(&self, vehicle: &str) -> Option<&AccountCar> {
        self.account.cars.iter().find(|c| c.vehicle == vehicle)
    }

    fn matched(&self) -> Option<CarId> {
        let v = self.current.as_deref()?;
        match self.car_of(v)?.matched {
            Some(Match::Car { car }) => Some(car),
            _ => None,
        }
    }

    fn idle(&self) -> bool {
        self.account.paused || (self.account.state == AccountState::Refused && self.pacing.refused_sure)
    }

    pub fn status(&self) -> AccountStatus {
        let mode = if self.idle() {
            Mode::Off
        } else if self.now_ms < self.pacing.backoff_until_ms {
            Mode::Backoff
        } else {
            self.mode
        };
        AccountStatus {
            account: self.id.clone(),
            state: self.account.state,
            mode,
            vehicle: self.current.clone(),
            car: self.matched(),
            car_state: self.car_state.clone(),
            polls_today: self.pacing.polls_today,
            rate_limited_until_ms: (self.pacing.rate_limited_until_ms > self.now_ms)
                .then_some(self.pacing.rate_limited_until_ms),
            last_request_ms: self.pacing.last_request_ms,
            next_request_ms: match mode {
                Mode::Off => None,
                Mode::Backoff => Some(self.pacing.backoff_until_ms),
                _ => Some(self.next_ms.max(self.pacing.backoff_until_ms)),
            },
            last_data_ms: self.pacing.last_poll_ms,
            last_new_ms: self.pacing.last_new_ms,
            steady_offset_ms: self.steady_offset_ms,
            awake: matches!(self.mode, Mode::Driving | Mode::Charging | Mode::Idle),
            last_ok_ms: self.last_ok_ms,
            last_error: self.last_error.clone(),
            tls: (self.tls)(),
        }
    }

    /// Reads the account again when someone changed it. `false`: it is gone.
    fn sync(&mut self) -> bool {
        let g = self.store.generation();
        if g == self.generation {
            return true;
        }
        self.generation = g;
        match (self.store.get(&self.id), self.store.token(&self.id)) {
            (Ok(a), Ok(t)) => {
                let new_token = t != self.token;
                self.account = a;
                self.token = t;
                if let Ok(p) = self.store.pacing(&self.id) {
                    // requests a token's check sent meanwhile: the gap after them, and the day's count
                    self.pacing.merge_requests(&p);
                    if new_token {
                        // the admin gave a new token: start over (the store dropped the old waits)
                        self.pacing.backoff_until_ms = p.backoff_until_ms;
                        self.pacing.backoff_step = p.backoff_step;
                        self.pacing.rate_limited_until_ms = p.rate_limited_until_ms;
                    }
                }
                if new_token {
                    self.next_ms = 0;
                }
                if self.current.as_deref().is_some_and(|v| self.car_of(v).is_none()) {
                    self.current = None;
                }
                if self.current.is_none() && self.account.cars.len() == 1 {
                    self.current = Some(self.account.cars[0].vehicle.clone());
                }
                true
            }
            (Err(StoreError::NotFound), _) | (_, Err(StoreError::NotFound)) => false,
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!(account = %self.id, error = %e, "the TeslaFi account could not be read again");
                true
            }
        }
    }

    fn set_state(&mut self, state: AccountState, error: Option<ErrorInfo>, now_ms: u64) {
        let changed = self.account.state != state || self.last_error != error;
        self.last_error = error.clone();
        if state == AccountState::Ok {
            self.last_ok_ms = Some(now_ms);
        }
        let write_ok = state == AccountState::Ok && now_ms >= self.last_ok_written_ms + 3_600_000;
        if !changed && !write_ok {
            return;
        }
        let last_ok = self.last_ok_ms;
        match self.store.update(&self.id, None, None, |a| {
            a.state = state;
            a.last_error = error;
            a.last_ok_ms = last_ok;
        }) {
            Ok((a, ())) => {
                self.last_ok_written_ms = now_ms;
                // the generation is left behind on purpose: an admin's change made while a request was out is read
                // again by the next tick
                self.account = a;
                if changed {
                    tracing::info!(account = %self.id, state = ?state, "teslafi account state");
                    self.sink.account_changed(&self.account);
                }
            }
            Err(e) => tracing::warn!(account = %self.id, error = %e, "the TeslaFi account could not be saved"),
        }
    }

    fn back_off(&mut self, now_ms: u64, wait_ms: Option<u64>) -> u64 {
        let wait = wait_ms.unwrap_or_else(|| {
            let w = self.cadence.backoff_first_ms.saturating_mul(1u64 << self.pacing.backoff_step.min(16));
            self.pacing.backoff_step += 1;
            w.min(self.cadence.backoff_max_ms)
        });
        self.pacing.backoff_until_ms = now_ms.saturating_add(wait.min(MAX_WAIT_MS));
        self.pacing.backoff_until_ms
    }

    /// May a request go out now? `Err(t)`: not before `t`.
    fn gate(&mut self, now_ms: u64) -> Result<(), u64> {
        if let Some(last) = self.pacing.last_request_ms
            && now_ms < last + self.cadence.min_gap_ms
        {
            return Err(last + self.cadence.min_gap_ms);
        }
        self.pacing.last_request_ms = Some(now_ms);
        self.pacing.polls_today += 1;
        Ok(())
    }

    fn save_pacing(&mut self) {
        if self.pacing == self.saved_pacing {
            return;
        }
        match self.store.set_pacing(&self.id, &self.pacing) {
            Ok(()) => self.saved_pacing = self.pacing.clone(),
            Err(StoreError::NotFound) => {}
            Err(e) => tracing::warn!(account = %self.id, error = %e, "the TeslaFi poller's pacing could not be saved"),
        }
    }

    /// Does what is due at `now_ms`; returns when to come back. `None`: the account is gone, stop.
    pub async fn tick(&mut self, now_ms: u64) -> Option<u64> {
        // the server's clock was set back (a wrong clock corrected, a machine resumed): every due time moves back as
        // far, else nothing would be read until the clock had caught up with the old times. At the first tick the
        // clock is behind the last request saved (it was set back while the server was stopped, or the data came from
        // a server whose clock was ahead)
        let before = if self.now_ms == 0 { self.pacing.last_request_ms.unwrap_or(0) } else { self.now_ms };
        if before > now_ms.saturating_add(60_000) {
            let back = before - now_ms;
            self.next_ms = self.next_ms.saturating_sub(back);
            self.pacing.backoff_until_ms = self.pacing.backoff_until_ms.saturating_sub(back);
            self.pacing.rate_limited_until_ms = self.pacing.rate_limited_until_ms.saturating_sub(back);
            if let Some(t) = &mut self.pacing.last_request_ms {
                *t = t.saturating_sub(back);
            }
            if let Some(t) = &mut self.pacing.last_new_ms {
                *t = t.saturating_sub(back);
            }
            // the charge costs' check and wait too (`retried` is a day, not a time)
            let c = &mut self.pacing.costs;
            c.next_check_ms = c.next_check_ms.saturating_sub(back);
            c.wait_until_ms = c.wait_until_ms.saturating_sub(back);
            if let Some(t) = &mut c.last_check_ms {
                *t = t.saturating_sub(back);
            }
            self.last_seen = None;
            (self.last_offset, self.steady_offset_ms) = (None, None);
            if let Some(t) = &mut self.last_ok_ms {
                *t = t.saturating_sub(back);
            }
            self.last_ok_written_ms = self.last_ok_written_ms.saturating_sub(back);
            // the stored copy too (the next read of the account merges its last request in), with the requests a
            // token's check wrote meanwhile, their time moved back as well
            if let Ok(mut stored) = self.store.pacing(&self.id) {
                if let Some(t) = &mut stored.last_request_ms {
                    *t = t.saturating_sub(back);
                }
                self.pacing.merge_requests(&stored);
            }
            match self.store.set_pacing_exact(&self.id, &self.pacing) {
                Ok(()) => self.saved_pacing = self.pacing.clone(),
                Err(e) => {
                    tracing::warn!(account = %self.id, error = %e, "the TeslaFi poller's pacing could not be saved")
                }
            }
        }
        self.now_ms = now_ms;
        let next = self.tick_inner(now_ms).await;
        if next.is_some() {
            self.save_pacing();
        }
        next
    }

    async fn tick_inner(&mut self, now_ms: u64) -> Option<u64> {
        if !self.sync() {
            return None;
        }
        if now_ms / 86_400_000 != self.pacing.day {
            self.pacing.day = now_ms / 86_400_000;
            self.pacing.polls_today = 0;
        }
        if now_ms / 86_400_000 != self.pacing.costs.day {
            self.pacing.costs.day = now_ms / 86_400_000;
            self.pacing.costs.requests_today = 0;
        }
        let later = now_ms + self.cadence.idle_ms;
        if self.idle() {
            self.mode = Mode::Off;
            let o = PullOutcome::new(PullState::Failed, now_ms, false).said("not_reading", NOT_READING);
            self.pulls.finish_all(|_, wake| PullOutcome { wake, ..o.clone() });
            return Some(later);
        }
        self.make_new_cars();
        if now_ms < self.pacing.backoff_until_ms {
            // a pull waits for nothing: it is told when the account may ask again
            let o = self.waiting_outcome(now_ms);
            self.pulls.finish_all(|_, wake| PullOutcome { wake, ..o.clone() });
            return Some(self.pacing.backoff_until_ms);
        }
        // a car TeslaFi sent polls of, none of them matched yet: nothing is read until an admin matches one
        if !self.account.cars.is_empty()
            && !self.account.cars.iter().any(|c| matches!(c.matched, Some(Match::Car { .. })))
        {
            self.mode = Mode::Off;
            // (the last poll waits for the match too: an older server did not note that it went to no car)
            self.pacing.unplaced |= self.pacing.last_poll_ms.is_some();
            let o = PullOutcome::new(PullState::Failed, now_ms, false).said("not_reading", NOT_READING);
            self.pulls.finish_all(|_, wake| PullOutcome { wake, ..o.clone() });
            return Some(later);
        }
        // an admin's pull: the next read is due now (after the gap since the last request)
        let pulling = self.pulls.pending();
        if now_ms < self.next_ms && !pulling {
            // the charge costs only between the reads of the car, never instead of one
            if let Some(t) = self.costs_due(now_ms) {
                if t <= now_ms && now_ms + self.cadence.min_gap_ms <= self.next_ms {
                    if let Err(t) = self.gate(now_ms) {
                        return Some(t);
                    }
                    self.costs_step(now_ms).await;
                    return Some((now_ms + self.cadence.min_gap_ms).min(self.next_ms).max(now_ms + 1));
                }
                return Some(self.next_ms.min(t.max(now_ms + 1)));
            }
            return Some(self.next_ms);
        }
        if let Err(t) = self.gate(now_ms) {
            return Some(t);
        }
        // an account whose car is not known yet, its latest poll naming none: once, the last poll of the car awake
        let what = if self.account.cars.is_empty() && self.last_good_due { Read::LastGood } else { Read::Latest };
        match self.feed.read(&self.token, what).await {
            Ok(poll) => {
                self.pacing.backoff_step = 0;
                self.take(&poll, what, now_ms);
                if pulling {
                    self.pulls.finish(PULL_KEY, self.pull_outcome(now_ms, true));
                }
                let gap = now_ms + self.cadence.min_gap_ms;
                // the charge costs in the gap before the next read, when due
                let costs = self.costs_due(now_ms).map_or(u64::MAX, |t| t.max(gap));
                Some(self.next_ms.min(costs).max(gap))
            }
            Err(e) => {
                let next = self.failed(&e, now_ms);
                if pulling {
                    self.pulls.finish(PULL_KEY, self.pull_outcome(now_ms, false));
                }
                Some(next)
            }
        }
    }

    /// The connection's ring of what came in ([`model::feed`]).
    fn feed_id(&self) -> String {
        format!("teslafi:{}", self.id)
    }

    /// A poll read, in the connection's ring: TeslaFi's time and id, the car's state and a few values (where the
    /// car is marked private: a viewer who cannot see the car does not get it).
    #[allow(clippy::too_many_arguments)]
    fn note_poll(
        &self,
        raw: &crate::api::Poll,
        p: &FeedPoll,
        what: Read,
        now_ms: u64,
        car: Option<CarId>,
        same: bool,
        new: bool,
    ) {
        let text = |k: &str| {
            raw.get(k).and_then(|v| v.as_str().map(str::to_string).or_else(|| (!v.is_null()).then(|| v.to_string())))
        };
        let mut e = model::feed::Entry::new(now_ms, what.feed_kind())
            .status(Some(200))
            .car(car)
            .field("date", text("Date"))
            .field("poll_ms", p.t_ms)
            .field("data_id", p.data_id)
            .field("state", p.car_state.clone())
            .field("soc", p.sample.soc)
            .field("charging", p.charging)
            .field("charging_state", text("charging_state"))
            .field("odometer_km", p.sample.odometer_km)
            .field("new", new);
        if same {
            e = e.code("same");
        }
        if let (Some(lat), Some(lon)) = (p.sample.lat, p.sample.lon) {
            e = e.private_field("lat", lat).private_field("lon", lon);
        }
        model::feed::push(&self.feed_id(), e);
    }

    fn failed(&mut self, e: &FeedError, now_ms: u64) -> u64 {
        tracing::warn!(account = %self.id, code = %e.code(), "teslafi request failed");
        let status = match e {
            FeedError::Refused => Some(401),
            FeedError::Forbidden => Some(403),
            FeedError::RateLimited { .. } => Some(429),
            FeedError::Server(s) => Some(*s),
            _ => None,
        };
        let mut entry = model::feed::Entry::new(now_ms, "poll")
            .ok(false)
            .status(status)
            .code(e.code())
            .message(e.to_string())
            .car(self.matched());
        if let FeedError::RateLimited { retry_after_s } = e {
            entry = entry.field("retry_after_s", *retry_after_s);
        }
        model::feed::push(&self.feed_id(), entry);
        match e {
            FeedError::Refused => {
                self.pacing.refused_sure = true;
                // (one stopped by an older server and tried again: told already)
                if self.account.state != AccountState::Refused {
                    self.set_state(AccountState::Refused, Some(err("token_refused", e.to_string(), now_ms)), now_ms);
                }
                self.mode = Mode::Off;
                now_ms + self.cadence.idle_ms
            }
            FeedError::RateLimited { retry_after_s } => self.rate_limited(now_ms, *retry_after_s),
            other => {
                let error = err(other.code(), other.to_string(), now_ms);
                if self.pacing.backoff_step >= 3 && self.account.state != AccountState::Refused {
                    self.set_state(AccountState::Error, Some(error), now_ms);
                } else {
                    self.last_error = Some(error);
                }
                self.back_off(now_ms, None)
            }
        }
    }

    /// TeslaFi answered 429: wait as it asks. A new episode (none running) is handed to the sink once.
    fn rate_limited(&mut self, now_ms: u64, retry_after_s: Option<u64>) -> u64 {
        let wait = retry_after_s
            .map_or(self.cadence.rate_limit_default_ms, |s| s.saturating_mul(1000))
            .clamp(self.cadence.rate_limit_min_ms, MAX_WAIT_MS.max(self.cadence.rate_limit_min_ms));
        self.last_error = Some(err("rate_limited", "TeslaFi is limiting requests", now_ms));
        let until = self.back_off(now_ms, Some(wait));
        let new = self.pacing.rate_limited_until_ms <= now_ms;
        self.pacing.rate_limited_until_ms = until;
        if new {
            tracing::warn!(account = %self.id, until_ms = until, "TeslaFi is limiting requests");
            self.sink.rate_limited(&self.account, until);
        }
        until
    }

    fn make_new_cars(&mut self) {
        let todo: Vec<AccountCar> =
            self.account.cars.iter().filter(|c| c.matched == Some(Match::New)).cloned().collect();
        for c in todo {
            let new = NewCar {
                vin_prefix: c.vin_prefix.clone(),
                model: c.model,
                year: c.year,
                display_name: c.display_name.clone(),
            };
            let ask = tesla::store::new_car_ask(&self.id, self.account.added_ms, &c.vehicle);
            match self.sink.new_car_for(&ask, &new) {
                Ok(car) => {
                    let r = self.store.update(&self.id, None, None, |a| {
                        // (not over what an admin chose meanwhile)
                        let waiting = |x: &&mut AccountCar| x.vehicle == c.vehicle && x.matched == Some(Match::New);
                        if let Some(x) = a.cars.iter_mut().find(waiting) {
                            x.matched = Some(Match::Car { car });
                        }
                    });
                    match r {
                        Ok((a, ())) => {
                            self.sink.new_car_done(&ask);
                            self.account = a;
                            self.generation = self.store.generation();
                        }
                        Err(e) => {
                            tracing::warn!(account = %self.id, error = %e, "a TeslaFi car's new car could not be saved")
                        }
                    }
                }
                Err(e) => tracing::warn!(account = %self.id, error = %e, "a car for a TeslaFi car could not be made"),
            }
        }
    }

    /// The account's car for a VIN TeslaFi named: known, or added (not matched: an admin says which car it is).
    fn note_vin(&mut self, vin: &str, name: Option<&str>) -> Option<String> {
        let tag = self.store.vin_tag(&FullVin::new(vin));
        if let Some(c) = self.account.cars.iter().find(|c| c.vin_tag.as_deref() == Some(tag.as_str())) {
            let v = c.vehicle.clone();
            if c.display_name.as_deref() != name && name.is_some() {
                let n = name.map(str::to_string);
                if let Ok((a, ())) = self.store.update(&self.id, None, None, |a| {
                    if let Some(x) = a.cars.iter_mut().find(|x| x.vehicle == v) {
                        x.display_name = n;
                    }
                }) {
                    self.account = a;
                    self.generation = self.store.generation();
                }
            }
            return Some(v);
        }
        // a car whose tag was left behind (a plain export restored here) and the same VIN prefix: it takes this
        // server's tag, but its match waits for an admin (TeslaFi has no id of its own for a car: another car of that
        // prefix on the account would take the restored car's history); Settings suggests that car
        if let Some(i) = crate::store::untagged_for(&self.account.cars, vin) {
            let v = self.account.cars[i].vehicle.clone();
            let n = name.map(str::to_string);
            let r = self.store.update(&self.id, None, None, |a| {
                if let Some(x) = a.cars.iter_mut().find(|x| x.vehicle == v) {
                    x.vin_tag = Some(tag.clone());
                    x.matched = None;
                    if n.is_some() {
                        x.display_name.clone_from(&n);
                    }
                }
            });
            match r {
                Ok((a, ())) => {
                    tracing::info!(
                        account = %self.id, vehicle = %v,
                        "a TeslaFi car took this server's VIN tag; an admin confirms which car it is"
                    );
                    self.account = a;
                    self.generation = self.store.generation();
                    return Some(v);
                }
                Err(e) => {
                    tracing::warn!(account = %self.id, error = %e, "the TeslaFi account could not be saved");
                    return None;
                }
            }
        }
        let mut car = car_of(&self.store, vin, name.map(str::to_string), next_vehicle(&self.account.cars));
        let v = car.vehicle.clone();
        // its whole VIN is that of exactly one car here, a car no TeslaFi car is matched to: matched to it at once
        // (the other accounts are read under the store's lock: two accounts that see the same new car at once cannot
        // both match it; a car an admin left out on another account is not matched here either)
        let found = self.sink.car_for_vin(&FullVin::new(vin));
        let r = self.store.update_with_others(&self.id, |a, others| {
            if found.is_some() {
                let mut e = crate::store::elsewhere(others);
                e.taken.extend(tesla::store::matched_cars(a.cars.iter().map(|c| c.matched)));
                car.matched = e.auto_match(found, car.vin_tag.as_deref());
            }
            let auto = car.matched.is_some();
            a.cars.push(car);
            auto
        });
        match r {
            Ok((a, auto)) => {
                self.account = a;
                self.generation = self.store.generation();
                if auto {
                    tracing::info!(account = %self.id, vehicle = %v, "a new TeslaFi car was matched by its VIN");
                    if let Some(c) = self.account.cars.iter().find(|c| c.vehicle == v) {
                        self.sink.auto_matched(&self.account, c);
                    }
                } else {
                    tracing::info!(account = %self.id, vehicle = %v, "teslafi sent polls of a car not matched yet");
                }
                Some(v)
            }
            Err(e) => {
                tracing::warn!(account = %self.id, error = %e, "the TeslaFi account could not be saved");
                None
            }
        }
    }

    fn fact(&mut self, at_ms: u64, state: ApiState) -> ApiFact {
        let f = match self.last_seen {
            Some((t, s)) if s == state && at_ms >= t && at_ms - t <= self.cadence.join_ms() => {
                ApiFact { start_ms: t, end_ms: at_ms, state }
            }
            _ => ApiFact { start_ms: at_ms, end_ms: at_ms, state },
        };
        self.last_seen = Some((at_ms, state));
        f
    }

    fn tz(&self) -> chrono_tz::Tz {
        self.account.time_zone.as_deref().and_then(|z| z.parse().ok()).unwrap_or(self.default_tz)
    }

    fn mode_of(&self, p: &FeedPoll) -> Mode {
        if p.driving || p.car_state.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("driving")) {
            Mode::Driving
        } else if p.charging {
            Mode::Charging
        } else {
            match p.state {
                Some(FiState::Asleep | FiState::Offline) => Mode::Asleep,
                _ if p.car_state.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("sleeping")) => Mode::Asleep,
                _ => Mode::Idle,
            }
        }
    }

    fn take(&mut self, raw: &crate::api::Poll, what: Read, now_ms: u64) {
        if what == Read::LastGood {
            self.last_good_due = false;
            self.last_good_asked = true;
        }
        // TeslaFi's times are local times of the account's zone: after a change of zone the time of the last poll
        // handed on is not comparable any more (a zone east of the old one makes every new poll look older), so
        // until a poll is read in the new zone only its id tells a poll handed on already
        let tz = self.tz();
        // (and the poll handed on last, in the old zone, is handed on once more in the new one: the car's newest
        // values then carry their right time, not the old zone's)
        let mut rezoned = false;
        if self.pacing.poll_zone.as_deref() != Some(tz.name()) {
            if self.pacing.poll_zone.is_some() {
                self.pacing.last_poll_ms = None;
                self.last_seen = None;
                rezoned = true;
            }
            // and what was said of the old zone's times is not said of the new one's
            (self.last_offset, self.steady_offset_ms) = (None, None);
            self.pacing.poll_zone = Some(tz.name().to_string());
        }
        // (a poll dated years ahead that an older server took as the last one: every true poll is older than it)
        let limit = now_ms.saturating_add(AHEAD_MOST_MS);
        if self.pacing.last_poll_ms.is_some_and(|t| t > limit) {
            self.pacing.last_poll_ms = None;
            self.last_seen = None;
        }
        let fields = feed::fields_of(raw);
        // in the hour the clocks go back the moment of the read tells the two passes apart: for a poll handed on
        // already, the moment it first came
        let id = feed::data_id(&fields);
        let read_ms = match what {
            Read::LastGood => None,
            Read::Latest if id.is_some() && id == self.pacing.last_data_id => self.pacing.last_new_ms,
            Read::Latest => Some(now_ms),
        };
        let known = self.pacing.distance;
        let p: FeedPoll = match feed::read_known(&fields, tz, self.pacing.last_poll_ms, read_ms, known) {
            Ok(p) => p,
            Err(e) => {
                self.last_error = Some(err("bad_answer", e.to_string(), now_ms));
                self.next_ms = now_ms + self.cadence.idle_ms;
                let entry = model::feed::Entry::new(now_ms, what.feed_kind())
                    .ok(false)
                    .status(Some(200))
                    .code("bad_answer")
                    .message(e.to_string())
                    .car(self.matched());
                model::feed::push(&self.feed_id(), entry);
                return;
            }
        };
        self.set_state(AccountState::Ok, None, now_ms);
        if let Some(u) = p.units.as_ref().filter(|u| u.distance_from == "detected") {
            self.pacing.distance = Some(u.distance);
        }
        if p.vin.is_none() && self.account.cars.len() > 1 {
            // Which of the account's cars it is of is not known: not the one read last. (A sleeping car's poll names
            // none: with only one of them read here it stays that one's, as the others are mostly cars sold.)
            let read = self.account.cars.iter().filter(|c| matches!(c.matched, Some(Match::Car { .. }))).count();
            if read > 1 || p.sample.soc.is_some() || p.sample.odometer_km.is_some() {
                self.current = None;
            }
        }
        if let Some(vin) = &p.vin {
            self.current = self.note_vin(vin, p.display_name.as_deref());
            // the car it is matched to (by an admin or by its VIN) is known to have this whole VIN from now on: another
            // source's vehicle of that VIN is matched to it at once (once per car and run)
            if let (Some(v), Some(car)) = (self.current.clone(), self.matched())
                && self.vin_noted.as_ref().is_none_or(|(nv, nc)| *nv != v || *nc != car)
            {
                self.sink.whole_vin(car, &FullVin::new(vin.as_str()));
                self.vin_noted = Some((v, car));
            }
        }
        // the last poll awake is an old one: it says which car, not what the car does now
        if what == Read::Latest {
            self.car_state = p.car_state.clone();
            let mode = self.mode_of(&p);
            if self.mode == Mode::Charging && mode != Mode::Charging && self.cadence.invoices {
                // a charge ended: TeslaFi lists its cost once Tesla billed it
                let c = &mut self.pacing.costs;
                c.next_check_ms = c.next_check_ms.min(now_ms + self.cadence.invoice_after_charge_ms);
            }
            self.mode = mode;
        }
        // a poll already handed on (the same id), or one older than it (the last awake poll asked for later): not
        // again
        let same = p.data_id.is_some() && p.data_id == self.pacing.last_data_id;
        // (one dated further ahead than any zone's mix-up explains has no time: kept as the last, it would leave every
        // true poll after it out)
        let dated = p.t_ms <= limit;
        let car = self.matched();
        // the last poll once more, which went to no car: its car is matched now
        let last = same || self.pacing.last_poll_ms == Some(p.t_ms);
        let placed = self.pacing.unplaced && last && car.is_some();
        let newer = (!same || rezoned) && self.pacing.last_poll_ms.is_none_or(|t| p.t_ms > t);
        let new = dated && (newer || placed);
        self.note_poll(raw, &p, what, now_ms, car, same, new);
        if new {
            self.pacing.last_data_id = p.data_id.or(self.pacing.last_data_id);
            self.pacing.unplaced = car.is_none();
            // (a poll handed on again, in a new zone or to the car just matched, is no new poll from TeslaFi)
            if what == Read::Latest && !same && !placed {
                self.pacing.last_new_ms = Some(now_ms);
                // how far before the moment it was read the poll is dated, the same as the poll before (within a few
                // minutes of TeslaFi's delay) while TeslaFi's time moved on: a steady distance, the zone's
                let offset = i128::from(now_ms) - i128::from(p.t_ms);
                let offset = i64::try_from(offset).unwrap_or(if offset < 0 { i64::MIN } else { i64::MAX });
                self.steady_offset_ms = self
                    .last_offset
                    .filter(|(t, o)| p.t_ms > *t && offset.abs_diff(*o) <= crate::health::STEADY_SLACK_MS)
                    .map(|_| offset);
                self.last_offset = Some((p.t_ms, offset));
            }
            self.pacing.last_poll_ms = Some(p.t_ms.max(self.pacing.last_poll_ms.unwrap_or(0)));
            if let Some(car) = car {
                let state = match (p.state, self.mode) {
                    (Some(FiState::Offline), _) => Some(ApiState::Offline),
                    (_, Mode::Asleep) => Some(ApiState::Asleep),
                    (Some(FiState::Online), _) | (_, Mode::Driving | Mode::Charging | Mode::Idle) => {
                        Some(ApiState::Online)
                    }
                    _ => None,
                };
                let facts: Vec<ApiFact> = state.map(|s| self.fact(p.t_ms, s)).into_iter().collect();
                let samples: Vec<Sample> = if p.has_values() { vec![p.sample.clone()] } else { Vec::new() };
                if (!samples.is_empty() || !facts.is_empty())
                    && let Err(e) = self.sink.points(car, &samples, &facts)
                {
                    tracing::warn!(account = %self.id, error = %e, "TeslaFi data could not be stored");
                }
                if !p.off_can.is_empty()
                    && let Err(e) = self.sink.off_can(car, p.t_ms, &p.off_can)
                {
                    tracing::warn!(account = %self.id, error = %e, "TeslaFi's values could not be stored");
                }
            }
        } else if last && car.is_none() {
            // (its car is not matched any more, or an older server read it before and did not note that no car had it)
            self.pacing.unplaced = true;
        }
        let gap = match self.mode {
            Mode::Driving => self.cadence.driving_ms,
            Mode::Charging => self.cadence.charging_ms,
            Mode::Asleep => self.cadence.asleep_ms,
            _ => self.cadence.idle_ms,
        };
        // the first look at an account whose car is not known yet, the latest poll naming none: once more soon, for
        // the last poll of the car awake; after that the normal pace (an awake car whose polls name no car is not
        // asked every 10 s)
        let gap = if self.account.cars.is_empty() && what == Read::Latest && !self.last_good_asked {
            self.last_good_due = true;
            self.cadence.min_gap_ms
        } else {
            gap
        };
        self.next_ms = now_ms + gap;
    }
}

/// The charge costs ([`crate::costs`]): one request per tick, between the reads of the car.
impl<F: Feed, S: Sink> Poller<F, S> {
    fn costs_due(&self, now_ms: u64) -> Option<u64> {
        let cad = &self.cadence;
        if !cad.invoices || self.account.state != AccountState::Ok || self.matched().is_none() {
            return None;
        }
        let c = &self.pacing.costs;
        let want = if c.backfill_done { c.next_check_ms } else { now_ms };
        Some(want.max(c.wait_until_ms))
    }

    async fn costs_step(&mut self, now_ms: u64) {
        let today = (now_ms / 86_400_000) as i64;
        self.pacing.costs.requests_today += 1;
        // once the backfill is done, a day passed over as too large is asked alone again, one a day in turn, before
        // that day's check (which then follows at the next tick)
        let retry = self.pacing.costs.retry_due(today);
        let (from, to) = if let Some(d) = retry {
            self.pacing.costs.retried = Some((today, d));
            (d, d)
        } else if self.pacing.costs.backfill_done {
            (today - crate::costs::CHECK_DAYS, today)
        } else {
            let before = self.pacing.costs.backfill_before.unwrap_or(today + 1);
            let chunk =
                self.pacing.costs.chunk_days.unwrap_or(crate::costs::CHUNK_DAYS).clamp(1, crate::costs::CHUNK_DAYS);
            ((before - chunk).max(crate::costs::OLDEST_DAY), before - 1)
        };
        let answer = self.feed.charges(&self.token, from, to).await;
        let too_large = matches!(answer, Err(FeedError::Http(crate::http::HttpError::TooLarge)));
        let days = to - from + 1;
        if too_large && !self.pacing.costs.backfill_done && days > 1 {
            // more charges than one answer holds: the same days again in halves, at the next tick
            tracing::info!(account = %self.id, days, "teslafi charge log too large; asked in smaller windows");
            let c = &mut self.pacing.costs;
            c.chunk_days = Some(days / 2);
            c.failed_days = Some(days);
            c.fits = 0;
            return;
        }
        let records = match answer {
            Ok(r) => r,
            // a day passed over asked again and not read (still too large, or any failure): it stays passed over, as
            // said since it was first found, and the day's check follows at the next tick, not after a wait (a 429 is
            // still waited out)
            Err(e) if retry.is_some() => {
                tracing::info!(account = %self.id, code = %e.code(), "a TeslaFi charge-log day passed over is still not read");
                if let FeedError::RateLimited { retry_after_s } = e {
                    self.rate_limited(now_ms, retry_after_s);
                }
                return;
            }
            Err(e) => {
                tracing::warn!(account = %self.id, code = %e.code(), "teslafi charge costs request failed");
                let message = match &e {
                    FeedError::NotEnabled | FeedError::NotData => {
                        "TeslaFi gave no charge log for this token".to_string()
                    }
                    _ if too_large => format!(
                        "TeslaFi's charge log of {} to {} is larger than {} MB",
                        crate::costs::date(from),
                        crate::costs::date(to),
                        crate::http::HISTORY_CAP >> 20
                    ),
                    other => other.to_string(),
                };
                let (first, max) = (self.cadence.invoice_error_first_ms, self.cadence.invoice_error_max_ms);
                self.pacing.costs.note_error(err(e.code(), message, now_ms), first, max);
                if too_large && !self.pacing.costs.backfill_done {
                    // a single day too large to read: passed over and kept as such (said until a later read of it
                    // works), the backfill goes on before it
                    let c = &mut self.pacing.costs;
                    c.backfill_before = Some(from);
                    // a day with charges in it: the run of empty days ends there
                    c.empty_days = 0;
                    c.empty_chunks = 0;
                    if let Err(i) = c.skipped_days.binary_search(&from) {
                        c.skipped_days.insert(i, from);
                    }
                }
                if let FeedError::RateLimited { retry_after_s } = e {
                    self.rate_limited(now_ms, retry_after_s);
                }
                return;
            }
        };
        let tz = self.tz();
        let car = self.matched();
        let vehicle = self.current.clone();
        let found: Vec<tesla::invoices::Found> = records
            .iter()
            .filter_map(|r| crate::costs::session(r, tz))
            .filter_map(|s| {
                let id: String =
                    s.id.chars().filter(|c| c.is_ascii_alphanumeric() || "_.-".contains(*c)).take(120).collect();
                (!id.is_empty()).then(|| tesla::invoices::Found {
                    key: format!("teslafi-{id}"),
                    account: self.id.clone(),
                    vehicle: vehicle.clone(),
                    car,
                    session: s,
                })
            })
            .collect();
        match self.sink.invoices(&found) {
            Ok(n) => {
                let c = &mut self.pacing.costs;
                c.found += n;
                c.errors = 0;
                // the days passed over stay said, but for those this answer read
                c.skipped_days.retain(|d| !(from..=to).contains(d));
                // still said since it was first (or last) found too large, not as new at every read
                let since = c.last_error.as_ref().filter(|e| e.code == "too_large").map_or(now_ms, |e| e.at_ms);
                c.last_error = c.skipped_error(since);
                // an answer that fit: the next window twice as long again, up to a whole chunk
                if !c.backfill_done
                    && let Some(d) = c.chunk_days
                {
                    // up to a size found too large only after a few fit in a row at this one
                    let again = c.failed_days.is_some_and(|f| d * 2 >= f);
                    c.fits += 1;
                    if !again || c.fits >= crate::costs::FITS_BEFORE_RETRY {
                        c.chunk_days = Some(d * 2).filter(|d| *d < crate::costs::CHUNK_DAYS);
                        c.fits = 0;
                        if again {
                            c.failed_days = None;
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!(account = %self.id, error = %e, "TeslaFi's charge costs could not be stored");
                let (first, max) = (self.cadence.invoice_error_first_ms, self.cadence.invoice_error_max_ms);
                self.pacing.costs.note_error(err("store_failed", "the costs could not be stored", now_ms), first, max);
                return;
            }
        }
        let c = &mut self.pacing.costs;
        if retry.is_some() {
            // the day's check is still due
        } else if c.backfill_done {
            c.last_check_ms = Some(now_ms);
            c.next_check_ms = now_ms + self.cadence.invoice_check_ms;
        } else {
            c.backfill_before = Some(from);
            c.empty_chunks = if records.is_empty() { c.empty_chunks + 1 } else { 0 };
            c.empty_days = if records.is_empty() { c.empty_days + days } else { 0 };
            if c.empty_days >= 2 * crate::costs::CHUNK_DAYS || from <= crate::costs::OLDEST_DAY {
                c.backfill_done = true;
                c.last_check_ms = Some(now_ms);
                c.next_check_ms = now_ms + self.cadence.invoice_check_ms;
            }
        }
    }
}

impl<F: Feed, S: Sink> Poller<F, S> {
    /// Runs until the account is removed: ticks, publishes the status, sleeps until the next tick or until `wake`.
    pub async fn run(
        mut self,
        clock: impl Clock,
        wake: Arc<tokio::sync::Notify>,
        status: Arc<std::sync::Mutex<Option<AccountStatus>>>,
    ) {
        loop {
            let now = clock.now_ms();
            let Some(next) = self.tick(now).await else { break };
            if let Ok(mut s) = status.lock() {
                *s = Some(self.status());
            }
            let wait = next.saturating_sub(clock.now_ms());
            tokio::select! {
                () = tokio::time::sleep(std::time::Duration::from_millis(wait)) => {}
                () = wake.notified() => {}
            }
        }
        if let Ok(mut s) = status.lock() {
            *s = None;
        }
    }
}
