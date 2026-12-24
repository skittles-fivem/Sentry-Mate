//! How good the connection of a car's SMO app is, and why it is quiet when it is (docs/smo-link.md): from the readings
//! the app sends to the upload port ([`ingest::link`], which keeps them; [`ingest::link_view`] works them out). For
//! everyone who sees the car: a reading has a signal, times and counts, nothing private.
//!
//! - `GET /cars/{car}/link`: the newest reading, the state now and since when, the last day's signal, the last spells
//!   offline. The car's live stream counts too: while its frames come the app is connected, also when its readings
//!   stopped.
//!
//! Open pages hear of new readings by the live event `link` ([`cars`]). One that shows the state counts on from
//! `heard_ms` by itself: that the readings stopped is no event.

use super::app_logs::{Here, keys_of};
use crate::{ApiResult, AppState, CarParam};
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use engine::Engine;
use ingest::Links;
use ingest::app_logs::Cars;
use ingest::link::Reading;
use serde_json::{Value, json};
use std::sync::Arc;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/cars/{car}/link", get(link))
}

/// A reading with every field, null where the app said nothing.
fn reading(r: &Reading) -> Value {
    json!({
        "run": format!("{:016x}", r.run), "seq": r.seq, "t": r.t, "received_ms": r.received_ms, "event": r.event,
        "up_s": r.up_s, "net": r.net, "rssi_dbm": r.rssi_dbm, "level": r.level, "internet": r.internet,
        "rtt_ms": r.rtt_ms, "can_age_ms": r.can_age_ms, "logs_waiting": r.logs_waiting,
        "last_upload_ms": r.last_upload_ms, "upload_error": r.upload_error, "temp_c": r.temp_c,
    })
}

async fn link(State(app): State<AppState>, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    let links = app.service::<Links>()?;
    let keys = keys_of(&app, car).await?;
    let live = app.service::<Engine>().ok().and_then(|e| e.live_can_arrival(car)).map(|(at, _)| at);
    let v = app
        .blocking_reads(move |app| {
            let now = app.now();
            Ok(links.view(&keys, now)?.with_live(live, now))
        })
        .await?;
    Ok(Json(json!({
        "last": v.last.as_ref().map(reading), "heard_ms": v.heard_ms, "live_ms": live,
        "state": v.state, "state_since_ms": v.state_since_ms, "reasons": v.reasons, "rebooted": v.rebooted,
        "recent": v.recent, "outages": v.outages,
    })))
}

/// What the readings ask of the server's cars ([`Links::set_cars`]): whether a CAN key has one, and whose pages to
/// tell of new readings.
pub fn cars(app: &AppState) -> Arc<dyn Cars> {
    Arc::new(Here { app: app.downgrade(), event: "link", admins_only: false })
}
