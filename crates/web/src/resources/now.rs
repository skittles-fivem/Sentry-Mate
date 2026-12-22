//! Live values and time series: `/cars/{car}/now`, `/cars/{car}/thermal`, `/cars/{car}/awake-reasons`, `/cars/{car}/series`,
//! `/cars/{car}/signals/latest`, `/cars/{car}/signals`.
//!
//! Each handler turns the query into the engine's query types and runs the engine's query ([`engine::query`]) off the
//! async threads; the guard has checked the car (a hidden car answers as an unknown one). The signals decode stored
//! logs while they answer: they run a few at a time, per account and for the server ([`crate::heavy`]). The live `now` deltas come on
//! `/api/v1/events` from the engine's broadcast (the program forwards it to [`crate::Events`]). The helpers here are
//! shared with the timeline and parked modules.

use crate::query::MAX_MS;
use crate::{ApiError, ApiResult, AppState, CarParam, Params, Viewer};
use axum::Router;
use axum::extract::State;
use axum::response::Response;
use axum::routing::get;
use engine::Engine;
use engine::query::{self as q, QueryError};
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A CSV of a list carries every matching row: pages of 500 at most this many times.
pub(crate) const CSV_MAX_PAGES: usize = 200;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cars/{car}/now", get(now))
        .route("/api/v1/cars/{car}/thermal", get(thermal))
        .route("/api/v1/cars/{car}/awake-reasons", get(awake_reasons))
        .route("/api/v1/cars/{car}/series", get(series))
        .route("/api/v1/cars/{car}/signals/latest", get(signals_latest))
        .route("/api/v1/cars/{car}/signals", get(signals))
}

/// The contract's error answer of a query's failure.
pub(crate) fn failed(e: QueryError) -> ApiError {
    // a log-decoding query stopped because the history is stopping: its client may still be waiting, and is told to
    // come back (`503 stopping` with `Retry-After`), not that its request was dropped
    if q::decoding::cancelled_by_stop() {
        return ApiError::stopping();
    }
    // a log-decoding query whose request is gone: nobody reads the answer, and it is no server trouble to log
    if q::decoding::cancelled() {
        return ApiError::new(408, "timeout", "The request was dropped.");
    }
    match e {
        QueryError::NoSuchCar => ApiError::no_such_car(),
        QueryError::NotFound(code) => ApiError::not_found(code),
        QueryError::Db(_) | QueryError::Engine(_) => ApiError::server(format!("reading the history: {e}")),
        QueryError::BadInput { .. } | QueryError::Invalid { .. } => {
            let mut fields = serde_json::Map::new();
            for (k, v) in e.fields().into_iter().flatten() {
                fields.insert(k.clone(), Value::String(v.clone()));
            }
            let message = if e.status() == 400 { "Check the values named." } else { "A value breaks a rule." };
            ApiError::new(e.status(), e.code(), message).with_fields(fields)
        }
    }
}

/// Runs an engine query on a blocking thread, as JSON.
pub(crate) async fn run<T: Serialize + Send + 'static>(
    app: &AppState,
    f: impl FnOnce(&Engine) -> q::QResult<T> + Send + 'static,
) -> ApiResult<Value> {
    run_as(app, None, f).await
}

/// [`run`]; with a viewer, a query that decodes stored logs: in its turn ([`crate::heavy`]), stopped once its request
/// is gone.
async fn run_as<T: Serialize + Send + 'static>(
    app: &AppState,
    heavy: Option<&Viewer>,
    f: impl FnOnce(&Engine) -> q::QResult<T> + Send + 'static,
) -> ApiResult<Value> {
    let e = app.service::<Engine>()?;
    let work = move || {
        let t = f(&e).map_err(failed)?;
        serde_json::to_value(t).map_err(ApiError::server)
    };
    match heavy {
        Some(v) => {
            let turn = app.heavy.turn(v.id()).await?;
            crate::heavy::blocking(app.history_writer()?, turn, work).await
        }
        None => app.blocking(move |_| work()).await,
    }
}

/// An answer that is one object, one whole list or columns: JSON, or CSV of its rows or columns when asked (one
/// object is `400` on `format`).
pub(crate) async fn answer<T: Serialize + Send + 'static>(
    app: &AppState,
    p: &Params,
    name: &str,
    f: impl FnOnce(&Engine) -> q::QResult<T> + Send + 'static,
) -> ApiResult<Response> {
    answer_as(app, None, p, name, f).await
}

/// A battery answer's query (the pack's readings: `/battery`, `/battery/capacity`, `/battery-level`,
/// `/projected-range`, `/efficiency`) run so that it decodes no log ([`q::pack_logs::light`]); `needed` is set when
/// it would have (its answer is then not one to give).
fn light<T>(
    f: Arc<impl Fn(&Engine, &q::Paging) -> q::QResult<T> + Send + Sync + 'static>,
    needed: Arc<AtomicBool>,
) -> impl Fn(&Engine, &q::Paging) -> q::QResult<T> + Send + 'static {
    move |e, pg| {
        let (r, need) = q::pack_logs::light(|| f(e, pg));
        if need {
            needed.store(true, Ordering::Relaxed);
            // (not given: no server trouble to log)
            return Err(QueryError::NotFound("pack_not_done"));
        }
        r
    }
}

/// Works out the car's days' pack readings in the background, waiting for that up to [`crate::heavy::WAIT`].
async fn pack_fill(app: &AppState, car: model::CarId) -> ApiResult<()> {
    let e = app.service::<Engine>()?;
    app.blocking(move |_| {
        q::pack_logs::start(&e, car);
        q::pack_logs::wait(&e, car, crate::heavy::WAIT);
        Ok(())
    })
    .await
}

/// [`answer`] of a battery answer: with the days it needs worked out ahead ([`q::pack_logs`]), it decodes no log
/// and waits for no turn; else they are worked out (waited for a while) and it is tried once more; past that it
/// decodes what it needs itself, in its turn ([`crate::heavy`]).
pub(crate) async fn pack_answer<T: Serialize + Send + 'static>(
    app: &AppState,
    v: &Viewer,
    p: &Params,
    name: &str,
    car: model::CarId,
    f: impl Fn(&Engine) -> q::QResult<T> + Send + Sync + 'static,
) -> ApiResult<Response> {
    let f = Arc::new(move |e: &Engine, _: &q::Paging| f(e));
    let none = q::Paging::default();
    for tries in 0..2 {
        let needed = Arc::new(AtomicBool::new(false));
        let g = light(f.clone(), needed.clone());
        let pg = none.clone();
        let r = answer_as(app, None, p, name, move |e| g(e, &pg)).await;
        if !needed.load(Ordering::Relaxed) {
            return r;
        }
        if tries == 0 {
            pack_fill(app, car).await?;
        }
    }
    answer_as(app, Some(v), p, name, move |e| f(e, &none)).await
}

/// [`list_answer`] of a battery answer, as [`pack_answer`].
pub(crate) async fn pack_list_answer<T: Serialize + Send + 'static>(
    app: &AppState,
    v: &Viewer,
    p: &Params,
    name: &str,
    car: model::CarId,
    f: impl Fn(&Engine, &q::Paging) -> q::QResult<T> + Send + Sync + 'static,
) -> ApiResult<Response> {
    let f = Arc::new(move |e: &Engine, pg: &q::Paging| f(e, pg));
    for tries in 0..2 {
        let needed = Arc::new(AtomicBool::new(false));
        let g = light(f.clone(), needed.clone());
        let r = list_answer_as(app, None, p, name, q::MAX_LIMIT, move |e, pg| g(e, pg)).await;
        if !needed.load(Ordering::Relaxed) {
            return r;
        }
        if tries == 0 {
            pack_fill(app, car).await?;
        }
    }
    list_answer_as(app, Some(v), p, name, q::MAX_LIMIT, move |e, pg| f(e, pg)).await
}

/// [`answer`] of a query that decodes stored logs ([`crate::heavy`]).
pub(crate) async fn heavy_answer<T: Serialize + Send + 'static>(
    app: &AppState,
    v: &Viewer,
    p: &Params,
    name: &str,
    f: impl FnOnce(&Engine) -> q::QResult<T> + Send + 'static,
) -> ApiResult<Response> {
    answer_as(app, Some(v), p, name, f).await
}

/// [`run`] of a query that decodes no log (so it waits for no turn: [`crate::heavy`]) but may go over a long period or
/// every car, stopped once its request is gone, at its next day, drive or car ([`crate::heavy::cancellable`]). One
/// stopped by the history stopping answers `503 stopping`.
pub(crate) async fn run_stoppable<T: Serialize + Send + 'static>(
    app: &AppState,
    f: impl FnOnce(&Engine) -> q::QResult<T> + Send + 'static,
) -> ApiResult<Value> {
    let e = app.service::<Engine>()?;
    // (a writer of the history and a place among the web side's writes, as [`run`] holds them)
    let write = app.web_write()?;
    crate::heavy::cancellable(app.history_writer()?, move || {
        let _write = write;
        let t = f(&e).map_err(failed)?;
        serde_json::to_value(t).map_err(ApiError::server)
    })
    .await
}

async fn answer_as<T: Serialize + Send + 'static>(
    app: &AppState,
    heavy: Option<&Viewer>,
    p: &Params,
    name: &str,
    f: impl FnOnce(&Engine) -> q::QResult<T> + Send + 'static,
) -> ApiResult<Response> {
    p.wants_csv()?;
    let value = run_as(app, heavy, f).await?;
    crate::csv::answer(p, name, value)
}

/// A paged list: one page as JSON, or every matching row as CSV. The CSV goes through the list once, page after
/// page from each page's cursor (the engine reads each page from its cursor on, not the period again), and is
/// refused (`422` on `to_ms`) when it would pass [`CSV_MAX_PAGES`] pages of 500 rows, never cut short silently.
pub(crate) async fn list_answer<T: Serialize + Send + 'static>(
    app: &AppState,
    p: &Params,
    name: &str,
    f: impl Fn(&Engine, &q::Paging) -> q::QResult<T> + Send + 'static,
) -> ApiResult<Response> {
    list_answer_as(app, None, p, name, q::MAX_LIMIT, f).await
}

/// [`list_answer`] of a query that decodes stored logs ([`crate::heavy`]), with pages of up to `most` rows: each page
/// decodes again.
pub(crate) async fn heavy_list_answer<T: Serialize + Send + 'static>(
    app: &AppState,
    v: &Viewer,
    p: &Params,
    name: &str,
    most: usize,
    f: impl Fn(&Engine, &q::Paging) -> q::QResult<T> + Send + 'static,
) -> ApiResult<Response> {
    list_answer_as(app, Some(v), p, name, most, f).await
}

/// `most`: the rows a page may have, and the size of the pages a CSV is read in.
async fn list_answer_as<T: Serialize + Send + 'static>(
    app: &AppState,
    heavy: Option<&Viewer>,
    p: &Params,
    name: &str,
    most: usize,
    f: impl Fn(&Engine, &q::Paging) -> q::QResult<T> + Send + 'static,
) -> ApiResult<Response> {
    if !p.wants_csv()? {
        let w = p.paging_up_to(most)?;
        let pg = q::Paging { limit: Some(w.limit), after: w.after };
        let value = run_as(app, heavy, move |e| f(e, &pg)).await?;
        return crate::csv::answer(p, name, value);
    }
    let e = app.service::<Engine>()?;
    let all_pages = move || {
        let mut all: Vec<Value> = Vec::new();
        let mut pg = q::Paging { limit: Some(most), after: None };
        // (as many rows at most, whatever the size of the pages)
        for _ in 0..CSV_MAX_PAGES * q::MAX_LIMIT / most {
            let mut v = serde_json::to_value(f(&e, &pg).map_err(failed)?).map_err(ApiError::server)?;
            if let Some(Value::Array(rows)) = v.get_mut("items") {
                all.append(rows);
            }
            match v.get("next").and_then(Value::as_str) {
                Some(n) => pg.after = Some(n.to_string()),
                None => return Ok(all),
            }
        }
        Err(ApiError::invalid(
            "to_ms",
            &format!("The CSV would hold more than {} rows: choose a shorter period.", CSV_MAX_PAGES * q::MAX_LIMIT),
        ))
    };
    let items = match heavy {
        Some(v) => {
            let turn = app.heavy.turn(v.id()).await?;
            crate::heavy::blocking(app.history_writer()?, turn, all_pages).await?
        }
        None => app.blocking(move |_| all_pages()).await?,
    };
    Ok(crate::csv::response(name, crate::csv::rows(&items, p.zones())))
}

/// `from_ms` and `to_ms`, each optional (the engine picks the resource's default window).
pub(crate) fn period(p: &Params) -> ApiResult<q::Period> {
    let from = p.uint("from_ms", 0, MAX_MS)?;
    let to = p.uint("to_ms", 0, MAX_MS)?;
    if let (Some(a), Some(b)) = (from, to)
        && a >= b
    {
        return Err(ApiError::bad_input("to_ms", "Must be after from_ms."));
    }
    Ok(q::Period::new(from, to))
}

pub(crate) fn paging(p: &Params) -> ApiResult<q::Paging> {
    let w = p.paging()?;
    Ok(q::Paging { limit: Some(w.limit), after: w.after })
}

pub(crate) fn text(p: &Params, name: &str) -> ApiResult<Option<String>> {
    Ok(p.text(name, 200)?.map(str::to_string))
}

fn list(p: &Params, name: &str, max: usize) -> ApiResult<Vec<String>> {
    Ok(p.list(name, None, max)?.unwrap_or_default())
}

async fn now(State(app): State<AppState>, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    p.wants_csv()?;
    // (the town list, for a charge or stop with no address of its own: after a restart too)
    super::travel::load_towns(&app).await;
    let e = app.service::<Engine>()?;
    // (the live Now only reads: it holds no writer of the history, never waits for one, and answers while the history
    // stops, [`AppState::blocking_reads`])
    let value = app
        .blocking_reads(move |app| {
            // (the stored Now, with the car's live stream over it while its Overview shows it)
            let view = q::now::shown_view_live(&e, car).map_err(failed)?;
            // what the Wall Connector charging the car shows now (`null` when none does): its live amps, volts and
            // phases, and the session's energy from the wall, labelled as its own
            let wall_connector = super::wall_connector::live_of_car(app, &e, car, &view);
            serde_json::to_value(WithWall { view, wall_connector }).map_err(ApiError::server)
        })
        .await?;
    crate::csv::answer(&p, "now", value)
}

/// The thermal system's newest readings ([`q::thermal`]); as [`now`], it only reads and never waits for a writer. With
/// `watch=1` the page shows them: its session's event streams get the changes for a while ([`crate::thermal_feed`]), and
/// `seq` is the number of the state they go on from.
async fn thermal(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    let (seq, view) = if p.one_of("watch", &["1"])?.is_some() {
        let (seq, view) = crate::thermal_feed::watch(&app, v.session_id(), car).await?;
        (Some(seq), view)
    } else {
        let e = app.service::<Engine>()?;
        (None, app.blocking_reads(move |_| q::thermal::thermal_view(&e, car).map_err(failed)).await?)
    };
    let value = serde_json::to_value(WithSeq { view, seq }).map_err(ApiError::server)?;
    crate::csv::answer(&p, "thermal", value)
}

/// `/thermal` with the number of its state (null for a read that does not watch).
#[derive(Serialize)]
struct WithSeq {
    #[serde(flatten)]
    view: q::thermal::ThermalView,
    seq: Option<u64>,
}

/// `/now` with the Wall Connector's live part.
#[derive(Serialize)]
struct WithWall<T> {
    #[serde(flatten)]
    view: T,
    wall_connector: Value,
}

async fn awake_reasons(State(app): State<AppState>, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    let per = period(&p)?;
    list_answer(&app, &p, "awake-reasons", move |e, pg| q::awake::awake_reasons(e, car, &per, pg)).await
}

async fn series(State(app): State<AppState>, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    let per = period(&p)?;
    // (`drive=`: the drive's own span, so its page asks for the drive and its series at once)
    let drive = match p.get("drive") {
        Some(_) if p.has("from_ms") || p.has("to_ms") => {
            return Err(ApiError::bad_input("drive", "Not together with from_ms or to_ms."));
        }
        Some(s) => Some(crate::ids::parse_big(s).ok_or_else(|| ApiError::not_found("no_such_drive"))?),
        None => None,
    };
    let mut query = q::series::SeriesQuery {
        fields: list(&p, "fields", 50)?,
        from_ms: per.from_ms,
        to_ms: per.to_ms,
        max_points: p.uint("max_points", 2, 20_000)?,
        agg: list(&p, "agg", 6)?,
        source: text(&p, "source")?,
    };
    let now_ms = app.now();
    // (no turn to wait for: most are answered from the days kept, at once, and the days a long period still has to
    // make go through the engine's own few places)
    p.wants_csv()?;
    let value = run_stoppable(&app, move |e| {
        if let Some(id) = drive {
            let (from, to) = q::drives::span(e, car, id, now_ms)?;
            (query.from_ms, query.to_ms) = (Some(from), Some(to));
        }
        q::series::series(e, car, &query, now_ms)
    })
    .await?;
    crate::csv::answer(&p, "series", value)
}

async fn signals_latest(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    p: Params,
) -> ApiResult<Response> {
    let search = text(&p, "search")?;
    heavy_list_answer(&app, &v, &p, "signals", q::signals::MAX_ROWS, move |e, pg| {
        q::signals::latest(e, car, search.as_deref(), pg)
    })
    .await
}

async fn signals(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    let per = period(&p)?;
    let query = q::signals::SignalsQuery {
        series: list(&p, "series", 20)?,
        from_ms: per.from_ms,
        to_ms: per.to_ms,
        max_points: p.uint("max_points", 2, 20_000)?,
    };
    let now_ms = app.now();
    heavy_answer(&app, &v, &p, "signals", move |e| q::signals::signals(e, car, &query, now_ms)).await
}
