//! A car's SMO app log (Settings > Cars): what the SMO app on its Screenmate says of itself, as it sent it to the
//! upload port ([`ingest::app_logs`], which keeps it). It is no CAN log: nothing here reads or changes one. Admins who
//! see the car only.
//!
//! - `GET /cars/{car}/app-logs` (`?level=&tag=&run=&q=`, CSV too): the lines, newest first, a page at a time, each with
//!   `run_start` (the app started here) and `gap_ms` (a silence of more than 10 minutes just before it); `newer` has the
//!   same of what a filter hides before the first one. CSV is every line, audited as the file below.
//! - `GET /cars/{car}/app-logs/summary`: how many lines there are, the starts of the app, the tags.
//! - `GET /cars/{car}/app-logs/file` (the same filters): the lines as a file, one JSON object a line, oldest first.
//!   Audited (`app-log-downloaded`).
//! - `DELETE /cars/{car}/app-logs`: all of the car's lines. Audited (`app-log-deleted`).
//!
//! Open pages hear of new lines, and of a delete, by the live event `app_log` ([`cars`]).
//!
//! What the lines and a search say never goes into the server's own log or the audit log.

use super::logs::{attachment, streamed};
use crate::ctx::{Admin, target};
use crate::events::Event;
use crate::{ApiError, ApiResult, AppState, CarParam, Params, ids};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use engine::Engine;
use ingest::AppLogs;
use ingest::app_logs::{Cars, Cursor, Filter, KEEP_DAYS, Level, MAX_BYTES, Page, Shown};
use model::CarId;
use serde_json::{Value, json};
use std::sync::Arc;

/// Values `level=` and `tag=` may name.
const NAMED_MAX: usize = 200;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cars/{car}/app-logs", get(lines).delete(remove))
        .route("/api/v1/cars/{car}/app-logs/summary", get(summary))
        .route("/api/v1/cars/{car}/app-logs/file", get(download))
}

fn filter_of(p: &Params) -> ApiResult<Filter> {
    let levels = p.list("level", Some(&Level::WORDS), NAMED_MAX)?.unwrap_or_default();
    let run = match p.get("run") {
        Some(r) if r.len() == 16 && r.bytes().all(|b| b.is_ascii_hexdigit()) => Some(r.to_string()),
        Some(_) => return Err(ApiError::bad_input("run", "16 hex digits.")),
        None => None,
    };
    Ok(Filter {
        levels: levels.iter().filter_map(|l| Level::parse(l)).collect(),
        tags: p.list("tag", None, NAMED_MAX)?.unwrap_or_default(),
        run,
        text: p.text("q", 200)?.map(str::to_string),
    })
}

/// The car's CAN keys: its lines are kept by them.
pub(super) async fn keys_of(app: &AppState, car: CarId) -> ApiResult<Vec<String>> {
    let e = app.service::<Engine>()?;
    app.blocking_reads(move |_| {
        let c = e.db().car(car).map_err(ApiError::server)?.ok_or_else(ApiError::no_such_car)?;
        Ok(c.vehicle_keys.clone())
    })
    .await
}

/// A line as a CSV row: the same columns whichever it has, `data` as JSON text in one.
fn row(s: &Shown) -> Value {
    let l = &s.line;
    let data = l.data.as_ref().and_then(|d| serde_json::to_string(d).ok());
    json!({
        "run": l.run, "seq": l.seq, "t": l.t, "received": l.received, "level": l.level, "tag": l.tag, "msg": l.msg,
        "build": l.build, "data": data, "run_start": s.run_start, "gap_ms": s.gap_ms,
    })
}

/// Notes a download in the audit log, with none of the filter's words.
async fn audit_download(app: &AppState, v: &crate::ctx::Viewer, car: CarId, p: &Params) -> ApiResult<()> {
    let some = ["level", "tag", "run", "q"].iter().any(|n| p.has(n));
    let which = if some { " (the lines a filter kept)" } else { "" };
    let name = app.car_name_now(car).await;
    let words = format!("Downloaded the SMO app log of {name}{which}.");
    v.audit(app, "app-log-downloaded", Some(&target("car", Some(car), "")), &words).await
}

async fn lines(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    p: Params,
) -> ApiResult<Response> {
    let f = filter_of(&p)?;
    let limit = p.paging()?.limit;
    let after: Option<Cursor> = app.cursor(&p)?;
    let csv = p.wants_csv()?;
    let logs = app.service::<AppLogs>()?;
    let keys = keys_of(&app, car).await?;
    if csv {
        // (every matching line, whatever the page, read as it is sent)
        let turn = app.heavy.download_turn(v.id()).await?;
        audit_download(&app, &v, car, &p).await?;
        // (`t` and `received` are times too, whatever their names)
        return Ok(crate::csv::stream_from("app-log", p.zones(), &["received", "t"], move |send| {
            let _turn = turn;
            logs.walk(&keys, &f, None, usize::MAX, |s| send(row(&s))).map(drop)
        }));
    }
    let Page { items, next, newer } =
        app.blocking_reads(move |_| Ok(logs.page(&keys, &f, after.as_ref(), limit)?)).await?;
    let next = next.map(|n| app.next_cursor(&p, &n)).transpose()?;
    Ok(Json(json!({ "items": items, "next": next, "newer": newer })).into_response())
}

async fn summary(State(app): State<AppState>, Admin(_): Admin, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    let logs = app.service::<AppLogs>()?;
    let keys = keys_of(&app, car).await?;
    let s = app.blocking_reads(move |app| Ok(logs.summary(&keys, app.now())?)).await?;
    let mut out = serde_json::to_value(s)?;
    out["keep_days"] = KEEP_DAYS.into();
    out["max_bytes"] = MAX_BYTES.into();
    Ok(Json(out))
}

async fn download(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    p: Params,
) -> ApiResult<Response> {
    let f = filter_of(&p)?;
    let logs = app.service::<AppLogs>()?;
    let keys = keys_of(&app, car).await?;
    // the turn first: a download refused for being one too many (429, 503) is not in the audit log
    let turn = app.heavy.download_turn(v.id()).await?;
    audit_download(&app, &v, car, &p).await?;
    let day = chrono::DateTime::from_timestamp_millis(app.now() as i64)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let res = streamed(move |sink| {
        let _turn = turn;
        let mut gone = false;
        let r = logs.each(&keys, &f, |l| {
            let Ok(mut line) = serde_json::to_vec(l) else { return true };
            line.push(b'\n');
            gone = !sink(&line);
            !gone
        });
        // a log that could not be read to its end says so at its end, never passes for a whole one
        if let Err(e) = r
            && !gone
        {
            tracing::warn!("an SMO app log's download stopped: {e}");
            let _ = sink(b"{\"stopped\":\"the log could not be read further\"}\n");
        }
    });
    Ok(attachment(res, "application/x-ndjson", &format!("smo-app-log-{}-{day}.ndjson", ids::car(car))))
}

/// A refusal of the data folder's write gate (a copy of the data is being taken, or it moved away) as this API's.
pub(super) fn refused(e: ingest::ApiError) -> ApiError {
    let out = ApiError::new(e.status.as_u16(), e.code, e.message);
    match e.retry_after {
        Some(s) => out.header(http::header::RETRY_AFTER, &s.to_string()),
        None => out,
    }
}

async fn remove(State(app): State<AppState>, Admin(v): Admin, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    let logs = app.service::<AppLogs>()?;
    let keys = keys_of(&app, car).await?;
    let pass = ingest::api::enter_gate(&logs.gate, ingest::api::GATE_WAIT).await.map_err(refused)?;
    // (the entry with the change: a browser that goes away does not stop it in between)
    let deleted = app
        .blocking_writes(move |app| {
            let _pass = pass;
            let n = logs.remove(&keys)?;
            if n == 0 {
                v.mark_audited();
            } else {
                let lines = if n == 1 { "1 line".to_string() } else { format!("{n} lines") };
                let words = format!("Deleted the SMO app log of {} ({lines}).", app.car_name(car));
                v.record(app, "app-log-deleted", Some(&target("car", Some(car), "")), &words)?;
            }
            Ok(n)
        })
        .await?;
    Ok(Json(json!({ "deleted": deleted })))
}

/// The cars of this server as the upload port's app log route knows them, and that of the app's connection readings
/// ([`super::link`]): `event` tells their pages. It holds the web side's state weakly, as the
/// live streams' sink does ([`super::live_link::sink`]): the uploads outlive the start it is of.
pub(super) struct Here {
    pub(super) app: crate::WeakAppState,
    pub(super) event: &'static str,
    pub(super) admins_only: bool,
}

impl Here {
    /// The car the CAN key belongs to, when it exists here.
    fn car_of(&self, key: &str) -> Option<(AppState, CarId)> {
        let app = self.app.upgrade()?;
        let e = app.service::<Engine>().ok()?;
        let car = match e.db().car_for_key(key) {
            Ok(c) => c?,
            Err(err) => {
                tracing::warn!("an SMO app log's car could not be looked up: {err}");
                return None;
            }
        };
        app.car_exists(car).then_some((app, car))
    }
}

impl Cars for Here {
    fn has_car(&self, key: &str) -> bool {
        self.car_of(key).is_some()
    }

    fn changed(&self, key: &str) {
        let Some((app, car)) = self.car_of(key) else { return };
        let data = Arc::new(json!({ "car": ids::car(car) }));
        let (name, admins_only) = (self.event, self.admins_only);
        app.events.publish(Event::Live { name, car: Some(car), admins_only, every_car: false, data });
    }
}

/// What the app logs ask of the server's cars ([`AppLogs::set_cars`]): whether a CAN key has one, and whose pages to
/// tell of new lines.
pub fn cars(app: &AppState) -> Arc<dyn Cars> {
    Arc::new(Here { app: app.downgrade(), event: "app_log", admins_only: true })
}
