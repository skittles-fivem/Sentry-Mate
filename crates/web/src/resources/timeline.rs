//! Timeline and states: `/cars/{car}/timeline`, `/cars/{car}/states`, `/cars/{car}/activity`.
//!
//! Over the engine's [`engine::query::timeline`]: drives, charges, parked stretches, gaps and updates newest first;
//! the car's state spans with the period's shares; the strip's segments clipped to the period (short ones folded, so a
//! long period stays a bounded answer; every one of them as it is with `full=1` and as CSV).

use super::now::{answer, list_answer, period, text};
use crate::{ApiResult, AppState, CarParam, Params};
use axum::Router;
use axum::extract::State;
use axum::response::Response;
use axum::routing::get;
use engine::query as q;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cars/{car}/timeline", get(timeline))
        .route("/api/v1/cars/{car}/states", get(states))
        .route("/api/v1/cars/{car}/activity", get(activity))
}

async fn timeline(State(app): State<AppState>, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    super::travel::load_towns(&app).await;
    let query = q::timeline::TimelineQuery {
        period: period(&p)?,
        kinds: text(&p, "kinds")?,
        place: text(&p, "place")?,
        q: text(&p, "q")?,
    };
    list_answer(&app, &p, "timeline", move |e, pg| q::timeline::timeline(e, car, &query, pg)).await
}

async fn states(State(app): State<AppState>, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    let per = period(&p)?;
    super::travel::load_towns(&app).await;
    list_answer(&app, &p, "states", move |e, pg| q::timeline::states(e, car, &per, pg)).await
}

async fn activity(State(app): State<AppState>, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    let per = period(&p)?;
    // (folding gives a short drive's time to the state beside it: right for a strip of pixels, wrong in a file)
    let full = p.bool("full")?.unwrap_or(false) || p.wants_csv()?;
    super::travel::load_towns(&app).await;
    answer(&app, &p, "activity", move |e| {
        if full {
            q::timeline::activity(e, car, &per)
        } else {
            q::timeline::activity_strip(e, car, &per, q::timeline::STRIP_SEGMENTS)
        }
    })
    .await
}
