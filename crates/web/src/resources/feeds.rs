//! What came in on a connection, lately, for admins: `GET /api/v1/integrations/connections/{connection}/feed`
//! (docs/ui-api.md, "Integrations: Overview"). The live "incoming" view of a connection of the overview: each TeslaFi
//! poll, each request to Tesla, each local TeslaMate MQTT message, each message published to the MQTT broker, each
//! offline map tile served and each address lookup, newest first, from the ring the inputs keep ([`model::feed`]: the
//! newest 2,000 per connection, in memory only).
//!
//! `?limit=` (1 to 500, default 100), `before=` (a `seq`: older items, the `next` of the page before), `since=` (a
//! `seq`: only newer ones, what came after the newest a page has), `q=` (text in the kind, code, message or a
//! value), `kind=`, `errors=true` (failed items only). A page follows the `feed` live event (`{ seqs: { connection:
//! seq } }`) and asks `since` its newest when its connection's `seq` moved.
//!
//! Nothing secret is kept (no token, password or address with its query). An item about a car the admin may not see is
//! left out altogether (in the items, `matching` and the cursors; the totals count the whole ring). Values that say
//! where a car is (a TeslaFi poll's or a Tesla reading's latitude and longitude, TeslaMate's location topics) on an
//! item that names no car are left out of it (`location_hidden: true`), and such an item is shown only to an admin
//! who sees every car. An account removed takes its ring with it (`404 no_feed`).
//!
//! The CAN Bridge rows (`smo:<car>`) have their own list, the car's logs (`/cars/{car}/logs`); the TeslaMate
//! database and the release check keep no ring (`404 no_feed`).

use crate::ctx::Admin;
use crate::{ApiError, ApiResult, AppState, Params, ids};
use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

/// Items a page gives when no `limit` is sent.
const DEFAULT_LIMIT: u64 = 100;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/integrations/connections/{connection}/feed", get(feed))
}

/// The overview's kind of a connection id that keeps a ring, `None` for one that keeps none. A new input that
/// pushes into [`model::feed`] adds its id here (and its columns to the UI's `COLUMNS`, pages/conn-detail.js).
pub fn kind_of(id: &str) -> Option<&'static str> {
    let account = |p: &str| id.strip_prefix(p).is_some_and(|a| !a.is_empty() && a.len() <= 64);
    match id {
        "teslamate_mqtt" => Some("teslamate_mqtt"),
        "mqtt" => Some("mqtt"),
        "tiles" => Some("tiles"),
        "geocoding" => Some("geocoding"),
        _ if account("tesla:") => Some("tesla"),
        _ if account("teslafi:") => Some("teslafi"),
        _ => None,
    }
}

async fn feed(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    p: Params,
) -> ApiResult<Json<Value>> {
    let Some(kind) = kind_of(&id) else {
        return Err(ApiError::new(
            404,
            "no_feed",
            "This connection keeps no list of what came in (a CAN Bridge's logs are in the car's logs).",
        ));
    };
    let q = model::feed::Query {
        limit: p.uint("limit", 1, model::feed::PAGE_MAX as u64)?.unwrap_or(DEFAULT_LIMIT) as usize,
        before: p.uint("before", 1, u64::MAX / 2)?,
        since: p.uint("since", 0, u64::MAX / 2)?,
        q: p.text("q", 100)?.map(str::to_string),
        kind: p.text("kind", 40)?.map(str::to_string),
        ok: p.bool("errors")?.and_then(|e| e.then_some(false)),
    };
    if !exists(&app, &id) {
        return Err(ApiError::new(404, "no_feed", "No such connection: it may have been removed."));
    }
    // An item about a car this admin may not see is not there for them at all (its values say how the car is);
    // one that names no car but says where a car is, only for an admin who sees every car (its place left out).
    let all = matches!(v.cars(), accounts::CarAccess::All);
    let shown = |i: &model::feed::Item| match i.car {
        Some(c) => v.sees(c),
        None => i.private.is_empty() || all,
    };
    // for an admin of some cars, the counts and the newest seq are of what they see only (else a hidden car's
    // burst of errors would show in them)
    let page = model::feed::page_shown(&id, &q, app.now(), if all { None } else { Some(&shown) });
    let items: Vec<Value> = page
        .items
        .iter()
        .map(|i| {
            let mut fields = i.fields.clone();
            let hide = !i.private.is_empty() && i.car.is_none();
            if hide {
                for k in &i.private {
                    fields.remove(k);
                }
            }
            json!({
                "seq": i.seq, "at_ms": i.at_ms, "kind": i.kind, "ok": i.ok, "status": i.status, "code": i.code,
                "message": i.message, "car": i.car.map(ids::car), "fields": fields, "location_hidden": hide,
            })
        })
        .collect();
    Ok(Json(json!({
        "connection": id,
        "kind": kind,
        "read_ms": app.now(),
        "items": items,
        "next": page.next,
        "seq": page.seq,
        "kept": page.kept,
        "capacity": page.capacity,
        "matching": page.matching,
        "totals": page.totals,
    })))
}

/// Whether an account's connection is still there (ids are used again: a removed `tesla:ta2`'s items are never a new
/// one's).
fn exists(app: &AppState, id: &str) -> bool {
    if let Some(a) = id.strip_prefix("tesla:") {
        return app.service::<super::tesla::TeslaService>().is_ok_and(|s| s.accounts().iter().any(|x| x.id == a));
    }
    if let Some(a) = id.strip_prefix("teslafi:") {
        return app.service::<super::teslafi::TeslafiService>().is_ok_and(|s| s.accounts().iter().any(|x| x.id == a));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::kind_of;

    #[test]
    fn only_connections_with_a_ring_have_a_feed() {
        assert_eq!(kind_of("tesla:ta1"), Some("tesla"));
        assert_eq!(kind_of("teslafi:fa1"), Some("teslafi"));
        assert_eq!(kind_of("teslamate_mqtt"), Some("teslamate_mqtt"));
        assert_eq!(kind_of("tiles"), Some("tiles"));
        assert_eq!(kind_of("smo:c1"), None);
        assert_eq!(kind_of("teslamate_db"), None);
        assert_eq!(kind_of("tesla:"), None);
    }
}
