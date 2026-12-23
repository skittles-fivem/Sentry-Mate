//! One task per account that reads its cars without ever waking one, and lets them fall asleep.
//!
//! The cadence (all in [`Cadence`]; the four reads are the admin's [`Intervals`], each at its default below or slower,
//! never faster):
//!
//! | Mode | When | Calls |
//! |---|---|---|
//! | `off` | account paused, sign-in needed, car not matched | none |
//! | `watching_list` | the list says asleep or offline (or a 408) | the product list every 30 s (at least 30 s; one call for all cars; it never wakes a car); `vehicle_data` again only once the list says online |
//! | `online_idle` | online, parked, not charging | `vehicle_data` every 60 s (at least 60 s) |
//! | `letting_sleep` | online and idle for 10 min with nothing keeping it awake | no `vehicle_data` for 21 min, only the list; then one look, and back to waiting if still idle |
//! | `charging` | charging | `vehicle_data` every 5 s (at least 5 s) |
//! | `driving` | gear D, R or N, or moving | the streaming socket, and `vehicle_data` every 2.5 s (at least 2.5 s) beside it |
//! | `backoff` | errors | 429: Tesla's wait (`Retry-After`, else `RateLimit-Reset`; at least 60 s, 5 min without one, at most 24 h); 5xx and network: 30 s doubling to 15 min |
//!
//! A stream's record counts only when it is laid out as asked for ([`crate::stream::parse_record`]) and can go with
//! what `vehicle_data` last said of the car ([`Known`]); after several in a row that don't, the stream is closed and
//! polling goes on alone for ten minutes, or until the car stops driving.
//!
//! The pace never slows because SMO (or another input) is live for the car: every input keeps reading.
//! This server sets no limit of its own on how many requests it makes: no daily cap, no gap between requests beyond
//! the intervals above. Tesla does the limiting, and its 429 is waited out as it asks; each new such wait is handed to
//! the [`Sink`] ([`Sink::rate_limited`]) so the admins are told, and the status says until when
//! ([`AccountStatus::rate_limited_until_ms`]). Requests go one at a time per account, and the day's count
//! (`polls_today`, from midnight UTC) is kept only to be shown. The access token is refreshed when under 30 min (or
//! a quarter of a short token's life) are left, and once on a 401; a refused refresh stops the account until an
//! admin signs in again. The new refresh token is stored before the new access token is used; when it can't be stored
//! (a full disk) it is kept and the save tried again, with nothing asked of Tesla before, and a refresh under way when
//! the poller is replaced (a settings change) still stores what Tesla answers. The back-off, Tesla's
//! wait, a closed endpoint and the day's count are saved with the account, so a restart or a settings change does not
//! start asking again early.
//!
//! An admin's "Pull now" ([`crate::pull`]) is done here too, before what is due on the cadence (after the token):
//! the same one request at a time, never during a back-off or Tesla's wait (it is answered `rate_limited` or `busy`
//! then), and a car is only woken for "Wake and read".

use crate::api::{ApiError, CarState, Tesla, Vehicle};
use crate::auth::AuthError;
use crate::convert::{self, ApiMeta, Reading};
use crate::http::HttpError;
use crate::pull::{Phase, PullDesk, PullOutcome, PullState, WAKE_LOOK_FIRST_MS, WAKE_LOOK_MAX_MS, WAKE_WAIT_MS};
use crate::store::{
    Account, AccountCar, AccountState, Credentials, Elsewhere, ErrorInfo, Location, Match, Pacing, Renewal, Renewed,
    Store, StoreError,
};
use crate::stream::{BAD_IN_A_ROW, StreamHandle, Streamer};
use model::{CarId, Sample};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use timeline::streamed::Known;

/// The longest wait taken from Tesla's `retry-after` (a larger one is read as this).
pub const MAX_WAIT_MS: u64 = 24 * 3_600_000;

/// After a request, the next tick comes this soon (ms): requests go one at a time, with no gap of their own between
/// them; what is due waits for its interval.
const NEXT_MS: u64 = 1;

/// After several records in a row that can't be the car's, no stream is opened for this long (ms), or until the car
/// stops driving: polling goes on alone.
const BAD_STREAM_REST_MS: u64 = 10 * 60_000;
/// A record's time further than this (ms) before the car's last answer is no time of it ...
const RECORD_OFF_MS: u64 = 3_600_000;
/// ... nor one further than this (ms) ahead of it and of the server.
const RECORD_AHEAD_MS: u64 = 120_000;

/// The same values beside the samples are told again once a reading is this much newer than the one last told (ms):
/// a value read a minute ago is a minute old, not as old as its last change.
const META_AGAIN_MS: u64 = 60_000;

/// The error code of an account whose new tokens could not be stored.
const STORE_FAILED: &str = "store_failed";

/// What a pull is told, in plain words ([`crate::pull`]).
const PAUSED: &str = "The account is paused or needs a new sign-in: its cars are not read.";
const NOT_MATCHED: &str = "This car of the account is not matched to a car here: it is not read.";
const ASLEEP: &str = "The car is asleep or offline: it was not woken.";
const LIMITED: &str = "Tesla is limiting this account's requests: nothing is asked before its wait ends.";
const WAKING: &str = "The wake-up was sent, but the car is not online yet: it is read as soon as it is.";

/// Where the poller's data goes (the engine implements it).
pub trait Sink: Send + Sync + 'static {
    /// Makes a car for a vehicle the admin chose to add as new.
    fn new_car(&self, car: &NewCar) -> Result<CarId, SinkError>;
    /// [`Sink::new_car`] for the choice `ask` names ([`crate::store::new_car_ask`]): asked again with it (the match
    /// could not be saved, or the server stopped before it was) it gives the car made then, never a second one.
    fn new_car_for(&self, _ask: &str, car: &NewCar) -> Result<CarId, SinkError> {
        self.new_car(car)
    }
    /// The match to the car made for `ask` is saved, or an admin chooses a new car anew: the next ask makes another.
    fn new_car_done(&self, _ask: &str) {}
    /// Samples (by time) and what the API said about the car's state over spans.
    fn points(&self, car: CarId, samples: &[Sample], facts: &[ApiFact]) -> Result<(), SinkError>;
    /// Values beside the samples (version, settings, charger): each time they change, and while they stay the same
    /// about once a minute as the car is read, so their time says how old they are.
    fn meta(&self, car: CarId, meta: &ApiMeta) -> Result<(), SinkError>;
    /// Readings of the car were left out, as they can't be its own.
    fn left_out(&self, _car: CarId, _readings: u64) {}
    /// The account's state changed (for an audit entry or an event).
    fn account_changed(&self, _account: &Account) {}
    /// Tesla started limiting the account's requests (a 429 after none): nothing is asked before `until_ms`. Once per
    /// episode; a 429 during one only moves the end (in the status).
    fn rate_limited(&self, _account: &Account, _until_ms: u64) {}
    /// The one car here whose whole VIN is known to be `vin` (none: no such car, or more than one). A vehicle seen
    /// for the first time with that VIN is matched to it at once ([`crate::store::Elsewhere::auto_match`]); a VIN
    /// prefix alone never is.
    fn car_for_vin(&self, _vin: &crate::FullVin) -> Option<CarId> {
        None
    }
    /// A vehicle matched to `car` (by an admin, by its VIN, or as a new car) has this whole VIN: the car keeps it (as
    /// a keyed tag, never the VIN), so a vehicle of that VIN another source sees first is matched to it at once
    /// ([`Sink::car_for_vin`]). Told once per car and run.
    fn whole_vin(&self, _car: CarId, _vin: &crate::FullVin) {}
    /// A vehicle is no longer matched to `car` (an admin matched it to another car, unmatched or left it out, or its
    /// account was removed): the whole VINs vehicles reported for `car` are no longer counted for it
    /// ([`Sink::whole_vin`]), so a match an admin got wrong does not leave the car marked with another car's VIN.
    fn unmatched(&self, _car: CarId) {}
    /// A vehicle seen for the first time was matched to its car by its whole VIN (for an audit entry in the server's
    /// name). `account` is the account as saved with the match.
    fn auto_matched(&self, _account: &Account, _vehicle: &AccountCar) {}
    /// Supercharger sessions read from the charging history: kept (one per key). Returns how many were new.
    fn invoices(&self, _found: &[crate::invoices::Found]) -> Result<u64, SinkError> {
        Ok(0)
    }
    /// Whether a session is kept already.
    fn invoice_known(&self, _key: &str) -> bool {
        false
    }
    /// The sessions of the account whose PDF is not kept yet: `(key, invoice id, vehicle)`, oldest first.
    fn invoice_pdfs_wanted(&self, _account: &str) -> Vec<(String, String, Option<String>)> {
        Vec::new()
    }
    /// Keeps a session's PDF; `false`: not taken (no such session, or not a PDF).
    fn invoice_pdf(&self, _key: &str, _pdf: &[u8]) -> Result<bool, SinkError> {
        Ok(false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SinkError(pub String);

/// A vehicle to add as a new car.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCar {
    pub vin_prefix: Option<String>,
    pub model: Option<char>,
    pub year: Option<u16>,
    pub display_name: Option<String>,
}

/// What the API said about the car's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiState {
    Online,
    Asleep,
    Offline,
}

/// A span over which the API saw the car in one state (`start_ms == end_ms` for one look).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiFact {
    pub start_ms: u64,
    pub end_ms: u64,
    pub state: ApiState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    WatchingList,
    OnlineIdle,
    LettingSleep,
    Charging,
    Driving,
    Backoff,
}

/// The timing, ms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cadence {
    pub list_ms: u64,
    pub idle_ms: u64,
    pub charging_ms: u64,
    pub driving_ms: u64,
    pub idle_before_sleep_ms: u64,
    pub quiet_ms: u64,
    pub refresh_before_ms: u64,
    pub backoff_first_ms: u64,
    pub backoff_max_ms: u64,
    pub rate_limit_min_ms: u64,
    pub rate_limit_default_ms: u64,
    pub refused_retry_ms: u64,
    pub stream_drain_ms: u64,
    /// Two looks at the same state this close together make one span.
    pub fact_join_ms: u64,
    /// Read Supercharger invoices ([`crate::invoices`]): off until an admin turns them on.
    pub invoices: bool,
    /// The daily check for new sessions, and the look soon after a DC charge ends.
    pub invoice_check_ms: u64,
    pub invoice_after_dc_ms: u64,
    /// After an invoice error: the first wait, doubling up to the longest.
    pub invoice_error_first_ms: u64,
    pub invoice_error_max_ms: u64,
}

impl Cadence {
    /// How far apart two looks at the same state may be and still make one span: [`Cadence::fact_join_ms`], or one
    /// and a half of the slowest read when that is slower (looks further apart than the join would all be
    /// zero-length, and the car would never be recorded asleep or online between them).
    pub fn join_ms(&self) -> u64 {
        let slowest = [self.list_ms, self.idle_ms, self.charging_ms, self.driving_ms].into_iter().max().unwrap_or(0);
        self.fact_join_ms.max(slowest.saturating_add(slowest / 2))
    }
}

impl Default for Cadence {
    fn default() -> Self {
        Cadence {
            list_ms: Intervals::DEFAULT.list_ms,
            idle_ms: Intervals::DEFAULT.idle_ms,
            charging_ms: Intervals::DEFAULT.charging_ms,
            driving_ms: Intervals::DEFAULT.driving_ms,
            idle_before_sleep_ms: 10 * 60_000,
            quiet_ms: 21 * 60_000,
            refresh_before_ms: 30 * 60_000,
            backoff_first_ms: 30_000,
            backoff_max_ms: 15 * 60_000,
            rate_limit_min_ms: 60_000,
            rate_limit_default_ms: 5 * 60_000,
            refused_retry_ms: 60 * 60_000,
            stream_drain_ms: 5_000,
            fact_join_ms: 5 * 60_000,
            invoices: false,
            invoice_check_ms: 24 * 3_600_000,
            invoice_after_dc_ms: 20 * 60_000,
            invoice_error_first_ms: 30 * 60_000,
            invoice_error_max_ms: 24 * 3_600_000,
        }
    }
}

/// How often the server asks, as an admin chooses it (`/integrations/tesla` `poll`): the four reads, ms. Each read
/// can be made slower than its default but never faster than its floor ([`Intervals::FLOOR`], the default itself);
/// letting the car sleep and the back-off stay as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Intervals {
    /// `vehicle_data` while driving (the stream runs beside it).
    pub driving_ms: u64,
    /// `vehicle_data` while charging.
    pub charging_ms: u64,
    /// `vehicle_data` while online and idle.
    pub idle_ms: u64,
    /// The product list while asleep or offline (and while letting the car sleep).
    pub list_ms: u64,
}

impl Default for Intervals {
    fn default() -> Self {
        Intervals::DEFAULT
    }
}

impl Intervals {
    pub const DEFAULT: Intervals =
        Intervals { driving_ms: 2_500, charging_ms: 5_000, idle_ms: 60_000, list_ms: 30_000 };
    /// The fastest each read may be: the defaults.
    pub const FLOOR: Intervals = Intervals::DEFAULT;
    /// The slowest each read may be.
    pub const CEILING: Intervals =
        Intervals { driving_ms: 10 * 60_000, charging_ms: 30 * 60_000, idle_ms: 60 * 60_000, list_ms: 60 * 60_000 };

    /// The fields by name, with their value, floor and ceiling.
    pub fn fields(&self) -> [(&'static str, u64, u64, u64); 4] {
        let (f, c) = (Intervals::FLOOR, Intervals::CEILING);
        [
            ("driving_ms", self.driving_ms, f.driving_ms, c.driving_ms),
            ("charging_ms", self.charging_ms, f.charging_ms, c.charging_ms),
            ("idle_ms", self.idle_ms, f.idle_ms, c.idle_ms),
            ("list_ms", self.list_ms, f.list_ms, c.list_ms),
        ]
    }

    /// Within the floors and ceilings (a value saved out of them is read as the nearest one allowed).
    pub fn clamped(self) -> Intervals {
        let (f, c) = (Intervals::FLOOR, Intervals::CEILING);
        Intervals {
            driving_ms: self.driving_ms.clamp(f.driving_ms, c.driving_ms),
            charging_ms: self.charging_ms.clamp(f.charging_ms, c.charging_ms),
            idle_ms: self.idle_ms.clamp(f.idle_ms, c.idle_ms),
            list_ms: self.list_ms.clamp(f.list_ms, c.list_ms),
        }
    }

    /// The cadence of these intervals (the rest as in [`Cadence::default`]), within the floors.
    pub fn cadence(self) -> Cadence {
        let i = self.clamped();
        Cadence {
            list_ms: i.list_ms,
            idle_ms: i.idle_ms,
            charging_ms: i.charging_ms,
            driving_ms: i.driving_ms,
            ..Cadence::default()
        }
    }

    /// The intervals a cadence reads at.
    pub fn of(c: &Cadence) -> Intervals {
        Intervals { driving_ms: c.driving_ms, charging_ms: c.charging_ms, idle_ms: c.idle_ms, list_ms: c.list_ms }
    }
}

/// One car's polling, for the status page.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CarStatus {
    pub vehicle: String,
    pub car: Option<CarId>,
    pub mode: Mode,
    pub car_state: CarState,
    pub last_poll_ms: Option<u64>,
    pub next_poll_ms: Option<u64>,
    pub last_data_ms: Option<u64>,
    pub streaming: bool,
    pub last_error: Option<ErrorInfo>,
}

/// One account's polling, for the status page.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountStatus {
    pub account: String,
    pub state: AccountState,
    /// Requests made since midnight UTC: information only (no cap).
    pub polls_today: u64,
    /// Tesla is limiting the account's requests (it answered 429): nothing is asked before this.
    pub rate_limited_until_ms: Option<u64>,
    pub last_ok_ms: Option<u64>,
    pub last_error: Option<ErrorInfo>,
    pub cars: Vec<CarStatus>,
}

struct CarPoll {
    vehicle: String,
    tesla_id: String,
    tag: Option<String>,
    car: Option<CarId>,
    mode: Mode,
    state: CarState,
    next_data_ms: u64,
    idle_since_ms: Option<u64>,
    quiet_until_ms: u64,
    just_woke: bool,
    last_poll_ms: Option<u64>,
    last_data_ms: Option<u64>,
    last_seen: Option<(u64, ApiState)>,
    last_meta: Option<ApiMeta>,
    stream: Option<StreamHandle>,
    stream_refusals: u8,
    /// What `vehicle_data` last said of the car: a stream's record that can't go with it is left out.
    known: Known,
    /// Records in a row left out so.
    bad_records: u32,
    /// Said in the log for the stream open now.
    bad_said: bool,
    /// The newest second of the stream's records so far, those that count merged.
    second: Option<Sample>,
    /// No stream is opened before this: the last one's records were not the car's.
    no_stream_until_ms: u64,
    last_error: Option<ErrorInfo>,
    /// Charging at a DC charger (its end is when Tesla bills the session).
    dc: bool,
    /// The car the vehicle's whole VIN was handed to ([`Sink::whole_vin`]) in this run.
    vin_noted: Option<CarId>,
}

impl CarPoll {
    fn new(c: &AccountCar, car: Option<CarId>) -> CarPoll {
        CarPoll {
            vehicle: c.vehicle.clone(),
            tesla_id: c.tesla_id.clone(),
            tag: c.tesla_vehicle_id.clone(),
            car,
            mode: Mode::WatchingList,
            state: CarState::Unknown,
            next_data_ms: 0,
            idle_since_ms: None,
            quiet_until_ms: 0,
            just_woke: false,
            last_poll_ms: None,
            last_data_ms: None,
            last_seen: None,
            last_meta: None,
            stream: None,
            stream_refusals: 0,
            known: Known::default(),
            bad_records: 0,
            bad_said: false,
            second: None,
            no_stream_until_ms: 0,
            last_error: None,
            dc: false,
            vin_noted: None,
        }
    }

    fn data_due(&self) -> Option<u64> {
        match self.mode {
            Mode::OnlineIdle | Mode::Charging | Mode::Driving => Some(self.next_data_ms),
            Mode::LettingSleep => Some(self.quiet_until_ms),
            _ => None,
        }
    }

    fn sleeping(&mut self) {
        self.mode = Mode::WatchingList;
        self.idle_since_ms = None;
        self.stream = None;
        self.stream_refusals = 0;
        self.no_stream_until_ms = 0;
    }

    /// What of a stream's record can't be the car's: a value that can't go with what `vehicle_data` last said
    /// ([`Known::against`]), or a time far from that answer's and the server's (`now_ms`).
    fn out_of_step(&self, s: &Sample, now_ms: u64) -> Option<&'static str> {
        let said = self.known.at_ms.unwrap_or(now_ms);
        if s.t_ms > now_ms.max(said).saturating_add(RECORD_AHEAD_MS) || s.t_ms.saturating_add(RECORD_OFF_MS) < said {
            return Some("time");
        }
        self.known.against(s)
    }
}

fn err(code: &str, message: impl Into<String>, at_ms: u64) -> ErrorInfo {
    ErrorInfo { code: code.to_string(), message: message.into(), at_ms }
}

/// The poller of one account.
pub struct Poller<T: Tesla, S: Sink, St: Streamer> {
    id: String,
    store: Store,
    tesla: Arc<T>,
    sink: Arc<S>,
    streamer: St,
    cadence: Cadence,
    account: Account,
    creds: Credentials,
    generation: u64,
    /// The account's token refresh, shared with the poller before this one.
    renewal: Arc<Renewal>,
    cars: Vec<CarPoll>,
    list_next_ms: u64,
    backoff_until_ms: u64,
    backoff_step: u32,
    day: u64,
    polls_today: u64,
    last_request_ms: Option<u64>,
    /// The end of Tesla's current 429 wait (0 or past: none).
    rate_limited_until_ms: u64,
    force_refresh: bool,
    unauthorized_once: bool,
    gone: bool,
    last_ok_ms: Option<u64>,
    last_error: Option<ErrorInfo>,
    last_ok_written_ms: u64,
    /// How long the last access token lasted (to refresh a short-lived one only near its end).
    token_lifetime_ms: Option<u64>,
    /// The pacing as last saved.
    saved_pacing: Pacing,
    /// The time of the last tick, for the status.
    now_ms: u64,
    /// The full VINs the product list gave (by Tesla's id of the vehicle), in memory only: the charging history is
    /// asked by VIN.
    vins: std::collections::HashMap<String, crate::FullVin>,
    /// How far the invoices are read, and as last saved.
    inv: crate::invoices::Progress,
    inv_saved: crate::invoices::Progress,
    /// The admins' pulls ([`crate::pull`]).
    pulls: PullDesk,
}

impl<T: Tesla, S: Sink, St: Streamer> Poller<T, S, St> {
    pub fn new(
        store: Store,
        id: &str,
        tesla: T,
        sink: Arc<S>,
        streamer: St,
        cadence: Cadence,
    ) -> Result<Self, StoreError> {
        let generation = store.generation();
        let account = store.get(id)?;
        let creds = store.credentials(id)?;
        let pacing = match store.pacing(id) {
            Ok(p) => p,
            Err(StoreError::NotFound) => return Err(StoreError::NotFound),
            Err(_) => Pacing::default(),
        };
        let inv = store.invoice_progress(id).unwrap_or_default();
        // the wait until midnight of the daily cap older servers kept: not a wait any more
        let old_cap = account.last_error.as_ref().is_some_and(|e| e.code == "daily_cap");
        let mut p = Poller {
            id: id.to_string(),
            renewal: store.renewal(id),
            store,
            tesla: Arc::new(tesla),
            sink,
            streamer,
            cadence,
            last_ok_ms: account.last_ok_ms,
            last_error: account.last_error.clone(),
            account,
            creds,
            generation,
            cars: Vec::new(),
            list_next_ms: 0,
            backoff_until_ms: if old_cap { 0 } else { pacing.backoff_until_ms },
            backoff_step: pacing.backoff_step,
            day: pacing.day,
            polls_today: pacing.polls_today,
            last_request_ms: pacing.last_request_ms,
            rate_limited_until_ms: pacing.rate_limited_until_ms,
            force_refresh: false,
            unauthorized_once: false,
            gone: pacing.gone,
            last_ok_written_ms: 0,
            token_lifetime_ms: pacing.token_lifetime_ms,
            saved_pacing: pacing,
            now_ms: 0,
            vins: std::collections::HashMap::new(),
            inv: inv.clone(),
            inv_saved: inv,
            pulls: PullDesk::default(),
        };
        p.rebuild_cars();
        Ok(p)
    }

    /// Takes the admins' pulls from `pulls` (the service's desk of this account).
    pub fn with_pulls(mut self, pulls: PullDesk) -> Self {
        self.pulls = pulls;
        self
    }

    /// The desk this poller takes pulls from.
    pub fn pulls(&self) -> PullDesk {
        self.pulls.clone()
    }

    pub fn status(&self) -> AccountStatus {
        AccountStatus {
            account: self.id.clone(),
            state: self.account.state,
            polls_today: self.polls_today,
            rate_limited_until_ms: (self.rate_limited_until_ms > self.now_ms).then_some(self.rate_limited_until_ms),
            last_ok_ms: self.last_ok_ms,
            last_error: self.last_error.clone(),
            cars: self
                .cars
                .iter()
                .map(|c| CarStatus {
                    vehicle: c.vehicle.clone(),
                    car: c.car,
                    mode: self.mode_of(c),
                    car_state: c.state,
                    last_poll_ms: c.last_poll_ms,
                    next_poll_ms: match self.mode_of(c) {
                        Mode::Off => None,
                        Mode::Backoff => Some(self.backoff_until_ms),
                        _ => c.data_due().or(Some(self.list_next_ms)),
                    },
                    last_data_ms: c.last_data_ms,
                    streaming: c.stream.is_some(),
                    last_error: c.last_error.clone(),
                })
                .collect(),
        }
    }

    /// What is done for the car now: while the account waits after errors (or Tesla's 429), `backoff`.
    fn mode_of(&self, c: &CarPoll) -> Mode {
        if self.idle() {
            Mode::Off
        } else if c.car.is_some() && self.now_ms < self.backoff_until_ms {
            Mode::Backoff
        } else {
            c.mode
        }
    }

    fn idle(&self) -> bool {
        self.account.paused || matches!(self.account.state, AccountState::SignInNeeded) || self.gone
    }

    fn rebuild_cars(&mut self) {
        let mut old: Vec<CarPoll> = std::mem::take(&mut self.cars);
        for c in &self.account.cars {
            let car = match c.matched {
                Some(Match::Car { car }) => Some(car),
                Some(Match::New) => None,
                _ => continue,
            };
            let poll = match old.iter().position(|o| o.vehicle == c.vehicle && o.tesla_id == c.tesla_id) {
                Some(i) => {
                    let mut p = old.swap_remove(i);
                    p.car = car;
                    p.tag = c.tesla_vehicle_id.clone();
                    p
                }
                None => {
                    let mut p = CarPoll::new(c, car);
                    // A car added while the account runs is looked up in the next list.
                    self.list_next_ms = 0;
                    p.mode = Mode::WatchingList;
                    p
                }
            };
            self.cars.push(poll);
        }
    }

    /// Reads the account again when someone changed it. `false`: it is gone.
    fn sync(&mut self) -> bool {
        let g = self.store.generation();
        if g == self.generation {
            return true;
        }
        self.generation = g;
        match (self.store.get(&self.id), self.store.credentials(&self.id)) {
            (Ok(a), Ok(c)) => {
                let new_token = c.refresh != self.creds.refresh;
                self.account = a;
                self.creds = c;
                if new_token && self.account.state != AccountState::SignInNeeded {
                    // The admin pasted a new token: start over.
                    self.backoff_until_ms = 0;
                    self.backoff_step = 0;
                    // a 429 wait ends with it: the status no longer says Tesla is limiting requests, and the next 429
                    // is announced again
                    self.rate_limited_until_ms = 0;
                    self.unauthorized_once = false;
                    if self.last_error.as_ref().is_some_and(|e| e.code == "endpoint_gone") {
                        self.gone = false;
                    }
                }
                self.rebuild_cars();
                true
            }
            (Err(StoreError::NotFound), _) | (_, Err(StoreError::NotFound)) => {
                self.gone = true;
                self.cars.clear();
                false
            }
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!(account = %self.id, error = %e, "the Tesla account could not be read again");
                true
            }
        }
    }

    /// The account's state after a request to Tesla: `Ok` is a read that worked.
    fn set_state(&mut self, state: AccountState, error: Option<ErrorInfo>, now_ms: u64) {
        let changed = self.account.state != state || self.last_error != error;
        self.last_error = error;
        if state == AccountState::Ok {
            self.last_ok_ms = Some(now_ms);
        }
        let write_ok = state == AccountState::Ok && now_ms >= self.last_ok_written_ms + 3_600_000;
        if (changed || write_ok) && self.write_state(state, changed) {
            self.last_ok_written_ms = now_ms;
        }
    }

    /// Stores the account's state, with the last error and the last read that worked as they are here, and tells of it
    /// when it `changed`. `false`: it could not be saved.
    fn write_state(&mut self, state: AccountState, changed: bool) -> bool {
        let (error, last_ok) = (self.last_error.clone(), self.last_ok_ms);
        match self.store.update(&self.id, None, |a, _| {
            a.state = state;
            a.last_error = error;
            a.last_ok_ms = last_ok;
        }) {
            Ok((a, ())) => {
                // The generation is left behind on purpose: an admin's change (a new match, a new token) made while
                // a request was out is read again, and the cars rebuilt, by the next tick's sync.
                self.account = a;
                if changed {
                    tracing::info!(account = %self.id, state = ?state, "tesla account state");
                    self.sink.account_changed(&self.account);
                }
                true
            }
            Err(e) => {
                tracing::warn!(account = %self.id, error = %e, "the Tesla account could not be saved");
                false
            }
        }
    }

    fn back_off(&mut self, now_ms: u64, wait_ms: Option<u64>) -> u64 {
        let wait = wait_ms.unwrap_or_else(|| {
            let w = self.cadence.backoff_first_ms.saturating_mul(1u64 << self.backoff_step.min(16));
            self.backoff_step += 1;
            w.min(self.cadence.backoff_max_ms)
        });
        self.backoff_until_ms = now_ms.saturating_add(wait.min(MAX_WAIT_MS));
        self.backoff_until_ms
    }

    /// A request goes out now: counted for the day (shown, never a limit).
    fn count(&mut self, now_ms: u64) {
        self.last_request_ms = Some(now_ms);
        self.polls_today += 1;
    }

    /// Tesla answered 429: wait as it asks. A new episode (none running) is handed to the sink once.
    fn rate_limited(&mut self, now_ms: u64, retry_after_s: Option<u64>) -> u64 {
        let wait = self.rate_wait(retry_after_s);
        self.note_error(err("rate_limited", "Tesla is limiting requests", now_ms));
        let until = self.back_off(now_ms, Some(wait));
        let new = self.rate_limited_until_ms <= now_ms;
        self.rate_limited_until_ms = until;
        if new {
            tracing::warn!(account = %self.id, until_ms = until, "Tesla is limiting requests");
            self.sink.rate_limited(&self.account, until);
        }
        until
    }

    fn fact(&self, car: usize, at_ms: u64, state: ApiState) -> ApiFact {
        match self.cars[car].last_seen {
            Some((t, s)) if s == state && at_ms >= t && at_ms - t <= self.cadence.join_ms() => {
                ApiFact { start_ms: t, end_ms: at_ms, state }
            }
            _ => ApiFact { start_ms: at_ms, end_ms: at_ms, state },
        }
    }

    fn send(&mut self, i: usize, samples: &[Sample], fact: Option<ApiFact>) {
        let Some(car) = self.cars[i].car else { return };
        if let Some(f) = fact {
            self.cars[i].last_seen = Some((f.end_ms, f.state));
        }
        let facts: Vec<ApiFact> = fact.into_iter().collect();
        if samples.is_empty() && facts.is_empty() {
            return;
        }
        if let Err(e) = self.sink.points(car, samples, &facts) {
            tracing::warn!(account = %self.id, error = %e, "Tesla data could not be stored");
        }
    }

    /// Returns once any car's stream has something to drain (a record, or its end); pending while none is open.
    async fn stream_ready(&mut self) {
        let waits: Vec<_> =
            self.cars.iter_mut().filter_map(|c| c.stream.as_mut()).map(|h| Box::pin(h.ready())).collect();
        if waits.is_empty() {
            std::future::pending::<()>().await;
        }
        futures_util::future::select_all(waits).await;
    }

    fn drain_streams(&mut self) {
        for i in 0..self.cars.len() {
            let Some(h) = self.cars[i].stream.as_mut() else { continue };
            let d = h.drain();
            if d.auth_failed {
                // Refused: refresh the token once and try again; refused twice in one drive, no stream until the
                // next drive.
                self.cars[i].stream_refusals = self.cars[i].stream_refusals.saturating_add(1);
                if self.cars[i].stream_refusals == 1 {
                    self.force_refresh = true;
                }
            }
            if d.ended {
                self.cars[i].stream = None;
            }
            let now_ms = self.now_ms;
            let c = &mut self.cars[i];
            let mut over = d.bad;
            let mut kept = Vec::with_capacity(d.samples.len());
            let mut refused = 0;
            for s in d.samples {
                let Some(field) = c.out_of_step(&s, now_ms) else {
                    c.bad_records = 0;
                    // (the second so far: the same second again with the newer values merged in)
                    let second = match c.second.take() {
                        Some(mut x) if x.t_ms == s.t_ms => {
                            crate::stream::merge(&mut x, s);
                            x
                        }
                        _ => s,
                    };
                    kept.push(second.clone());
                    c.second = Some(second);
                    continue;
                };
                refused += 1;
                c.bad_records += 1;
                over |= c.bad_records >= BAD_IN_A_ROW;
                if !std::mem::replace(&mut c.bad_said, true) {
                    // (what can't be, never its value: it may tell a place)
                    tracing::warn!(
                        account = %self.id,
                        field,
                        "a record of Tesla's stream can't be the car's now: left out (said once a stream)"
                    );
                }
            }
            if over {
                // polling goes on alone: the next stream may be laid out as asked for again
                c.stream = None;
                c.no_stream_until_ms = now_ms.saturating_add(BAD_STREAM_REST_MS);
                tracing::warn!(account = %self.id, "Tesla's stream is closed for a while: its records can't be used");
            }
            if refused > 0
                && let Some(car) = c.car
            {
                self.sink.left_out(car, refused);
            }
            // (only a record that counts is hearing from the car)
            if let Some(last) = kept.last() {
                c.last_data_ms = Some(last.t_ms);
                self.send(i, &kept, None);
            }
        }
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
            let ask = crate::store::new_car_ask(&self.id, self.account.added_ms, &c.vehicle);
            match self.sink.new_car_for(&ask, &new) {
                Ok(car) => {
                    let r = self.store.update(&self.id, None, |a, _| {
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
                            self.rebuild_cars();
                        }
                        Err(e) => {
                            tracing::warn!(account = %self.id, error = %e, "a vehicle's new car could not be saved")
                        }
                    }
                }
                Err(e) => tracing::warn!(account = %self.id, error = %e, "a car for a Tesla vehicle could not be made"),
            }
        }
    }

    fn pacing(&self) -> Pacing {
        Pacing {
            backoff_until_ms: self.backoff_until_ms,
            backoff_step: self.backoff_step,
            gone: self.gone,
            day: self.day,
            polls_today: self.polls_today,
            last_request_ms: self.last_request_ms,
            token_lifetime_ms: self.token_lifetime_ms,
            rate_limited_until_ms: self.rate_limited_until_ms,
        }
    }

    /// Saves the pacing when it changed, so a restart or a settings change keeps Tesla's waits and the caps.
    fn save_pacing(&mut self) {
        let p = self.pacing();
        if p == self.saved_pacing {
            return;
        }
        match self.store.set_pacing(&self.id, &p) {
            Ok(()) => self.saved_pacing = p,
            Err(StoreError::NotFound) => {}
            Err(e) => tracing::warn!(account = %self.id, error = %e, "the Tesla poller's pacing could not be saved"),
        }
    }

    /// When the access token counts as expiring: 30 min before its end, or a quarter of its life for a short one
    /// (else a token that lasts under 30 min would be refreshed again at once, over and over).
    fn token_margin_ms(&self) -> u64 {
        self.token_lifetime_ms.map_or(self.cadence.refresh_before_ms, |l| self.cadence.refresh_before_ms.min(l / 4))
    }

    /// Does what is due at `now_ms`; returns when to come back. `None`: the account is gone, stop.
    pub async fn tick(&mut self, now_ms: u64) -> Option<u64> {
        // the server's clock was set back (a wrong clock corrected, a machine resumed): every due time moves back as
        // far, else nothing would be read until the clock had caught up with the old times. At the first tick the
        // clock is behind the last request saved (it was set back while the server was stopped)
        let first = self.now_ms == 0;
        let before = if first { self.last_request_ms.unwrap_or(0) } else { self.now_ms };
        if before > now_ms.saturating_add(60_000) {
            let back = before - now_ms;
            let earlier = |t: &mut u64| *t = t.saturating_sub(back);
            earlier(&mut self.list_next_ms);
            earlier(&mut self.backoff_until_ms);
            earlier(&mut self.rate_limited_until_ms);
            earlier(&mut self.last_ok_written_ms);
            if let Some(t) = &mut self.last_request_ms {
                earlier(t);
            }
            self.inv.clock_back(back);
            for c in &mut self.cars {
                earlier(&mut c.next_data_ms);
                earlier(&mut c.quiet_until_ms);
                if let Some(t) = &mut c.idle_since_ms {
                    earlier(t);
                }
                c.last_seen = None;
            }
        }
        if first {
            // (and no saved wait is longer than one can be)
            let longest = now_ms.saturating_add(MAX_WAIT_MS);
            self.backoff_until_ms = self.backoff_until_ms.min(longest);
            self.rate_limited_until_ms = self.rate_limited_until_ms.min(longest);
            let (check, wait) = (self.cadence.invoice_check_ms, self.cadence.invoice_error_max_ms.max(MAX_WAIT_MS));
            self.inv.cap(now_ms, check, wait);
        }
        self.now_ms = now_ms;
        let next = self.tick_inner(now_ms).await;
        if next.is_some() {
            self.save_pacing();
            self.save_invoices();
        }
        next
    }

    fn save_invoices(&mut self) {
        if self.inv == self.inv_saved {
            return;
        }
        match self.store.set_invoice_progress(&self.id, &self.inv) {
            Ok(()) => self.inv_saved = self.inv.clone(),
            Err(StoreError::NotFound) => {}
            Err(e) => tracing::warn!(account = %self.id, error = %e, "the Tesla invoices' progress could not be saved"),
        }
    }

    /// How far the invoices are read.
    pub fn invoice_progress(&self) -> &crate::invoices::Progress {
        &self.inv
    }

    async fn tick_inner(&mut self, now_ms: u64) -> Option<u64> {
        if !self.sync() {
            return None;
        }
        self.save_unsaved(now_ms);
        if now_ms / 86_400_000 != self.day {
            self.day = now_ms / 86_400_000;
            self.polls_today = 0;
        }
        if now_ms / 86_400_000 != self.inv.day {
            self.inv.day = now_ms / 86_400_000;
            self.inv.requests_today = 0;
        }
        let later = now_ms + self.cadence.list_ms;
        if self.idle() {
            for c in &mut self.cars {
                c.sleeping();
                c.mode = Mode::Off;
            }
            let o = PullOutcome::new(PullState::Failed, now_ms, false).said("not_reading", PAUSED);
            self.pulls.finish_all(|_, wake| PullOutcome { wake, ..o.clone() });
            return Some(later);
        }
        self.make_new_cars();
        self.drain_streams();
        let drain = self.cars.iter().any(|c| c.stream.is_some()).then_some(now_ms + self.cadence.stream_drain_ms);
        let soonest = |t: u64| Some(drain.map_or(t, |d| d.min(t)));
        if now_ms < self.backoff_until_ms {
            // a pull waits for nothing: it is told when the account may ask again
            let o = self.waiting_outcome(now_ms);
            self.pulls.finish_all(|_, wake| PullOutcome { wake, ..o.clone() });
            return soonest(self.backoff_until_ms);
        }
        // an account whose adding was cut off before its vehicles were read: they are read now
        let adding = self.adding();
        if !adding && self.cars.iter().all(|c| c.car.is_none()) {
            // Nothing matched yet: nothing to poll.
            let o = PullOutcome::new(PullState::Failed, now_ms, false).said("not_reading", NOT_MATCHED);
            self.pulls.finish_all(|_, wake| PullOutcome { wake, ..o.clone() });
            return Some(later);
        }
        // The access token first.
        let need_token = self.force_refresh
            || self.creds.access.is_none()
            || self.creds.access_expires_ms <= now_ms.saturating_add(self.token_margin_ms());
        if need_token {
            return match self.refresh(now_ms).await {
                Ok(()) => Some(now_ms + NEXT_MS),
                Err(t) => soonest(t),
            };
        }
        // an admin's pull before what is due on the cadence
        if let Some(r) = self.pull_step(now_ms).await {
            return match r {
                Ok(()) => Some(now_ms + NEXT_MS),
                Err(t) => soonest(t),
            };
        }
        if self.list_next_ms <= now_ms
            && (adding || self.cars.iter().any(|c| c.data_due().is_none() || c.mode == Mode::LettingSleep))
        {
            self.count(now_ms);
            return match self.list(now_ms).await {
                Ok(()) => Some(now_ms + NEXT_MS),
                Err(t) => soonest(t),
            };
        }
        let due = (0..self.cars.len())
            .filter(|i| self.cars[*i].car.is_some())
            .filter_map(|i| self.cars[i].data_due().map(|t| (t, i)))
            .min();
        if let Some((t, i)) = due
            && t <= now_ms
        {
            self.count(now_ms);
            return match self.data(i, now_ms).await {
                Ok(()) => Some(now_ms + NEXT_MS),
                Err(t) => soonest(t),
            };
        }
        // the invoices last: only when no car is due
        let inv = self.invoice_due(now_ms);
        let inv_due = inv.as_ref().map(|(t, _)| *t);
        if let Some((t, Some(work))) = inv
            && t <= now_ms
        {
            self.count(now_ms);
            self.inv.requests_today += 1;
            return match self.invoice_step(work, now_ms).await {
                Ok(()) => Some(now_ms + NEXT_MS),
                Err(t) => soonest(t),
            };
        }
        let needs_list = self.cars.iter().any(|c| c.data_due().is_none() || c.mode == Mode::LettingSleep);
        let mut next = due.map_or(u64::MAX, |(t, _)| t);
        if needs_list {
            next = next.min(self.list_next_ms);
        }
        if let Some(t) = inv_due {
            next = next.min(t);
        }
        if let Some(t) = self.pulls.next_ms(now_ms) {
            next = next.min(t);
        }
        if next == u64::MAX {
            next = later;
        }
        soonest(next.max(now_ms + 1))
    }

    /// What a pull is told while the account waits (after errors, or Tesla's 429): when it may ask again.
    fn waiting_outcome(&self, now_ms: u64) -> PullOutcome {
        if self.rate_limited_until_ms > now_ms {
            let mut o = PullOutcome::new(PullState::RateLimited, now_ms, false).said("rate_limited", LIMITED);
            o.until_ms = Some(self.rate_limited_until_ms);
            return o;
        }
        let why = self.last_error.as_ref().map_or(String::new(), |e| format!(" ({})", e.message));
        let mut o = PullOutcome::new(PullState::Busy, now_ms, false)
            .said("waiting", format!("The account waits after an error{why} before it asks Tesla again."));
        o.until_ms = Some(self.backoff_until_ms);
        o
    }

    /// What a pull is told after a request that failed (`api_error` has set the wait): Tesla's 429, else the error.
    fn failed_outcome(&self, now_ms: u64) -> PullOutcome {
        if self.rate_limited_until_ms > now_ms {
            return self.waiting_outcome(now_ms);
        }
        let (code, message) = self
            .last_error
            .as_ref()
            .map_or(("tesla_error", "Tesla could not be asked."), |e| (e.code.as_str(), e.message.as_str()));
        let mut o = PullOutcome::new(PullState::Failed, now_ms, false).said(code, message);
        o.until_ms = (self.backoff_until_ms > now_ms).then_some(self.backoff_until_ms);
        o
    }

    /// What a pull of car `i` is told after its `vehicle_data` came back `Ok` at `now_ms`.
    fn read_outcome(&self, i: usize, now_ms: u64) -> PullOutcome {
        let c = &self.cars[i];
        if c.last_data_ms == Some(now_ms) {
            let mut o = PullOutcome::new(PullState::Read, now_ms, false);
            o.car_state = Some(CarState::Online.word().to_string());
            o.data_ms = c.last_data_ms;
            return o;
        }
        if let Some(e) = c.last_error.as_ref().filter(|e| e.at_ms == now_ms) {
            return PullOutcome::new(PullState::Failed, now_ms, false).said(&e.code, e.message.clone());
        }
        // asleep, offline or a weak signal (408): never woken by a plain pull
        let mut o = PullOutcome::new(PullState::Asleep, now_ms, false).said("asleep", ASLEEP);
        o.car_state = Some(c.state.word().to_string());
        o
    }

    /// Whether car `i` is online as far as the poller knows (so `vehicle_data` may be asked of it).
    fn online(&self, i: usize) -> bool {
        let c = &self.cars[i];
        c.state == CarState::Online && c.data_due().is_some()
    }

    /// Does the next step of an admin's pull, if one is due: `None` when none is (the cadence goes on), else how the
    /// request went (as the cadence's own requests: `Err(t)`, not before `t`).
    async fn pull_step(&mut self, now_ms: u64) -> Option<Result<(), u64>> {
        let (vehicle, wake, phase) = self.pulls.due(now_ms)?;
        let Some(i) = self.cars.iter().position(|c| c.vehicle == vehicle && c.car.is_some()) else {
            let o = PullOutcome::new(PullState::Failed, now_ms, wake).said("not_reading", NOT_MATCHED);
            self.pulls.finish(&vehicle, o);
            return Some(Ok(()));
        };
        // the cadence's own read since the wake-up answers it already
        if let Phase::Woken { since_ms, .. } = phase
            && self.cars[i].last_data_ms.is_some_and(|t| t >= since_ms)
        {
            let mut o = PullOutcome::new(PullState::Read, now_ms, wake);
            o.car_state = Some(CarState::Online.word().to_string());
            o.data_ms = self.cars[i].last_data_ms;
            self.pulls.finish(&vehicle, o);
            return Some(Ok(()));
        }
        match phase {
            Phase::Read => Some(self.pull_read(i, &vehicle, now_ms).await),
            Phase::New if self.online(i) => Some(self.pull_read(i, &vehicle, now_ms).await),
            Phase::New if wake => Some(self.pull_wake(i, &vehicle, now_ms).await),
            Phase::New => {
                // the list first (it never wakes a car): an asleep car is told so
                self.count(now_ms);
                let r = self.list(now_ms).await;
                if let Err(t) = r {
                    if !self.force_refresh {
                        self.pulls.finish(&vehicle, self.failed_outcome(now_ms));
                    }
                    return Some(Err(t));
                }
                if self.online(i) {
                    self.pulls.set_phase(&vehicle, Phase::Read);
                } else {
                    let mut o = PullOutcome::new(PullState::Asleep, now_ms, wake).said("asleep", ASLEEP);
                    o.car_state = Some(self.cars[i].state.word().to_string());
                    self.pulls.finish(&vehicle, o);
                }
                Some(Ok(()))
            }
            Phase::Woken { since_ms, step, .. } => {
                self.count(now_ms);
                let r = self.list(now_ms).await;
                if let Err(t) = r {
                    if !self.force_refresh {
                        self.pulls.finish(&vehicle, self.failed_outcome(now_ms));
                    }
                    return Some(Err(t));
                }
                if self.online(i) {
                    self.pulls.set_phase(&vehicle, Phase::Read);
                } else if now_ms.saturating_sub(since_ms) >= WAKE_WAIT_MS {
                    let mut o = PullOutcome::new(PullState::Waking, now_ms, wake).said("not_online_yet", WAKING);
                    o.car_state = Some(self.cars[i].state.word().to_string());
                    self.pulls.finish(&vehicle, o);
                } else {
                    let gap = WAKE_LOOK_FIRST_MS.saturating_mul(1u64 << step.min(8)).min(WAKE_LOOK_MAX_MS);
                    let next_ms = now_ms + gap;
                    self.pulls.set_phase(&vehicle, Phase::Woken { since_ms, next_ms, step: step + 1 });
                }
                Some(Ok(()))
            }
        }
    }

    /// A pull's `vehicle_data` of car `i` (it is online).
    async fn pull_read(&mut self, i: usize, vehicle: &str, now_ms: u64) -> Result<(), u64> {
        self.count(now_ms);
        match self.data(i, now_ms).await {
            Ok(()) => {
                self.pulls.finish(vehicle, self.read_outcome(i, now_ms));
                Ok(())
            }
            Err(t) => {
                // a 401 refreshes the token first: the pull goes on after it
                if !self.force_refresh {
                    self.pulls.finish(vehicle, self.failed_outcome(now_ms));
                }
                Err(t)
            }
        }
    }

    /// "Wake and read": the wake-up of car `i` (asleep or offline), once.
    async fn pull_wake(&mut self, i: usize, vehicle: &str, now_ms: u64) -> Result<(), u64> {
        let Some(access) = self.creds.access.clone() else { return Err(now_ms + NEXT_MS) };
        let id = self.cars[i].tesla_id.clone();
        let car = self.cars[i].car;
        self.count(now_ms);
        let answer = self.tesla.wake_up(&access, &id).await;
        self.drain_streams();
        match answer {
            Ok(state) => {
                let entry = model::feed::Entry::new(now_ms, "wake_up").status(Some(200)).car(car);
                self.feed(entry.field("state", state.word()));
                tracing::info!(account = %self.id, vehicle = %vehicle, "an admin woke a Tesla car");
                self.unauthorized_once = false;
                if state == CarState::Online {
                    // awake already: read it now (the list says so at its next look too)
                    let c = &mut self.cars[i];
                    c.state = CarState::Online;
                    if c.data_due().is_none() {
                        c.mode = Mode::OnlineIdle;
                        c.idle_since_ms = None;
                        c.just_woke = true;
                    }
                    c.next_data_ms = now_ms;
                    self.pulls.set_phase(vehicle, Phase::Read);
                } else {
                    let next_ms = now_ms + WAKE_LOOK_FIRST_MS;
                    self.pulls.set_phase(vehicle, Phase::Woken { since_ms: now_ms, next_ms, step: 1 });
                }
                Ok(())
            }
            Err(e) => {
                self.feed(api_entry(now_ms, "wake_up", &e).car(car));
                let t = self.api_error(&e, now_ms);
                if !self.force_refresh {
                    self.pulls.finish(vehicle, self.failed_outcome(now_ms));
                }
                Err(t)
            }
        }
    }

    /// The connection's ring of what came in ([`model::feed`]): one item per request to Tesla. Never a token.
    fn feed(&self, e: model::feed::Entry) {
        model::feed::push(&format!("tesla:{}", self.id), e);
    }

    /// The new tokens of a refresh, now stored, in use.
    fn renewed(&mut self, account: Account, r: Renewed) {
        // Generation left behind: the next sync reads again what an admin changed meanwhile.
        self.account = account;
        self.creds = r.new;
        self.token_lifetime_ms = Some(r.lifetime_ms);
        self.force_refresh = false;
        self.backoff_step = 0;
    }

    /// New tokens could not be stored: they are kept ([`Renewal`]) and the save is tried again soon.
    fn not_saved(&mut self, e: &StoreError, now_ms: u64) -> u64 {
        // (said once, not at each try)
        if self.last_error.as_ref().is_none_or(|e| e.code != STORE_FAILED) {
            tracing::error!(account = %self.id, error = %e, "new Tesla tokens could not be stored; trying again");
            self.set_state(
                AccountState::Error,
                Some(err(STORE_FAILED, "the new tokens could not be stored", now_ms)),
                now_ms,
            );
        }
        self.back_off(now_ms, Some(self.cadence.backoff_first_ms))
    }

    /// Stores new tokens whose save failed, also while the account is paused. While it fails the account waits: the
    /// refresh token stored is spent, and is never sent again.
    fn save_unsaved(&mut self, now_ms: u64) {
        match self.store.save_unsaved(&self.renewal, &self.id) {
            Some(Ok(Some((a, r)))) => {
                tracing::info!(account = %self.id, "the new Tesla tokens are stored now");
                self.renewed(a, r);
                if self.last_error.as_ref().is_some_and(|e| e.code == STORE_FAILED) {
                    self.backoff_until_ms = 0;
                    self.last_error = None;
                    // (no read of Tesla: the time of the last one stays, and an account whose vehicles were never read
                    // still has its adding to end)
                    let state = if self.adding() { AccountState::Checking } else { AccountState::Ok };
                    self.write_state(state, true);
                    // (the next read that works is stored at once, not within the hour)
                    self.last_ok_written_ms = 0;
                }
            }
            Some(Err(e)) => {
                self.not_saved(&e, now_ms);
            }
            // none, or an admin signed in again meanwhile (the stored tokens are used)
            Some(Ok(None)) | None => {}
        }
    }

    async fn refresh(&mut self, now_ms: u64) -> Result<(), u64> {
        // One refresh of the account at a time. The poller this one replaced may have one out still: what it got is
        // stored once this has its turn, and the token it sent is spent.
        let turn = self.renewal.turn.clone().lock_owned().await;
        if self.renewal.is_unsaved() {
            // the next tick stores them first
            return Ok(());
        }
        match self.store.credentials(&self.id) {
            Ok(c) if c.refresh != self.creds.refresh || c.access != self.creds.access => {
                self.creds = c;
                self.force_refresh = false;
                return Ok(());
            }
            Ok(_) => {}
            // (what Tesla gave could not be stored either: nothing is sent)
            Err(e) => {
                self.note_error(err("account_unreadable", e.to_string(), now_ms));
                return Err(self.back_off(now_ms, None));
            }
        }
        self.count(now_ms);
        // Asked and stored in a task of its own: this poller may be stopped at any await (a settings change), and the
        // refresh token is spent once Tesla has the request.
        let (tesla, store, renewal) = (self.tesla.clone(), self.store.clone(), self.renewal.clone());
        let (id, sent) = (self.id.clone(), self.creds.refresh.clone());
        let task = tokio::spawn(async move {
            let _turn = turn;
            let t = tesla.refresh(&sent).await?;
            let lifetime_ms = t.expires_in_s.saturating_mul(1000);
            let new = Credentials {
                refresh: t.refresh.unwrap_or_else(|| sent.clone()),
                access: Some(t.access),
                access_expires_ms: now_ms.saturating_add(lifetime_ms),
            };
            // Stored before it is used: the old refresh token is spent now.
            Ok::<_, AuthError>(store.save_renewed(&renewal, &id, Renewed { new, replaced: sent, lifetime_ms }))
        });
        let answer = match task.await {
            Ok(a) => a,
            Err(_) => {
                self.note_error(err("refresh_cut_off", "the token refresh was cut off", now_ms));
                return Err(self.back_off(now_ms, None));
            }
        };
        let entry = model::feed::Entry::new(now_ms, "token_refresh");
        self.feed(match &answer {
            Ok(_) => entry.status(Some(200)),
            Err(e) => {
                let status = match e {
                    AuthError::Refused => Some(401),
                    AuthError::RateLimited { .. } => Some(429),
                    AuthError::Tesla { status } => Some(*status),
                    _ => None,
                };
                let code = if matches!(e, AuthError::RateLimited { .. }) { "rate_limited" } else { e.code() };
                entry.ok(false).status(status).code(code).message(e.to_string())
            }
        });
        match answer {
            Ok(Ok(Some((a, r)))) => {
                self.renewed(a, r);
                Ok(())
            }
            // an admin signed in again meanwhile: the next tick uses the stored tokens
            Ok(Ok(None)) => Ok(()),
            Ok(Err(e)) => Err(self.not_saved(&e, now_ms)),
            Err(AuthError::Refused) => {
                if self.store.credentials(&self.id).is_ok_and(|c| c.refresh != self.creds.refresh) {
                    return Ok(());
                }
                self.set_state(
                    AccountState::SignInNeeded,
                    Some(err("sign_in_needed", "Tesla refused the refresh token; sign in again", now_ms)),
                    now_ms,
                );
                for c in &mut self.cars {
                    c.sleeping();
                    c.mode = Mode::Off;
                }
                Err(now_ms + self.cadence.list_ms)
            }
            Err(AuthError::RateLimited { retry_after_s }) => Err(self.rate_limited(now_ms, retry_after_s)),
            Err(e) => {
                self.note_error(err(e.code(), e.to_string(), now_ms));
                Err(self.back_off(now_ms, None))
            }
        }
    }

    fn rate_wait(&self, retry_after_s: Option<u64>) -> u64 {
        retry_after_s
            .map_or(self.cadence.rate_limit_default_ms, |s| s.saturating_mul(1000))
            .clamp(self.cadence.rate_limit_min_ms, MAX_WAIT_MS.max(self.cadence.rate_limit_min_ms))
    }

    fn note_error(&mut self, e: ErrorInfo) {
        tracing::warn!(account = %self.id, code = %e.code, "tesla request failed");
        self.last_error = Some(e);
    }

    /// Handles an API error common to both calls. Returns when to come back.
    fn api_error(&mut self, e: &ApiError, now_ms: u64) -> u64 {
        match e {
            ApiError::Unauthorized if !self.unauthorized_once => {
                self.unauthorized_once = true;
                self.force_refresh = true;
                now_ms + NEXT_MS
            }
            ApiError::Unauthorized | ApiError::Forbidden => {
                self.set_state(
                    AccountState::Error,
                    Some(err("forbidden", "Tesla refuses this account's requests; trying again in an hour", now_ms)),
                    now_ms,
                );
                self.back_off(now_ms, Some(self.cadence.refused_retry_ms))
            }
            ApiError::EndpointGone => {
                self.set_state(
                    AccountState::Error,
                    Some(err("endpoint_gone", "Tesla closed the Owner API endpoint this server uses", now_ms)),
                    now_ms,
                );
                self.gone = true;
                now_ms + self.cadence.list_ms
            }
            ApiError::RateLimited { retry_after_s } => self.rate_limited(now_ms, *retry_after_s),
            other => {
                self.note_error(err(other.code(), other.to_string(), now_ms));
                self.back_off(now_ms, None)
            }
        }
    }

    /// Whether the account was stored but its adding never ended: its vehicles were never read (the server stopped, or
    /// an older server dropped the work when the browser went away meanwhile).
    fn adding(&self) -> bool {
        self.account.cars.is_empty() && self.account.last_ok_ms.is_none()
    }

    /// Ends the adding of an account ([`Poller::adding`]) with its vehicles, `list`, as the adding itself does. When
    /// every one of them is on another account here that works (the admin signed in again), this one is removed:
    /// `Ok(false)`.
    fn end_adding(&mut self, list: &[Vehicle], now_ms: u64) -> Result<bool, StoreError> {
        let tags: Vec<Option<String>> = list.iter().map(|v| v.vin.as_ref().map(|x| self.store.vin_tag(x))).collect();
        let fresh = fresh_matches(&[], list, self.sink.as_ref());
        // (the vehicles and the state in one write, the others read under its lock: of two such accounts of the same
        // vehicles one stays)
        let (account, auto) = self.store.update_with_others(&self.id, None, |a, _, others| {
            let elsewhere_ok = |t: &Option<String>| {
                let mut there = others.iter().filter(|o| o.state == AccountState::Ok).flat_map(|o| &o.cars);
                t.is_some() && there.any(|c| c.vin_tag == *t)
            };
            if !tags.is_empty() && tags.iter().all(elsewhere_ok) {
                return None;
            }
            merge_vehicles(&mut a.cars, list, &tags);
            a.state = AccountState::Ok;
            a.last_ok_ms = Some(now_ms);
            a.last_error = None;
            Some(auto_match_new(&mut a.cars, &fresh, &mut elsewhere(others)))
        })?;
        let Some(auto) = auto else {
            self.store.remove(&self.id)?;
            model::feed::forget(&format!("tesla:{}", self.id));
            tracing::info!(account = %self.id, "a Tesla account half added was removed: its cars are on another");
            return Ok(false);
        };
        tracing::info!(account = %self.id, cars = account.cars.len(), "the adding of a Tesla account was ended");
        self.account = account;
        self.last_ok_ms = Some(now_ms);
        self.last_error = None;
        self.rebuild_cars();
        self.sink.account_changed(&self.account);
        for c in self.account.cars.iter().filter(|c| auto.contains(&c.vehicle)) {
            self.sink.auto_matched(&self.account, c);
        }
        Ok(true)
    }

    async fn list(&mut self, now_ms: u64) -> Result<(), u64> {
        let Some(access) = self.creds.access.clone() else { return Err(now_ms + NEXT_MS) };
        let answer = self.tesla.products(&access).await;
        self.drain_streams();
        let list = match answer {
            Ok(l) => l,
            Err(e) => {
                self.feed(api_entry(now_ms, "vehicle_list", &e));
                return Err(self.api_error(&e, now_ms));
            }
        };
        let states: Vec<serde_json::Value> = list.iter().map(|v| serde_json::Value::from(v.state.word())).collect();
        self.feed(
            model::feed::Entry::new(now_ms, "vehicle_list")
                .status(Some(200))
                .field("vehicles", list.len())
                .field("states", states),
        );
        self.unauthorized_once = false;
        self.backoff_step = 0;
        if self.adding() {
            match self.end_adding(&list, now_ms) {
                Ok(true) => {}
                // (gone: the next tick ends)
                Ok(false) => return Err(now_ms + NEXT_MS),
                Err(e) => {
                    self.note_error(err("account_unreadable", e.to_string(), now_ms));
                    return Err(self.back_off(now_ms, None));
                }
            }
        }
        self.list_next_ms = now_ms + self.cadence.list_ms;
        self.set_state(AccountState::Ok, None, now_ms);
        for v in &list {
            if let Some(vin) = &v.vin {
                self.vins.insert(v.id.clone(), vin.clone());
            }
        }
        self.note_vehicles(&list);
        for i in 0..self.cars.len() {
            let Some(v) = list.iter().find(|v| v.id == self.cars[i].tesla_id) else {
                self.cars[i].last_error = Some(err("not_on_account", "Tesla no longer lists this car", now_ms));
                continue;
            };
            self.cars[i].last_poll_ms = Some(now_ms);
            self.cars[i].last_error = None;
            self.cars[i].state = v.state;
            // the car it is matched to (by an admin or by its VIN) is known to have this whole VIN from now on: another
            // source's vehicle of that VIN is matched to it at once (once per car and run)
            if let (Some(car), Some(vin)) = (self.cars[i].car, v.vin.as_ref())
                && self.cars[i].vin_noted != Some(car)
            {
                self.sink.whole_vin(car, vin);
                self.cars[i].vin_noted = Some(car);
            }
            let fact = match v.state {
                CarState::Online => Some(ApiState::Online),
                CarState::Asleep => Some(ApiState::Asleep),
                CarState::Offline => Some(ApiState::Offline),
                CarState::Unknown => None,
            };
            let c = &mut self.cars[i];
            match v.state {
                CarState::Online => {
                    if matches!(c.mode, Mode::WatchingList | Mode::Off | Mode::Backoff) {
                        // Awake on its own: look now.
                        c.mode = Mode::OnlineIdle;
                        c.next_data_ms = now_ms;
                        c.idle_since_ms = None;
                        c.just_woke = true;
                    }
                }
                CarState::Asleep | CarState::Offline => c.sleeping(),
                CarState::Unknown => {}
            }
            let f = fact.map(|s| self.fact(i, now_ms, s));
            self.send(i, &[], f);
        }
        Ok(())
    }

    /// Keeps the account's vehicle list up to date. A new vehicle whose whole VIN is that of exactly one car here, a
    /// car no vehicle of a Tesla account is matched to (and not a vehicle an admin left out on another account), is
    /// matched to it at once and read from now on; any other new vehicle waits for an admin to match it.
    fn note_vehicles(&mut self, list: &[Vehicle]) {
        let known = &self.account.cars;
        let changed = list.iter().any(|v| match known.iter().find(|c| c.tesla_id == v.id) {
            None => true,
            Some(c) => {
                c.display_name != v.display_name
                    || (c.tesla_vehicle_id.is_none() && v.vehicle_id.is_some())
                    // its tag was left behind (a plain export restored here): made again with this server's key
                    || (c.vin_tag.is_none() && v.vin.is_some())
            }
        });
        if !changed {
            return;
        }
        let tags: Vec<Option<String>> = list.iter().map(|v| v.vin.as_ref().map(|x| self.store.vin_tag(x))).collect();
        let fresh = fresh_matches(&self.account.cars, list, self.sink.as_ref());
        let r = if fresh.is_empty() {
            self.store.update(&self.id, None, |a, _| {
                merge_vehicles(&mut a.cars, list, &tags);
                Vec::<String>::new()
            })
        } else {
            // the other accounts are read under the store's lock: two accounts that see the same new vehicle at
            // once cannot both match it
            self.store.update_with_others(&self.id, None, |a, _, others| {
                merge_vehicles(&mut a.cars, list, &tags);
                auto_match_new(&mut a.cars, &fresh, &mut elsewhere(others))
            })
        };
        if let Ok((a, auto)) = r {
            self.account = a;
            self.generation = self.store.generation();
            self.rebuild_cars();
            for v in &auto {
                if let Some(c) = self.account.cars.iter().find(|c| &c.vehicle == v) {
                    tracing::info!(account = %self.id, vehicle = %v, "a new Tesla vehicle was matched by its VIN");
                    self.sink.auto_matched(&self.account, c);
                }
            }
        }
    }

    async fn data(&mut self, i: usize, now_ms: u64) -> Result<(), u64> {
        let Some(access) = self.creds.access.clone() else { return Err(now_ms + NEXT_MS) };
        let c = &self.cars[i];
        let location = match self.account.location {
            Location::Always => true,
            Location::Never => false,
            Location::DrivingOrCharging => c.just_woke || matches!(c.mode, Mode::Driving | Mode::Charging),
        };
        let id = c.tesla_id.clone();
        self.cars[i].last_poll_ms = Some(now_ms);
        let answer = self.tesla.vehicle_data(&access, &id, location).await;
        // What the stream sent while the request was out goes in before the stream can be closed.
        self.drain_streams();
        let car = self.cars[i].car;
        match &answer {
            Ok(_) => {}
            Err(ApiError::Unavailable) => self.feed(
                model::feed::Entry::new(now_ms, "vehicle_data")
                    .status(Some(408))
                    .code("unavailable")
                    .car(car)
                    .field("state", "asleep_or_offline"),
            ),
            Err(e) => self.feed(api_entry(now_ms, "vehicle_data", e).car(car)),
        }
        let v = match answer {
            Ok(v) => v,
            Err(ApiError::Unavailable) => {
                // Asleep, offline or a weak signal: never woken; the list tells when it is back.
                self.cars[i].sleeping();
                self.cars[i].state = CarState::Unknown;
                self.list_next_ms = self.list_next_ms.min(now_ms + self.cadence.list_ms);
                return Ok(());
            }
            Err(ApiError::NotFound) => {
                self.cars[i].sleeping();
                self.cars[i].last_error = Some(err("not_found", "Tesla does not know this car", now_ms));
                self.list_next_ms = now_ms;
                return Ok(());
            }
            Err(e) => return Err(self.api_error(&e, now_ms)),
        };
        self.unauthorized_once = false;
        self.backoff_step = 0;
        self.set_state(AccountState::Ok, None, now_ms);
        let r = convert::reading(&v, now_ms);
        let mut entry = model::feed::Entry::new(now_ms, "vehicle_data")
            .status(Some(200))
            .car(car)
            .field("state", "online")
            .field("soc", r.sample.soc)
            .field("charging", r.sample.charging)
            .field("speed_kmh", r.sample.speed_kmh)
            .field("odometer_km", r.sample.odometer_km)
            .field("location", location);
        if let (Some(lat), Some(lon)) = (r.sample.lat, r.sample.lon) {
            entry = entry.private_field("lat", lat).private_field("lon", lon);
        }
        self.feed(entry);
        self.take_reading(i, r, now_ms);
        Ok(())
    }

    fn take_reading(&mut self, i: usize, r: Reading, now_ms: u64) {
        let fact = self.fact(i, now_ms, ApiState::Online);
        self.send(i, std::slice::from_ref(&r.sample), Some(fact));
        if let Some(car) = self.cars[i].car {
            let told = self.cars[i].last_meta.as_ref().is_some_and(|m| {
                r.meta.at_ms < m.at_ms.saturating_add(META_AGAIN_MS)
                    && ApiMeta { at_ms: m.at_ms, ..r.meta.clone() } == *m
            });
            if !told {
                if let Err(e) = self.sink.meta(car, &r.meta) {
                    tracing::warn!(account = %self.id, error = %e, "Tesla values could not be stored");
                }
                self.cars[i].last_meta = Some(r.meta.clone());
            }
        }
        let cad = self.cadence.clone();
        let c = &mut self.cars[i];
        if r.activity.charging && r.meta.fast_charger_type.is_some() {
            c.dc = true;
        } else if !r.activity.charging && c.dc {
            // a DC charge ended: Tesla bills it shortly
            c.dc = false;
            if cad.invoices {
                self.inv.soon(now_ms, cad.invoice_after_dc_ms);
            }
        }
        c.state = CarState::Online;
        c.known.note(&r.sample);
        c.last_data_ms = Some(now_ms);
        c.last_error = None;
        c.just_woke = false;
        let a = r.activity;
        if a.driving {
            c.mode = Mode::Driving;
            c.idle_since_ms = None;
        } else {
            c.stream = None;
            c.stream_refusals = 0;
            c.no_stream_until_ms = 0;
            if a.charging {
                c.mode = Mode::Charging;
                c.idle_since_ms = None;
            } else if a.busy {
                c.mode = Mode::OnlineIdle;
                c.idle_since_ms = Some(now_ms);
            } else {
                let since = *c.idle_since_ms.get_or_insert(now_ms);
                // Still idle after a quiet window: straight back to waiting, no more polling meanwhile.
                if c.mode == Mode::LettingSleep || now_ms >= since + cad.idle_before_sleep_ms {
                    c.mode = Mode::LettingSleep;
                    c.quiet_until_ms = now_ms + cad.quiet_ms;
                } else {
                    c.mode = Mode::OnlineIdle;
                }
            }
        }
        if c.mode == Mode::Driving
            && c.stream.is_none()
            && c.stream_refusals < 2
            && now_ms >= c.no_stream_until_ms
            && let (Some(tag), Some(access)) = (c.tag.clone(), self.creds.access.as_ref())
        {
            c.stream = self.streamer.open(&tag, access);
            (c.bad_records, c.bad_said) = (0, false);
        }
        let gap = match c.mode {
            Mode::Driving => cad.driving_ms,
            Mode::Charging => cad.charging_ms,
            _ => cad.idle_ms,
        };
        c.next_data_ms = now_ms + gap;
    }
}

/// Adds vehicles the account did not have, and keeps names and streaming ids current.
fn merge_vehicles(cars: &mut Vec<AccountCar>, list: &[Vehicle], tags: &[Option<String>]) {
    for (v, tag) in list.iter().zip(tags) {
        // the car it is, by Tesla's id (stable for an account); a car whose tag was left behind (a plain export
        // restored here) takes this server's tag, its match kept
        if let Some(c) = cars.iter_mut().find(|c| c.tesla_id == v.id) {
            c.display_name.clone_from(&v.display_name);
            if v.vehicle_id.is_some() {
                c.tesla_vehicle_id.clone_from(&v.vehicle_id);
            }
            if c.vin_tag.is_none() {
                c.vin_tag.clone_from(tag);
            }
            continue;
        }
        let next = cars.iter().filter_map(|c| c.vehicle.strip_prefix("tv")?.parse::<u64>().ok()).max().unwrap_or(0) + 1;
        let info = v.vin.as_ref().and_then(|x| timeline::decode_vin(x.expose(), 0));
        cars.push(AccountCar {
            vehicle: format!("tv{next}"),
            tesla_id: v.id.clone(),
            tesla_vehicle_id: v.vehicle_id.clone(),
            vin_prefix: info.as_ref().map(|i| i.vin_prefix.clone()),
            vin_tag: tag.clone(),
            model: info.as_ref().and_then(|i| i.model),
            year: info.as_ref().and_then(|i| i.year),
            display_name: v.display_name.clone(),
            matched: None,
        });
    }
}

/// The vehicles of `list` not on the account yet (`known`) whose whole VIN is that of exactly one car here: (Tesla's
/// id, that car). The sink is asked only for those.
pub(crate) fn fresh_matches<S: Sink + ?Sized>(
    known: &[AccountCar],
    list: &[Vehicle],
    sink: &S,
) -> Vec<(String, CarId)> {
    list.iter()
        .filter(|v| !known.iter().any(|c| c.tesla_id == v.id))
        .filter_map(|v| Some((v.id.clone(), sink.car_for_vin(v.vin.as_ref()?)?)))
        .collect()
}

/// What the other Tesla accounts here (`others`) hold against an automatic match: the cars their vehicles are
/// matched to, and their vehicles an admin left out.
pub(crate) fn elsewhere(others: &[Account]) -> Elsewhere {
    Elsewhere::of(others.iter().flat_map(|a| &a.cars).map(|c| (c.matched, c.vin_tag.clone())))
}

/// Matches each vehicle of `fresh` (Tesla's id, the car its whole VIN is) that nobody matched yet to its car, unless
/// that car is taken (by another account, or on this account already) or the same vehicle is left out on another
/// account. A vehicle an admin matched, left out or asked a new car for keeps that. Returns the vehicles matched
/// (`tv1` ...).
pub(crate) fn auto_match_new(
    cars: &mut [AccountCar],
    fresh: &[(String, CarId)],
    elsewhere: &mut Elsewhere,
) -> Vec<String> {
    elsewhere.taken.extend(crate::store::matched_cars(cars.iter().map(|c| c.matched)));
    let mut out = Vec::new();
    for (tesla_id, car) in fresh {
        let Some(c) = cars.iter_mut().find(|c| &c.tesla_id == tesla_id && c.matched.is_none()) else { continue };
        if let Some(m) = elsewhere.auto_match(Some(*car), c.vin_tag.as_deref()) {
            c.matched = Some(m);
            elsewhere.taken.push(*car);
            out.push(c.vehicle.clone());
        }
    }
    out
}

pub(crate) fn account_cars(list: &[Vehicle], store: &Store) -> Vec<AccountCar> {
    let mut cars = Vec::new();
    let tags: Vec<Option<String>> = list.iter().map(|v| v.vin.as_ref().map(|x| store.vin_tag(x))).collect();
    merge_vehicles(&mut cars, list, &tags);
    cars
}

/// Where "now" comes from (tests use their own).
pub trait Clock: Send + Sync + 'static {
    fn now_ms(&self) -> u64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }
}

impl<T: Tesla, S: Sink, St: Streamer> Poller<T, S, St> {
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
            let until = tokio::time::Instant::now() + std::time::Duration::from_millis(wait);
            loop {
                tokio::select! {
                    () = tokio::time::sleep_until(until) => break,
                    () = wake.notified() => break,
                    // a stream record goes to the sink the moment it arrives, not at the next tick (no request to
                    // Tesla is made here: those stay on the tick's due times)
                    () = self.stream_ready() => {
                        self.drain_streams();
                        if let Ok(mut s) = status.lock() {
                            *s = Some(self.status());
                        }
                        // a refused stream or a stream that ended is for the tick to follow up
                        if self.force_refresh || self.cars.iter().any(|c| c.mode == Mode::Driving && c.stream.is_none()) {
                            break;
                        }
                    }
                }
            }
        }
        if let Ok(mut s) = status.lock() {
            *s = None;
        }
    }
}

/// A PDF to download: the session's key, Tesla's id of the invoice, the vehicle.
type PdfWanted = (String, String, Option<String>);

/// The next invoice request: a page of a vehicle's history (Tesla's id of it), or a PDF.
enum InvoiceWork {
    Backfill(String),
    Check(String),
    Pdf(PdfWanted),
}

/// The invoice reads ([`crate::invoices`]): one request per tick, after the cars, within the day's caps.
impl<T: Tesla, S: Sink, St: Streamer> Poller<T, S, St> {
    /// The vehicles whose history can be read now: (Tesla's id, the car it is matched to).
    fn invoice_vehicles(&self) -> Vec<(String, Option<CarId>)> {
        self.account
            .cars
            .iter()
            .filter(|c| c.matched != Some(Match::LeaveOut) && self.vins.contains_key(&c.tesla_id))
            .map(|c| {
                let car = match c.matched {
                    Some(Match::Car { car }) => Some(car),
                    _ => None,
                };
                (c.tesla_id.clone(), car)
            })
            .collect()
    }

    /// The PDF to ask for next and when: of those due the ones never tried first (oldest first), so one that fails
    /// each time holds up no other, then the one tried longest ago.
    fn invoice_pdf_next(&self, now_ms: u64) -> Option<(u64, PdfWanted)> {
        self.sink
            .invoice_pdfs_wanted(&self.id)
            .into_iter()
            .map(|w| {
                let tried = self.inv.pdf_failed.get(&w.0).map(|(t, _)| *t);
                (tried, w)
            })
            .min_by_key(|(tried, _)| (tried.map_or(now_ms, |t| t.max(now_ms)), *tried))
            .map(|(tried, w)| (tried.unwrap_or(now_ms), w))
    }

    /// When the next invoice request is due (none: invoices off, nothing to read, or no VIN known yet), and which it
    /// is (none: a daily check to start then). First the pages of the histories, each when its own wait is over, then
    /// the PDFs: a vehicle whose history is refused holds up nothing else.
    fn invoice_due(&mut self, now_ms: u64) -> Option<(u64, Option<InvoiceWork>)> {
        if !self.cadence.invoices || self.account.state != AccountState::Ok {
            return None;
        }
        self.creds.access.as_ref()?;
        self.http_ownership()?;
        let vehicles = self.invoice_vehicles();
        if vehicles.is_empty() {
            return None;
        }
        // a vehicle matched to another car (or first matched) since its history was read, or read an older way
        // ([`crate::invoices::READ_AS`]): read it again, so its sessions carry the car (a backfill read before the
        // match left them with none, and they matched nothing) and are stored as they are read now
        for tid in self.inv.rematched(&vehicles) {
            tracing::info!(account = %self.id, vehicle = %tid, "tesla invoices: the vehicle's match or how sessions are read changed, reading its history again");
        }
        let here = |tid: &String| vehicles.iter().any(|(t, _)| t == tid);
        self.inv.checks.retain(|tid, _| here(tid));
        // (nor is a vehicle not read any more still in trouble)
        for (tid, b) in &mut self.inv.backfill {
            if !here(tid) {
                b.walk.error = None;
            }
        }
        for (tid, car) in &vehicles {
            self.inv.start(tid, *car);
        }
        // the daily check (or the look after a DC charge) of each vehicle whose newest sessions were read; one still
        // under way goes on where it is
        let read: Vec<&String> = vehicles
            .iter()
            .map(|(t, _)| t)
            .filter(|t| self.inv.backfill.get(*t).is_some_and(|b| b.checkable()))
            .collect();
        if !read.is_empty() && now_ms >= self.inv.next_check_ms {
            for tid in &read {
                let way = self.inv.check_way(tid);
                self.inv.checks.entry((*tid).clone()).or_insert_with(|| crate::invoices::Walk::new(way));
            }
            self.inv.next_check_ms = now_ms.saturating_add(self.cadence.invoice_check_ms);
        }
        // (a history that ended at a failing page is asked for that page again, once a day)
        let backfills = vehicles.iter().filter_map(|(tid, _)| {
            let b = self.inv.backfill.get(tid)?;
            (!b.done || b.ended_by_error).then(|| (b.walk.retry_ms, Some(InvoiceWork::Backfill(tid.clone()))))
        });
        let checks = self.inv.checks.iter().map(|(t, w)| (w.retry_ms, Some(InvoiceWork::Check(t.clone()))));
        let mut next = backfills.chain(checks).min_by_key(|(t, _)| (*t).max(now_ms));
        if next.as_ref().is_none_or(|(t, _)| *t > now_ms) {
            let pdf = self.invoice_pdf_next(now_ms).map(|(t, w)| (t, Some(InvoiceWork::Pdf(w))));
            let check = (!read.is_empty()).then_some((self.inv.next_check_ms, None));
            next = next.into_iter().chain(pdf).chain(check).min_by_key(|(t, _)| (*t).max(now_ms));
        }
        next.map(|(t, work)| (t.max(now_ms).max(self.inv.wait_until_ms), work))
    }

    fn http_ownership(&self) -> Option<()> {
        // a China account has no host for the charging history: never asked
        (self.account.region == crate::Region::Global).then_some(())
    }

    /// The vehicle of a whole VIN: as Tesla lists it, or, for one that left the account, by the tag kept of its VIN.
    fn car_of_vin(&self, vin: &crate::FullVin) -> Option<&AccountCar> {
        let cars = &self.account.cars;
        let listed = self.vins.iter().find(|(_, v)| *v == vin);
        listed.and_then(|(tid, _)| cars.iter().find(|c| c.tesla_id == *tid)).or_else(|| {
            let tag = self.store.vin_tag(vin);
            cars.iter().find(|c| c.vin_tag.as_ref() == Some(&tag))
        })
    }

    /// The sessions of a page as the sink takes them, each of the vehicle its own VIN says: one of a car never on the
    /// account goes to none, one of a car left out is not kept. One that names no VIN is of the vehicle `asked` for,
    /// but over GraphQL, which may list every car's: there it is of none, and says nothing of a session known already.
    fn found(
        &self,
        page: &crate::invoices::Page,
        way: crate::invoices::Way,
        asked: &str,
    ) -> Vec<crate::invoices::Found> {
        let every_car = way == crate::invoices::Way::Graphql;
        page.sessions
            .iter()
            .filter_map(|s| {
                let key = crate::invoices::key_of(&s.id)?;
                let c = match &s.vin {
                    Some(v) => self.car_of_vin(v),
                    None if every_car && self.sink.invoice_known(&key) => return None,
                    None if every_car => None,
                    None => self.account.cars.iter().find(|c| c.tesla_id == asked),
                };
                let car = match c.and_then(|c| c.matched) {
                    Some(Match::LeaveOut) => return None,
                    Some(Match::Car { car }) => Some(car),
                    _ => None,
                };
                Some(crate::invoices::Found {
                    key,
                    account: self.id.clone(),
                    vehicle: c.map(|c| c.vehicle.clone()),
                    car,
                    session: s.clone(),
                })
            })
            .collect()
    }

    /// A history or PDF request failed. Never changes the account's state: the cars go on being read.
    fn invoice_error(&mut self, e: &ApiError, now_ms: u64) -> Result<(), u64> {
        match e {
            ApiError::Unauthorized if !self.unauthorized_once => {
                self.unauthorized_once = true;
                self.force_refresh = true;
                Ok(())
            }
            ApiError::RateLimited { retry_after_s } => {
                let until = self.rate_limited(now_ms, *retry_after_s);
                let wait = until.saturating_sub(now_ms);
                self.inv.note_error(err("rate_limited", "Tesla is limiting requests", now_ms), wait, wait);
                Err(until)
            }
            other => {
                let e = self.invoice_trouble(other, now_ms);
                let (first, max) = (self.cadence.invoice_error_first_ms, self.cadence.invoice_error_max_ms);
                self.inv.note_error(e, first, max);
                Ok(())
            }
        }
    }

    /// What the status says of a failed invoice request.
    fn invoice_trouble(&self, e: &ApiError, now_ms: u64) -> ErrorInfo {
        let message = match e {
            ApiError::Forbidden | ApiError::Unauthorized => "Tesla refuses this account's charging history".to_string(),
            ApiError::EndpointGone | ApiError::NotFound => {
                "Tesla's charging history is not there for this account".to_string()
            }
            o => o.to_string(),
        };
        tracing::warn!(account = %self.id, code = e.code(), "tesla invoice request failed");
        err(e.code(), message, now_ms)
    }

    /// The page to read next of a vehicle's history (its check's, or its backfill's) failed: only that history waits.
    fn invoice_page_waits(&mut self, tid: &str, check: bool, e: ErrorInfo) {
        let (first, max) = (self.cadence.invoice_error_first_ms, self.cadence.invoice_error_max_ms);
        if let Some(w) = self.inv.walk(tid, check) {
            w.wait(e.clone(), first, max);
        }
        self.inv.last_error = Some(e);
    }

    /// A vehicle's check or backfill came to an end, the backfill's one way of asking: it may go on with the next.
    fn invoice_walk_over(&mut self, tid: &str, check: bool, end: crate::invoices::End, now_ms: u64) {
        if let Some((way, page)) = self.inv.walk(tid, check).map(|w| (w.way, w.next_page)) {
            tracing::info!(account = %self.id, vehicle = %tid, check, ?way, page, end = end.word(), "tesla invoices: a read of the history ended");
        }
        if check {
            self.inv.checked(tid, end, now_ms);
        } else {
            self.inv.backfilled(tid, end, now_ms, self.cadence.invoice_check_ms);
        }
        self.inv.note_ok();
    }

    /// Reads the next page of a vehicle's history and keeps its sessions. The backfill reads every page, once, up to an
    /// empty one (Tesla may give fewer records than asked for on every page), one way of asking after another until
    /// one reached the oldest session; a check the first ones, up to a session that led the history when it was last
    /// read.
    async fn invoice_page(&mut self, access: &crate::Secret, tid: &str, check: bool, now_ms: u64) -> Result<(), u64> {
        use crate::invoices::{Failure, Refused, Way};
        let Some(vin) = self.vins.get(tid).cloned() else { return Ok(()) };
        let Some((way, page)) = self.inv.walk(tid, check).map(|w| (w.way, w.next_page)) else { return Ok(()) };
        let answer = self.tesla.charging_history(access, &vin, way, page).await;
        self.drain_streams();
        let p = match answer {
            Ok(p) => p,
            Err(e) => {
                // of the whole account: the connection, a limit, a token to renew. Not from GraphQL's own host, where
                // it says nothing of the others: the cars, the PDFs and the checks do not wait for it
                let too_large = matches!(e, ApiError::Http(HttpError::TooLarge));
                let account = matches!(e, ApiError::Http(_) | ApiError::RateLimited { .. }) && !too_large;
                let renew = e == ApiError::Unauthorized && !self.unauthorized_once;
                if way != Way::Graphql && (account || renew) {
                    return self.invoice_error(&e, now_ms);
                }
                let why = match e {
                    ApiError::NotFound | ApiError::Tesla { status: 400..=499 } => Failure::Gone,
                    ApiError::Unavailable | ApiError::Tesla { status: 500.. } => Failure::Passing,
                    _ if account => Failure::Passing,
                    _ => Failure::Refused,
                };
                match self.inv.walk(tid, check).map(|w| w.refused(why)) {
                    Some(Refused::Later) => {
                        let trouble = self.invoice_trouble(&e, now_ms);
                        self.invoice_page_waits(tid, check, trouble);
                        // (GraphQL's limit: at least as long as it asks)
                        if let ApiError::RateLimited { retry_after_s: Some(s) } = e
                            && let Some(w) = self.inv.walk(tid, check)
                        {
                            let asked = now_ms.saturating_add(s.saturating_mul(1000).min(MAX_WAIT_MS));
                            w.retry_ms = w.retry_ms.max(asked);
                        }
                    }
                    Some(Refused::Over(end)) => self.invoice_walk_over(tid, check, end, now_ms),
                    Some(Refused::Next) | None => {}
                }
                return Ok(());
            }
        };
        self.unauthorized_once = false;
        let found = self.found(&p, way, tid);
        let fresh = found.iter().filter(|f| !self.sink.invoice_known(&f.key)).count() as u64;
        if let Err(e) = self.sink.invoices(&found) {
            tracing::warn!(account = %self.id, error = %e, "Tesla invoices could not be stored");
            self.invoice_page_waits(tid, check, err("store_failed", "the sessions could not be stored", now_ms));
            return Ok(());
        }
        let readable = p.keys().len();
        if readable < p.records {
            tracing::warn!(account = %self.id, vehicle = %tid, ?way, page, records = p.records, readable, "tesla invoices: records of the history could not be read");
        }
        if readable > 0 && way != Way::OldestFirst && self.inv.newest_by.is_none() {
            self.inv.newest_by = Some(way);
        }
        let end = if check {
            let known = self.inv.backfill.get(tid).map(|b| b.walk.top.clone()).unwrap_or_default();
            self.inv.walk(tid, check).and_then(|w| w.read(&p, &known))
        } else if let Some(b) = self.inv.backfill.get_mut(tid) {
            b.found += fresh;
            (b.done, b.ended_by_error, b.end) = (false, false, None);
            b.walk.read(&p, &[])
        } else {
            None
        };
        match end {
            Some(end) => self.invoice_walk_over(tid, check, end, now_ms),
            None => self.inv.note_ok(),
        }
        Ok(())
    }

    async fn invoice_step(&mut self, work: InvoiceWork, now_ms: u64) -> Result<(), u64> {
        let Some(access) = self.creds.access.clone() else { return Ok(()) };
        let (key, id, vehicle) = match work {
            InvoiceWork::Backfill(tid) => return self.invoice_page(&access, &tid, false, now_ms).await,
            InvoiceWork::Check(tid) => return self.invoice_page(&access, &tid, true, now_ms).await,
            InvoiceWork::Pdf(wanted) => wanted,
        };
        let vin = vehicle
            .and_then(|v| self.account.cars.iter().find(|c| c.vehicle == v))
            .and_then(|c| self.vins.get(&c.tesla_id).cloned());
        let answer = self.tesla.invoice_pdf(&access, &id, vin.as_ref()).await;
        self.drain_streams();
        match answer {
            Ok(pdf) => match self.sink.invoice_pdf(&key, &pdf) {
                Ok(true) => {
                    self.inv.pdf_failed.remove(&key);
                    self.inv.note_ok();
                }
                Ok(false) => self.pdf_failed(&key, now_ms),
                // this server's trouble, not the PDF's: not counted as a try
                Err(e) => {
                    tracing::warn!(account = %self.id, error = %e, "a Tesla invoice's PDF could not be stored");
                    let (first, max) = (self.cadence.invoice_error_first_ms, self.cadence.invoice_error_max_ms);
                    self.inv.note_error(err("store_failed", "the PDF could not be stored", now_ms), first, max);
                    self.pdf_behind(&key, now_ms);
                }
            },
            Err(e @ (ApiError::Unauthorized | ApiError::RateLimited { .. })) => {
                // (a 401 has the token renewed and this PDF asked again; one after that may be of this PDF alone)
                if e == ApiError::Unauthorized && self.unauthorized_once {
                    self.pdf_behind(&key, now_ms);
                }
                self.invoice_error(&e, now_ms)?;
            }
            // (too large is the PDF's own doing, and stays so)
            Err(ApiError::Http(HttpError::TooLarge)) => self.pdf_failed(&key, now_ms),
            Err(ApiError::Http(e)) => {
                self.pdf_behind(&key, now_ms);
                self.invoice_error(&ApiError::Http(e), now_ms)?;
            }
            Err(_) => self.pdf_failed(&key, now_ms),
        }
        Ok(())
    }

    /// An invoice Tesla would not give (or that is not a PDF): tried again a day later, after a few times a month
    /// later.
    fn pdf_failed(&mut self, key: &str, now_ms: u64) {
        use crate::invoices::{PDF_RETRY_LATE_MS, PDF_RETRY_MS, PDF_TRIES};
        let tries = self.inv.pdf_failed.get(key).map_or(0, |(_, n)| *n).saturating_add(1);
        let wait = if tries >= PDF_TRIES { PDF_RETRY_LATE_MS } else { PDF_RETRY_MS };
        self.inv.pdf_failed.insert(key.to_string(), (now_ms.saturating_add(wait), tries));
    }

    /// A PDF whose request broke, no fault of the PDF as far as is known: due as before, but after the others.
    fn pdf_behind(&mut self, key: &str, now_ms: u64) {
        self.inv.pdf_failed.entry(key.to_string()).or_default().0 = now_ms;
    }
}

/// A request that failed, as the connection's ring keeps it: its status and code, never the address or a token.
fn api_entry(now_ms: u64, kind: &str, e: &ApiError) -> model::feed::Entry {
    let status = match e {
        ApiError::Unauthorized => Some(401),
        ApiError::Forbidden => Some(403),
        ApiError::NotFound => Some(404),
        ApiError::Unavailable => Some(408),
        ApiError::EndpointGone => Some(410),
        ApiError::RateLimited { .. } => Some(429),
        ApiError::Redirect { status } | ApiError::Tesla { status } => Some(*status),
        ApiError::Http(_) | ApiError::BadAnswer => None,
    };
    let code = if matches!(e, ApiError::RateLimited { .. }) { "rate_limited" } else { e.code() };
    let mut entry = model::feed::Entry::new(now_ms, kind).ok(false).status(status).code(code).message(e.to_string());
    if let ApiError::RateLimited { retry_after_s } = e {
        entry = entry.field("retry_after_s", *retry_after_s);
    }
    entry
}

#[cfg(test)]
mod merge_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const VIN: &str = "5YJ3E1EA0PF000123";

    fn listed(id: &str) -> Vehicle {
        Vehicle {
            id: id.into(),
            vehicle_id: None,
            vin: Some(crate::FullVin::new(VIN)),
            display_name: Some("Comet".into()),
            state: crate::api::CarState::Unknown,
        }
    }

    #[test]
    fn a_car_whose_tag_was_left_behind_takes_the_new_tag_by_its_tesla_id_only() {
        let prefix = timeline::decode_vin(VIN, 0).unwrap().vin_prefix;
        let restored = AccountCar {
            vehicle: "tv1".into(),
            tesla_id: "111".into(),
            tesla_vehicle_id: None,
            vin_prefix: Some(prefix.clone()),
            vin_tag: None,
            model: Some('3'),
            year: Some(2023),
            display_name: None,
            matched: Some(crate::store::Match::Car { car: 7 }),
        };
        // the same Tesla id: the tag is made again, the match kept
        let mut cars = vec![restored.clone()];
        merge_vehicles(&mut cars, &[listed("111")], &[Some("tag-x".into())]);
        assert_eq!(cars.len(), 1);
        assert_eq!(cars[0].vin_tag.as_deref(), Some("tag-x"));
        assert_eq!(cars[0].matched, restored.matched);
        // another car of the same VIN prefix in the list, before or after it: never given the restored car's row
        for order in [["333", "111"], ["111", "333"]] {
            let mut cars = vec![restored.clone()];
            let list: Vec<Vehicle> = order.iter().map(|id| listed(id)).collect();
            let tags: Vec<Option<String>> = order.iter().map(|id| Some(format!("tag-{id}"))).collect();
            merge_vehicles(&mut cars, &list, &tags);
            assert_eq!(cars.len(), 2, "{order:?}: {cars:?}");
            let x = cars.iter().find(|c| c.tesla_id == "111").unwrap();
            assert_eq!((x.vin_tag.as_deref(), x.matched), (Some("tag-111"), restored.matched), "{order:?}");
            let y = cars.iter().find(|c| c.tesla_id == "333").unwrap();
            assert_eq!((y.vin_tag.as_deref(), y.matched), (Some("tag-333"), None), "{order:?}");
        }
    }

    /// A sink that knows one car's whole VIN (made up), as the engine knows it from an import.
    struct VinSink(&'static str, CarId);

    impl Sink for VinSink {
        fn new_car(&self, _car: &NewCar) -> Result<CarId, SinkError> {
            Err(SinkError("not here".into()))
        }
        fn points(&self, _car: CarId, _samples: &[Sample], _facts: &[ApiFact]) -> Result<(), SinkError> {
            Ok(())
        }
        fn meta(&self, _car: CarId, _meta: &ApiMeta) -> Result<(), SinkError> {
            Ok(())
        }
        fn car_for_vin(&self, vin: &crate::FullVin) -> Option<CarId> {
            (vin.expose() == self.0).then_some(self.1)
        }
    }

    fn listed_vin(id: &str, vin: &str) -> Vehicle {
        Vehicle { vin: Some(crate::FullVin::new(vin)), ..listed(id) }
    }

    #[test]
    fn a_new_vehicle_whose_whole_vin_is_a_car_here_is_matched_to_it_at_once() {
        let sink = VinSink(VIN, 7);
        let list = [listed("111")];
        let mut cars: Vec<AccountCar> = Vec::new();
        let fresh = fresh_matches(&cars, &list, &sink);
        assert_eq!(fresh, vec![("111".to_string(), 7)]);
        merge_vehicles(&mut cars, &list, &[Some("tag-111".into())]);
        let auto = auto_match_new(&mut cars, &fresh, &mut Elsewhere::default());
        assert_eq!(auto, vec!["tv1".to_string()]);
        assert_eq!(cars[0].matched, Some(Match::Car { car: 7 }));
    }

    #[test]
    fn a_vin_prefix_alone_or_no_car_never_matches() {
        // the same prefix, another serial: the sink knows no car of that whole VIN
        let sink = VinSink(VIN, 7);
        let list = [listed_vin("222", "5YJ3E1EA0PF000999")];
        assert!(fresh_matches(&[], &list, &sink).is_empty());
        // no VIN at all
        let no_vin = [Vehicle { vin: None, ..listed("333") }];
        assert!(fresh_matches(&[], &no_vin, &sink).is_empty());
        // no car (or more than one car: the sink answers none then)
        assert!(fresh_matches(&[], &[listed("111")], &VinSink("5YJ3E1EA0PF000555", 7)).is_empty());
    }

    #[test]
    fn a_car_matched_elsewhere_or_a_choice_already_made_is_never_overridden() {
        let fresh = vec![("111".to_string(), 7)];
        // the car is matched to a vehicle of another Tesla account
        let mut cars = Vec::new();
        merge_vehicles(&mut cars, &[listed("111")], &[None]);
        let mut taken = Elsewhere { taken: vec![7], left_out: Vec::new() };
        assert!(auto_match_new(&mut cars, &fresh, &mut taken).is_empty());
        assert_eq!(cars[0].matched, None);
        // ... or to another vehicle of this account
        let mut cars = Vec::new();
        merge_vehicles(&mut cars, &[listed("999"), listed("111")], &[None, None]);
        cars[0].matched = Some(Match::Car { car: 7 });
        assert!(auto_match_new(&mut cars, &fresh, &mut Elsewhere::default()).is_empty());
        assert_eq!(cars[1].matched, None);
        // an admin's choice stays: left out, a new car, another car
        for m in [Match::LeaveOut, Match::New, Match::Car { car: 9 }] {
            let mut cars = Vec::new();
            merge_vehicles(&mut cars, &[listed("111")], &[None]);
            cars[0].matched = Some(m);
            assert!(auto_match_new(&mut cars, &fresh, &mut Elsewhere::default()).is_empty(), "{m:?}");
            assert_eq!(cars[0].matched, Some(m));
        }
        // and a vehicle already on the account is not fresh: the sink is not asked for it
        let known = cars;
        assert!(fresh_matches(&known, &[listed("111")], &VinSink(VIN, 7)).is_empty());
    }

    #[test]
    fn a_vehicle_left_out_on_another_account_is_never_matched_by_its_vin() {
        let fresh = vec![("111".to_string(), 7)];
        let other = |m: Match, tag: &str| Account {
            id: "ta9".into(),
            label: String::new(),
            region: crate::hosts::Region::default(),
            redirect: crate::auth::Redirect::default(),
            added_ms: 0,
            version: 1,
            paused: false,
            location: Location::default(),
            state: AccountState::Ok,
            last_ok_ms: None,
            last_error: None,
            cars: vec![AccountCar {
                vehicle: "tv1".into(),
                tesla_id: "other".into(),
                tesla_vehicle_id: None,
                vin_prefix: None,
                vin_tag: Some(tag.into()),
                model: None,
                year: None,
                display_name: None,
                matched: Some(m),
            }],
        };
        // the same vehicle (its tag) left out by an admin on another account: it waits here too
        let mut cars = Vec::new();
        merge_vehicles(&mut cars, &[listed("111")], &[Some("tag-111".into())]);
        let mut e = elsewhere(&[other(Match::LeaveOut, "tag-111")]);
        assert_eq!(e.left_out, vec!["tag-111".to_string()]);
        assert!(auto_match_new(&mut cars, &fresh, &mut e).is_empty());
        assert_eq!(cars[0].matched, None);
        // another vehicle left out there does not stop it
        let mut e = elsewhere(&[other(Match::LeaveOut, "tag-222")]);
        assert_eq!(auto_match_new(&mut cars, &fresh, &mut e), vec!["tv1".to_string()]);
        // a vehicle matched to the car on another account is that car taken
        let mut cars = Vec::new();
        merge_vehicles(&mut cars, &[listed("111")], &[Some("tag-111".into())]);
        let mut e = elsewhere(&[other(Match::Car { car: 7 }, "tag-999")]);
        assert_eq!(e.taken, vec![7]);
        assert!(auto_match_new(&mut cars, &fresh, &mut e).is_empty());
    }

    #[test]
    fn a_vehicle_moved_off_a_car_is_that_match_lost() {
        let car = |c| Some(Match::Car { car: c });
        let before = [("tv1", car(5)), ("tv2", car(6)), ("tv3", Some(Match::LeaveOut)), ("tv4", None)];
        // moved to another car, unmatched: both cars lost it; kept, or newly matched: nothing lost
        let after = [("tv1", car(7)), ("tv2", None), ("tv3", car(8)), ("tv4", car(9))];
        assert_eq!(crate::store::lost_matches(before, &after), vec![5, 6]);
        assert!(crate::store::lost_matches(before, &before).is_empty());
        // left out, or the vehicle (its account) gone
        assert_eq!(crate::store::lost_matches(before, &[("tv1", Some(Match::LeaveOut))]), vec![5, 6]);
        assert_eq!(crate::store::lost_matches(before, &[]), vec![5, 6]);
    }
}
