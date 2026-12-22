//! `/cars/{car}/update-offers`: the updates a car was offered and what came of them, over the engine's
//! [`engine::query::offers`]. For every account over the cars it sees, as the software page's other lists.

use super::now::answer;
use crate::{ApiResult, AppState, CarParam, Params};
use axum::Router;
use axum::extract::State;
use axum::response::Response;
use axum::routing::get;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/cars/{car}/update-offers", get(offers))
}

async fn offers(State(app): State<AppState>, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    answer(&app, &p, "update-offers", move |e| engine::query::offers::offers(e, car)).await
}
