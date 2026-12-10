//! Integrations: the built-in MQTT broker, `/api/v1/integrations/mqtt-broker` (docs/ui-api.md, "Integrations:
//! Built-in MQTT broker"). For a CAN Bridge app and a Sentry USB with no broker of their own: MQTT over TLS on the web
//! port, with the server's certificate ([`crate::broker`], [`crate::server::serve_with`]).
//!
//! | Route | |
//! |---|---|
//! | `GET /integrations/mqtt-broker` | its state: logins, clients, counters, the settings to paste |
//! | `PUT /integrations/mqtt-broker` | `{ version, enabled?, topics?, confirm_password, code? }`: on or off, Sentry Mate's CAN topics |
//! | `DELETE /integrations/mqtt-broker` | `{ confirm_password, code? }`: off, and everything of it removed |
//! | `POST /integrations/mqtt-broker/logins` | `{ name, access, prefix?, read?, confirm_password, code? }` -> 201 `{ login, password }` |
//! | `POST /integrations/mqtt-broker/logins/{id}/password` | a new password (shown once) |
//! | `DELETE /integrations/mqtt-broker/logins/{id}` | removed: its clients closed now |
//!
//! - **Off until an admin turns it on**, and nothing stored before: the `mqtt_broker` setting (sealed by the database,
//!   like every setting) is made by the first turn on, and removed by DELETE. A server with it off serves no MQTT at
//!   all: the web port offers no `mqtt` ALPN and reads nothing ahead, so a CONNECT there is HTTP's to refuse.
//! - **Admins who see every car only**, reads too (a login reads every car's topics). Every change asks for the
//!   admin's password again (and a two-step code when it is on), and writes its own audit entry.
//! - **Logins**: a name, a user name made from it, and a password Sentry Mate makes (`smq_` and 256 random bits),
//!   shown once; only its SHA-256 is kept. Access: `bridge` (publish and read under its prefix, `screenmate` by
//!   default: the CAN Bridge app) or `read` (read only under its prefixes, `screenmate` and `sentrymate` by default:
//!   Sentry USB). Bridge prefixes never overlap each other or `sentrymate` (Sentry Mate's own topics).
//! - **Sentry Mate's CAN topics** (`topics`): per car chosen, while its live stream is on, its CAN signals as the CAN
//!   Bridge publishes them, under `sentrymate/<car>` ([`super::mqtt_broker_topics`]).
//! - A server whose data moved away serves no MQTT (`main` hands the web port no broker, and [`spawn`] turns it off).

use super::mqtt_broker_topics as topics;
use crate::accounts_admin::{confirm_code, confirm_password};
use crate::broker::acl::Access;
use crate::broker::{Broker, Limits, Login, Note, topic};
use crate::ctx::{Admin, target};
use crate::{ApiError, ApiResult, AppState, JsonBody, Viewer, ids};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use bytes::Bytes;
use engine::Engine;
use model::CarId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

/// The database setting it is kept under (absent until it is first turned on).
pub const KEY: &str = "mqtt_broker";
/// The connection's id in the overview and its feed.
pub const CONNECTION: &str = "mqtt_broker";
/// Logins at most.
pub const MAX_LOGINS: usize = 16;
/// Prefixes of a read-only login at most.
pub const MAX_READ: usize = 8;
/// Sentry Mate's own topics are under this.
pub const OWN_PREFIX: &str = "sentrymate";
/// A bridge login's prefix when none is given (the CAN Bridge app's default).
pub const BRIDGE_PREFIX: &str = "screenmate";
const PASSWORD_PREFIX: &str = "smq_";
const EVERY_CAR: &str =
    "Only an admin who sees every car can read or change the built-in MQTT broker: its logins read every car's topics.";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Stored {
    pub version: u64,
    pub enabled: bool,
    pub enabled_ms: Option<u64>,
    pub next_id: u64,
    pub logins: Vec<StoredLogin>,
    pub topics: TopicsSetting,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StoredLogin {
    pub id: String,
    pub name: String,
    pub username: String,
    /// SHA-256 of the password, hex.
    pub password_sha256: String,
    /// `bridge` or `read`.
    pub access: String,
    /// A bridge's prefix.
    pub prefix: Option<String>,
    /// A reader's prefixes.
    pub read: Vec<String>,
    pub created_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TopicsSetting {
    pub enabled: bool,
    /// Car id (`c1`) -> its prefix.
    pub cars: BTreeMap<String, String>,
}

impl StoredLogin {
    fn access(&self) -> Access {
        if self.access == "bridge" {
            Access::Bridge { prefix: self.prefix.clone().unwrap_or_else(|| BRIDGE_PREFIX.to_string()) }
        } else {
            Access::Read { prefixes: self.read.clone() }
        }
    }

    fn login(&self) -> Option<Login> {
        let mut h = [0u8; 32];
        hex::decode_to_slice(&self.password_sha256, &mut h).ok()?;
        Some(Login { id: self.id.clone(), username: self.username.clone(), password_sha256: h, access: self.access() })
    }
}

/// The broker as the web side holds it (handed over with `Builder::service`): the broker the web port serves MQTT
/// with, and what Sentry Mate's CAN topics publish.
pub struct BrokerService {
    broker: Arc<Broker>,
    pub(crate) topics: RwLock<topics::Config>,
    pub(crate) changed: tokio::sync::Notify,
    /// The settings as last applied (the publisher's cars, the overview row).
    applied: Mutex<Option<Stored>>,
}

impl Default for BrokerService {
    fn default() -> BrokerService {
        BrokerService::with_limits(Limits::default())
    }
}

impl BrokerService {
    pub fn new() -> BrokerService {
        BrokerService::default()
    }

    pub fn with_limits(limits: Limits) -> BrokerService {
        BrokerService {
            broker: Broker::new(limits),
            topics: RwLock::new(topics::Config::default()),
            changed: tokio::sync::Notify::new(),
            applied: Mutex::new(None),
        }
    }

    /// The broker, for the web port ([`crate::serve_with`]).
    pub fn broker(&self) -> Arc<Broker> {
        self.broker.clone()
    }

    /// Makes the broker what the setting says (its logins, on or off, the CAN topics' cars). `serving`: false on a
    /// server whose data moved away (off whatever the setting says).
    pub fn apply(&self, s: Option<&Stored>, serving: bool) {
        let logins: Vec<Login> =
            s.map(|s| s.logins.iter().filter_map(StoredLogin::login).collect()).unwrap_or_default();
        self.broker.set_logins(logins);
        let on = serving && s.is_some_and(|s| s.enabled);
        if on {
            self.broker.set_enabled(true);
        } else {
            self.turn_off();
        }
        let cars = s
            .filter(|s| s.topics.enabled)
            .map(|s| s.topics.cars.iter().filter_map(|(c, p)| Some((ids::parse_car(c)?, p.clone()))).collect())
            .unwrap_or_default();
        *self.topics.write().unwrap_or_else(|p| p.into_inner()) = topics::Config { on, cars };
        *self.applied.lock().unwrap_or_else(|p| p.into_inner()) = s.cloned();
        self.changed.notify_one();
    }

    /// Turns the broker off, the status of each car whose CAN topics are published (live: not already `offline`)
    /// made `offline` first, so its clients get that before their connections close ([`Broker::turn_off_with`]).
    fn turn_off(&self) {
        let statuses: Vec<String> = self
            .topics
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .cars
            .iter()
            .map(|(_, prefix)| format!("{prefix}/status"))
            .collect();
        self.broker.turn_off_with(&statuses, &Bytes::from_static(topics::OFFLINE));
    }

    /// The server stops: the broker off (the CAN topics' status `offline` first: [`BrokerService::turn_off`]) and its
    /// connections given at most `wait` to send what was queued for them and close, before the web port closes
    /// them. Whether they all closed within it.
    pub async fn shut_down(&self, wait: Duration) -> bool {
        self.turn_off();
        *self.topics.write().unwrap_or_else(|p| p.into_inner()) = topics::Config::default();
        self.changed.notify_one();
        self.broker.connections_closed(wait).await
    }

    /// The settings as last applied (`None`: never set up, or removed).
    pub fn applied(&self) -> Option<Stored> {
        self.applied.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/integrations/mqtt-broker", get(read).put(change).delete(remove))
        .route("/api/v1/integrations/mqtt-broker/logins", post(add_login))
        .route("/api/v1/integrations/mqtt-broker/logins/{id}", delete(remove_login))
        .route("/api/v1/integrations/mqtt-broker/logins/{id}/password", post(reset_login))
}

fn svc(app: &AppState) -> ApiResult<Arc<BrokerService>> {
    app.service::<BrokerService>()
}

fn db_err<E: std::fmt::Display>(what: &str) -> impl Fn(E) -> ApiError + '_ {
    move |e| ApiError::server(format!("{what}: {e}"))
}

/// The saved setting (`None`: never turned on, or removed).
pub fn load(e: &Engine) -> ApiResult<Option<Stored>> {
    let saved = e.db().setting(KEY).map_err(db_err("reading the MQTT broker settings"))?;
    Ok(saved.map(|v| {
        serde_json::from_value(v).unwrap_or_else(|err| {
            tracing::error!(
                "the MQTT broker settings can't be read ({err}); the broker stays off until they are saved again"
            );
            Stored::default()
        })
    }))
}

fn save(e: &Engine, s: &Stored) -> ApiResult<()> {
    e.db().set_setting(KEY, serde_json::to_value(s)?).map_err(db_err("saving the MQTT broker settings"))
}

/// The admin's password again (and two-step code), off the async threads.
async fn reconfirm(app: &AppState, v: &Viewer, body: &JsonBody, headers: &HeaderMap) -> ApiResult<()> {
    let password = confirm_password(Some(body), headers)?;
    let code = confirm_code(Some(body), headers)?;
    let v2 = v.clone();
    app.blocking(move |app| Ok(app.accounts.confirm(v2.signed_in(), &password, code.as_deref())?)).await
}

/// One change of the setting under the settings' lock: `f` changes it (or says why not); saved, applied, and the
/// result given back with the setting before.
async fn changing<R: Send + 'static>(
    app: &AppState,
    f: impl FnOnce(&AppState, Option<Stored>) -> ApiResult<(Option<Stored>, R)> + Send + 'static,
) -> ApiResult<(Option<Stored>, Option<Stored>, R)> {
    app.blocking(move |app| {
        let _one = super::settings::CHANGES.lock().unwrap_or_else(|p| p.into_inner());
        let e = app.service::<Engine>()?;
        let before = load(&e)?;
        let (after, r) = f(app, before.clone())?;
        match &after {
            Some(s) => save(&e, s)?,
            None => {
                e.db().remove_setting(KEY).map_err(db_err("removing the MQTT broker settings"))?;
            }
        }
        if let Ok(s) = app.service::<BrokerService>() {
            s.apply(after.as_ref(), !crate::moving::data_moved(app));
        }
        Ok((before, after, r))
    })
    .await
}

// ---- reading

/// The first name of the certificate other than `localhost`, as a URL's host (an IPv6 address in brackets).
fn host_of(names: &[String]) -> Option<String> {
    let n = names.iter().find(|n| *n != "localhost").or(names.first())?;
    Some(if n.contains(':') { format!("[{n}]") } else { n.clone() })
}

fn login_json(l: &StoredLogin, connected: usize) -> Value {
    json!({
        "id": l.id, "name": l.name, "username": l.username, "access": l.access,
        "prefix": if l.access == "bridge" { l.prefix.clone() } else { None },
        "read": if l.access == "read" { l.read.clone() } else { Vec::new() },
        "created_ms": l.created_ms, "connected": connected,
    })
}

/// The whole answer of `GET` (and of every change).
fn view(app: &AppState, s: Option<&Stored>) -> Value {
    let (names, sha256) = match super::certificate::running(app) {
        Some((n, s)) => (n, Some(s)),
        None => (Vec::new(), None),
    };
    let port = app.service::<super::mqtt::Network>().ok().map(|n| n.web_port);
    let status = svc(app).map(|x| x.broker.snapshot()).unwrap_or_default();
    let e = app.service::<Engine>().ok();
    let host = host_of(&names);
    let addr = |scheme: &str| host.as_ref().zip(port).map(|(h, p)| format!("{scheme}://{h}:{p}"));
    let empty = Stored::default();
    let st = s.unwrap_or(&empty);
    let logins: Vec<Value> =
        st.logins.iter().map(|l| login_json(l, status.clients.iter().filter(|c| c.login == l.id).count())).collect();
    let bridge = st.logins.iter().find(|l| l.access == "bridge");
    let car_live =
        |car: CarId| e.as_ref().and_then(|e| e.live_can_named(car)).is_some_and(|n| n.age_ms <= topics::STALE_MS);
    let cars: Vec<Value> = st
        .topics
        .cars
        .iter()
        .filter_map(|(c, p)| {
            let car = ids::parse_car(c)?;
            Some(json!({ "car": c, "prefix": p, "live": st.enabled && st.topics.enabled && car_live(car),
                "stream_on": app.live_streams.stream_on(c) }))
        })
        .collect();
    let mut prefixes: Vec<String> =
        st.logins.iter().filter_map(|l| l.prefix.clone().filter(|_| l.access == "bridge")).collect();
    prefixes.extend(st.topics.cars.values().cloned());
    // Sentry USB's prefix: the first its read-only login may read (a bridge's prefix outside the reader's would be
    // refused at its SUBSCRIBE: pasted, it would never connect), and the others it may read
    let reader = st.logins.iter().find(|l| l.access == "read");
    let readable = |p: &str| reader.is_some_and(|r| r.read.iter().any(|x| topic::name_within(p, x)));
    let usb_prefixes: Vec<String> = match reader {
        Some(_) => prefixes.iter().filter(|p| readable(p)).cloned().collect(),
        None => prefixes.clone(),
    };
    let usb_prefix = usb_prefixes.first().or(prefixes.first()).cloned().unwrap_or_else(|| BRIDGE_PREFIX.to_string());
    let l = svc(app).map(|x| x.broker.limits().clone()).unwrap_or_default();
    json!({
        "enabled": st.enabled,
        "set_up": s.is_some(),
        "version": st.version,
        "enabled_ms": st.enabled_ms,
        "port": port,
        "hosts": names,
        "certificate": { "sha256": sha256, "own": super::certificate::own(app) },
        "logins": logins,
        "topics": { "enabled": st.topics.enabled, "cars": cars },
        "status": {
            "running": status.enabled,
            "clients": status.clients.iter().map(|c| json!({
                "login": c.login, "username": c.username, "client_id": c.client_id, "ip": c.ip.to_string(),
                "since_ms": c.since_ms, "subscriptions": c.subs,
            })).collect::<Vec<_>>(),
            "messages_per_min": status.messages_per_min,
            "messages_in": status.messages_in,
            "messages_out": status.messages_out,
            "retained": status.retained,
            "dropped": status.dropped_queue + status.dropped_rate,
            "refused": status.refused_publish + status.refused_subscribe,
            "auth_failures": status.auth_failures,
            "last_error": status.last_error.map(|(code, message, at_ms)| json!({ "code": code, "message": message, "at_ms": at_ms })),
        },
        "limits": {
            "clients": l.max_clients, "logins": MAX_LOGINS, "sessions_per_login": l.sessions_per_login,
            "subscriptions": l.subs_per_client, "packet_bytes": l.max_packet, "retained": l.retained_max,
            "messages_per_s": l.rate_msgs, "qos": 1,
        },
        "paste": {
            "can_bridge": {
                "url": addr("ssl"), "pin": sha256, "prefix": bridge.and_then(|b| b.prefix.clone()).unwrap_or_else(|| BRIDGE_PREFIX.to_string()),
                "username": bridge.map(|b| b.username.clone()),
            },
            "sentry_usb": {
                "url": addr("mqtts"), "pin": sha256,
                "prefix": usb_prefix,
                "prefixes": usb_prefixes,
                // false: the read-only login may read none of the prefixes there are (add one to its prefixes)
                "prefix_readable": reader.is_none_or(|_| readable(&usb_prefix)),
                "username": reader.map(|l| l.username.clone()),
            },
        },
    })
}

/// `GET /integrations/mqtt-broker`: writes nothing (before it was ever turned on: `enabled: false, set_up: false`).
async fn read(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    v.every_car(EVERY_CAR)?;
    app.blocking(|app| {
        let e = app.service::<Engine>()?;
        let s = load(&e)?;
        Ok(Json(view(app, s.as_ref())))
    })
    .await
}

// ---- turning it on and off, the CAN topics

/// A car's default prefix: `sentrymate/<its name in lower case, a-z 0-9 ->`, else `sentrymate/c<id>`, made unique.
fn default_prefix(name: &str, car: CarId, taken: &[String]) -> String {
    let mut slug = String::new();
    for ch in name.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 32 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    let base = if slug.is_empty() { ids::car(car) } else { slug };
    let mut p = format!("{OWN_PREFIX}/{base}");
    let mut n = 2;
    while taken.iter().any(|t| topic::overlap(t, &p)) {
        p = format!("{OWN_PREFIX}/{base}-{n}");
        n += 1;
    }
    p
}

fn topics_of(app: &AppState, body: &Value, cur: &TopicsSetting) -> ApiResult<TopicsSetting> {
    let Some(o) = body.as_object() else { return Err(ApiError::bad_input("topics", "An object.")) };
    if let Some(k) = o.keys().find(|k| !["enabled", "cars"].contains(&k.as_str())) {
        return Err(ApiError::bad_input("topics", &format!("Unknown field {k}.")));
    }
    let mut t = cur.clone();
    if let Some(e) = o.get("enabled") {
        t.enabled = e.as_bool().ok_or_else(|| ApiError::bad_input("topics.enabled", "true or false."))?;
    }
    if let Some(cars) = o.get("cars") {
        let list = cars.as_array().ok_or_else(|| ApiError::bad_input("topics.cars", "A list."))?;
        let mut out: BTreeMap<String, String> = BTreeMap::new();
        for item in list {
            let car = item
                .get("car")
                .and_then(Value::as_str)
                .and_then(ids::parse_car)
                .ok_or_else(|| ApiError::bad_input("topics.cars", "Each is { car, prefix? }."))?;
            if !app.car_exists(car) {
                return Err(ApiError::invalid("topics.cars", "No such car."));
            }
            let given = match item.get("prefix") {
                None | Some(Value::Null) => None,
                Some(Value::String(p)) => Some(p.clone()),
                Some(_) => return Err(ApiError::bad_input("topics.cars", "A prefix is text.")),
            };
            let id = ids::car(car);
            let taken: Vec<String> = out.values().cloned().collect();
            let prefix = match given.or_else(|| cur.cars.get(&id).cloned()) {
                Some(p) => {
                    if !topic::valid_prefix(&p) || !topic::name_within(&p, OWN_PREFIX) || p == OWN_PREFIX {
                        return Err(ApiError::invalid(
                            "topics.cars",
                            "A car's prefix is sentrymate/ and a name of A-Z a-z 0-9 _ - (at most 64 characters).",
                        ));
                    }
                    if taken.iter().any(|t| topic::overlap(t, &p)) {
                        return Err(ApiError::invalid("topics.cars", "Two cars can't share a prefix."));
                    }
                    p
                }
                None => default_prefix(&app.car_name(car), car, &taken),
            };
            out.insert(id, prefix);
        }
        t.cars = out;
    }
    Ok(t)
}

/// `PUT /integrations/mqtt-broker` `{ version, enabled?, topics?: { enabled?, cars?: [{ car, prefix? }] },
/// confirm_password, code? }`. `version` is 0 before it was ever turned on.
async fn change(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["version", "enabled", "topics", "confirm_password", "code"])?;
    v.every_car(EVERY_CAR)?;
    let version = body.version()?;
    let enabled = body.bool("enabled")?;
    let topics_body = body.get("topics").cloned();
    reconfirm(&app, &v, &body, &headers).await?;
    let (before, after, ()) = changing(&app, move |app, cur| {
        let cur_version = cur.as_ref().map_or(0, |s| s.version);
        if version != cur_version {
            return Err(ApiError::stale_version(cur_version));
        }
        let mut s = cur.clone().unwrap_or_default();
        if let Some(on) = enabled {
            if on && !s.enabled {
                s.enabled_ms = Some(app.now());
            }
            s.enabled = on;
        }
        if let Some(t) = &topics_body {
            s.topics = topics_of(app, t, &s.topics)?;
        }
        if cur.is_none() && !s.enabled {
            // (nothing turned on: nothing stored)
            return Ok((None, ()));
        }
        s.version = cur_version + 1;
        Ok((Some(s), ()))
    })
    .await?;
    let was_on = before.as_ref().is_some_and(|s| s.enabled);
    let on = after.as_ref().is_some_and(|s| s.enabled);
    let t = target("settings", None, KEY);
    if was_on != on {
        let (code, words) = if on {
            ("mqtt-broker-enabled", "Turned the built-in MQTT broker on (MQTT over TLS on the web port).")
        } else {
            ("mqtt-broker-disabled", "Turned the built-in MQTT broker off: its clients were disconnected.")
        };
        v.audit(&app, code, Some(&t), words).await?;
    }
    let topics_before = before.as_ref().map(|s| s.topics.clone()).unwrap_or_default();
    let topics_after = after.as_ref().map(|s| s.topics.clone()).unwrap_or_default();
    if topics_before != topics_after {
        let cars: Vec<String> = topics_after.cars.iter().map(|(c, p)| format!("{c} as {p}")).collect();
        let summary = if topics_after.enabled {
            format!(
                "Changed Sentry Mate's CAN topics on the built-in MQTT broker: on, {}.",
                if cars.is_empty() { "no car".to_string() } else { cars.join(", ") }
            )
        } else {
            "Turned Sentry Mate's CAN topics on the built-in MQTT broker off.".to_string()
        };
        v.audit(&app, "mqtt-broker-changed", Some(&t), &summary).await?;
    }
    if was_on == on && topics_before == topics_after {
        v.mark_audited();
    }
    app.blocking(move |app| Ok(Json(view(app, after.as_ref())))).await
}

/// `DELETE /integrations/mqtt-broker` `{ confirm_password, code? }`: off, its logins and settings removed (nothing
/// of it is left stored).
async fn remove(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["confirm_password", "code"])?;
    v.every_car(EVERY_CAR)?;
    reconfirm(&app, &v, &body, &headers).await?;
    let (before, _, ()) = changing(&app, |_, _| Ok((None, ()))).await?;
    match before {
        Some(s) => {
            let n = s.logins.len();
            let summary = format!(
                "Turned the built-in MQTT broker off and removed it: its {n} login{} and settings are deleted.",
                if n == 1 { "" } else { "s" }
            );
            v.audit(&app, "mqtt-broker-disabled", Some(&target("settings", None, KEY)), &summary).await?;
        }
        None => v.mark_audited(),
    }
    Ok(Json(json!({ "deleted": true })))
}

// ---- logins

/// A password: `smq_` and 256 random bits, URL-safe base64.
fn new_password() -> ApiResult<String> {
    use base64::Engine as _;
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| ApiError::server(format!("a password: {e}")))?;
    Ok(format!("{PASSWORD_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)))
}

fn sha256_hex(p: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(p.as_bytes()))
}

/// A user name from a login's name: lower case `a-z 0-9 -`, at most 32, made unique.
fn username_of(name: &str, taken: &[&str]) -> String {
    let mut u = String::new();
    for ch in name.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            u.push(ch);
        } else if !u.is_empty() && !u.ends_with('-') {
            u.push('-');
        }
        if u.len() >= 32 {
            break;
        }
    }
    let base = match u.trim_matches('-') {
        "" => "client".to_string(),
        b => b.to_string(),
    };
    let mut out = base.clone();
    let mut n = 2;
    while taken.contains(&out.as_str()) {
        out = format!("{base}-{n}");
        n += 1;
    }
    out
}

fn prefix_list(body: &JsonBody) -> ApiResult<Option<Vec<String>>> {
    match body.get("read") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => {
            let list: Option<Vec<String>> = a.iter().map(|x| x.as_str().map(str::to_string)).collect();
            list.map(Some).ok_or_else(|| ApiError::bad_input("read", "A list of topic prefixes."))
        }
        Some(_) => Err(ApiError::bad_input("read", "A list of topic prefixes.")),
    }
}

const PREFIX_RULE: &str = "A topic prefix is 1 to 64 characters of A-Z a-z 0-9 _ - /, not starting or ending with / (as Sentry USB takes it).";

/// `POST .../logins` `{ name, access: "bridge" | "read", prefix?, read?, confirm_password, code? }` -> `201 { login,
/// password }`: the password is shown this once.
async fn add_login(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Response> {
    body.only(&["name", "access", "prefix", "read", "confirm_password", "code"])?;
    v.every_car(EVERY_CAR)?;
    let name = body.req_str("name")?.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(ApiError::invalid("name", "1 to 64 characters."));
    }
    let access = body.req_str("access")?.to_string();
    if !["bridge", "read"].contains(&access.as_str()) {
        return Err(ApiError::invalid("access", "bridge or read."));
    }
    let prefix = body.str("prefix")?.map(str::to_string);
    let read = prefix_list(&body)?;
    if access == "read" && prefix.is_some() {
        return Err(ApiError::invalid("prefix", "A read-only login has `read`, a list of prefixes."));
    }
    if access == "bridge" && read.is_some() {
        return Err(ApiError::invalid("read", "A bridge login has one `prefix`."));
    }
    reconfirm(&app, &v, &body, &headers).await?;
    let password = new_password()?;
    let hash = sha256_hex(&password);
    let (_, after, id) = changing(&app, move |app, cur| {
        let Some(mut s) = cur else {
            return Err(ApiError::conflict("mqtt_broker_off", "Turn the built-in MQTT broker on first."));
        };
        if s.logins.len() >= MAX_LOGINS {
            return Err(ApiError::invalid("name", "At most 16 logins: remove one first."));
        }
        let mut l = StoredLogin { name, access: access.clone(), created_ms: app.now(), ..StoredLogin::default() };
        if access == "bridge" {
            let p = prefix.unwrap_or_else(|| BRIDGE_PREFIX.to_string());
            if !topic::valid_prefix(&p) {
                return Err(ApiError::invalid("prefix", PREFIX_RULE));
            }
            if topic::overlap(&p, OWN_PREFIX) {
                return Err(ApiError::invalid("prefix", "sentrymate is Sentry Mate's own: choose another prefix."));
            }
            if s.logins
                .iter()
                .any(|o| o.access == "bridge" && o.prefix.as_deref().is_some_and(|q| topic::overlap(q, &p)))
            {
                return Err(ApiError::invalid(
                    "prefix",
                    "Another bridge login publishes under this prefix: give each bridge its own (screenmate-2, ...).",
                ));
            }
            l.prefix = Some(p);
        } else {
            let list = read.unwrap_or_else(|| vec![BRIDGE_PREFIX.to_string(), OWN_PREFIX.to_string()]);
            if list.is_empty() || list.len() > MAX_READ || list.iter().any(|p| !topic::valid_prefix(p)) {
                return Err(ApiError::invalid("read", &format!("1 to {MAX_READ} prefixes. {PREFIX_RULE}")));
            }
            l.read = list;
        }
        s.next_id += 1;
        l.id = format!("b{}", s.next_id);
        let taken: Vec<&str> = s.logins.iter().map(|x| x.username.as_str()).collect();
        l.username = username_of(&l.name, &taken);
        l.password_sha256 = hash;
        let id = l.id.clone();
        s.logins.push(l);
        s.version += 1;
        Ok((Some(s), id))
    })
    .await?;
    let s = after.unwrap_or_default();
    let Some(l) = s.logins.iter().find(|l| l.id == id).cloned() else {
        return Err(ApiError::server("the new login is not there"));
    };
    let what = if l.access == "bridge" {
        format!("publish and read under {}", l.prefix.as_deref().unwrap_or(BRIDGE_PREFIX))
    } else {
        format!("read only under {}", l.read.join(", "))
    };
    let summary = format!("Added the MQTT broker login {} (user {}, {what}).", l.name, l.username);
    v.audit(&app, "mqtt-broker-login-added", Some(&format!("mqtt-broker:{}", l.id)), &summary).await?;
    let out = json!({ "login": login_json(&l, 0), "password": password, "version": s.version });
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// `POST .../logins/{id}/password` `{ confirm_password, code? }` -> `{ login, password }`: a new password, shown
/// once; the login's clients are disconnected (they sign in again with it).
async fn reset_login(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["confirm_password", "code"])?;
    v.every_car(EVERY_CAR)?;
    reconfirm(&app, &v, &body, &headers).await?;
    let password = new_password()?;
    let hash = sha256_hex(&password);
    let id2 = id.clone();
    let (_, after, ()) = changing(&app, move |_, cur| {
        let mut s = cur.ok_or_else(|| ApiError::not_found("no_such_login"))?;
        let l = s.logins.iter_mut().find(|l| l.id == id2).ok_or_else(|| ApiError::not_found("no_such_login"))?;
        l.password_sha256 = hash;
        s.version += 1;
        Ok((Some(s), ()))
    })
    .await?;
    let s = after.unwrap_or_default();
    let Some(l) = s.logins.iter().find(|l| l.id == id).cloned() else {
        return Err(ApiError::not_found("no_such_login"));
    };
    let summary = format!("Gave the MQTT broker login {} a new password; its clients were disconnected.", l.name);
    v.audit(&app, "mqtt-broker-login-reset", Some(&format!("mqtt-broker:{id}")), &summary).await?;
    Ok(Json(json!({ "login": login_json(&l, 0), "password": password, "version": s.version })))
}

/// `DELETE .../logins/{id}` `{ confirm_password, code? }`: removed; its clients are disconnected now and the retained
/// messages under a bridge login's prefix go.
async fn remove_login(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["confirm_password", "code"])?;
    v.every_car(EVERY_CAR)?;
    reconfirm(&app, &v, &body, &headers).await?;
    let id2 = id.clone();
    let (_, _, gone) = changing(&app, move |_, cur| {
        let mut s = cur.ok_or_else(|| ApiError::not_found("no_such_login"))?;
        let i = s.logins.iter().position(|l| l.id == id2).ok_or_else(|| ApiError::not_found("no_such_login"))?;
        let gone = s.logins.remove(i);
        s.version += 1;
        Ok((Some(s), gone))
    })
    .await?;
    let summary =
        format!("Removed the MQTT broker login {} (user {}): its clients were disconnected.", gone.name, gone.username);
    v.audit(&app, "mqtt-broker-login-removed", Some(&format!("mqtt-broker:{id}")), &summary).await?;
    Ok(Json(json!({ "deleted": true })))
}

// ---- elsewhere: the network list, the overview

/// The `/network` inbound row, once it was turned on (`None` before).
pub fn network_row(app: &AppState, s: Option<&Stored>) -> Option<Value> {
    let s = s?;
    let port = app.service::<super::mqtt::Network>().ok()?.web_port;
    Some(json!({ "purpose": "mqtt_broker", "port": port, "tls": true, "enabled": s.enabled }))
}

/// What happens on the broker, into its connection's list of what came in ([`model::feed`]: no password, ever).
fn feed_sink(app: &AppState) -> Arc<dyn Fn(Note) + Send + Sync> {
    let weak = app.downgrade();
    Arc::new(move |n: Note| {
        let Some(app) = weak.upgrade() else { return };
        let mut e = model::feed::Entry::new(app.now(), n.kind).ok(n.ok);
        if let Some(c) = n.code {
            e = e.code(c);
        }
        if let Some(l) = n.login {
            e = e.field("login", l);
        }
        if let Some(c) = n.client_id {
            e = e.field("client_id", c);
        }
        if let Some(ip) = n.ip {
            e = e.field("ip", ip.to_string());
        }
        if let Some(t) = n.topic {
            e = e.field("topic", t);
        }
        model::feed::push(CONNECTION, e);
    })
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

/// For `serve`: the broker made what the saved setting says (on a server that serves its data), what happens on it
/// into its list, and Sentry Mate's CAN topics published while it is on ([`topics::run`]). Once the data moved away it
/// turns the broker off and ends. Needs the engine and a [`BrokerService`] among the services (else it ends at once).
pub fn spawn(app: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (Ok(e), Ok(s)) = (app.service::<Engine>(), app.service::<BrokerService>()) else { return };
        let mut moved = app.service::<moving::old::Offer>().ok().map(|o| o.watch());
        if crate::moving::data_moved(&app) {
            s.apply(None, false);
            return;
        }
        let b = s.broker();
        b.set_clock(app.clock.clone());
        b.set_notes(feed_sink(&app));
        let e2 = e.clone();
        let stored = tokio::task::spawn_blocking(move || load(&e2)).await;
        match stored {
            Ok(Ok(st)) => s.apply(st.as_ref(), true),
            _ => tracing::warn!("the MQTT broker settings could not be read: the broker stays off"),
        }
        if s.applied().is_some_and(|x| x.enabled) {
            tracing::info!("built-in MQTT broker: on, MQTT over TLS on the web port");
        }
        tokio::select! {
            () = topics::run(app.downgrade(), e.clone(), s.clone()) => {}
            () = moved_away(&mut moved) => {}
        }
        s.apply(None, false);
        e.set_live_can_named([]);
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn user_names_and_car_prefixes_are_made_plain_and_unique() {
        assert_eq!(username_of("CAN Bridge", &[]), "can-bridge");
        assert_eq!(username_of("CAN Bridge", &["can-bridge"]), "can-bridge-2");
        assert_eq!(username_of("Ünïcode only!", &[]), "n-code-only");
        assert_eq!(username_of("???", &[]), "client");
        assert_eq!(default_prefix("Red Car", 1, &[]), "sentrymate/red-car");
        assert_eq!(default_prefix("Red Car", 1, &["sentrymate/red-car".into()]), "sentrymate/red-car-2");
        assert_eq!(default_prefix("🚗", 7, &[]), "sentrymate/c7");
        assert!(topic::valid_prefix(&default_prefix(&"x".repeat(100), 1, &[])));
    }

    #[test]
    fn passwords_are_long_and_random() {
        let a = new_password().unwrap();
        let b = new_password().unwrap();
        assert!(a.starts_with("smq_") && a.len() == 4 + 43 && a != b);
    }

    #[test]
    fn a_stored_login_is_the_brokers() {
        let l = StoredLogin {
            id: "b1".into(),
            username: "can-bridge".into(),
            password_sha256: sha256_hex("pw"),
            access: "bridge".into(),
            prefix: Some("screenmate".into()),
            ..StoredLogin::default()
        };
        let b = l.login().unwrap();
        assert_eq!(b.access, Access::Bridge { prefix: "screenmate".into() });
        assert_eq!(hex::encode(b.password_sha256), sha256_hex("pw"));
    }
}
