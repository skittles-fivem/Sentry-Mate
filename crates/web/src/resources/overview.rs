//! The connections overview, for admins: `GET /api/v1/integrations/overview` (docs/ui-api.md, "Integrations:
//! Overview"). Every connection the server keeps on one page: is it live, when it last worked, how busy it is and
//! what went wrong.
//!
//! Built from what the server already keeps: each input's own status (the [`tesla`], [`teslafi`] and [`tmlocal`]
//! services), the MQTT publisher's counters, the release check, and each car's
//! upload record (the engine's car meta: logs worked on, logs left out, when the newest arrived) with its CAN Bridge's
//! last contact (the last request the upload server accepted from it, see `ingest::contacts`: a CAN Bridge row's
//! `last_ok_ms` and whether it is live). On top of that, the [`Tracker`] keeps small hourly counters per connection
//! (count, ok, errors, 168 hours) and a log of problems (a connection going to `problem` and leaving it).
//!
//! **Where the counters come from.** Nothing in the inputs had to change: each time the overview is built (an answer,
//! or the server's upkeep every minute, [`upkeep`]), the counters the inputs already keep are read and what grew
//! since the last look is added to the current hour ([`Reading`]): the Tesla and TeslaFi polls of the day (and a new
//! `last_error` as an error), the local TeslaMate's MQTT messages of the day and its catch-ups (a new
//! `last_sync_ms`, a new error), the MQTT publisher's deliveries, the release check's checks, and each car's logs
//! (logs left out as errors). The first look after a start only takes the numbers in, so nothing is counted
//! twice. Something the server counts itself can also add straight to them ([`Tracker::record`]).
//!
//! **A CAN Bridge's tries are counted in the hour they happened.** The upload server counts each log that arrives
//! whole in the hour it arrived (`ingest::Contacts::arrivals`, kept 7 days and saved with the contacts), and each look
//! sets the hours of the row's counters to those (a look again, or after a restart, changes nothing). So a day of logs
//! that the engine works through later (after a stop, or a car that uploads a backlog) is no lump in the hour it was
//! worked on, and the 24 hour chart shows when the logs came. The logs left out are the errors; the server does not
//! know when each arrived, so each look puts the ones it found on the newest hours (up to now) with logs that are not
//! errors yet, and the tries stay the logs that arrived (tries, ok and errors add up over any span). Errors with no
//! arrival to blame add tries of their own, in the hour they were found, kept apart from the arrivals so logs that
//! arrive in that hour later stack on top of them: errors with no log of the week to blame, and errors beyond the
//! growth of the logs worked on (a log decoded before and left out now, after a key change, a repair or a rehome, is no
//! log that arrived, so it never turns the good uploads of the hours before red). A Sentry Six import is no arrival the
//! server counts, so its errors cannot be told from logs left out later and are put on the arrival hours. The kinds of
//! those errors go to the same hours as the errors, so an hour's errors and its kinds match over any span. (Without
//! upload tokens, the logs worked on are the tries, as the other connections' counters grow.) The
//! looks are not left to the pages: the server's upkeep makes one every minute ([`upkeep`]) whether a page is open or
//! not. A car marked sold has no row (nothing to say about a car that is not in use); its counters age out as any do.
//!
//! **Kept** in memory, at most [`HOURS`] hours for at most [`MAX_CONNECTIONS`] connections and at most
//! [`MAX_PROBLEMS`] problems (older ones dropped), and saved sealed with the vault in the web folder ([`FILE`]) every
//! [`SAVE_EVERY_MS`] and on a clean stop ([`flush`]). A file that is missing or does not open starts them empty.
//!
//! **New inputs** appear on their own: the list is built by going through [`Input::ALL`] with a `match` on every
//! input, and through [`Other::ALL`] for the connections that are not inputs, so a new one does not compile until it
//! has its rows. The Wall Connectors (an input, but no car's: not in [`Input::ALL`]) have a row each after them.

use super::mqtt::{self as mqtt_res, Publisher};
use super::release::CheckState;
use super::tesla::TeslaService;
use super::teslafi::TeslafiService;
use super::teslamate_local::TeslamateLocalService;
use crate::ctx::{Admin, JsonBody};
use crate::{ApiError, ApiResult, AppState, ids};
use axum::extract::{Path as UrlPath, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use engine::Engine;
use model::{CarId, Input};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use vault::Vault;

/// Hours of counters kept per connection (7 days).
pub const HOURS: u64 = 168;
/// Connections with counters at most.
pub const MAX_CONNECTIONS: usize = 512;
/// Problems kept at most.
pub const MAX_PROBLEMS: usize = 500;
/// How often the counters and problems are saved (and on a clean stop).
pub const SAVE_EVERY_MS: u64 = 5 * 60_000;
/// Their file, in the web folder (sealed).
pub const FILE: &str = "overview.sealed";
pub(crate) const LABEL: &str = "web/overview";
/// Ids of connections an older server listed (the online map tiles, the address lookup) and this one does not; what
/// the file holds of them is dropped as it is read.
const RETIRED: [&str; 2] = ["tiles", "geocoding"];
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;
const WEEK_MS: u64 = HOURS * HOUR_MS;
/// A CAN Bridge whose last contact is this recent is live; up to [`SMO_QUIET_MS`] it is parked (idle).
const SMO_LIVE_MS: u64 = 6 * HOUR_MS;
/// No contact for longer than this: a problem (the same day as the fleet's `upload_silence`).
const SMO_QUIET_MS: u64 = DAY_MS;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/integrations/overview", get(overview))
        .route("/api/v1/integrations/overview/{connection}/clear", post(clear))
}

async fn overview(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    let day = Today::of(&app, &v);
    app.blocking_reads(move |app| Ok(Json(shown_to(&v, build_for(app, &day))))).await
}

/// `POST /integrations/overview/{connection}/clear` (no body): the counters of one connection start again from now (the
/// answer is the overview as `GET` gives it). An admin who sees every car may clear any row; an admin of some cars only
/// the CAN Bridge rows of their cars, and any other row they may not see is `404 no_such_connection` (as one that does
/// not exist), the release check, which they see, `403 not_allowed`. Audited (`connection-counters-cleared`).
async fn clear(
    State(app): State<AppState>,
    Admin(v): Admin,
    UrlPath(id): UrlPath<String>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&[])?;
    let day = Today::of(&app, &v);
    let v2 = v.clone();
    let id2 = id.clone();
    let done = app
        .blocking(move |app| {
            let now = app.now();
            // (this look takes in what the sources counted until now, so none of it lands after the clear)
            let rows = collect(app, now);
            let Some(r) = rows.iter().find(|r| r.id == id2) else {
                return Err(ApiError::not_found("no_such_connection"));
            };
            if !v2.sees_every_car() {
                let own = r.kind == Kind::Smo && r.car.is_some_and(|c| v2.sees(c));
                match (own, r.kind) {
                    (true, _) => {}
                    (false, Kind::ReleaseCheck) => {
                        return Err(ApiError::new(
                            403,
                            "not_allowed",
                            "Only an admin who sees every car may clear this connection's counters.",
                        ));
                    }
                    _ => return Err(ApiError::not_found("no_such_connection")),
                }
            }
            app.overview.clear(r, now);
            // saved at once: a clear must survive a restart that comes before the next scheduled save
            if let Err(e) = app.overview.save(now) {
                tracing::warn!("connections overview: not saved: {e}");
            }
            Ok((r.label.clone(), r.car))
        })
        .await?;
    let (label, car) = done;
    let target = crate::ctx::target_of_car(&format!("connection:{id}"), car);
    v.audit(
        &app,
        "connection-counters-cleared",
        Some(&target),
        &format!("Cleared the counters of {label}: its tries, errors and hourly counts start again from now."),
    )
    .await?;
    app.blocking_reads(move |app| Ok(Json(shown_to(&v, build_for(app, &day))))).await
}

/// The overview as `v` may see it. An admin who sees every car: all of it. An admin of some cars: the CAN Bridge
/// rows of their cars and the connections about no car (the release check), with their problems and totals; nothing of the Tesla, TeslaFi, local TeslaMate, Wall Connector or MQTT
/// connections (their accounts, counts, errors and pace are of every car they read or publish) nor of another car's
/// bridge. (The live `connections` event is only for admins who see every car: [`crate::live`].)
pub fn shown_to(v: &crate::Viewer, all: Value) -> Value {
    if v.sees_every_car() {
        return all;
    }
    shown_for(|car| v.sees(car), all)
}

/// The overview as an admin of some cars may see it, `sees` saying which cars ([`shown_to`]; the live
/// `connections` event sends it filtered the same way).
pub fn shown_for(sees: impl Fn(CarId) -> bool, mut all: Value) -> Value {
    let keep = |c: &Value| match c["kind"].as_str() {
        Some("release_check") => true,
        Some("smo") => c["car"].as_str().and_then(ids::parse_car).is_some_and(&sees),
        _ => false,
    };
    let conns: Vec<Value> =
        all["connections"].as_array().map(|a| a.iter().filter(|c| keep(c)).cloned().collect()).unwrap_or_default();
    let kept: std::collections::HashSet<String> =
        conns.iter().filter_map(|c| c["id"].as_str().map(str::to_string)).collect();
    let mut totals: BTreeMap<&str, u64> = Status::ALL.iter().map(|s| (s.word(), 0)).collect();
    for c in &conns {
        if let Some(t) = c["status"].as_str().and_then(|w| totals.get_mut(w)) {
            *t += 1;
        }
    }
    let problems: Vec<Value> = all["problems"]
        .as_array()
        .map(|a| a.iter().filter(|p| p["connection"].as_str().is_some_and(|c| kept.contains(c))).cloned().collect())
        .unwrap_or_default();
    all["connections"] = Value::Array(conns);
    all["problems"] = Value::Array(problems);
    all["totals"] = json!(totals);
    all
}

/// The server's upkeep (every minute, off the async threads): the counters read, the problems looked at, and the
/// file saved when it is due.
pub fn upkeep(app: &AppState) {
    let now = app.now();
    let _ = collect(app, now);
    if let Err(e) = app.overview.save_if_due(now) {
        tracing::warn!("connections overview: not saved: {e}");
    }
}

/// Saves the counters and problems now (a clean stop).
pub fn flush(app: &AppState) {
    if let Err(e) = app.overview.save(app.now()) {
        tracing::warn!("connections overview: not saved: {e}");
    }
}

// ---------------------------------------------------------------- the connections

/// What a connection is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Smo,
    Tesla,
    Teslafi,
    TeslamateMqtt,
    TeslamateDb,
    WallConnector,
    Mqtt,
    MqttBroker,
    ReleaseCheck,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Smo => "smo",
            Kind::Tesla => "tesla",
            Kind::Teslafi => "teslafi",
            Kind::TeslamateMqtt => "teslamate_mqtt",
            Kind::TeslamateDb => "teslamate_db",
            Kind::WallConnector => "wall_connector",
            Kind::Mqtt => "mqtt",
            Kind::MqttBroker => "mqtt_broker",
            Kind::ReleaseCheck => "release_check",
        }
    }
}

/// The connections that are not inputs, in the overview's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Other {
    /// The MQTT broker the server publishes to.
    Mqtt,
    /// The built-in MQTT broker (a row once it was turned on).
    MqttBroker,
    /// The daily release check.
    ReleaseCheck,
}

impl Other {
    pub const ALL: [Other; 3] = [Other::Mqtt, Other::MqttBroker, Other::ReleaseCheck];

    /// Its connection id (one connection each).
    pub fn id(self) -> &'static str {
        self.kind().word()
    }

    pub fn kind(self) -> Kind {
        match self {
            Other::Mqtt => Kind::Mqtt,
            Other::MqttBroker => Kind::MqttBroker,
            Other::ReleaseCheck => Kind::ReleaseCheck,
        }
    }
}

/// A connection's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Live,
    Idle,
    Paused,
    Off,
    Problem,
}

impl Status {
    pub const ALL: [Status; 5] = [Status::Live, Status::Idle, Status::Paused, Status::Off, Status::Problem];

    pub fn word(self) -> &'static str {
        match self {
            Status::Live => "live",
            Status::Idle => "idle",
            Status::Paused => "paused",
            Status::Off => "off",
            Status::Problem => "problem",
        }
    }
}

/// The last thing that went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Error {
    code: String,
    message: String,
    at_ms: u64,
}

impl Error {
    fn of(e: &tesla::ErrorInfo) -> Error {
        Error { code: e.code.clone(), message: e.message.clone(), at_ms: e.at_ms }
    }
}

/// One connection as built from what the server keeps (the counters are added when it is written).
#[derive(Debug, Clone)]
struct Row {
    id: String,
    kind: Kind,
    label: String,
    car: Option<CarId>,
    account: Option<String>,
    status: Status,
    reason: Option<String>,
    last_ok_ms: Option<u64>,
    next_ms: Option<u64>,
    pace: Option<&'static str>,
    pace_s: Option<u64>,
    unit: &'static str,
    cap: Option<u64>,
    last_error: Option<Error>,
    link: String,
    reading: Reading,
    /// A CAN Bridge row: the car's logs the server is missing and has asked the car for (`None` on other rows).
    missing_logs: Option<u64>,
    /// A CAN Bridge row: when the car's newest log arrived (`last_ok_ms` is the bridge's last request).
    newest_log_ms: Option<u64>,
    /// A CAN Bridge row: the logs left out as errors, by why, so far (`None` on the other rows, which name no kinds).
    error_kinds: Option<BTreeMap<String, u64>>,
    /// A CAN Bridge row: the logs that arrived whole in each hour (hours since 1970, the hours kept), as the upload
    /// server counted them when each arrived (`None`: not counted, the row's [`Reading`] counts the logs worked on).
    arrivals: Option<BTreeMap<u64, u64>>,
}

impl Row {
    fn new(id: impl Into<String>, kind: Kind, label: impl Into<String>, unit: &'static str, link: &str) -> Row {
        Row {
            id: id.into(),
            kind,
            label: label.into(),
            car: None,
            account: None,
            status: Status::Off,
            reason: None,
            last_ok_ms: None,
            next_ms: None,
            pace: None,
            pace_s: None,
            unit,
            cap: None,
            last_error: None,
            link: link.to_string(),
            reading: Reading::default(),
            missing_logs: None,
            newest_log_ms: None,
            error_kinds: None,
            arrivals: None,
        }
    }

    fn set(&mut self, status: Status, reason: Option<&str>) {
        self.status = status;
        self.reason = reason.map(str::to_string);
    }
}

/// The counters a connection's source keeps, read each time; what grew since the last look is counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reading {
    /// Requests (or messages, or uploads) so far: it only grows, or starts again lower (a new day, a restart).
    pub count: Option<u64>,
    /// Of those, the failed ones, the same way.
    pub errors: Option<u64>,
    /// When the newest error happened: a newer one is one more error (and one more try when there is no `count`).
    pub error_at: Option<u64>,
    /// When the newest success happened: a newer one is one more try that worked (with no `count`).
    pub ok_at: Option<u64>,
    /// Tries that were expected, not errors (a log the server asked the car to send again), counted apart: they are
    /// in neither `count` nor `errors`.
    pub expected: Option<u64>,
    /// The counters are totals that fall when something is worked on again or removed (not only when they start
    /// again): a fall is no new work, and nothing is counted until they pass where they were.
    pub totals: bool,
    /// A CAN Bridge row whose tries are the logs that arrived (so `count` is empty): the logs worked on so far,
    /// decoded and left out, a total that falls. Errors found beyond its growth are old logs worked on again, not
    /// the logs that arrived since (see [`Tracker::observe`]).
    pub worked: Option<u64>,
}

/// Grown by: `new` against `old`, a counter that starts again lower counting from 0.
fn grown(old: Option<u64>, new: Option<u64>, totals: bool) -> u64 {
    match (old, new) {
        (Some(o), Some(n)) if n >= o => n - o,
        (Some(_), Some(_)) if totals => 0,
        (_, Some(n)) => n,
        _ => 0,
    }
}

fn newer(old: Option<u64>, new: Option<u64>) -> bool {
    matches!((old, new), (o, Some(n)) if o.is_none_or(|o| n > o))
}

impl Reading {
    /// What happened between `old` and `self`: (tries, errors).
    fn since(&self, old: &Reading) -> (u64, u64) {
        let mut count = grown(old.count, self.count, self.totals);
        let mut errors = grown(old.errors, self.errors, self.totals);
        // (a source that counts its errors has the newest one among them)
        if self.errors.is_none() && newer(old.error_at, self.error_at) {
            errors += 1;
            if self.count.is_none() {
                count += 1;
            }
        }
        if newer(old.ok_at, self.ok_at) && self.count.is_none() {
            count += 1;
        }
        (count.max(errors), errors)
    }

    /// The expected tries between `old` and `self`.
    fn expected_since(&self, old: &Reading) -> u64 {
        grown(old.expected, self.expected, self.totals)
    }
}

/// Every connection now, in the overview's order, and the time it was read.
fn collect(app: &AppState, now: u64) -> Vec<Row> {
    let e = app.service::<Engine>().ok();
    let mut rows = Vec::new();
    for input in Input::ALL {
        match input {
            Input::Smo => rows.extend(e.as_ref().map(|e| smo_rows(e, now)).unwrap_or_default()),
            Input::TeslaApi => rows.extend(tesla_rows(app)),
            Input::TeslafiApi => rows.extend(teslafi_rows(app)),
            Input::TeslamateLocal => rows.extend(teslamate_rows(app)),
            // (not in Input::ALL: below)
            Input::WallConnector => {}
        }
    }
    // the Wall Connectors: an input, but no car's (not in Input::ALL)
    rows.extend(wall_connector_rows(app));
    for o in Other::ALL {
        rows.extend(match o {
            Other::Mqtt => Some(mqtt_row(app, e.as_deref(), now)),
            Other::MqttBroker => broker_row(app, e.as_deref()),
            Other::ReleaseCheck => Some(release_row(&app.release.state())),
        });
    }
    app.overview.observe(&rows, now);
    rows
}

/// One row per car that is not sold: its CAN Bridge uploads. (A car marked sold has no row, so no problem is open for
/// it: [`Tracker::observe`] ends the one a car had when it was sold, and a car marked not sold has its row again.)
fn smo_rows(e: &Engine, now: u64) -> Vec<Row> {
    let Ok(cars) = engine::query::all_cars(e) else { return Vec::new() };
    // the cars with an upload token in use, read once for every row (the tokens are listed once, not once per car)
    let live_tokens = e.tokens().map(|_| engine::query::keys::cars_with_live_token(e).unwrap_or_default());
    let mut out = Vec::new();
    for id in cars {
        if engine::query::fleet::is_sold(e, id) {
            continue;
        }
        let Ok(Some(car)) = e.db().car(id) else { continue };
        let meta = engine::records::car_meta(e.db(), id).unwrap_or_default();
        let uploads = match &live_tokens {
            Some(live) => live.contains(&id),
            None => !car.vehicle_keys.is_empty(),
        };
        let mut r = Row::new(
            format!("smo:{}", ids::car(id)),
            Kind::Smo,
            format!("CAN Bridge: {}", car.name),
            "uploads",
            &format!("/settings/cars/{}#live-stream", ids::car(id)),
        );
        r.car = Some(id);
        r.missing_logs = Some(engine::query::system::missing_logs(e, id).map_or(0, |m| m.count));
        // the last contact: the bridge's last request the upload server accepted (it talks every few seconds while
        // online), not when the engine got to its newest log (far behind while it works through a backlog)
        let contacts = e.contacts();
        let keys = || car.vehicle_keys.iter().map(String::as_str);
        let contact = contacts.and_then(|c| c.newest(keys())).map(|c| c.at_ms);
        // (a log noted as later than now came while the server's clock was ahead: not told, as the contacts don't)
        let logs = contacts.into_iter().flat_map(|c| keys().map(|k| c.newest_log(k)));
        r.newest_log_ms = logs.fold(meta.arrived_ms(now), Option::max);
        // (frames of its live stream are its word too, also when no request of its uploads came for long)
        let live = e.live_can_arrival(id).map(|(at, _)| at);
        r.last_ok_ms = contact.max(r.newest_log_ms).max(live);
        // logs left out are the errors, by why; a log the server recorded and lost, asked of the car again, is not an
        // error (and not a try): it is counted apart. These are totals that fall (a log worked on again or removed),
        // so a fall is no new work.
        let asked_again = meta.holes_by.get(engine::records::hole::NOT_STORED).copied().unwrap_or(0);
        let holes = meta.holes.saturating_sub(asked_again);
        r.reading = Reading {
            count: Some(meta.decoded + holes),
            errors: Some(holes),
            expected: Some(asked_again),
            totals: true,
            ..Reading::default()
        };
        // the tries are the logs that arrived, counted in the hour each arrived (the logs worked on are counted when the
        // engine gets to them, which after a stop or a backlog is a day's of them at once); the errors are still the
        // logs left out, in the hour they were found
        if let Some(c) = contacts {
            let first_hour = (now / HOUR_MS + 1).saturating_sub(HOURS);
            r.arrivals = Some(c.arrivals(keys(), first_hour * HOUR_MS));
            r.reading.worked = r.reading.count;
            r.reading.count = None;
        }
        r.error_kinds = Some(
            meta.holes_by
                .iter()
                .filter(|(k, _)| *k != engine::records::hole::NOT_STORED)
                .map(|(k, n)| (k.clone(), *n))
                .collect(),
        );
        let age = r.last_ok_ms.map(|t| now.saturating_sub(t));
        match age {
            _ if car.vehicle_keys.is_empty() && !uploads => r.set(Status::Off, Some("not_added")),
            _ if !uploads => r.set(Status::Off, Some("uploads_off")),
            None => r.set(Status::Idle, Some("no_upload_yet")),
            Some(a) if a <= SMO_LIVE_MS => r.set(Status::Live, None),
            Some(a) if a <= SMO_QUIET_MS => r.set(Status::Idle, Some("parked")),
            Some(_) => r.set(Status::Problem, Some("quiet")),
        }
        out.push(r);
    }
    out
}

/// The newest of some errors.
fn newest<'a>(errors: impl Iterator<Item = &'a tesla::ErrorInfo>) -> Option<Error> {
    errors.max_by_key(|e| e.at_ms).map(Error::of)
}

/// One row per Tesla account.
fn tesla_rows(app: &AppState) -> Vec<Row> {
    let Ok(svc) = app.service::<TeslaService>() else { return Vec::new() };
    let cadence = svc.cadence();
    // the intervals an admin left at their defaults, or changed
    let pace = Some(if tesla::Intervals::of(&cadence) == tesla::Intervals::DEFAULT { "default" } else { "custom" });
    let status = svc.status();
    let mut out = Vec::new();
    for a in svc.accounts() {
        let st = status.iter().find(|s| s.account == a.id);
        let cars: Vec<&tesla::CarStatus> = st.map(|s| s.cars.iter().collect()).unwrap_or_default();
        let mut r = Row::new(
            format!("tesla:{}", a.id),
            Kind::Tesla,
            account_name("Tesla account", "tesla", &a.label),
            "requests",
            "/settings/integrations#tesla",
        );
        r.account = Some(a.id.clone());
        let matched: Vec<CarId> = a
            .cars
            .iter()
            .filter_map(|c| match c.matched {
                Some(tesla::Match::Car { car }) => Some(car),
                _ => None,
            })
            .collect();
        r.car = if matched.len() == 1 { matched.first().copied() } else { None };
        // the account's own copy is saved at most hourly: the poller's live status is newer while it runs
        r.last_ok_ms = a.last_ok_ms.max(st.and_then(|s| s.last_ok_ms));
        r.pace = pace;
        // no cap of its own: Tesla does the limiting
        r.cap = None;
        if let Some(c) = cars.iter().filter(|c| c.next_poll_ms.is_some()).min_by_key(|c| c.next_poll_ms) {
            r.next_ms = c.next_poll_ms;
            r.pace_s = c.next_poll_ms.zip(c.last_poll_ms).map(|(n, l)| n.saturating_sub(l) / 1000);
        }
        let limited = st.and_then(|s| s.rate_limited_until_ms);
        if limited.is_some() {
            r.next_ms = limited;
        }
        r.last_error = newest(
            a.last_error
                .iter()
                .chain(st.and_then(|s| s.last_error.as_ref()))
                .chain(cars.iter().filter_map(|c| c.last_error.as_ref())),
        );
        r.reading = Reading {
            count: st.map(|s| s.polls_today),
            error_at: r.last_error.as_ref().map(|e| e.at_ms),
            ..Reading::default()
        };
        let modes = |m: &[tesla::Mode]| cars.iter().any(|c| m.contains(&c.mode));
        use tesla::{AccountState as S, Mode as M};
        match a.state {
            S::SignInNeeded => r.set(Status::Problem, Some("token_refused")),
            _ if a.paused => r.set(Status::Paused, None),
            S::Paused => r.set(Status::Paused, None),
            S::Error => r.set(Status::Problem, Some("refused")),
            _ if !svc.running(&a.id) => r.set(Status::Off, Some("not_running")),
            S::Checking => r.set(Status::Idle, Some("checking")),
            S::Ok if matched.is_empty() => r.set(Status::Idle, Some("no_cars")),
            S::Ok if limited.is_some() => r.set(Status::Problem, Some("rate_limited")),
            S::Ok if modes(&[M::Backoff]) => r.set(Status::Problem, Some("unreachable")),
            S::Ok if modes(&[M::Driving, M::Charging, M::OnlineIdle]) => r.set(Status::Live, None),
            S::Ok if modes(&[M::LettingSleep]) => r.set(Status::Idle, Some("parked")),
            S::Ok => r.set(Status::Idle, Some("car_asleep")),
        }
        out.push(r);
    }
    out
}

/// One row per TeslaFi account.
fn teslafi_rows(app: &AppState) -> Vec<Row> {
    let Ok(svc) = app.service::<TeslafiService>() else { return Vec::new() };
    let cadence = svc.cadence();
    let pace = teslafi::Pace::ALL.into_iter().find(|p| p.cadence() == cadence).map(teslafi::Pace::word);
    let status = svc.status();
    let mut out = Vec::new();
    for a in svc.accounts() {
        let st = status.iter().find(|s| s.account == a.id);
        let mut r = Row::new(
            format!("teslafi:{}", a.id),
            Kind::Teslafi,
            account_name("TeslaFi account", "teslafi", &a.label),
            "requests",
            "/settings/integrations#teslafi",
        );
        r.account = Some(a.id.clone());
        r.car = st.and_then(|s| s.car).or_else(|| {
            let mut m = a.cars.iter().filter_map(|c| match c.matched {
                Some(teslafi::Match::Car { car }) => Some(car),
                _ => None,
            });
            match (m.next(), m.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            }
        });
        // the account's own copy is saved at most hourly: the poller's live status is newer while it runs
        r.last_ok_ms = a.last_ok_ms.max(st.and_then(|s| s.last_ok_ms));
        r.pace = pace;
        // no cap of its own: TeslaFi does the limiting
        r.cap = None;
        r.next_ms = st.and_then(|s| s.next_request_ms);
        r.pace_s = st.and_then(|s| s.next_request_ms.zip(s.last_request_ms)).map(|(n, l)| n.saturating_sub(l) / 1000);
        let limited = st.and_then(|s| s.rate_limited_until_ms);
        r.last_error = newest(a.last_error.iter().chain(st.and_then(|s| s.last_error.as_ref())));
        r.reading = Reading {
            count: st.map(|s| s.polls_today),
            error_at: r.last_error.as_ref().map(|e| e.at_ms),
            ..Reading::default()
        };
        let mode = st.map(|s| s.mode).unwrap_or_default();
        use teslafi::{AccountState as S, Mode as M};
        match a.state {
            _ if a.paused => r.set(Status::Paused, None),
            S::Refused => r.set(Status::Problem, Some("token_refused")),
            S::Error => r.set(Status::Problem, Some("unreachable")),
            _ if !svc.running(&a.id) => r.set(Status::Off, Some("not_running")),
            S::Checking => r.set(Status::Idle, Some("checking")),
            S::Ok if limited.is_some() => r.set(Status::Problem, Some("rate_limited")),
            S::Ok => match mode {
                M::Backoff => r.set(Status::Problem, Some("unreachable")),
                M::Driving | M::Charging => r.set(Status::Live, None),
                M::Idle => r.set(Status::Idle, Some("parked")),
                M::Asleep => r.set(Status::Idle, Some("car_asleep")),
                M::Off => r.set(Status::Idle, None),
            },
        }
        out.push(r);
    }
    out
}

/// The local TeslaMate: its MQTT broker, then its database.
fn teslamate_rows(app: &AppState) -> Vec<Row> {
    let link = super::teslamate_local::FIX_LINK;
    let mut m = Row::new("teslamate_mqtt", Kind::TeslamateMqtt, "Local TeslaMate (MQTT)", "messages", link);
    let mut d = Row::new("teslamate_db", Kind::TeslamateDb, "Local TeslaMate (database)", "requests", link);
    let svc = app.service::<TeslamateLocalService>().ok();
    let Some((svc, c)) = svc.and_then(|s| s.config().map(|c| (s, c))) else {
        m.set(Status::Off, Some("not_added"));
        d.set(Status::Off, Some("not_added"));
        return vec![m, d];
    };
    let st = svc.status();
    let running = svc.running();
    // MQTT
    let mq = &st.mqtt;
    m.last_ok_ms = mq.last_message_ms;
    m.last_error = mq.last_error.as_ref().map(Error::of);
    m.reading = Reading {
        count: Some(mq.messages_today),
        error_at: m.last_error.as_ref().map(|e| e.at_ms),
        ..Reading::default()
    };
    let trouble = st.mqtt_problem().map(|p| match p.trouble {
        tmlocal::Trouble::ConnectionRefused => "unreachable",
        t => t.word(),
    });
    use tmlocal::{DbState, MqttState};
    match mq.state {
        _ if c.paused => m.set(Status::Paused, None),
        MqttState::Paused => m.set(Status::Paused, None),
        _ if !running => m.set(Status::Off, Some("not_running")),
        MqttState::Off => m.set(Status::Off, None),
        MqttState::Connecting => m.set(Status::Idle, Some("connecting")),
        MqttState::Connected | MqttState::Error if trouble.is_some() => m.set(Status::Problem, trouble),
        MqttState::Connected => m.set(Status::Live, None),
        MqttState::Error => m.set(Status::Problem, Some("unreachable")),
    }
    // the database
    let db = &st.database;
    d.last_ok_ms = db.last_sync_ms;
    d.next_ms = db.next_sync_ms;
    d.pace_s = db.next_sync_ms.zip(db.last_sync_ms).map(|(n, l)| n.saturating_sub(l) / 1000);
    d.last_error = db.last_error.as_ref().map(Error::of);
    d.reading =
        Reading { ok_at: db.last_sync_ms, error_at: d.last_error.as_ref().map(|e| e.at_ms), ..Reading::default() };
    match db.state {
        _ if !c.database.enabled => d.set(Status::Off, Some("not_added")),
        _ if c.paused => d.set(Status::Paused, None),
        DbState::Paused => d.set(Status::Paused, None),
        _ if !running => d.set(Status::Off, Some("not_running")),
        _ if st.db_problem().is_some() => d.set(Status::Problem, Some("catchup_failed")),
        DbState::Off => d.set(Status::Off, None),
        DbState::Syncing | DbState::Ok => d.set(Status::Live, None),
        DbState::Error => d.set(Status::Problem, Some("catchup_failed")),
    }
    vec![m, d]
}

/// One row per Wall Connector: its reads (vitals every 5 s while a car is plugged in, every minute otherwise).
fn wall_connector_rows(app: &AppState) -> Vec<Row> {
    let Ok(svc) = app.service::<super::wall_connector::WallConnectorService>() else { return Vec::new() };
    let running = svc.running();
    let mut out = Vec::new();
    for (c, st) in svc.list() {
        let mut r = Row::new(
            format!("wall_connector:{}", c.id),
            Kind::WallConnector,
            format!("Wall Connector {}", c.name),
            "requests",
            super::wall_connector::FIX_LINK,
        );
        r.car = match c.cars.as_slice() {
            [one] => Some(*one),
            _ => None,
        };
        r.last_ok_ms = st.last_contact_ms;
        r.next_ms = st.next_ms;
        r.pace_s = (st.pace_s > 0).then_some(st.pace_s);
        r.last_error =
            st.last_error.as_ref().map(|e| Error { code: e.code.clone(), message: e.message.clone(), at_ms: e.at_ms });
        r.reading = Reading {
            count: Some(st.reads),
            errors: Some(st.errors),
            error_at: r.last_error.as_ref().map(|e| e.at_ms),
            ..Reading::default()
        };
        use wallconnector::State as S;
        match st.state {
            _ if c.paused => r.set(Status::Paused, None),
            S::Paused => r.set(Status::Paused, None),
            _ if !running => r.set(Status::Off, Some("not_running")),
            S::Checking => r.set(Status::Idle, Some("checking")),
            S::Ok if st.session.is_some() => r.set(Status::Live, Some("charging")),
            S::Ok => r.set(Status::Live, None),
            S::NoApi => r.set(Status::Problem, Some("no_api")),
            S::Unreachable => r.set(Status::Problem, Some("unreachable")),
            S::Error => r.set(Status::Problem, Some("error")),
        }
        out.push(r);
    }
    out
}

/// The MQTT broker the server publishes to.
fn mqtt_row(app: &AppState, e: Option<&Engine>, now: u64) -> Row {
    let mut r = Row::new(Other::Mqtt.id(), Kind::Mqtt, "MQTT broker", "messages", "/settings/integrations#mqtt");
    let stored = e.and_then(|e| mqtt_res::load(e).ok()).unwrap_or_default();
    let s = &stored.settings;
    if !s.enabled {
        r.set(Status::Off, Some(if s.broker.trim().is_empty() { "not_added" } else { "turned_off" }));
        return r;
    }
    let Ok(p) = app.service::<Publisher>() else {
        r.set(Status::Off, Some("not_running"));
        return r;
    };
    let v = p.view(now);
    r.last_ok_ms = v.last_used_ms;
    r.last_error = v.last_error.map(|(code, message, at_ms)| Error { code, message, at_ms });
    r.reading = Reading {
        count: v.running.then_some(v.delivered),
        error_at: r.last_error.as_ref().map(|e| e.at_ms),
        ..Reading::default()
    };
    let code = r.last_error.as_ref().map(|e| e.code.clone());
    match (v.running, v.connected) {
        (_, true) => r.set(Status::Live, None),
        (true, false) if code.is_some() => r.set(Status::Problem, code.as_deref().map(error_reason)),
        (true, false) => r.set(Status::Idle, Some("connecting")),
        (false, _) => r.set(Status::Problem, Some(code.as_deref().map_or("not_running", error_reason))),
    }
    r
}

/// The built-in MQTT broker: a row once it was turned on (none before, and after it was removed). Live while a client
/// is connected, idle (`no_clients`) while none is, off (`turned_off`) when turned off; its messages are the
/// messages published to it, its errors the sign-ins refused.
fn broker_row(app: &AppState, e: Option<&Engine>) -> Option<Row> {
    let stored = e.and_then(|e| super::mqtt_broker::load(e).ok()).flatten()?;
    let mut r = Row::new(
        Other::MqttBroker.id(),
        Kind::MqttBroker,
        "Built-in MQTT broker",
        "messages",
        "/settings/integrations#mqtt-broker",
    );
    if !stored.enabled {
        r.set(Status::Off, Some("turned_off"));
        return Some(r);
    }
    let Ok(s) = app.service::<super::mqtt_broker::BrokerService>() else {
        r.set(Status::Off, Some("not_running"));
        return Some(r);
    };
    let st = s.broker().snapshot();
    if !st.enabled {
        r.set(Status::Off, Some("not_running"));
        return Some(r);
    }
    r.last_error = st.last_error.map(|(code, message, at_ms)| Error { code, message, at_ms });
    r.reading = Reading { count: Some(st.messages_in), errors: Some(st.auth_failures), ..Reading::default() };
    if st.clients.is_empty() {
        r.set(Status::Idle, Some("no_clients"));
    } else {
        r.last_ok_ms = st.clients.iter().map(|c| c.since_ms).max();
        r.set(Status::Live, None);
    }
    Some(r)
}

/// A connection error code as a status reason (a broker not reached is `unreachable`).
fn error_reason(code: &str) -> &str {
    match code {
        "connection_refused" | "timeout" | "no_host" => "unreachable",
        other => other,
    }
}

/// The daily release check.
fn release_row(st: &CheckState) -> Row {
    let mut r = Row::new(
        Other::ReleaseCheck.id(),
        Kind::ReleaseCheck,
        "Release check",
        "requests",
        "/settings/display#release",
    );
    r.next_ms = st.next_ms;
    r.pace_s = st.enabled.then_some(super::release::EVERY_MS / 1000);
    r.last_ok_ms = if st.error.is_none() { st.checked_ms } else { None };
    r.last_error = st.error.as_ref().zip(st.checked_ms).map(|((code, message), at_ms)| Error {
        code: code.as_str().to_string(),
        message: message.clone(),
        at_ms,
    });
    r.reading = match st.error {
        Some(_) => Reading { error_at: st.checked_ms, ..Reading::default() },
        None => Reading { ok_at: st.checked_ms, ..Reading::default() },
    };
    match &st.error {
        _ if !st.enabled => r.set(Status::Off, Some("turned_off")),
        _ if st.running => r.set(Status::Live, Some("checking")),
        Some((release::ErrorCode::DevBuild, _)) => r.set(Status::Idle, Some("dev_build")),
        Some((code, _)) => r.set(Status::Problem, Some(code.as_str())),
        None => r.set(Status::Live, None),
    }
    r
}

// ---------------------------------------------------------------- the answer

fn pct(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| ((part as f64) * 1000.0 / (whole as f64)).round() / 10.0)
}

/// A period's counters. `by_kind`: the errors by what they were, most first, as the connection names them (a CAN
/// Bridge row: the logs left out; none on the other rows), with the page that shows them; errors from before the
/// server named them are `unknown`. `expected`: tries that were expected, in neither `ok` nor `errors` (a log the
/// server asked the car to send again).
fn period(r: &Row, t: &Tracker, from: u64, to: u64) -> Value {
    let (count, ok, errors) = t.sum(&r.id, from, to);
    let (expected, kinds) = t.detail(&r.id, from, to);
    let mut by_kind: Vec<Value> = Vec::new();
    if r.error_kinds.is_some() {
        let named: u64 = kinds.iter().map(|(_, n)| n).sum();
        let mut rows: Vec<(String, u64)> = kinds;
        if errors > named {
            rows.push(("unknown".into(), errors - named));
        }
        // (the row itself opens the car's CAN Bridge settings; what was left out is shown on the car's Data health)
        let health = r.car.map(|c| format!("/cars/{}/health", ids::car(c)));
        by_kind = rows
            .into_iter()
            .map(|(k, n)| json!({ "kind": k, "count": n, "link": health.as_deref().and_then(|h| kind_link(&k, h)) }))
            .collect();
    }
    json!({
        "count": count, "ok": ok, "errors": errors, "success_pct": pct(ok, count),
        "expected": expected, "by_kind": by_kind,
    })
}

/// The page with the details of one kind of error of a CAN Bridge row (the car's Data health: its logs' checks, and
/// for logs without a signature the list where the owner can choose to use them); none for a kind with no page.
fn kind_link(kind: &str, health: &str) -> Option<String> {
    use engine::records::hole;
    match kind {
        hole::COULD_NOT_SIGN | hole::NOT_SIGNED => Some(format!("{health}#unsigned-logs")),
        hole::FAILED_CHECK | hole::OTHER_VIN | hole::UNREADABLE => Some(health.to_string()),
        _ => None,
    }
}

fn problem_message(reason: Option<&str>, e: Option<&Error>) -> String {
    if let Some(e) = e {
        return e.message.clone();
    }
    match reason {
        Some("quiet") => "Nothing came for longer than expected.".into(),
        Some("token_refused") => "The token or sign-in was refused.".into(),
        Some("unreachable") => "It could not be reached.".into(),
        _ => "Its last tries failed.".into(),
    }
}

/// "Today" as one viewer counts it: since midnight in their own time zone (`/me/preferences` `time_zone`, read from
/// their account, never from the request), summed from the hourly counters (to the hour); with none (Automatic),
/// the counts as the services keep them, since midnight UTC.
pub struct Today {
    zone: Option<String>,
    midnight_ms: u64,
    now_ms: u64,
}

impl Today {
    pub fn of(app: &AppState, v: &crate::Viewer) -> Today {
        Today::in_zone(app, crate::prefs::account_zone(app, v.id()))
    }

    /// Since midnight in `zone`, else UTC.
    pub fn in_zone(app: &AppState, zone: Option<String>) -> Today {
        let now_ms = app.now();
        let tz = engine::tz::zone(zone.as_deref().unwrap_or("UTC"));
        let midnight_ms = engine::tz::start_of(engine::tz::date(now_ms, tz), tz);
        Today { zone, midnight_ms, now_ms }
    }

    /// The zone the day is counted in (`UTC` without one of the viewer's own).
    pub fn zone(&self) -> &str {
        self.zone.as_deref().unwrap_or("UTC")
    }

    /// When the day began.
    pub fn since_ms(&self) -> u64 {
        self.midnight_ms
    }

    /// Connection `id`'s tries today: `utc` (the service's own count since midnight UTC) for a viewer without a zone
    /// of their own, else the hourly counters' since their midnight.
    pub fn count(&self, app: &AppState, id: &str, utc: u64) -> u64 {
        match self.zone {
            None => utc,
            Some(_) => app.overview.sum(id, self.midnight_ms, self.now_ms).0,
        }
    }
}

/// The whole answer: `today` since midnight UTC (the one the live stream sends every admin).
pub fn build(app: &AppState) -> Value {
    build_for(app, &Today::in_zone(app, None))
}

/// The whole answer, each connection's `today` counted as `day` says ([`Today`]).
pub fn build_for(app: &AppState, day: &Today) -> Value {
    let now = app.now();
    let rows = collect(app, now);
    let t = &app.overview;
    let hour = now / HOUR_MS;
    let midnight = day.since_ms();
    let mut totals: BTreeMap<&str, u64> = Status::ALL.iter().map(|s| (s.word(), 0)).collect();
    let connections: Vec<Value> = rows
        .iter()
        .map(|r| {
            *totals.entry(r.status.word()).or_default() += 1;
            // a cap is per UTC day: a capped connection's day is UTC's for everyone
            let (since, zone) = if r.cap.is_some() { (now - now % DAY_MS, "UTC") } else { (midnight, day.zone()) };
            let (today, _, _) = t.sum(&r.id, since, now);
            let hourly: Vec<Value> = (0..24)
                .map(|i| {
                    let h = hour + i - 23;
                    let (c, _, e) = t.sum(&r.id, h * HOUR_MS, h * HOUR_MS + HOUR_MS - 1);
                    json!({ "hour_ms": h * HOUR_MS, "count": c, "errors": e })
                })
                .collect();
            json!({
                "id": r.id,
                "kind": r.kind.word(),
                "label": r.label,
                "car": r.car.map(ids::car),
                "account": r.account,
                "status": r.status.word(),
                "status_reason": r.reason,
                "last_ok_ms": r.last_ok_ms,
                "next_ms": r.next_ms,
                "pace": r.pace,
                "pace_s": r.pace_s,
                "unit": r.unit,
                "today": { "count": today, "cap": r.cap, "since_ms": since, "time_zone": zone },
                "day": period(r, t, now.saturating_sub(DAY_MS), now),
                "week": period(r, t, now.saturating_sub(WEEK_MS), now),
                "uptime": {
                    "day_pct": t.uptime(&r.id, r.status, now, DAY_MS),
                    "week_pct": t.uptime(&r.id, r.status, now, WEEK_MS),
                },
                "last_error": r.last_error.as_ref().map(|e| json!({ "code": e.code, "message": e.message, "at_ms": e.at_ms })),
                "hourly": hourly,
                "missing_logs": r.missing_logs,
                "newest_log_ms": r.newest_log_ms,
                "link": r.link,
            })
        })
        .collect();
    // a car marked sold has no CAN Bridge row, and no problem of it is listed either (its open one was ended when the
    // row went away; it is not history anyone needs on a table that has no row of it)
    let listed: std::collections::HashSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let problems: Vec<Value> = t
        .problems_json(now)
        .into_iter()
        .filter(|p| p["kind"] != Kind::Smo.word() || p["connection"].as_str().is_some_and(|c| listed.contains(c)))
        .collect();
    json!({
        "read_ms": now,
        "connections": connections,
        "problems": problems,
        "totals": totals,
    })
}

// ---------------------------------------------------------------- the counters and the problem log

/// One hour of a connection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Bucket {
    count: u64,
    ok: u64,
    errors: u64,
    /// Tries that were expected, not errors ([`Reading::expected`]).
    expected: u64,
    /// Of `count`, the tries of their own that are errors with no arrival to blame (a CAN Bridge's logs worked on
    /// again, or left out with no log of the week to blame): `count` is the logs that arrived and these, so an
    /// arrival in the same hour never takes their place.
    extra: u64,
    /// The errors by kind, those the source names.
    kinds: BTreeMap<String, u64>,
    /// Seen other than `off` in this hour.
    on: bool,
}

/// A connection in `problem`, from when it went there until it left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Problem {
    id: String,
    connection: String,
    kind: String,
    label: String,
    start_ms: u64,
    end_ms: Option<u64>,
    code: Option<String>,
    message: Option<String>,
}

/// When a CAN Bridge row's counters were cleared, and the logs of that hour that had arrived by then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cleared {
    at_ms: u64,
    arrived: u64,
}

impl Cleared {
    /// The arrivals as the counters take them after the clear: none from the hours before it, and the clear hour's
    /// without those that had arrived already.
    fn arrivals(&self, all: &BTreeMap<u64, u64>) -> BTreeMap<u64, u64> {
        let hour = self.at_ms / HOUR_MS;
        all.iter()
            .filter_map(|(h, n)| match h.cmp(&hour) {
                std::cmp::Ordering::Less => None,
                std::cmp::Ordering::Equal => Some((*h, n.saturating_sub(self.arrived))).filter(|(_, n)| *n > 0),
                std::cmp::Ordering::Greater => Some((*h, *n)),
            })
            .collect()
    }
}

#[derive(Default)]
struct St {
    /// Per connection: hour (since 1970) -> its bucket.
    counters: HashMap<String, BTreeMap<u64, Bucket>>,
    problems: Vec<Problem>,
    seq: u64,
    /// The sources' counters at the last look (not saved: the first look after a start counts nothing).
    seen: HashMap<String, Reading>,
    /// The errors by kind at the last look, the same way.
    seen_kinds: HashMap<String, BTreeMap<String, u64>>,
    /// Per CAN Bridge row cleared by an admin ([`Tracker::clear`]): when, and how many logs had arrived in that hour
    /// already. The upload server keeps each arrival for 7 days and every look counts them again whole, so what it
    /// counted before the clear is left out of the counters for good (kept until it is older than the hours kept).
    cleared: HashMap<String, Cleared>,
    saved_ms: u64,
    dirty: bool,
}

/// The file's version. Below 2, a look that found a Wall Connector's failed read counted one more than there were.
const SAVED_V: u32 = 2;

/// One hour's errors by kind in the file: the hour and the counts.
type HourKinds = (u64, BTreeMap<String, u64>);

/// The file: `[hour, count, ok, errors, on]` per hour of each connection, and the problems.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    v: u32,
    seq: u64,
    counters: BTreeMap<String, Vec<[u64; 5]>>,
    problems: Vec<Problem>,
    /// Per connection: `[hour, expected]` per hour with any (older files have none).
    #[serde(default)]
    expected: BTreeMap<String, Vec<[u64; 2]>>,
    /// Per connection: the errors by kind per hour with any (older files have none).
    #[serde(default)]
    kinds: BTreeMap<String, Vec<HourKinds>>,
    /// Per connection: `[hour, extra]` per hour with any (older files have none).
    #[serde(default)]
    extra: BTreeMap<String, Vec<[u64; 2]>>,
    /// Per CAN Bridge connection cleared by an admin: `[when (ms), logs of that hour that had arrived]` (older files
    /// have none).
    #[serde(default)]
    cleared: BTreeMap<String, [u64; 2]>,
}

/// The hourly counters and the problem log (one per server, on [`AppState::overview`]).
pub struct Tracker {
    path: Option<PathBuf>,
    vault: Option<Arc<Vault>>,
    st: Mutex<St>,
}

impl Tracker {
    /// Counters kept in memory only.
    pub fn in_memory() -> Tracker {
        Tracker { path: None, vault: None, st: Mutex::new(St::default()) }
    }

    /// The counters saved in `dir` ([`FILE`], sealed with `vault`); empty when there is no file or it does not open.
    pub fn open(dir: &Path, vault: Arc<Vault>) -> Tracker {
        let path = dir.join(FILE);
        let mut st = St::default();
        match vault.read_file(&path, LABEL) {
            Ok(Some(raw)) => match serde_json::from_slice::<Saved>(&raw) {
                Ok(s) => {
                    st.seq = s.seq;
                    // a file of an older server may hold problems and counters of connections the overview no longer lists
                    st.problems =
                        s.problems.into_iter().filter(|p| !RETIRED.contains(&p.connection.as_str())).collect();
                    for (id, hours) in s.counters.into_iter().filter(|(id, _)| !RETIRED.contains(&id.as_str())) {
                        let m = hours
                            .into_iter()
                            .map(|[h, count, ok, errors, on]| {
                                (h, Bucket { count, ok, errors, on: on != 0, ..Bucket::default() })
                            })
                            .collect();
                        st.counters.insert(id, m);
                    }
                    for (id, hours) in s.expected {
                        for [h, n] in hours {
                            if let Some(b) = st.counters.get_mut(&id).and_then(|m| m.get_mut(&h)) {
                                b.expected = n;
                            }
                        }
                    }
                    for (id, hours) in s.extra {
                        for [h, n] in hours {
                            if let Some(b) = st.counters.get_mut(&id).and_then(|m| m.get_mut(&h)) {
                                b.extra = n;
                            }
                        }
                    }
                    for (id, hours) in s.kinds {
                        for (h, k) in hours {
                            if let Some(b) = st.counters.get_mut(&id).and_then(|m| m.get_mut(&h)) {
                                b.kinds = k;
                            }
                        }
                    }
                    st.cleared =
                        s.cleared.into_iter().map(|(id, [at_ms, arrived])| (id, Cleared { at_ms, arrived })).collect();
                    if s.v < 2 {
                        // the Wall Connectors' hours with errors hold errors that never were, by how many is not known:
                        // their counts go, once (that it was on stays: the uptime is worked out from it)
                        let theirs = st.counters.iter_mut().filter(|(id, _)| id.starts_with("wall_connector:"));
                        for b in theirs.flat_map(|(_, m)| m.values_mut()).filter(|b| b.errors > 0) {
                            *b = Bucket { on: b.on, ..Bucket::default() };
                        }
                        st.dirty = true;
                    }
                }
                Err(e) => tracing::warn!("connections overview: {FILE} can't be read ({e}); the counters start empty"),
            },
            Ok(None) => {}
            Err(e) => tracing::warn!("connections overview: {FILE} can't be opened ({e}); the counters start empty"),
        }
        Tracker { path: Some(path), vault: Some(vault), st: Mutex::new(st) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Adds `count` tries, `errors` of them failed, to the hour of `at_ms` of connection `id` (a connection's id as
    /// the overview gives it: `tesla:ta1`, `release_check`...). For a counter the server keeps itself.
    pub fn record(&self, id: &str, at_ms: u64, count: u64, errors: u64) {
        if count == 0 && errors == 0 {
            return;
        }
        let mut st = self.lock();
        let count = count.max(errors);
        let b = st.counters.entry(id.to_string()).or_default().entry(at_ms / HOUR_MS).or_default();
        b.count += count;
        b.errors += errors;
        b.ok += count - errors;
        st.dirty = true;
    }

    /// Starts connection `row`'s counters again from `now`: its hours (tries, ok, errors, expected, the errors by kind)
    /// are dropped, and what the sources counted until now is never counted again (the look just made keeps what each
    /// source had, so only what grows from here is added; a CAN Bridge's logs that had arrived are left out by the hour
    /// they arrived in, see [`Cleared`]). The problem log stays: it is a record of what happened, not a counter, so a
    /// connection's problems (and the uptime worked out from them) are as before. So do the hours it was seen on
    /// ([`Bucket::on`]): an uptime is worked out for a connection that is off now only when it was on in the span, and
    /// that is no counter either. Logs, and the logs left out, are not touched. Saved with the next [`Tracker::save`].
    fn clear(&self, row: &Row, now: u64) {
        let mut st = self.lock();
        let none_left = st.counters.get_mut(&row.id).is_none_or(|m| {
            m.retain(|_, b| b.on);
            for b in m.values_mut() {
                *b = Bucket { on: true, ..Bucket::default() };
            }
            m.is_empty()
        });
        if none_left {
            st.counters.remove(&row.id);
        }
        match &row.arrivals {
            Some(a) => {
                let arrived = a.get(&(now / HOUR_MS)).copied().unwrap_or(0);
                st.cleared.insert(row.id.clone(), Cleared { at_ms: now, arrived });
            }
            None => {
                st.cleared.remove(&row.id);
            }
        }
        st.dirty = true;
    }

    /// (count, ok, errors) of connection `id` in the hours of `[from_ms, to_ms]`.
    pub fn sum(&self, id: &str, from_ms: u64, to_ms: u64) -> (u64, u64, u64) {
        let st = self.lock();
        let Some(m) = st.counters.get(id) else { return (0, 0, 0) };
        m.range(from_ms / HOUR_MS..=to_ms / HOUR_MS)
            .fold((0, 0, 0), |(c, o, e), (_, b)| (c + b.count, o + b.ok, e + b.errors))
    }

    /// The expected tries (not errors) and the errors by kind, most first, of connection `id` in the hours of
    /// `[from_ms, to_ms]`.
    fn detail(&self, id: &str, from_ms: u64, to_ms: u64) -> (u64, Vec<(String, u64)>) {
        let st = self.lock();
        let Some(m) = st.counters.get(id) else { return (0, Vec::new()) };
        let mut expected = 0;
        let mut kinds: BTreeMap<String, u64> = BTreeMap::new();
        for (_, b) in m.range(from_ms / HOUR_MS..=to_ms / HOUR_MS) {
            expected += b.expected;
            for (k, n) in &b.kinds {
                *kinds.entry(k.clone()).or_default() += n;
            }
        }
        let mut v: Vec<(String, u64)> = kinds.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        (expected, v)
    }

    /// The share (percent) of the last `span_ms` connection `id` was not in a problem; `None` when it was off all
    /// that time.
    fn uptime(&self, id: &str, now_status: Status, now: u64, span_ms: u64) -> Option<f64> {
        let st = self.lock();
        let from = now.saturating_sub(span_ms);
        let on = now_status != Status::Off
            || st.counters.get(id).is_some_and(|m| m.range(from / HOUR_MS..).any(|(_, b)| b.on));
        if !on {
            return None;
        }
        let down: u64 = st
            .problems
            .iter()
            .filter(|p| p.connection == id)
            .map(|p| {
                let (a, b) = (p.start_ms.max(from), p.end_ms.unwrap_or(now).min(now));
                b.saturating_sub(a)
            })
            .sum();
        pct(span_ms.saturating_sub(down), span_ms)
    }

    /// Takes in a look at every connection: the counters' growth, the hours seen on, the problems begun and ended;
    /// then drops what is too old or too much.
    fn observe(&self, rows: &[Row], now: u64) {
        let hour = now / HOUR_MS;
        let mut st = self.lock();
        for r in rows {
            let before = st.seen.insert(r.id.clone(), r.reading);
            let kinds_before = match &r.error_kinds {
                Some(k) => st.seen_kinds.insert(r.id.clone(), k.clone()),
                None => st.seen_kinds.remove(&r.id),
            };
            // the logs that arrived as the counters take them (those before an admin cleared the counters are left out)
            let arrivals: Option<BTreeMap<u64, u64>> = r.arrivals.as_ref().map(|a| match st.cleared.get(&r.id) {
                Some(c) => c.arrivals(a),
                None => a.clone(),
            });
            // the errors found by this look of a row whose tries are the logs that arrived (placed below)
            let mut found = 0;
            // of them, the logs worked on again (not logs that arrived since): tries of their own, in this hour
            let mut again = 0;
            // the kinds of those errors: they go to the hours the errors do (see below)
            let mut found_kinds: Vec<(String, u64)> = Vec::new();
            if let Some(old) = before {
                let (count, errors) = r.reading.since(&old);
                let expected = r.reading.expected_since(&old);
                let kinds: Vec<(String, u64)> = match (&r.error_kinds, &kinds_before) {
                    (Some(now_k), Some(was)) => now_k
                        .iter()
                        .map(|(k, n)| (k.clone(), grown(was.get(k).copied(), Some(*n), true)))
                        .filter(|(_, n)| *n > 0)
                        .collect(),
                    _ => Vec::new(),
                };
                if count > 0 || expected > 0 || !kinds.is_empty() {
                    let b = st.counters.entry(r.id.clone()).or_default().entry(hour).or_default();
                    if arrivals.is_some() {
                        // the tries are the arrivals', never added here: the errors go to the hours the logs arrived in
                        // errors beyond the growth of the logs worked on are old logs worked on again (a key changed,
                        // a repair, a rehome: a log decoded before is left out now), not logs that arrived: they would
                        // only turn the good uploads of the hours before red
                        found = r.reading.worked.map_or(errors, |w| errors.min(grown(old.worked, Some(w), true)));
                        again = errors - found;
                        found_kinds = kinds;
                    } else {
                        b.count += count;
                        b.errors += errors;
                        b.ok += count - errors;
                        for (k, n) in kinds {
                            *b.kinds.entry(k).or_default() += n;
                        }
                    }
                    b.expected += expected;
                    st.dirty = true;
                }
            }
            // the logs that arrived are the tries of the hour each arrived in (counted again whole each time, so a
            // look twice or after a restart adds nothing). The logs left out were among them, so the errors found by
            // this look are put on the newest hours up to now with logs that are not errors yet (a log is left out
            // after it arrived, in a later hour): the tries stay the logs that arrived, and the hours, the day and the
            // week add up. Errors with no such log left (none of that week's), and old logs worked on again, add tries
            // of their own, kept as `extra` so the arrivals of the same hour stack on top of them.
            if let Some(arrived) = &arrivals {
                let hours = st.counters.entry(r.id.clone()).or_default();
                let mut changed = false;
                for (h, n) in arrived {
                    let b = hours.entry(*h).or_default();
                    let count = (*n + b.extra).max(b.errors);
                    if b.count != count {
                        b.count = count;
                        b.ok = count - b.errors;
                        changed = true;
                    }
                }
                let mut left = found;
                // (hour, errors put on it), newest first
                let mut placed: Vec<(u64, u64)> = Vec::new();
                for (h, b) in hours.range_mut(..=hour).rev() {
                    if left == 0 {
                        break;
                    }
                    if !arrived.contains_key(h) {
                        continue;
                    }
                    let take = b.count.saturating_sub(b.errors).min(left);
                    if take > 0 {
                        b.errors += take;
                        b.ok = b.ok.saturating_sub(take);
                        left -= take;
                        placed.push((*h, take));
                        changed = true;
                    }
                }
                left += again;
                if left > 0 {
                    // no log of the week to blame, or logs worked on again: each is a try of its own, an error, in the
                    // hour the errors were found in. Kept apart from the arrivals ([`Bucket::extra`]), so logs that
                    // arrive in this hour later stack on top of them
                    let b = hours.entry(hour).or_default();
                    b.errors += left;
                    b.extra += left;
                    b.count += left;
                    match placed.iter_mut().find(|(h, _)| *h == hour) {
                        Some((_, n)) => *n += left,
                        None => placed.push((hour, left)),
                    }
                    changed = true;
                }
                // the kinds of the errors go with them: each hour gets as many kinds as the errors it took (dealt out
                // in the kinds' order, newest hour first), so an hour's kinds and its errors match over any span; kinds
                // beyond the errors found (or with none found) are the newest placed hour's, or the current hour's
                if !found_kinds.is_empty() {
                    let mut kinds = found_kinds.into_iter().peekable();
                    let mut given = 0;
                    for (h, took) in &placed {
                        let mut need = *took;
                        while need > 0 {
                            let Some((k, n)) = kinds.peek() else { break };
                            let m = (*n - given).min(need);
                            *hours.entry(*h).or_default().kinds.entry(k.clone()).or_default() += m;
                            need -= m;
                            given += m;
                            if given == *n {
                                kinds.next();
                                given = 0;
                            }
                        }
                    }
                    let rest_hour = placed.first().map_or(hour, |(h, _)| *h);
                    for (k, n) in kinds {
                        *hours.entry(rest_hour).or_default().kinds.entry(k).or_default() += n - given;
                        given = 0;
                    }
                    changed = true;
                }
                st.dirty |= changed;
            }
            if r.status != Status::Off {
                let b = st.counters.entry(r.id.clone()).or_default().entry(hour).or_default();
                if !b.on {
                    b.on = true;
                    st.dirty = true;
                }
            }
            let open = st.problems.iter().position(|p| p.connection == r.id && p.end_ms.is_none());
            match (open, r.status == Status::Problem) {
                (None, true) => {
                    st.seq += 1;
                    let p = Problem {
                        id: format!("p{}", st.seq),
                        connection: r.id.clone(),
                        kind: r.kind.word().to_string(),
                        label: r.label.clone(),
                        start_ms: now,
                        end_ms: None,
                        code: r.reason.clone().or_else(|| r.last_error.as_ref().map(|e| e.code.clone())),
                        message: Some(problem_message(r.reason.as_deref(), r.last_error.as_ref())),
                    };
                    st.problems.push(p);
                    st.dirty = true;
                }
                (Some(i), false) => {
                    if let Some(p) = st.problems.get_mut(i) {
                        p.end_ms = Some(now);
                    }
                    st.dirty = true;
                }
                _ => {}
            }
        }
        // a connection that went away (an account removed) leaves its problem
        let ids: std::collections::HashSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        for p in st.problems.iter_mut().filter(|p| p.end_ms.is_none() && !ids.contains(p.connection.as_str())) {
            p.end_ms = Some(now);
        }
        st.seen.retain(|id, _| ids.contains(id.as_str()));
        st.seen_kinds.retain(|id, _| ids.contains(id.as_str()));
        trim(&mut st, hour, now);
    }

    /// The problems of the last 7 days, newest first.
    fn problems_json(&self, now: u64) -> Vec<Value> {
        let st = self.lock();
        let mut ps: Vec<&Problem> =
            st.problems.iter().filter(|p| p.end_ms.is_none_or(|e| e + WEEK_MS >= now)).collect();
        ps.sort_by(|a, b| b.start_ms.cmp(&a.start_ms).then_with(|| b.id.cmp(&a.id)));
        ps.into_iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "connection": p.connection,
                    "kind": p.kind,
                    "label": p.label,
                    "start_ms": p.start_ms,
                    "end_ms": p.end_ms,
                    "duration_ms": p.end_ms.unwrap_or(now).saturating_sub(p.start_ms),
                    "resolved": p.end_ms.is_some(),
                    "code": p.code,
                    "message": p.message,
                })
            })
            .collect()
    }

    /// Saves when something changed and the last save is [`SAVE_EVERY_MS`] old.
    pub fn save_if_due(&self, now: u64) -> std::io::Result<()> {
        let due = {
            let st = self.lock();
            st.dirty && now.saturating_sub(st.saved_ms) >= SAVE_EVERY_MS
        };
        if due { self.save(now) } else { Ok(()) }
    }

    /// Saves now (nothing without a file).
    pub fn save(&self, now: u64) -> std::io::Result<()> {
        let (Some(path), Some(vault)) = (&self.path, &self.vault) else { return Ok(()) };
        let plain = {
            let mut st = self.lock();
            trim(&mut st, now / HOUR_MS, now);
            let counters = st
                .counters
                .iter()
                .map(|(id, m)| {
                    let hours =
                        m.iter().map(|(h, b)| [*h, b.count, b.ok, b.errors, u64::from(b.on)]).collect::<Vec<_>>();
                    (id.clone(), hours)
                })
                .collect();
            let mut expected: BTreeMap<String, Vec<[u64; 2]>> = BTreeMap::new();
            let mut kinds: BTreeMap<String, Vec<HourKinds>> = BTreeMap::new();
            let mut extra: BTreeMap<String, Vec<[u64; 2]>> = BTreeMap::new();
            for (id, m) in &st.counters {
                for (h, b) in m {
                    if b.extra > 0 {
                        extra.entry(id.clone()).or_default().push([*h, b.extra]);
                    }
                    if b.expected > 0 {
                        expected.entry(id.clone()).or_default().push([*h, b.expected]);
                    }
                    if !b.kinds.is_empty() {
                        kinds.entry(id.clone()).or_default().push((*h, b.kinds.clone()));
                    }
                }
            }
            let cleared = st.cleared.iter().map(|(id, c)| (id.clone(), [c.at_ms, c.arrived])).collect();
            let (v, seq, problems) = (SAVED_V, st.seq, st.problems.clone());
            let saved = Saved { v, seq, counters, problems, expected, kinds, extra, cleared };
            st.saved_ms = now;
            st.dirty = false;
            serde_json::to_vec(&saved).map_err(std::io::Error::other)?
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        vault.write_file(path, LABEL, &plain).map_err(std::io::Error::other)
    }
}

/// Drops hours older than 7 days, connections beyond [`MAX_CONNECTIONS`] (those quiet longest), problems that ended
/// more than 7 days ago and the oldest beyond [`MAX_PROBLEMS`].
fn trim(st: &mut St, hour: u64, now: u64) {
    let first = (hour + 1).saturating_sub(HOURS);
    for m in st.counters.values_mut() {
        *m = m.split_off(&first);
    }
    st.counters.retain(|_, m| !m.is_empty());
    // (a clear older than the hours kept has no arrival left to leave out)
    st.cleared.retain(|_, c| c.at_ms / HOUR_MS >= first);
    if st.counters.len() > MAX_CONNECTIONS {
        let mut by_age: Vec<(u64, String)> =
            st.counters.iter().map(|(id, m)| (m.keys().next_back().copied().unwrap_or(0), id.clone())).collect();
        by_age.sort();
        let extra = st.counters.len() - MAX_CONNECTIONS;
        for (_, id) in by_age.into_iter().take(extra) {
            st.counters.remove(&id);
        }
    }
    st.problems.retain(|p| p.end_ms.is_none_or(|e| e + WEEK_MS >= now));
    if st.problems.len() > MAX_PROBLEMS {
        st.problems.sort_by_key(|p| p.start_ms);
        let extra = st.problems.len() - MAX_PROBLEMS;
        st.problems.drain(..extra);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_admin_of_some_cars_gets_their_bridges_and_the_rows_of_no_car_alone() {
        let all = json!({
            "read_ms": 1,
            "connections": [
                { "id": "smo:c1", "kind": "smo", "car": "c1", "status": "live" },
                { "id": "smo:c2", "kind": "smo", "car": "c2", "status": "problem" },
                { "id": "tesla:ta1", "kind": "tesla", "car": null, "status": "problem" },
                { "id": "wall_connector:wc1", "kind": "wall_connector", "car": null, "status": "live" },
                { "id": "release_check", "kind": "release_check", "car": null, "status": "idle" },
            ],
            "problems": [{ "connection": "smo:c2" }, { "connection": "tesla:ta1" }, { "connection": "smo:c1" }],
            "totals": { "live": 2, "problem": 2, "idle": 1 },
        });
        let mine = shown_for(|c| c == 1, all);
        let ids: Vec<&str> =
            mine["connections"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["smo:c1", "release_check"]);
        assert_eq!(mine["problems"], json!([{ "connection": "smo:c1" }]));
        assert_eq!(mine["totals"]["live"], 1);
        assert_eq!(mine["totals"]["problem"], 0);
        assert_eq!(mine["totals"]["idle"], 1);
    }

    #[test]
    fn a_saved_file_of_an_older_server_loses_the_problems_and_counters_of_the_map_tiles_and_the_address_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let now = 1_000 * WEEK_MS;
        let problem = |id: &str, connection: &str, end_ms: Option<u64>| Problem {
            id: id.into(),
            connection: connection.into(),
            kind: "x".into(),
            label: "A connection".into(),
            start_ms: now - HOUR_MS,
            end_ms,
            code: None,
            message: None,
        };
        let hour = now / HOUR_MS;
        let saved = Saved {
            v: 1,
            seq: 4,
            counters: BTreeMap::from([
                ("geocoding".to_string(), vec![[hour, 3, 2, 1, 1]]),
                ("tiles".to_string(), vec![[hour, 5, 5, 0, 1]]),
                ("mqtt".to_string(), vec![[hour, 7, 7, 0, 1]]),
            ]),
            problems: vec![
                problem("p1", "geocoding", None),
                problem("p2", "tiles", Some(now - 60_000)),
                problem("p3", "mqtt", Some(now - 60_000)),
                problem("p4", "geocoding", Some(now - 2 * HOUR_MS)),
            ],
            expected: BTreeMap::from([("geocoding".to_string(), vec![[hour, 2]])]),
            kinds: BTreeMap::new(),
            extra: BTreeMap::new(),
            cleared: BTreeMap::new(),
        };
        v.write_file(&data.join(FILE), LABEL, &serde_json::to_vec(&saved).unwrap()).unwrap();
        let t = Tracker::open(&data, v);
        let listed = t.problems_json(now);
        let ids: Vec<&str> = listed.iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["p3"], "only the problem of a connection the overview still has is kept");
        assert_eq!(t.sum("geocoding", 0, now), (0, 0, 0));
        assert_eq!(t.sum("tiles", 0, now), (0, 0, 0));
        assert_eq!(t.sum("mqtt", 0, now), (7, 7, 0));
        // a look at the rows afterwards brings none of them back
        t.observe(&[], now);
        assert!(t.problems_json(now).iter().all(|p| p["connection"] == "mqtt"));
    }

    /// The hours a Wall Connector's failed reads were counted too often in start again, once: a file of an older server
    /// loses those counts and keeps the other hours, the other connections and that it was on; one saved since does not.
    #[test]
    fn a_wall_connectors_miscounted_hours_are_put_right_once() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let now = 1_000 * WEEK_MS;
        let hour = now / HOUR_MS;
        let saved = Saved {
            v: 1,
            counters: BTreeMap::from([
                ("wall_connector:wc1".to_string(), vec![[hour - 1, 60, 56, 4, 1], [hour, 60, 60, 0, 1]]),
                ("tesla:ta1".to_string(), vec![[hour, 9, 7, 2, 1]]),
            ]),
            ..Saved::default()
        };
        v.write_file(&data.join(FILE), LABEL, &serde_json::to_vec(&saved).unwrap()).unwrap();
        let t = Tracker::open(&data, v.clone());
        assert_eq!(t.sum("wall_connector:wc1", 0, now), (60, 60, 0), "the hour with errors starts again");
        assert_eq!(t.sum("tesla:ta1", 0, now), (9, 7, 2));
        assert!(t.lock().counters["wall_connector:wc1"][&(hour - 1)].on, "it was on: the uptime stands");
        // an error of now, saved: kept at the next start
        t.record("wall_connector:wc1", now, 1, 1);
        t.save_if_due(now).unwrap();
        let again = Tracker::open(&data, v);
        assert_eq!(again.sum("wall_connector:wc1", 0, now), (61, 60, 1));
    }

    /// A CAN Bridge row as one look sees it: the logs that arrived (hour, how many), and the logs worked on, left out and
    /// left out for failing their check so far.
    fn bridge(arrivals: &[(u64, u64)], worked: u64, errors: u64, failed: u64) -> Row {
        let mut r = Row::new("smo:c1", Kind::Smo, "CAN Bridge: Test car", "uploads", "/settings/cars/c1#live-stream");
        r.car = Some(1);
        r.status = Status::Problem;
        r.reason = Some("quiet".into());
        let kinds = if failed > 0 { BTreeMap::from([("failed_check".to_string(), failed)]) } else { BTreeMap::new() };
        r.error_kinds = Some(kinds);
        r.arrivals = Some(arrivals.iter().copied().collect());
        r.reading = Reading { worked: Some(worked), errors: Some(errors), totals: true, ..Reading::default() };
        r
    }

    /// Clearing a CAN Bridge starts its counters again from now: the hours, the errors and their kinds are gone, the logs
    /// that had arrived (the upload server keeps them 7 days and every look counts them again) stay out of them, the
    /// logs that arrive after it are counted, the problem log is as it was, and all of it survives a save and a start.
    #[test]
    fn clearing_a_can_bridge_starts_its_counters_from_now_and_survives_a_start() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let t = Tracker::open(&data, v.clone());
        let now = 1_000 * WEEK_MS + 30 * 60_000;
        let hour = now / HOUR_MS;
        let all = |t: &Tracker, at: u64| t.sum("smo:c1", 0, at);
        // 4, 6 and 2 logs arrived 3 hours ago, 1 hour ago and this hour; two of them were left out (found by a look later)
        let before = [(hour - 3, 4), (hour - 1, 6), (hour, 2)];
        t.observe(&[bridge(&before, 10, 0, 0)], now - 60_000);
        t.observe(&[bridge(&before, 12, 2, 2)], now);
        assert_eq!(all(&t, now), (12, 10, 2));
        assert_eq!(t.detail("smo:c1", 0, now).1, vec![("failed_check".to_string(), 2)]);
        assert_eq!(t.problems_json(now).len(), 1, "the row is in a problem");

        t.clear(&bridge(&before, 12, 2, 2), now);
        assert_eq!(all(&t, now), (0, 0, 0), "the hours are gone");
        assert_eq!(t.detail("smo:c1", 0, now), (0, Vec::new()), "and the kinds with them");
        // looked at again: the logs that arrived before are not counted again, nothing else changed
        t.observe(&[bridge(&before, 12, 2, 2)], now + 60_000);
        assert_eq!(all(&t, now + 60_000), (0, 0, 0));
        assert_eq!(t.problems_json(now).len(), 1, "the problem log stays");
        assert_eq!(t.problems_json(now)[0]["resolved"], json!(false));

        // 3 more arrive this hour and 4 in the next; then one of the new logs is left out
        let next = now + HOUR_MS;
        let arrived = [(hour - 3, 4), (hour - 1, 6), (hour, 5), (hour + 1, 4)];
        t.observe(&[bridge(&arrived, 12, 2, 2)], next);
        assert_eq!(all(&t, next), (7, 7, 0), "3 of this hour and the 4 of the next, none of the old ones");
        t.observe(&[bridge(&arrived, 16, 3, 3)], next + 60_000);
        assert_eq!(all(&t, next + 60_000), (7, 6, 1), "the new error is on the newest hour with logs");
        assert_eq!(t.detail("smo:c1", 0, next).1, vec![("failed_check".to_string(), 1)]);

        // saved and started again: the same counters, and the old logs stay out
        t.save(next + 60_000).unwrap();
        let again = Tracker::open(&data, v);
        assert_eq!(all(&again, next + 60_000), (7, 6, 1));
        again.observe(&[bridge(&arrived, 16, 3, 3)], next + 120_000);
        again.observe(&[bridge(&arrived, 16, 3, 3)], next + 180_000);
        assert_eq!(all(&again, next + 180_000), (7, 6, 1), "what arrived before the clear is not counted again");
    }

    /// Clearing a connection that counts what its source reports (not a CAN Bridge): the hours go, and only what the
    /// source counts from now on is added.
    #[test]
    fn clearing_another_connection_counts_only_what_grows_after_it() {
        let t = Tracker::in_memory();
        let now = 1_000 * WEEK_MS + 30 * 60_000;
        let row = |count: u64, errors: u64| {
            let mut r = Row::new("mqtt", Kind::Mqtt, "MQTT broker", "messages", "/settings/integrations");
            r.status = Status::Live;
            r.reading = Reading { count: Some(count), errors: Some(errors), ..Reading::default() };
            r
        };
        t.observe(&[row(10, 0)], now - 120_000);
        t.observe(&[row(30, 4)], now - 60_000);
        assert_eq!(t.sum("mqtt", 0, now), (20, 16, 4));
        t.clear(&row(30, 4), now);
        assert_eq!(t.sum("mqtt", 0, now), (0, 0, 0));
        t.observe(&[row(30, 4)], now + 1_000);
        assert_eq!(t.sum("mqtt", 0, now + 1_000), (0, 0, 0), "a look with nothing new adds nothing");
        t.observe(&[row(35, 5)], now + 60_000);
        assert_eq!(t.sum("mqtt", 0, now + 60_000), (5, 4, 1));
        assert_eq!(t.sum("tesla:ta1", 0, now), (0, 0, 0));
    }

    /// A connection that is off now was on earlier in the span: clearing it drops its counts, not the hours it was seen
    /// on, so its uptime (worked out from the problem log, which stays) is as it was and not "never on" (`None`).
    #[test]
    fn clearing_a_connection_that_is_off_now_keeps_its_uptime() {
        let t = Tracker::in_memory();
        let now = 1_000 * WEEK_MS + 30 * 60_000;
        let row = |status: Status| {
            let mut r = Row::new("mqtt", Kind::Mqtt, "MQTT broker", "messages", "/settings/integrations");
            r.status = status;
            r.reading = Reading { count: Some(10), errors: Some(0), ..Reading::default() };
            r
        };
        // on 3 hours ago, in a problem from 2 hours ago to 1 hour ago, on again, and off now
        t.observe(&[row(Status::Live)], now - 3 * HOUR_MS);
        t.observe(&[row(Status::Problem)], now - 2 * HOUR_MS);
        t.observe(&[row(Status::Live)], now - HOUR_MS);
        t.observe(&[row(Status::Off)], now - 60_000);
        let (day, week) = (t.uptime("mqtt", Status::Off, now, DAY_MS), t.uptime("mqtt", Status::Off, now, WEEK_MS));
        assert_eq!((day, week), (Some(95.8), Some(99.4)), "an hour of the day in a problem");
        t.clear(&row(Status::Off), now);
        assert_eq!(t.sum("mqtt", 0, now), (0, 0, 0), "the counts are gone");
        assert_eq!(t.uptime("mqtt", Status::Off, now, DAY_MS), day, "the uptime of the day is as it was");
        assert_eq!(t.uptime("mqtt", Status::Off, now, WEEK_MS), week, "the uptime of the week is as it was");
        // one that was never on in the span has none, cleared or not
        t.clear(&row(Status::Off), now);
        assert_eq!(t.uptime("mqtt", Status::Off, now, HOUR_MS / 4), None, "off for the whole quarter hour");
        assert_eq!(t.uptime("tesla:ta1", Status::Off, now, DAY_MS), None);
    }

    #[test]
    fn growth_of_readings() {
        let old = Reading { count: Some(10), error_at: Some(5), ..Reading::default() };
        let new = Reading { count: Some(14), error_at: Some(7), ..Reading::default() };
        assert_eq!(new.since(&old), (4, 1));
        // a new day starts the counter again
        let new = Reading { count: Some(3), error_at: Some(5), ..Reading::default() };
        assert_eq!(new.since(&old), (3, 0));
        // errors counted by the source: the newest one is among them, not one more
        let old = Reading { count: Some(10), errors: Some(0), ..Reading::default() };
        let new = Reading { count: Some(11), errors: Some(1), error_at: Some(7), ..Reading::default() };
        assert_eq!(new.since(&old), (1, 1));
        // no counter: each new success or error is one try
        let old = Reading { ok_at: Some(1), ..Reading::default() };
        assert_eq!(Reading { ok_at: Some(2), ..Reading::default() }.since(&old), (1, 0));
        assert_eq!(Reading { error_at: Some(2), ok_at: Some(1), ..Reading::default() }.since(&old), (1, 1));
        assert_eq!(Reading::default().since(&Reading::default()), (0, 0));
    }

    #[test]
    fn bounded() {
        let t = Tracker::in_memory();
        let now = 1_000 * WEEK_MS;
        for i in 0..(MAX_CONNECTIONS as u64 + 10) {
            t.record(&format!("c{i}"), now - (i % 300) * HOUR_MS, 1, 0);
        }
        t.record("c0", now - 2 * WEEK_MS, 5, 0);
        {
            let mut st = t.lock();
            for i in 0..(MAX_PROBLEMS as u64 + 20) {
                st.problems.push(Problem {
                    id: format!("p{i}"),
                    connection: "c1".into(),
                    kind: "mqtt".into(),
                    label: "MQTT broker".into(),
                    start_ms: now - 1000 + i,
                    end_ms: None,
                    code: None,
                    message: None,
                });
            }
            st.problems.push(Problem {
                id: "old".into(),
                connection: "c1".into(),
                kind: "mqtt".into(),
                label: "MQTT broker".into(),
                start_ms: now - 3 * WEEK_MS,
                end_ms: Some(now - 2 * WEEK_MS),
                code: None,
                message: None,
            });
            trim(&mut st, now / HOUR_MS, now);
            assert!(st.counters.len() <= MAX_CONNECTIONS);
            assert!(st.counters.values().all(|m| m.len() as u64 <= HOURS));
            assert_eq!(st.problems.len(), MAX_PROBLEMS);
            assert!(st.problems.iter().all(|p| p.id != "old"));
        }
        assert_eq!(t.sum("c0", 0, now), (1, 1, 0), "older than 7 days dropped");
    }
}

/// A Tesla or TeslaFi account's name in the connections list: "Tesla account Home", but just the label when it
/// already names the service ("Tesla account", "TeslaFi"), never "Tesla account Tesla account".
fn account_name(what: &str, word: &str, label: &str) -> String {
    let l = label.trim();
    if l.is_empty() {
        return what.to_owned();
    }
    let lower = l.to_lowercase();
    let names_it =
        if word == "tesla" { lower.contains("tesla") && !lower.contains("teslafi") } else { lower.contains(word) };
    if names_it { l.to_owned() } else { format!("{what} {l}") }
}

#[cfg(test)]
mod account_name_tests {
    use super::account_name;

    #[test]
    fn a_label_that_names_the_service_is_not_said_twice() {
        assert_eq!(account_name("Tesla account", "tesla", "Tesla account"), "Tesla account");
        assert_eq!(account_name("Tesla account", "tesla", "My Tesla"), "My Tesla");
        assert_eq!(account_name("Tesla account", "tesla", "Home"), "Tesla account Home");
        assert_eq!(account_name("Tesla account", "tesla", "TeslaFi spare"), "Tesla account TeslaFi spare");
        assert_eq!(account_name("TeslaFi account", "teslafi", "TeslaFi"), "TeslaFi");
        assert_eq!(account_name("TeslaFi account", "teslafi", "Work"), "TeslaFi account Work");
        assert_eq!(account_name("TeslaFi account", "teslafi", " "), "TeslaFi account");
    }
}
