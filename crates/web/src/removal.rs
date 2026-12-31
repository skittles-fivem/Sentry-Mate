//! Removing a car and everything recorded for it, for good (docs/security.md, "Removing a car"). An admin who sees
//! every car asks for it; nothing is deleted while the server runs:
//!
//! 1. `DELETE /api/v1/cars/{car}` checks the version, the name typed again, what may not be under way ([`blockers`])
//!    and the password, writes the audit line `car-remove-started` and then a durable note ([`engine::removal`]),
//!    and answers `202`. The note is the point of no return; without it nothing has changed.
//! 2. The program starts itself again. Before anything of the new start runs it takes the car out of everything
//!    ([`settings_offline`] and [`files_offline`] are the web side's part of it).
//! 3. The new start does what takes long or needs the network in the background ([`spawn_finish`]), looks once more
//!    that nothing is left, writes `car-removed` and drops the note.
//!
//! `GET /api/v1/system/car-removals` lists the notes (none: done), `GET /api/v1/cars/{car}/removal-preview` what the
//! dialog has to say first. Every part here may run again after a stop at any point, and touches nothing that does not
//! name the car: another car's data is never the car's.

use crate::ctx::{Admin, CarParam, JsonBody, Viewer, audit_details, target};
use crate::events::{Event, FleetChange};
use crate::resources::notices::Notice;
use crate::resources::{fleet, imports, live_link, mqtt, mqtt_broker, overview, settings, stream_deck, wall_connector};
use crate::{ApiError, ApiResult, AppState, control, ids, moving, prefs};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use engine::Engine;
use engine::removal::{Fail, Note, Stage};
use model::CarId;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;
use vault::Vault;

const EVERY_CAR: &str = "Only an admin who sees every car may remove one: other people's lists of cars change with it.";
/// The folder of what was taken away and is still to be deleted, in the data folder. (A name with a dot in front goes
/// with no export and no move.)
const MOVED: &str = ".removed";
/// The background part is tried again this long after it could not end.
const AGAIN: Duration = Duration::from_secs(5 * 60);
/// Before this part's own words in a note's error; what stands before it the start said.
const NOT_DONE: &str = "not finished: ";
/// A car asked for this lately, with nothing gone wrong since, is not asked for once more.
const JUST_ASKED_MS: u64 = 2 * 60_000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/system/car-removals", get(list))
        .route("/api/v1/cars/{car}/removal-preview", get(preview))
}

/// The data folder (the web side's own is `<data>/web`).
fn data(app: &AppState) -> PathBuf {
    app.dir.parent().map_or_else(|| app.dir.clone(), Path::to_path_buf)
}

fn failed(e: Fail) -> ApiError {
    if e.full {
        return ApiError::new(507, "no_space", "The disk is full: nothing was changed. Make room and try again.");
    }
    ApiError::server(format!("the note of a car's removal: {}", e.text))
}

fn db_error(e: db::Error) -> ApiError {
    ApiError::server(format!("removing a car: {e}"))
}

/// The cars being removed.
fn notes(app: &AppState) -> ApiResult<Vec<Note>> {
    engine::removal::pending(&data(app), &app.vault).map_err(failed)
}

/// `409 car_removing` while a car is being removed: an export or a move begun now would carry a part of it.
pub(crate) fn refuse_while_removing(app: &AppState) -> ApiResult<()> {
    if notes(app)?.is_empty() {
        return Ok(());
    }
    Err(ApiError::conflict("car_removing", "A car is being removed: wait until that is done."))
}

// ---- asking for it

/// What a request says of the car, to be sure it means this one.
#[derive(Clone)]
struct Asked {
    version: u64,
    name: String,
}

struct Found {
    name: String,
    keys: Vec<String>,
}

/// A car's name for a sentence, as [`AppState::car_name`]: `car c3` for one without.
fn name_or_id(name: &str, car: CarId) -> String {
    match name.trim() {
        "" => format!("car {}", ids::car(car)),
        name => name.to_string(),
    }
}

/// The car as it is now, if the request is about it as it is and nothing is in the way.
fn found(app: &AppState, e: &Engine, car: CarId, asked: &Asked) -> ApiResult<Found> {
    let version = engine::query::fleet::car(e, car).map_err(fleet::failed)?.version;
    if version != asked.version {
        return Err(ApiError::stale_version(version));
    }
    let c = e.db().car(car).map_err(db_error)?.ok_or_else(ApiError::no_such_car)?;
    let name = name_or_id(&c.name, car);
    // (a car without a name is listed with an empty one)
    if asked.name.trim() != name && asked.name.trim() != c.name.trim() {
        return Err(ApiError::invalid("name", "Type the car's name exactly as it is shown."));
    }
    let keys = c.vehicle_keys;
    let (importing, _) = imports::before_removal(app, car, &keys)?;
    match blockers(app, e, importing)?.first() {
        Some(&code) => Err(ApiError::conflict(code, in_the_way(code))),
        None => Ok(Found { name, keys }),
    }
}

/// What has to end before a car can be removed: it writes, or carries away, what the removal deletes.
fn blockers(app: &AppState, e: &Engine, importing: bool) -> ApiResult<Vec<&'static str>> {
    let mut out = Vec::new();
    if importing {
        out.push("import_running");
    }
    out.extend(moving::leaving(app)?);
    let full = e.full_rebuild_status().map_err(|x| ApiError::server(format!("reading the full rebuild: {x}")))?;
    if full.is_some_and(|r| r.running()) {
        out.push("full_rebuild_running");
    }
    Ok(out)
}

fn in_the_way(code: &str) -> &'static str {
    match code {
        "import_running" => "An import is running: wait until it is done, or discard it.",
        "export_preparing" => "An export file is being made: wait for it.",
        "move_under_way" => "This server is being moved, or a move code waits to be used: end the move first.",
        _ => "A full rebuild is running or planned: wait for it, or cancel it.",
    }
}

/// `DELETE /cars/{car}` (admin who sees every car) `{ version, name, confirm_password, code? }`: the car is removed as
/// the server starts again, which it does at once.
pub(crate) async fn remove(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Response> {
    body.only(&["version", "name", "confirm_password", "code"])?;
    v.every_car(EVERY_CAR)?;
    let version = body.u64("version")?.ok_or_else(|| ApiError::bad_input("version", "Required."))?;
    let asked = Asked { version, name: body.req_str("name")?.to_string() };
    // (before the password: a two-step code is used up by the look at it)
    let first = asked.clone();
    app.blocking(move |app| found(app, &*app.service::<Engine>()?, car, &first).map(|_| ())).await?;
    mqtt_broker::reconfirm(&app, &v, &body, &headers).await?;
    app.blocking(move |app| begin(app, &v, car, &asked)).await?;
    let answer = json!({ "accepted": true, "restarting": true, "car": ids::car(car) });
    Ok((StatusCode::ACCEPTED, Json(answer)).into_response())
}

/// The request made: everything is looked at again, by the rights of now, and then the audit line and the note are
/// written, in that order (no car goes without a line that says who asked).
fn begin(app: &AppState, v: &Viewer, car: CarId, asked: &Asked) -> ApiResult<()> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    control::settings::unchanged(app, v)?;
    let e = app.service::<Engine>()?;
    let f = found(app, &e, car, asked)?;
    let now = app.now();
    let before = notes(app)?.into_iter().find(|n| n.car == car);
    if let Some(n) = &before
        && matches!(n.stage, Stage::Asked)
        && n.error.is_none()
        && now.saturating_sub(n.asked_ms) < JUST_ASKED_MS
    {
        // (asked for by a request at the same moment, which wrote the line and the note)
        v.mark_audited();
        return Ok(());
    }
    let sent = mqtt::load(&e)?.settings;
    let mqtt_owed = sent.enabled && sent.includes(car);
    let first = before.is_none();
    let note = match before {
        // a try that failed is asked for once more: what it had done already stays noted
        Some(mut n) => {
            n.stage = Stage::Asked;
            n.error = None;
            n.asked_ms = now;
            n.by = v.name().to_string();
            n.mqtt_owed |= mqtt_owed;
            n
        }
        None => new_note(car, &f, now, v.name(), mqtt_owed),
    };
    // (no export and no move begins between the look and the note)
    moving::while_none_leaves(app, || {
        let said =
            format!("Started removing {} and everything recorded for it. The server starts again for it.", f.name);
        v.record(app, "car-remove-started", Some(&target("car", Some(car), "")), &said)?;
        engine::removal::write(&data(app), &app.vault, &note).map_err(|e| {
            // (it may be there though its write failed, at the very end: a request that was refused removes nothing)
            if first && let Err(x) = engine::removal::done(&data(app), car) {
                tracing::error!("the note of car {car}'s removal could not be taken back: {x}");
            }
            failed(e)
        })
    })?;
    // its Sentry USB is told to end what it does while it can still be told; the removal does not depend on it
    if control::pairing::load(&e).is_ok_and(|p| p.cars.contains_key(&ids::car(car))) {
        control::service::leaving(app, car);
    }
    Ok(())
}

/// The note of a car asked for the first time. (The upload tokens are the program's: the start that removes the car
/// notes them, and the keys it has by then.)
fn new_note(car: CarId, f: &Found, now: u64, by: &str, mqtt_owed: bool) -> Note {
    Note {
        car,
        name: f.name.clone(),
        keys: f.keys.clone(),
        token_ids: Vec::new(),
        asked_ms: now,
        by: by.to_string(),
        stage: Stage::Asked,
        error: None,
        mqtt_owed,
    }
}

// ---- what is told

/// `GET /system/car-removals` (admin who sees every car): the cars being removed, none once all are.
async fn list(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    v.every_car(EVERY_CAR)?;
    let items = app
        .blocking_reads(|app| {
            let one = |n: Note| {
                let state = match (&n.error, &n.stage) {
                    (Some(_), _) => "waiting",
                    (None, Stage::Asked) => "asked",
                    (None, _) => "finishing",
                };
                json!({ "car": ids::car(n.car), "name": name_or_id(&n.name, n.car), "state": state, "error": n.error,
                        "asked_ms": n.asked_ms })
            };
            Ok(notes(app)?.into_iter().map(one).collect::<Vec<_>>())
        })
        .await?;
    Ok(Json(json!({ "items": items })))
}

/// `GET /cars/{car}/removal-preview` (admin who sees every car): what the dialog names before the car is removed.
async fn preview(State(app): State<AppState>, Admin(v): Admin, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    v.every_car(EVERY_CAR)?;
    app.blocking(move |app| {
        let e = app.service::<Engine>()?;
        let keys = e.db().car(car).map_err(db_error)?.ok_or_else(ApiError::no_such_car)?.vehicle_keys;
        let (importing, shared) = imports::before_removal(app, car, &keys)?;
        let lots = engine::rehome::held_all(e.db())
            .map_err(|x| ApiError::server(format!("reading the rows that wait for a car: {x}")))?;
        // (those that went to a car are that car's: only what still waits, or was left aside, is named)
        let other_lots = lots.iter().filter(|h| h.from_car == Some(car) && h.status != "assigned").count();
        Ok(Json(json!({
            "shared_imports": shared,
            "unclaimed_keys": unclaimed_keys(&e)?,
            "other_lots": other_lots,
            "connected": connected(app, &e, car, &keys)?,
            "blockers": blockers(app, &e, importing)?,
        })))
    })
    .await
}

/// The CAN keys here that belong to no car: they may be this car's or another's, so their logs stay.
fn unclaimed_keys(e: &Engine) -> ApiResult<BTreeSet<String>> {
    let waiting = e.waiting_keys().map_err(|x| ApiError::server(format!("reading the waiting CAN keys: {x}")))?;
    let mut all: BTreeSet<String> = waiting.into_keys().collect();
    match std::fs::read_dir(e.store().dir()) {
        Err(x) if x.kind() == std::io::ErrorKind::NotFound => {}
        rd => {
            for d in rd? {
                if let Ok(name) = d?.file_name().into_string()
                    && e.judge().known(&name)
                {
                    all.insert(name);
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    for key in all {
        if e.db().car_for_key(&key).map_err(db_error)?.is_none() {
            out.insert(key);
        }
    }
    Ok(out)
}

/// What brings this car's data now.
fn connected(app: &AppState, e: &Engine, car: CarId, keys: &[String]) -> ApiResult<Vec<&'static str>> {
    use crate::resources::{tesla, teslafi, teslamate_local};
    let slug = ids::car(car);
    let mut out = Vec::new();
    if tesla::feeds_car(app, car) {
        out.push("tesla");
    }
    if teslafi::feeds_car(app, car) {
        out.push("teslafi");
    }
    if teslamate_local::feeds_car(app, car) {
        out.push("teslamate");
    }
    if !keys.is_empty() || engine::query::keys::cars_with_live_token(e).map_err(fleet::failed)?.contains(&car) {
        out.push("can");
    }
    if control::pairing::load(e)?.cars.contains_key(&slug) {
        out.push("sentry_usb");
    }
    if let Ok(w) = app.service::<wall_connector::WallConnectorService>()
        && w.list().iter().any(|(c, _)| c.cars.contains(&car))
    {
        out.push("wall_connector");
    }
    Ok(out)
}

/// For an admin who sees every car: a removal that could not end.
pub(crate) fn notices(app: &AppState) -> Vec<Notice> {
    let all = notes(app).unwrap_or_default();
    all.into_iter()
        .filter_map(|n| {
            let why = n.error.as_deref()?.trim_end_matches('.');
            let slug = ids::car(n.car);
            let name = name_or_id(&n.name, n.car);
            // (stopped after the car had left the list of cars: there is no page left to ask on)
            let car = app.service::<Engine>().ok().and_then(|e| e.db().car(n.car).ok());
            let gone = car.is_some_and(|c| c.is_none());
            let (message, fix) = match n.stage {
                Stage::Asked if gone => (
                    format!(
                        "{name} is removed, but not all of it is gone yet: {why}. The server goes on with it when it \
                         next starts."
                    ),
                    "/settings/cars".to_string(),
                ),
                Stage::Asked => (
                    format!("{name} could not be removed, and part of its data may be gone: {why}. Remove it again."),
                    format!("/settings/cars/{slug}"),
                ),
                _ => (
                    format!("{name} is removed, but not all of it is gone yet: {why}. The server tries again."),
                    "/settings/cars".to_string(),
                ),
            };
            Some(Notice {
                code: "car_removal_waiting",
                level: "warning",
                message,
                since_ms: Some(n.asked_ms),
                fix_link: Some(fix.into()),
                detail: Some(json!({ "car": slug, "name": name })),
            })
        })
        .collect()
}

// ---- the web side's part while the server is stopped

fn full(text: String, full: bool) -> Fail {
    Fail { text, full }
}

fn of_db(what: &str) -> impl Fn(db::Error) -> Fail + '_ {
    move |e| full(format!("{what}: {e}"), e.is_full())
}

fn of_io(what: &str) -> impl Fn(std::io::Error) -> Fail + '_ {
    move |e| full(format!("{what}: {e}"), vault::disk::is_full(&e))
}

fn of_vault(what: &str) -> impl Fn(vault::Error) -> Fail + '_ {
    move |e| {
        let no_room = matches!(&e, vault::Error::Io(x) if vault::disk::is_full(x));
        full(format!("{what}: {e}"), no_room)
    }
}

fn of_accounts(e: accounts::Error) -> Fail {
    let no_room = match &e {
        accounts::Error::Io(x) | accounts::Error::Vault(vault::Error::Io(x)) => vault::disk::is_full(x),
        _ => false,
    };
    full(format!("the accounts' lists of cars: {e}"), no_room)
}

/// What becomes of a value the car was looked for in.
#[derive(PartialEq)]
enum Edit {
    Keep,
    Write,
    Remove,
}

impl Edit {
    fn when(changed: bool) -> Edit {
        if changed { Edit::Write } else { Edit::Keep }
    }
}

/// Takes what `gone` names out of a list. Whether there was any.
fn out_of_list(list: Option<&mut Value>, gone: impl Fn(&Value) -> bool) -> bool {
    let Some(a) = list.and_then(Value::as_array_mut) else { return false };
    let before = a.len();
    a.retain(|x| !gone(x));
    a.len() != before
}

/// Takes `key` out of an object. Whether it was there.
fn out_of_map(map: Option<&mut Value>, key: &str) -> bool {
    map.and_then(Value::as_object_mut).is_some_and(|m| m.remove(key).is_some())
}

fn is_text(v: &Value, text: &str) -> bool {
    v.as_str() == Some(text)
}

fn edit_setting(db: &db::Db, key: &str, f: impl FnOnce(&mut Map<String, Value>) -> Edit) -> Result<(), Fail> {
    let failed = of_db(key);
    let mut m = match db.setting(key).map_err(&failed)? {
        None => return Ok(()),
        Some(Value::Object(m)) => m,
        Some(_) => return Err(full(format!("the setting {key} does not read"), false)),
    };
    match f(&mut m) {
        Edit::Keep => Ok(()),
        Edit::Write => db.set_setting(key, Value::Object(m)).map_err(failed),
        Edit::Remove => db.remove_setting(key).map(|_| ()).map_err(failed),
    }
}

/// A page that still shows the setting as it was must load it again before it saves it.
fn next_version(m: &mut Map<String, Value>) {
    let version = m.get("version").and_then(Value::as_u64).unwrap_or(1);
    m.insert("version".into(), json!(version + 1));
}

/// Takes the car out of the settings kept in the database: car control, its Sentry USB's pairing and login, what MQTT
/// publishes, the CAN topics and the order of the cars. Values are edited as they are stored, so what this version does
/// not know of them stays.
pub fn settings_offline(db: &db::Db, n: &Note) -> Result<(), Fail> {
    let slug = ids::car(n.car);
    edit_setting(db, control::settings::KEY, |m| {
        let had = out_of_map(m.get_mut("cars"), &slug);
        let gained = out_of_list(m.get_mut("admin_gained"), |g| is_text(&g["car"], &slug));
        Edit::when(had || gained)
    })?;
    edit_setting(db, control::ready::KEY, |m| Edit::when(out_of_map(m.get_mut("cars"), &slug)))?;
    edit_setting(db, control::pairing::KEY, |m| {
        let had = out_of_map(m.get_mut("cars"), &slug);
        let none = m.get("cars").and_then(Value::as_object).is_none_or(Map::is_empty);
        if had && none { Edit::Remove } else { Edit::when(had) }
    })?;
    edit_setting(db, mqtt::KEY, |m| {
        // (a list left empty stays: none at all would publish every car)
        let had = out_of_list(m.get_mut("cars"), |c| c.as_u64() == Some(u64::from(n.car)) || is_text(c, &slug));
        if had {
            next_version(m);
        }
        Edit::when(had)
    })?;
    edit_setting(db, mqtt_broker::KEY, |m| {
        let login = out_of_list(m.get_mut("logins"), |l| {
            is_text(&l["kind"], mqtt_broker::CARLINK) && is_text(&l["car"], &slug)
        });
        let topic = m.get_mut("topics").is_some_and(|t| out_of_map(t.get_mut("cars"), &slug));
        if login || topic {
            next_version(m);
        }
        Edit::when(login || topic)
    })?;
    edit_setting(db, settings::KEY, |m| {
        let had = out_of_list(m.get_mut("car_order"), |c| is_text(c, &slug));
        if had {
            next_version(m);
        }
        Edit::when(had)
    })
}

/// A sealed JSON file of the web side with the car taken out. One that does not read is left: whoever reads it takes it
/// for an empty one.
fn edit_sealed(vault: &Vault, path: &Path, label: &str, f: impl FnOnce(&mut Value) -> Edit) -> Result<(), Fail> {
    let what = path.display().to_string();
    let raw = match vault.read_file(path, label) {
        Ok(Some(raw)) => raw,
        Ok(None) => return Ok(()),
        Err(e @ (vault::Error::Damaged | vault::Error::NotSealed)) => {
            tracing::warn!("removing a car: {what} can't be read ({e}); it is left as it is");
            return Ok(());
        }
        Err(e) => return Err(of_vault(&what)(e)),
    };
    let Ok(mut v) = serde_json::from_slice::<Value>(&raw) else {
        tracing::warn!("removing a car: {what} can't be read; it is left as it is");
        return Ok(());
    };
    match f(&mut v) {
        Edit::Keep => Ok(()),
        Edit::Write => {
            let plain = serde_json::to_vec(&v).map_err(|e| full(format!("{what}: {e}"), false))?;
            vault.write_file(path, label, &plain).map_err(of_vault(&what))
        }
        Edit::Remove => {
            vault::disk::remove_file(path).map_err(of_io(&what))?;
            vault::disk::sync_dir(path.parent().unwrap_or(path)).map_err(of_io(&what))
        }
    }
}

/// Takes the car out of the web side's own files and the accounts' lists of cars, in the data folder `data`, with
/// nothing of it open. Asked for before the database's part (an import cut off would make the car again) and after it.
pub fn files_offline(data: &Path, vault: &Arc<Vault>, n: &Note) -> Result<(), Fail> {
    let web = data.join("web");
    let slug = ids::car(n.car);
    let now = (accounts::system_clock())();
    let unread = imports::forget_car(&web, vault, n.car, &n.keys, now).map_err(of_vault("the imports"))?;
    for id in unread {
        tracing::warn!("removing car {}: the import {id} can't be read; its file is left as it is", n.car);
    }
    accounts::forget_car(&data.join("accounts"), vault, n.car).map_err(of_accounts)?;
    forget_preferences(&web.join("prefs"), vault, &slug)?;
    edit_sealed(vault, &web.join(stream_deck::FILE), stream_deck::LABEL, |v| {
        let had = out_of_list(v.get_mut("cars"), |c| is_text(c, &slug));
        // (a link that shows no car is none)
        let none = v["cars"].as_array().is_none_or(Vec::is_empty);
        if had && none { Edit::Remove } else { Edit::when(had) }
    })?;
    edit_sealed(vault, &web.join(live_link::STREAMS_FILE), live_link::STREAMS_LABEL, |v| {
        let had = out_of_list(Some(&mut *v), |on| is_text(&on["car"], &slug));
        let none = v.as_array().is_none_or(Vec::is_empty);
        if had && none { Edit::Remove } else { Edit::when(had) }
    })?;
    // (an older version's links, which each start removes)
    vault::disk::remove_file(&web.join(live_link::OLD_LINKS_FILE)).map_err(of_io("an older version's live links"))?;
    edit_sealed(vault, &web.join(overview::FILE), overview::LABEL, |v| {
        let bridge = format!("smo:{slug}");
        let mut had = out_of_list(v.get_mut("problems"), |p| is_text(&p["connection"], &bridge));
        for of_each in ["counters", "expected", "kinds", "extra", "cleared"] {
            had |= out_of_map(v.get_mut(of_each), &bridge);
        }
        Edit::when(had)
    })
}

/// Takes the car out of everyone's preferences.
fn forget_preferences(dir: &Path, vault: &Vault, slug: &str) -> Result<(), Fail> {
    let failed = of_io("the preferences");
    let rd = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        rd => rd.map_err(&failed)?,
    };
    for f in rd {
        let path = f.map_err(&failed)?.path();
        if path.extension().is_none_or(|x| x != "sealed") {
            continue;
        }
        edit_sealed(vault, &path, prefs::LABEL, |v| {
            let mut had = false;
            for list in ["car_order", "pinned_cars"] {
                had |= out_of_list(v.get_mut(list), |c| is_text(c, slug));
            }
            for one in ["main_car", "last_car"] {
                if v.get(one).is_some_and(|c| is_text(c, slug)) {
                    had |= out_of_map(Some(&mut *v), one);
                }
            }
            Edit::when(had)
        })?;
    }
    Ok(())
}

// ---- the background part, once the server runs again

/// Ends the removals the start left to the background, and ends itself once none is left. It keeps nothing of the web
/// side while it waits.
pub fn spawn_finish(app: AppState) -> JoinHandle<()> {
    let weak = app.downgrade();
    drop(app);
    tokio::spawn(async move {
        loop {
            let Some(app) = weak.upgrade() else { return };
            // (nothing is written on a server whose data moved away)
            if moving::data_moved(&app) || finish_all(&app).await {
                return;
            }
            drop(app);
            tokio::time::sleep(AGAIN).await;
        }
    })
}

/// Whether none is left.
async fn finish_all(app: &AppState) -> bool {
    let all = match app.blocking_reads(notes).await {
        Ok(all) => all,
        Err(e) => {
            tracing::warn!("removing a car: {}", e.message);
            return false;
        }
    };
    let mut done = true;
    // (one asked for and not begun is the next start's)
    for n in all.into_iter().filter(|n| matches!(n.stage, Stage::Finishing)) {
        let (car, was) = (n.car, n.error.clone());
        let why = match finish(app, n).await {
            Ok(()) => continue,
            Err(why) => why,
        };
        done = false;
        // (`None`: the server stops, and nothing is wrong)
        let Some(why) = why else { continue };
        tracing::warn!("removing car {car}: {why}; tried again in {} minutes", AGAIN.as_secs() / 60);
        let why = with_start(was.as_deref(), &why);
        if was.as_deref() == Some(why.as_str()) {
            continue;
        }
        let noted = app.blocking(move |app| change_note(app, car, |n| n.error = Some(why))).await;
        if let Err(e) = noted {
            tracing::warn!("removing car {car}: its note could not be kept: {}", e.message);
        }
        tell_pages(app);
    }
    done
}

/// What the start said it could not read, of a note's error: what stands before this part's own words.
fn of_start(error: Option<&str>) -> Option<&str> {
    let start = error?.split(NOT_DONE).next()?.trim_end_matches(['.', ';', ' ']);
    (!start.is_empty()).then_some(start)
}

/// A note's error once this part failed: the start's words stay, for the audit log's last line.
fn with_start(error: Option<&str>, why: &str) -> String {
    match of_start(error) {
        Some(start) => format!("{start}; {NOT_DONE}{why}"),
        None => format!("{NOT_DONE}{why}"),
    }
}

/// The admins' pages read the notices, and what is left to remove, again.
fn tell_pages(app: &AppState) {
    let notice = Arc::new(json!({ "code": "car_removal_waiting" }));
    app.events.publish(Event::Notice { notice, admins_only: true, every_car: true });
}

fn change_note(app: &AppState, car: CarId, f: impl FnOnce(&mut Note)) -> ApiResult<()> {
    let Some(mut n) = notes(app)?.into_iter().find(|n| n.car == car) else { return Ok(()) };
    f(&mut n);
    engine::removal::write(&data(app), &app.vault, &n).map_err(failed)
}

/// Why a part could not end: `None` while the server stops.
fn reason(e: ApiError) -> Option<String> {
    (e.status != 503).then_some(e.message)
}

/// Runs one part off the async threads as a writer of the history, so that a stop waits for it. What it says went
/// wrong goes to `wrong`.
async fn part(
    app: &AppState,
    wrong: &mut Vec<String>,
    f: impl FnOnce(&AppState) -> Result<(), String> + Send + 'static,
) -> Result<(), Option<String>> {
    if let Err(text) = app.blocking(move |app| Ok(f(app))).await.map_err(reason)? {
        wrong.push(text);
    }
    Ok(())
}

/// The rest of one removal. Each part is tried whatever became of the others: a broker that is away keeps no history
/// on the disk.
async fn finish(app: &AppState, n: Note) -> Result<(), Option<String>> {
    let car = n.car;
    let mut wrong = Vec::new();
    app.events.publish(Event::Fleet { car, change: FleetChange::Removed, name: None });
    part(app, &mut wrong, move |app| {
        let e = app.service::<Engine>().map_err(|e| e.message)?;
        match e.db().car(car) {
            Ok(None) => {}
            // (never met: the start notes this part only once the car is gone)
            Ok(Some(_)) => return Err("the car is still in the list of cars".into()),
            Err(x) => return Err(format!("the list of cars: {x}")),
        }
        delete_moved(&data(app), car)
    })
    .await?;
    // (nothing of the car's id is taken for left over while the car is there)
    if !wrong.is_empty() {
        return Err(Some(wrong.join("; ")));
    }
    part(app, &mut wrong, move |app| clean_store(&*app.service::<Engine>().map_err(|e| e.message)?, car)).await?;
    part(app, &mut wrong, |app| delete_exports(&data(app))).await?;
    if n.mqtt_owed
        && let Err(text) = clear_mqtt(app, car).await?
    {
        wrong.push(text);
    }
    if !wrong.is_empty() {
        return Err(Some(wrong.join("; ")));
    }
    let name = name_or_id(&n.name, car);
    app.blocking(move |app| {
        let mut said = format!("Removed {name} and everything recorded for it.");
        if let Some(start) = of_start(n.error.as_deref()) {
            said += &format!(" Not all of it could be read, and what could not was left as it was: {start}.");
        }
        let unread = imports::unreadable(app);
        if unread > 0 {
            said += &format!(" {unread} import(s) here can't be read, so their files were left as they are.");
        }
        let details = audit_details(Some(&target("car", Some(car), "")), &said);
        app.accounts.audit().record(None, None, "car-removed", &details)?;
        engine::removal::done(&data(app), car).map_err(failed)
    })
    .await
    .map_err(reason)?;
    tracing::info!("car {car} is removed");
    tell_pages(app);
    Ok(())
}

/// Deletes the folders the start moved away.
fn delete_moved(data: &Path, car: CarId) -> Result<(), String> {
    let all = data.join(MOVED);
    let its = all.join(ids::car(car));
    let failed = |e: std::io::Error| format!("its files could not be deleted ({e})");
    vault::disk::remove_tree(&its).map_err(failed)?;
    if all.is_dir() {
        // (goes once it is empty)
        let _ = std::fs::remove_dir(&all);
        vault::disk::sync_dir(if all.is_dir() { &all } else { data }).map_err(failed)?;
    }
    Ok(())
}

/// Whether a record of the key/value store is the car's own, by how its key is written. (The slash is part of it: car 1
/// is not car 10.)
fn is_cars(namespace: &str, key: &str, car: CarId) -> bool {
    let under = |of: &str| key.strip_prefix(of).is_some_and(|rest| rest.starts_with('/'));
    let at = |of: String| key == of || under(&of);
    at(format!("car/{car}")) || at(format!("c{car}")) || (namespace == "update-version" && under(&car.to_string()))
}

/// Deletes what the store still has of the car, and has it written anew (a deleted value stays in its bundle until
/// then).
fn clean_store(e: &Engine, car: CarId) -> Result<(), String> {
    let failed = |x: db::Error| format!("the store ({x})");
    let kv = e.db().kv();
    let left = || -> Result<Vec<(String, String)>, String> {
        let mut out = Vec::new();
        for u in kv.usage().map_err(failed)? {
            let keys = kv.keys_readable(&u.namespace).map_err(failed)?;
            out.extend(keys.into_iter().filter(|k| is_cars(&u.namespace, k, car)).map(|k| (u.namespace.clone(), k)));
        }
        Ok(out)
    };
    for (namespace, key) in left()? {
        kv.delete(&namespace, &key).map_err(failed)?;
    }
    let packed = kv.compact(&|| e.is_stopping()).map_err(failed)?;
    if packed.stopped {
        return Err("the store was not written anew to the end".into());
    }
    if let Some(first) = packed.damaged.first() {
        let n = packed.damaged.len();
        return Err(format!("{n} damaged file(s) of the store may still hold values of it (the first: {first})"));
    }
    let unread = unread_folders(e).map_err(|x| format!("the store ({x})"))?;
    let known = kv.usage().map_err(failed)?.len();
    if unread > known {
        return Err(format!("{} folder(s) of the store can't be read and may hold values of it", unread - known));
    }
    match left()?.len() {
        0 => Ok(()),
        n => Err(format!("{n} record(s) of it are still in the store")),
    }
}

/// The folders of the store that hold a record, whether any of it reads or not.
fn unread_folders(e: &Engine) -> std::io::Result<usize> {
    // (the logs' folder and the database are beside each other in the data folder)
    let Some(dir) = e.store().dir().parent().map(|d| d.join("db").join("kv")) else { return Ok(0) };
    let rd = match std::fs::read_dir(&dir) {
        Err(x) if x.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        rd => rd?,
    };
    let mut n = 0;
    for d in rd {
        let d = d?;
        if !d.file_type()?.is_dir() {
            continue;
        }
        for f in std::fs::read_dir(d.path())? {
            let f = f?;
            if f.file_type()?.is_file() && f.path().extension().is_none_or(|x| x != "tmp") {
                n += 1;
                break;
            }
        }
    }
    Ok(n)
}

/// Deletes the export files waiting here: each holds the car. (None is made meanwhile: [`refuse_while_removing`].)
fn delete_exports(data: &Path) -> Result<(), String> {
    ::moving::export::remove_stale_kept(data, &[]);
    ::moving::export::remove_unused_snapshots(data);
    let left = std::fs::read_dir(data.join(::moving::export::SNAPSHOTS)).into_iter().flatten().flatten();
    match left.filter(|d| d.path().is_dir()).count() {
        0 => Ok(()),
        _ => Err("an export file that holds it is still in use".into()),
    }
}

/// Clears what was published of the car on the MQTT broker, while publishing is on (turned off, nothing connects).
async fn clear_mqtt(app: &AppState, car: CarId) -> Result<Result<(), String>, Option<String>> {
    let s = app.blocking_reads(|app| Ok(mqtt::load(&*app.service::<Engine>()?)?.settings)).await.map_err(reason)?;
    if s.enabled {
        // (never the server's own status: the other cars' topics go by it)
        let msgs = match ::mqtt::cleanup::messages_for_cars(&s, &[car], s.discovery) {
            Ok(msgs) => msgs,
            Err(e) => return Ok(Err(format!("its MQTT topics ({e})"))),
        };
        if let Err((_, text)) = ::mqtt::cleanup::clear(&s, msgs).await {
            return Ok(Err(format!("its MQTT topics are still on the broker ({text})")));
        }
    }
    app.blocking(move |app| change_note(app, car, |n| n.mqtt_owed = false)).await.map_err(reason)?;
    Ok(Ok(()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn note(car: CarId) -> Note {
        let f = Found { name: "Blue".into(), keys: vec!["key-blue".into()] };
        new_note(car, &f, 1, "made-up", false)
    }

    fn vault_in(dir: &Path) -> Arc<Vault> {
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let (v, _) = Vault::create(&dir.join("data"), &dir.join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        Arc::new(v)
    }

    #[test]
    fn what_the_start_could_not_read_is_kept_for_the_last_line() {
        assert_eq!((of_start(None), of_start(Some(""))), (None, None));
        let first = with_start(None, "the broker is away");
        assert_eq!(of_start(Some(&first)), None, "this part's own words are not the start's");
        let start = "the Tesla accounts: damaged";
        let once = with_start(Some(start), "the broker is away");
        assert!(once.starts_with(start) && once.ends_with("the broker is away"), "{once}");
        assert_eq!(of_start(Some(&once)), Some(start));
        // tried again: said once
        assert_eq!(with_start(Some(&once), "the broker is away"), once);
    }

    #[test]
    fn a_record_is_the_cars_only_under_its_whole_id() {
        for key in ["car/1", "car/1/dirty", "c1", "c1/x"] {
            assert!(is_cars("engine", key, 1), "{key}");
            assert!(!is_cars("engine", key, 10) && !is_cars("engine", key, 11), "{key}");
        }
        for key in ["car/10", "car/10/dirty", "c10", "c10/x", "1/x", "cars/1", "car", "x/car/1"] {
            assert!(!is_cars("engine", key, 1), "{key}");
        }
        assert!(is_cars("update-version", "1/x", 1) && !is_cars("update-version", "10/x", 1));
    }

    #[test]
    fn the_settings_lose_the_car_and_no_list_widens() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault_in(dir.path());
        let db = db::Db::open(&dir.path().join("data"), v, db::Options::default()).unwrap();
        // a server nobody set up: nothing is written
        settings_offline(&db, &note(1)).unwrap();
        for key in [control::settings::KEY, control::pairing::KEY, mqtt::KEY, mqtt_broker::KEY, settings::KEY] {
            assert_eq!(db.setting(key).unwrap(), None, "{key}");
        }
        let set = |key: &str, v: Value| db.set_setting(key, v).unwrap();
        set(
            control::settings::KEY,
            json!({ "on": true, "cars": { "c1": { "on": true }, "c10": { "on": true } },
                    "admin_gained": [{ "car": "c1" }, { "car": "c10" }], "later": 1 }),
        );
        set(control::ready::KEY, json!({ "last_id": 4, "cars": { "c1": [{ "id": 1 }], "c10": [{ "id": 4 }] } }));
        set(control::pairing::KEY, json!({ "cars": { "c1": { "a": 1 } } }));
        set(mqtt::KEY, json!({ "enabled": true, "cars": [1], "version": 4 }));
        set(
            mqtt_broker::KEY,
            json!({ "version": 2, "topics": { "on": true, "cars": { "c1": "blue", "c10": "red" } },
                    "logins": [{ "id": "a", "kind": "carlink", "car": "c1" },
                               { "id": "b", "kind": "carlink", "car": "c10" }, { "id": "c", "car": "c1" }] }),
        );
        set(settings::KEY, json!({ "car_order": ["c10", "c1"], "version": 7, "later": 1 }));
        // twice: a start cut off does it again
        for _ in 0..2 {
            settings_offline(&db, &note(1)).unwrap();
            let read = |key: &str| db.setting(key).unwrap();
            assert_eq!(
                read(control::settings::KEY),
                Some(json!({ "on": true, "cars": { "c10": { "on": true } }, "admin_gained": [{ "car": "c10" }],
                             "later": 1 }))
            );
            assert_eq!(read(control::ready::KEY), Some(json!({ "last_id": 4, "cars": { "c10": [{ "id": 4 }] } })));
            assert_eq!(read(control::pairing::KEY), None);
            // the only car it published: none is published now, never every car
            assert_eq!(read(mqtt::KEY), Some(json!({ "enabled": true, "cars": [], "version": 5 })));
            assert_eq!(
                read(mqtt_broker::KEY),
                Some(json!({ "version": 3, "topics": { "on": true, "cars": { "c10": "red" } },
                             "logins": [{ "id": "b", "kind": "carlink", "car": "c10" }, { "id": "c", "car": "c1" }] }))
            );
            assert_eq!(read(settings::KEY), Some(json!({ "car_order": ["c10"], "version": 8, "later": 1 })));
        }
        // a list that says every car goes on saying so, and one that does not read stops the removal
        set(mqtt::KEY, json!({ "enabled": true, "cars": null, "version": 1 }));
        settings_offline(&db, &note(1)).unwrap();
        assert_eq!(db.setting(mqtt::KEY).unwrap(), Some(json!({ "enabled": true, "cars": null, "version": 1 })));
        set(mqtt::KEY, json!("made up"));
        assert!(settings_offline(&db, &note(1)).is_err());
    }

    #[test]
    fn the_files_lose_the_car_and_another_cars_stay_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault_in(dir.path());
        let data = dir.path().join("data");
        let web = data.join("web");
        // a server nobody set up: nothing is written
        files_offline(&data, &v, &note(1)).unwrap();
        assert!(!web.exists());
        std::fs::create_dir_all(web.join("prefs")).unwrap();
        let put = |at: &Path, label: &str, j: Value| v.write_file(at, label, &serde_json::to_vec(&j).unwrap()).unwrap();
        let get = |at: &Path, label: &str| {
            let raw = v.read_file(at, label).unwrap();
            raw.map(|raw| serde_json::from_slice::<Value>(&raw).unwrap())
        };
        let (mine, theirs) = (web.join("prefs").join("a.sealed"), web.join("prefs").join("b.sealed"));
        put(
            &mine,
            prefs::LABEL,
            json!({ "car_order": ["c1", "c10"], "pinned_cars": ["c1"], "main_car": "c1", "last_car": "c10" }),
        );
        put(&theirs, prefs::LABEL, json!({ "car_order": ["c10"], "main_car": "c10" }));
        let (deck, streams) = (web.join(stream_deck::FILE), web.join(live_link::STREAMS_FILE));
        put(&deck, stream_deck::LABEL, json!({ "cars": ["c1", "c10"], "made_ms": 1 }));
        put(&streams, live_link::STREAMS_LABEL, json!([{ "car": "c1" }, { "car": "c10" }]));
        let seen = web.join(overview::FILE);
        put(
            &seen,
            overview::LABEL,
            json!({ "counters": { "smo:c1": 1, "smo:c10": 2 }, "problems": [{ "connection": "smo:c1" }] }),
        );
        let bad = web.join("prefs").join("bad.sealed");
        std::fs::write(&bad, b"not sealed").unwrap();
        let theirs_was = std::fs::read(&theirs).unwrap();
        for _ in 0..2 {
            files_offline(&data, &v, &note(1)).unwrap();
            assert_eq!(
                get(&mine, prefs::LABEL),
                Some(json!({ "car_order": ["c10"], "pinned_cars": [], "last_car": "c10" }))
            );
            assert_eq!(std::fs::read(&theirs).unwrap(), theirs_was, "not even written");
            assert_eq!(get(&deck, stream_deck::LABEL), Some(json!({ "cars": ["c10"], "made_ms": 1 })));
            assert_eq!(get(&streams, live_link::STREAMS_LABEL), Some(json!([{ "car": "c10" }])));
            assert_eq!(get(&seen, overview::LABEL), Some(json!({ "counters": { "smo:c10": 2 }, "problems": [] })));
            assert_eq!(std::fs::read(&bad).unwrap(), b"not sealed");
        }
        // the last car of a link: no link
        files_offline(&data, &v, &note(10)).unwrap();
        assert_eq!((get(&deck, stream_deck::LABEL), get(&streams, live_link::STREAMS_LABEL)), (None, None));
    }
}
