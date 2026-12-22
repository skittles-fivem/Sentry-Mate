//! Integrations: `/settings/mqtt` (GET, PUT), `/settings/mqtt/status`, `/settings/mqtt/preview`,
//! `/settings/mqtt/test`, `/settings/mqtt/rediscover` and `/network` (docs/ui-api.md, "Integrations"), and the
//! publisher that sends the cars' newest values to the broker ([`spawn`]).
//!
//! - **Stored** in the history's database (sealed with the vault) under the `mqtt` setting, as the mqtt crate's
//!   [`mqtt::Settings`] plus what only the pages use (Home Assistant's address, the place text for "at no saved
//!   place", the version). `/cars/{car}/events` renders with the same setting, so its payloads are what the broker
//!   gets. The password is write-only: GET answers `password: null` and `password_set`.
//! - **The rules** are the mqtt crate's, SMO's (`MqttSecurity.kt`): TLS unless the owner turns it off (`tls: false`
//!   is the owner allowing plain MQTT), a pin only with TLS, and never a password without TLS. A PUT that breaks one
//!   is `422 invalid` on the field to change.
//! - **Handing on more asks again**: a PUT that publishes more than before, or to another broker ([`hands_on_more`]),
//!   needs the admin's own password (and two-step code), as the publishing goes on after the session that set it up.
//!   Any other change, and what is saved already, needs none.
//! - **Publishing** ([`spawn`], started by `serve`): while MQTT is on, one connection publishes every car's newest
//!   values as the engine records them (and once for every car at start), and each drive and charge starting and
//!   ending on the event topic, once, as the engine records it ([`engine::query::published`]: those of the last
//!   [`RECENT_MS`], so a late upload still gives its events, a restart or a rebuild of old days none again). A saved
//!   change restarts it with the new settings, and the events that did not go out yet go with them; when that turns
//!   Home Assistant discovery off or changes a prefix, what the old layout left on the broker (discovery configs,
//!   retained values) is cleared first ([`mqtt::cleanup`]), and so is each car taken out of the set that publishes
//!   (`cars`: its values and its Home Assistant device, never the status topic the other cars share). The engine
//!   reports no car going away yet (no car can be deleted), so nothing is cleared for one. New software in a car
//!   (`software_changed`) and someone getting into it (`user_present`) are events too. What can't be read (the
//!   settings, the list of cars, a car) is tried again until it can, never taken as MQTT off, no cars or no values.
//!   Its counters answer `/status`: `last_error` is always a code (`connection_refused`, `auth_failed`,
//!   `tls_failed`, `pin_mismatch`, `timeout`, `invalid_settings`, `settings_unreadable`, `no_host`),
//!   `last_error_message` the words.
//! - **The test** connects with the saved settings, publishes one message on `<prefix>/test` and disconnects; it
//!   never touches the running connection.
//! - **Rediscover** ("Send to Home Assistant again") has the running connection send every car's discovery configs
//!   and values again in full, as at start, without a reconnect: for a broker that lost its retained messages.

use super::settings::{self as server, CHANGES};
use crate::ctx::target;
use crate::units::{self, Units};
use crate::{ApiError, ApiResult, AppState, Fields, JsonBody, Params, Viewer, ids};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use engine::Engine;
use engine::query::now::HeldReads;
use model::CarId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// The database setting the MQTT settings are kept under (the engine's `/cars/{car}/events` reads it too).
pub const KEY: &str = "mqtt";
/// The longest text published for a car at no saved place.
pub const MAX_NO_PLACE_TEXT: usize = 40;
/// How often the publisher's counters are looked at (for `last_used_ms` and `last_error_ms`).
const TICK: Duration = Duration::from_secs(5);
/// How far back drive and charge events are published: a day and a half covers a car away from the server's network
/// all day (its logs upload when it is back). Older ones are never sent, so a rebuild of old days sends nothing.
pub const RECENT_MS: u64 = 36 * 3_600_000;
/// How long changed cars wait for the engine to be idle before their events go out anyway (an engine kept busy by
/// many cars' uploads).
const EVENTS_WAIT: Duration = Duration::from_secs(60);
/// Event keys remembered per car (twice the most one look gives), so none is sent twice.
const SENT_PER_CAR: usize = 2 * engine::query::published::MAX_EVENTS;
/// A car published with values its store could not give (long work held it: what reads of it gave before, or
/// nothing) is published again this long after, until the store gives them.
const AGAIN: Duration = Duration::from_secs(1);
/// How long until a car (or the list of cars) is tried again when reading it failed: its next Now may be hours off
/// (parked, its input not answering), and until then the broker would have none of its values, or a stale one.
const READ_FAILED_AGAIN: Duration = Duration::from_secs(60);
/// How long until settings that could not be read are read again: first, doubling up to the most.
const SETTINGS_AGAIN: Duration = Duration::from_secs(5);
const SETTINGS_AGAIN_MOST: Duration = Duration::from_secs(60);

/// The MQTT setting as stored: the crate's settings, and what only the pages use.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Stored {
    #[serde(flatten)]
    pub settings: mqtt::Settings,
    /// This server's address as Home Assistant's users reach it (`https://host[:port]`): each car's device links to
    /// its Car overview there.
    pub ha_url: Option<String>,
    /// Published as the place of a car at no saved place (empty: an empty place).
    pub no_place_text: String,
    pub version: u64,
}

impl Default for Stored {
    fn default() -> Stored {
        Stored { settings: mqtt::Settings::default(), ha_url: None, no_place_text: String::new(), version: 1 }
    }
}

/// The publisher's side the handlers see (handed over with `Builder::service`; without it, settings are saved but
/// nothing publishes).
#[derive(Default)]
pub struct Publisher {
    /// The running publisher (the task in [`spawn`] owns it: when that task ends, it goes).
    live: Mutex<Weak<mqtt::Mqtt>>,
    restart: tokio::sync::Notify,
    log: Mutex<Log>,
}

#[derive(Default, Clone)]
struct Log {
    /// A code (as `/test` answers them), with the words in `last_error_message`.
    last_error: Option<String>,
    last_error_message: Option<String>,
    last_error_ms: Option<u64>,
    last_used_ms: Option<u64>,
    delivered: u64,
    seen_error: Option<String>,
}

impl Publisher {
    pub fn new() -> Publisher {
        Publisher::default()
    }

    fn running(&self) -> Option<Arc<mqtt::Mqtt>> {
        self.live.lock().unwrap_or_else(|p| p.into_inner()).upgrade()
    }

    fn log(&self) -> std::sync::MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn error(&self, code: &str, message: String, at_ms: u64) {
        let mut l = self.log();
        l.last_error = Some(code.to_string());
        l.last_error_message = Some(message);
        l.last_error_ms = Some(at_ms);
    }

    /// The saved settings were read: that they could not be is over.
    fn settings_read(&self) {
        let mut l = self.log();
        if l.last_error.as_deref() == Some("settings_unreadable") {
            l.last_error = None;
            l.last_error_message = None;
            l.last_error_ms = None;
        }
    }

    /// Looks at the running publisher's counters: a new delivery is a use of the connection, a new error is said
    /// with the time it was first seen.
    fn observe(&self, now_ms: u64) {
        let Some(m) = self.running() else { return };
        let s = m.stats();
        let mut l = self.log();
        // (fewer: another publisher, counting from 0 again, which is no use of the connection)
        if s.delivered > l.delivered {
            l.last_used_ms = Some(now_ms);
        }
        l.delivered = s.delivered;
        if s.last_error != l.seen_error {
            if let Some(e) = &s.last_error {
                l.last_error = Some(s.last_error_code.unwrap_or("connection_refused").to_string());
                l.last_error_message = Some(e.clone());
                l.last_error_ms = Some(now_ms);
            }
            l.seen_error = s.last_error.clone();
        }
    }
}

/// What the publisher is doing, for the connections overview ([`super::overview`]).
pub(crate) struct PublisherView {
    /// A publisher runs (none: MQTT off, or its settings could not start one).
    pub running: bool,
    pub connected: bool,
    /// Messages the broker acknowledged since this publisher started.
    pub delivered: u64,
    /// The last error's code, words and when it was first seen.
    pub last_error: Option<(String, String, u64)>,
    pub last_used_ms: Option<u64>,
}

impl Publisher {
    /// Looks at the counters (as `/status` does) and says what the publisher is doing.
    pub(crate) fn view(&self, now_ms: u64) -> PublisherView {
        self.observe(now_ms);
        let stats = self.running().map(|m| m.stats());
        let l = self.log().clone();
        let last_error = match (l.last_error, l.last_error_ms) {
            (Some(code), Some(at)) => Some((code, l.last_error_message.unwrap_or_default(), at)),
            _ => None,
        };
        PublisherView {
            running: stats.is_some(),
            connected: stats.as_ref().is_some_and(|x| x.connected),
            delivered: stats.as_ref().map_or(0, |x| x.delivered),
            last_error,
            last_used_ms: l.last_used_ms,
        }
    }
}

/// The ports the server listens on, for `/network` (handed over with `Builder::service`).
#[derive(Debug, Clone, Copy)]
pub struct Network {
    pub web_port: u16,
    pub upload_port: u16,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/settings/mqtt", get(read).put(replace))
        .route("/api/v1/settings/mqtt/status", get(status))
        .route("/api/v1/settings/mqtt/preview", get(preview))
        .route("/api/v1/settings/mqtt/test", post(test))
        .route("/api/v1/settings/mqtt/rediscover", post(rediscover))
        .route("/api/v1/network", get(network))
}

// ---- stored

fn db_err<E: std::fmt::Display>(what: &str) -> impl Fn(E) -> ApiError + '_ {
    move |e| ApiError::server(format!("{what}: {e}"))
}

/// The saved MQTT setting (the defaults until a first save).
pub fn load(e: &Engine) -> ApiResult<Stored> {
    let saved = e.db().setting(KEY).map_err(db_err("reading the MQTT settings"))?;
    Ok(match saved {
        Some(v) => serde_json::from_value(v).unwrap_or_else(|err| {
            tracing::error!("the MQTT settings can't be read ({err}); MQTT stays off until they are saved again");
            Stored::default()
        }),
        None => Stored::default(),
    })
}

fn save(e: &Engine, s: &Stored) -> ApiResult<()> {
    e.db().set_setting(KEY, serde_json::to_value(s)?).map_err(db_err("saving the MQTT settings"))
}

/// The server's units as MQTT's.
pub fn mqtt_units(u: Units) -> mqtt::Units {
    mqtt::Units {
        distance: match u.distance {
            units::Distance::Km => mqtt::DistanceUnit::Km,
            units::Distance::Mi => mqtt::DistanceUnit::Mi,
        },
        temperature: match u.temperature {
            units::Temperature::C => mqtt::TemperatureUnit::C,
            units::Temperature::F => mqtt::TemperatureUnit::F,
        },
        pressure: match u.pressure {
            units::Pressure::Bar => mqtt::PressureUnit::Bar,
            units::Pressure::Psi => mqtt::PressureUnit::Psi,
        },
    }
}

/// The server's units changed (`/settings`): MQTT follows them (called under [`CHANGES`]).
pub(crate) fn follow_units(app: &AppState, e: &Engine, u: Units) -> ApiResult<()> {
    let mut s = load(e)?;
    let mu = mqtt_units(u);
    if s.settings.units != mu {
        s.settings.units = mu;
        save(e, &s)?;
        if let Ok(p) = app.service::<Publisher>() {
            p.restart.notify_one();
        }
    }
    Ok(())
}

/// The broker of the setting as the pages show it: host, port, TLS.
fn broker_parts(s: &mqtt::Settings) -> (String, u16, bool) {
    match mqtt::settings::parse_broker(&s.broker, true) {
        Ok(b) => (b.host, b.port, b.tls),
        Err(_) => (String::new(), if s.allow_unencrypted { 1883 } else { 8883 }, !s.allow_unencrypted),
    }
}

fn broker_url(host: &str, port: u16, tls: bool) -> String {
    if host.is_empty() {
        return String::new();
    }
    let scheme = if tls { "mqtts" } else { "mqtt" };
    if host.contains(':') { format!("{scheme}://[{host}]:{port}") } else { format!("{scheme}://{host}:{port}") }
}

fn view(s: &Stored) -> Value {
    let m = &s.settings;
    let (host, port, tls) = broker_parts(m);
    json!({
        "enabled": m.enabled,
        "host": host,
        "port": port,
        "username": m.username,
        "password": null,
        "password_set": m.password.as_deref().is_some_and(|p| !p.is_empty()),
        "tls": tls,
        "pin_sha256": m.cert_sha256,
        "namespace": m.prefix,
        "publish_location": m.publish_location,
        "ha_discovery": { "enabled": m.discovery, "prefix": m.discovery_prefix, "url": s.ha_url },
        "no_place_text": s.no_place_text,
        // the cars that publish: null for every car, new ones included; a list for those alone
        "cars": m.cars.as_ref().map(|c| c.iter().map(|c| ids::car(*c)).collect::<Vec<_>>()),
        "version": s.version,
    })
}

/// The MQTT link publishes every car, so its settings, a change and a test are for an admin who sees every car only:
/// an admin of some cars could otherwise point the feed at a broker of their own and read the other cars' values.
const EVERY_CAR: &str =
    "Only an admin who sees every car can read, change, test or resend the MQTT link: it publishes every car.";

async fn read(State(app): State<AppState>, v: Viewer) -> ApiResult<Json<Value>> {
    v.every_car(EVERY_CAR)?;
    let e = app.service::<Engine>()?;
    let s = app.blocking(move |_| load(&e)).await?;
    Ok(Json(view(&s)))
}

// ---- PUT

const FIELDS: &[&str] = &[
    "enabled",
    "host",
    "port",
    "username",
    "password",
    "tls",
    "pin_sha256",
    "namespace",
    "publish_location",
    "ha_discovery",
    "no_place_text",
    "cars",
];

/// `400` on the field when it is missing or not of its type.
fn req<'a>(body: &'a JsonBody, k: &str, bad: &mut Fields) -> Option<&'a Value> {
    let v = body.get(k);
    if v.is_none() {
        bad.add(k, "Required (PUT sends the whole setting; leave out only password to keep it).");
    }
    v
}

fn req_bool(body: &JsonBody, k: &str, bad: &mut Fields) -> bool {
    match req(body, k, bad) {
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            bad.add(k, "Must be true or false.");
            false
        }
        None => false,
    }
}

fn req_text(body: &JsonBody, k: &str, bad: &mut Fields) -> String {
    match req(body, k, bad) {
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            bad.add(k, "Must be text.");
            String::new()
        }
        None => String::new(),
    }
}

/// Text or null; empty text counts as null.
fn req_opt_text(body: &JsonBody, k: &str, bad: &mut Fields) -> Option<String> {
    match req(body, k, bad) {
        Some(Value::String(s)) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        Some(Value::Null) | None => None,
        Some(_) => {
            bad.add(k, "Must be text or null.");
            None
        }
    }
}

/// A broker host: a DNS name, an IPv4 address or an IPv6 address (without brackets).
fn host_ok(h: &str) -> bool {
    h.parse::<std::net::Ipv6Addr>().is_ok() || server::is_host_name(h)
}

/// Which field an mqtt crate rule is about.
fn field_of(e: &mqtt::Error) -> &'static str {
    use mqtt::Error as E;
    match e {
        E::NoScheme | E::UnsupportedScheme(_) | E::CredentialsInUrl | E::BadAddress(_) => "host",
        E::Unencrypted(_) | E::PasswordUnencrypted => "tls",
        E::PasswordWithoutUser | E::BadPassword => "password",
        E::BadUsername => "username",
        E::BadPin | E::PinWithoutTls => "pin_sha256",
        E::BadPrefix(_) => "namespace",
        E::BadClientId | E::BadLimit(_) | E::Tls(_) | E::NoRuntime => "body",
    }
}

/// Whether `host`, `port`, `tls` and `pin` name the broker the saved setting connects to (the same certificate pin, or
/// none on both).
fn same_broker(saved: &mqtt::Settings, host: &str, port: u16, tls: bool, pin: Option<&str>) -> bool {
    let Ok(old) = mqtt::settings::parse_broker(&saved.broker, true) else { return false };
    let norm = |p: Option<&str>| p.map(mqtt::security::normalize_fingerprint);
    old.host.eq_ignore_ascii_case(host)
        && old.port == port
        && old.tls == tls
        && norm(saved.cert_sha256.as_deref()) == norm(pin)
}

/// Whether `new` hands on more than `old`, or to another place: publishing turned on, another broker (host, port, TLS
/// or pin; also while publishing is off, as the test connects to the saved one), the position or a car added. Such a
/// change outlives the session that makes it, so it needs the password again.
fn hands_on_more(old: &mqtt::Settings, new: &mqtt::Settings) -> bool {
    let (host, port, tls) = broker_parts(new);
    if !host.is_empty() && !same_broker(old, &host, port, tls, new.cert_sha256.as_deref()) {
        return true;
    }
    let more_cars = match (&old.cars, &new.cars) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(old), Some(new)) => !new.is_subset(old),
    };
    new.enabled && (!old.enabled || more_cars || (new.publish_location && !old.publish_location))
}

/// The cars a PUT's `cars` names: absent keeps the saved choice (a client from before it), null is every car (new
/// ones included), a list those alone. `400` on `cars` for anything else, or a car the server does not have (`all`).
fn cars_of_body(body: &JsonBody, all: &[CarId], bad: &mut Fields) -> Option<Option<std::collections::BTreeSet<CarId>>> {
    match body.get("cars") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::Array(list)) => {
            let all: std::collections::BTreeSet<CarId> = all.iter().copied().collect();
            let (mut set, mut unknown, mut not_ids) = (std::collections::BTreeSet::new(), Vec::new(), false);
            for x in list {
                match x.as_str().and_then(ids::parse_car) {
                    Some(c) if all.contains(&c) => {
                        set.insert(c);
                    }
                    Some(c) => unknown.push(ids::car(c)),
                    None => not_ids = true,
                }
            }
            if not_ids {
                bad.add("cars", "Each must be a car id, such as c1.");
            } else if !unknown.is_empty() {
                unknown.truncate(5);
                bad.add("cars", &format!("No such car: {}.", unknown.join(", ")));
            }
            Some(Some(set))
        }
        Some(_) => {
            bad.add("cars", "Must be null (every car, new ones included) or a list of car ids, such as [\"c1\"].");
            None
        }
    }
}

/// The new setting a PUT gives, every rule checked (`all`: the server's cars, for `cars`).
fn replaced(cur: &Stored, body: &JsonBody, all: &[CarId]) -> ApiResult<Stored> {
    let mut known: Vec<&str> = FIELDS.to_vec();
    known.extend(["version", "confirm_password", "code"]);
    body.only(&known)?;
    let mut bad = Fields::new();
    let enabled = req_bool(body, "enabled", &mut bad);
    let tls = req_bool(body, "tls", &mut bad);
    let publish_location = req_bool(body, "publish_location", &mut bad);
    let host = req_text(body, "host", &mut bad).trim().to_string();
    let namespace = req_text(body, "namespace", &mut bad).trim().to_string();
    let no_place_text = req_text(body, "no_place_text", &mut bad);
    let username = req_opt_text(body, "username", &mut bad);
    let pin = req_opt_text(body, "pin_sha256", &mut bad);
    let port = match req(body, "port", &mut bad) {
        Some(v) => match v.as_u64() {
            Some(n) => Some(n),
            None => {
                bad.add("port", "Must be a whole number.");
                None
            }
        },
        None => None,
    };
    // absent: kept; null or empty: removed
    let password: Option<Option<String>> = match body.get("password") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone()).filter(|s| !s.is_empty())),
        Some(_) => {
            bad.add("password", "Must be text or null.");
            None
        }
    };
    let (mut ha_enabled, mut ha_prefix, mut ha_url) = (false, String::new(), None);
    match req(body, "ha_discovery", &mut bad) {
        Some(Value::Object(h)) => {
            for k in h.keys() {
                if !["enabled", "prefix", "url"].contains(&k.as_str()) {
                    bad.add(&format!("ha_discovery.{k}"), "Unknown field.");
                }
            }
            match h.get("enabled") {
                Some(Value::Bool(b)) => ha_enabled = *b,
                _ => bad.add("ha_discovery.enabled", "Must be true or false."),
            }
            match h.get("prefix") {
                Some(Value::String(s)) => ha_prefix = s.trim().to_string(),
                _ => bad.add("ha_discovery.prefix", "Must be text."),
            }
            match h.get("url") {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) => ha_url = Some(s.trim().to_string()).filter(|s| !s.is_empty()),
                Some(_) => bad.add("ha_discovery.url", "Must be text or null."),
            }
        }
        Some(_) => bad.add("ha_discovery", "Must be { enabled, prefix, url }."),
        None => {}
    }
    let cars = cars_of_body(body, all, &mut bad);
    bad.bad_input()?;
    let mut rule = Fields::new();
    if enabled && host.is_empty() {
        rule.add("host", "Publishing is on, so the broker needs a host, such as broker.local.");
    } else if !host.is_empty() && !host_ok(&host) {
        rule.add("host", "A host name such as broker.local, or an IP address.");
    }
    let port = match port {
        Some(p @ 1..=65535) => u16::try_from(p).unwrap_or(8883),
        _ => {
            rule.add("port", "Must be between 1 and 65535.");
            8883
        }
    };
    if let Some(p) = &pin {
        let digits: String = p.chars().filter(|c| *c != ':').collect();
        if digits.len() != 64 || mqtt::security::normalize_fingerprint(p).is_none() {
            rule.add("pin_sha256", "The broker certificate's SHA-256: 64 hex digits, with or without colons.");
        } else if !tls {
            rule.add("pin_sha256", "A certificate pin needs TLS.");
        }
    }
    for (k, p) in [("namespace", &namespace), ("ha_discovery.prefix", &ha_prefix)] {
        if let Err(e) = mqtt::topics::check_prefix(p) {
            let why = if p.is_empty() {
                "Must not be empty.".to_string()
            } else {
                format!("No + or #, not starting with $, no empty level ({e}).")
            };
            rule.add(k, &why);
        }
    }
    // the same check the devices' link goes by: an address that saves is one Home Assistant gets
    if let Some(u) = &ha_url
        && mqtt::device_origin(u).is_none()
    {
        rule.add(
            "ha_discovery.url",
            "An https:// address of a host name or [IPv6] address, with a port from 1 to 65535 if any, without a user name, password or spaces, or null.",
        );
    }
    if no_place_text.chars().count() > MAX_NO_PLACE_TEXT || no_place_text.chars().any(char::is_control) {
        rule.add("no_place_text", &format!("At most {MAX_NO_PLACE_TEXT} characters, no control characters."));
    }
    if let Some(u) = &username
        && (u.chars().count() > 128 || u.chars().any(char::is_control))
    {
        rule.add("username", "1 to 128 characters without control characters, or null.");
    }
    let password = match password {
        Some(p) => p,
        None => {
            let kept = cur.settings.password.clone().filter(|p| !p.is_empty());
            // the saved password goes only to the broker it was typed for: a PUT that points it at another host,
            // port, TLS setting or certificate pin must send it again (else an admin session could carry the owner's
            // broker login, which no answer shows, to a broker of its own with the next test or publish)
            if kept.is_some() && !same_broker(&cur.settings, &host, port, tls, pin.as_deref()) {
                rule.add("password", "The broker changed: send its password again (or null for none).");
            }
            kept
        }
    };
    if let Some(p) = &password {
        if !tls {
            rule.add("tls", "A password is only ever sent over TLS. Turn TLS on, or remove the password.");
        } else if username.is_none() {
            rule.add("password", "A password needs a user name.");
        } else if p.len() > usize::from(u16::MAX) {
            rule.add("password", "Longer than MQTT allows (65,535 bytes).");
        }
    }
    rule.invalid()?;
    let mut settings = cur.settings.clone();
    settings.enabled = enabled;
    settings.broker = broker_url(&host, port, tls);
    settings.allow_unencrypted = !tls;
    settings.cert_sha256 = pin;
    settings.username = username;
    settings.password = password;
    settings.prefix = namespace;
    settings.publish_location = publish_location;
    settings.discovery = ha_enabled;
    settings.discovery_prefix = ha_prefix;
    if let Some(cars) = cars {
        settings.cars = cars;
    }
    // the crate's own check of the whole, so a saved setting always starts (only when there is a broker to check)
    if !host.is_empty()
        && let Err(e) = settings.check()
    {
        return Err(ApiError::invalid(field_of(&e), &e.to_string()));
    }
    Ok(Stored { settings, ha_url, no_place_text, version: cur.version })
}

/// The saved setting and the one a PUT makes of it, its version and every rule checked.
fn change_of(e: &Engine, body: &JsonBody) -> ApiResult<(Stored, Stored)> {
    let cur = load(e)?;
    if body.version()? != cur.version {
        return Err(ApiError::stale_version(cur.version));
    }
    // (the cars the publisher goes through: `cars` may name these alone)
    let all = engine::query::all_cars(e).map_err(super::now::failed)?;
    let new = replaced(&cur, body, &all)?;
    Ok((cur, new))
}

async fn replace(State(app): State<AppState>, v: Viewer, headers: HeaderMap, body: JsonBody) -> ApiResult<Json<Value>> {
    v.every_car(EVERY_CAR)?;
    let e = app.service::<Engine>()?;
    // the rules first (no password asked for a setting that can't be saved)
    let (e2, body2) = (e.clone(), body.clone());
    let more = app
        .blocking(move |_| {
            let (cur, new) = change_of(&e2, &body2)?;
            Ok(hands_on_more(&cur.settings, &new.settings))
        })
        .await?;
    if more {
        super::mqtt_broker::reconfirm(&app, &v, &body, &headers).await?;
    }
    let s = app
        .blocking(move |app| {
            let _one = CHANGES.lock().unwrap_or_else(|p| p.into_inner());
            // (the version again: the setting is still the one compared above)
            let (cur, mut new) = change_of(&e, &body)?;
            // values go out in the server's units
            let units = server::load(&e, &[])?.units;
            new.settings.units = mqtt_units(units);
            new.version = cur.version + 1;
            save(&e, &new)?;
            if let Ok(p) = app.service::<Publisher>() {
                p.restart.notify_one();
            }
            Ok(new)
        })
        .await?;
    let (host, port, _) = broker_parts(&s.settings);
    let what = if s.settings.enabled { "on" } else { "off" };
    let broker = if host.is_empty() { "none".to_string() } else { format!("{host}:{port}") };
    let cars = match &s.settings.cars {
        None => String::new(),
        Some(c) if c.len() == 1 => ", 1 chosen car".to_string(),
        Some(c) => format!(", {} chosen cars", c.len()),
    };
    let summary = format!("Changed the MQTT settings (publishing {what}, broker {broker}{cars}).");
    v.audit(&app, "mqtt-changed", Some(&target("settings", None, "mqtt")), &summary).await?;
    Ok(Json(view(&s)))
}

// ---- status

/// `GET /settings/mqtt/status` (anyone signed in). The publisher's counters and its last error move as any car's
/// values go out: for an account that sees every car only (null for another, as the network's MQTT `last_used_ms`).
/// Where the broker is (`broker`, `tls`) is for those who may read the MQTT settings: an admin who sees every car.
async fn status(State(app): State<AppState>, v: Viewer) -> ApiResult<Json<Value>> {
    let e = app.service::<Engine>()?;
    let s = app.blocking(move |_| load(&e)).await?;
    let (host, port, tls) = broker_parts(&s.settings);
    let p = app.service::<Publisher>().ok();
    if let Some(p) = &p {
        p.observe(app.now());
    }
    let stats = p.as_ref().and_then(|p| p.running()).map(|m| m.stats());
    let log = p.as_ref().map(|p| p.log().clone()).unwrap_or_default();
    let mut out = json!({
        "enabled": s.settings.enabled,
        "connected": stats.as_ref().is_some_and(|x| x.connected),
        "delivered": stats.as_ref().map_or(0, |x| x.delivered),
        "waiting": stats.as_ref().map_or(0, |x| x.states_waiting + x.events_waiting),
        "dropped": stats.as_ref().map_or(0, |x| x.states_dropped + x.events_dropped),
        "rediscoveries": stats.as_ref().map_or(0, |x| x.rediscoveries),
        "last_rediscover_ms": stats.as_ref().and_then(|x| x.last_rediscover_ms),
        "last_error": log.last_error,
        "last_error_message": log.last_error_message,
        "last_error_ms": log.last_error_ms,
        "broker": (!host.is_empty()).then(|| if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }),
        "tls": tls,
    });
    if !v.sees_every_car() {
        for k in [
            "delivered",
            "waiting",
            "dropped",
            "rediscoveries",
            "last_rediscover_ms",
            "last_error",
            "last_error_message",
            "last_error_ms",
        ] {
            out[k] = Value::Null;
        }
    }
    if !(v.is_admin() && v.sees_every_car()) {
        for k in ["broker", "tls"] {
            out[k] = Value::Null;
        }
    }
    Ok(Json(out))
}

// ---- preview

/// The first car of the account in the server's order (then by id).
fn first_car(app: &AppState, e: &Engine, v: &Viewer) -> ApiResult<Option<CarId>> {
    let mut cars: Vec<CarId> =
        engine::query::all_cars(e).map_err(super::now::failed)?.into_iter().filter(|c| v.sees(*c)).collect();
    let order = app.defaults().car_order;
    let rank = |c: &CarId| order.iter().position(|o| *o == ids::car(*c)).unwrap_or(usize::MAX);
    cars.sort_by_key(|c| (rank(c), *c));
    Ok(cars.first().copied())
}

/// The place a car is published at: its saved place's name, else the setting's text.
fn place_name(e: &Engine, now: &model::Now, no_place: &str) -> Option<String> {
    let at = match (now.sample.lat, now.sample.lon) {
        (Some(la), Some(lo)) => e.places().place_at(la, lo).map(|p| p.name.clone()),
        _ => None,
    };
    at.or_else(|| (!no_place.is_empty()).then(|| no_place.to_string()))
}

/// The car's newest values as MQTT publishes them: with Sentry Mate's range estimate and the Data health verdict.
fn car_now(e: &Engine, car: CarId) -> ApiResult<Option<model::Now>> {
    match engine::query::now::published_now(e, car) {
        Err(engine::query::QueryError::NoSuchCar) => Ok(None),
        r => r.map_err(db_err("reading a car")),
    }
}

/// [`car_now`] as the publisher reads it, one car after the other: its reads of the car's store never wait long for
/// work that holds it ([`engine::query::now::published_now_live`]). Also whether a read gave what it gave before, or
/// nothing: the car is published again a moment later ([`AGAIN`]).
fn car_now_live(e: &Engine, car: CarId) -> ApiResult<(Option<model::Now>, HeldReads)> {
    match engine::query::now::published_now_live(e, car) {
        Err(engine::query::QueryError::NoSuchCar) => Ok((None, HeldReads::default())),
        r => r.map_err(db_err("reading a car")),
    }
}

fn car_info(e: &Engine, car: CarId) -> ApiResult<Option<mqtt::CarInfo>> {
    Ok(e.db().car(car).map_err(db_err("reading a car"))?.map(|c| mqtt::CarInfo::of(&c)))
}

fn units_json(u: mqtt::Units) -> Value {
    json!({
        "distance": u.distance_unit(),
        "temperature": if u.temperature == mqtt::TemperatureUnit::F { "f" } else { "c" },
        "pressure": u.pressure_unit(),
    })
}

fn messages_json(msgs: &[mqtt::Message]) -> Vec<Value> {
    msgs.iter().map(|m| json!({ "topic": m.topic, "payload": m.payload, "retained": m.retain })).collect()
}

async fn preview(State(app): State<AppState>, v: Viewer, p: Params) -> ApiResult<Json<Value>> {
    let e = app.service::<Engine>()?;
    // `car=` was checked by the guard (an unknown or hidden car is `404 no_such_car`)
    let named = match p.get("car") {
        Some(s) => Some(ids::parse_car(s).ok_or_else(ApiError::no_such_car)?),
        None => None,
    };
    let value = app
        .blocking(move |app| {
            let s = load(&e)?;
            let mut settings = s.settings.clone();
            settings.units = mqtt_units(app.defaults().units);
            let units = units_json(settings.units);
            let car = match named {
                Some(c) => Some(c),
                None => first_car(app, &e, &v)?,
            };
            let Some(car) = car else {
                return Ok(json!({ "car": null, "name": null, "units": units, "device": null, "messages": [], "ha_entities": [], "inputs": [], "sources": {} }));
            };
            let info = car_info(&e, car)?.ok_or_else(ApiError::no_such_car)?;
            // the link is Home Assistant's address from the MQTT settings: only for an account that may read them
            let link = if v.sees_every_car() && v.is_admin() { s.ha_url.as_deref() } else { None };
            let layout = mqtt::Layout::new(&settings)
                .map_err(|err| ApiError::server(format!("the MQTT layout: {err}")))?
                .with_device_url(link);
            let mut msgs = vec![mqtt::Message { topic: layout.topics.status(), payload: "online".into(), retain: true, car: None }];
            // where each value no CAN message carries came from
            let mut sources = Map::new();
            if let Some(now) = car_now(&e, car)? {
                let place = place_name(&e, &now, &s.no_place_text);
                // (the stored Now names its own car; topics are this car's)
                let now = model::Now { car, ..now };
                msgs.extend(mqtt::render::now_messages(&layout, &now, place.as_deref()));
                for f in mqtt::render::Field::ALL {
                    if let Some((origin, at_ms, stale)) = mqtt::render::field_source(f, &now) {
                        let r = engine::query::SourceRef::from(origin);
                        let mut source = json!({ "kind": r.kind, "label": r.label, "at_ms": at_ms, "stale": stale });
                        // an imported update row's version: which import
                        if let Some(site) = r.site {
                            source["site"] = site.into();
                        }
                        sources.insert(f.key().into(), source);
                    }
                }
            }
            // the live inputs the car has data from (an older car that names none: SMO, when it has CAN keys)
            let inputs: Vec<Value> = e
                .db()
                .car(car)
                .map_err(db_err("reading a car"))?
                .map(|c| {
                    let mut i = c.inputs;
                    if i.is_empty() && !c.vehicle_keys.is_empty() {
                        i.insert(model::Input::Smo);
                    }
                    i.iter()
                        .map(|i| {
                            let r = engine::query::SourceRef::from(model::Origin::from(i));
                            json!({ "kind": r.kind, "label": r.label })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut entities = Vec::new();
            let mut device = Value::Null;
            if settings.discovery {
                for m in mqtt::discovery::configs(&layout, car, &info) {
                    let Ok(Value::Object(c)) = serde_json::from_str::<Value>(&m.payload) else { continue };
                    if device.is_null() {
                        device = c.get("device").cloned().unwrap_or(Value::Null);
                    }
                    let mut ent = Map::new();
                    ent.insert("id".into(), c.get("unique_id").cloned().unwrap_or(Value::Null));
                    ent.insert("name".into(), c.get("name").cloned().unwrap_or(Value::Null));
                    ent.insert("unit".into(), c.get("unit_of_measurement").cloned().unwrap_or(Value::Null));
                    ent.insert("device_class".into(), c.get("device_class").cloned().unwrap_or(Value::Null));
                    let state = c.get("state_topic").or_else(|| c.get("json_attributes_topic")).cloned();
                    ent.insert("state_topic".into(), state.unwrap_or(Value::Null));
                    ent.insert("config_topic".into(), m.topic.clone().into());
                    // the entity id Home Assistant is asked for: the page's dashboard cards and automation use it
                    ent.insert("entity_id".into(), c.get("default_entity_id").cloned().unwrap_or(Value::Null));
                    if let Some(t) = c.get("event_types") {
                        ent.insert("event_types".into(), t.clone());
                    }
                    entities.push(Value::Object(ent));
                }
            }
            if device.is_null() {
                device = json!({ "name": info.name, "model": info.model, "identifiers": [layout.topics.node_id(car)] });
            }
            Ok(json!({
                "car": ids::car(car),
                "name": info.name,
                "units": units,
                "device": device,
                "messages": messages_json(&msgs),
                "ha_entities": entities,
                "inputs": inputs,
                "sources": sources,
            }))
        })
        .await?;
    Ok(Json(value))
}

// ---- test

async fn test(State(app): State<AppState>, v: Viewer, body: JsonBody) -> ApiResult<Json<Value>> {
    v.every_car(EVERY_CAR)?;
    if !body.0.is_empty() {
        let mut f = Fields::new();
        for k in body.0.keys() {
            f.add(k, "Unknown field (the test uses the saved settings).");
        }
        f.bad_input()?;
    }
    let e = app.service::<Engine>()?;
    let s = app.blocking(move |_| load(&e)).await?;
    let at_ms = app.now();
    let r = mqtt::probe::probe(&s.settings).await;
    if let (Some(code), Ok(p)) = (r.error, app.service::<Publisher>()) {
        p.error(code, r.message.clone(), at_ms);
    }
    let summary = match r.error {
        None => "Tested the MQTT broker: connected and published one test message.".to_string(),
        Some(code) => format!("Tested the MQTT broker: {code}."),
    };
    v.audit(&app, "mqtt-tested", Some(&target("settings", None, "mqtt")), &summary).await?;
    Ok(Json(json!({
        "ok": r.ok,
        "error": r.error,
        "message": r.message,
        "latency_ms": r.latency_ms,
        "topic": r.topic,
        "tls": r.tls,
        "at_ms": at_ms,
    })))
}

// ---- rediscover

/// `POST /settings/mqtt/rediscover` (an admin who sees every car, no body): the running publisher sends every car's
/// Home Assistant configs and values again in full on its connection, as at start (the loop in [`spawn`] hands the
/// cars over again). `{ ok: true, at_ms }`; `409 mqtt_off` while nothing publishes (MQTT off, or settings it could
/// not start with); `429 throttled` within [`mqtt::REDISCOVER_GAP`] of the last one (nothing sent, nothing recorded).
async fn rediscover(State(app): State<AppState>, v: Viewer, body: JsonBody) -> ApiResult<Json<Value>> {
    v.every_car(EVERY_CAR)?;
    if !body.0.is_empty() {
        let mut f = Fields::new();
        for k in body.0.keys() {
            f.add(k, "Unknown field (this takes no body).");
        }
        f.bad_input()?;
    }
    let Some(m) = app.service::<Publisher>().ok().and_then(|p| p.running()) else {
        return Err(ApiError::conflict("mqtt_off", "MQTT publishing is off: turn it on first."));
    };
    let taken = m.rediscover();
    drop(m);
    if let Err(wait) = taken {
        // one round of every car at a time: a second would start the one under way over
        let s = (wait.as_secs_f64().ceil() as u64).max(1);
        return Err(ApiError::new(
            429,
            "throttled",
            format!("Every car is being sent again already: try again in {s} s."),
        )
        .header(http::header::RETRY_AFTER, &s.to_string()));
    }
    let at_ms = app.now();
    let summary = "Sent every car to the MQTT broker again (Home Assistant discovery and values).";
    v.audit(&app, "mqtt-rediscovered", Some(&target("settings", None, "mqtt")), summary).await?;
    Ok(Json(json!({ "ok": true, "at_ms": at_ms })))
}

/// Waits for the running publisher's [`mqtt::Mqtt::rediscover_wanted`]; never, while none runs.
async fn rediscover_wanted(m: Option<&Arc<mqtt::Mqtt>>) {
    match m {
        Some(m) => m.rediscover_wanted().notified().await,
        None => std::future::pending().await,
    }
}

// ---- network

/// The headers a proxy in front of the server adds.
const PROXY_HEADERS: [&str; 8] = [
    "forwarded",
    "via",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-forwarded-port",
    "x-real-ip",
    "cf-connecting-ip",
];

/// How this request arrived: the host (and port) it asked for, whether a proxy says it passed it on, and whether it
/// came over HTTP/2 (as a browser's does straight to this server; a silent proxy's does not). A page compares the host
/// with its own address: the same and no proxy, and the address it was opened at reaches this server itself, so another
/// device can be given it (`ui/shared/reach.js`).
fn reached(uri: &http::Uri, version: http::Version, headers: &http::HeaderMap) -> Value {
    // (HTTP/2 has it in the request's address, HTTP/1.1 in the Host header)
    let host = uri
        .authority()
        .map(|a| a.as_str().to_string())
        .or_else(|| headers.get(http::header::HOST)?.to_str().ok().map(str::to_string));
    json!({ "host": host, "proxied": PROXY_HEADERS.iter().any(|h| headers.contains_key(*h)),
        "http2": version == http::Version::HTTP_2 })
}

async fn network(
    State(app): State<AppState>,
    v: Viewer,
    uri: http::Uri,
    version: http::Version,
    headers: http::HeaderMap,
) -> ApiResult<Json<Value>> {
    // the Tesla, TeslaFi, local TeslaMate and Wall Connector rows say which accounts and connectors there are and
    // when they were last used (the cars' activity), and the MQTT publisher's last use when a car's values went
    // out: for an account that sees every car only
    let every = v.sees_every_car();
    let e = app.service::<Engine>()?;
    let (ss, m, names, sha256, own, broker) = app
        .blocking(move |app| {
            let (names, sha256) = match super::certificate::running(app) {
                Some((n, s)) => (n, Some(s)),
                None => (Vec::new(), None),
            };
            let own = super::certificate::own(app);
            let broker = super::mqtt_broker::load(&e)?;
            Ok((server::load(&e, &names)?, load(&e)?, names, sha256, own, broker))
        })
        .await?;
    let upload_address = super::certificate::upload_address(&app, &names);
    let p = app.service::<Publisher>().ok();
    if let Some(p) = &p {
        p.observe(app.now());
    }
    let mqtt_used = p.as_ref().and_then(|p| p.log().last_used_ms);
    let (mqtt_host, _, _) = broker_parts(&m.settings);
    let geo_host = ss.geocode.url.as_deref().and_then(server::host_of);
    let tiles_online = ss.tiles.mode == "online";
    let tile_hosts = ss.tiles.hosts();
    let tile_host = tile_hosts.first().cloned();
    let mut inbound = Vec::new();
    if let Ok(n) = app.service::<Network>() {
        inbound.push(json!({ "purpose": "web", "port": n.web_port, "tls": true }));
        inbound.push(json!({ "purpose": "upload", "port": n.upload_port, "tls": true }));
    }
    // the built-in MQTT broker, on the web port, once it was turned on
    if let Some(row) = super::mqtt_broker::network_row(&app, broker.as_ref()) {
        inbound.push(row);
    }
    let tesla = super::tesla::network_rows(&app);
    let teslafi = super::teslafi::network_rows(&app);
    let mut outbound = vec![
        // no address lookup runs online in this server yet: listed, never used
        json!({ "purpose": "geocoding", "host": geo_host, "enabled": ss.geocode.mode == "online" && geo_host.is_some(), "last_used_ms": null }),
        // the viewers' browsers load the tiles, not the server
        // (every host of the chosen preset and the styles viewers may switch to, in `hosts`)
        json!({
            "purpose": "tiles", "host": if tiles_online { tile_host } else { None },
            "hosts": if tiles_online { tile_hosts } else { Vec::new() },
            "preset": ss.tiles.chosen_id(), "enabled": tiles_online, "last_used_ms": null,
        }),
        // the offline town list, fetched by the server itself while it is missing (`geonames`)
        super::geonames::network_row(&app),
        json!({ "purpose": "mqtt", "host": (!mqtt_host.is_empty()).then_some(mqtt_host), "enabled": m.settings.enabled, "last_used_ms": if every { mqtt_used } else { None } }),
        super::release::network_row(&app),
    ];
    if every {
        outbound.extend(tesla);
        outbound.extend(teslafi);
        outbound.extend(super::teslamate_local::network_rows(&app));
        outbound.extend(super::wall_connector::network_rows(&app));
    }
    Ok(Json(json!({
        "outbound": outbound,
        "inbound": inbound,
        "certificate": { "names": names, "sha256": sha256, "own": own },
        "upload_address": upload_address,
        "reached": reached(&uri, version, &headers),
    })))
}

// ---- publishing

/// What a car's last published Now had from the car's store (its history), not from its newest values: published
/// again as it was while long work holds the store and its reads give nothing ([`from_store_kept`]).
#[derive(Debug, Clone, Default, PartialEq)]
struct FromStore {
    range_estimated_km: Option<f64>,
    since_ms: Option<u64>,
    /// The state published with it ([`mqtt::render::car_state`]): since when is carried on only while the car is in
    /// that state still (a car that parked since was not parked since its drive began).
    state: &'static str,
    /// The software version published with it: a car whose version only an update row names would otherwise have it
    /// cleared while the newest update's read gives nothing.
    software: Option<model::SoftwareNow>,
}

/// The car's Now to publish, `reads` saying which of what its history gives a read of its store could not give (long
/// work held it, nothing kept of the read): that is what was last published (`last`), never cleared on the broker for
/// the hold (Home Assistant would show it unknown until the store answers again). A figure that is none for a reason
/// of its own (no energy figure, too few drives for an estimate) goes out as none, store held or not. Returns what
/// this Now has from the store, to publish again so.
fn from_store_kept(now: &mut model::Now, reads: HeldReads, last: Option<&FromStore>) -> FromStore {
    if let Some(last) = last {
        if reads.range_unread {
            now.range_estimated_km = now.range_estimated_km.or(last.range_estimated_km);
        }
        if reads.since_unread && last.state == mqtt::render::car_state(now) {
            now.since_ms = now.since_ms.or(last.since_ms);
        }
        if reads.version_unread && now.software.is_none() {
            now.software.clone_from(&last.software);
        }
    }
    FromStore {
        range_estimated_km: now.range_estimated_km,
        since_ms: now.since_ms,
        state: mqtt::render::car_state(now),
        software: now.software.clone(),
    }
}

/// How a car's publish went ([`publish_car`]).
struct Published {
    /// The store was held: the car is to be published again a moment later.
    again: bool,
    /// What was published from the store.
    from_store: FromStore,
    /// When the next of the values published turns stale ([`mqtt::render::next_stale_ms`]).
    stale_ms: Option<u64>,
    /// Whether someone is in the car, when it says so.
    present: Option<bool>,
}

/// Reading a car, or the list of them, failed: to be tried again, unlike a car with nothing to publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReadFailed;

/// Whether this Now has someone in the car whom the car last said was not there (`was`; a car that never said either
/// way since publishing began gives no event), and says so recently enough to be news at `now_ms`.
fn someone_came(was: Option<bool>, now: &model::Now, now_ms: u64) -> bool {
    let recent = now.at_ms >= now_ms.saturating_sub(RECENT_MS);
    was == Some(false) && now.sample.extra.user_present == Some(true) && recent
}

/// The event of someone getting into the car.
fn user_present_event(e: &Engine, car: CarId, now: &model::Now) -> mqtt::Event {
    let position = match (now.sample.lat, now.sample.lon) {
        (Some(lat), Some(lon)) => Some(model::Position { t_ms: now.at_ms, lat, lon, ..model::Position::default() }),
        _ => None,
    };
    mqtt::Event::UserPresent {
        car,
        at_ms: now.at_ms,
        // (a saved place or none, as in the other events)
        place: place_name(e, now, ""),
        position: position.map(Box::new),
    }
}

/// Publishes one car's newest values (read off the async threads, never waiting long for its store:
/// [`car_now_live`]; what the store held could not give as `last` had it, [`from_store_kept`]), and that someone got
/// into it when `was_present` says nobody was there. `Ok(None)`: nothing to publish (no such car, or nothing of it
/// yet).
async fn publish_car(
    e: &Engine,
    m: &Arc<mqtt::Mqtt>,
    car: CarId,
    no_place: &Arc<str>,
    last: Option<FromStore>,
    was_present: Option<bool>,
) -> Result<Option<Published>, ReadFailed> {
    let (e, m, no_place) = (e.clone(), m.clone(), no_place.clone());
    let r = tokio::task::spawn_blocking(move || -> ApiResult<Option<Published>> {
        // (before the read, which judges on the same clock what is stale: a value that turns stale between the two
        // only has the car published once more)
        let at_ms = engine::now_ms();
        let (now, reads) = car_now_live(&e, car)?;
        let again = reads.kept;
        let (Some(mut now), Some(info)) = (now, car_info(&e, car)?) else { return Ok(None) };
        let from_store = from_store_kept(&mut now, reads, last.as_ref());
        let stale_ms = mqtt::render::next_stale_ms(&now, at_ms);
        let place = place_name(&e, &now, &no_place);
        let present = now.sample.extra.user_present;
        let came = someone_came(was_present, &now, at_ms).then(|| user_present_event(&e, car, &now));
        m.publish_now(&info, &model::Now { car, ..now }, place.as_deref());
        if let Some(event) = came {
            m.publish_event(event);
        }
        Ok(Some(Published { again, from_store, stale_ms, present }))
    })
    .await;
    match r {
        Ok(Ok(r)) => Ok(r),
        Ok(Err(err)) => {
            tracing::debug!("MQTT: car {car} not published, tried again: {}", err.message);
            Err(ReadFailed)
        }
        Err(_) => Err(ReadFailed),
    }
}

/// The cars to publish and when (each car once however many of its Nows came meanwhile, so one whose publishing
/// waits never has its Nows pile up behind it), and what each one's last publish had from its store.
#[derive(Default)]
struct Due {
    at: std::collections::BTreeMap<CarId, tokio::time::Instant>,
    /// When a value of the car's last publish turns stale (ms since 1970): the car is published again then, so the
    /// value is cleared also when its input stopped answering and no Now comes. Apart from `at`, where the sooner of
    /// two times stands: a newer reading moves this one later.
    stale_ms: std::collections::BTreeMap<CarId, u64>,
    from_store: std::collections::HashMap<CarId, FromStore>,
    /// When every car is to be published, the list of them not having been readable.
    all: Option<tokio::time::Instant>,
    /// Whether someone was in each car, as it last said.
    present: std::collections::HashMap<CarId, bool>,
}

impl Due {
    /// `car` published at `at`, or sooner as it was due already.
    fn add(&mut self, car: CarId, at: tokio::time::Instant) {
        let t = self.at.entry(car).or_insert(at);
        *t = (*t).min(at);
    }

    /// `car` was published: what is kept of it for the next time.
    fn published(&mut self, car: CarId, p: Published) {
        self.from_store.insert(car, p.from_store);
        // (one that does not say now keeps what it said: asleep, it says nothing until someone opens it)
        if let Some(present) = p.present {
            self.present.insert(car, present);
        }
        match p.stale_ms {
            Some(t) => self.stale_ms.insert(car, t),
            None => self.stale_ms.remove(&car),
        };
        if p.again {
            self.add(car, tokio::time::Instant::now() + AGAIN);
        }
    }

    /// How publishing `car` went: published, nothing to publish, or its read failed (then it is tried again, also
    /// when nothing of it was ever published: its first publish may be the one that failed).
    fn tried(&mut self, car: CarId, r: Result<Option<Published>, ReadFailed>) {
        match r {
            Ok(Some(p)) => self.published(car, p),
            Ok(None) if !self.from_store.contains_key(&car) => {}
            Ok(None) | Err(ReadFailed) => self.add(car, tokio::time::Instant::now() + READ_FAILED_AGAIN),
        }
    }

    /// Whether every car is to be published by now, the list of them not having been readable before; taken off.
    fn take_all(&mut self) -> bool {
        self.all.take_if(|at| *at <= tokio::time::Instant::now()).is_some()
    }

    fn is_empty(&self) -> bool {
        self.at.is_empty() && self.stale_ms.is_empty() && self.all.is_none()
    }

    /// When the next car is due, it being `now_ms` (an hour off at most; the publisher asks again at every event and
    /// every [`TICK`], so a clock set right is followed).
    fn next(&self, now_ms: u64) -> tokio::time::Instant {
        const FAR_MS: u64 = 3_600_000;
        let wait_ms = self.stale_ms.values().min().map_or(FAR_MS, |t| t.saturating_sub(now_ms).min(FAR_MS));
        let stale = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        self.at.values().chain(self.all.as_ref()).min().map_or(stale, |at| stale.min(*at))
    }

    /// The cars due by now (`now_ms`), taken off.
    fn take_due(&mut self, now_ms: u64) -> std::collections::BTreeSet<CarId> {
        let now = tokio::time::Instant::now();
        let mut due: std::collections::BTreeSet<CarId> =
            self.at.iter().filter(|(_, t)| **t <= now).map(|(c, _)| *c).collect();
        due.extend(self.stale_ms.iter().filter(|(_, t)| **t <= now_ms).map(|(c, _)| *c));
        self.at.retain(|c, _| !due.contains(c));
        self.stale_ms.retain(|_, t| *t > now_ms);
        due
    }

    /// A car gone: nothing of it kept.
    fn forget(&mut self, car: CarId) {
        self.at.remove(&car);
        self.stale_ms.remove(&car);
        self.from_store.remove(&car);
        self.present.remove(&car);
    }
}

/// Publishes `car`, again a moment later should its store have been held or its read have failed, and once a value of
/// it turns stale.
async fn publish_car_due(e: &Engine, m: &Arc<mqtt::Mqtt>, car: CarId, no_place: &Arc<str>, due: &mut Due) {
    let last = due.from_store.get(&car).cloned();
    let was_present = due.present.get(&car).copied();
    let r = publish_car(e, m, car, no_place, last, was_present).await;
    due.tried(car, r);
}

/// Publishes every car; when the list of them can't be read, all of them a while later.
async fn publish_all(e: &Engine, m: &Arc<mqtt::Mqtt>, no_place: &Arc<str>, due: &mut Due) {
    let Some(cars) = cars_of(e).await else {
        tracing::warn!("MQTT: the list of cars can't be read; the cars are published once it can");
        due.all = Some(tokio::time::Instant::now() + READ_FAILED_AGAIN);
        return;
    };
    due.all = None;
    for car in cars {
        publish_car_due(e, m, car, no_place, due).await;
    }
}

/// The events of drives, charges and new software already sent, per car (the newest [`SENT_PER_CAR`] keys of each).
#[derive(Default)]
struct SentEvents(std::collections::HashMap<CarId, std::collections::VecDeque<String>>);

impl SentEvents {
    fn has(&self, car: CarId, key: &str) -> bool {
        self.0.get(&car).is_some_and(|k| k.iter().any(|x| x == key))
    }

    fn add(&mut self, car: CarId, key: String) {
        let keys = self.0.entry(car).or_default();
        if keys.len() >= SENT_PER_CAR {
            keys.pop_front();
        }
        keys.push_back(key);
    }

    /// Whether `r` was sent, under any of its keys.
    fn has_any(&self, car: CarId, r: &Recent) -> bool {
        r.keys.iter().any(|k| self.has(car, k))
    }

    /// `r` was sent, or is not to be: each of its keys not kept yet.
    fn add_all(&mut self, car: CarId, keys: Vec<String>) {
        for key in keys {
            if !self.has(car, &key) {
                self.add(car, key);
            }
        }
    }
}

/// An event of a car, with every key that tells it apart from the others (sent under one of them, it is sent).
struct Recent {
    keys: Vec<String>,
    at_ms: u64,
    event: mqtt::Event,
}

/// A car's events of the last [`RECENT_MS`].
struct RecentEvents {
    /// Oldest first.
    events: Vec<Recent>,
    /// Whether that is all of them: false when those of new software could not be read, which hold up no other.
    whole: bool,
}

/// A car's new software since `from_ms`, as the events list has it. One version is one event, also when the update
/// that names it is another row later (an import that says the same install gives it a new id).
fn software_events(e: &Engine, car: CarId, from_ms: u64) -> engine::query::QResult<Vec<Recent>> {
    use engine::query::{Paging, Period, software};
    // (the settings only shape the topic and the payload, which the publisher makes itself)
    let shaped = mqtt::Settings::default();
    let period = Period::new(Some(from_ms), None);
    let listed = software::events(e, car, &["software_changed"], &period, &Paging::first(50), &shaped)?;
    let mut out: Vec<Recent> = listed
        .body
        .items
        .into_iter()
        .map(|row| {
            let text = |key: &str| row.payload[key].as_str().map(str::to_string);
            let version = text("version");
            let mut keys = vec![row.id.clone()];
            keys.extend(version.as_ref().map(|v| format!("software_changed:v:{v}")));
            let update = text("update").unwrap_or_default();
            let source = text("version_source");
            let event = mqtt::Event::SoftwareChanged { car, update, at_ms: row.at_ms, version, source };
            Recent { keys, at_ms: row.at_ms, event }
        })
        .collect();
    // (the updates offered, and those gone without installing, in the same list)
    for (id, at_ms, event) in engine::query::offers::events(e, car, from_ms, u64::MAX)? {
        out.push(Recent { keys: vec![format!("{}:{id}", event.event_type())], at_ms, event });
    }
    Ok(out)
}

/// A car's drive, charge and software events of the last [`RECENT_MS`] (read off the async threads). `None`: those of
/// its drives and charges could not be read.
async fn recent_events(e: &Engine, car: CarId, now_ms: u64) -> Option<RecentEvents> {
    let e = e.clone();
    let from = now_ms.saturating_sub(RECENT_MS);
    let r = tokio::task::spawn_blocking(move || {
        use engine::query::published::{MAX_EVENTS, drive_charge_events};
        let mut events: Vec<Recent> = drive_charge_events(&e, car, from, u64::MAX, MAX_EVENTS)?
            .into_iter()
            .map(|p| Recent { keys: vec![p.key], at_ms: p.at_ms, event: p.event })
            .collect();
        let whole = match software_events(&e, car, from) {
            Ok(more) => {
                events.extend(more);
                true
            }
            Err(err) => {
                tracing::debug!("MQTT: the software events of car {car} not read: {err}");
                false
            }
        };
        // (stable: drives and charges keep their order among themselves)
        events.sort_by_key(|r| r.at_ms);
        Ok::<_, engine::query::QueryError>(RecentEvents { events, whole })
    })
    .await;
    match r {
        Ok(Ok(v)) => Some(v),
        Ok(Err(err)) => {
            tracing::debug!("MQTT: the events of car {car} not read: {err}");
            None
        }
        Err(_) => None,
    }
}

/// Notes the car's events before `before_ms` as sent without sending them (those of the last [`RECENT_MS`]). Whether
/// that is all of them: not while they can't be read, nor while a rebuild in place or a repair of the car goes on,
/// which still puts drives back ([`publish_events`] leaves the old ones out meanwhile).
async fn note_events(e: &Engine, car: CarId, sent: &mut SentEvents, now_ms: u64, before_ms: u64) -> bool {
    if !settled(e, car, now_ms).await {
        return false;
    }
    let Some(recent) = recent_events(e, car, now_ms).await else { return false };
    for r in recent.events {
        if r.at_ms < before_ms {
            sent.add_all(car, r.keys);
        }
    }
    // (looked at again: one may have begun since, the events read being what it left there)
    recent.whole && settled(e, car, now_ms).await
}

/// Whether the car's recent drives and charges are all there: no repair of its drives table is under way, nor a
/// rebuild in place of that time, under way or to come, one a restart cut off too (one that can't be told is).
async fn settled(e: &Engine, car: CarId, now_ms: u64) -> bool {
    let e = e.clone();
    let since_ms = now_ms.saturating_sub(RECENT_MS);
    tokio::task::spawn_blocking(move || e.history_settled(car, since_ms).unwrap_or(false)).await.unwrap_or(false)
}

/// The cars whose events from before publishing began (the server started, or MQTT was turned on) are not all noted as
/// sent yet: sent before, or no news any more, they must not go out once they can be read.
#[derive(Default)]
struct Unnoted {
    /// When publishing began.
    since_ms: u64,
    /// `None`: the list of cars could not be read, so it may be any car.
    cars: Option<std::collections::BTreeSet<CarId>>,
}

impl Unnoted {
    /// No event of `car` before this goes out (0: every one not sent yet does).
    fn before(&self, car: CarId) -> u64 {
        if self.cars.as_ref().is_none_or(|c| c.contains(&car)) { self.since_ms } else { 0 }
    }

    /// Notes the events before `before_ms` of the cars left, and lets go of each car that is done.
    async fn note(&mut self, e: &Engine, sent: &mut SentEvents, now_ms: u64, before_ms: u64) {
        let cars = match self.cars.take() {
            Some(cars) => cars,
            None => match cars_of(e).await {
                Some(cars) => cars.into_iter().collect(),
                None => return,
            },
        };
        let mut left = std::collections::BTreeSet::new();
        for car in cars {
            if !note_events(e, car, sent, now_ms, before_ms).await {
                left.insert(car);
            }
        }
        self.cars = Some(left);
    }
}

/// Publishes the events not sent yet of the cars in `dirty`, but for the old ones of a car in `unnoted`; a car whose
/// events could not be read stays in it.
async fn publish_events(
    e: &Engine,
    m: &mqtt::Mqtt,
    dirty: &mut std::collections::BTreeSet<CarId>,
    sent: &mut SentEvents,
    unnoted: &Unnoted,
    now_ms: u64,
) {
    for car in std::mem::take(dirty) {
        let Some(recent) = recent_events(e, car, now_ms).await else {
            dirty.insert(car);
            continue;
        };
        if !recent.whole {
            dirty.insert(car);
        }
        let before_ms = unnoted.before(car);
        for r in recent.events {
            if r.at_ms >= before_ms && !sent.has_any(car, &r) {
                m.publish_event(r.event);
                sent.add_all(car, r.keys);
            }
        }
    }
}

/// Every car; `None`: the list could not be read.
async fn cars_of(e: &Engine) -> Option<Vec<CarId>> {
    let e = e.clone();
    tokio::task::spawn_blocking(move || engine::query::all_cars(&e).ok()).await.ok().flatten()
}

/// Whether a saved change from `old` to `new` may leave anything on the broker to clear (else the cars are not even
/// read): a change of the layout, or a list of cars that may have dropped one. Every car publishing now drops none.
fn may_leave_any(old: &mqtt::Settings, new: &mqtt::Settings) -> bool {
    mqtt::cleanup::leftovers(old, new).is_some() || new.cars.is_some()
}

/// The settings the last publisher ran with, for clearing what a later save leaves. Kept while publishing is off or
/// could not start, so what a save in between took out (a car dropped from the set, an old prefix) is cleared once it
/// publishes again. Only in memory: a restart of the server in between forgets it.
#[derive(Default)]
struct LastPublished(Option<mqtt::Settings>);

impl LastPublished {
    /// What to compare the next settings with, before they start (none: nothing published yet on this run).
    fn before(&self) -> Option<&mqtt::Settings> {
        self.0.as_ref()
    }

    /// A publisher started with `settings`.
    fn ran(&mut self, settings: &mqtt::Settings) {
        self.0 = Some(settings.clone());
    }
}

/// How long after a clean-up failed it is tried again, while publishing.
const OWED_RETRY: Duration = Duration::from_secs(5 * 60);

/// At most this many failed clean-ups are kept to try again (the oldest goes first).
const MAX_OWED: usize = 8;

/// Clean-ups that failed (the broker away or too slow at the time): the settings published before each, so what they
/// left (a car taken out of the set, an old prefix) is cleared against the settings in use then, at every later start
/// and every [`OWED_RETRY`] while publishing, until it goes through. Compared with the settings in use, a car ticked
/// again meanwhile is not cleared, and nothing is on another broker. Only in memory, as [`LastPublished`].
#[derive(Default)]
struct Owed {
    from: Vec<mqtt::Settings>,
    next: Option<std::time::Instant>,
}

impl Owed {
    /// A clean-up from `old` failed.
    fn add(&mut self, old: mqtt::Settings, now: std::time::Instant) {
        if !self.from.contains(&old) {
            if self.from.len() >= MAX_OWED {
                self.from.remove(0);
            }
            self.from.push(old);
        }
        self.next = Some(now + OWED_RETRY);
    }

    /// Whether to try again now.
    fn due(&self, now: std::time::Instant) -> bool {
        !self.from.is_empty() && self.next.is_none_or(|at| now >= at)
    }
}

/// Tries the failed clean-ups again against `new`; those that fail again stay. Not while publishing is off: they wait
/// until it is on again, as the clearing of a save made while it is off.
async fn settle(app: &AppState, e: &Engine, p: &Publisher, owed: &mut Owed, new: &mqtt::Settings) {
    if !new.enabled || owed.from.is_empty() {
        return;
    }
    let now = std::time::Instant::now();
    owed.next = Some(now + OWED_RETRY);
    for old in std::mem::take(&mut owed.from) {
        if !clean_up(app, e, p, &old, new).await {
            owed.add(old, now);
        }
    }
}

/// Clears what publishing with `old` left on the broker that `new` doesn't take over (Home Assistant discovery
/// turned off, a prefix changed, cars taken out of the set that publishes), before the new publisher starts. A
/// failure is the publisher's last error, so the status says it; false then, so it is tried again ([`Owed`]).
async fn clean_up(app: &AppState, e: &Engine, p: &Publisher, old: &mqtt::Settings, new: &mqtt::Settings) -> bool {
    if !may_leave_any(old, new) {
        return true;
    }
    // (never taken as no cars: what the old settings left would stay on the broker for good)
    let Some(cars) = cars_of(e).await else {
        tracing::warn!("MQTT: the old topics were not cleared (tried again later): the list of cars can't be read");
        return false;
    };
    let msgs = match mqtt::cleanup::after_change(old, new, &cars) {
        Ok(m) => m,
        Err(err) => {
            // (a layout that can't be made: trying again would not change that)
            tracing::warn!("MQTT: the old topics can't be cleared: {err}");
            return true;
        }
    };
    if msgs.is_empty() {
        return true;
    }
    match mqtt::cleanup::clear(old, msgs).await {
        Ok(n) => {
            tracing::info!("MQTT: cleared {n} retained topics the earlier settings left");
            true
        }
        Err((code, why)) => {
            tracing::warn!("MQTT: the old topics were not cleared (tried again later): {why}");
            p.error(code, format!("Clearing what the earlier settings left: {why}"), app.now());
            false
        }
    }
}

/// Clears what this server published under `settings` on the broker (the data moved to another server, which
/// publishes the same topics now): an empty retained message on every car's value topics, its Home Assistant
/// discovery configs and the connection's status topic. How many were cleared, or why not.
pub async fn clear_owned(e: &Engine, settings: &mqtt::Settings) -> Result<usize, String> {
    if !settings.enabled {
        return Ok(0);
    }
    let cars = cars_of(e).await.ok_or("the list of cars can't be read")?;
    let what = mqtt::cleanup::Leftovers { values: true, discovery: settings.discovery };
    let msgs = mqtt::cleanup::messages(settings, &cars, what).map_err(|err| err.to_string())?;
    mqtt::cleanup::clear(settings, msgs).await.map_err(|(_, why)| why)
}

/// [`clear_owned`] once the data moved away, said in the log.
async fn clear_moved(e: &Engine, settings: &mqtt::Settings) {
    match clear_owned(e, settings).await {
        Ok(n) => {
            tracing::info!("MQTT: the data moved to another server: publishing stopped, {n} retained topics cleared");
        }
        Err(why) => tracing::warn!(
            "MQTT: the data moved to another server: publishing stopped; the retained topics were not cleared: {why}"
        ),
    }
}

/// Resolves when the data moved away (never without the move's side, or while it hasn't).
async fn moved_away(rx: &mut Option<tokio::sync::watch::Receiver<bool>>) {
    match rx.as_mut() {
        Some(r) => {
            if r.wait_for(|m| *m).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

/// The publisher, for `serve`: while MQTT is on, every car's newest values go to the broker as the engine records
/// them, and its drive and charge events once each; a saved change of the settings starts it again with them (after
/// clearing what the old layout left). Needs the engine and a [`Publisher`] among the services (else it ends at
/// once). Aborting the task closes the connection.
///
/// Once the data moved to another server ([`moving::old::Offer`]'s moved state) it publishes nothing more: it closes
/// its connection, clears the retained values it published ([`clear_owned`]: the new server publishes the same
/// topics) and ends. On a server whose data moved away it ends at once.
pub fn spawn(app: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (Ok(e), Ok(p)) = (app.service::<Engine>(), app.service::<Publisher>()) else { return };
        let mut moved = app.service::<moving::old::Offer>().ok().map(|o| o.watch());
        if crate::moving::data_moved(&app) {
            return;
        }
        let mut rx = e.subscribe();
        let mut published = LastPublished::default();
        let mut owed = Owed::default();
        // kept from one publisher to the next, so a saved change loses no event
        let mut sent = SentEvents::default();
        // (and what must not go out for being from before the first of them)
        let mut unnoted = Unnoted::default();
        // cars whose drives or charges changed, published once the engine has worked through what it was given
        // (a late upload goes log by log: only its final rows go out)
        let mut dirty: std::collections::BTreeSet<CarId> = std::collections::BTreeSet::new();
        let mut dirty_since = std::time::Instant::now();
        // every car is to be looked at so, once the list of them can be read
        let mut dirty_all = false;
        // whether a publisher ran until the change that starts this one, and the events that did not go out
        let mut was_on = false;
        let mut unsent: Vec<mqtt::Event> = Vec::new();
        // who was in a car, from one publisher to the next
        let mut present = std::collections::HashMap::new();
        let mut settings_again = SETTINGS_AGAIN;
        loop {
            let e2 = e.clone();
            let loaded = tokio::task::spawn_blocking(move || -> ApiResult<Stored> {
                let mut s = load(&e2)?;
                s.settings.units = mqtt_units(server::load(&e2, &[])?.units);
                Ok(s)
            })
            .await;
            let stored = match loaded {
                Ok(Ok(s)) => s,
                // not taken as MQTT off, which would stay so until the next save: read again until it goes
                _ => {
                    tracing::warn!("MQTT: the settings can't be read; tried again in {} s", settings_again.as_secs());
                    p.error(
                        "settings_unreadable",
                        "The saved MQTT settings could not be read. Trying again.".into(),
                        app.now(),
                    );
                    tokio::select! {
                        () = p.restart.notified() => {}
                        () = tokio::time::sleep(settings_again) => {}
                        () = moved_away(&mut moved) => {
                            if was_on && let Some(s) = published.before() {
                                clear_moved(&e, s).await;
                            }
                            return;
                        }
                    }
                    settings_again = (settings_again * 2).min(SETTINGS_AGAIN_MOST);
                    continue;
                }
            };
            settings_again = SETTINGS_AGAIN;
            p.settings_read();
            settle(&app, &e, &p, &mut owed, &stored.settings).await;
            if let Some(old) = published.before()
                && !clean_up(&app, &e, &p, old, &stored.settings).await
            {
                owed.add(old.clone(), std::time::Instant::now());
            }
            let no_place: Arc<str> = Arc::from(stored.no_place_text.as_str());
            // a change of Home Assistant's link restarts this too, so the configs go out again with it
            let running = match mqtt::Mqtt::start_linked(&stored.settings, stored.ha_url.as_deref()) {
                Ok(m) => m.map(Arc::new),
                Err(err) => {
                    tracing::warn!("MQTT not started: {err}");
                    p.error("invalid_settings", err.to_string(), app.now());
                    None
                }
            };
            *p.live.lock().unwrap_or_else(|x| x.into_inner()) = running.as_ref().map_or_else(Weak::new, Arc::downgrade);
            // cars whose stored Now changed (or that changed in the fleet), published in turn: each once however many
            // of its Nows came while others were published, and again once an API value of it turns stale
            let mut due = Due { present: std::mem::take(&mut present), ..Due::default() };
            if let Some(m) = &running {
                published.ran(&stored.settings);
                tracing::info!("MQTT publishing to {}", m.stats().broker);
                publish_all(&e, m, &no_place, &mut due).await;
                if was_on {
                    for event in std::mem::take(&mut unsent) {
                        m.publish_event(event);
                    }
                    // (and what came while the one before stopped and this one started)
                    dirty_all = true;
                } else {
                    sent = SentEvents::default();
                    dirty.clear();
                    dirty_all = false;
                    let now = app.now();
                    unnoted = Unnoted { since_ms: now, cars: None };
                    unnoted.note(&e, &mut sent, now, u64::MAX).await;
                }
            }
            let mut tick = tokio::time::interval(TICK);
            let mut gone = false;
            loop {
                tokio::select! {
                    () = p.restart.notified() => break,
                    // "Send to Home Assistant again": the connection forgot what it sent; every car again, in full
                    () = rediscover_wanted(running.as_ref()) => {
                        if let Some(m) = &running {
                            publish_all(&e, m, &no_place, &mut due).await;
                        }
                    }
                    () = moved_away(&mut moved) => {
                        gone = true;
                        break;
                    }
                    _ = tick.tick() => {
                        p.observe(app.now());
                        if running.is_some() && owed.due(std::time::Instant::now()) {
                            settle(&app, &e, &p, &mut owed, &stored.settings).await;
                        }
                        if running.is_some() {
                            let since_ms = unnoted.since_ms;
                            unnoted.note(&e, &mut sent, app.now(), since_ms).await;
                        }
                        if running.is_some()
                            && dirty_all
                            && let Some(cars) = cars_of(&e).await
                        {
                            dirty_all = false;
                            if dirty.is_empty() {
                                dirty_since = std::time::Instant::now();
                            }
                            dirty.extend(cars);
                        }
                        if let Some(m) = &running
                            && !dirty.is_empty()
                            && (e.queued() == 0 || dirty_since.elapsed() >= EVENTS_WAIT)
                        {
                            publish_events(&e, m, &mut dirty, &mut sent, &unnoted, app.now()).await;
                        }
                    }
                    () = tokio::time::sleep_until(due.next(engine::now_ms())), if running.is_some() && !due.is_empty() => {
                        if let Some(m) = &running {
                            if due.take_all() {
                                publish_all(&e, m, &no_place, &mut due).await;
                            }
                            for car in due.take_due(engine::now_ms()) {
                                publish_car_due(&e, m, car, &no_place, &mut due).await;
                            }
                        }
                    }
                    ev = rx.recv() => {
                        let Some(m) = &running else {
                            if matches!(ev, Err(tokio::sync::broadcast::error::RecvError::Closed)) { return }
                            continue;
                        };
                        match ev {
                            // (MQTT publishes the stored Now: a Now of the Overview's live values alone, or one sent
                            // again while the car's store is held, changes nothing it publishes)
                            Ok(ev @ engine::Event::Now { .. }) => {
                                if let Some(car) = ev.stored_now_of() {
                                    due.add(car, tokio::time::Instant::now());
                                }
                            }
                            Ok(engine::Event::Rows { car, kinds, .. })
                                if kinds.iter().any(|k| ["drives", "charges", "updates"].contains(k)) =>
                            {
                                if dirty.is_empty() {
                                    dirty_since = std::time::Instant::now();
                                }
                                dirty.insert(car);
                                if e.queued() == 0 {
                                    publish_events(&e, m, &mut dirty, &mut sent, &unnoted, app.now()).await;
                                }
                            }
                            // (none comes from the engine today: a car is removed while the server is stopped, and what is
                            // still on the broker of it is cleared by [`crate::removal::spawn_finish`])
                            Ok(engine::Event::Fleet { car, change: "removed", .. }) => {
                                due.forget(car);
                                m.forget_car(car);
                            }
                            Ok(engine::Event::Fleet { car, .. }) => due.add(car, tokio::time::Instant::now()),
                            Ok(_) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                publish_all(&e, m, &no_place, &mut due).await;
                                dirty_all = true;
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        }
                    }
                }
            }
            // (what was delivered since the last look counts as a use; the next publisher counts from 0 again)
            p.observe(app.now());
            *p.live.lock().unwrap_or_else(|x| x.into_inner()) = Weak::new();
            p.log().delivered = 0;
            was_on = running.is_some();
            // (who was in the cars counts only while publishing goes on)
            if was_on {
                present = std::mem::take(&mut due.present);
            }
            // (none kept through a time with publishing off)
            unsent = match running {
                Some(m) => m.stop().await,
                None => Vec::new(),
            };
            if gone {
                if was_on {
                    clear_moved(&e, &stored.settings).await;
                }
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    /// What needs the password again: more cars, the position, publishing turned on, another broker; never less, the
    /// same, or a text, prefix or discovery change.
    #[test]
    fn only_handing_on_more_or_elsewhere_needs_the_password() {
        use super::hands_on_more;
        let base = mqtt::Settings {
            enabled: true,
            broker: "mqtts://broker.example.org:8883".into(),
            cars: Some([1, 2].into()),
            ..mqtt::Settings::default()
        };
        let with = |f: &dyn Fn(&mut mqtt::Settings)| {
            let mut s = base.clone();
            f(&mut s);
            s
        };
        let off = with(&|s| s.enabled = false);
        let more: [(&str, mqtt::Settings); 7] = [
            ("host", with(&|s| s.broker = "mqtts://other.example.org:8883".into())),
            ("port", with(&|s| s.broker = "mqtts://broker.example.org:8884".into())),
            ("TLS", with(&|s| s.broker = "mqtt://broker.example.org:8883".into())),
            ("pin", with(&|s| s.cert_sha256 = Some("ab".repeat(32)))),
            ("location", with(&|s| s.publish_location = true)),
            ("a car", with(&|s| s.cars = Some([2, 3].into()))),
            ("every car", with(&|s| s.cars = None)),
        ];
        for (i, (what, new)) in more.iter().enumerate() {
            assert!(hands_on_more(&base, new), "{what}");
            // while off: only where it goes
            let new = mqtt::Settings { enabled: false, ..new.clone() };
            assert_eq!(hands_on_more(&off, &new), i < 4, "{what}, off");
        }
        assert!(hands_on_more(&off, &base), "turned on");
        for (what, new) in [
            ("nothing", base.clone()),
            ("off", off.clone()),
            ("a car less", with(&|s| s.cars = Some([1].into()))),
            ("no car", with(&|s| s.cars = Some([].into()))),
            ("the prefix", with(&|s| s.prefix = "other".into())),
            ("discovery", with(&|s| s.discovery = !s.discovery)),
            ("the host in capitals", with(&|s| s.broker = "mqtts://BROKER.example.org:8883".into())),
        ] {
            assert!(!hands_on_more(&base, &new), "{what}");
        }
        assert!(!hands_on_more(&with(&|s| s.publish_location = true), &base), "the position off");
        let gone = with(&|s| (s.enabled, s.broker) = (false, String::new()));
        assert!(!hands_on_more(&base, &gone), "no broker any more");
    }

    use super::*;

    /// A car taken out of the set is cleared, whether the save that drops it runs with publishing on or while it is
    /// off (then once it is turned on again); never by the save that turns it off, nor on another broker.
    #[test]
    fn a_car_taken_out_is_cleared_even_while_publishing_was_off() {
        let on = mqtt::Settings {
            enabled: true,
            broker: "mqtts://broker.example".into(),
            discovery: true,
            ..mqtt::Settings::default()
        };
        let only2 = mqtt::Settings { cars: Some([2].into_iter().collect()), ..on.clone() };
        let off = |s: &mqtt::Settings| mqtt::Settings { enabled: false, ..s.clone() };
        let all = [1, 2];
        let cleared = |old: &mqtt::Settings, new: &mqtt::Settings| -> Vec<String> {
            if !may_leave_any(old, new) {
                return Vec::new();
            }
            mqtt::cleanup::after_change(old, new, &all).unwrap().into_iter().map(|m| m.topic).collect()
        };
        let car1 = |t: &[String]| {
            t.contains(&"sentry-mate/cars/c1/soc".to_string())
                && t.contains(&"homeassistant/sensor/sentry-mate_c1/soc/config".to_string())
                && !t.iter().any(|t| t.contains("c2") || t == "sentry-mate/status")
        };

        // narrowed while on: car 1 alone (the layout is the same, so only the list says to look)
        assert!(may_leave_any(&on, &only2));
        assert!(car1(&cleared(&on, &only2)), "{:?}", cleared(&on, &only2));
        // every car still: nothing to look at
        assert!(!may_leave_any(&on, &on));

        // on with every car, then off, then narrowed while off, then on again
        let mut last = LastPublished::default();
        assert!(last.before().is_none(), "nothing published yet");
        last.ran(&on);
        for save in [off(&on), off(&only2)] {
            // (publishing stays off: nothing starts, the last published settings stay)
            assert!(cleared(last.before().unwrap(), &save).is_empty(), "nothing cleared while off");
        }
        let t = cleared(last.before().unwrap(), &only2);
        assert!(car1(&t), "turned on again: car 1 goes: {t:?}");
        last.ran(&only2);
        assert!(cleared(last.before().unwrap(), &only2).is_empty(), "once");

        // narrowed while off, then on with another broker: the old broker is not touched
        let mut last = LastPublished::default();
        last.ran(&on);
        let moved = mqtt::Settings { broker: "mqtts://broker2.example".into(), ..only2.clone() };
        assert!(cleared(last.before().unwrap(), &moved).is_empty());
    }

    /// A clean-up that failed is tried again against the settings in use then: a car still out is cleared, one ticked
    /// again meanwhile is not, and none on another broker; the same settings are owed once, the oldest go first.
    #[test]
    fn a_failed_clean_up_is_owed_until_it_goes_through() {
        let on = mqtt::Settings {
            enabled: true,
            broker: "mqtts://broker.example".into(),
            discovery: true,
            ..mqtt::Settings::default()
        };
        let only2 = mqtt::Settings { cars: Some([2].into_iter().collect()), ..on.clone() };
        let cleared = |old: &mqtt::Settings, new: &mqtt::Settings| -> Vec<String> {
            mqtt::cleanup::after_change(old, new, &[1, 2]).unwrap().into_iter().map(|m| m.topic).collect()
        };
        let t0 = std::time::Instant::now();
        let mut owed = Owed::default();
        assert!(!owed.due(t0), "nothing owed");
        owed.add(on.clone(), t0);
        owed.add(on.clone(), t0);
        assert_eq!(owed.from.len(), 1, "once");
        assert!(!owed.due(t0) && owed.due(t0 + OWED_RETRY), "tried again after a while");
        // against the settings in use: car 1 still out, then ticked again, then another broker
        assert!(cleared(&owed.from[0], &only2).contains(&"sentry-mate/cars/c1/soc".to_string()));
        assert!(cleared(&owed.from[0], &on).is_empty(), "ticked again: kept");
        let moved = mqtt::Settings { broker: "mqtts://broker2.example".into(), ..only2.clone() };
        assert!(cleared(&owed.from[0], &moved).is_empty(), "the old broker is not touched");
        for n in 0..MAX_OWED {
            owed.add(mqtt::Settings { prefix: format!("p{n}"), ..on.clone() }, t0);
        }
        assert_eq!(owed.from.len(), MAX_OWED);
        assert_eq!(owed.from[0].prefix, "p0", "the oldest went first");
    }

    /// A car is published again once a value of it turns stale, though no Now comes (its input stopped answering); a
    /// newer reading moves that later, and a car gone has none.
    #[test]
    fn a_car_is_due_again_when_a_value_turns_stale() {
        let published = |stale_ms: Option<u64>| Published {
            again: false,
            from_store: FromStore::default(),
            stale_ms,
            present: None,
        };
        let t0: u64 = 1_800_000_000_000;
        let mut due = Due::default();
        assert!(due.is_empty());
        due.published(1, published(Some(t0 + 60_000)));
        due.published(2, published(None));
        assert!(!due.is_empty());
        assert!(due.next(t0) > tokio::time::Instant::now() + Duration::from_secs(30), "not before it is stale");
        assert!(due.take_due(t0 + 59_999).is_empty());
        // a newer reading: the old time no longer counts
        due.published(1, published(Some(t0 + 120_000)));
        assert!(due.take_due(t0 + 60_000).is_empty(), "moved later");
        assert!(due.next(t0 + 120_000) <= tokio::time::Instant::now(), "due");
        assert!(due.take_due(t0 + 120_000).into_iter().eq([1]));
        assert!(due.is_empty(), "once");
        // a Now due meanwhile publishes the car; the stale value stays noted until that publish went through
        due.published(1, published(Some(t0 + 120_000)));
        due.add(1, tokio::time::Instant::now());
        assert!(due.take_due(t0).into_iter().eq([1]));
        assert!(!due.is_empty());
        // published with nothing left to turn stale, and a car gone: nothing due
        due.published(1, published(None));
        assert!(due.is_empty());
        due.published(2, published(Some(t0)));
        due.forget(2);
        assert!(due.is_empty() && due.take_due(t0).is_empty());
    }

    /// A car whose read failed is tried again, also when nothing of it was ever published; one with nothing to
    /// publish is not. A list of cars that could not be read has every car published later.
    #[test]
    fn a_failed_read_is_tried_again() {
        let mut due = Due::default();
        due.tried(1, Ok(None));
        assert!(due.is_empty(), "nothing of it yet: its next Now publishes it");
        due.tried(1, Err(ReadFailed));
        let at = *due.at.get(&1).unwrap();
        let now = tokio::time::Instant::now();
        assert!(at > now && at <= now + READ_FAILED_AGAIN, "once more a while later");
        let mut due = Due { all: Some(now + READ_FAILED_AGAIN), ..Due::default() };
        assert!(!due.is_empty() && !due.take_all(), "not yet");
        assert!(due.next(0) > now && due.next(0) <= now + READ_FAILED_AGAIN);
        due.all = Some(now);
        assert!(due.take_all() && due.is_empty(), "once");
    }

    /// Someone in a car is news when the car last said nobody was there, however long it said nothing in between
    /// (asleep); not at the first word of a run, not twice, and not from an old log.
    #[test]
    fn someone_in_the_car_is_an_event_once() {
        let t0: u64 = 1_800_000_000_000;
        let mut due = Due::default();
        let mut say = |present: Option<bool>, at_ms: u64| {
            let mut now = model::Now { car: 1, at_ms, ..model::Now::default() };
            now.sample.extra.user_present = present;
            let came = someone_came(due.present.get(&1).copied(), &now, t0);
            due.published(1, Published { again: false, from_store: FromStore::default(), stale_ms: None, present });
            came
        };
        assert!(!say(Some(true), t0), "not known what was before");
        assert!(!say(Some(false), t0));
        assert!(!say(None, t0), "asleep");
        assert!(say(Some(true), t0));
        assert!(!say(Some(true), t0), "once");
        assert!(!say(None, t0) && !say(Some(true), t0), "still in it");
        assert!(!say(Some(false), t0));
        assert!(!say(Some(true), t0 - RECENT_MS - 1), "no news any more");
    }

    /// One install named by two rows in turn is one event.
    #[test]
    fn a_version_sent_under_one_update_is_not_sent_under_another() {
        let of = |id: &str, version: &str| Recent {
            keys: vec![format!("software_changed:{id}"), format!("software_changed:v:{version}")],
            at_ms: 1_800_000_000_000,
            event: mqtt::Event::SoftwareChanged {
                car: 1,
                update: id.into(),
                at_ms: 1_800_000_000_000,
                version: Some(version.into()),
                source: None,
            },
        };
        let mut sent = SentEvents::default();
        sent.add_all(1, of("11", "2026.44.1").keys);
        assert!(sent.has_any(1, &of("11", "2026.44.1")) && sent.has_any(1, &of("12", "2026.44.1")));
        assert!(!sent.has_any(1, &of("13", "2026.44.2")) && !sent.has_any(2, &of("11", "2026.44.1")));
    }

    /// While long work holds a car's store, what its history gives (the range estimate, since when its state holds)
    /// and its reads could not give is published as it last was, never cleared on the broker; a figure that is none
    /// for a reason of its own goes out as none, held or not; once the store answers, what it gives goes out.
    #[test]
    fn what_the_store_gives_is_published_as_before_while_it_is_held() {
        // (a blank Now: in no state known, as published)
        let last = FromStore {
            range_estimated_km: Some(321.0),
            since_ms: Some(1_800_000_000_000),
            state: "unknown",
            software: None,
        };
        let none = FromStore { state: "unknown", ..FromStore::default() };
        let blank = || model::Now { car: 1, at_ms: 1_800_000_060_000, ..model::Now::default() };
        let unread = HeldReads { kept: true, range_unread: true, since_unread: true, ..HeldReads::default() };
        // held: the reads gave nothing, the values last published stand
        let mut n = blank();
        assert_eq!(from_store_kept(&mut n, unread, Some(&last)), last);
        assert_eq!((n.range_estimated_km, n.since_ms), (last.range_estimated_km, last.since_ms));
        // held, a value read all the same: it wins
        let mut n = model::Now { range_estimated_km: Some(300.0), ..blank() };
        assert_eq!(from_store_kept(&mut n, unread, Some(&last)).range_estimated_km, Some(300.0));
        // held, but the range estimate none for a reason of its own (no energy figure: its read was never made), and
        // since when read: none goes out, the old estimate is not carried on
        let mut n = blank();
        let reads = HeldReads { kept: true, ..HeldReads::default() };
        assert_eq!(from_store_kept(&mut n, reads, Some(&last)), none);
        assert_eq!((n.range_estimated_km, n.since_ms), (None, None));
        // held, only since when unread: only it carried on
        let mut n = blank();
        let reads = HeldReads { kept: true, since_unread: true, ..HeldReads::default() };
        assert_eq!(from_store_kept(&mut n, reads, Some(&last)), FromStore { range_estimated_km: None, ..last.clone() });
        // not held: what the store gives, nothing (a car with too few drives for an estimate) included
        let mut n = blank();
        assert_eq!(from_store_kept(&mut n, HeldReads::default(), Some(&last)), none);
        assert_eq!(n.range_estimated_km, None);
        // held, nothing published before: nothing
        let mut n = blank();
        assert_eq!(from_store_kept(&mut n, unread, None), none);
        // held through a change of state: published driving since the drive began, then the car parks (since when
        // unknown, the store's word of another state): since when is not carried on to the new state, the range
        // estimate is
        let drove = FromStore { state: "driving", ..last.clone() };
        let parked = || model::Now { state: Some(model::State::Online), ..blank() };
        let mut n = parked();
        let kept = from_store_kept(&mut n, unread, Some(&drove));
        assert_eq!(kept, FromStore { since_ms: None, state: "online", ..last.clone() });
        assert_eq!((n.range_estimated_km, n.since_ms), (last.range_estimated_km, None));
        // the next publish, still held and parked: still unknown, never the drive's start
        let mut n = parked();
        assert_eq!(from_store_kept(&mut n, unread, Some(&kept)).since_ms, None);
        // and a since when the store gave of the parked state, still held after: carried on while parked
        let mut n = model::Now { since_ms: Some(1_800_000_050_000), ..parked() };
        let read = from_store_kept(&mut n, HeldReads::default(), Some(&kept));
        let mut n = parked();
        assert_eq!(from_store_kept(&mut n, unread, Some(&read)).since_ms, Some(1_800_000_050_000));
    }

    /// A car whose software version only an update row names: while the newest update's read gives nothing (or
    /// fails) the version last published goes out again, never cleared (unknown in Home Assistant) for the hold; a
    /// version read all the same wins, and once the read answers, what it gives goes out, none included.
    #[test]
    fn the_version_is_published_as_before_while_its_read_gives_nothing() {
        let version = |v: &str| model::SoftwareNow {
            version: v.into(),
            origin: Some(model::Origin::Import(model::ImportSite::Teslafi)),
            at_ms: 1_800_000_000_000,
            stale: false,
        };
        let blank = || model::Now { car: 1, at_ms: 1_800_000_060_000, ..model::Now::default() };
        let last = FromStore { software: Some(version("2026.2.3")), state: "unknown", ..FromStore::default() };
        let unread = HeldReads { kept: true, version_unread: true, ..HeldReads::default() };
        let mut n = blank();
        assert_eq!(from_store_kept(&mut n, unread, Some(&last)), last);
        assert_eq!(n.software, Some(version("2026.2.3")));
        let mut n = model::Now { software: Some(version("2026.4.1")), ..blank() };
        assert_eq!(from_store_kept(&mut n, unread, Some(&last)).software, Some(version("2026.4.1")));
        // read: none is none (the version is not carried on for any other figure unread)
        let mut n = blank();
        let reads = HeldReads { kept: true, range_unread: true, since_unread: true, ..HeldReads::default() };
        assert_eq!(from_store_kept(&mut n, reads, Some(&last)).software, None);
        assert_eq!(n.software, None);
        // nothing published before: nothing
        let mut n = blank();
        assert_eq!(from_store_kept(&mut n, unread, None).software, None);
    }
}

#[cfg(test)]
mod reached_tests {
    use super::reached;
    use serde_json::json;

    const V1: http::Version = http::Version::HTTP_11;
    const V2: http::Version = http::Version::HTTP_2;

    fn of(uri: &str, version: http::Version, headers: &[(&'static str, &str)]) -> serde_json::Value {
        let h = headers.iter().map(|(k, v)| (http::HeaderName::from_static(k), v.parse().unwrap())).collect();
        reached(&uri.parse().unwrap(), version, &h)
    }

    #[test]
    fn says_the_host_asked_for_and_whether_a_proxy_passed_it_on() {
        let direct = json!({ "host": "192.0.2.20:8443", "proxied": false, "http2": true });
        assert_eq!(of("/api/v1/network", V2, &[("host", "192.0.2.20:8443")]), direct);
        assert_eq!(of("https://192.0.2.20:8443/api/v1/network", V2, &[]), direct, "HTTP/2");
        for h in super::PROXY_HEADERS {
            let r = of("/api/v1/network", V1, &[("host", "nas.example"), (h, "192.0.2.9")]);
            assert_eq!(r, json!({ "host": "nas.example", "proxied": true, "http2": false }), "{h}");
        }
        assert_eq!(of("/", V1, &[]), json!({ "host": null, "proxied": false, "http2": false }));
    }
}
