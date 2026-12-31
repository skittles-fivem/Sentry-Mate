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
//!   shown once; only its SHA-256 is kept. Access: `bridge` (publish and read under its prefix, `canbridge` by
//!   default: the CAN Bridge app) or `read` (read only under its prefixes, `sentrymate` by default: Sentry USB). A
//!   reader gets only the prefixes it lists: one car's prefix keeps it to that car.
//! - **Who made a login** is kept with it (`made_by`: the admin who added it or gave it its password now). When that
//!   account is gone or no longer an admin who sees every car, the login goes on working (a bridge in a car is never cut
//!   off by itself), the page says so (`maker_gone`) and a notice names it ([`notices`]). For a login made before this
//!   was kept it is read from the audit log at the next start ([`note_makers`]).
//! - **Car control's logins** (`kind: "carlink"`, one car's: docs/car-control.md, C.2) are made when a Pi is paired
//!   ([`crate::control::pairing`]), never here: this page lists them and refuses to change or remove them
//!   (`car_control_login`). What they may not do closes their connection, audited `car-link-refused` (at most once a
//!   minute a login). No prefix of another login or of a car is `sentrymate-cmd` or under it.
//! - **Sentry Mate's CAN topics** (`topics`): per car chosen, while its live stream is on, its CAN signals as the CAN
//!   Bridge publishes them, under the car's prefix ([`super::mqtt_broker_topics`]): any prefix (Sentry USB's rule),
//!   `sentrymate/<its name>` unless one is given (stepping around other prefixes and a reader's one-car prefix). No
//!   two prefixes of cars and bridges overlap (one within the other), so a bridge never publishes into a car's
//!   topics; none is `sentrymate` itself. A car's prefix changed: what it left retained under the old one is cleared
//!   (its status `offline`, then emptied).
//! - A server whose data moved away serves no MQTT (`main` hands the web port no broker, and [`spawn`] turns it off).

use super::mqtt_broker_topics as topics;
use crate::accounts_admin::{confirm_code, confirm_password};
use crate::broker::acl::{Access, is_cmd};
use crate::broker::{Broker, Limits, LinkNote, Login, Note, topic};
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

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
pub const BRIDGE_PREFIX: &str = "canbridge";
const PASSWORD_PREFIX: &str = "smq_";
/// Levels of a car's prefix at most: its topics (`<prefix>/json/<signal>`) stay within the broker's levels.
pub const CAR_PREFIX_LEVELS: usize = topic::MAX_LEVELS - 2;
const OWN_TAKEN: &str = "sentrymate itself holds every car's own prefix (sentrymate/<car>): choose another prefix.";
const CMD_TAKEN: &str = "sentrymate-cmd is kept for car control: choose another prefix.";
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
    /// Empty (an admin's login, as every one stored before car control), or [`CARLINK`].
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// A car-control login's car (`c1`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub car: Option<String>,
    /// `bridge` or `read` (`carlink` for a car-control login).
    pub access: String,
    /// A bridge's prefix.
    pub prefix: Option<String>,
    /// A reader's prefixes.
    pub read: Vec<String>,
    pub created_ms: u64,
    /// The account of the admin who added it, or who gave it the password it has now. `None`: stored before this was
    /// kept, and not looked for yet ([`note_makers`]), or car control's; an empty text: looked for and not known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub made_by: Option<String>,
    /// When `made_by` did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub made_by_ms: Option<u64>,
    /// A car-control login that may not sign in until its car is paired again (docs/car-control.md, B.4).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

/// The `kind` of a login car control made for a paired Pi.
pub const CARLINK: &str = "carlink";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TopicsSetting {
    pub enabled: bool,
    /// Car id (`c1`) -> its prefix.
    pub cars: BTreeMap<String, String>,
}

impl StoredLogin {
    /// Whether car control made it (for a paired Pi).
    pub fn is_carlink(&self) -> bool {
        self.kind == CARLINK
    }

    /// The account that made it and when, if that is known.
    fn maker(&self) -> Option<(&str, u64)> {
        let name = self.made_by.as_deref().filter(|n| !n.is_empty())?;
        Some((name, self.made_by_ms.unwrap_or(self.created_ms)))
    }

    /// What it may do. `None` for a kind this version does not know, or a car-control login without a car: it can't
    /// sign in (never taken for another kind).
    fn access(&self) -> Option<Access> {
        match self.kind.as_str() {
            "" if self.access == "bridge" => {
                Some(Access::Bridge { prefix: self.prefix.clone().unwrap_or_else(|| BRIDGE_PREFIX.to_string()) })
            }
            "" if self.access == CARLINK => None,
            "" => Some(Access::Read { prefixes: self.read.clone() }),
            CARLINK => {
                let car = self.car.clone().filter(|c| carlink::enc::is_car_slug(c))?;
                Some(Access::CarLink { car })
            }
            _ => None,
        }
    }

    fn login(&self) -> Option<Login> {
        if self.disabled {
            return None;
        }
        let mut h = [0u8; 32];
        hex::decode_to_slice(&self.password_sha256, &mut h).ok()?;
        Some(Login { id: self.id.clone(), username: self.username.clone(), password_sha256: h, access: self.access()? })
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
    /// Car control's logins left out of the running broker ([`BrokerService::hold_links`]).
    links_held: AtomicBool,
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
            links_held: AtomicBool::new(false),
        }
    }

    /// The broker, for the web port ([`crate::serve_with`]).
    pub fn broker(&self) -> Arc<Broker> {
        self.broker.clone()
    }

    /// Leaves car control's logins out of the running broker from the next [`BrokerService::apply`] on, whatever is
    /// stored, or lets them in again: at a start, until their pairings were checked ([`crate::control::pairing`]).
    /// Whether they were left out before.
    pub(crate) fn hold_links(&self, held: bool) -> bool {
        self.links_held.swap(held, Ordering::SeqCst)
    }

    /// Makes the broker what the setting says (its logins, on or off, the CAN topics' cars). `serving`: false on a
    /// server whose data moved away (off whatever the setting says).
    pub fn apply(&self, s: Option<&Stored>, serving: bool) {
        let held = self.links_held.load(Ordering::SeqCst);
        let logins = s.iter().flat_map(|s| &s.logins).filter(|l| !(held && l.is_carlink()));
        let logins: Vec<Login> = logins.filter_map(StoredLogin::login).collect();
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

pub(crate) fn save(e: &Engine, s: &Stored) -> ApiResult<()> {
    e.db().set_setting(KEY, serde_json::to_value(s)?).map_err(db_err("saving the MQTT broker settings"))
}

/// The admin's password again (and two-step code), off the async threads.
pub(crate) async fn reconfirm(app: &AppState, v: &Viewer, body: &JsonBody, headers: &HeaderMap) -> ApiResult<()> {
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
        apply_now(app, after.as_ref());
        Ok((before, after, r))
    })
    .await
}

/// The running broker made what was just saved (off on a server whose data moved away).
pub(crate) fn apply_now(app: &AppState, s: Option<&Stored>) {
    if let Ok(b) = svc(app) {
        b.apply(s, !crate::moving::data_moved(app));
    }
}

// ---- reading

/// Where a car's Pi reaches the broker: `mqtts://<host>:<web port>`, the host the first of the saved host names, else
/// of the certificate's, that another machine can dial (`None`: there is none).
pub(crate) fn pi_address(app: &AppState) -> Option<String> {
    let mut names = known_names(app, &super::certificate::running(app)?.0);
    names.retain(|n| dialable(n));
    let port = app.service::<super::mqtt::Network>().ok()?.web_port;
    Some(format!("mqtts://{}:{port}", host_of(&names)?))
}

/// The saved host names, then the certificate's (`names`): it may leave a name of the home network out, which an
/// address made here still has.
fn known_names(app: &AppState, names: &[String]) -> Vec<String> {
    let mut all = super::settings::saved_host_names(app);
    all.extend_from_slice(names);
    all
}

/// Whether a name is one host another machine can reach: no wildcard, not this machine to itself.
fn dialable(name: &str) -> bool {
    let n = name.trim_end_matches('.').to_ascii_lowercase();
    if let Ok(ip) = n.parse::<std::net::IpAddr>() {
        return !ip.to_canonical().is_loopback() && !ip.is_unspecified();
    }
    !(n.is_empty()
        || n.contains('*')
        || n.contains(char::is_whitespace)
        || n == "localhost"
        || n.ends_with(".localhost"))
}

/// The first name other than `localhost`, as a URL's host (an IPv6 address in brackets).
fn host_of(names: &[String]) -> Option<String> {
    let n = names.iter().find(|n| *n != "localhost").or(names.first())?;
    Some(if n.contains(':') { format!("[{n}]") } else { n.clone() })
}

/// Whether the account that made the login is no longer an admin who sees every car, or is gone (`None`: not known).
fn maker_gone(app: &AppState, l: &StoredLogin) -> Option<bool> {
    let (name, at) = l.maker()?;
    Some(crate::accounts_admin::maker_now(app, name, at).is_none_or(|a| a.cars.is_some()))
}

/// The logins the account `a` made that still work though they may no longer read the broker ([`maker_gone`]), as an
/// account's answer lists them. Blocking.
pub(crate) fn left_by(app: &AppState, a: &accounts::AccountView) -> Vec<Value> {
    let stored = app.service::<Engine>().ok().and_then(|e| load(&e).ok().flatten());
    let logins = stored.filter(|s| s.enabled).map(|s| s.logins).unwrap_or_default();
    let made = |l: &StoredLogin| l.maker().is_some_and(|(n, at)| n == a.name && a.created_ms <= at);
    logins
        .iter()
        .filter(|l| made(l) && maker_gone(app, l) == Some(true))
        .map(|l| json!({ "kind": "mqtt_login", "id": l.id, "name": l.name, "car": null }))
        .collect()
}

/// A notice while the broker is on with logins whose maker is gone ([`maker_gone`]), for an admin who sees every car.
/// Blocking.
pub(crate) fn notices(app: &AppState) -> Option<super::notices::Notice> {
    let e = app.service::<Engine>().ok()?;
    let s = load(&e).ok().flatten().filter(|s| s.enabled)?;
    let left: Vec<&StoredLogin> = s.logins.iter().filter(|l| maker_gone(app, l) == Some(true)).collect();
    if left.is_empty() {
        return None;
    }
    let names: Vec<String> =
        left.iter().map(|l| format!("{} (made by {})", l.name, l.maker().map_or("", |(n, _)| n))).collect();
    Some(super::notices::Notice {
        code: "mqtt_login_maker_gone",
        level: "warning",
        message: format!(
            "The built-in MQTT broker still lets in {}, though that account is no longer an admin who sees every car. \
             Give a login you use a new password, or remove it.",
            names.join(", ")
        ),
        since_ms: None,
        fix_link: Some("/settings/integrations#mqtt-broker".into()),
        detail: Some(json!({ "logins": left.iter().map(|l| l.id.as_str()).collect::<Vec<_>>() })),
    })
}

/// Who made the logins stored before that was kept (`made_by`), read once from the audit log: the newest entry of each
/// login's making or new password, not older than the login (the ids start again after the broker was removed). One with
/// no entry, or whose entry names no account, is kept as not known, so that it is looked for once. Nothing is written
/// when there is none to look for. Blocking.
pub fn note_makers(app: &AppState) -> ApiResult<()> {
    let _one = super::settings::CHANGES.lock().unwrap_or_else(|p| p.into_inner());
    let e = app.service::<Engine>()?;
    let Some(mut s) = load(&e)? else { return Ok(()) };
    let mut left: BTreeMap<String, u64> = BTreeMap::new();
    for l in s.logins.iter().filter(|l| l.kind.is_empty() && l.made_by.is_none()) {
        left.insert(format!("mqtt-broker:{}", l.id), l.created_ms);
    }
    let Some(oldest) = left.values().min().copied() else { return Ok(()) };
    let mut found: BTreeMap<String, (String, u64)> = BTreeMap::new();
    let mut cursor: Option<String> = None;
    'log: loop {
        let page = app.accounts.audit().list(accounts::audit::MAX_PAGE, cursor.as_deref())?;
        for x in page.entries {
            if x.t_ms < oldest || left.is_empty() {
                break 'log;
            }
            if !matches!(x.action.as_str(), "mqtt-broker-login-added" | "mqtt-broker-login-reset") {
                continue;
            }
            let Some(t) = crate::ctx::split_details(&x.details).0 else { continue };
            if left.get(&t).is_some_and(|made| x.t_ms >= *made) {
                left.remove(&t);
                found.insert(t, (x.account.unwrap_or_default(), x.t_ms));
            }
        }
        match page.next {
            Some(n) => cursor = Some(n),
            None => break,
        }
    }
    for l in s.logins.iter_mut().filter(|l| l.kind.is_empty() && l.made_by.is_none()) {
        match found.remove(&format!("mqtt-broker:{}", l.id)) {
            Some((name, at)) => (l.made_by, l.made_by_ms) = (Some(name), Some(at)),
            None => l.made_by = Some(String::new()),
        }
    }
    // (stopping: left for the next start)
    let Some(_writer) = e.hold_writer() else { return Ok(()) };
    // (the version stays: nothing an admin set changed, and a page open meanwhile may still save)
    save(&e, &s)
}

fn login_json(app: &AppState, l: &StoredLogin, connected: usize) -> Value {
    json!({
        "id": l.id, "name": l.name, "username": l.username, "access": l.access,
        "kind": Some(&l.kind).filter(|k| !k.is_empty()), "car": l.car, "disabled": l.disabled,
        "prefix": if l.access == "bridge" { l.prefix.clone() } else { None },
        "read": if l.access == "read" { l.read.clone() } else { Vec::new() },
        "created_ms": l.created_ms, "connected": connected,
        "made_by": l.maker().map(|(n, _)| n), "maker_gone": maker_gone(app, l),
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
    let host = host_of(&known_names(app, &names));
    let addr = |scheme: &str| host.as_ref().zip(port).map(|(h, p)| format!("{scheme}://{h}:{p}"));
    let empty = Stored::default();
    let st = s.unwrap_or(&empty);
    let logins: Vec<Value> = st
        .logins
        .iter()
        .map(|l| login_json(app, l, status.clients.iter().filter(|c| c.login == l.id).count()))
        .collect();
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
    // the cars' own prefixes first (what Sentry USB reads from Sentry Mate), then the bridges'
    let mut prefixes: Vec<String> = st.topics.cars.values().cloned().collect();
    prefixes.extend(st.logins.iter().filter_map(|l| l.prefix.clone().filter(|_| l.access == "bridge")));
    // Sentry USB's prefix: the first its read-only login may read (a bridge's prefix outside the reader's would be
    // refused at its SUBSCRIBE: pasted, it would never connect), and the others it may read
    let reader = st.logins.iter().find(|l| l.access == "read");
    let readable = |p: &str| reader.is_some_and(|r| r.read.iter().any(|x| topic::name_within(p, x)));
    let usb_prefixes: Vec<String> = match reader {
        Some(_) => prefixes.iter().filter(|p| readable(p)).cloned().collect(),
        None => prefixes.clone(),
    };
    let usb_prefix = usb_prefixes.first().or(prefixes.first()).cloned().unwrap_or_else(|| OWN_PREFIX.to_string());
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

/// Whether a car's prefix may be `p` (Sentry USB's rule, within [`CAR_PREFIX_LEVELS`], not `sentrymate` itself): why
/// not, if not.
pub fn car_prefix_problem(p: &str) -> Option<&'static str> {
    if !topic::valid_prefix(p) || p.split('/').count() > CAR_PREFIX_LEVELS {
        return Some(
            "A car's prefix is 1 to 64 characters of A-Z a-z 0-9 _ - /, not starting or ending with /, at most 14 levels (as Sentry USB takes it).",
        );
    }
    if is_cmd(p) {
        return Some(CMD_TAKEN);
    }
    (p == OWN_PREFIX).then_some(OWN_TAKEN)
}

/// The bridge logins' prefixes: `(login name, prefix)`.
fn bridge_prefixes(logins: &[StoredLogin]) -> Vec<(String, String)> {
    logins
        .iter()
        .filter(|l| l.access == "bridge")
        .map(|l| (l.name.clone(), l.prefix.clone().unwrap_or_else(|| BRIDGE_PREFIX.to_string())))
        .collect()
}

/// The prefixes read-only logins list under `sentrymate/` (one car's, as an admin gives a reader to keep it to that
/// car): a new car's default prefix steps around them, so a reader kept to one car is never handed another by
/// default. A reader of `sentrymate` itself reads every default prefix by design and is not stepped around.
fn reader_prefixes_below_own(logins: &[StoredLogin]) -> Vec<String> {
    logins
        .iter()
        .filter(|l| l.access == "read")
        .flat_map(|l| l.read.iter())
        .filter(|q| q.as_str() != OWN_PREFIX && topic::name_within(q, OWN_PREFIX))
        .cloned()
        .collect()
}

fn topics_of(app: &AppState, body: &Value, cur: &TopicsSetting, logins: &[StoredLogin]) -> ApiResult<TopicsSetting> {
    let bridges = bridge_prefixes(logins);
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
            if out.contains_key(&id) {
                return Err(ApiError::invalid("topics.cars", "Each car once."));
            }
            let prefix = match given.or_else(|| cur.cars.get(&id).cloned()) {
                Some(p) => {
                    let p = p.trim().to_string();
                    if let Some(why) = car_prefix_problem(&p) {
                        return Err(ApiError::invalid("topics.cars", why));
                    }
                    if let Some((other, q)) = out.iter().find(|(_, q)| topic::overlap(q, &p)) {
                        let name = ids::parse_car(other).map_or_else(|| other.clone(), |c| app.car_name(c));
                        return Err(ApiError::invalid(
                            "topics.cars",
                            &format!("{name} is under {q}: two cars' prefixes never overlap (one within the other)."),
                        ));
                    }
                    if let Some((login, q)) = bridges.iter().find(|(_, q)| topic::overlap(q, &p)) {
                        return Err(ApiError::invalid(
                            "topics.cars",
                            &format!("The bridge login {login} publishes under {q}: choose a prefix outside it."),
                        ));
                    }
                    p
                }
                None => {
                    let mut taken: Vec<String> = out.values().cloned().collect();
                    taken.extend(bridges.iter().map(|(_, q)| q.clone()));
                    taken.extend(reader_prefixes_below_own(logins));
                    default_prefix(&app.car_name(car), car, &taken)
                }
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
            s.topics = topics_of(app, t, &s.topics, &s.logins)?;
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

/// `409` while a Sentry USB of a car is paired, or being paired, and the admin was not `told` that its login goes too.
fn refuse_if_paired(app: &AppState, told: bool) -> ApiResult<()> {
    if told || !crate::control::pairing::pins_certificate(app)? {
        return Ok(());
    }
    Err(ApiError::conflict(
        "paired_pis",
        "A car's Sentry USB is paired over this broker. Without it no command and no schedule reaches the car, and it has \
         to be paired again afterwards.",
    ))
}

/// `DELETE /integrations/mqtt-broker` `{ confirm_password, code?, paired_pis? }`: off, its logins and settings removed
/// (nothing of it is left stored).
async fn remove(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["confirm_password", "code", "paired_pis"])?;
    let told = body.bool("paired_pis")?.unwrap_or(false);
    v.every_car(EVERY_CAR)?;
    // (first, so that a two-step code is not used up on a change that is not made)
    app.blocking(move |app| refuse_if_paired(app, told)).await?;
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
pub(crate) fn new_password() -> ApiResult<String> {
    use base64::Engine as _;
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| ApiError::server(format!("a password: {e}")))?;
    Ok(format!("{PASSWORD_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)))
}

pub(crate) fn sha256_hex(p: &str) -> String {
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
    let by = v.name().to_string();
    let (_, after, id) = changing(&app, move |app, cur| {
        let Some(mut s) = cur else {
            return Err(ApiError::conflict("mqtt_broker_off", "Turn the built-in MQTT broker on first."));
        };
        if s.logins.len() >= MAX_LOGINS {
            return Err(ApiError::invalid("name", "At most 16 logins: remove one first."));
        }
        let now = app.now();
        let mut l = StoredLogin {
            name,
            access: access.clone(),
            created_ms: now,
            made_by: Some(by),
            made_by_ms: Some(now),
            ..StoredLogin::default()
        };
        if access == "bridge" {
            let p = prefix.unwrap_or_else(|| BRIDGE_PREFIX.to_string());
            if !topic::valid_prefix(&p) {
                return Err(ApiError::invalid("prefix", PREFIX_RULE));
            }
            if p == OWN_PREFIX {
                return Err(ApiError::invalid("prefix", OWN_TAKEN));
            }
            if is_cmd(&p) {
                return Err(ApiError::invalid("prefix", CMD_TAKEN));
            }
            // (never into a car's topics: Sentry Mate publishes them)
            if let Some((car, q)) = s.topics.cars.iter().find(|(_, q)| topic::overlap(q, &p)) {
                let name = ids::parse_car(car).map_or_else(|| car.clone(), |c| app.car_name(c));
                return Err(ApiError::invalid(
                    "prefix",
                    &format!("Sentry Mate publishes {name}'s CAN topics under {q}: choose a prefix outside it."),
                ));
            }
            if s.logins
                .iter()
                .any(|o| o.access == "bridge" && o.prefix.as_deref().is_some_and(|q| topic::overlap(q, &p)))
            {
                return Err(ApiError::invalid(
                    "prefix",
                    "Another bridge login publishes under this prefix: give each bridge its own (canbridge-2, ...).",
                ));
            }
            l.prefix = Some(p);
        } else {
            let list = read.unwrap_or_else(|| vec![OWN_PREFIX.to_string()]);
            if list.is_empty() || list.len() > MAX_READ || list.iter().any(|p| !topic::valid_prefix(p)) {
                return Err(ApiError::invalid("read", &format!("1 to {MAX_READ} prefixes. {PREFIX_RULE}")));
            }
            if list.iter().any(|p| is_cmd(p)) {
                return Err(ApiError::invalid("read", CMD_TAKEN));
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
    let out = json!({ "login": login_json(&app, &l, 0), "password": password, "version": s.version });
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// Car control's own login: changed and removed where the Pi is paired, not here.
fn not_carlink(l: &StoredLogin) -> ApiResult<()> {
    if l.is_carlink() {
        return Err(ApiError::conflict(
            "car_control_login",
            "Car control made this login for a paired Sentry USB: it is changed and removed there, not here.",
        ));
    }
    Ok(())
}

/// A login just made, with its password: to be shown once, never logged (no `Debug`).
pub struct NewLogin {
    pub id: String,
    pub username: String,
    pub password: String,
}

/// `409 mqtt_broker_off`: a pairing needs the broker on.
pub(crate) fn broker_on(s: Option<&Stored>) -> ApiResult<()> {
    match s {
        Some(s) if s.enabled => Ok(()),
        _ => Err(ApiError::conflict("mqtt_broker_off", "Turn the built-in MQTT broker on first.")),
    }
}

/// Car control's login for a car's Pi (docs/car-control.md, B.2), added to `s`: user name `carlink-<car>-<8 hex>`,
/// access to the car's own control topics only. The caller ([`crate::control::pairing`]) asked for the password again,
/// saves `s`, removes the car's older login and writes the audit entry.
pub(crate) fn carlink_login(app: &AppState, s: &mut Stored, car: CarId) -> ApiResult<NewLogin> {
    let slug = ids::car(car);
    broker_on(Some(s))?;
    if !carlink::enc::is_car_slug(&slug) || !app.car_exists(car) {
        return Err(ApiError::not_found("no_such_car"));
    }
    // (this car's older one goes once the new one is paired: it takes no second place)
    if s.logins.iter().filter(|l| !(l.is_carlink() && l.car.as_ref() == Some(&slug))).count() >= MAX_LOGINS {
        return Err(ApiError::conflict(
            "too_many_logins",
            "The built-in MQTT broker has 16 logins already: remove one first.",
        ));
    }
    let password = new_password()?;
    let username = loop {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).map_err(|e| ApiError::server(format!("a user name: {e}")))?;
        let u = format!("{CARLINK}-{slug}-{}", hex::encode(b));
        if s.logins.iter().all(|l| l.username != u) {
            break u;
        }
    };
    s.next_id += 1;
    let id = format!("b{}", s.next_id);
    s.logins.push(StoredLogin {
        id: id.clone(),
        name: format!("Car control: {}", app.car_name(car)).chars().take(64).collect(),
        username: username.clone(),
        password_sha256: sha256_hex(&password),
        kind: CARLINK.to_string(),
        car: Some(slug),
        access: CARLINK.to_string(),
        created_ms: app.now(),
        ..StoredLogin::default()
    });
    Ok(NewLogin { id, username, password })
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
    let by = v.name().to_string();
    let (_, after, ()) = changing(&app, move |app, cur| {
        let mut s = cur.ok_or_else(|| ApiError::not_found("no_such_login"))?;
        let l = s.logins.iter_mut().find(|l| l.id == id2).ok_or_else(|| ApiError::not_found("no_such_login"))?;
        not_carlink(l)?;
        l.password_sha256 = hash;
        // (the old password works no more: the login is this admin's now)
        (l.made_by, l.made_by_ms) = (Some(by), Some(app.now()));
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
    Ok(Json(json!({ "login": login_json(&app, &l, 0), "password": password, "version": s.version })))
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
        not_carlink(&s.logins[i])?;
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

/// A car-control login's refusals are audited this far apart at least.
const LINK_REFUSED_EVERY: Duration = Duration::from_secs(60);

/// The audit entry of a car's control link that was closed for what its login may not do (`car-link-refused`).
fn audit_link_refused(app: AppState, n: &Note, link: &LinkNote) {
    let what = if n.kind == "publish_refused" { "publish on" } else { "subscribe to" };
    // (the topic is whatever the client sent)
    let topic: String = n.topic.as_deref().unwrap_or_default().chars().take(120).collect();
    let (ip, login, car) = (n.ip, n.login.clone().unwrap_or_default(), link.car.clone());
    tokio::spawn(async move {
        let wrote = app
            .blocking_writes(move |app| {
                let name = ids::parse_car(&car).map_or_else(|| car.clone(), |c| app.car_name(c));
                let summary = format!(
                    "Closed the car-control connection of {name}: its login {login} tried to {what} {topic}, which it may not."
                );
                let details = crate::ctx::audit_details(Some(&format!("car:{car}")), &summary);
                Ok(app.accounts.audit().record(None, ip, "car-link-refused", &details)?)
            })
            .await;
        if let Err(e) = wrote {
            tracing::warn!("a refused car-control connection could not be written to the audit log: {e:?}");
        }
    });
}

/// What happens on the broker, into its connection's list of what came in ([`model::feed`]: no password, ever); a
/// refusal of a car's control link into the audit log too.
fn feed_sink(app: &AppState) -> Arc<dyn Fn(Note) + Send + Sync> {
    let weak = app.downgrade();
    let audited: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());
    Arc::new(move |n: Note| {
        let Some(app) = weak.upgrade() else { return };
        app.control.note(app.now(), &n);
        if let Some(link) = n.link.as_ref().filter(|_| matches!(n.kind, "publish_refused" | "subscribe_refused")) {
            let now = Instant::now();
            let mut last = audited.lock().unwrap_or_else(|p| p.into_inner());
            last.retain(|_, at| now.duration_since(*at) < LINK_REFUSED_EVERY);
            let due = !last.contains_key(&link.login_id);
            if due {
                last.insert(link.login_id.clone(), now);
            }
            drop(last);
            if due {
                audit_link_refused(app.clone(), &n, link);
            }
        }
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
        // (before anybody is let in: nothing a car's Sentry USB sends is missed)
        let from_pis = crate::control::service::begin(&app, &b);
        // (a login of a car this server no longer has the command key for is turned off before it could sign in; while
        // that can't be told, car control's logins are left out)
        s.hold_links(true);
        crate::control::pairing::at_start(&app).await;
        // (under the settings' lock: a change made meanwhile is never put back)
        let (e2, s2, app2) = (e.clone(), s.clone(), app.clone());
        let applied = tokio::task::spawn_blocking(move || {
            if let Err(err) = note_makers(&app2) {
                tracing::warn!("who made the MQTT broker's logins could not be read from the audit log: {err:?}");
            }
            let _one = super::settings::CHANGES.lock().unwrap_or_else(|p| p.into_inner());
            load(&e2).map(|st| s2.apply(st.as_ref(), true))
        });
        if !matches!(applied.await, Ok(Ok(()))) {
            tracing::warn!("the MQTT broker settings could not be read: the broker stays off");
        }
        if s.applied().is_some_and(|x| x.enabled) {
            tracing::info!("built-in MQTT broker: on, MQTT over TLS on the web port");
        }
        tokio::select! {
            () = topics::run(app.downgrade(), e.clone(), s.clone()) => {}
            () = crate::control::service::run(app.downgrade(), from_pis) => {}
            () = crate::control::ready::run(app.downgrade()) => {}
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
        // a bridge's prefix (or one under it) is taken too
        let taken = ["sentrymate/red-car/x".to_string(), "sentrymate/red-car-2".to_string()];
        assert_eq!(default_prefix("Red Car", 1, &taken), "sentrymate/red-car-3");
    }

    #[test]
    fn a_new_cars_default_steps_around_a_readers_one_car_prefix() {
        let logins = [
            StoredLogin {
                name: "R1".into(),
                access: "read".into(),
                read: vec!["sentrymate/red-car".into()],
                ..Default::default()
            },
            StoredLogin {
                name: "All".into(),
                access: "read".into(),
                read: vec!["sentrymate".into(), "garage".into()],
                ..Default::default()
            },
            StoredLogin {
                name: "B".into(),
                access: "bridge".into(),
                prefix: Some("sentrymate/x".into()),
                ..Default::default()
            },
        ];
        // only the one-car prefix: `sentrymate` reads every default, `garage` is outside them, a bridge is no reader
        assert_eq!(reader_prefixes_below_own(&logins), vec!["sentrymate/red-car".to_string()]);
        assert_eq!(default_prefix("Red Car", 1, &reader_prefixes_below_own(&logins)), "sentrymate/red-car-2");
    }

    #[test]
    fn a_cars_prefix_is_any_valid_prefix_but_sentrymate_itself() {
        let deep = "a/".repeat(13) + "a";
        for ok in ["sentrymate/red-car", "garage/red", "home_a/cars/one-1", "x", &deep] {
            assert_eq!(car_prefix_problem(ok), None, "{ok}");
        }
        let too_deep = "a/".repeat(14) + "a";
        for bad in [
            "",
            "sentrymate",
            "sentrymate-cmd",
            "sentrymate-cmd/c1",
            "/a",
            "a/",
            "a//b",
            "a+b",
            "a/#",
            "$SYS",
            "a b",
            &"x".repeat(65),
            &too_deep,
        ] {
            assert!(car_prefix_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn a_pi_is_given_a_name_it_can_dial() {
        for ok in ["nas.example", "nas", "192.0.2.7", "2001:db8::7"] {
            assert!(dialable(ok), "{ok}");
        }
        for bad in [
            "localhost",
            "LOCALHOST.",
            "a.localhost",
            "*.example.com",
            "127.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "0.0.0.0",
            "::",
            "a b",
            "",
        ] {
            assert!(!dialable(bad), "{bad}");
        }
    }

    #[test]
    fn a_bridge_without_a_stored_prefix_has_the_default() {
        let logins = [
            StoredLogin { name: "A".into(), access: "bridge".into(), ..StoredLogin::default() },
            StoredLogin { name: "B".into(), access: "bridge".into(), prefix: Some("x/y".into()), ..Default::default() },
            StoredLogin { name: "R".into(), access: "read".into(), read: vec!["z".into()], ..Default::default() },
        ];
        assert_eq!(
            bridge_prefixes(&logins),
            vec![("A".to_string(), BRIDGE_PREFIX.to_string()), ("B".to_string(), "x/y".to_string())]
        );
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

    #[test]
    fn settings_stored_before_car_control_load_and_are_kept_as_they_were() {
        let old = json!({
            "version": 4, "enabled": true, "enabled_ms": 5, "next_id": 2,
            "logins": [
                { "id": "b1", "name": "CAN Bridge", "username": "can-bridge", "password_sha256": sha256_hex("a"),
                  "access": "bridge", "prefix": "canbridge", "read": [], "created_ms": 6 },
                { "id": "b2", "name": "Sentry USB", "username": "sentry-usb", "password_sha256": sha256_hex("b"),
                  "access": "read", "prefix": null, "read": ["sentrymate"], "created_ms": 7 },
            ],
            "topics": { "enabled": true, "cars": { "c1": "sentrymate/red-car" } },
        });
        let s: Stored = serde_json::from_value(old.clone()).unwrap();
        assert!(s.logins.iter().all(|l| l.kind.is_empty() && l.car.is_none() && !l.is_carlink()));
        assert_eq!(s.logins[0].login().unwrap().access, Access::Bridge { prefix: "canbridge".into() });
        assert_eq!(s.logins[1].login().unwrap().access, Access::Read { prefixes: vec!["sentrymate".into()] });
        assert_eq!(serde_json::to_value(&s).unwrap(), old, "written back the same: an older version reads it too");
    }

    #[test]
    fn a_car_control_login_is_its_cars_link_or_nothing() {
        let l = |kind: &str, access: &str, car: Option<&str>| StoredLogin {
            id: "b3".into(),
            username: "carlink-c1-0a1b2c3d".into(),
            password_sha256: sha256_hex("pw"),
            kind: kind.into(),
            access: access.into(),
            car: car.map(str::to_string),
            ..StoredLogin::default()
        };
        let a = l(CARLINK, CARLINK, Some("c1"));
        assert_eq!(a.login().unwrap().access, Access::CarLink { car: "c1".into() });
        let back: StoredLogin = serde_json::from_value(serde_json::to_value(&a).unwrap()).unwrap();
        assert_eq!(back, a);
        for (kind, access, car) in [
            (CARLINK, CARLINK, None),
            (CARLINK, CARLINK, Some("c1/#")),
            (CARLINK, CARLINK, Some("c01")),
            ("", CARLINK, Some("c1")),
            ("something-newer", "read", None),
        ] {
            assert_eq!(l(kind, access, car).login(), None, "{kind} {access} {car:?}: can't sign in");
        }
    }
}
