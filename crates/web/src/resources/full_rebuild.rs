//! The full rebuild (docs/ui-api.md, "Server, settings and health"), over [`engine::full`]: everything the server
//! worked out for a car (or every car) made again from the raw inputs it keeps, beside the history in use.
//!
//! | Route | |
//! |---|---|
//! | `GET /cars/{car}/full-rebuild` | admin: the status, with `this_car` and `car_stale` |
//! | `POST /cars/{car}/full-rebuild` | admin, `{ confirm_password, code }` -> `202` the status |
//! | `GET /system/full-rebuild` | admin: the status |
//! | `POST /system/full-rebuild` | admin, `{ confirm_password, code }`: every car -> `202` |
//! | `PATCH /system/full-rebuild` | admin, `{ when: "now" \| "tonight" \| "pause" }`: when the one under way goes on |
//! | `DELETE /system/full-rebuild` | admin: cancels the one under way |
//!
//! A start asks for the admin's own password again (as an account change does: `403 password_needed`, `403
//! wrong_password`, `401 wrong_code`; every request is over TLS, the policy refuses anything else). The audit log has
//! its start (`car-full-rebuild`, by the admin) here; each car's end, and the run's, is written by [`spawn_watch`]
//! once the engine's record says it ended (after a restart too). The watch also plans the full rebuild a new
//! server version calls for (the cars whose history was made with another decoding) while the server setting
//! `full_rebuild.auto` is on, once per version ([`engine::Engine::full_rebuild_auto_plan`]): it starts after a grace
//! of [`engine::full::AUTO_GRACE_MS`] unless an admin starts it now, puts it off until tonight or pauses it; one that
//! failed is offered again by the notice, not retried. A start while one runs joins it (its cars added): one run. One
//! while it is being cancelled is kept for the run that follows it: an ask is never refused for a run under way.
//!
//! Every status says why it runs (`causes`: each with its words and a `link` to the change explained, for a server
//! update), whether it waits (`hold`), and the last rebuilds of any kind with their causes and times (`history`).
//!
//! **An admin of some cars** is shown a run of their cars alone, whatever other cars the run holds
//! ([`engine::full_view`]): every field of the status, the live `job` event, the history, the `202` of an ask and its
//! `joined`, a `409` of a rebuild, the audit entries of their cars. It is the record a run of their cars alone would
//! have, so nothing in it (a field left out, a time, an id, a count) tells of another car.

use crate::accounts_admin::{confirm_code, confirm_password};
use crate::ctx::{Admin, target};
use crate::resources::notices::Notice;
use crate::{ApiError, ApiResult, AppState, CarParam, JsonBody, Viewer, ids};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use engine::Engine;
use engine::full::{CarPart, FullRecord, FullStatus, HoldKind, Phase, Reason, StartError, SwitchStep, When};
use engine::history::Run;
use engine::versions::Cause;
use model::CarId;
use serde_json::{Value, json};
use std::time::Duration;

/// How often the watch looks at the engine's record.
pub const WATCH_EVERY: Duration = Duration::from_secs(2);
/// Where the notices send the admin.
const LINK: &str = "/settings/server#full-rebuild";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cars/{car}/full-rebuild", get(car_status).post(car_start))
        .route("/api/v1/system/full-rebuild", get(system_status).post(system_start).patch(when).delete(cancel))
}

/// The rebuilds' history answered with the status: at most this many.
pub const HISTORY_SHOWN: usize = 5;

/// A cause as the API answers it: its link a page can open (the change explained in the repository's docs).
pub fn cause_json(c: &Cause) -> Value {
    json!({
        "code": c.code,
        "text": c.text,
        "link": c.link.as_ref().map(|l| format!("https://github.com/{}/blob/main/{l}", release::REPO)),
    })
}

fn causes_json(v: &[Cause]) -> Vec<Value> {
    v.iter().map(cause_json).collect()
}

fn hold_word(k: HoldKind) -> &'static str {
    match k {
        HoldKind::Grace => "grace",
        HoldKind::Tonight => "tonight",
        HoldKind::Paused => "paused",
    }
}

/// A past rebuild as the API answers it.
pub fn run_json(r: &Run) -> Value {
    json!({
        "kind": r.kind,
        "scope": if r.all { "all" } else { "car" },
        "cars": r.cars.iter().map(|c| ids::car(*c)).collect::<Vec<_>>(),
        "causes": causes_json(&r.causes),
        "state": r.state,
        "started_ms": r.started_ms,
        "finished_ms": r.finished_ms,
        "took_ms": r.took_ms(),
        "logs": r.logs,
    })
}

/// The last rebuilds, newest first ([`engine::history`]), of every car.
pub fn history_json(e: &Engine) -> Vec<Value> {
    e.rebuild_history().unwrap_or_default().iter().take(HISTORY_SHOWN).map(run_json).collect()
}

fn phase_word(p: Phase) -> &'static str {
    match p {
        Phase::Queued => "queued",
        Phase::Copying => "copying",
        Phase::Decoding => "decoding",
        Phase::Days => "days",
        Phase::Switching => "switching",
    }
}

fn state_word(s: FullStatus) -> &'static str {
    match s {
        FullStatus::Running => "running",
        FullStatus::Done => "done",
        FullStatus::Failed => "failed",
        FullStatus::Cancelled => "cancelled",
    }
}

fn reason_word(r: Reason) -> &'static str {
    match r {
        Reason::Owner => "owner",
        Reason::Version => "version",
    }
}

/// An admin's ask names no one to an admin of some cars ("Asked for by an admin": who asked is an account they may
/// not be told of); each cause once.
fn unnamed(causes: &mut Value) {
    let Some(list) = causes.as_array_mut() else { return };
    let owner = cause_json(&Cause::owner(None));
    let mut out: Vec<Value> = Vec::with_capacity(list.len());
    for c in list.drain(..) {
        let c = if c["code"] == "owner" { owner.clone() } else { c };
        if !out.contains(&c) {
            out.push(c);
        }
    }
    *list = out;
}

/// The server's decoding, and the cars whose history was made with another (those `sees` lets through).
fn version_json(e: &Engine, sees: &dyn Fn(CarId) -> bool) -> Value {
    let stale: Vec<String> = e.version_stale().into_iter().filter(|c| sees(*c)).map(ids::car).collect();
    json!({ "server": engine::full::derived_version(), "stale_cars": stale, "auto": e.full_rebuild_auto() })
}

/// What a status holds besides its record: the engine's.
pub struct Around {
    pub version: Value,
    pub history: Vec<Value>,
    /// Whether the run under way has a live worker ([`Engine::full_worker_alive`]).
    pub worker_alive: Option<bool>,
    /// How fast its logs are decoded now ([`Engine::rebuild_speed`]).
    pub speed: Option<Value>,
}

/// The status of run `r` as the API answers it (`None`: none ever ran).
pub fn record_json(r: Option<&FullRecord>, now_ms: u64, around: Around) -> Value {
    let Around { version, history, worker_alive, speed } = around;
    let Some(r) = r else {
        return json!({
            "state": "idle", "id": null, "scope": null, "cars": [], "car": null, "cars_done": 0, "cars_total": 0,
            "reason": null, "phase": null, "logs": { "done": 0, "total": 0, "failed": 0 }, "days": { "done": 0, "total": 0 },
            "bytes": { "done": 0, "total": 0, "copied": 0 }, "percent": null, "rate_bytes_per_s": null,
            "rate_logs_per_s": null, "rate_days_per_s": null, "eta_ms": null, "speed": null,
            "started_ms": null, "finished_ms": null, "last_progress_ms": null, "stalled": false, "errors": [],
            "error": null, "by": null, "version": version, "causes": [], "hold": null, "cancelling": false, "history": history,
            "switch": null, "waiting_for": null, "worker_alive": null, "switch_unfinished": false, "car_progress": null,
        });
    };
    // (one asked to stop is stopping, whatever held it: it says that and nothing else about waiting)
    let cancelling = r.running() && r.cancel;
    let hold = r
        .hold_now(now_ms)
        .filter(|_| !cancelling)
        .map(|h| json!({ "kind": hold_word(h.kind), "until_ms": h.until_ms }));
    let running = r.running();
    let rates = if running { r.rates(now_ms) } else { engine::full::Rates::default() };
    let errors: Vec<Value> = r
        .errors
        .iter()
        .map(|x| json!({ "car": x.car.map(ids::car), "log": x.log, "message": x.message, "at_ms": x.at_ms }))
        .collect();
    json!({
        "state": state_word(r.status),
        "id": r.id.to_string(),
        "scope": if r.all { "all" } else { "car" },
        "cars": r.cars.iter().map(|c| ids::car(*c)).collect::<Vec<_>>(),
        "car": if running || r.status == FullStatus::Failed { r.car().map(ids::car) } else { None },
        "cars_done": r.index.min(r.cars.len()),
        "cars_total": r.cars.len(),
        "reason": reason_word(r.reason),
        "phase": if running { Some(phase_word(r.phase)) } else { None },
        "logs": { "done": r.logs_done, "total": r.logs_total, "failed": r.logs_failed },
        "days": { "done": r.days_done, "total": r.days_total },
        "bytes": { "done": r.bytes_done, "total": r.bytes_total, "copied": r.bytes_copied },
        "percent": percent(r),
        "rate_bytes_per_s": rates.bytes_per_s,
        "rate_logs_per_s": rates.logs_per_s,
        "rate_days_per_s": rates.days_per_s,
        "eta_ms": rates.eta_ms,
        "speed": if running && r.phase == Phase::Decoding { speed } else { None },
        "started_ms": r.started_ms,
        "finished_ms": r.finished_ms,
        "last_progress_ms": r.last_progress_ms,
        "stalled": r.stalled(now_ms),
        "errors": errors,
        "error": r.error,
        "by": r.by,
        "version": version,
        "causes": causes_json(&r.causes),
        "hold": hold,
        "cancelling": cancelling,
        "history": history,
        "switch": switch_json(r, now_ms),
        // what the copy or the switch waits for while the car is busy (its live work or a rebuild job)
        "waiting_for": if running { r.switch_waiting_for.clone() } else { None },
        "worker_alive": if running { worker_alive } else { None },
        "switch_unfinished": r.switch_unfinished,
        "car_progress": if running { car_progress(r) } else { Value::Null },
    })
}

/// The status as an admin who sees every car reads it: the run as it is (`None`: none ever ran).
pub fn status_json(e: &Engine, r: Option<&FullRecord>, now_ms: u64) -> Value {
    let running = r.is_some_and(FullRecord::running);
    let decoding = r.is_some_and(|r| r.running() && r.phase == Phase::Decoding);
    record_json(
        r,
        now_ms,
        Around {
            version: version_json(e, &|_| true),
            history: history_json(e),
            worker_alive: if running { e.full_worker_alive().ok().flatten() } else { None },
            speed: if decoding { e.rebuild_speed().and_then(|s| serde_json::to_value(s).ok()) } else { None },
        },
    )
}

/// The id of a run of an account's cars alone ([`engine::full_view`]): its first car and when that car was taken in.
/// (The run's own id counts every run of any car.)
fn seen_id(r: &FullRecord) -> Option<String> {
    r.parts.iter().min_by_key(|p| p.taken_ms).map(|p: &CarPart| format!("{}-{}", ids::car(p.car), p.taken_ms))
}

/// The status as an admin of some cars reads it: `r` is the run of their cars alone
/// ([`Engine::full_rebuild_seen`]), `history` their past runs ([`Engine::rebuild_history_seen`]). Who asked
/// (`by`, or in an admin's ask's cause) is an account they may not be told of; the run's `error` and the decoding
/// `speed` are the server's whatever car they are of (their car's errors are in `errors`).
pub fn seen_json(
    r: Option<&FullRecord>,
    history: &[Run],
    now_ms: u64,
    version: Value,
    worker_alive: Option<bool>,
) -> Value {
    let history = history.iter().take(HISTORY_SHOWN).map(run_json).collect();
    let mut v = record_json(r, now_ms, Around { version, history, worker_alive, speed: None });
    v["id"] = r.and_then(seen_id).map_or(Value::Null, Value::from);
    v["by"] = Value::Null;
    v["error"] = Value::Null;
    unnamed(&mut v["causes"]);
    if let Some(h) = v["history"].as_array_mut() {
        for x in h {
            unnamed(&mut x["causes"]);
        }
    }
    v
}

/// The full rebuild's record as `v` is shown it: as it is to an admin who sees every car, a run of their cars alone
/// to another ([`Engine::full_rebuild_seen`]).
fn record_for(e: &Engine, v: &Viewer) -> engine::Result<Option<FullRecord>> {
    if v.sees_every_car() { e.full_rebuild_status() } else { e.full_rebuild_seen(&|c| v.sees(c)) }
}

/// The status as an account that sees only the cars `sees` lets through reads it (the live `job` event too).
pub fn status_seen(
    e: &Engine,
    sees: &dyn Fn(CarId) -> bool,
    now_ms: u64,
) -> engine::Result<(Value, Option<FullRecord>)> {
    let r = e.full_rebuild_seen(sees)?;
    let history = e.rebuild_history_seen(sees)?;
    // (only while their car's turn runs: one that waits has no worker owed, as for a run of their cars alone, unless
    // their car is switched; and while their car waits for its turn the worker is on another car, maybe held by that
    // car's pause, which is not theirs to read)
    let owed =
        |r: &FullRecord| r.running() && r.phase != Phase::Queued && (!r.held(now_ms) || r.phase == Phase::Switching);
    let alive = if r.as_ref().is_some_and(owed) { e.full_worker_alive()? } else { None };
    Ok((seen_json(r.as_ref(), &history, now_ms, version_json(e, sees), alive), r))
}

/// The car under way's own part of the run (`logs`, `days`, `bytes` and `percent` as the run's, of that car alone):
/// the run's counts add up every car's as each starts, the car's are on top of what the cars before it left.
fn car_progress(r: &FullRecord) -> Value {
    if r.car().is_none() {
        return Value::Null;
    }
    let logs = (r.logs_done.saturating_sub(r.car_base_logs), r.logs_total.saturating_sub(r.car_base_logs));
    let bytes = (r.bytes_done.saturating_sub(r.car_base_bytes), r.bytes_total.saturating_sub(r.car_base_bytes));
    // (the car's days are counted on top of the cars' before it, as its logs are: while decoding too)
    let days = (r.days_done.saturating_sub(r.car_base_days), r.days_total.saturating_sub(r.car_base_days));
    let of = |(done, total): (u64, u64)| (total > 0).then(|| (100 * done.min(total)) / total);
    let percent = match r.phase {
        Phase::Decoding => of(logs),
        Phase::Days => of(days),
        Phase::Switching => Some(100),
        Phase::Queued | Phase::Copying => Some(0),
    };
    json!({
        "logs": { "done": logs.0, "total": logs.1, "failed": r.logs_failed.saturating_sub(r.car_base_failed) },
        "days": { "done": days.0, "total": days.1 },
        "bytes": { "done": bytes.0, "total": bytes.1, "copied": r.bytes_copied },
        "percent": percent,
    })
}

fn switch_step_word(s: SwitchStep) -> &'static str {
    match s {
        SwitchStep::WaitingForLock => "waiting_for_lock",
        SwitchStep::CarryingImports => "carrying_imports",
        SwitchStep::KeepingIds => "keeping_ids",
        SwitchStep::CopyingSeries => "copying_series",
        SwitchStep::Swapping => "swapping",
        SwitchStep::Records => "records",
        SwitchStep::AfterSwitch => "after_switch",
    }
}

/// The switch under way (`null` unless switching): its step, what it waits for while it waits for the car, the
/// inputs' series copied, and its attempts (a stop tried again at `retry_at_ms`).
fn switch_json(r: &FullRecord, now_ms: u64) -> Value {
    if !r.running() || r.phase != Phase::Switching {
        return Value::Null;
    }
    json!({
        "step": r.switch_step.map(switch_step_word),
        "waiting_for": if r.switch_step == Some(SwitchStep::WaitingForLock) { r.switch_waiting_for.clone() } else { None },
        "bytes_copied": r.switch_bytes,
        "attempts": r.switch_attempts,
        "retry_at_ms": r.retry_at_ms.filter(|t| *t > now_ms),
    })
}

/// How far the phase under way is, 0..=100: the logs decoded of all while decoding, then the days worked out of
/// all; 100 once done or while switching; `None` before the first log (and when none ran).
pub fn percent(r: &FullRecord) -> Option<u64> {
    let of = |done: u64, total: u64| (total > 0).then(|| (100 * done.min(total)) / total);
    match (r.status, r.phase) {
        (FullStatus::Done, _) => Some(100),
        // (a car after another, its logs not counted yet: nothing of it is done)
        (FullStatus::Running, Phase::Decoding) if r.car_base_logs > 0 && r.logs_total <= r.car_base_logs => Some(0),
        (FullStatus::Running, Phase::Decoding) => of(r.logs_done, r.logs_total),
        (FullStatus::Running, Phase::Days) => of(r.days_done, r.days_total),
        (FullStatus::Running, Phase::Switching) => Some(100),
        (FullStatus::Running, Phase::Queued | Phase::Copying) => Some(0),
        _ => None,
    }
}

async fn read(app: &AppState, car: Option<CarId>, viewer: &Viewer) -> ApiResult<Value> {
    let e = app.service::<Engine>()?;
    let now = app.now();
    let viewer = viewer.clone();
    app.blocking(move |_| {
        let err = |x: engine::Error| ApiError::server(format!("the full rebuild's record: {x}"));
        let (mut v, r) = if viewer.sees_every_car() {
            let r = e.full_rebuild_status().map_err(err)?;
            (status_json(&e, r.as_ref(), now), r)
        } else {
            status_seen(&e, &|c| viewer.sees(c), now).map_err(err)?
        };
        if let Some(c) = car {
            v["this_car"] = json!(r.as_ref().is_some_and(|r| r.cars.contains(&c)));
            v["car_stale"] = json!(e.version_stale().contains(&c));
        }
        Ok(v)
    })
    .await
}

async fn car_status(State(app): State<AppState>, Admin(v): Admin, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    Ok(Json(read(&app, Some(car), &v).await?))
}

async fn system_status(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    Ok(Json(read(&app, None, &v).await?))
}

/// What a full rebuild is of, in words ("every car", "Comet").
fn of_words(app: &AppState, r: &FullRecord) -> String {
    match (r.all, r.cars.as_slice()) {
        (true, _) => "every car".into(),
        (false, [c]) => app.car_name(*c),
        (false, cars) => cars.iter().map(|c| app.car_name(*c)).collect::<Vec<_>>().join(", "),
    }
}

/// Whether the run is of more than one car (or every car): its own audit entries, on no car, are the full admins'
/// alone; each car's are on that car.
fn of_many(r: &FullRecord) -> bool {
    r.all || r.cars.iter().any(|c| r.cars.first() != Some(c))
}

async fn start(
    app: &AppState,
    v: &crate::Viewer,
    car: Option<CarId>,
    headers: &HeaderMap,
    body: &JsonBody,
) -> ApiResult<Response> {
    body.only(&["confirm_password", "code"])?;
    // a full rebuild of every car (or putting off, pausing or cancelling the run, which may hold any car) is for an
    // admin who sees every car; one of a car is for whoever sees it
    if car.is_none() {
        v.every_car(EVERY_CAR)?;
    }
    let e = app.service::<Engine>()?;
    // (one of theirs under way takes the ask in: `joined`; one being cancelled keeps it for the run after it)
    let (e2, v2) = (e.clone(), v.clone());
    // (or a car of theirs still to do in a run kept by the server before cars had parts: their ask makes it theirs)
    let (was, hidden) = app
        .blocking(move |_| {
            let was = record_for(&e2, &v2).map_err(|x| ApiError::server(x.to_string()))?;
            Ok((was, car.is_some() && !v2.sees_every_car() && e2.full_rebuild_hides_for(&|c| v2.sees(c), car)))
        })
        .await?;
    let joined = was.as_ref().is_some_and(|r| r.running() && !r.cancel) || hidden;
    let password = confirm_password(Some(body), headers)?;
    let code = confirm_code(Some(body), headers)?;
    let v2 = v.clone();
    app.blocking(move |app| Ok(app.accounts.confirm(v2.signed_in(), &password, code.as_deref())?)).await?;
    let by = v.name().to_string();
    let e2 = e.clone();
    let r = app
        .blocking(move |_| match e2.full_rebuild(car, Reason::Owner, Some(by)) {
            Ok(r) => Ok(r),
            Err(StartError::NoSuchCar) => Err(ApiError::not_found("no_such_car")),
            Err(e @ StartError::Rezoning(_)) => Err(ApiError::conflict("redate_running", e.to_string())),
            Err(StartError::Engine(x)) => Err(ApiError::server(format!("starting the full rebuild: {x}"))),
        })
        .await?;
    match car {
        // on the car, the same words whatever else runs: whether it joined a run is told to whoever sees the run
        // (`joined`), and the entry is read by any admin of the car
        Some(c) => {
            let summary = format!(
                "Asked for a full rebuild of {}: everything worked out made again from the stored data, beside the \
                 history in use.",
                app.car_name(c)
            );
            v.audit(app, "car-full-rebuild", Some(&target("car", Some(c), "")), &summary).await?;
        }
        None => {
            let summary = if joined {
                format!(
                    "Asked for a full rebuild of {} while one ran: it does them in the same run.",
                    of_words(app, &r)
                )
            } else {
                format!(
                    "Started a full rebuild of {}: everything worked out made again from the stored data, beside the \
                     history in use.",
                    of_words(app, &r)
                )
            };
            audit_run(app, v, &summary).await?;
        }
    }
    // the open pages hear of it at once, even when it is over before the watcher looks again
    tell_pages(app, json!({ "code": "full_rebuild_running" }));
    let mut out = read(app, car, v).await?;
    out["accepted"] = json!(true);
    out["joined"] = json!(joined);
    Ok((StatusCode::ACCEPTED, Json(out)).into_response())
}

/// Why an admin of some cars may not act on the run as a whole.
const EVERY_CAR: &str = "Only an admin who sees every car can rebuild every car, or put off, pause or cancel the run.";

/// `PATCH /system/full-rebuild` `{ when }`: the one under way goes on now, waits until tonight
/// ([`engine::full::TONIGHT_HOUR`] o'clock in the server's time zone), or is paused until started again (its
/// progress kept). `409 full_rebuild_not_running` when none is under way.
async fn when(State(app): State<AppState>, Admin(v): Admin, body: JsonBody) -> ApiResult<Json<Value>> {
    v.every_car(EVERY_CAR)?;
    body.only(&["when"])?;
    let word = body.get("when").and_then(Value::as_str).unwrap_or_default().to_string();
    let e = app.service::<Engine>()?;
    let now = app.now();
    let w = match word.as_str() {
        "now" => When::Now,
        "tonight" => When::Tonight(engine::full::tonight_ms(now, &e.default_time_zone())),
        "pause" => When::Pause,
        _ => return Err(ApiError::invalid("when", "One of now, tonight, pause.")),
    };
    let e2 = e.clone();
    let r = app.blocking(move |_| e2.full_rebuild_when(w).map_err(|x| ApiError::server(x.to_string()))).await?;
    let Some(r) = r else {
        return Err(ApiError::conflict("full_rebuild_not_running", "No full rebuild is under way."));
    };
    let words = |of: &str| match w {
        When::Now => format!("Started the full rebuild of {of} now."),
        When::Tonight(_) => format!("Put the full rebuild of {of} off until tonight."),
        When::Pause => format!("Paused the full rebuild of {of} (its progress is kept)."),
    };
    // each car still to do on that car (a run of it alone would say so to its admins), the run's own on none
    let mut still: Vec<CarId> = r.parts.iter().filter(|p| p.end.is_none()).map(|p| p.car).collect();
    still.sort_unstable();
    still.dedup();
    for c in still {
        v.audit(&app, "car-full-rebuild", Some(&target("car", Some(c), "")), &words(&app.car_name(c))).await?;
    }
    if of_many(&r) {
        audit_run(&app, &v, &words(&of_words(&app, &r))).await?;
    }
    Ok(Json(read(&app, None, &v).await?))
}

/// The audit entry of an admin's change to a full rebuild of more than one car (`car-full-rebuild`), on no car: for
/// the admins who see every car alone (its words name every car of the run).
async fn audit_run(app: &AppState, v: &crate::Viewer, summary: &str) -> ApiResult<()> {
    v.mark_audited();
    let (who, ip) = (v.name().to_string(), v.client().address);
    let details = crate::ctx::audit_details(None, summary);
    app.blocking(move |app| Ok(app.accounts.audit().record(Some(&who), Some(ip), "car-full-rebuild", &details)?)).await
}

async fn car_start(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Response> {
    start(&app, &v, Some(car), &headers, &body).await
}

async fn system_start(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Response> {
    start(&app, &v, None, &headers, &body).await
}

async fn cancel(State(app): State<AppState>, Admin(v): Admin, body: JsonBody) -> ApiResult<Json<Value>> {
    v.every_car(EVERY_CAR)?;
    body.only(&[])?;
    let e = app.service::<Engine>()?;
    let e2 = e.clone();
    let was = app.blocking(move |_| e2.cancel_full_rebuild().map_err(|x| ApiError::server(x.to_string()))).await?;
    if !was {
        return Err(ApiError::conflict("full_rebuild_not_running", "No full rebuild is under way."));
    }
    // (its end, cancelled, is written to the audit log by the watch once it stopped: each car's and the run's)
    v.mark_audited();
    Ok(Json(read(&app, None, &v).await?))
}

/// `POST /cars/{car}/rebuild` (or a repair) while a full rebuild runs: refused while `v` is shown one under way
/// ([`record_for`]: for an admin of some cars, one with a car of theirs still to do). One of other cars alone, or
/// whose cars of theirs are done, is none to them: their car's own work goes on beside it (the switch of a car waits
/// for a job of the car, as for one that joins the run later).
///
/// A car of theirs still to do in a run kept by the server before cars had parts (not shown to them:
/// [`Engine::full_rebuild_hides_for`]) is held by that run too.
pub(crate) fn refuse_while_running(e: &Engine, v: &Viewer) -> ApiResult<()> {
    let hidden = || !v.sees_every_car() && e.full_rebuild_hides_for(&|c| v.sees(c), None);
    match record_for(e, v) {
        Ok(Some(r)) if r.running() => Err(ApiError::conflict(
            "full_rebuild_running",
            "A full rebuild is under way: it makes the whole history again. Wait for it to end.",
        )),
        Ok(_) if hidden() => Err(ApiError::conflict(
            "full_rebuild_running",
            "A full rebuild is under way: it makes the whole history again. Wait for it to end.",
        )),
        _ => Ok(()),
    }
}

/// The admins' notices: one under way, one that failed (until the next one ends well), one a new version offers.
pub fn notices(app: &AppState) -> Vec<Notice> {
    let Ok(e) = app.service::<Engine>() else { return Vec::new() };
    let Ok(r) = e.full_rebuild_status() else { return Vec::new() };
    let stale = e.version_stale();
    let now = app.now();
    match &r {
        Some(r) if r.held(now) => {
            let why = why_words(r);
            let when = match r.hold_now(now).map(|h| (h.kind, h.until_ms)) {
                Some((HoldKind::Paused, _)) => "It is paused until you start it".to_string(),
                Some((HoldKind::Tonight, _)) => "It waits for tonight".to_string(),
                Some((_, Some(u))) => format!("It starts in about {} min", u.saturating_sub(now).div_ceil(60_000)),
                _ => "It starts soon".to_string(),
            };
            return vec![Notice {
                code: "full_rebuild_planned",
                level: "info",
                message: format!(
                    "A full rebuild of {} is planned{why}. {when}: start it now, tonight, or pause it.",
                    of_words(app, r)
                ),
                since_ms: Some(r.started_ms),
                fix_link: Some(LINK.into()),
                detail: Some(json!({ "causes": causes_json(&r.causes) })),
            }];
        }
        Some(r) if r.running() => {
            let why = why_words(r);
            return vec![Notice {
                code: "full_rebuild_running",
                level: "info",
                message: format!(
                    "A full rebuild of {} is under way{why}. Pages show the old history until it is done.",
                    of_words(app, r)
                ),
                since_ms: Some(r.started_ms),
                fix_link: Some(LINK.into()),
                detail: Some(json!({ "causes": causes_json(&r.causes) })),
            }];
        }
        Some(r) if r.status == FullStatus::Failed => {
            let mut out = vec![Notice {
                code: "full_rebuild_failed",
                level: "warning",
                message: format!(
                    "The full rebuild of {} failed{}. {}",
                    of_words(app, r),
                    if r.switch_unfinished {
                        " while a car was switched: start it again to make that car whole"
                    } else {
                        "; the old history was kept"
                    },
                    r.error.as_deref().unwrap_or("")
                )
                .trim_end()
                .to_string(),
                since_ms: r.finished_ms,
                fix_link: Some(LINK.into()),
                detail: None,
            }];
            // (a car an earlier run left so is told of too, whatever this one says of its own)
            let told = r.car().filter(|_| r.switch_unfinished);
            let half = stale.iter().copied().filter(|c| Some(*c) != told && is_half(&e, *c)).collect();
            out.extend(offered(app, &e, half));
            return out;
        }
        _ => {}
    }
    offered(app, &e, stale).into_iter().collect()
}

/// Whether a run left the car half switched, and none made it whole since.
fn is_half(e: &Engine, car: CarId) -> bool {
    e.full_half_switched(car).unwrap_or(false)
}

/// The notice that offers a full rebuild of these cars (`None`: there are none), the ones left half switched first.
fn offered(app: &AppState, e: &Engine, stale: Vec<CarId>) -> Option<Notice> {
    if stale.is_empty() {
        return None;
    }
    let names = |cars: &[CarId]| cars.iter().map(|c| app.car_name(*c)).collect::<Vec<_>>().join(", ");
    let (half, old): (Vec<CarId>, Vec<CarId>) = stale.iter().copied().partition(|c| is_half(e, *c));
    let mut said = Vec::new();
    if !half.is_empty() {
        said.push(format!(
            "A full rebuild ended while {} was switched to its new history, so that history is not whole: start a full \
             rebuild of it again to make it whole.",
            names(&half)
        ));
    }
    if !old.is_empty() {
        let why = e.stale_causes(&old).first().map(|c| format!(" ({})", c.text)).unwrap_or_default();
        said.push(format!(
            "This server decodes the stored logs differently from the one that made the history of {}{why}: a full \
             rebuild makes it again.",
            names(&old)
        ));
    }
    let causes = e.stale_causes(&stale);
    Some(Notice {
        code: "full_rebuild_offered",
        level: "warning",
        message: said.join(" "),
        since_ms: None,
        fix_link: Some(LINK.into()),
        detail: Some(json!({
            "cars": stale.iter().map(|c| ids::car(*c)).collect::<Vec<_>>(),
            "causes": causes_json(&causes),
        })),
    })
}

/// Why a full rebuild runs, for a notice: " (server updated: positions are worked out differently, and 1 more)".
fn why_words(r: &FullRecord) -> String {
    match r.causes.as_slice() {
        [] => String::new(),
        [one] => format!(" ({})", lower_first(&one.text)),
        [one, rest @ ..] => format!(" ({}, and {} more)", lower_first(&one.text), rest.len()),
    }
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_lowercase().chain(c).collect()).unwrap_or_default()
}

/// A car's end in a run (`r.parts[i]`), in words for its audit entry: as a run of that car alone says it.
fn part_words(app: &AppState, e: &Engine, r: &FullRecord, i: usize) -> Option<String> {
    let p = r.parts.get(i)?;
    let end = p.end?;
    let name = app.car_name(p.car);
    let error = || r.error.as_deref().unwrap_or("no reason given").trim_end_matches('.').to_string();
    Some(match end.status {
        FullStatus::Done => {
            let mins = end.at_ms.saturating_sub(p.taken_ms).div_ceil(60_000);
            // every log that could not be worked on (the list keeps the first ones only), and what else went wrong
            let problems =
                end.logs_failed + r.errors.iter().filter(|x| x.car == Some(p.car) && x.log.is_none()).count() as u64;
            format!(
                "Full rebuild of {name} done in {mins} min: {} logs decoded again{}.",
                end.logs_done.saturating_sub(end.logs_failed),
                match problems {
                    0 => String::new(),
                    1 => ", 1 problem".into(),
                    n => format!(", {n} problems"),
                }
            )
        }
        FullStatus::Failed if r.switch_unfinished => format!(
            "Full rebuild of {name} failed during its switch (start it again to make the car whole): {}.",
            error()
        ),
        // (a run before this one left it so, and this one ended before it began the car)
        FullStatus::Failed if is_half(e, p.car) => format!(
            "Full rebuild of {name} failed, the car still half switched by a run before (start it again to make the car \
             whole): {}.",
            error()
        ),
        FullStatus::Cancelled if is_half(e, p.car) => format!(
            "Full rebuild of {name} cancelled, the car still half switched by a run before (start it again to make the \
             car whole)."
        ),
        FullStatus::Failed => format!("Full rebuild of {name} failed (the old history was kept): {}.", error()),
        FullStatus::Cancelled => format!("Full rebuild of {name} cancelled (the car kept its history)."),
        FullStatus::Running => return None,
    })
}

/// The run's own end in words, for its entry on no car (the full admins'), as a run of more than one car.
fn run_words(app: &AppState, e: &Engine, r: &FullRecord) -> Option<String> {
    let took = r.finished_ms.map_or(0, |f| f.saturating_sub(r.started_ms));
    let mins = took.div_ceil(60_000);
    let of = of_words(app, r);
    let half: Vec<String> = r.cars.iter().filter(|c| is_half(e, **c)).map(|c| app.car_name(*c)).collect();
    let half = if half.is_empty() {
        String::new()
    } else {
        format!(" Still half switched, start it again to make it whole: {}.", half.join(", "))
    };
    Some(match r.status {
        FullStatus::Done => format!(
            "Full rebuild of {of} done in {mins} min: {} logs decoded again{}.",
            r.logs_done.saturating_sub(r.logs_failed),
            match r.logs_failed + r.errors.iter().filter(|e| e.log.is_none()).count() as u64 {
                0 => String::new(),
                1 => ", 1 problem".into(),
                n => format!(", {n} problems"),
            }
        ),
        FullStatus::Failed if r.switch_unfinished => format!(
            "Full rebuild of {of} failed during a car's switch (start it again to make the car whole): {}.",
            r.error.as_deref().unwrap_or("no reason given").trim_end_matches('.')
        ),
        FullStatus::Failed => format!(
            "Full rebuild of {of} failed (the old history was kept): {}.{half}",
            r.error.as_deref().unwrap_or("no reason given").trim_end_matches('.')
        ),
        FullStatus::Cancelled => {
            format!("Full rebuild of {of} cancelled (the cars not switched yet kept their history).{half}")
        }
        FullStatus::Running => return None,
    })
}

/// The ends the audit log does not have yet: each car's as it ends (on the car, when it ended: a run of it alone
/// would end then), and a run's of more than one car once it ends (on no car).
fn audit_ends(app: &AppState, e: &Engine) {
    let Ok(runs) = e.full_rebuild_to_audit() else { return };
    for r in &runs {
        for (i, p) in r.parts.iter().enumerate() {
            if p.audited_end {
                continue;
            }
            let Some(summary) = part_words(app, e, r, i) else { continue };
            let details = crate::ctx::audit_details(Some(&target("car", Some(p.car), "")), &summary);
            match app.accounts.audit().record(None, None, "car-full-rebuild", &details) {
                Ok(()) => {
                    let _ = e.full_rebuild_part_audited(r.id, i);
                }
                Err(err) => tracing::warn!("audit: {err}"),
            }
        }
        if r.running() || r.audited_end {
            continue;
        }
        let written = match run_words(app, e, r).filter(|_| of_many(r)) {
            Some(summary) => {
                let details = crate::ctx::audit_details(None, &summary);
                app.accounts.audit().record(None, None, "car-full-rebuild", &details)
            }
            None => Ok(()),
        };
        match written {
            Ok(()) => {
                let _ = e.full_rebuild_audited(r.id);
                // its notice goes (or the failed one comes): the open pages read the notices again
                tell_pages(app, json!({ "code": "full_rebuild_ended" }));
            }
            Err(err) => tracing::warn!("audit: {err}"),
        }
    }
}

/// Causes in words, for an audit entry: "Server updated: ...; Asked for by root".
fn why_of(causes: &[Cause]) -> String {
    causes.iter().map(|c| c.text.trim_end_matches('.')).collect::<Vec<_>>().join("; ")
}

/// The most characters a planned run's audit entry is given: the audit log keeps 2000 of an entry, and room is left
/// for the car it is on (`[car:c12] `).
const PLANNED_WORDS_MAX: usize = 1_900;

/// [`why_of`] in at most `room` characters: the causes that fit, in their order, then how many more there are (the
/// run's status and its notice list every one, with its link). An entry cut at the audit log's length would lose
/// what comes after the causes: when the run starts.
fn why_within(causes: &[Cause], room: usize) -> String {
    let all: Vec<&str> = causes.iter().map(|c| c.text.trim_end_matches('.')).collect();
    for shown in (0..=all.len()).rev() {
        let mut why = all[..shown].join("; ");
        let more = all.len() - shown;
        if shown == 0 {
            why = format!("{more} cause{}", if more == 1 { "" } else { "s" });
        } else if more > 0 {
            why.push_str(&format!("; and {more} more"));
        }
        if why.chars().count() <= room {
            return why;
        }
    }
    format!("{} causes", all.len())
}

/// The audit entry of a full rebuild planned for a new version: `of` what (a car's name, "every car"), `r` the run
/// (of that car alone, [`engine::full_view::seen_by`], for its entry on the car, whose causes then name no one: who
/// asked is an account its admins may not be told of), and when it starts as `r` waits at `now`.
fn planned_words(of: &str, r: &FullRecord, now: u64, unnamed: bool) -> String {
    let mut causes = Vec::new();
    for c in &r.causes {
        Cause::add(&mut causes, if unnamed && c.code == "owner" { Cause::owner(None) } else { c.clone() });
    }
    let when = match r.hold_now(now) {
        Some(h) if h.kind == HoldKind::Paused => "it waits, paused, until an admin starts it".to_string(),
        Some(h) if h.kind == HoldKind::Tonight => "it waits for tonight".to_string(),
        Some(h) => format!(
            "it starts in {} min unless an admin chooses otherwise",
            h.until_ms.map_or(0, |u| u.saturating_sub(now)).div_ceil(60_000)
        ),
        None => "it started at once".to_string(),
    };
    let (head, tail) = (format!("Planned a full rebuild of {of} ("), format!("): {when}."));
    let room = PLANNED_WORDS_MAX.saturating_sub(head.chars().count() + tail.chars().count());
    format!("{head}{}{tail}", why_within(&causes, room))
}

/// One look: the ends of a full rebuild into the audit log, and the one a new version calls for started.
pub fn watch_once(app: &AppState) {
    let Ok(e) = app.service::<Engine>() else { return };
    // a repaired drives table's end (a rebuild of any kind, or an admin's repair, did it)
    if super::system::audit_repairs(app, &e) > 0 {
        // (the notice of the damage goes, and one of what could not be recovered may come)
        tell_pages(app, json!({ "code": "data_repaired" }));
    }
    audit_ends(app, &e);
    // a wait that ended: the worker goes on
    e.full_rebuild_tick();
    // a new version's: planned once per version (one that failed or was cancelled is offered, not run again)
    // (each car once, on its own: one whose data is being re-dated at a later look, never holding back the others)
    match e.full_rebuild_auto_plan(e.full_rebuild_grace_ms()) {
        Ok(Some((r, planned))) => {
            // (on the engine's clock, which the plan's wait was set by: its grace is told as the length set, counted
            // from the plan)
            let now = engine::now_ms();
            // each car's on the car, as a run of it alone would be planned: that run's causes (naming no one: the
            // car's admins read it) and its wait
            for c in planned {
                let Some(v) = engine::full_view::seen_by(&r, &|x| x == c).filter(FullRecord::running) else { continue };
                let summary = planned_words(&app.car_name(c), &v, now, true);
                let details = crate::ctx::audit_details(Some(&target("car", Some(c), "")), &summary);
                if let Err(err) = app.accounts.audit().record(None, None, "car-full-rebuild", &details) {
                    tracing::warn!("audit: {err}");
                }
            }
            // the run planned as a whole (for the admins who see every car): the one after a run being cancelled
            let r = if r.cancel { r.from_queue(r.id + 1, r.version.clone(), now).unwrap_or(r) } else { r };
            let why = why_of(&r.causes);
            if of_many(&r) {
                let summary = planned_words(&of_words(app, &r), &r, now, false);
                let details = crate::ctx::audit_details(None, &summary);
                if let Err(err) = app.accounts.audit().record(None, None, "car-full-rebuild", &details) {
                    tracing::warn!("audit: {err}");
                }
            }
            tracing::info!("full rebuild of {} planned: {why}", of_words(app, &r));
        }
        Ok(None) => {}
        // planned at a later look, once the re-dating is done
        Err(StartError::Rezoning(car)) => {
            tracing::info!("the full rebuild a new version calls for waits for the re-dating of car {car}'s data")
        }
        Err(err) => tracing::warn!("the full rebuild a new version calls for was not planned: {err}"),
    }
}

/// A `notice` event for the admins' open pages (they read the notices again).
fn tell_pages(app: &AppState, notice: Value) {
    app.events.publish(crate::events::Event::Notice {
        notice: std::sync::Arc::new(notice),
        admins_only: true,
        // (the full rebuild's notices name the cars of the run, and a repair's its car)
        every_car: true,
    });
}

/// Tells the open pages when the full rebuild's notices change (planned, under way, paused, failed, gone): they read
/// the notices again on a `notice` event, as for the other inputs' notices. Admins only, as the notices are.
pub fn announce_notices(app: &AppState, last: &mut Option<String>) {
    let now = notices(app);
    let key = serde_json::to_string(&now).unwrap_or_default();
    if last.as_deref() == Some(key.as_str()) {
        return;
    }
    let first = last.is_none();
    *last = Some(key);
    // at start nothing has changed for a page yet (it reads the notices when it opens)
    if first && now.is_empty() {
        return;
    }
    let notice = match now.first() {
        Some(n) => serde_json::to_value(n).unwrap_or(Value::Null),
        None => json!({ "code": "full_rebuild_ended" }),
    };
    tell_pages(app, notice);
}

/// Looks at the full rebuild every [`WATCH_EVERY`] (see [`watch_once`]), off the async threads.
pub fn spawn_watch(app: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut shown: Option<String> = None;
        loop {
            // a server whose data moved away starts no rebuild and writes no audit entry
            if crate::moving::data_moved(&app) {
                return;
            }
            // (a look writes the full rebuild's record and the audit log: it holds a writer of the history, given
            // back as the look ends, so a stop waits for it even once this task is aborted; none once it is stopping)
            let Ok(writer) = app.history_writer() else {
                tokio::time::sleep(WATCH_EVERY).await;
                continue;
            };
            let a = app.clone();
            if let Ok(s) = tokio::task::spawn_blocking(move || {
                let _writer = writer;
                watch_once(&a);
                announce_notices(&a, &mut shown);
                shown
            })
            .await
            {
                shown = s;
            } else {
                shown = None;
            }
            tokio::time::sleep(WATCH_EVERY).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::full::FullError;
    use engine::full_view;

    /// A second, in ms (the speeds want whole seconds).
    const S: u64 = 1000;
    /// The steps of a car under way, as the worker takes them: copied, decoding, half and all its logs decoded, its
    /// days, its days done, switching, switched (the run moves on to the next car).
    const STEPS: u8 = 8;

    /// A car after another reads none done until its logs are counted, not the cars' before it all done.
    #[test]
    fn a_second_car_whose_logs_are_not_counted_yet_has_none_done() {
        let asks = vec![(1, Vec::new()), (2, Vec::new())];
        let mut r = FullRecord::begin(1, asks, false, Reason::Owner, None, None, "v".into(), 10);
        r.phase_at(Phase::Decoding, 15);
        assert_eq!(percent(&r), None, "the first car, before its first log");
        (r.logs_done, r.logs_total) = (20, 20);
        assert_eq!(percent(&r), Some(100));
        r.next_car_at(20);
        r.phase_at(Phase::Decoding, 30);
        assert_eq!(percent(&r), Some(0));
        r.logs_total = 40;
        assert_eq!(percent(&r), Some(50));
    }

    /// The car under way's step `k` at `t`, as the engine's worker makes it ([`FullRecord`]'s own steps, the job's
    /// counts as the record takes them in).
    fn step(r: &mut FullRecord, k: u8, t: u64) {
        if k == 0 {
            // (the worker takes the turn first: a car waiting its own grace lets one that waits nothing go)
            r.turn_at(t);
        }
        let car = r.car().expect("a car under way");
        let (logs, days) = (10 * u64::from(car) + 3, u64::from(car) + 2);
        match k {
            0 => {
                r.phase_at(Phase::Copying, t);
                r.bytes_copied = 500 * u64::from(car);
                r.logs_done = r.car_base_logs;
                r.logs_total = r.car_base_logs;
                r.bytes_done = r.car_base_bytes;
                r.bytes_total = r.car_base_bytes;
                r.logs_failed = r.car_base_failed;
            }
            1 => {
                r.phase_at(Phase::Decoding, t);
                r.days_done = r.car_base_days;
                r.days_total = r.car_base_days + days;
            }
            2 => {
                r.logs_total = r.base_logs + logs;
                r.logs_done = r.base_logs + logs / 2;
                r.bytes_total = r.base_bytes + 100 * logs;
                r.bytes_done = r.base_bytes + 50 * logs;
                // (the days whose logs are all decoded counted as the decoding passes them)
                r.days_done = r.car_base_days + days / 2;
                r.last_progress_ms = t;
            }
            3 => {
                r.logs_done = r.base_logs + logs;
                r.bytes_done = r.bytes_total;
                r.logs_failed = r.car_base_failed + 1;
                let log = Some(format!("log-of-car-{car}"));
                r.errors.push(FullError { car: Some(car), log, message: "It is cut short.".into(), at_ms: t });
                r.last_progress_ms = t;
            }
            4 => {
                r.phase_at(Phase::Days, t);
                // (those worked out while decoding stay done: the step works out the rest)
                r.days_total = r.car_base_days + days;
            }
            5 => {
                r.days_done = r.car_base_days + days;
                r.last_progress_ms = t;
            }
            6 => {
                r.phase_at(Phase::Switching, t);
                r.switch_step = Some(SwitchStep::Swapping);
            }
            _ => r.next_car_at(t),
        }
    }

    enum Ev {
        /// An admin's ask for these cars (`true`: every car).
        Ask(&'static [CarId], bool),
        /// A new version's plan of these cars, each waiting [`GRACE`].
        Version(&'static [CarId]),
        Step(u8),
        /// An admin who sees every car starts the run now, puts it off until tonight or pauses it.
        When(When),
        Cancel,
        /// The worker ends the run so (`Failed`: on the car under way).
        End(FullStatus),
    }

    /// A car's steps from `t` on, one a second.
    fn car_at(t: u64) -> Vec<(u64, Ev)> {
        (0..STEPS).map(|k| (t + u64::from(k), Ev::Step(k))).collect()
    }

    /// A new version's grace in these scripts.
    const GRACE: u64 = 4 * S;

    /// A server: a real engine over a data folder of its own (never started: no worker, the run's steps are the
    /// script's, on its clock), its full rebuild kept and read as the engine does (its record, its cars' last runs,
    /// the rebuilds' history and what it keeps of each car).
    struct Server {
        _dir: tempfile::TempDir,
        db: db::Db,
        e: Engine,
    }

    impl Server {
        fn new() -> Server {
            let dir = tempfile::tempdir().expect("a folder");
            let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
            std::fs::create_dir_all(&data).expect("its data folder");
            let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).expect("a vault");
            let v = std::sync::Arc::new(v);
            let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
            let db = db::Db::open(&data, v, db::Options::default()).expect("its db");
            Server { _dir: dir, db: db.clone(), e: Engine::new(db, store, engine::Options::default()) }
        }

        fn play(&mut self, ev: &Ev, t: u64) {
            let e = &self.e;
            match ev {
                Ev::Ask(cars, all) => {
                    let asks = cars.iter().map(|c| (*c, vec![Cause::owner(Some("root"))])).collect();
                    e.full_rebuild_ask_for_tests(asks, *all, Reason::Owner, Some("root".into()), None, t)
                        .expect("asked");
                }
                Ev::Version(cars) => {
                    let update = Cause::new("server_update", "Server updated: made up");
                    let asks = cars.iter().map(|c| (*c, vec![update.clone()])).collect();
                    let grace = engine::full::Hold { kind: HoldKind::Grace, until_ms: Some(t + GRACE) };
                    e.full_rebuild_ask_for_tests(asks, false, Reason::Version, None, Some(grace), t).expect("planned");
                }
                Ev::Step(k) => {
                    e.full_rebuild_edit_for_tests(|r| step(r, *k, t)).expect("a run");
                }
                Ev::When(w) => {
                    e.full_rebuild_edit_for_tests(|r| r.when_at(*w)).expect("a run");
                }
                Ev::Cancel => {
                    e.full_rebuild_edit_for_tests(|r| r.cancel_at(t)).expect("a run");
                }
                Ev::End(status) => {
                    if *status == FullStatus::Failed {
                        e.full_rebuild_edit_for_tests(|r| {
                            r.error = Some("The disk is full".into());
                            let car = r.car();
                            r.errors.push(FullError { car, log: None, message: "The disk is full".into(), at_ms: t });
                        })
                        .expect("a run");
                    }
                    e.full_rebuild_end_for_tests(*status, t).expect("ended");
                }
            }
        }

        /// What the admin of car 1 alone reads at `now`: the status endpoint's body (the live `job` event's too).
        fn seen(&self, now: u64) -> Value {
            status_seen(&self.e, &|c| c == 1, now).expect("their status").0
        }
    }

    /// Plays both scripts second by second: at every moment, what the admin of car 1 reads of the `mixed` server's
    /// run (with cars they do not see) is exactly what they read of the `solo` server's, where car 1 alone ran.
    fn same_as_alone(mixed: &[(u64, Ev)], solo: &[(u64, Ev)]) {
        let (mut m, mut s) = (Server::new(), Server::new());
        let until = mixed.iter().chain(solo).map(|(t, _)| *t).max().unwrap_or(0) + 3;
        let mut seen_running = false;
        for second in 0..=until {
            let t = 1_000_000 + second * S;
            for (at, ev) in mixed.iter().filter(|(at, _)| *at == second) {
                m.play(ev, 1_000_000 + at * S);
            }
            for (at, ev) in solo.iter().filter(|(at, _)| *at == second) {
                s.play(ev, 1_000_000 + at * S);
            }
            // (also a moment later: the rates and the stall run on the clock)
            for now in [t, t + S / 2] {
                let (a, b) = (m.seen(now), s.seen(now));
                assert_eq!(a, b, "at second {second}: of the run with other cars\n{a:#}\nalone\n{b:#}");
                let text = a.to_string();
                assert!(!text.contains("\"c2") && !text.contains("\"c3") && !text.contains("root"), "{text}");
                seen_running |= a["state"] == "running";
            }
        }
        assert!(seen_running, "the scripts never ran a car of theirs");
    }

    /// One run of three cars, theirs between two others: theirs waits for its turn (queued), runs, and is done when
    /// it is, while the run goes on.
    #[test]
    fn a_run_with_other_cars_before_and_after_theirs_reads_as_theirs_alone() {
        let mut mixed = vec![(0, Ev::Ask(&[2, 1, 3], true))];
        mixed.extend(car_at(1));
        mixed.extend(car_at(9));
        mixed.extend(car_at(17));
        mixed.push((25, Ev::End(FullStatus::Done)));
        let mut solo = vec![(0, Ev::Ask(&[1], false))];
        solo.extend(car_at(9));
        solo.push((16, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);
    }

    /// Their car's ask joins a run of another car under way, and a third car joins after it: their run begins
    /// with their ask, why is theirs, and nothing of it before.
    #[test]
    fn their_ask_joining_a_run_of_another_car_reads_as_a_run_started_then() {
        let mut mixed = vec![(0, Ev::Ask(&[2], false)), (3, Ev::Ask(&[1], false)), (12, Ev::Ask(&[3], false))];
        mixed.extend(car_at(1));
        mixed.extend(car_at(9));
        mixed.extend(car_at(17));
        mixed.push((24, Ev::End(FullStatus::Done)));
        let mut solo = vec![(3, Ev::Ask(&[1], false))];
        solo.extend(car_at(9));
        solo.push((16, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);
    }

    /// A run that fails on another car before theirs had its turn: theirs reads as cancelled then (and one that
    /// fails on another car after theirs was done leaves theirs done).
    #[test]
    fn a_run_failing_on_another_car_reads_as_theirs_cancelled_or_done() {
        let mut mixed = vec![(0, Ev::Ask(&[2, 1], false))];
        mixed.extend(car_at(1).into_iter().take(5));
        mixed.push((6, Ev::End(FullStatus::Failed)));
        let solo = vec![(0, Ev::Ask(&[1], false)), (6, Ev::Cancel), (6, Ev::End(FullStatus::Cancelled))];
        same_as_alone(&mixed, &solo);

        let mut mixed = vec![(0, Ev::Ask(&[1, 3], false))];
        mixed.extend(car_at(1));
        mixed.extend(car_at(9).into_iter().take(3));
        mixed.push((12, Ev::End(FullStatus::Failed)));
        let mut solo = vec![(0, Ev::Ask(&[1], false))];
        solo.extend(car_at(1));
        solo.push((8, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);
    }

    /// A run cancelled while their car waits its turn behind another car: theirs reads cancelled at once, whatever
    /// that car does until the run ends (a switch that touched it is finished first), as a run of theirs alone,
    /// queued, would end.
    #[test]
    fn a_run_cancelled_before_their_cars_turn_reads_as_theirs_cancelled_at_once() {
        // cancelled while the other car is switching: the run ends once its switch is done
        let mut mixed = vec![(0, Ev::Ask(&[2, 1], false)), (7, Ev::Cancel)];
        mixed.extend(car_at(1));
        mixed.push((10, Ev::End(FullStatus::Cancelled)));
        let solo = vec![(0, Ev::Ask(&[1], false)), (7, Ev::Cancel), (7, Ev::End(FullStatus::Cancelled))];
        same_as_alone(&mixed, &solo);
        // cancelled while the other car decodes: the run ends at the worker's next step
        let mut mixed = vec![(0, Ev::Ask(&[2, 1], false)), (3, Ev::Cancel)];
        mixed.extend(car_at(1).into_iter().take(3));
        mixed.push((5, Ev::End(FullStatus::Cancelled)));
        let solo = vec![(0, Ev::Ask(&[1], false)), (3, Ev::Cancel), (3, Ev::End(FullStatus::Cancelled))];
        same_as_alone(&mixed, &solo);
    }

    /// Their ask while a run of another car is being cancelled is kept (never refused: a refusal would tell them of
    /// that run) and starts the run after it: it reads as their run, queued from their ask on.
    #[test]
    fn their_ask_while_another_cars_run_stops_reads_as_their_run_queued() {
        let mut mixed = vec![(0, Ev::Ask(&[2], false)), (4, Ev::Cancel), (5, Ev::Ask(&[1], false))];
        mixed.extend(car_at(1).into_iter().take(3));
        mixed.push((7, Ev::End(FullStatus::Cancelled)));
        mixed.extend(car_at(8));
        mixed.push((15, Ev::End(FullStatus::Done)));
        let mut solo = vec![(5, Ev::Ask(&[1], false))];
        solo.extend(car_at(8));
        solo.push((15, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);
    }

    /// Their car asked for again in the same run, after its part was done: two runs of theirs, the first in their
    /// history, the second queued behind the other car.
    #[test]
    fn their_car_taken_in_again_after_its_turn_reads_as_a_second_run() {
        let mut mixed = vec![(0, Ev::Ask(&[1, 2], false)), (12, Ev::Ask(&[1], false))];
        mixed.extend(car_at(1));
        mixed.extend(car_at(9));
        mixed.extend(car_at(17));
        mixed.push((24, Ev::End(FullStatus::Done)));
        let mut solo = vec![(0, Ev::Ask(&[1], false)), (12, Ev::Ask(&[1], false))];
        solo.extend(car_at(1));
        solo.push((8, Ev::End(FullStatus::Done)));
        solo.extend(car_at(17));
        solo.push((24, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);
    }

    /// Their car failing in a run with other cars reads as their run failing (with their car's errors alone).
    #[test]
    fn their_car_failing_in_a_run_with_other_cars_reads_as_theirs_failing() {
        let mut mixed = vec![(0, Ev::Ask(&[3, 1, 2], true))];
        mixed.extend(car_at(1));
        mixed.extend(car_at(9).into_iter().take(4));
        mixed.push((13, Ev::End(FullStatus::Failed)));
        let mut solo = vec![(0, Ev::Ask(&[1], false))];
        solo.extend(car_at(9).into_iter().take(4));
        solo.push((13, Ev::End(FullStatus::Failed)));
        same_as_alone(&mixed, &solo);
    }

    /// A new version's plan of their car while a run of another car is under way: their car joins it, waiting the
    /// version's grace as a run of it planned alone would (whether the other car's turn ends before the grace or
    /// after), then its turn.
    #[test]
    fn a_new_versions_plan_joining_a_run_of_another_car_reads_as_theirs_planned_alone() {
        // the grace ends while the other car's turn still runs
        let mut mixed = vec![(0, Ev::Ask(&[2], false)), (3, Ev::Version(&[1]))];
        mixed.extend(car_at(1));
        mixed.extend(car_at(9));
        mixed.push((16, Ev::End(FullStatus::Done)));
        let mut solo = vec![(3, Ev::Version(&[1]))];
        solo.extend(car_at(9));
        solo.push((16, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);

        // the other car's turn ends first: the run waits for their car's grace
        let mut mixed = vec![(0, Ev::Ask(&[2], false)), (6, Ev::Version(&[1]))];
        mixed.extend(car_at(1));
        mixed.extend(car_at(10));
        mixed.push((17, Ev::End(FullStatus::Done)));
        let mut solo = vec![(6, Ev::Version(&[1]))];
        solo.extend(car_at(10));
        solo.push((17, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);
    }

    /// Their ask while the run's next car (one they do not see) waits a new version's grace, or before that car's turn
    /// came: their car goes when the car before it is done, never waiting behind the other car's grace (which goes on
    /// after theirs), so their run reads as theirs alone, its worker too.
    #[test]
    fn their_ask_never_waits_behind_another_cars_grace() {
        // asked while the other car's turn waits its grace
        let mut mixed = vec![(0, Ev::Ask(&[2], false)), (6, Ev::Version(&[3])), (9, Ev::Ask(&[1], false))];
        mixed.extend(car_at(1));
        mixed.extend(car_at(10));
        mixed.extend(car_at(18));
        mixed.push((25, Ev::End(FullStatus::Done)));
        let mut solo = vec![(9, Ev::Ask(&[1], false))];
        solo.extend(car_at(10));
        solo.push((17, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);

        // asked before that turn came: theirs is next once the car before it is done
        let mut mixed = vec![(0, Ev::Ask(&[2], false)), (6, Ev::Version(&[3])), (7, Ev::Ask(&[1], false))];
        mixed.extend(car_at(1));
        mixed.extend(car_at(9));
        mixed.extend(car_at(17));
        mixed.push((24, Ev::End(FullStatus::Done)));
        let mut solo = vec![(7, Ev::Ask(&[1], false))];
        solo.extend(car_at(9));
        solo.push((16, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);
    }

    /// An admin's ask for another car never ends their car's grace: a new version's plan of their car and another
    /// (the other asked for meanwhile, going first), or kept while a run is being cancelled (an admin's ask for the
    /// other car kept after it), reads as their car's plan alone, waiting its grace.
    #[test]
    fn another_cars_ask_never_ends_their_cars_grace() {
        let mut mixed = vec![(0, Ev::Version(&[1, 2])), (1, Ev::Ask(&[2], false))];
        mixed.extend(car_at(2));
        mixed.extend(car_at(10));
        mixed.push((17, Ev::End(FullStatus::Done)));
        let mut solo = vec![(0, Ev::Version(&[1]))];
        solo.extend(car_at(10));
        solo.push((17, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);

        let mut mixed =
            vec![(0, Ev::Ask(&[2], false)), (4, Ev::Cancel), (5, Ev::Version(&[1])), (6, Ev::Ask(&[2], false))];
        mixed.extend(car_at(1).into_iter().take(3));
        mixed.push((7, Ev::End(FullStatus::Cancelled)));
        mixed.extend(car_at(8));
        mixed.extend(car_at(16));
        mixed.push((23, Ev::End(FullStatus::Done)));
        let mut solo = vec![(5, Ev::Version(&[1]))];
        solo.extend(car_at(16));
        solo.push((23, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);
    }

    /// An admin cancels a run while their car waits behind another car's turn: theirs reads as their run cancelled
    /// at once, as a run of theirs alone, queued, ends at the cancel (no worker of theirs to stop), whatever the other
    /// car does until the run ends ([`a_run_cancelled_before_their_cars_turn_reads_as_theirs_cancelled_at_once`]).
    #[test]
    fn a_run_cancelled_while_their_car_waits_reads_as_theirs_cancelled() {
        let mut mixed = vec![(0, Ev::Ask(&[2, 1], false)), (5, Ev::Cancel), (7, Ev::End(FullStatus::Cancelled))];
        mixed.extend(car_at(1).into_iter().take(4));
        let solo = vec![(0, Ev::Ask(&[1], false)), (5, Ev::Cancel), (5, Ev::End(FullStatus::Cancelled))];
        same_as_alone(&mixed, &solo);
    }

    /// Their ask while a run of another car is paused or put off (by an admin who sees every car, before their car
    /// was in it): the other car keeps its turn, and their car waits none of the pause of its own but waits for its
    /// turn behind it (queued, never paused: that it waits its turn is all they read of the other car), then runs
    /// once the other car's turn is done, as a run of it alone started by their ask and kept waiting for the server's
    /// one worker would read.
    #[test]
    fn their_ask_joining_a_paused_run_of_another_car_waits_its_turn() {
        for when in [When::Pause, When::Tonight(1_000_000 + 60 * S)] {
            // the other car paused while it is decoded, started now later: it goes on where it was, then theirs
            let mut mixed = vec![
                (0, Ev::Ask(&[2], false)),
                (4, Ev::When(when)),
                (5, Ev::Ask(&[1], false)),
                (10, Ev::When(When::Now)),
            ];
            mixed.extend(car_at(1).into_iter().take(3));
            mixed.extend((3..STEPS).map(|k| (8 + u64::from(k), Ev::Step(k))));
            mixed.extend(car_at(16));
            mixed.push((23, Ev::End(FullStatus::Done)));
            let mut solo = vec![(5, Ev::Ask(&[1], false))];
            solo.extend(car_at(16));
            solo.push((23, Ev::End(FullStatus::Done)));
            same_as_alone(&mixed, &solo);

            // a new version's plan of the other car, paused before its turn began: it keeps its turn all the same
            let mut mixed =
                vec![(0, Ev::Version(&[2])), (1, Ev::When(when)), (2, Ev::Ask(&[1], false)), (5, Ev::When(When::Now))];
            mixed.extend(car_at(6));
            mixed.extend(car_at(14));
            mixed.push((21, Ev::End(FullStatus::Done)));
            let mut solo = vec![(2, Ev::Ask(&[1], false))];
            solo.extend(car_at(14));
            solo.push((21, Ev::End(FullStatus::Done)));
            same_as_alone(&mixed, &solo);
        }
    }

    /// Their car paused or put off while it is decoded keeps its turn and its progress when an admin asks for a car
    /// they do not see meanwhile: no turn is handed over and nothing of their car is made again, so what they read
    /// never moves for the other car's ask (a reset of their car's progress would tell them of it). Started now, their
    /// car goes on where it was.
    #[test]
    fn another_cars_ask_while_their_car_is_paused_reads_as_nothing() {
        for when in [When::Pause, When::Tonight(1_000_000 + 60 * S)] {
            let mut mixed = vec![
                (0, Ev::Ask(&[1], false)),
                (4, Ev::When(when)),
                (5, Ev::Ask(&[2], false)),
                (8, Ev::When(When::Now)),
            ];
            mixed.extend(car_at(1).into_iter().take(3));
            mixed.extend((3..STEPS).map(|k| (6 + u64::from(k), Ev::Step(k))));
            mixed.extend(car_at(14));
            mixed.push((21, Ev::End(FullStatus::Done)));
            let mut solo = vec![(0, Ev::Ask(&[1], false)), (4, Ev::When(when)), (8, Ev::When(When::Now))];
            solo.extend(car_at(1).into_iter().take(3));
            solo.extend((3..STEPS).map(|k| (6 + u64::from(k), Ev::Step(k))));
            solo.push((13, Ev::End(FullStatus::Done)));
            same_as_alone(&mixed, &solo);
        }
    }

    /// A run with their car still to do paused or put off until tonight (then started now, or tonight come): theirs
    /// reads paused or put off, as a run of their car alone would, while another car is under way.
    #[test]
    fn a_run_with_their_car_paused_or_put_off_reads_as_theirs_so() {
        // paused while the other car is decoded, started now later
        let mut mixed = vec![(0, Ev::Ask(&[2, 1], false)), (4, Ev::When(When::Pause)), (7, Ev::When(When::Now))];
        mixed.extend(car_at(1).into_iter().take(3));
        mixed.extend((3..STEPS).map(|k| (5 + u64::from(k), Ev::Step(k))));
        mixed.extend(car_at(13));
        mixed.push((20, Ev::End(FullStatus::Done)));
        let mut solo = vec![(0, Ev::Ask(&[1], false)), (4, Ev::When(When::Pause)), (7, Ev::When(When::Now))];
        solo.extend(car_at(13));
        solo.push((20, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);

        // put off until tonight, which comes
        let tonight = When::Tonight(1_000_000 + 10 * S);
        let mut mixed = vec![(0, Ev::Ask(&[2, 1], false)), (4, Ev::When(tonight))];
        mixed.extend(car_at(1).into_iter().take(3));
        mixed.extend((3..STEPS).map(|k| (7 + u64::from(k), Ev::Step(k))));
        mixed.extend(car_at(15));
        mixed.push((22, Ev::End(FullStatus::Done)));
        let mut solo = vec![(0, Ev::Ask(&[1], false)), (4, Ev::When(tonight))];
        solo.extend(car_at(15));
        solo.push((22, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);
    }

    /// Once their car is done, the run going on with another car (cancelled, or a run of other cars after it) is
    /// none of theirs: their run reads done, as their last run, and in their history.
    #[test]
    fn what_runs_after_their_car_was_done_is_none_of_theirs() {
        let mut mixed = vec![(0, Ev::Ask(&[1, 2], false)), (12, Ev::Cancel), (13, Ev::End(FullStatus::Cancelled))];
        mixed.extend(car_at(1));
        mixed.extend(car_at(9).into_iter().take(3));
        let mut solo = vec![(0, Ev::Ask(&[1], false))];
        solo.extend(car_at(1));
        solo.push((8, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);

        let mut mixed = vec![(0, Ev::Ask(&[1], false))];
        mixed.extend(car_at(1));
        mixed.push((8, Ev::End(FullStatus::Done)));
        mixed.push((9, Ev::Ask(&[2], false)));
        mixed.extend(car_at(10));
        mixed.push((17, Ev::End(FullStatus::Done)));
        let mut solo = vec![(0, Ev::Ask(&[1], false))];
        solo.extend(car_at(1));
        solo.push((8, Ev::End(FullStatus::Done)));
        same_as_alone(&mixed, &solo);
    }

    /// A run kept by the server before cars had parts, of their car and another: none of it is theirs to read (its
    /// start and causes are the whole run's, any car's), while it runs and once it ended.
    #[test]
    fn a_run_kept_before_cars_had_parts_with_another_car_reads_as_none_of_theirs() {
        let gps = Cause::new("gps_layout", "The car's GPS layout changed: its positions are read again");
        let mut r = FullRecord::begin(
            7,
            vec![(2, vec![gps]), (1, vec![Cause::owner(Some("root"))])],
            false,
            Reason::Owner,
            Some("root".into()),
            None,
            engine::full::derived_version(),
            1_000_000,
        );
        let mut old = serde_json::to_value(&r).expect("a record");
        old.as_object_mut().expect("an object").remove("parts");
        let s = Server::new();
        let put = |v: &Value| {
            let bytes = serde_json::to_vec(v).expect("its bytes");
            s.db.kv().put("engine", "full-rebuild", &bytes).expect("kept");
        };
        put(&old);
        let seen = s.seen(1_005_000);
        assert_eq!(seen["state"], "idle", "{seen:#}");
        assert!(!seen.to_string().contains("gps_layout"), "{seen:#}");
        r.status = FullStatus::Cancelled;
        r.finished_ms = Some(1_009_000);
        let mut old = serde_json::to_value(&r).expect("a record");
        old.as_object_mut().expect("an object").remove("parts");
        put(&old);
        let seen = s.seen(1_010_000);
        assert_eq!(seen["state"], "idle", "{seen:#}");
    }

    /// A run kept by the server before cars had parts, of their car still to do and another car under way, carried on
    /// by the server's start: their car is a run of theirs from then on (begun then, for what is known of their car
    /// alone), so what they read and what refuses their car's rebuild agree, and nothing of the other car is told.
    #[test]
    fn a_run_kept_before_cars_had_parts_carried_on_shows_their_car_still_to_do_as_theirs() {
        let gps = Cause::new("gps_layout", "The car's GPS layout changed: its positions are read again");
        let mut r = FullRecord::begin(
            7,
            vec![(2, vec![gps]), (1, vec![Cause::new("server_update", "Server updated: made up")])],
            false,
            Reason::Owner,
            Some("root".into()),
            None,
            engine::full::derived_version(),
            1_000_000,
        );
        r.phase_at(Phase::Decoding, 1_001_000);
        let mut old = serde_json::to_value(&r).expect("a record");
        old.as_object_mut().expect("an object").remove("parts");
        let s = Server::new();
        s.db.kv().put("engine", "full-rebuild", &serde_json::to_vec(&old).expect("its bytes")).expect("kept");
        let only_1 = |c: CarId| c == 1;
        s.e.full_resume_for_tests();
        let now = s.e.full_rebuild_status().expect("read").expect("a run").parts[1].taken_ms;
        assert!(now > 1_001_000, "begun when carried on, not at the run's start");
        let seen = s.seen(now + S);
        assert_eq!(
            (&seen["state"], &seen["phase"], &seen["cars"], &seen["started_ms"], &seen["hold"]),
            (&json!("running"), &json!("queued"), &json!(["c1"]), &json!(now), &Value::Null),
            "{seen:#}"
        );
        assert!(s.e.full_rebuild_running_for(&only_1), "refused as their run under way is");
        assert!(!s.e.full_rebuild_hides_for(&only_1, None), "nothing hidden refuses them");
        let text = seen.to_string();
        assert!(!text.contains("gps_layout") && !text.contains("made up") && !text.contains("c2"), "{seen:#}");
        // (the run as a whole, to an admin who sees every car, is as it was; the car under way's own run began with
        // its turn)
        let all = s.e.full_rebuild_status().expect("read").expect("a run");
        assert_eq!((all.started_ms, all.car(), all.parts[0].taken_ms), (1_000_000, Some(2), 1_000_000), "{all:#?}");
    }

    /// Their car still to do in a run kept by the server before cars had parts, with another car: hidden from them,
    /// yet it holds their car (their car's own rebuild waits for it), and their ask for the car makes it a run of
    /// theirs from that ask on (none of the run's start or causes told).
    #[test]
    fn their_car_still_to_do_in_a_run_kept_before_cars_had_parts_is_theirs_once_asked() {
        let gps = Cause::new("gps_layout", "The car's GPS layout changed: its positions are read again");
        let mut r = FullRecord::begin(
            7,
            vec![(2, vec![gps]), (1, vec![Cause::new("server_update", "Server updated: made up")])],
            false,
            Reason::Version,
            None,
            None,
            engine::full::derived_version(),
            1_000_000,
        );
        r.phase_at(Phase::Decoding, 1_001_000);
        let mut old = serde_json::to_value(&r).expect("a record");
        old.as_object_mut().expect("an object").remove("parts");
        let mut s = Server::new();
        s.db.kv().put("engine", "full-rebuild", &serde_json::to_vec(&old).expect("its bytes")).expect("kept");
        let only_1 = |c: CarId| c == 1;
        assert_eq!(s.seen(1_005_000)["state"], "idle");
        assert!(s.e.full_rebuild_running_for(&only_1), "their car's own work goes on beside the run that makes it");
        assert!(s.e.full_rebuild_hides_for(&only_1, Some(1)) && !s.e.full_rebuild_hides_for(&only_1, Some(3)));
        s.play(&Ev::Ask(&[1], false), 1_006_000);
        let seen = s.seen(1_007_000);
        assert_eq!(
            (&seen["state"], &seen["phase"], &seen["cars"], &seen["started_ms"], &seen["reason"]),
            (&json!("running"), &json!("queued"), &json!(["c1"]), &json!(1_006_000), &json!("owner")),
            "{seen:#}"
        );
        let text = seen.to_string();
        assert!(!text.contains("gps_layout") && !text.contains("server_update") && !text.contains("c2"), "{seen:#}");
        assert!(!s.e.full_rebuild_hides_for(&only_1, None), "shown now");
    }

    /// The history is theirs before it is cut to its length: another car's many runs never push theirs out.
    #[test]
    fn their_history_is_filtered_before_it_is_cut() {
        let run = |cars: Vec<CarId>, at: u64| Run {
            kind: "car".into(),
            cars,
            all: false,
            causes: Vec::new(),
            state: "done".into(),
            started_ms: at,
            finished_ms: at,
            logs: 1,
            parts: Vec::new(),
        };
        let mut kept: Vec<Run> = (0..8).map(|i| run(vec![2], 100 - i)).collect();
        kept.extend((0..6).map(|i| run(vec![1], 50 - i)));
        let h = full_view::history_seen(None, &kept, &|c| c == 1);
        let v = seen_json(None, &h, 0, json!({}), None);
        assert_eq!(v["history"].as_array().map(Vec::len), Some(HISTORY_SHOWN), "{v}");
        assert!(v["history"].as_array().into_iter().flatten().all(|x| x["cars"] == json!(["c1"])), "{v}");
    }

    /// A new version's plan as it is written on a car: the run of that car alone, its causes naming no one (an admin
    /// asked for the car first: who is an account its admins may not be told of), and its own wait (a car the plan
    /// adds to a run under way waits its grace, as alone; one already to do in it goes on with the run).
    #[test]
    fn a_planned_run_on_a_car_names_no_one_and_says_its_own_wait() {
        let grace = engine::full::Hold { kind: HoldKind::Grace, until_ms: Some(2_000 + 600_000) };
        let mut r = FullRecord::begin(
            1,
            vec![(2, Vec::new())],
            false,
            Reason::Owner,
            Some("alice".into()),
            None,
            "v".into(),
            1_000,
        );
        r.take_in(
            vec![(1, vec![Cause::owner(Some("alice"))])],
            false,
            Reason::Owner,
            Some("alice".into()),
            None,
            1_500,
        );
        let update = Cause::new("server_update", "Server updated: made up.");
        let asks = vec![(1, vec![update.clone()]), (3, vec![update])];
        r.take_in(asks, false, Reason::Version, None, Some(grace), 2_000);
        let one = full_view::seen_by(&r, &|c| c == 1).expect("car 1's run");
        assert_eq!(
            planned_words("Comet", &one, 2_000, true),
            "Planned a full rebuild of Comet (Asked for by an admin; Server updated: made up): it started at once."
        );
        let three = full_view::seen_by(&r, &|c| c == 3).expect("car 3's run");
        assert_eq!(
            planned_words("Nova", &three, 2_000, true),
            "Planned a full rebuild of Nova (Server updated: made up): it starts in 10 min unless an admin chooses \
             otherwise."
        );
    }

    /// A plan with many long causes (a server update that changes many rules) says the causes that fit and how many
    /// more, so its audit entry still ends with when the run starts rather than being cut in the middle of a cause.
    #[test]
    fn a_planned_runs_causes_leave_room_for_when_it_starts() {
        let long = "made up ".repeat(30);
        let causes: Vec<Cause> =
            (0..20).map(|i| Cause::new("server_update", format!("Server updated: change {i}, {long}."))).collect();
        let why = why_within(&causes, 1_000);
        assert!(why.chars().count() <= 1_000, "{why}");
        assert!(why.starts_with("Server updated: change 0, made up"), "{why}");
        let shown = why.matches("Server updated: ").count();
        assert!(shown > 0 && why.ends_with(&format!("; and {} more", 20 - shown)), "{why}");
        // all of them when they fit, one too long for the room as a count alone
        assert_eq!(why_within(&causes[..2], 5_000), why_of(&causes[..2]));
        assert_eq!(why_within(&causes[..1], 10), "1 cause");
    }

    /// An admin's ask names no one to an admin of some cars, in the run and its history.
    #[test]
    fn an_admins_ask_names_no_one() {
        let mut c = json!([cause_json(&Cause::owner(Some("root"))), cause_json(&Cause::owner(Some("other")))]);
        unnamed(&mut c);
        assert_eq!(c, json!([cause_json(&Cause::owner(None))]));
    }
}
