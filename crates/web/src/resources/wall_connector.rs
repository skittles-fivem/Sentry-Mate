//! The Tesla Wall Connector (Gen 3) input, for admins: `/api/v1/integrations/wall-connectors` (docs/ui-api.md,
//! "Integrations: Wall Connector"). Each connector is read over its local HTTP API by the [`wallconnector`] crate:
//! four `GET`s, nothing that changes it.
//!
//! | Route | |
//! |---|---|
//! | `GET`/`POST /integrations/wall-connectors` | the list; POST `{ name, host, cars?, place? }` adds one (201) |
//! | `POST /integrations/wall-connectors/test` | `{ host }`: reads `/api/1/version` once, before saving |
//! | `GET`/`PATCH`/`DELETE /integrations/wall-connectors/{id}` | one; PATCH `{ version, name?, host?, cars?, place?, paused? }`; DELETE `{ version }` |
//! | `GET /integrations/wall-connectors/{id}/readings` | its recent reads (a ring), for the incoming-data view |
//! | `POST /integrations/wall-connectors/{id}/pull` | "Pull now": its vitals read now (the same `GET`s) |
//! | `GET /integrations/wall-connectors/{id}/sessions` | its session log, newest first |
//!
//! All admin only, reads included (`/integrations` is in `policy::ADMIN_READS`): the answers carry the connector's
//! address and serial number (its identity). Adding, changing (pausing too) and removing ask for the admin's own
//! password again (`confirm_password` or the `X-Sentry-Mate-Password` header) and, with two-step sign-in on, a
//! code; a test takes the admin session alone (it stores nothing). Every change and test writes its own audit entry.
//! No secret exists: the connector has no password and nothing but the path is sent, over plain HTTP (its only
//! protocol), to an address on the local network only.
//!
//! What the other pages get from it: a charge's energy from the wall ([`wall_of_charge`], on the charge detail), the
//! car's live amps, volts and phases while it charges there ([`live_of_car`], on `/now`), the connections overview's
//! rows, and the admins' notices (unreachable, no API, an alert, a thermal foldback, a hot handle).

use crate::accounts_admin::{confirm_code, confirm_password};
use crate::ctx::Admin;
use crate::resources::notices::Notice;
use crate::units::{Temperature, c_to_f};
use crate::{ApiError, ApiResult, AppState, JsonBody, Viewer, ids};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use engine::Engine;
use model::{CarId, PlaceId};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;
use wallconnector::{Change, Connector, Draft, ProblemKind, ServiceError, Session, Status};

/// The Wall Connector input as the web side holds it (handed over with `Builder::service`).
pub type WallConnectorService = wallconnector::Service;

/// The input of a server, its files sealed with `vault` in `data/wall-connector`. Reads nothing until
/// [`WallConnectorService::start`], and nothing then without a connector added.
pub fn service(data: &std::path::Path, vault: Arc<vault::Vault>) -> WallConnectorService {
    service_with(data, vault, wallconnector::Options::default())
}

/// [`service`] with its own options (tests: a fake connector's port, fast pacing).
pub fn service_with(
    data: &std::path::Path,
    vault: Arc<vault::Vault>,
    opts: wallconnector::Options,
) -> WallConnectorService {
    wallconnector::Service::new(data, vault, opts)
}

/// Where every Wall Connector notice sends the admin: its section of Settings: Integrations.
pub const FIX_LINK: &str = "/settings/integrations#wall-connector";

/// The audit target of a connector.
pub fn target(id: &str) -> String {
    format!("wall-connector:{id}")
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/integrations/wall-connectors", get(list).post(add))
        .route("/api/v1/integrations/wall-connectors/test", post(test))
        .route("/api/v1/integrations/wall-connectors/{id}", get(one).patch(patch).delete(remove))
        .route("/api/v1/integrations/wall-connectors/{id}/readings", get(readings))
        .route("/api/v1/integrations/wall-connectors/{id}/pull", post(pull))
        .route("/api/v1/integrations/wall-connectors/{id}/sessions", get(sessions))
        .route("/api/v1/integrations/wall-connectors/{id}/sessions/{session}", get(session))
}

fn svc(app: &AppState) -> ApiResult<Arc<WallConnectorService>> {
    app.service::<WallConnectorService>()
}

fn failed(e: ServiceError) -> ApiError {
    match e {
        ServiceError::NotFound => ApiError::not_found("no_such_wall_connector"),
        ServiceError::Stale => ApiError::stale_version(0),
        ServiceError::BadHost => ApiError::invalid(
            "host",
            "Must be an IP address or a host name on your network (no http://, port or path).",
        ),
        ServiceError::HostTaken => {
            ApiError::conflict("host_taken", "A Wall Connector at that address is added already.")
        }
        ServiceError::TooMany => ApiError::invalid("host", "There are as many Wall Connectors as can be added."),
        ServiceError::NotReading => {
            ApiError::conflict("not_reading", "This Wall Connector is not read now (it is paused, or reading is off).")
        }
        ServiceError::Store(e) => ApiError::server(format!("wall connector: {e}")),
    }
}

/// [`failed`], a stale version answered with the connector's current one.
fn failed_at(s: &WallConnectorService, id: &str, e: ServiceError) -> ApiError {
    match e {
        ServiceError::Stale => ApiError::stale_version(s.get(id).map_or(0, |(c, _)| c.version)),
        e => failed(e),
    }
}

fn word<T: Serialize>(t: &T) -> Value {
    serde_json::to_value(t).unwrap_or(Value::Null)
}

/// A connector as the API answers it (for admins: with its address and serial number).
pub fn view(c: &Connector, st: &Status) -> Value {
    let lifetime = st.lifetime.as_ref().map(|l| {
        json!({
            "energy_kwh": l.energy_wh.map(|wh| wh / 1000.0),
            "charge_starts": l.charge_starts,
            "contactor_cycles": l.contactor_cycles,
            "contactor_cycles_loaded": l.contactor_cycles_loaded,
            "connector_cycles": l.connector_cycles,
            "thermal_foldbacks": l.thermal_foldbacks,
            "alert_count": l.alert_count,
            "avg_startup_temp_c": l.avg_startup_temp,
            "uptime_s": l.uptime_s,
            "charging_time_s": l.charging_time_s,
            "at_ms": st.lifetime_ms,
        })
    });
    let wifi = st.wifi.as_ref().map(|w| {
        json!({
            "ssid": w.wifi_ssid,
            "signal_strength_pct": w.wifi_signal_strength,
            "rssi_dbm": w.wifi_rssi,
            "snr_db": w.wifi_snr,
            "connected": w.wifi_connected,
            "internet": w.internet,
            "at_ms": st.wifi_ms,
        })
    });
    let market = c.market();
    let vitals = st.vitals.as_ref().map(|v| {
        json!({
            "contactor_closed": v.contactor_closed,
            "vehicle_connected": v.vehicle_connected,
            "current_a": v.current(),
            "voltage_v": v.voltage(),
            "phases": v.phases(market),
            "power_kw": v.power_kw(market),
            "grid_hz": v.grid_hz,
            "session_energy_kwh": v.session_energy_wh.map(|wh| wh / 1000.0),
            "session_s": v.session_s,
            "handle_temp_c": v.handle_temp_c,
            "pcba_temp_c": v.pcba_temp_c,
            "mcu_temp_c": v.mcu_temp_c,
            "evse_state": v.evse_state,
            "uptime_s": v.uptime_s,
            "at_ms": st.vitals_ms,
        })
    });
    json!({
        "id": c.id,
        "name": c.name,
        "host": c.host,
        "cars": c.cars.iter().map(|x| ids::car(*x)).collect::<Vec<_>>(),
        "place": c.place.map(ids::place),
        "paused": c.paused,
        "version": c.version,
        "added_ms": c.added_ms,
        "firmware_version": st.firmware_version.clone().or_else(|| c.identity.firmware_version.clone()),
        "part_number": c.identity.part_number,
        "serial_number": c.identity.serial_number,
        "status": {
            "state": st.state.word(),
            "last_contact_ms": st.last_contact_ms,
            "last_error": word(&st.last_error),
            "failing_since_ms": st.failing_since_ms,
            "next_ms": st.next_ms,
            "pace_s": st.pace_s,
            "reads": st.reads,
            "errors": st.errors,
        },
        "wifi": wifi,
        "vitals": vitals,
        "session": st.session.as_ref().map(session_view),
        "lifetime": lifetime,
        "alerts": st.vitals.as_ref().map(|v| v.current_alerts.clone()).unwrap_or_default(),
    })
}

fn session_view(s: &Session) -> Value {
    json!({
        "id": s.id.to_string(),
        "start_ms": s.start_ms,
        "end_ms": s.end_ms,
        "last_ms": s.last_ms,
        "energy_kwh": s.energy_kwh(),
        "energy_source": word(&s.energy_source),
        "current_peak_a": s.current_peak_a,
        "current_avg_a": s.current_avg_a,
        "voltage_avg_v": s.voltage_avg_v,
        "phases": s.phases,
        "handle_temp_max_c": s.handle_temp_max_c,
        "pcba_temp_max_c": s.pcba_temp_max_c,
        "charged": s.charged,
    })
}

/// Why an admin of some cars may not add, change, test or remove a Wall Connector.
const EVERY_CAR: &str =
    "Only an admin who sees every car can add, change or remove a Wall Connector: it may charge any car.";

/// Whether `v` may read connector `c` here (its settings, reads and session log): an admin who sees every car each
/// one, an admin of some cars one that names cars, all of them theirs (one that names no car, or another car, may
/// have charged a car they do not see: its reads and sessions would say when).
pub fn admin_sees(v: &Viewer, c: &Connector) -> bool {
    v.sees_every_car() || (!c.cars.is_empty() && c.cars.iter().all(|car| v.sees(*car)))
}

/// Connector `id` for `v` ([`admin_sees`]): another answers as one that does not exist.
fn seen(s: &WallConnectorService, v: &Viewer, id: &str) -> ApiResult<(Connector, wallconnector::Status)> {
    s.get(id).ok().filter(|(c, _)| admin_sees(v, c)).ok_or_else(|| ApiError::not_found("no_such_wall_connector"))
}

async fn list(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    let s = svc(&app)?;
    app.blocking(move |_| {
        let items: Vec<Value> = s.list().iter().filter(|(c, _)| admin_sees(&v, c)).map(|(c, st)| view(c, st)).collect();
        Ok(Json(json!({
            "items": items,
            "max": wallconnector::store::MAX_CONNECTORS,
            "reads": wallconnector::Read::ALL.iter().map(|r| r.path()).collect::<Vec<_>>(),
            "pace": { "active_s": 5, "idle_s": 60 },
        })))
    })
    .await
}

async fn one(State(app): State<AppState>, Admin(v): Admin, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let s = svc(&app)?;
    app.blocking(move |_| {
        let (c, st) = seen(&s, &v, &id)?;
        Ok(Json(view(&c, &st)))
    })
    .await
}

/// `GET .../{id}/readings`: the recent reads, oldest first (at most [`wallconnector::poller::RING`]); each `{ t_ms,
/// read, ok, error?, took_ms, values? }`, never a serial number. The incoming-data view of the integration lists
/// these.
async fn readings(State(app): State<AppState>, Admin(v): Admin, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let s = svc(&app)?;
    app.blocking(move |_| {
        seen(&s, &v, &id)?;
        let items = s.readings(&id).map_err(failed)?;
        Ok(Json(json!({ "items": items, "max": wallconnector::poller::RING })))
    })
    .await
}

/// `POST .../{id}/pull` `{}`: the connector's vitals read now (the same `GET`s as ever, its wait cut short). The
/// answer `{ state: read|failed|busy, at_ms, data_ms, code, message, repeated, pending }`: a pull under way is
/// joined, one within 15 s of the last gives that one's outcome again (`repeated`); `pending` after 25 s (ask again).
/// `409 not_reading` when it is paused.
async fn pull(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&[])?;
    let s = svc(&app)?;
    {
        let (s, id, v) = (s.clone(), id.clone(), v.clone());
        app.blocking(move |_| seen(&s, &v, &id).map(|_| ())).await?;
    }
    let o = s.pull(&id, super::tesla::PULL_WAIT).await.map_err(failed)?;
    // (a read like the task's own: nothing changes)
    v.mark_audited();
    Ok(Json(word(&o)))
}

/// `GET .../{id}/sessions?limit=`: the session log, newest first (50 by default, 1000 at most).
async fn sessions(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    p: crate::Params,
) -> ApiResult<Json<Value>> {
    let limit = p.uint("limit", 1, 1000)?.unwrap_or(50) as usize;
    let s = svc(&app)?;
    app.blocking(move |_| {
        seen(&s, &v, &id)?;
        let all = s.sessions(&id).map_err(failed)?;
        let items: Vec<Value> = all.iter().take(limit).map(session_view).collect();
        Ok(Json(json!({ "items": items, "total": all.len() })))
    })
    .await
}

/// `GET .../{id}/sessions/{session}`: one session with its curve (`points: [{ t_ms, current_a, voltage_v,
/// power_kw, energy_wh, handle_temp_c }]`, at most 400; kept for the newest sessions only, empty on older ones).
async fn session(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path((id, session)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let n: u64 = session.parse().map_err(|_| ApiError::not_found("no_such_session"))?;
    let s = svc(&app)?;
    app.blocking(move |_| {
        seen(&s, &v, &id)?;
        let x = s.session(&id, n).map_err(|e| match e {
            ServiceError::NotFound => ApiError::not_found("no_such_session"),
            e => failed(e),
        })?;
        let mut v = session_view(&x);
        v["points"] = word(&x.points);
        Ok(Json(v))
    })
    .await
}

/// The admin's password again (and two-step code), off the async threads.
async fn reconfirm(app: &AppState, v: &Viewer, body: &JsonBody, headers: &HeaderMap) -> ApiResult<()> {
    let password = confirm_password(Some(body), headers)?;
    let code = confirm_code(Some(body), headers)?;
    let v2 = v.clone();
    app.blocking(move |app| Ok(app.accounts.confirm(v2.signed_in(), &password, code.as_deref())?)).await
}

/// The place of a body (`null`: none), checked to exist.
fn place_of(app: &AppState, body: &JsonBody) -> ApiResult<Option<Option<PlaceId>>> {
    match body.get("place") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(t)) => {
            let p = ids::parse_place(t).ok_or_else(|| ApiError::bad_input("place", "Must be a place id or null."))?;
            let e = app.service::<Engine>()?;
            if e.db().place(p).ok().flatten().is_none() {
                return Err(ApiError::invalid("place", "No such place."));
            }
            Ok(Some(Some(p)))
        }
        Some(_) => Err(ApiError::bad_input("place", "Must be a place id or null.")),
    }
}

/// The cars of a body (a list of car ids; `"all"` or `[]`: whichever car charges there), each checked.
fn cars_of(app: &AppState, v: &Viewer, body: &JsonBody) -> ApiResult<Option<Vec<CarId>>> {
    Ok(body.cars_checked(app, v, "cars")?.map(Option::unwrap_or_default))
}

fn name_of(body: &JsonBody) -> ApiResult<Option<String>> {
    let n = body.str("name")?.map(str::to_string);
    if let Some(n) = &n
        && n.chars().count() > wallconnector::MAX_NAME
    {
        return Err(ApiError::invalid("name", "At most 64 characters."));
    }
    Ok(n)
}

fn describe(app: &AppState, c: &Connector) -> String {
    let cars = if c.cars.is_empty() {
        "whichever car charges there".to_string()
    } else {
        c.cars.iter().map(|x| app.car_name(*x)).collect::<Vec<_>>().join(", ")
    };
    format!("{} at {}, for {cars}", c.name, c.host)
}

/// `POST /integrations/wall-connectors` `{ name, host, cars?, place?, confirm_password, code? }` (201).
async fn add(State(app): State<AppState>, Admin(v): Admin, headers: HeaderMap, body: JsonBody) -> ApiResult<Response> {
    body.only(&["name", "host", "cars", "place", "confirm_password", "code"])?;
    v.every_car(EVERY_CAR)?;
    let host = body.req_str("host")?.to_string();
    if wallconnector::http::host_ok(&host).is_none() {
        return Err(failed(ServiceError::BadHost));
    }
    let name = name_of(&body)?.unwrap_or_default();
    let cars = cars_of(&app, &v, &body)?.unwrap_or_default();
    let place = place_of(&app, &body)?.flatten();
    reconfirm(&app, &v, &body, &headers).await?;
    let s = svc(&app)?;
    let c = {
        let s = s.clone();
        app.blocking(move |_| s.add(Draft { name, host, cars, place }).map_err(failed)).await?
    };
    let summary = {
        let c = c.clone();
        app.blocking(move |app| Ok(format!("Added the Wall Connector {}: it is read from now on.", describe(app, &c))))
            .await?
    };
    v.audit(&app, "wall-connector-added", Some(&target(&c.id)), &summary).await?;
    let st = {
        let (s, c) = (s.clone(), c.clone());
        app.blocking(move |_| Ok(s.status_for(&c))).await?
    };
    Ok((StatusCode::CREATED, Json(view(&c, &st))).into_response())
}

/// `PATCH .../{id}` `{ version, name?, host?, cars?, place?, paused?, confirm_password, code? }`.
async fn patch(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["version", "name", "host", "cars", "place", "paused", "confirm_password", "code"])?;
    {
        let (s, v, id) = (svc(&app)?, v.clone(), id.clone());
        app.blocking(move |_| seen(&s, &v, &id).map(|_| ())).await?;
    }
    v.every_car(EVERY_CAR)?;
    let version = body.version()?;
    let host = body.str("host")?.map(str::to_string);
    if let Some(h) = &host
        && wallconnector::http::host_ok(h).is_none()
    {
        return Err(failed(ServiceError::BadHost));
    }
    let change = Change {
        name: name_of(&body)?,
        host,
        cars: cars_of(&app, &v, &body)?,
        place: place_of(&app, &body)?,
        paused: body.bool("paused")?,
    };
    let s = svc(&app)?;
    {
        let (s, id) = (s.clone(), id.clone());
        app.blocking(move |_| s.get(&id).map(|_| ()).map_err(failed)).await?;
    }
    reconfirm(&app, &v, &body, &headers).await?;
    let (before, after) = {
        let (s, id) = (s.clone(), id.clone());
        app.blocking(move |_| s.change(&id, version, change).map_err(|e| failed_at(&s, &id, e))).await?
    };
    let t = target(&id);
    if before.paused != after.paused {
        let (what, summary) = if after.paused {
            ("wall-connector-paused", format!("Paused the Wall Connector {}: nothing is read from it.", after.name))
        } else {
            ("wall-connector-resumed", format!("Resumed the Wall Connector {}.", after.name))
        };
        v.audit(&app, what, Some(&t), &summary).await?;
    }
    let mut was = before.clone();
    was.paused = after.paused;
    was.version = after.version;
    if was != after {
        let summary = {
            let (b, a) = (before.clone(), after.clone());
            app.blocking(move |app| Ok(format!("Changed the Wall Connector {}: now {}.", b.name, describe(app, &a))))
                .await?
        };
        v.audit(&app, "wall-connector-changed", Some(&t), &summary).await?;
    }
    if before.paused == after.paused && was == after {
        v.mark_audited();
    }
    // (its open session as every other view reads it for the part number, not the poller's own copy)
    let st = {
        let (s, after) = (s.clone(), after.clone());
        app.blocking(move |_| Ok(s.status_for(&after))).await?
    };
    Ok(Json(view(&after, &st)))
}

/// `DELETE .../{id}` `{ version, confirm_password, code? }`: stops reading it and deletes its settings and session
/// log. Charges keep nothing of it (their energy from the wall is worked out when they are read).
async fn remove(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["version", "confirm_password", "code"])?;
    let version = body.version()?;
    let s = svc(&app)?;
    {
        let (s, v, id) = (s.clone(), v.clone(), id.clone());
        app.blocking(move |_| seen(&s, &v, &id).map(|_| ())).await?;
    }
    v.every_car(EVERY_CAR)?;
    reconfirm(&app, &v, &body, &headers).await?;
    let c = {
        let (s, id) = (s.clone(), id.clone());
        app.blocking(move |_| s.remove(&id, version).map_err(|e| failed_at(&s, &id, e))).await?
    };
    let summary = format!("Removed the Wall Connector {}: its settings and session log are deleted here.", c.name);
    v.audit(&app, "wall-connector-removed", Some(&target(&id)), &summary).await?;
    Ok(Json(json!({ "deleted": true })))
}

/// `POST .../test` `{ host }`: one read of `/api/1/version`. `{ ok, firmware_version, part_number, serial_number }`,
/// or `{ ok: false, error: { code, message } }` (`no_api`: it answers 404, so it is no Gen 3 Wall Connector).
async fn test(State(app): State<AppState>, Admin(v): Admin, body: JsonBody) -> ApiResult<Json<Value>> {
    body.only(&["host"])?;
    v.every_car(EVERY_CAR)?;
    let host = body.req_str("host")?.to_string();
    let Some(h) = wallconnector::http::host_ok(&host) else { return Err(failed(ServiceError::BadHost)) };
    let s = svc(&app)?;
    let out = match s.test(&h).await {
        Ok(ver) => json!({
            "ok": true,
            "host": h,
            "firmware_version": ver.firmware_version,
            "part_number": ver.part_number,
            "serial_number": ver.serial_number,
        }),
        Err(e) => json!({ "ok": false, "host": h, "error": { "code": e.code(), "message": e.message() } }),
    };
    let how = if out["ok"] == json!(true) { "it answered as a Wall Connector" } else { "it did not answer as one" };
    v.audit(&app, "wall-connector-tested", None, &format!("Tested a Wall Connector at {h}: {how}.")).await?;
    Ok(Json(out))
}

// ---------------------------------------------------------------- for the other pages

/// Whether account `id` reads temperatures in °F: its own choice, else the server's.
fn in_fahrenheit(app: &AppState, id: accounts::AccountId) -> bool {
    let own = app.prefs.own(id).unwrap_or_default();
    match own.get("units").and_then(|u| u.get("temperature")).and_then(Value::as_str) {
        Some(w) => w == "f",
        None => app.defaults().units.temperature == Temperature::F,
    }
}

/// A temperature in words, in °F or °C.
fn degrees(c: f64, fahrenheit: bool) -> String {
    if fahrenheit { format!("{:.0} °F", c_to_f(c)) } else { format!("{c:.0} °C") }
}

/// The notices of the connectors now, as account `reader` (an admin) reads them: temperatures in its unit.
pub fn notices(app: &AppState, reader: accounts::AccountId) -> Vec<Notice> {
    let Ok(s) = svc(app) else { return Vec::new() };
    let problems = s.problems();
    let fahrenheit = !problems.is_empty() && in_fahrenheit(app, reader);
    problems
        .into_iter()
        .map(|p| {
            let (code, level, message) = match p.kind {
                ProblemKind::Unreachable => (
                    "wall_connector_unreachable",
                    "warning",
                    format!(
                        "The Wall Connector {} cannot be read ({}): check that it is on and on this network, and its \
                         address. The server tries again by itself.",
                        p.name, p.detail
                    ),
                ),
                ProblemKind::NoApi => (
                    "wall_connector_no_api",
                    "warning",
                    format!(
                        "The device at the Wall Connector {}'s address has no Wall Connector API. A Gen 2 Wall \
                         Connector has none: only the Gen 3 Wall Connector can be read.",
                        p.name
                    ),
                ),
                ProblemKind::Alert => (
                    "wall_connector_alert",
                    "warning",
                    format!("The Wall Connector {} reports an alert: {}.", p.name, p.detail),
                ),
                ProblemKind::ThermalFoldback => (
                    "wall_connector_thermal_foldback",
                    "warning",
                    format!(
                        "The Wall Connector {} slowed charging for heat {} time{} in the last days (a thermal \
                         foldback). Check the wiring and the handle for heat, or ask an electrician.",
                        p.name,
                        p.detail,
                        if p.detail == "1" { "" } else { "s" }
                    ),
                ),
                ProblemKind::HandleHot => (
                    "wall_connector_handle_hot",
                    "warning",
                    format!(
                        "The Wall Connector {}'s handle reached {} (over {}). Check the handle and the car's charge \
                         port.",
                        p.name,
                        p.detail.parse::<f64>().map_or_else(|_| p.detail.clone(), |c| degrees(c, fahrenheit)),
                        degrees(wallconnector::HANDLE_HOT_C, fahrenheit)
                    ),
                ),
            };
            Notice {
                code,
                level,
                message,
                since_ms: p.since_ms,
                fix_link: Some(FIX_LINK.into()),
                detail: Some(json!({ "connector": p.connector, "kind": p.kind, "value": p.detail })),
            }
        })
        .collect()
}

/// The `/network` rows: one `wall_connector` row per connector (`host` as saved, `enabled` while read).
pub fn network_rows(app: &AppState) -> Vec<Value> {
    let Ok(s) = svc(app) else { return Vec::new() };
    s.list()
        .into_iter()
        .map(|(c, st)| {
            json!({ "purpose": "wall_connector", "host": c.host, "enabled": !c.paused,
                    "last_used_ms": st.last_contact_ms })
        })
        .collect()
}

/// The server's upkeep: the car each ended Wall Connector session was found to charge is kept on it
/// ([`super::wall_connector_report::remember`]).
pub fn remember_cars(app: &AppState) {
    remember_cars_at(app, wallconnector::now_ms());
}

/// [`remember_cars`] as at `now_ms` (tests).
pub fn remember_cars_at(app: &AppState, now_ms: u64) {
    let (Ok(s), Ok(e)) = (svc(app), app.service::<Engine>()) else { return };
    super::wall_connector_report::remember(&e, &s, now_ms);
}

/// What the Wall Connector charging `car` shows now, for its `/now` (`null` when none does). It fails closed, so
/// one car's account never sees another car's charge:
/// - only while the car itself says it is plugged in or charging AC, at the connector's place, and never while the
///   contactor is closed but this car is not charging;
/// - when the connector may charge another car (it names one, or names none) or has no place (it could be
///   anywhere), only when the open session is found to be this car's (its charges and live values, or an admin's
///   word: [`super::wall_connector_report::attributed`]), whatever the other cars say about themselves.
pub fn live_of_car(app: &AppState, e: &Engine, car: CarId, view: &engine::query::now::NowView) -> Value {
    let Ok(s) = svc(app) else { return Value::Null };
    let place = view.location.as_ref().and_then(|l| l.place.as_ref()).and_then(|p| crate::ids::parse_place(&p.id));
    let ac = view.charge.kind.as_ref().is_none_or(|k| k.value != "dc");
    let plugged = view.charge.plugged.as_ref().is_some_and(|p| p.value);
    let charging = view.state == "charging";
    if !(plugged || charging) || !ac {
        return Value::Null;
    }
    // (each connector that could be the car's, the one at its place first: the first whose session is the car's)
    for live in s.lives_for(car, place) {
        if let Some(v) = live_shown(e, &s, car, charging, live, app.now()) {
            return v;
        }
    }
    Value::Null
}

/// One connector's live block for `car` ([`live_of_car`]), when it may be shown.
fn live_shown(
    e: &Engine,
    s: &WallConnectorService,
    car: CarId,
    charging: bool,
    live: wallconnector::Live,
    now_ms: u64,
) -> Option<Value> {
    // current flowing while this car does not charge: another car's charge
    if live.contactor_closed && !charging {
        return None;
    }
    let (c, _) = s.get(&live.connector).ok()?;
    let shared = c.place.is_none() || c.cars.is_empty() || c.cars.iter().any(|o| *o != car);
    if shared {
        let start = live.session_start_ms?;
        let rows = super::wall_connector_report::attributed(e, s, Some(&c.id), start, now_ms + 1, now_ms);
        if !rows.iter().any(|a| a.session.id == start && a.car == Some(car)) {
            return None;
        }
    }
    Some(word(&live))
}

/// The share (0 to 1) of session `s`'s energy that went to the charge `id` of `charges`, the charges the session gave:
/// by their energy from the grid where the car measured it of each (a top-up that warmed the car took energy and left
/// next to none in the pack), else by their energy into the pack, each counted for the part of its time in the session
/// (a charge may go on over two sessions), or by the time they share with it when the energy of one is not known.
pub(super) fn share_of(e: &Engine, s: &Session, charges: &[model::Charge], id: u64) -> f64 {
    if let [only] = charges {
        return if only.id == id { 1.0 } else { 0.0 };
    }
    let in_session = |c: &model::Charge| s.overlap_ms(c.start_ms, c.end_ms).max(1) as f64;
    // (both as the charge's page shows them: a charge the car's own data has no part of holds the wall's power as what
    // went into the pack)
    let known = |k: Option<f64>| k.filter(|k| *k > 0.0);
    let pack: Vec<Option<f64>> =
        charges.iter().map(|c| known(engine::query::charges::energy_into_pack(e, c))).collect();
    // (one that is less than what went into the pack is not all of the charge's)
    let grid: Vec<Option<f64>> = charges
        .iter()
        .zip(&pack)
        .map(|(c, p)| known(engine::query::charges::energy_from_grid(e, c)).filter(|g| *g >= p.unwrap_or(0.0)))
        .collect();
    let of = [grid, pack].into_iter().find(|v| v.iter().all(Option::is_some));
    let weight = |(i, c): (usize, &model::Charge)| match of.as_ref().and_then(|v| v.get(i).copied().flatten()) {
        Some(k) => k * in_session(c) / c.end_ms.saturating_sub(c.start_ms).max(1) as f64,
        None => in_session(c),
    };
    let all: f64 = charges.iter().enumerate().map(weight).sum();
    charges.iter().enumerate().find(|(_, c)| c.id == id).map_or(0.0, |x| weight(x) / all)
}

/// A charge's energy from the wall, for its detail: `{ connector, name, energy_kwh, efficiency, losses_kwh, cost,
/// currency, ... source }`, or `null` when no connector session is this charge's. The sessions are those
/// [`super::wall_connector_report::attributed`] gives this charge (the report's own): never a DC charge's, never
/// one at another place than the connector's, never a session said or found to be another car's. A session that gave
/// several charges (a car asleep in the middle has its charge in parts) gives this one its share ([`share_of`]).
pub fn wall_of_charge(app: &AppState, e: &Engine, ch: &model::Charge) -> Value {
    let Ok(s) = svc(app) else { return Value::Null };
    if ch.kind == Some(model::ChargeKind::Dc) {
        return Value::Null;
    }
    let rows = super::wall_connector_report::attributed(e, &s, None, ch.start_ms, ch.end_ms, app.now());
    // (the charge as its sessions have it, with what an import filled: without its position it has no price)
    let own = rows.iter().filter(|a| a.car == Some(ch.car)).flat_map(|a| &a.charges).find(|x| x.id == ch.id);
    let Some(ch) = own else { return Value::Null };
    // each connector's sessions of this charge, and the energy they gave it
    let mut by: std::collections::BTreeMap<String, (Connector, Vec<&Session>, f64)> = std::collections::BTreeMap::new();
    for a in rows.iter().filter(|a| a.car == Some(ch.car) && a.charges.iter().any(|x| x.id == ch.id)) {
        let of = by.entry(a.connector.id.clone()).or_insert_with(|| (a.connector.clone(), Vec::new(), 0.0));
        of.1.push(&a.session);
        of.2 += a.session.energy_kwh().unwrap_or(0.0) * share_of(e, &a.session, &a.charges, ch.id);
    }
    let best = by
        .values()
        .max_by_key(|(_, ss, _)| ss.iter().map(|x| x.overlap_ms(ch.start_ms, ch.end_ms)).sum::<u64>())
        .and_then(|(c, ss, kwh)| Some((wallconnector::WallEnergy::of(c, ss, ch.start_ms, ch.end_ms)?, *kwh)));
    let Some((mut w, kwh)) = best else { return Value::Null };
    w.energy_kwh = kwh;
    let round = |x: f64, places: i32| (x * 10f64.powi(places)).round() / 10f64.powi(places);
    let pack = engine::query::charges::energy_into_pack(e, ch);
    let efficiency = w.efficiency(pack);
    let losses = efficiency.and(pack).map(|a| round((w.energy_kwh - a).max(0.0), 3));
    let efficiency = efficiency.map(|e| round(e, 4));
    // the place's price over the wall's kWh, as the report gives it to this charge's sessions there
    let cost = super::wall_connector_report::cost_within(e, ch, &rows, |a| a.connector.id == w.connector);
    let mut v = word(&w);
    if let Value::Object(m) = &mut v {
        m.insert("sessions".into(), json!(w.sessions.iter().map(u64::to_string).collect::<Vec<_>>()));
        m.insert("efficiency".into(), json!(efficiency));
        m.insert("losses_kwh".into(), json!(losses));
        m.insert("cost".into(), json!(cost.as_ref().map(|c| c.0)));
        m.insert("currency".into(), json!(cost.as_ref().map(|c| c.1.clone())));
    }
    v
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use wallconnector::Vitals;

    fn connector(part: Option<&str>) -> Connector {
        Connector {
            id: "wc1".into(),
            name: "Garage".into(),
            host: "192.0.2.50".into(),
            cars: vec![1],
            place: None,
            paused: false,
            added_ms: 1,
            version: 1,
            identity: wallconnector::Identity { part_number: part.map(String::from), ..Default::default() },
            foldbacks_seen: None,
            known_market: Default::default(),
        }
    }

    fn status(json: &[u8]) -> Status {
        Status { vitals: Some(Vitals::parse(json).unwrap()), vitals_ms: Some(1_000), ..Status::default() }
    }

    #[test]
    fn a_connectors_card_says_one_phase_and_the_cars_power_for_a_north_american_unit() {
        let body = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../wallconnector/tests/fixtures/gen3_north_america_48a_vitals.json"
        ))
        .unwrap();
        for part in [Some("1457768-02-H"), None] {
            let v = view(&connector(part), &status(&body))["vitals"].clone();
            assert_eq!(
                (v["phases"].clone(), v["current_a"].clone(), v["voltage_v"].clone()),
                (json!(1), json!(48.5), json!(238.7))
            );
            let kw = v["power_kw"].as_f64().unwrap();
            assert!((kw - 11.57695).abs() < 1e-9, "{part:?}: {kw}");
        }
    }

    #[test]
    fn a_three_phase_connectors_card_says_three_and_adds_its_phases() {
        let eu = br#"{"contactor_closed": true, "grid_v": 230.0, "vehicle_current_a": 16.0, "currentA_a": 16.0,
                      "currentB_a": 16.0, "currentC_a": 16.0, "voltageA_v": 230.0, "voltageB_v": 230.0, "voltageC_v": 230.0}"#;
        let v = view(&connector(Some("1529455-02-D")), &status(eu))["vitals"].clone();
        assert_eq!(v["phases"], json!(3));
        assert!((v["power_kw"].as_f64().unwrap() - 11.04).abs() < 1e-9);
        // one phase on the same supply says one phase
        let single = br#"{"contactor_closed": true, "grid_v": 230.0, "vehicle_current_a": 16.0, "currentA_a": 16.0,
                          "currentB_a": 0.0, "currentC_a": 0.0, "voltageA_v": 230.0, "voltageB_v": 230.0, "voltageC_v": 230.0}"#;
        let v = view(&connector(Some("1529455-02-D")), &status(single))["vitals"].clone();
        assert_eq!(v["phases"], json!(1));
        assert!((v["power_kw"].as_f64().unwrap() - 3.68).abs() < 1e-9);
        // a car on two of the three phases says two and adds those two
        let two = br#"{"contactor_closed": true, "grid_v": 230.0, "vehicle_current_a": 16.0, "currentA_a": 16.0,
                       "currentB_a": 16.0, "currentC_a": 0.0, "voltageA_v": 230.0, "voltageB_v": 230.0, "voltageC_v": 230.0}"#;
        let v = view(&connector(Some("1529455-02-D")), &status(two))["vitals"].clone();
        assert_eq!(v["phases"], json!(2));
        assert!((v["power_kw"].as_f64().unwrap() - 7.36).abs() < 1e-9);
    }

    /// Vitals that look three phase (three supply voltages and three currents) at a connector the part number says
    /// is single phase: the card goes by the connector's market (`c.market()`), not by the vitals alone.
    #[test]
    fn a_connectors_card_goes_by_its_part_number_where_the_vitals_look_three_phase() {
        let looks = br#"{"contactor_closed": true, "grid_v": 240.0, "vehicle_current_a": 32.0, "currentA_a": 32.0,
                        "currentB_a": 31.0, "currentC_a": 30.0, "voltageA_v": 240.0, "voltageB_v": 241.0, "voltageC_v": 239.0}"#;
        let na = view(&connector(Some("1457768-02-H")), &status(looks))["vitals"].clone();
        assert_eq!(na["phases"], json!(1));
        assert!((na["power_kw"].as_f64().unwrap() - 32.0 * 240.0 / 1000.0).abs() < 1e-9, "{na}");
        for part in [Some("1529455-02-D"), None] {
            let v = view(&connector(part), &status(looks))["vitals"].clone();
            assert_eq!(v["phases"], json!(3), "{part:?}");
            assert!((v["power_kw"].as_f64().unwrap() - 22.321).abs() < 1e-9, "{part:?}: {v}");
        }
    }
}
