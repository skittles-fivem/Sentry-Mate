//! Battery: `/cars/{car}/battery`, `/cars/{car}/battery/capacity`, `/cars/{car}/battery-level`,
//! `/cars/{car}/projected-range`, over the engine's [`engine::query::battery`].
//!
//! Reads for every account over the cars it sees (the guard has checked the `{car}` of the path: a hidden car answers
//! as an unknown one). The capacity list pages by its own cursor; a CSV of it carries every reading. Each reads the pack's
//! readings of the days the server works out ahead; for a day not worked out yet it waits for that a while, then may
//! decode stored logs itself, and then runs in its turn ([`super::now::pack_answer`]).

use super::now::{pack_answer, pack_list_answer, period, run, text};
use crate::{ApiError, ApiResult, AppState, CarParam, JsonBody, Params, Viewer, ids};
use axum::Router;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{get, put};
use engine::query::battery as b;
use serde_json::Value;
use std::collections::HashMap;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cars/{car}/battery", get(battery))
        .route("/api/v1/cars/{car}/battery/capacity", get(capacity))
        .route("/api/v1/cars/{car}/battery/health-tests/{test}", put(put_health_test))
        .route("/api/v1/cars/{car}/battery-level", get(level))
        .route("/api/v1/cars/{car}/projected-range", get(projected_range))
}

async fn battery(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    pack_answer(&app, &v, &p, "battery", car, move |e| b::battery(e, car)).await
}

async fn capacity(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    let per = period(&p)?;
    let group = p.one_of("group", &["day", "charge", "month"])?;
    let x = p.one_of("x", &["time", "odometer"])?;
    let z = crate::prefs::account_zone(&app, v.id());
    pack_list_answer(&app, &v, &p, "battery-capacity", car, move |e, pg| {
        b::capacity(&e.for_viewer(z.as_deref()), car, &per, group, x, pg)
    })
    .await
}

async fn level(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    let query = b::LevelQuery {
        period: period(&p)?,
        bucket: p.one_of("bucket", &["hour", "day"])?.map(str::to_string),
        moving: p.bool("moving")?,
        window: p.one_of("window", &["7d", "30d"])?.map(str::to_string),
    };
    let now_ms = app.now();
    let z = crate::prefs::account_zone(&app, v.id());
    pack_answer(&app, &v, &p, "battery-level", car, move |e| {
        b::battery_level(&e.for_viewer(z.as_deref()), car, &query, now_ms)
    })
    .await
}

async fn projected_range(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    p: Params,
) -> ApiResult<Response> {
    let query = b::RangeQuery {
        period: period(&p)?,
        bucket: text(&p, "bucket")?,
        max_points: p.uint("max_points", 2, 20_000)?,
    };
    let now_ms = app.now();
    let z = crate::prefs::account_zone(&app, v.id());
    pack_answer(&app, &v, &p, "projected-range", car, move |e| {
        b::projected_range(&e.for_viewer(z.as_deref()), car, &query, now_ms)
    })
    .await
}

/// `PUT /cars/{car}/battery/health-tests/{test}` (admin): `{ service_health_pct }`, the percentage the owner reads in
/// the Service mode after the test (a number from 0 to 100, or null to take it off); answers the test as
/// `/battery`'s `health_tests` lists it. Kept apart from the tests, so a rebuild keeps it.
async fn put_health_test(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    Path(path): Path<HashMap<String, String>>,
    body: JsonBody,
) -> ApiResult<axum::Json<Value>> {
    let id =
        path.get("test").and_then(|s| ids::parse_big(s)).ok_or_else(|| ApiError::not_found("no_such_health_test"))?;
    body.only(&["service_health_pct"])?;
    if !body.has("service_health_pct") {
        return Err(ApiError::bad_input("service_health_pct", "Required: a percentage, or null."));
    }
    let pct = body.f64("service_health_pct")?;
    let out = run(&app, move |e| engine::query::health_test::set_service(e, car, id, pct)).await?;
    let target = crate::ctx::target("car", Some(car), "");
    let name = app.car_name_now(car).await;
    let summary = match pct {
        Some(p) => format!("Entered the battery health the Service mode showed for a test of {name}: {p} %."),
        None => format!("Removed the battery health entered for a test of {name}."),
    };
    v.audit(&app, "car-settings-changed", Some(&target), &summary).await?;
    Ok(axum::Json(out))
}
