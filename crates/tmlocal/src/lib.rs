//! The owner's own TeslaMate server as a live input (`model::Input::TeslamateLocal`, "Data from local TeslaMate"):
//! its MQTT broker read only ([`mqtt`]), and optionally its PostgreSQL database read in a read-only transaction for
//! catch-up ([`catchup`]), whose rows are stored as a TeslaMate import. Off until an admin adds it.
//!
//! With no settings file, [`Service::start`] starts nothing, so the server never connects to anything for it. The
//! rules an admin's settings must follow ([`validate`]) are kept here, so every caller gets them: a password never
//! goes over plain TCP unless the owner allowed it for the local network (`plaintext_password`), and a kept password
//! goes only to the host it was typed for (`password_resend`). Passwords are sealed in the vault ([`store`]) and are
//! never logged or returned ([`Secret`]).

pub mod catchup;
pub mod map;
pub mod mqtt;
pub mod store;
pub mod tls;

pub use mqtt::Failure;
pub use store::{Config, DbConfig, LocalCar, Match, MqttConfig, Password, Secret, Store, StoreError};

use model::{CarId, Sample};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
pub use tesla::{ApiFact, ApiMeta, ErrorInfo, NewCar, SinkError};
use vault::Vault;

/// The engine as this input sees it.
pub trait Sink: Send + Sync + 'static {
    /// Makes a car for a TeslaMate car the admin chose to add as new.
    fn new_car(&self, car: &NewCar) -> Result<CarId, SinkError>;
    /// [`Sink::new_car`] for the choice `ask` names ([`tesla::store::new_car_ask`]): asked again with it (the match
    /// could not be saved, or the server stopped before it was) it gives the car made then, never a second one.
    fn new_car_for(&self, _ask: &str, car: &NewCar) -> Result<CarId, SinkError> {
        self.new_car(car)
    }
    /// The match to the car made for `ask` is saved, or an admin chooses a new car anew: the next ask makes another.
    fn new_car_done(&self, _ask: &str) {}
    /// Samples (by time) and what TeslaMate said about the car's state, from MQTT.
    fn points(&self, car: CarId, samples: &[Sample], facts: &[ApiFact]) -> Result<(), SinkError>;
    /// A sample all of the broker's kept copies ([`Sample::is_kept_copy`]), as after a start or a connection made
    /// again: what TeslaMate said last, not known when. It fills in what is not known of the car, and is no reading of
    /// it now.
    fn kept_copy(&self, _car: CarId, _sample: &Sample) {}
    /// A catch-up dump (pg_dump-style `COPY ... FROM stdin;` blocks, sealed: [`catchup::open_dump`] reads it) to store
    /// as a TeslaMate import, for the matched cars (`(TeslaMate car id, car here)`).
    fn catch_up(&self, dump: &std::path::Path, cars: &[(i64, CarId)]) -> Result<catchup::Counts, SinkError>;
    /// What TeslaMate said that a `Sample` has no field for (locked, the software version and update, the scheduled
    /// charge start, ...), from MQTT, at most every [`map::META_EVERY_MS`] per car.
    fn meta(&self, _car: CarId, _meta: &ApiMeta) {}
    /// The settings or status changed (for an audit entry or a notice): `status` is the status now. Told on every
    /// change of the settings, and when a [`Trouble`] begins, changes or ends (not again while it lasts).
    fn changed(&self, _status: &Status) {}
    /// The newest battery % and usable % stored from the local TeslaMate for `car` (none: not known): a % the broker
    /// sends again at a subscription (retained) is a reading only when it is another one than these.
    fn stored_soc(&self, _car: CarId) -> (Option<f64>, Option<f64>) {
        (None, None)
    }
    /// A hold on the data folder for a catch-up's writes there (its dump stored, the dump file deleted, its cursor
    /// saved), held until dropped: the side that stops the writers waits for it. `None` once that side is stopping:
    /// the catch-up writes nothing more (the next one does it again from its cursor).
    fn hold(&self) -> Option<Hold> {
        Some(Box::new(()))
    }
}

/// What [`Sink::hold`] gives: held until dropped.
pub type Hold = Box<dyn Send>;

/// TeslaMate cars kept at most (a wrong broker can't fill the settings with made-up ids).
pub const MAX_CARS: usize = 32;

// ---------------------------------------------------------------- the database side

/// The catch-up's settings from the saved ones and the sealed password.
pub fn catchup_config(d: &DbConfig, password: Option<Secret>) -> catchup::DbConfig {
    catchup::DbConfig {
        host: d.host.clone(),
        port: d.port,
        database: d.database.clone(),
        username: d.username.clone(),
        password,
        tls: d.tls,
        pin_sha256: d.pin_sha256.clone(),
        allow_unencrypted: d.allow_unencrypted,
    }
}

fn db_failure(e: &catchup::CatchupError) -> Failure {
    Failure { code: e.code(), message: e.to_string() }
}

// ---------------------------------------------------------------- the rules for settings

/// A setting that breaks a rule: the field (`mqtt.password`...), the API code (`plaintext_password`,
/// `password_resend`, `invalid`) and plain words.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{field}: {message}")]
pub struct Invalid {
    pub field: String,
    pub code: &'static str,
    pub message: String,
}

/// New settings as an admin sends them.
#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub mqtt: MqttConfig,
    pub mqtt_password: Password,
    pub database: DbConfig,
    pub db_password: Password,
}

fn invalid(field: &str, message: &str) -> Invalid {
    Invalid { field: field.into(), code: "invalid", message: message.into() }
}

/// A host name or an IP address: no scheme, no path, no port.
pub fn host_ok(h: &str) -> bool {
    if h.is_empty() || h.len() > 253 {
        return false;
    }
    if h.contains(':') {
        return h.parse::<std::net::Ipv6Addr>().is_ok();
    }
    h.split('.').all(|l| {
        !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }) && !h.starts_with('-')
}

/// An MQTT topic prefix to subscribe under: no wildcard, no `$` at the start, no empty level.
pub fn prefix_ok(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 128
        && !p.starts_with('$')
        && !p.contains(['+', '#'])
        && !p.chars().any(char::is_control)
        && p.split('/').all(|l| !l.is_empty())
}

fn text_ok(s: &str, max: usize) -> bool {
    s.chars().count() <= max && !s.chars().any(char::is_control)
}

/// Tidies a draft as it will be stored: trimmed host, the pin as plain lowercase hex, an empty user name as none.
pub fn normalize(d: &mut Draft) {
    d.mqtt.host = d.mqtt.host.trim().trim_start_matches('[').trim_end_matches(']').to_string();
    d.database.host = d.database.host.trim().trim_start_matches('[').trim_end_matches(']').to_string();
    d.mqtt.prefix = d.mqtt.prefix.trim().to_string();
    d.mqtt.username = d.mqtt.username.take().map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
    d.database.username = d.database.username.trim().to_string();
    d.database.database = d.database.database.trim().to_string();
    for pin in [&mut d.mqtt.pin_sha256, &mut d.database.pin_sha256] {
        let p = pin.take().filter(|p| !p.trim().is_empty());
        *pin = p.map(|p| tls::parse_pin(&p).map_or(p, hex::encode));
    }
    d.mqtt.password_set = false;
    d.database.password_set = false;
}

/// Where a password goes: the host, the port, whether over TLS, and the certificate pinned there.
#[derive(Clone, Copy)]
struct Place<'a> {
    host: &'a str,
    port: u16,
    tls: bool,
    pin: Option<&'a str>,
}

impl<'a> Place<'a> {
    fn mqtt(c: &'a MqttConfig) -> Place<'a> {
        Place { host: &c.host, port: c.port, tls: c.tls, pin: c.pin_sha256.as_deref() }
    }

    fn database(c: &'a DbConfig) -> Place<'a> {
        Place { host: &c.host, port: c.port, tls: c.tls, pin: c.pin_sha256.as_deref() }
    }

    /// Whether a password typed for `self` may go to `other`. The pin counts however it is written (a pin alone decides
    /// which server is trusted: another one would hand the password to whoever answers with that certificate), and not
    /// at all without TLS, where it is not used.
    fn same(&self, other: &Place<'_>) -> bool {
        let pin = |p: &Place<'_>| p.pin.filter(|_| p.tls).map(|x| tls::parse_pin(x).ok_or_else(|| x.to_string()));
        self.host == other.host && self.port == other.port && self.tls == other.tls && pin(self) == pin(other)
    }
}

struct Side<'a> {
    name: &'static str,
    place: Place<'a>,
    allow_unencrypted: bool,
    password: &'a Password,
    /// The saved place, and whether a password is saved for it.
    saved: Option<(Place<'a>, bool)>,
}

fn check_side(s: &Side<'_>, out: &mut Vec<Invalid>) {
    let f = |k: &str| format!("{}.{k}", s.name);
    if !host_ok(s.place.host) {
        out.push(invalid(&f("host"), "A host name or IP address (no scheme, no port), e.g. 192.0.2.10."));
    }
    if s.place.port == 0 {
        out.push(invalid(&f("port"), "A port from 1 to 65535."));
    }
    if let Some(p) = s.place.pin {
        if tls::parse_pin(p).is_none() {
            out.push(invalid(&f("pin_sha256"), "The certificate's SHA-256: 64 hexadecimal digits (colons allowed)."));
        } else if !s.place.tls {
            out.push(invalid(&f("pin_sha256"), "A pinned certificate needs TLS on."));
        }
    }
    let saved_pw = s.saved.is_some_and(|(_, set)| set);
    if let Password::Set(p) = s.password
        && (p.is_empty() || p.expose().len() > 1024 || p.expose().chars().any(char::is_control))
    {
        out.push(invalid(&f("password"), "1 to 1024 characters (null removes the saved one)."));
    }
    let has_pw = match s.password {
        Password::Set(_) => true,
        Password::Remove => false,
        Password::Keep => saved_pw,
    };
    check_resend(s, out);
    if has_pw && !s.place.tls && !s.allow_unencrypted {
        out.push(Invalid {
            field: f("password"),
            code: "plaintext_password",
            message: "A password over plain TCP would cross the network readable: turn TLS on, or tick \"Allow \
                      unencrypted (local network only)\"."
                .into(),
        });
    }
}

/// A saved password that is kept goes only to the host, port, TLS setting and pinned certificate it was typed for.
fn check_resend(s: &Side<'_>, out: &mut Vec<Invalid>) {
    if matches!(s.password, Password::Keep)
        && let Some((saved, true)) = s.saved
        && !saved.same(&s.place)
    {
        out.push(Invalid {
            field: format!("{}.password", s.name),
            code: "password_resend",
            message: "The host, port, TLS or certificate pin changed: type the password again (a saved password goes \
                      only to the host it was typed for), or send null to remove it."
                .into(),
        });
    }
}

/// The rules of new settings, against the saved ones (`None`: not added yet). All the problems, not only the first.
pub fn validate(d: &Draft, saved: Option<&Config>) -> Result<(), Vec<Invalid>> {
    let mut out = Vec::new();
    let (m, db) = (&d.mqtt, &d.database);
    check_side(
        &Side {
            name: "mqtt",
            place: Place::mqtt(m),
            allow_unencrypted: m.allow_unencrypted,
            password: &d.mqtt_password,
            saved: saved.map(|c| (Place::mqtt(&c.mqtt), c.mqtt.password_set)),
        },
        &mut out,
    );
    if !prefix_ok(&m.prefix) {
        out.push(invalid("mqtt.prefix", "TeslaMate's MQTT prefix (teslamate): no +, #, leading $ or empty level."));
    }
    if m.username.as_deref().is_some_and(|u| !text_ok(u, 256)) {
        out.push(invalid("mqtt.username", "At most 256 characters."));
    }
    if matches!(d.mqtt_password, Password::Set(_)) && m.username.is_none() {
        out.push(invalid("mqtt.username", "A password needs a user name."));
    }
    // the database: checked only when it is used (or a password is given for it); a kept password stays with its
    // host all the same (else a host saved while the database is off would get it once the database is on again)
    let db_used = db.enabled || matches!(d.db_password, Password::Set(_));
    let side = Side {
        name: "database",
        place: Place::database(db),
        allow_unencrypted: db.allow_unencrypted,
        password: &d.db_password,
        saved: saved.map(|c| (Place::database(&c.database), c.database.password_set)),
    };
    if db_used {
        check_side(&side, &mut out);
        if db.database.is_empty() || !text_ok(&db.database, 63) {
            out.push(invalid("database.database", "The database's name (teslamate), at most 63 characters."));
        }
        if db.username.is_empty() || !text_ok(&db.username, 63) {
            out.push(invalid("database.username", "The database user (teslamate), at most 63 characters."));
        }
        if !(60..=86_400).contains(&db.interval_s) {
            out.push(invalid("database.interval_s", "From 60 to 86400 seconds."));
        }
    } else {
        check_resend(&side, &mut out);
        if db.pin_sha256.as_deref().is_some_and(|p| tls::parse_pin(p).is_none()) {
            out.push(invalid(
                "database.pin_sha256",
                "The certificate's SHA-256: 64 hexadecimal digits (colons allowed).",
            ));
        }
    }
    if out.is_empty() { Ok(()) } else { Err(out) }
}

// ---------------------------------------------------------------- car matching

/// A car here, as a suggestion looks at it.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub car: CarId,
    pub name: &'a str,
    pub vin_prefix: Option<&'a str>,
}

fn same_prefix(a: &str, b: &str) -> bool {
    let n = a.len().min(b.len());
    n >= 10 && a[..n].eq_ignore_ascii_case(&b[..n])
}

/// The car a TeslaMate car most likely is: the one car with its VIN prefix (when known), else the one car named as
/// TeslaMate names it. Only a suggestion: an admin confirms it.
pub fn suggest(c: &LocalCar, cars: &[Candidate<'_>]) -> Option<CarId> {
    let one = |found: Vec<CarId>| if found.len() == 1 { found.first().copied() } else { None };
    if let Some(p) = c.vin_prefix.as_deref().filter(|p| !p.is_empty())
        && let Some(car) =
            one(cars.iter().filter(|k| k.vin_prefix.is_some_and(|v| same_prefix(v, p))).map(|k| k.car).collect())
    {
        return Some(car);
    }
    let name = c.display_name.as_deref()?.trim();
    if name.is_empty() {
        return None;
    }
    one(cars.iter().filter(|k| k.name.trim().eq_ignore_ascii_case(name)).map(|k| k.car).collect())
}

// ---------------------------------------------------------------- status

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MqttState {
    #[default]
    Off,
    Connecting,
    Connected,
    Error,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DbState {
    #[default]
    Off,
    Syncing,
    Ok,
    Error,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct MqttStatus {
    pub state: MqttState,
    pub connected_since_ms: Option<u64>,
    pub last_message_ms: Option<u64>,
    pub messages_today: u64,
    pub last_error: Option<ErrorInfo>,
    /// Connected, but the broker has sent nothing for [`Options::quiet_after_ms`]: since when (its newest message,
    /// else the connection). Cleared by the next message, and whenever the connection ends.
    #[serde(skip)]
    pub quiet_since_ms: Option<u64>,
    #[serde(skip)]
    day: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct DbStatus {
    pub state: DbState,
    pub last_sync_ms: Option<u64>,
    pub next_sync_ms: Option<u64>,
    pub drives: u64,
    pub charges: u64,
    pub positions: u64,
    pub last_error: Option<ErrorInfo>,
    /// Catch-ups done (worked or not) since the start, and when the last one ended (for [`Service::pull`]).
    #[serde(skip)]
    pub runs: u64,
    #[serde(skip)]
    pub last_run_ms: Option<u64>,
}

/// A pull within this of the last catch-up gets that one's outcome, nothing run again (ms).
pub const MIN_PULL_GAP_MS: u64 = 15_000;

/// What an admin's "Pull now" (a database catch-up now) answers ([`Service::pull`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pulled {
    /// `read` (the catch-up worked), `failed`, or `busy` (still running when the wait ended: ask again to join it).
    pub state: &'static str,
    pub at_ms: u64,
    /// When the catch-up ended (`read`).
    pub data_ms: Option<u64>,
    pub code: Option<String>,
    pub message: Option<String>,
    /// The last catch-up, less than [`MIN_PULL_GAP_MS`] ago, given again (none was run for this pull).
    pub repeated: bool,
    /// Still running (`busy`).
    pub pending: bool,
}

impl Pulled {
    fn of(d: &DbStatus, at_ms: u64) -> Pulled {
        let mut o =
            Pulled { state: "read", at_ms, data_ms: None, code: None, message: None, repeated: false, pending: false };
        match (&d.state, &d.last_error) {
            (DbState::Error, Some(e)) => {
                o.state = "failed";
                o.code = Some(e.code.clone());
                o.message = Some(e.message.clone());
            }
            _ => o.data_ms = d.last_sync_ms,
        }
        o
    }
}

/// What the input is doing.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct Status {
    pub mqtt: MqttStatus,
    pub database: DbStatus,
    /// The newest message of each TeslaMate car (by its id).
    #[serde(skip)]
    pub cars_last_message_ms: HashMap<String, u64>,
}

/// Something wrong with the input an admin should hear about (a notice), each with its own fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Trouble {
    /// The broker could not be reached: it refused the connection, did not answer, or its TLS handshake failed.
    ConnectionRefused,
    /// The broker refused the user name or password (or the subscription).
    AuthFailed,
    /// The broker's certificate does not have the pinned SHA-256.
    PinMismatch,
    /// Connected, but the broker sent nothing for [`Options::quiet_after_ms`].
    Quiet,
    /// The last database catch-up failed (whatever the cause).
    CatchupFailed,
}

impl Trouble {
    pub const ALL: [Trouble; 5] =
        [Trouble::ConnectionRefused, Trouble::AuthFailed, Trouble::PinMismatch, Trouble::Quiet, Trouble::CatchupFailed];

    /// The trouble's word: `connection_refused`, `auth_failed`, `pin_mismatch`, `quiet` or `catchup_failed`.
    pub fn word(self) -> &'static str {
        match self {
            Trouble::ConnectionRefused => "connection_refused",
            Trouble::AuthFailed => "auth_failed",
            Trouble::PinMismatch => "pin_mismatch",
            Trouble::Quiet => "quiet",
            Trouble::CatchupFailed => "catchup_failed",
        }
    }

    /// Which side it is on.
    pub fn target(self) -> Target {
        match self {
            Trouble::ConnectionRefused | Trouble::AuthFailed | Trouble::PinMismatch | Trouble::Quiet => Target::Mqtt,
            Trouble::CatchupFailed => Target::Database,
        }
    }

    /// The MQTT trouble of a `last_error` code (`connection_refused`, `timeout`, `tls_failed`, `auth_failed`,
    /// `pin_mismatch`); a code not known is taken as the broker not reached.
    pub fn of_mqtt_code(code: &str) -> Trouble {
        match code {
            "auth_failed" => Trouble::AuthFailed,
            "pin_mismatch" => Trouble::PinMismatch,
            "connection_refused" | "timeout" | "tls_failed" => Trouble::ConnectionRefused,
            other => {
                tracing::debug!(code = other, "local TeslaMate: an MQTT error code not known");
                Trouble::ConnectionRefused
            }
        }
    }
}

/// A [`Trouble`] now, with its error (none for [`Trouble::Quiet`]) and since when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub trouble: Trouble,
    pub error: Option<ErrorInfo>,
    pub since_ms: Option<u64>,
}

impl Status {
    /// The MQTT side's trouble now: its connection failing (by its error), or connected and quiet.
    pub fn mqtt_problem(&self) -> Option<Problem> {
        let m = &self.mqtt;
        match m.state {
            MqttState::Error => m.last_error.as_ref().map(|e| Problem {
                trouble: Trouble::of_mqtt_code(&e.code),
                error: Some(e.clone()),
                since_ms: Some(e.at_ms),
            }),
            MqttState::Connected => {
                m.quiet_since_ms.map(|t| Problem { trouble: Trouble::Quiet, error: None, since_ms: Some(t) })
            }
            MqttState::Off | MqttState::Connecting | MqttState::Paused => None,
        }
    }

    /// The database side's trouble now: the last catch-up failed (also while the next one runs).
    pub fn db_problem(&self) -> Option<Problem> {
        let d = &self.database;
        match d.state {
            DbState::Error | DbState::Syncing => d.last_error.as_ref().map(|e| Problem {
                trouble: Trouble::CatchupFailed,
                error: Some(e.clone()),
                since_ms: Some(e.at_ms),
            }),
            DbState::Off | DbState::Ok | DbState::Paused => None,
        }
    }

    /// Every trouble now, MQTT's first.
    pub fn problems(&self) -> Vec<Problem> {
        self.mqtt_problem().into_iter().chain(self.db_problem()).collect()
    }
}

/// The trouble last told to the sink (another error of the same trouble, a refusal after a timeout, is not told
/// again).
type Told = Option<Trouble>;

fn told_of(p: Option<&Problem>) -> Told {
    p.map(|p| p.trouble)
}

fn err(f: &Failure, at_ms: u64) -> ErrorInfo {
    ErrorInfo { code: f.code.to_string(), message: f.message.clone(), at_ms }
}

// ---------------------------------------------------------------- the service

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("the local TeslaMate is not added")]
    NotAdded,
    #[error("the settings were changed meanwhile; read them again")]
    Stale,
    #[error("{}", .0.first().map_or(String::new(), ToString::to_string))]
    Invalid(Vec<Invalid>),
    #[error("no such TeslaMate car")]
    NoSuchCar,
    #[error("that car is already matched to another TeslaMate car")]
    CarTaken,
    /// A pull while the input is paused, its database is not read, or nothing runs.
    #[error("the local TeslaMate's database is not read now")]
    NotReading,
    #[error("{0}")]
    Store(StoreError),
}

impl ServiceError {
    /// The API error code.
    pub fn code(&self) -> &'static str {
        match self {
            ServiceError::NotAdded => "teslamate_not_added",
            ServiceError::Stale => "stale",
            ServiceError::Invalid(v) => v.first().map_or("invalid", |i| i.code),
            ServiceError::NoSuchCar => "no_such_teslamate_car",
            ServiceError::CarTaken => "car_taken",
            ServiceError::NotReading => "not_reading",
            ServiceError::Store(_) => "storage",
        }
    }
}

impl From<StoreError> for ServiceError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::NotFound => ServiceError::NotAdded,
            StoreError::Stale => ServiceError::Stale,
            e => ServiceError::Store(e),
        }
    }
}

/// How the service connects and how often it hands samples on.
#[derive(Clone)]
pub struct Options {
    pub connect_timeout: Duration,
    /// The first and the longest wait before connecting again.
    pub backoff: (Duration, Duration),
    /// At most one sample per car this often.
    pub sample_every_ms: u64,
    /// How long a state TeslaMate said is taken to last after it was last said.
    pub state_fresh_ms: u64,
    /// How long a test listens for TeslaMate's cars.
    pub test_listen: Duration,
    /// Connected and nothing from the broker this long: it has gone quiet ([`Trouble::Quiet`]). TeslaMate sends
    /// little while its cars sleep, so this is long.
    pub quiet_after_ms: u64,
    /// The wait between two database catch-ups instead of the saved `interval_s` (tests: a short one). `None`: the
    /// saved interval (at least a minute).
    pub catchup_every: Option<Duration>,
}

/// [`Options::quiet_after_ms`] by default: a day.
pub const QUIET_AFTER_MS: u64 = 86_400_000;

impl Default for Options {
    fn default() -> Self {
        Options {
            connect_timeout: Duration::from_secs(10),
            backoff: (mqtt::RECONNECT_MIN, mqtt::RECONNECT_MAX),
            sample_every_ms: 1_000,
            state_fresh_ms: 3_600_000,
            test_listen: Duration::from_secs(3),
            quiet_after_ms: QUIET_AFTER_MS,
            catchup_every: None,
        }
    }
}

/// What a Test button tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Mqtt,
    Database,
}

/// How a test went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestResult {
    pub ok: bool,
    pub error: Option<&'static str>,
    pub message: String,
    pub latency_ms: Option<u64>,
    pub at_ms: u64,
    pub cars_seen: Vec<String>,
}

struct Inner<S: Sink> {
    store: Store,
    sink: Arc<S>,
    opts: Options,
    /// The connection tasks of the current run. Held for the whole of a start or a stop, so a start that read the
    /// settings before a removal, a pause or a change never adds its tasks after that change's stop.
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    status: Arc<Mutex<Status>>,
    /// Cuts the database catch-up's wait short (an admin's "Pull now").
    catchup: Arc<tokio::sync::Notify>,
    /// Whether the database catch-up task runs.
    db_task: std::sync::atomic::AtomicBool,
    /// Moved on by every start and stop: a catch-up loop of an earlier run sees it moved and ends at once, without
    /// trying again or writing the status of the run after it.
    run: Arc<std::sync::atomic::AtomicU64>,
    /// Set by [`Service::retire`] (under the tasks' lock): a start from then on starts nothing. A server that stops or
    /// restarts retires the service it let go of, so a change admitted before that (a save, a resume) never starts
    /// readers nothing holds any more.
    retired: std::sync::atomic::AtomicBool,
}

/// The local TeslaMate input of one server.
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

/// What names an admin's choice of a new car for TeslaMate's car `teslamate_car` ([`Sink::new_car_for`]).
fn new_car_ask(added_ms: u64, teslamate_car: &str) -> String {
    tesla::store::new_car_ask("tm", added_ms, teslamate_car)
}

fn match_car(m: Option<Match>) -> Option<CarId> {
    match m {
        Some(Match::Car { car }) => Some(car),
        _ => None,
    }
}

impl<S: Sink> Service<S> {
    /// Builds nothing that talks to the network.
    pub fn new(data: &Path, vault: Arc<Vault>, sink: Arc<S>, opts: Options) -> Service<S> {
        Service {
            inner: Arc::new(Inner {
                store: Store::new(data, vault),
                sink,
                opts,
                tasks: Mutex::new(Vec::new()),
                status: Arc::new(Mutex::new(Status::default())),
                catchup: Arc::new(tokio::sync::Notify::new()),
                db_task: std::sync::atomic::AtomicBool::new(false),
                run: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                retired: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    /// An admin's "Pull now": the database catch-up run now (its wait cut short; the same read-only queries). One
    /// running is joined; one that ended less than [`MIN_PULL_GAP_MS`] ago gives its outcome again. Waits up to
    /// `wait`; after that, `busy` with `pending` (ask again to join it). `NotAdded`; `NotReading`: paused, the
    /// database not read, or nothing runs.
    pub async fn pull(&self, wait: Duration) -> Result<Pulled, ServiceError> {
        let c = self.config().ok_or(ServiceError::NotAdded)?;
        let db_running = self.inner.db_task.load(std::sync::atomic::Ordering::SeqCst) && self.running();
        if c.paused || !c.database.enabled || !db_running {
            return Err(ServiceError::NotReading);
        }
        let now = mqtt::now_ms();
        let target = {
            let st = lock(&self.inner.status);
            let d = &st.database;
            if d.state == DbState::Syncing {
                // the one running now answers it
                d.runs + 1
            } else if let Some(t) = d.last_run_ms.filter(|t| now >= *t && now < t + MIN_PULL_GAP_MS) {
                let mut o = Pulled::of(d, t);
                o.repeated = true;
                return Ok(o);
            } else {
                self.inner.catchup.notify_one();
                d.runs + 1
            }
        };
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            {
                let st = lock(&self.inner.status);
                if st.database.runs >= target {
                    return Ok(Pulled::of(&st.database, mqtt::now_ms()));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let mut o = Pulled::of(&DbStatus::default(), mqtt::now_ms());
                o.state = "busy";
                o.pending = true;
                return Ok(o);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    /// The settings (`None`: not added).
    pub fn config(&self) -> Option<Config> {
        match self.inner.store.load() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "the local TeslaMate settings could not be read");
                None
            }
        }
    }

    pub fn status(&self) -> Status {
        lock(&self.inner.status).clone()
    }

    /// Whether a connection task runs.
    pub fn running(&self) -> bool {
        lock(&self.inner.tasks).iter().any(|t| !t.is_finished())
    }

    /// `host:port` of the broker (and of the database while it is on), as saved; empty when not added.
    pub fn hosts(&self) -> Vec<String> {
        let Some(c) = self.config() else { return Vec::new() };
        let mut out = vec![mqtt::Broker::new(&c.mqtt, None).address()];
        if c.database.enabled {
            out.push(db_address(&c.database));
        }
        out
    }

    /// Starts reading (call inside the server's runtime). Not added, or paused: nothing connects. Settings that are
    /// there but can't be read now are read again until they can.
    pub fn start(&self) {
        // (the whole start under the tasks' lock: a removal, pause or change that lands meanwhile stops what this
        // start adds, or this start reads the settings it left)
        let mut tasks = lock(&self.inner.tasks);
        self.start_held(&mut tasks);
    }

    /// [`Service::start`] under the tasks' lock.
    fn start_held(&self, tasks: &mut Vec<tokio::task::JoinHandle<()>>) {
        self.halt(tasks);
        if self.inner.retired.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        // (whatever the settings say: an older version left its dumps unsealed, and a paused or removed input never
        // catches up again)
        sweep_dumps(&self.inner.store, &*self.inner.sink);
        match self.saved() {
            Ok(saved) => self.read_with(saved, tasks),
            Err(e) => {
                tracing::warn!(error = %e, "the local TeslaMate settings could not be read, trying again");
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let mine = self.inner.run.load(std::sync::atomic::Ordering::Acquire);
                    tasks.push(rt.spawn(self.clone().start_later(mine)));
                }
            }
        }
    }

    /// The settings and the broker's password (`None`: not added).
    fn saved(&self) -> Result<Option<(Config, Option<Secret>)>, StoreError> {
        let Some(c) = self.inner.store.load()? else { return Ok(None) };
        Ok(Some((c, self.inner.store.mqtt_password()?)))
    }

    /// Reads the settings again, with the waits of a failed connection, until they can be read, and starts with them.
    /// Ends when another start or a stop moved the run on from `mine`.
    async fn start_later(self, mine: u64) {
        let (mut delay, max) = self.inner.opts.backoff;
        loop {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(max);
            let mut tasks = lock(&self.inner.tasks);
            if self.inner.run.load(std::sync::atomic::Ordering::Acquire) != mine {
                return;
            }
            if let Ok(saved) = self.saved() {
                tracing::info!("the local TeslaMate settings can be read again");
                self.read_with(saved, &mut tasks);
                return;
            }
        }
    }

    /// Adds the tasks that read with the settings `saved` (none: not added, or paused), under the tasks' lock.
    fn read_with(&self, saved: Option<(Config, Option<Secret>)>, tasks: &mut Vec<tokio::task::JoinHandle<()>>) {
        let Some((c, password)) = saved else {
            *lock(&self.inner.status) = Status::default();
            return;
        };
        {
            let mut st = lock(&self.inner.status);
            st.mqtt.connected_since_ms = None;
            st.mqtt.quiet_since_ms = None;
            if c.paused {
                st.mqtt.state = MqttState::Paused;
                st.database.state = if c.database.enabled { DbState::Paused } else { DbState::Off };
                st.database.next_sync_ms = None;
                return;
            }
            st.mqtt.state = MqttState::Connecting;
            st.database.state = DbState::Off;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            tracing::warn!("local TeslaMate: not started (no runtime)");
            return;
        };
        let broker = mqtt::Broker::new(&c.mqtt, password);
        tracing::info!(broker = %broker.address(), tls = broker.tls, "local TeslaMate: reading its MQTT broker");
        let live = Live {
            store: self.inner.store.clone(),
            sink: self.inner.sink.clone(),
            status: self.inner.status.clone(),
            generation: self.inner.store.generation(),
            config: c.clone(),
            cars: HashMap::new(),
            sent: HashMap::new(),
            every_ms: self.inner.opts.sample_every_ms,
            fresh_ms: self.inner.opts.state_fresh_ms,
            quiet_after_ms: self.inner.opts.quiet_after_ms,
            told: None,
        };
        tasks.push(rt.spawn(mqtt::run(broker, self.inner.opts.connect_timeout, self.inner.opts.backoff, live)));
        if c.database.enabled {
            let mine = self.inner.run.load(std::sync::atomic::Ordering::Acquire);
            let run = Run { now: self.inner.run.clone(), mine };
            let (store, sink, status) = (self.inner.store.clone(), self.inner.sink.clone(), self.inner.status.clone());
            let every = self.inner.opts.catchup_every;
            tasks.push(rt.spawn(db_loop(store, sink, status, self.inner.catchup.clone(), run, every)));
            self.inner.db_task.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Stops reading at once (shutdown, a change of settings, before a move switches servers): no catch-up is tried
    /// again until the next start.
    pub fn stop(&self) {
        let mut tasks = lock(&self.inner.tasks);
        self.halt(&mut tasks);
    }

    /// [`Service::stop`] for good: the server let go of this service (a stop, a restart, an import's switch), and no
    /// start from now on starts anything (a save or a resume admitted before still saves, and reads nothing).
    pub fn retire(&self) {
        let mut tasks = lock(&self.inner.tasks);
        self.inner.retired.store(true, std::sync::atomic::Ordering::Release);
        self.halt(&mut tasks);
    }

    /// Whether [`Service::retire`] was called.
    pub fn retired(&self) -> bool {
        self.inner.retired.load(std::sync::atomic::Ordering::Acquire)
    }

    /// [`Service::stop`] under the tasks' lock: the tasks aborted, the run moved on (a catch-up loop of this run ends
    /// at its next step even if its abort comes late), the status off.
    fn halt(&self, tasks: &mut Vec<tokio::task::JoinHandle<()>>) {
        self.inner.run.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        for t in tasks.drain(..) {
            t.abort();
        }
        self.inner.db_task.store(false, std::sync::atomic::Ordering::SeqCst);
        let mut st = lock(&self.inner.status);
        st.mqtt.state = MqttState::Off;
        st.mqtt.connected_since_ms = None;
        st.mqtt.quiet_since_ms = None;
        st.database.state = DbState::Off;
        st.database.next_sync_ms = None;
    }

    /// Adds (`version` 0) or replaces the settings, after [`validate`]. Starts reading with them.
    pub fn put(&self, version: u64, mut draft: Draft, now_ms: u64) -> Result<Config, ServiceError> {
        normalize(&mut draft);
        let saved = self.inner.store.load()?;
        validate(&draft, saved.as_ref()).map_err(ServiceError::Invalid)?;
        let mut config = saved.clone().unwrap_or(Config {
            version: 0,
            added_ms: now_ms,
            paused: false,
            mqtt: MqttConfig::default(),
            database: DbConfig::default(),
            cars: Vec::new(),
        });
        config.mqtt = draft.mqtt;
        config.database = draft.database;
        let c = self.inner.store.put(version, config, &draft.mqtt_password, &draft.db_password, now_ms)?;
        tracing::info!(version = c.version, "local TeslaMate settings saved");
        self.start();
        self.inner.sink.changed(&self.status());
        Ok(c)
    }

    /// Pauses or resumes reading.
    pub fn set_paused(&self, version: u64, paused: bool) -> Result<Config, ServiceError> {
        let (c, ()) = self.inner.store.update(Some(version), |c| c.paused = paused)?;
        self.start();
        self.inner.sink.changed(&self.status());
        Ok(c)
    }

    /// Says which car each TeslaMate car is. A car here may be matched to one TeslaMate car only.
    pub fn set_matches(&self, version: u64, matches: &[(String, Option<Match>)]) -> Result<Config, ServiceError> {
        let c = self.inner.store.get()?;
        if c.version != version {
            return Err(ServiceError::Stale);
        }
        let changing: Vec<&str> = matches.iter().map(|(t, _)| t.as_str()).collect();
        let before: Vec<(String, Option<Match>)> =
            c.cars.iter().map(|k| (k.teslamate_car.clone(), k.matched)).collect();
        let mut taken: Vec<CarId> = c
            .cars
            .iter()
            .filter(|k| !changing.contains(&k.teslamate_car.as_str()))
            .filter_map(|k| match_car(k.matched))
            .collect();
        for (t, m) in matches {
            if c.car(t).is_none() {
                return Err(ServiceError::NoSuchCar);
            }
            if let Some(car) = match_car(*m) {
                if taken.contains(&car) {
                    return Err(ServiceError::CarTaken);
                }
                taken.push(car);
            }
        }
        // a new car chosen for a car that was not waiting for one: another than any made for it before
        for k in c.cars.iter().filter(|k| k.matched != Some(Match::New)) {
            if matches.iter().any(|(t, m)| t == &k.teslamate_car && *m == Some(Match::New)) {
                self.inner.sink.new_car_done(&new_car_ask(c.added_ms, &k.teslamate_car));
            }
        }
        let (c, ()) = self.inner.store.update(Some(version), |c| {
            for (t, m) in matches {
                if let Some(k) = c.cars.iter_mut().find(|k| &k.teslamate_car == t) {
                    k.matched = *m;
                }
            }
        })?;
        // a TeslaMate car matched to another car here is caught up again from its start: its catch-up mark was of
        // the car it was matched to before, and the newly matched car has none of its history yet (the import skips
        // what is stored already)
        let moved: Vec<i64> = matches
            .iter()
            .filter(|(t, m)| before.iter().any(|(bt, bm)| bt == t && bm != m))
            .filter_map(|(t, _)| t.parse().ok())
            .collect();
        if !moved.is_empty() {
            let mut cursor = self.inner.store.cursor()?;
            let had = (cursor.cars.len(), cursor.ids.len());
            cursor.cars.retain(|id, _| !moved.contains(id));
            cursor.ids.retain(|id, _| !moved.contains(id));
            if (cursor.cars.len(), cursor.ids.len()) != had {
                self.inner.store.set_cursor(&cursor)?;
            }
        }
        self.inner.sink.changed(&self.status());
        Ok(c)
    }

    /// Stops at once and deletes the sealed file (its passwords). History already stored stays.
    pub fn remove(&self) -> Result<(), ServiceError> {
        {
            // (stopped before the file goes: a catch-up that found it missing would say it failed)
            let mut tasks = lock(&self.inner.tasks);
            let (reading, before) = (!tasks.is_empty(), self.status());
            self.halt(&mut tasks);
            sweep_dumps(&self.inner.store, &*self.inner.sink);
            let removed = self.inner.store.remove();
            match &removed {
                // (gone, now or already: nothing to say)
                Ok(()) | Err(StoreError::NotFound) => *lock(&self.inner.status) = Status::default(),
                // (the file is still there: read on, or paused or stopped as before)
                Err(_) if reading => self.start_held(&mut tasks),
                Err(_) => *lock(&self.inner.status) = before,
            }
            removed?;
        }
        model::feed::forget(FEED);
        tracing::info!("local TeslaMate removed");
        self.inner.sink.changed(&self.status());
        Ok(())
    }

    /// Tries a draft (or, with none, the saved settings): connects, subscribes (or lists the database's cars) and
    /// says how it went. Publishes nothing, stores nothing. A draft without a password and with the saved host,
    /// port, TLS and certificate pin uses the saved password.
    pub async fn test(&self, target: Target, draft: Option<Draft>, now_ms: u64) -> Result<TestResult, ServiceError> {
        let saved = self.inner.store.load()?;
        let (cfg, mqtt_pw, db_pw) = match draft {
            Some(mut d) => {
                normalize(&mut d);
                // only the side under test is checked
                let mut errs = validate(&d, saved.as_ref()).err().unwrap_or_default();
                let side = match target {
                    Target::Mqtt => "mqtt.",
                    Target::Database => "database.",
                };
                errs.retain(|e| e.field.starts_with(side));
                if target == Target::Database && !d.database.enabled {
                    let mut on = d.clone();
                    on.database.enabled = true;
                    errs = validate(&on, saved.as_ref()).err().unwrap_or_default();
                    errs.retain(|e| e.field.starts_with(side));
                }
                if !errs.is_empty() {
                    return Err(ServiceError::Invalid(errs));
                }
                let resolve = |p: &Password, saved_pw: Option<Secret>| match p {
                    Password::Set(s) => Some(s.clone()),
                    Password::Remove => None,
                    Password::Keep => saved_pw,
                };
                let same_m = saved.as_ref().is_some_and(|s| Place::mqtt(&s.mqtt).same(&Place::mqtt(&d.mqtt)));
                let same_d =
                    saved.as_ref().is_some_and(|s| Place::database(&s.database).same(&Place::database(&d.database)));
                let mp = if same_m { self.inner.store.mqtt_password().ok().flatten() } else { None };
                let dp = if same_d { self.inner.store.db_password().ok().flatten() } else { None };
                let cfg = Config {
                    version: 0,
                    added_ms: 0,
                    paused: false,
                    mqtt: d.mqtt.clone(),
                    database: d.database.clone(),
                    cars: Vec::new(),
                };
                (cfg, resolve(&d.mqtt_password, mp), resolve(&d.db_password, dp))
            }
            None => {
                let c = saved.ok_or(ServiceError::NotAdded)?;
                (c, self.inner.store.mqtt_password().ok().flatten(), self.inner.store.db_password().ok().flatten())
            }
        };
        let started = std::time::Instant::now();
        Ok(match target {
            Target::Mqtt => {
                let broker = mqtt::Broker::new(&cfg.mqtt, mqtt_pw);
                let p = mqtt::probe(&broker, self.inner.opts.connect_timeout, self.inner.opts.test_listen).await;
                match p.failure {
                    None => TestResult {
                        ok: true,
                        error: None,
                        message: if p.cars_seen.is_empty() {
                            format!(
                                "Connected to {} and subscribed; no TeslaMate car sent a value yet.",
                                broker.address()
                            )
                        } else {
                            format!(
                                "Connected to {} and subscribed; TeslaMate cars seen: {}.",
                                broker.address(),
                                p.cars_seen.join(", ")
                            )
                        },
                        latency_ms: p.latency_ms,
                        at_ms: now_ms,
                        cars_seen: p.cars_seen,
                    },
                    Some(f) => TestResult {
                        ok: false,
                        error: Some(f.code),
                        message: format!("{}: {}", broker.address(), f.message),
                        latency_ms: None,
                        at_ms: now_ms,
                        cars_seen: Vec::new(),
                    },
                }
            }
            Target::Database => {
                let address = db_address(&cfg.database);
                match catchup::test(&catchup_config(&cfg.database, db_pw)).await {
                    Ok(cars) => {
                        let seen: Vec<String> = cars.iter().map(|c| c.id.to_string()).collect();
                        TestResult {
                            ok: true,
                            error: None,
                            message: format!("Connected to {address}; TeslaMate cars: {}.", seen.len()),
                            latency_ms: Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)),
                            at_ms: now_ms,
                            cars_seen: seen,
                        }
                    }
                    Err(e) => TestResult {
                        ok: false,
                        error: Some(e.code()),
                        message: format!("{address}: {e}"),
                        latency_ms: None,
                        at_ms: now_ms,
                        cars_seen: Vec::new(),
                    },
                }
            }
        })
    }
}

/// `host:port` of the database.
pub fn db_address(d: &DbConfig) -> String {
    if d.host.contains(':') { format!("[{}]:{}", d.host, d.port) } else { format!("{}:{}", d.host, d.port) }
}

// ---------------------------------------------------------------- the MQTT side's handler

/// What the MQTT task keeps: the settings it reads with, the newest values of each car.
struct Live<S: Sink> {
    store: Store,
    sink: Arc<S>,
    status: Arc<Mutex<Status>>,
    generation: u64,
    config: Config,
    cars: HashMap<String, map::Car>,
    /// Per car: when a state fact was last handed on, and its state.
    sent: HashMap<String, (u64, Option<String>)>,
    every_ms: u64,
    fresh_ms: u64,
    quiet_after_ms: u64,
    /// The MQTT trouble last told to the sink.
    told: Told,
}

impl<S: Sink> Live<S> {
    /// Tells the sink when the MQTT side's trouble began, changed or ended.
    fn tell_trouble(&mut self) {
        let st = lock(&self.status).clone();
        let now = told_of(st.mqtt_problem().as_ref());
        if now != self.told {
            self.told = now;
            self.sink.changed(&st);
        }
    }

    /// Connected and nothing came for [`Options::quiet_after_ms`]: the broker has gone quiet.
    fn check_quiet(&mut self, now_ms: u64) {
        {
            let mut st = lock(&self.status);
            if st.mqtt.state != MqttState::Connected || st.mqtt.quiet_since_ms.is_some() {
                return;
            }
            let Some(last) = st.mqtt.last_message_ms.max(st.mqtt.connected_since_ms) else { return };
            if now_ms.saturating_sub(last) < self.quiet_after_ms {
                return;
            }
            st.mqtt.quiet_since_ms = Some(last);
        }
        tracing::warn!("local TeslaMate: its MQTT broker has sent nothing for a while");
        self.tell_trouble();
    }

    fn sync(&mut self) {
        let g = self.store.generation();
        if g == self.generation {
            return;
        }
        // (settings that can't be read now are read again at the next value or tick: no match made meanwhile is missed)
        if let Ok(c) = self.store.get() {
            self.config = c;
            self.generation = g;
        }
    }

    /// Changes the saved settings. Whether they were saved.
    fn save(&mut self, change: impl FnOnce(&mut Config)) -> bool {
        match self.store.update(None, change) {
            Ok((c, ())) => {
                self.config = c;
                self.generation = self.store.generation();
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "the local TeslaMate settings could not be saved");
                false
            }
        }
    }

    fn make_new_cars(&mut self) {
        let todo: Vec<LocalCar> = self.config.cars.iter().filter(|c| c.matched == Some(Match::New)).cloned().collect();
        for c in todo {
            let new = NewCar {
                vin_prefix: c.vin_prefix.clone(),
                model: None,
                year: None,
                display_name: c.display_name.clone(),
            };
            let ask = new_car_ask(self.config.added_ms, &c.teslamate_car);
            match self.sink.new_car_for(&ask, &new) {
                Ok(car) => {
                    let saved = self.save(|cfg| {
                        // (not over what an admin chose meanwhile)
                        let id = &c.teslamate_car;
                        let waiting = |k: &&mut LocalCar| &k.teslamate_car == id && k.matched == Some(Match::New);
                        if let Some(k) = cfg.cars.iter_mut().find(waiting) {
                            k.matched = Some(Match::Car { car });
                        }
                    });
                    if saved {
                        self.sink.new_car_done(&ask);
                    }
                }
                Err(e) => tracing::warn!(error = %e, "a car for a TeslaMate car could not be made"),
            }
        }
    }
}

/// The connection's id in [`model::feed`] (the overview's).
const FEED: &str = "teslamate_mqtt";
/// Whether a topic's value says where the car is or is going (`latitude`, `active_route_longitude`, `geofence`,
/// `active_route_destination`...): left out for a viewer who cannot see the car, and never searched.
fn private_topic(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["latitude", "longitude", "location", "geofence"].iter().any(|w| n.contains(w)) || n.starts_with("active_route")
}

impl<S: Sink> mqtt::Handler for Live<S> {
    fn connected(&mut self, now_ms: u64) {
        let mut st = lock(&self.status);
        st.mqtt.state = MqttState::Connected;
        st.mqtt.connected_since_ms = Some(now_ms);
        st.mqtt.last_error = None;
        st.mqtt.quiet_since_ms = None;
        drop(st);
        tracing::info!("local TeslaMate: connected to its MQTT broker");
        model::feed::push(FEED, model::feed::Entry::new(now_ms, "connect"));
        self.tell_trouble();
    }

    fn message(&mut self, topic: &str, payload: &[u8], retained: bool, now_ms: u64) {
        // the settings as they stand (a car matched again or left out since the last tick: its values go where they
        // now belong, or nowhere)
        self.sync();
        let Some((id, name)) = map::split_topic(&self.config.mqtt.prefix, topic) else { return };
        {
            // the connection's ring of what came in: the topic and its value (where the car is, marked private)
            let text = String::from_utf8_lossy(payload);
            let car = self.config.car(id).and_then(|c| match_car(c.matched));
            let e = model::feed::Entry::new(now_ms, "message").car(car).field("topic", topic).field("name", name);
            let e = if private_topic(name) {
                e.private_field("value", text.as_ref())
            } else {
                e.field("value", text.as_ref())
            };
            model::feed::push(FEED, e);
        }
        let was_quiet = {
            let mut st = lock(&self.status);
            let day = now_ms / 86_400_000;
            if st.mqtt.day != day {
                st.mqtt.day = day;
                st.mqtt.messages_today = 0;
            }
            st.mqtt.messages_today += 1;
            st.mqtt.last_message_ms = Some(now_ms);
            if st.cars_last_message_ms.len() < MAX_CARS || st.cars_last_message_ms.contains_key(id) {
                st.cars_last_message_ms.insert(id.to_string(), now_ms);
            }
            st.mqtt.quiet_since_ms.take().is_some()
        };
        if was_quiet {
            self.tell_trouble();
        }
        if self.config.car(id).is_none() {
            if self.config.cars.len() >= MAX_CARS {
                return;
            }
            tracing::info!(teslamate_car = %id, "local TeslaMate sent values of a car not matched yet");
            let car = LocalCar { teslamate_car: id.to_string(), display_name: None, vin_prefix: None, matched: None };
            self.save(|c| {
                if c.car(&car.teslamate_car).is_none() {
                    c.cars.push(car);
                }
            });
            let st = lock(&self.status).clone();
            self.sink.changed(&st);
        }
        let payload = String::from_utf8_lossy(payload);
        let matched = self.config.car(id).and_then(|c| match_car(c.matched));
        let sink = &self.sink;
        let car = self.cars.entry(id.to_string()).or_insert_with(|| {
            // (a new reader, after a start: the % stored before is what the broker's kept copy is judged against)
            let mut c = map::Car::default();
            if let Some(car) = matched {
                let (soc, usable) = sink.stored_soc(car);
                c.know_stored(soc, usable);
            }
            c
        });
        if let map::Applied::Name(n) = car.apply_as(name, &payload, retained, now_ms)
            && self.config.car(id).is_some_and(|c| c.display_name.as_deref() != Some(n.as_str()))
        {
            let id = id.to_string();
            self.save(|c| {
                if let Some(k) = c.cars.iter_mut().find(|k| k.teslamate_car == id) {
                    k.display_name = Some(n);
                }
            });
        }
        // a sample goes out once the reading's burst of topics is over (what the wait or the one a second limit holds
        // back goes at `wake_at`)
        if !self.config.paused {
            self.send_cars(now_ms);
        }
    }

    fn wake_at(&self) -> Option<u64> {
        if self.config.paused {
            return None;
        }
        let mut at: Option<u64> = None;
        for k in &self.config.cars {
            if match_car(k.matched).is_none() {
                continue;
            }
            if let Some(t) = self.cars.get(&k.teslamate_car).and_then(|c| c.next_due(self.every_ms)) {
                at = Some(at.map_or(t, |a| a.min(t)));
            }
        }
        at
    }

    fn tick(&mut self, now_ms: u64) {
        self.sync();
        if self.config.paused {
            return;
        }
        self.check_quiet(now_ms);
        self.make_new_cars();
        self.send_cars(now_ms);
    }

    fn failed(&mut self, failure: &Failure, retry_ms: u64) {
        self.failed_connection(failure, retry_ms);
    }
}

impl<S: Sink> Live<S> {
    /// Hands the sink what is due for each matched car: its `ApiMeta`, a sample, a state fact.
    fn send_cars(&mut self, now_ms: u64) {
        for k in &self.config.cars {
            let Some(car) = match_car(k.matched) else { continue };
            let Some(acc) = self.cars.get_mut(&k.teslamate_car) else { continue };
            if let Some(m) = acc.take_meta(now_ms) {
                self.sink.meta(car, &m);
            }
            let mut samples: Vec<Sample> = acc.take(now_ms, self.every_ms).into_iter().collect();
            let (last_ms, last_state) = self.sent.get(&k.teslamate_car).cloned().unwrap_or((0, None));
            let state = acc.state().map(str::to_string);
            // a state fact when the state changes, with a sample, and once a minute
            let due = state != last_state || !samples.is_empty() || now_ms >= last_ms + 60_000;
            let facts: Vec<ApiFact> =
                if due { acc.fact(now_ms, self.fresh_ms).into_iter().collect() } else { Vec::new() };
            if !facts.is_empty() {
                self.sent.insert(k.teslamate_car.clone(), (now_ms, state));
            }
            if let Some(s) = samples.pop_if(|s| s.is_kept_copy()) {
                self.sink.kept_copy(car, &s);
            }
            if (!samples.is_empty() || !facts.is_empty())
                && let Err(e) = self.sink.points(car, &samples, &facts)
            {
                tracing::warn!(error = %e, "local TeslaMate data could not be stored");
            }
        }
    }

    fn failed_connection(&mut self, failure: &Failure, retry_ms: u64) {
        let e = model::feed::Entry::new(mqtt::now_ms(), "connect")
            .ok(false)
            .code(failure.code.to_string())
            .message(&failure.message)
            .field("retry_ms", retry_ms);
        model::feed::push(FEED, e);
        {
            let mut st = lock(&self.status);
            // a broker that keeps failing the same way: since its first failure (not a new problem each try)
            let at = st
                .mqtt
                .last_error
                .as_ref()
                .filter(|e| e.code == failure.code && st.mqtt.state == MqttState::Error)
                .map_or_else(mqtt::now_ms, |e| e.at_ms);
            st.mqtt.state = MqttState::Error;
            st.mqtt.connected_since_ms = None;
            st.mqtt.quiet_since_ms = None;
            st.mqtt.last_error = Some(err(failure, at));
        }
        self.tell_trouble();
    }
}

// ---------------------------------------------------------------- the database side's timer

/// Adds the database's cars not known yet, and their VIN prefixes and names where missing. Whether it changed any.
fn merge_cars(store: &Store, seen: &[catchup::DbCar]) -> bool {
    let Ok(c) = store.get() else { return false };
    let new_info = seen.iter().any(|s| match c.car(&s.id.to_string()) {
        None => c.cars.len() < MAX_CARS,
        Some(k) => {
            (s.vin_prefix.is_some() && k.vin_prefix != s.vin_prefix) || (s.name.is_some() && k.display_name.is_none())
        }
    });
    if !new_info {
        return false;
    }
    let r = store.update(None, |cfg| {
        for s in seen {
            let id = s.id.to_string();
            let prefix = s.vin_prefix.as_ref().map(|p| p.chars().take(11).collect::<String>());
            let full = cfg.cars.len() >= MAX_CARS;
            match cfg.cars.iter_mut().find(|k| k.teslamate_car == id) {
                Some(k) => {
                    if let (Some(old), Some(new)) = (&k.vin_prefix, &prefix)
                        && old.len().min(new.len()) >= 10
                        && !same_prefix(old, new)
                        && k.matched.is_some()
                    {
                        // (TeslaMate set up anew gives its numbers again: this one is another car now)
                        tracing::warn!(
                            car = %id,
                            "local TeslaMate's car has another VIN: an admin says which car it is"
                        );
                        k.matched = None;
                    }
                    if prefix.is_some() {
                        k.vin_prefix = prefix;
                    }
                    if k.display_name.is_none() {
                        k.display_name = s.name.clone();
                    }
                }
                None if !full => cfg.cars.push(LocalCar {
                    teslamate_car: id,
                    display_name: s.name.clone(),
                    vin_prefix: prefix,
                    matched: None,
                }),
                None => {}
            }
        }
    });
    match r {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "the local TeslaMate settings could not be saved");
            false
        }
    }
}

/// Held while a catch-up's dump is stored (one at a time: stopping a task does not stop the import it waits for).
static IMPORTING: Mutex<()> = Mutex::new(());

/// The dump files a catch-up of this server is writing or storing now: [`sweep_dumps`] leaves them alone.
static DUMPS_IN_USE: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// A catch-up's dump file, gone with this: also when the task that writes it is stopped half way.
struct DumpFile<S: Sink> {
    path: PathBuf,
    sink: Arc<S>,
}

impl<S: Sink> DumpFile<S> {
    fn new(path: PathBuf, sink: Arc<S>) -> DumpFile<S> {
        lock(&DUMPS_IN_USE).insert(path.clone());
        DumpFile { path, sink }
    }
}

impl<S: Sink> Drop for DumpFile<S> {
    fn drop(&mut self) {
        // (deleted under a hold, else left for the next start, which deletes what is left)
        if let Some(_held) = self.sink.hold() {
            let _ = std::fs::remove_file(&self.path);
        }
        lock(&DUMPS_IN_USE).remove(&self.path);
    }
}

/// Whether `name` is a dump file's: `stem`, or `stem`, a dot and a number.
fn is_dump_name(name: &str, stem: &str) -> bool {
    name.strip_prefix(stem).is_some_and(|rest| {
        rest.is_empty()
            || rest.strip_prefix('.').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Deletes the dump files nothing uses any more, under a hold of the data folder: what a server that ended during a
/// catch-up left, and an older version's, which were not sealed. Nothing else in the folder is touched.
fn sweep_dumps<S: Sink>(store: &Store, sink: &S) {
    let base = store.dump_path();
    let (Some(dir), Some(stem)) = (base.parent(), base.file_name().and_then(|f| f.to_str())) else { return };
    // (no folder: nothing was ever added)
    let Ok(files) = std::fs::read_dir(dir) else { return };
    let Some(_held) = sink.hold() else { return };
    // (held to the end: no catch-up begins a file of one of these names meanwhile)
    let in_use = lock(&DUMPS_IN_USE);
    for f in files.flatten() {
        let left = f.file_name().to_str().is_some_and(|n| is_dump_name(n, stem)) && !in_use.contains(&f.path());
        if left && let Err(e) = std::fs::remove_file(f.path()) {
            tracing::warn!(error = %e, "a local TeslaMate catch-up file left behind could not be deleted");
        }
    }
}

/// One catch-up: the database's cars (for the match table), then, for the matched cars, a dump from each car's
/// mark, stored as a TeslaMate import; the marks move on only once the sink stored it. The dump file is deleted
/// whatever happened.
async fn sync_once<S: Sink>(
    store: &Store,
    sink: &Arc<S>,
    status: &Mutex<Status>,
    c: &Config,
) -> Result<catchup::Counts, Failure> {
    let cfg = catchup_config(&c.database, store.db_password().ok().flatten());
    let seen = catchup::test(&cfg).await.map_err(|e| db_failure(&e))?;
    if merge_cars(store, &seen) {
        let st = lock(status).clone();
        sink.changed(&st);
    }
    let c = store.get().map_err(|e| Failure { code: "query_failed", message: e.to_string() })?;
    let pairs: Vec<(i64, CarId)> =
        c.cars.iter().filter_map(|k| Some((k.teslamate_car.parse::<i64>().ok()?, match_car(k.matched)?))).collect();
    if pairs.is_empty() {
        return Ok(catchup::Counts::default());
    }
    let ids: Vec<i64> = pairs.iter().map(|(i, _)| *i).collect();
    let cursor = store.cursor().unwrap_or_default();
    // a dump file of its own: a catch-up whose task was stopped (the settings saved meanwhile) may still be storing
    // its dump, and a new dump on the same path would cut that file under it
    static DUMPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = DUMPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = DumpFile::new(store.dump_path().with_extension(format!("dump.{n}")), sink.clone());
    let d = catchup::dump(&cfg, &cursor, &ids, &tmp.path, store.vault()).await.map_err(|e| db_failure(&e))?;
    store_dump(store, sink, tmp, &pairs, &d.cursor).await
}

/// Stores the dump `tmp` for `pairs` and moves the cursor on to `dumped` (its cars still matched as they were),
/// all under one hold of the data folder ([`Sink::hold`]), taken before the dump is stored and given back once the
/// cursor is saved: the task may be stopped meanwhile (the settings saved, the inputs stopped), and the store, the
/// dump file's delete and the cursor's save go on, so the side that stops the writers waits for them. None once that
/// side is stopping: nothing is stored, and the next catch-up does it from the cursor as it stands.
async fn store_dump<S: Sink>(
    store: &Store,
    sink: &Arc<S>,
    tmp: DumpFile<S>,
    pairs: &[(i64, CarId)],
    dumped: &catchup::Cursor,
) -> Result<catchup::Counts, Failure> {
    let Some(held) = sink.hold() else {
        return Err(Failure {
            code: "query_failed",
            message: "the server is stopping: the catch-up is stored at the next one".into(),
        });
    };
    let (sink2, pairs2) = (sink.clone(), pairs.to_vec());
    let (held, counts) = tokio::task::spawn_blocking(move || {
        // one import at a time (stopping the task does not stop the import it waits for); the file goes with
        // the import, as the task that waited for it may be gone
        let _one = lock(&IMPORTING);
        let r = sink2.catch_up(&tmp.path, &pairs2);
        // (under `held`: the side that stops the writers may give no new hold by now)
        let _ = std::fs::remove_file(&tmp.path);
        drop(tmp);
        (held, r)
    })
    .await
    .map_err(|e| Failure { code: "query_failed", message: e.to_string() })?;
    let counts = counts.map_err(|e| Failure { code: "query_failed", message: format!("storing the catch-up: {e}") })?;
    // the marks of the cars still matched as they were when the dump began: a car matched again meanwhile had
    // its mark cleared (it is caught up from its start), and this dump's mark would put that back
    let now: Vec<(i64, CarId)> = store
        .get()
        .map(|c| {
            c.cars.iter().filter_map(|k| Some((k.teslamate_car.parse::<i64>().ok()?, match_car(k.matched)?))).collect()
        })
        .unwrap_or_default();
    let kept = |t: &i64| pairs.iter().any(|p| p.0 == *t && now.contains(p));
    let mut next = store.cursor().unwrap_or_default();
    for (t, ms) in &dumped.cars {
        if kept(t) {
            next.cars.insert(*t, *ms);
        }
    }
    for (t, ids) in &dumped.ids {
        if kept(t) {
            next.ids.insert(*t, ids.clone());
        }
    }
    // (the geofences go with no car: the dump's are places now, whatever the cars are matched to)
    if let Some(dumped) = &dumped.geofences {
        let mut seen = next.geofences.take().unwrap_or_default();
        seen.extend(dumped);
        next.geofences = Some(seen);
    }
    store.set_cursor(&next).map_err(|e| Failure { code: "query_failed", message: e.to_string() })?;
    // (given back once the cursor is saved)
    drop(held);
    Ok(counts)
}

/// The run a catch-up loop belongs to: it is over once [`Service::start`] or [`Service::stop`] moved `now` on.
struct Run {
    now: Arc<std::sync::atomic::AtomicU64>,
    mine: u64,
}

impl Run {
    fn current(&self) -> bool {
        self.now.load(std::sync::atomic::Ordering::Acquire) == self.mine
    }
}

/// The wait before the catch-up reads its settings again when it could not (ms).
const SETTINGS_RETRY_MS: u64 = 60_000;

async fn db_loop<S: Sink>(
    store: Store,
    sink: Arc<S>,
    status: Arc<Mutex<Status>>,
    pull_now: Arc<tokio::sync::Notify>,
    run: Run,
    every: Option<Duration>,
) {
    // the database trouble last told to the sink
    let mut told: Told = None;
    loop {
        // removed, paused, the catch-up turned off, or another run started: no catch-up is tried again
        if !run.current() {
            return;
        }
        let (r, every_ms) = match store.get() {
            Ok(c) if c.paused || !c.database.enabled => return,
            Ok(c) => {
                {
                    let mut st = lock(&status);
                    if !run.current() {
                        return;
                    }
                    st.database.state = DbState::Syncing;
                }
                let r = sync_once(&store, &sink, &status, &c).await;
                (r, c.database.interval_s.max(60) * 1000)
            }
            // (a removal moves the run on: settings that can't be read, or are missing, are so only for a moment. A
            // failed catch-up, tried again soon)
            Err(e) => {
                let f = Failure { code: "query_failed", message: format!("reading the settings: {e}") };
                (Err(f), SETTINGS_RETRY_MS)
            }
        };
        let now = mqtt::now_ms();
        let every_ms = match every {
            Some(d) => u64::try_from(d.as_millis()).unwrap_or(u64::MAX).max(1),
            None => every_ms,
        };
        let next = now.saturating_add(every_ms);
        {
            let mut st = lock(&status);
            // (stopped meanwhile: the status is the next run's, and nothing is said or tried again for this one.
            // Checked under the status' lock: a stop moves the run on before it sets the status)
            if !run.current() {
                return;
            }
            st.database.next_sync_ms = Some(next);
            match &r {
                Ok(counts) => {
                    st.database.state = DbState::Ok;
                    st.database.last_sync_ms = Some(now);
                    st.database.drives += counts.drives;
                    st.database.charges += counts.charges;
                    st.database.positions += counts.positions;
                    st.database.last_error = None;
                }
                Err(f) => {
                    tracing::warn!(code = f.code, "local TeslaMate: the database catch-up failed: {}", f.message);
                    // failing the same way again: since its first failure
                    let at = st.database.last_error.as_ref().filter(|e| e.code == f.code).map_or(now, |e| e.at_ms);
                    st.database.state = DbState::Error;
                    st.database.last_error = Some(err(f, at));
                }
            }
            st.database.runs += 1;
            st.database.last_run_ms = Some(now);
        }
        let st = lock(&status).clone();
        let now_told = told_of(st.db_problem().as_ref());
        // (not once stopped meanwhile: a removal's missing file is no trouble to tell)
        if now_told != told && run.current() {
            told = now_told;
            sink.changed(&st);
        }
        // (an admin's pull cuts the wait short)
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(next.saturating_sub(mqtt::now_ms()))) => {}
            _ = pull_now.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> Draft {
        Draft { mqtt: MqttConfig { host: "192.0.2.10".into(), ..MqttConfig::default() }, ..Draft::default() }
    }

    fn codes(r: Result<(), Vec<Invalid>>) -> Vec<(String, &'static str)> {
        r.err().unwrap_or_default().into_iter().map(|i| (i.field, i.code)).collect()
    }

    #[test]
    fn topics_that_say_where_the_car_is_are_private() {
        for t in [
            "latitude",
            "longitude",
            "location",
            "geofence",
            "active_route",
            "active_route_destination",
            "active_route_latitude",
            "active_route_longitude",
            "active_route_energy_at_arrival",
            "Est_Latitude",
        ] {
            assert!(private_topic(t), "{t}");
        }
        for t in ["battery_level", "speed", "state", "odometer", "charging_state"] {
            assert!(!private_topic(t), "{t}");
        }
    }

    #[test]
    fn a_password_over_plain_tcp_needs_the_tick() {
        assert!(validate(&draft(), None).is_ok(), "plain TCP without a password is fine");
        let mut d = draft();
        d.mqtt.username = Some("reader".into());
        d.mqtt_password = Password::Set(Secret::new("made-up-password"));
        assert_eq!(codes(validate(&d, None)), vec![("mqtt.password".to_string(), "plaintext_password")]);
        d.mqtt.allow_unencrypted = true;
        assert!(validate(&d, None).is_ok());
        d.mqtt.allow_unencrypted = false;
        d.mqtt.tls = true;
        assert!(validate(&d, None).is_ok());
        // a kept password counts too
        let saved = Config {
            version: 1,
            added_ms: 0,
            paused: false,
            mqtt: MqttConfig { host: "192.0.2.10".into(), password_set: true, tls: true, ..MqttConfig::default() },
            database: DbConfig::default(),
            cars: Vec::new(),
        };
        let mut k = draft();
        k.mqtt.tls = true;
        assert!(validate(&k, Some(&saved)).is_ok());
        k.mqtt.tls = false;
        let c = codes(validate(&k, Some(&saved)));
        assert!(c.contains(&("mqtt.password".to_string(), "password_resend")), "{c:?}");
        assert!(c.contains(&("mqtt.password".to_string(), "plaintext_password")), "{c:?}");
        // the database the same way, when on
        let mut d = draft();
        d.database = DbConfig { enabled: true, host: "192.0.2.10".into(), ..DbConfig::default() };
        d.db_password = Password::Set(Secret::new("made-up-password"));
        assert_eq!(codes(validate(&d, None)), vec![("database.password".to_string(), "plaintext_password")]);
    }

    #[test]
    fn a_kept_database_password_never_follows_a_host_changed_while_the_database_is_off() {
        let db = |enabled: bool, host: &str, port: u16, tls: bool| DbConfig {
            enabled,
            host: host.into(),
            port,
            tls,
            ..DbConfig::default()
        };
        let port = DbConfig::default().port;
        let saved = Config {
            version: 1,
            added_ms: 0,
            paused: false,
            mqtt: MqttConfig { host: "192.0.2.10".into(), ..MqttConfig::default() },
            database: DbConfig { password_set: true, ..db(true, "192.0.2.10", port, true) },
            cars: Vec::new(),
        };
        let with = |database: DbConfig, db_password: Password| Draft { database, db_password, ..draft() };
        let resend = vec![("database.password".to_string(), "password_resend")];
        // on or off: another host, port or TLS with the password kept is refused (else it would be saved as the
        // host the password belongs to, and go there once the database is on again)
        for enabled in [true, false] {
            for moved in [db(enabled, "192.0.2.66", port, true), db(enabled, "192.0.2.10", port + 1, true)] {
                assert_eq!(codes(validate(&with(moved, Password::Keep), Some(&saved))), resend, "{enabled}");
            }
            let c = codes(validate(&with(db(enabled, "192.0.2.10", port, false), Password::Keep), Some(&saved)));
            assert!(c.contains(&resend[0]), "{enabled}: {c:?}");
            // the same place, the password removed, or typed again: fine
            assert!(validate(&with(db(enabled, "192.0.2.10", port, true), Password::Keep), Some(&saved)).is_ok());
            assert!(validate(&with(db(enabled, "192.0.2.66", port, true), Password::Remove), Some(&saved)).is_ok());
            let typed = Password::Set(Secret::new("made-up-password"));
            assert!(validate(&with(db(enabled, "192.0.2.66", port, true), typed), Some(&saved)).is_ok());
        }
        // no password saved: an unused database's host is anything
        let mut bare = saved.clone();
        bare.database.password_set = false;
        assert!(validate(&with(db(false, "192.0.2.66", port, true), Password::Keep), Some(&bare)).is_ok());
    }

    /// A kept password goes only to the server with the certificate pinned when it was typed: another pin, a new one or
    /// none needs it again, for both sides, the database also while it is off. How a pin is written does not matter.
    #[test]
    fn a_kept_password_never_follows_another_certificate_pin() {
        let (a, b) = ("ab".repeat(32), "cd".repeat(32));
        let mqtt = |pin: Option<&str>| MqttConfig {
            host: "192.0.2.10".into(),
            username: Some("reader".into()),
            password_set: true,
            tls: true,
            pin_sha256: pin.map(str::to_string),
            ..MqttConfig::default()
        };
        let database = |enabled: bool, pin: Option<&str>| DbConfig {
            enabled,
            host: "192.0.2.10".into(),
            password_set: true,
            tls: true,
            pin_sha256: pin.map(str::to_string),
            ..DbConfig::default()
        };
        let resend = |side: &str| vec![(format!("{side}.password"), "password_resend")];
        let colons = vec!["AB"; 32].join(":");
        for enabled in [true, false] {
            for (was, now, same) in [
                (Some(a.as_str()), Some(a.as_str()), true),
                (Some(a.as_str()), Some(colons.as_str()), true),
                (None, None, true),
                (Some(a.as_str()), Some(b.as_str()), false),
                (Some(a.as_str()), None, false),
                (None, Some(b.as_str()), false),
            ] {
                let saved = Config {
                    version: 1,
                    added_ms: 0,
                    paused: false,
                    mqtt: mqtt(was),
                    database: database(enabled, was),
                    cars: Vec::new(),
                };
                let why = format!("{enabled}: {was:?} to {now:?}");
                let m = Draft { mqtt: mqtt(now), database: saved.database.clone(), ..Draft::default() };
                let d = Draft { mqtt: saved.mqtt.clone(), database: database(enabled, now), ..Draft::default() };
                for (side, mut draft) in [("mqtt", m), ("database", d)] {
                    let want = if same { Vec::new() } else { resend(side) };
                    assert_eq!(codes(validate(&draft, Some(&saved))), want, "{side}: {why}");
                    // typed again, or removed: fine
                    for p in [Password::Set(Secret::new("made-up-password")), Password::Remove] {
                        draft.mqtt_password = p.clone();
                        draft.db_password = p;
                        assert!(validate(&draft, Some(&saved)).is_ok(), "{side}: {why}");
                    }
                }
            }
        }
    }

    #[test]
    fn hosts_prefixes_pins() {
        for h in ["192.0.2.10", "teslamate.lan", "2001:db8::1", "pi"] {
            assert!(host_ok(h), "{h}");
        }
        for h in ["", "mqtt://192.0.2.10", "192.0.2.10:1883", "a b", "x/y"] {
            assert!(!host_ok(h), "{h}");
        }
        assert!(prefix_ok("teslamate") && prefix_ok("home/teslamate"));
        for p in ["", "a/+", "#", "$SYS", "a//b", "/a", "a/"] {
            assert!(!prefix_ok(p), "{p}");
        }
        let mut d = draft();
        d.mqtt.pin_sha256 = Some(vec!["AB"; 32].join(":"));
        normalize(&mut d);
        assert_eq!(d.mqtt.pin_sha256.as_deref(), Some("ab".repeat(32).as_str()));
        assert_eq!(codes(validate(&d, None)), vec![("mqtt.pin_sha256".to_string(), "invalid")], "a pin needs TLS");
    }

    #[test]
    fn suggestions() {
        let cars = [
            Candidate { car: 3, name: "Made-up Car", vin_prefix: Some("5YJ3E1EA0PF") },
            Candidate { car: 4, name: "Other", vin_prefix: None },
        ];
        let mut c = LocalCar { teslamate_car: "1".into(), display_name: None, vin_prefix: None, matched: None };
        assert_eq!(suggest(&c, &cars), None);
        c.display_name = Some("made-up car".into());
        assert_eq!(suggest(&c, &cars), Some(3));
        c.display_name = Some("Other".into());
        c.vin_prefix = Some("5YJ3E1EA0P".into());
        assert_eq!(suggest(&c, &cars), Some(3), "the VIN prefix first");
    }

    /// A sink that counts the holds given out and refuses one once it is stopping.
    #[derive(Default)]
    struct Holding {
        held: Arc<std::sync::atomic::AtomicUsize>,
        stopping: std::sync::atomic::AtomicBool,
        stored: Mutex<Vec<usize>>,
    }

    struct Held(Arc<std::sync::atomic::AtomicUsize>);

    impl Drop for Held {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl Sink for Holding {
        fn new_car(&self, _: &NewCar) -> Result<CarId, SinkError> {
            Ok(1)
        }
        fn points(&self, _: CarId, _: &[Sample], _: &[ApiFact]) -> Result<(), SinkError> {
            Ok(())
        }
        fn catch_up(&self, _: &Path, _: &[(i64, CarId)]) -> Result<catchup::Counts, SinkError> {
            lock(&self.stored).push(self.held.load(std::sync::atomic::Ordering::SeqCst));
            Ok(catchup::Counts::default())
        }
        fn hold(&self) -> Option<Hold> {
            if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
                return None;
            }
            self.held.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(Box::new(Held(self.held.clone())))
        }
    }

    /// A catch-up's dump is stored, its file deleted and its cursor saved under the sink's hold on the data folder,
    /// given back once the cursor is saved; once the side that stops the writers is stopping, none of it happens.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_catch_up_stores_deletes_and_moves_its_cursor_only_under_a_hold() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let sink = Arc::new(Holding::default());
        let svc = Service::new(&data, Arc::new(v), sink.clone(), Options::default());
        let cfg = Config {
            version: 0,
            added_ms: 0,
            paused: false,
            mqtt: MqttConfig { host: "192.0.2.10".into(), ..MqttConfig::default() },
            database: DbConfig::default(),
            cars: vec![LocalCar {
                teslamate_car: "1".into(),
                display_name: None,
                vin_prefix: None,
                matched: Some(Match::Car { car: 5 }),
            }],
        };
        svc.store().put(0, cfg, &Password::Keep, &Password::Keep, 1_800_000_000_000).unwrap();
        let tmp = svc.store().dump_path().with_extension("dump.0");
        let dump = || DumpFile::new(tmp.clone(), sink.clone());
        let mut dumped = catchup::Cursor::default();
        dumped.cars.insert(1, 1_800_000_060_000);
        dumped.geofences = Some([3, 4].into());

        // stopping: nothing stored, the file kept for the next catch-up, the cursor as it was
        sink.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        std::fs::write(&tmp, b"-- made-up dump\n").unwrap();
        assert!(store_dump(svc.store(), &sink, dump(), &[(1, 5)], &dumped).await.is_err());
        assert!(lock(&sink.stored).is_empty(), "the dump was stored once stopping");
        assert!(tmp.exists(), "the dump file was deleted once stopping");
        assert_eq!(svc.store().cursor().unwrap(), catchup::Cursor::default(), "the cursor moved once stopping");

        // running: stored and deleted under the hold, the cursor moved, the hold given back
        sink.stopping.store(false, std::sync::atomic::Ordering::SeqCst);
        store_dump(svc.store(), &sink, dump(), &[(1, 5)], &dumped).await.unwrap();
        assert_eq!(*lock(&sink.stored), vec![1], "the dump was stored without a hold");
        assert!(!tmp.exists(), "the dump file is left");
        assert_eq!(svc.store().cursor().unwrap().cars.get(&1), Some(&1_800_000_060_000));
        assert_eq!(svc.store().cursor().unwrap().geofences, Some([3, 4].into()), "read again at the next catch-up");
        assert_eq!(sink.held.load(std::sync::atomic::Ordering::SeqCst), 0, "the hold was not given back");
    }

    /// The dump files an older version left unsealed go by themselves at the next start, with nothing added, or paused,
    /// and with a removal; a file of another name, and one a catch-up uses now, stay.
    #[tokio::test]
    async fn dumps_left_behind_go_at_the_next_start_and_with_a_removal() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let sink = Arc::new(Holding::default());
        let svc = Service::new(&data, Arc::new(v), sink.clone(), Options::default());
        let folder = data.join("teslamate-local");
        // nothing was ever added: nothing is made
        svc.start();
        assert!(!folder.exists());

        std::fs::create_dir_all(&folder).unwrap();
        let (left, others) = (["catchup.dump", "catchup.dump.0", "catchup.dump.12"], ["catchup.dump.old", "notes.0"]);
        let leave = || {
            for f in left.iter().chain(&others) {
                std::fs::write(folder.join(f), b"COPY public.positions (made-up)\n").unwrap();
            }
        };
        let there = |fs: &[&str]| fs.iter().filter(|f| folder.join(f).exists()).count();
        // not added
        leave();
        svc.start();
        assert_eq!((there(&left), there(&others)), (0, 2), "not added");
        // added and paused, the dump under way kept until it is done with
        let cfg = Config {
            version: 0,
            added_ms: 0,
            paused: true,
            mqtt: MqttConfig { host: "192.0.2.10".into(), ..MqttConfig::default() },
            database: DbConfig::default(),
            cars: Vec::new(),
        };
        svc.store().put(0, cfg, &Password::Keep, &Password::Keep, 1_800_000_000_000).unwrap();
        leave();
        let used = DumpFile::new(folder.join("catchup.dump.12"), sink.clone());
        svc.start();
        assert!(used.path.exists(), "a dump in use was deleted");
        assert_eq!((there(&left), there(&others)), (1, 2), "paused");
        drop(used);
        assert_eq!(there(&left), 0, "a dump is left once nothing uses it");
        // removed
        leave();
        svc.remove().unwrap();
        assert_eq!((there(&left), there(&others)), (0, 2), "removed");
        // a side that stops the writers: nothing is deleted
        leave();
        sink.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        svc.start();
        assert_eq!(there(&left), 3, "deleted once stopping");
    }

    /// A made-up "database" on this machine that counts the connections made to it and closes each at once (every
    /// catch-up connects once, and fails).
    async fn counting_database() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n2 = n.clone();
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                n2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                drop(c);
            }
        });
        (port, n)
    }

    /// Waits up to 10 s for more than `than` catch-up attempts.
    async fn attempts_above(n: &std::sync::atomic::AtomicUsize, than: usize) -> usize {
        for _ in 0..200 {
            let now = n.load(std::sync::atomic::Ordering::SeqCst);
            if now > than {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no catch-up attempt after {than}");
    }

    /// No catch-up attempt for a while (many intervals), once whatever was under way at the change had its moment.
    async fn no_more_attempts(n: &std::sync::atomic::AtomicUsize, why: &str) {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = n.load(std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), before, "a catch-up was tried again once {why}");
    }

    /// Removing the local TeslaMate, pausing it or turning its catch-up off stops the database catch-up at once: it
    /// is never tried again (nothing retried every interval against a database that refuses). Adding it back,
    /// resuming or turning it on again starts it again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn removing_pausing_or_turning_off_stops_the_catch_up_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let opts = Options {
            connect_timeout: Duration::from_secs(2),
            backoff: (Duration::from_millis(200), Duration::from_secs(1)),
            catchup_every: Some(Duration::from_millis(150)),
            ..Options::default()
        };
        let svc = Service::new(&data, Arc::new(v), Arc::new(Holding::default()), opts);
        // the broker: a port bound but never listening (refused); the database: the counting one
        let broker = tokio::net::TcpSocket::new_v4().unwrap();
        broker.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let broker_port = broker.local_addr().unwrap().port();
        let (db_port, n) = counting_database().await;
        let draft = |db_on: bool| Draft {
            mqtt: MqttConfig { host: "127.0.0.1".into(), port: broker_port, ..MqttConfig::default() },
            database: DbConfig { enabled: db_on, host: "127.0.0.1".into(), port: db_port, ..DbConfig::default() },
            ..Draft::default()
        };
        let now = 1_800_000_000_000;

        // added with the catch-up on: tried again and again (it keeps failing)
        let c = svc.put(0, draft(true), now).unwrap();
        let seen = attempts_above(&n, 1).await;
        assert!(svc.running());

        // removed: never tried again, nothing runs, nothing to say
        svc.remove().unwrap();
        assert!(!svc.running() && !svc.store().exists());
        no_more_attempts(&n, "removed").await;
        assert_eq!(svc.status().database, DbStatus::default());
        assert!(svc.status().db_problem().is_none());

        // added back: tried again
        let c2 = svc.put(0, draft(true), now).unwrap();
        assert_eq!(c2.version, c.version, "a new file starts again at version 1");
        let seen = attempts_above(&n, seen.max(n.load(std::sync::atomic::Ordering::SeqCst))).await;

        // paused: never tried again, until resumed
        let p = svc.set_paused(c2.version, true).unwrap();
        no_more_attempts(&n, "paused").await;
        assert_eq!(svc.status().database.state, DbState::Paused);
        assert!(!svc.running());
        let r = svc.set_paused(p.version, false).unwrap();
        let seen = attempts_above(&n, seen.max(n.load(std::sync::atomic::Ordering::SeqCst))).await;

        // the catch-up turned off (MQTT still read): never tried again, until turned on
        let off = svc.put(r.version, draft(false), now).unwrap();
        no_more_attempts(&n, "the catch-up was turned off").await;
        assert_eq!(svc.status().database.state, DbState::Off);
        assert!(svc.running(), "MQTT is still read");
        svc.put(off.version, draft(true), now).unwrap();
        attempts_above(&n, seen.max(n.load(std::sync::atomic::Ordering::SeqCst))).await;

        // a stop (shutdown) as well
        svc.stop();
        no_more_attempts(&n, "stopped").await;
        // removed while stopped: still nothing
        svc.remove().unwrap();
        no_more_attempts(&n, "removed while stopped").await;
    }

    /// A removal whose file is gone already still stops whatever reads it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_removal_of_a_file_gone_already_still_stops_the_catch_up() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let opts = Options { catchup_every: Some(Duration::from_millis(150)), ..Options::default() };
        let svc = Service::new(&data, Arc::new(v), Arc::new(Holding::default()), opts);
        let broker = tokio::net::TcpSocket::new_v4().unwrap();
        broker.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let broker_port = broker.local_addr().unwrap().port();
        let (db_port, n) = counting_database().await;
        let d = Draft {
            mqtt: MqttConfig { host: "127.0.0.1".into(), port: broker_port, ..MqttConfig::default() },
            database: DbConfig { enabled: true, host: "127.0.0.1".into(), port: db_port, ..DbConfig::default() },
            ..Draft::default()
        };
        svc.put(0, d, 1_800_000_000_000).unwrap();
        attempts_above(&n, 1).await;
        // the file deleted under it (not through the service), then a removal: answered as not added, and stopped
        svc.store().remove().unwrap();
        assert!(matches!(svc.remove(), Err(ServiceError::NotAdded)));
        assert!(!svc.running());
        no_more_attempts(&n, "removed").await;
    }

    type Counter = Arc<std::sync::atomic::AtomicUsize>;

    /// A service with made-up hosts on this machine: the broker and the database both count the connections made to
    /// them (each closed at once: every MQTT try and every catch-up connects once, and fails).
    async fn counted_service() -> (tempfile::TempDir, Service<Holding>, Draft, Counter, Counter) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let opts = Options {
            connect_timeout: Duration::from_secs(2),
            backoff: (Duration::from_millis(100), Duration::from_millis(200)),
            catchup_every: Some(Duration::from_millis(150)),
            ..Options::default()
        };
        let svc = Service::new(&data, Arc::new(v), Arc::new(Holding::default()), opts);
        let (broker_port, broker) = counting_database().await;
        let (db_port, db) = counting_database().await;
        let d = Draft {
            mqtt: MqttConfig { host: "127.0.0.1".into(), port: broker_port, ..MqttConfig::default() },
            database: DbConfig { enabled: true, host: "127.0.0.1".into(), port: db_port, ..DbConfig::default() },
            ..Draft::default()
        };
        (dir, svc, d, broker, db)
    }

    /// The settings file that can't be read for a moment (damaged bytes, then missing): the catch-up fails and says so,
    /// and goes on by itself once the file is back, without a start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_catch_up_goes_on_after_the_settings_could_not_be_read() {
        /// Waits up to 10 s for a failed catch-up, of reading the settings or of the database.
        async fn failed(svc: &Service<Holding>, settings: bool) -> bool {
            for _ in 0..500 {
                let d = svc.status().database;
                if d.state == DbState::Error
                    && d.last_error.is_some_and(|e| e.message.starts_with("reading the settings") == settings)
                {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            false
        }
        let (dir, svc, d, _broker, _db) = counted_service().await;
        svc.put(0, d, 1_800_000_000_000).unwrap();
        // (the made-up database refuses every catch-up)
        assert!(failed(&svc, false).await, "no catch-up was tried");
        let file = dir.path().join("data").join("teslamate-local").join("config.json");
        let good = std::fs::read(&file).unwrap();
        for missing in [false, true] {
            if missing {
                std::fs::remove_file(&file).unwrap();
            } else {
                std::fs::write(&file, b"made-up damage").unwrap();
            }
            assert!(failed(&svc, true).await, "missing: {missing}: nothing said");
            assert!(svc.status().db_problem().is_some() && svc.status().database.next_sync_ms.is_some());
            std::fs::write(&file, &good).unwrap();
            assert!(failed(&svc, false).await, "missing: {missing}: no catch-up was tried again");
        }
        svc.stop();
    }

    /// Settings that can't be read at the moment of the start: they are read again, and the broker and the database are
    /// read once they can be. A stop meanwhile ends that. With nothing added, nothing is started or written.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_start_that_cannot_read_the_settings_starts_once_it_can() {
        let (dir, svc, d, broker, db) = counted_service().await;
        let folder = dir.path().join("data").join("teslamate-local");
        svc.start();
        assert!(!svc.running() && !folder.exists(), "nothing was added");

        // (saved, not started)
        let cfg =
            Config { version: 0, added_ms: 0, paused: false, mqtt: d.mqtt, database: d.database, cars: Vec::new() };
        svc.store().put(0, cfg, &Password::Keep, &Password::Keep, 1_800_000_000_000).unwrap();
        let file = folder.join("config.json");
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, b"made-up damage").unwrap();
        svc.start();
        assert!(svc.running(), "the settings are not read again");
        svc.stop();
        assert!(!svc.running(), "still reading the settings once stopped");
        svc.start();
        std::fs::write(&file, &good).unwrap();
        attempts_above(&broker, 0).await;
        attempts_above(&db, 0).await;
        svc.stop();
    }

    /// A removal stops the catch-up before the settings file goes: one that found it missing would say it failed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_removal_stops_the_catch_up_before_the_file_goes() {
        let (_dir, svc, d, _broker, db) = counted_service().await;
        svc.put(0, d, 1_800_000_000_000).unwrap();
        attempts_above(&db, 0).await;
        // (the removal can't delete the file while a change of it is under way)
        let saved = svc.store().update(None, |_| {
            let s = svc.clone();
            let removing = std::thread::spawn(move || s.remove());
            let stopped = (0..500).any(|_| {
                std::thread::sleep(Duration::from_millis(10));
                svc.status().database.state == DbState::Off
            });
            (stopped, removing)
        });
        let (stopped, removing) = saved.unwrap().1;
        assert!(stopped, "the catch-up still ran when the file was to go");
        removing.join().unwrap().unwrap();
        assert!(!svc.running() && !svc.store().exists());
    }

    /// A removal that can't delete the settings file leaves the service as it was: reading, or paused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_removal_that_fails_leaves_it_reading_or_paused() {
        let (dir, svc, d, _broker, _db) = counted_service().await;
        let file = dir.path().join("data").join("teslamate-local").join("config.json");
        let aside = file.with_extension("aside");
        let c = svc.put(0, d, 1_800_000_000_000).unwrap();
        // (a folder in the file's place can't be deleted as a file)
        let fails = || {
            std::fs::rename(&file, &aside).unwrap();
            std::fs::create_dir(&file).unwrap();
            assert!(matches!(svc.remove(), Err(ServiceError::Store(_))));
            std::fs::remove_dir(&file).unwrap();
            std::fs::rename(&aside, &file).unwrap();
        };
        fails();
        assert!(svc.running(), "nothing reads any more");
        svc.set_paused(c.version, true).unwrap();
        fails();
        assert!(!svc.running());
        assert_eq!((svc.status().mqtt.state, svc.status().database.state), (MqttState::Paused, DbState::Paused));
    }

    /// A sink that makes cars 1, 2, ... and keeps which was made for which ask.
    #[derive(Default)]
    struct Making {
        made: std::sync::atomic::AtomicU32,
        asks: Mutex<HashMap<String, CarId>>,
    }

    impl Sink for Making {
        fn new_car(&self, _: &NewCar) -> Result<CarId, SinkError> {
            Ok(self.made.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1)
        }
        fn new_car_for(&self, ask: &str, car: &NewCar) -> Result<CarId, SinkError> {
            if let Some(made) = lock(&self.asks).get(ask) {
                return Ok(*made);
            }
            let made = self.new_car(car)?;
            lock(&self.asks).insert(ask.to_string(), made);
            Ok(made)
        }
        fn new_car_done(&self, ask: &str) {
            lock(&self.asks).remove(ask);
        }
        fn points(&self, _: CarId, _: &[Sample], _: &[ApiFact]) -> Result<(), SinkError> {
            Ok(())
        }
        fn catch_up(&self, _: &Path, _: &[(i64, CarId)]) -> Result<catchup::Counts, SinkError> {
            Ok(catchup::Counts::default())
        }
    }

    /// A new car whose match can't be saved is made once, and matched once it can be; a new car chosen anew is
    /// another one, and a choice made meanwhile is kept.
    #[test]
    fn a_new_car_whose_match_cannot_be_saved_is_made_once() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let sink = Arc::new(Making::default());
        let svc = Service::new(&data, Arc::new(v), sink.clone(), Options::default());
        let cfg = Config {
            version: 0,
            added_ms: 0,
            paused: false,
            mqtt: MqttConfig { host: "192.0.2.10".into(), ..MqttConfig::default() },
            database: DbConfig::default(),
            cars: vec![LocalCar {
                teslamate_car: "1".into(),
                display_name: Some("Made-up".into()),
                vin_prefix: None,
                matched: Some(Match::New),
            }],
        };
        let config = svc.store().put(0, cfg, &Password::Keep, &Password::Keep, 1_800_000_000_000).unwrap();
        let mut live = Live {
            store: svc.store().clone(),
            sink: sink.clone(),
            status: Arc::new(Mutex::new(Status::default())),
            generation: svc.store().generation(),
            config,
            cars: HashMap::new(),
            sent: HashMap::new(),
            every_ms: 1_000,
            fresh_ms: 1_000,
            quiet_after_ms: QUIET_AFTER_MS,
            told: None,
        };
        let made = || sink.made.load(std::sync::atomic::Ordering::SeqCst);
        let matched = || svc.store().get().unwrap().cars[0].matched;

        let file = data.join("teslamate-local").join("config.json");
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, b"made-up damage").unwrap();
        live.make_new_cars();
        live.make_new_cars();
        assert_eq!(made(), 1, "a second, empty car");
        std::fs::write(&file, &good).unwrap();
        live.make_new_cars();
        assert_eq!((made(), matched()), (1, Some(Match::Car { car: 1 })));
        assert!(lock(&sink.asks).is_empty(), "the match is saved: nothing is asked any more");

        // a new car chosen again, with a car of an earlier choice still noted: another car
        let ask = new_car_ask(live.config.added_ms, "1");
        lock(&sink.asks).insert(ask, 1);
        let choose = |m: Match| {
            let version = svc.store().get().unwrap().version;
            svc.set_matches(version, &[("1".to_string(), Some(m))]).unwrap();
        };
        choose(Match::New);
        // (the choice is seen once the settings can be read again)
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, b"made-up damage").unwrap();
        live.sync();
        std::fs::write(&file, &good).unwrap();
        live.sync();
        live.make_new_cars();
        assert_eq!((made(), matched()), (2, Some(Match::Car { car: 2 })));

        // left out by an admin while its new car was made: still left out
        choose(Match::New);
        live.sync();
        choose(Match::LeaveOut);
        live.make_new_cars();
        assert_eq!(matched(), Some(Match::LeaveOut));
    }

    /// A save (its start) and a removal or a stop at the same moment: whichever lands last, nothing reads once the
    /// settings are gone (no reader left behind by a start that read them just before the removal).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_racing_a_removal_or_a_stop_leaves_nothing_reading() {
        let (_dir, svc, d, broker, db) = counted_service().await;
        let now = 1_800_000_000_000;
        for round in 0..60 {
            let go = Arc::new(std::sync::Barrier::new(2));
            let (s1, g1, d1) = (svc.clone(), go.clone(), d.clone());
            let saving = tokio::task::spawn_blocking(move || {
                g1.wait();
                let _ = s1.put(0, d1, now);
            });
            let (s2, g2) = (svc.clone(), go.clone());
            let ending = tokio::task::spawn_blocking(move || {
                g2.wait();
                // (a removal mostly; a stop every third round, the file then removed once both ended)
                if round % 3 == 2 {
                    s2.stop();
                } else {
                    let _ = s2.remove();
                }
            });
            saving.await.unwrap();
            ending.await.unwrap();
            if round % 3 == 2 {
                assert!(!svc.running() || svc.store().exists(), "round {round}: reading with no settings");
                let _ = svc.remove();
            }
            assert!(
                svc.store().exists() || !svc.running(),
                "round {round}: a reader still runs after the settings were removed"
            );
            let _ = svc.remove();
            assert!(!svc.running(), "round {round}: a reader still runs after the removal");
        }
        // nothing connects any more: neither the broker nor the database is tried again
        no_more_attempts(&db, "removed (the catch-up)").await;
        no_more_attempts(&broker, "removed (the MQTT reader)").await;
        assert_eq!(svc.status().database, DbStatus::default());
    }

    /// A retired service (the server let go of it: a stop, a restart, an import's switch) starts nothing again, not
    /// for a save or a resume admitted before that lands after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_retired_service_starts_nothing_again() {
        let (_dir, svc, d, broker, db) = counted_service().await;
        let c = svc.put(0, d.clone(), 1_800_000_000_000).unwrap();
        attempts_above(&db, 0).await;
        attempts_above(&broker, 0).await;
        svc.retire();
        assert!(svc.retired() && !svc.running());
        // a save after the retire: saved, read by nothing
        let c = svc.put(c.version, d, 1_800_000_000_000).unwrap();
        assert!(!svc.running(), "a save started a retired service");
        // a pause and a resume: the same
        let p = svc.set_paused(c.version, true).unwrap();
        svc.set_paused(p.version, false).unwrap();
        svc.start();
        assert!(!svc.running(), "a resume started a retired service");
        no_more_attempts(&db, "retired (the catch-up)").await;
        no_more_attempts(&broker, "retired (the MQTT reader)").await;
    }

    /// "Pull now": nothing added, or nothing read (its database off, nothing started), is refused; a catch-up's
    /// outcome reads as `read` or `failed`.
    #[tokio::test]
    async fn a_pull_needs_the_database_read_and_answers_the_catch_up() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let svc = Service::new(&data, Arc::new(v), Arc::new(Holding::default()), Options::default());
        assert!(matches!(svc.pull(Duration::from_millis(10)).await, Err(ServiceError::NotAdded)));
        let cfg = Config {
            version: 0,
            added_ms: 0,
            paused: false,
            mqtt: MqttConfig { host: "192.0.2.10".into(), ..MqttConfig::default() },
            database: DbConfig::default(),
            cars: Vec::new(),
        };
        svc.store().put(0, cfg, &Password::Keep, &Password::Keep, 1_800_000_000_000).unwrap();
        assert!(matches!(svc.pull(Duration::from_millis(10)).await, Err(ServiceError::NotReading)));

        let mut d = DbStatus { state: DbState::Ok, last_sync_ms: Some(1_800_000_000_000), ..DbStatus::default() };
        let o = Pulled::of(&d, 1_800_000_001_000);
        assert_eq!((o.state, o.data_ms), ("read", Some(1_800_000_000_000)));
        d.state = DbState::Error;
        d.last_error = Some(ErrorInfo { code: "query_failed".into(), message: "made-up".into(), at_ms: 1 });
        let o = Pulled::of(&d, 1_800_000_001_000);
        assert_eq!((o.state, o.code.as_deref()), ("failed", Some("query_failed")));
    }
}
