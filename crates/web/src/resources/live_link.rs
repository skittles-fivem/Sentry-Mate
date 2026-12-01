//! A car's live stream: what its CAN Bridge streams its live values to (`/api/can/live` on the upload port, the
//! `ingest::live` routes). The car's upload token opens it while an admin has the car's live stream on (off until
//! then); a car's live link, with a token of its own, opens it too (older CAN Bridge apps, which take that link).
//!
//! - `GET /api/v1/integrations/live-links` (admin): the live streams that are on and the links of the cars the admin
//!   sees (`{ car: { id, name }, since_ms, last_frame_ms }`, `{ car: { id, name }, made_ms, last_frame_ms }`;
//!   `last_frame_ms`: when the car's newest live frame arrived, from its live view in memory), the address and the pin
//!   a new link carries.
//! - `PATCH /api/v1/integrations/live-links/{car}` `{ stream, confirm_password?, code? }` (admin; the password again
//!   to turn it on): the car's live stream on or off. Off ends a stream of its upload tokens at its next frames.
//!   Audited (`live-stream-enabled`, `live-stream-disabled`).
//! - `POST /api/v1/integrations/live-links` `{ car, confirm_password, code? }` (admin, the password again): a new link
//!   for that car (an older one of the car stops working at once). Its token is answered once, in the whole link
//!   (`201`, not cached), and only its SHA-256 is kept. Audited (`live-link-made`).
//! - `DELETE /api/v1/integrations/live-links/{car}` (admin): the car's link off (`live-link-off`).
//!
//! What a car streams is kept in memory only ([`engine::live_can`]): never stored, never on the car's Now or in its
//! history; the Stream Deck reads it.

use crate::ctx::{Admin, Viewer};
use crate::{ApiError, ApiResult, AppState, JsonBody, ids};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use axum::{Json, Router};
use engine::Engine;
use ingest::live::{LiveSink, Opened, Refused};
use model::CarId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;
use vault::Vault;

/// A token starts with this (so a leaked one is recognisable).
pub const TOKEN_PREFIX: &str = "sml_";
/// The path on the upload port.
pub const LIVE_PATH: &str = ingest::live::PATH;

const FILE: &str = "live-links.sealed";
const LABEL: &str = "web/live-links";
const STREAMS_FILE: &str = "live-streams.sealed";
const STREAMS_LABEL: &str = "web/live-streams";
const TARGET: &str = "live-link";
/// The end of the stream id of a car's upload tokens (one stream at a time per car).
const UPLOAD_STREAM: &str = ":upload";

/// A link as it is kept: the token's SHA-256 only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Link {
    car: String,
    token_sha256: String,
    made_ms: u64,
    made_by: String,
}

/// A car whose live stream is on (its upload tokens open it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct On {
    car: String,
    since_ms: u64,
    by: String,
}

/// A list kept in a sealed file, read once.
struct Sealed<T> {
    path: PathBuf,
    label: &'static str,
    mem: Mutex<Option<Vec<T>>>,
}

impl<T: Clone + Serialize + DeserializeOwned> Sealed<T> {
    fn new(path: PathBuf, label: &'static str) -> Sealed<T> {
        Sealed { path, label, mem: Mutex::new(None) }
    }

    fn mem(&self) -> std::sync::MutexGuard<'_, Option<Vec<T>>> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every item (read from the file the first time). Blocking.
    fn all(&self, vault: &Vault) -> ApiResult<Vec<T>> {
        let mut m = self.mem();
        if let Some(l) = &*m {
            return Ok(l.clone());
        }
        let l: Vec<T> = match vault.read_file(&self.path, self.label)? {
            None => Vec::new(),
            Some(raw) => serde_json::from_slice(&raw).map_err(|e| ApiError::server(format!("{}: {e}", self.label)))?,
        };
        *m = Some(l.clone());
        Ok(l)
    }

    fn save(&self, vault: &Vault, items: Vec<T>) -> ApiResult<()> {
        let mut m = self.mem();
        if items.is_empty() {
            match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        } else {
            vault.write_file(&self.path, self.label, &serde_json::to_vec(&items)?)?;
        }
        *m = Some(items);
        Ok(())
    }
}

/// The cars' live links and live stream switches: their sealed files, read once.
pub struct LiveLinks {
    vault: Arc<Vault>,
    link_file: Sealed<Link>,
    stream_file: Sealed<On>,
}

impl LiveLinks {
    pub fn open(dir: &std::path::Path, vault: Arc<Vault>) -> LiveLinks {
        LiveLinks {
            vault,
            link_file: Sealed::new(dir.join(FILE), LABEL),
            stream_file: Sealed::new(dir.join(STREAMS_FILE), STREAMS_LABEL),
        }
    }

    /// Every link. Blocking.
    fn links(&self) -> ApiResult<Vec<Link>> {
        self.link_file.all(&self.vault)
    }

    fn save(&self, links: Vec<Link>) -> ApiResult<()> {
        self.link_file.save(&self.vault, links)
    }

    /// The cars whose live stream is on. Blocking.
    fn streams(&self) -> ApiResult<Vec<On>> {
        self.stream_file.all(&self.vault)
    }

    /// Whether the car's live stream is on (not when its file can't be read). Blocking.
    fn stream_on(&self, car: &str) -> bool {
        self.streams().is_ok_and(|s| s.iter().any(|o| o.car == car))
    }

    /// The link of `token` (compared in constant time with each). Blocking.
    fn find(&self, token: &str) -> Option<Link> {
        let got = Sha256::digest(token.as_bytes());
        let links = self.links().ok()?;
        let mut hit = None;
        for l in links {
            let want = hex::decode(&l.token_sha256).unwrap_or_default();
            if want.len() == got.len() && bool::from(got.as_slice().ct_eq(&want)) {
                hit = Some(l);
            }
        }
        hit
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/integrations/live-links", get(view).post(make))
        .route("/api/v1/integrations/live-links/{car}", patch(switch).delete(off))
}

/// The address a link streams to: `https://<first name>:<upload port>/api/can/live`.
fn address(app: &AppState) -> Option<String> {
    let (names, _) = super::certificate::running(app)?;
    super::certificate::upload_address(app, &names).map(|a| a.replace("/api/can/logs", LIVE_PATH))
}

fn answer(app: &AppState, v: &Viewer) -> ApiResult<Value> {
    // only the cars the admin sees, and that still exist
    let seen = |car: &str| ids::parse_car(car).filter(|c| app.car_exists(*c) && v.sees(*c));
    // when the car's newest live frame arrived (its live view, memory only: none after 10 minutes without one)
    let engine = app.service::<Engine>().ok();
    let last = |car: CarId| engine.as_ref().and_then(|e| e.live_can_now(car)).map(|n| n.arrived_ms);
    let streams: Vec<Value> = app
        .live_links
        .streams()?
        .into_iter()
        .filter_map(|o| {
            let car = seen(&o.car)?;
            Some(json!({ "car": { "id": o.car, "name": app.car_name(car) }, "since_ms": o.since_ms,
                         "last_frame_ms": last(car) }))
        })
        .collect();
    let links: Vec<Value> = app
        .live_links
        .links()?
        .into_iter()
        .filter_map(|l| {
            let car = seen(&l.car)?;
            Some(json!({ "car": { "id": l.car, "name": app.car_name(car) }, "made_ms": l.made_ms,
                         "last_frame_ms": last(car) }))
        })
        .collect();
    Ok(json!({ "streams": streams, "links": links, "address": address(app), "pin": super::stream_deck::pin(app) }))
}

/// `GET /integrations/live-links`.
async fn view(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    app.blocking(move |app| Ok(Json(answer(app, &v)?))).await
}

/// `PATCH /integrations/live-links/{car}` `{ stream, confirm_password?, code? }`: the car's live stream on (the
/// password again: its upload tokens then send its values here) or off (a stream of them ends at its next frames).
/// Answers the view; a car the admin does not see is `404 no_such_car`, as one that does not exist.
async fn switch(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    Path(car): Path<String>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    let id = ids::parse_car(&car).filter(|c| v.sees(*c)).ok_or_else(ApiError::no_such_car)?;
    if !app.blocking(move |app| Ok(app.car_exists(id))).await? {
        return Err(ApiError::no_such_car());
    }
    body.only(&["stream", "confirm_password", "code"])?;
    let on = body.bool("stream")?.ok_or_else(|| ApiError::bad_input("stream", "Required: true or false."))?;
    if on {
        let password = crate::accounts_admin::confirm_password(Some(&body), &headers)?;
        let code = crate::accounts_admin::confirm_code(Some(&body), &headers)?;
        let v2 = v.clone();
        app.blocking(move |app| Ok(app.accounts.confirm(v2.signed_in(), &password, code.as_deref())?)).await?;
    }
    let item = On { car: ids::car(id), since_ms: app.now(), by: v.name().to_string() };
    let changed = app
        .blocking(move |app| {
            let mut streams = app.live_links.streams()?;
            let was = streams.iter().any(|o| o.car == item.car);
            if was == on {
                return Ok(None);
            }
            streams.retain(|o| o.car != item.car);
            if on {
                streams.push(item);
            }
            app.live_links.stream_file.save(&app.live_links.vault, streams)?;
            Ok(Some(app.car_name(id)))
        })
        .await?;
    if let Some(name) = changed {
        let (code, summary) = if on {
            (
                "live-stream-enabled",
                format!("Turned the live stream of {name} on: its upload tokens stream its values."),
            )
        } else {
            ("live-stream-disabled", format!("Turned the live stream of {name} off."))
        };
        v.audit(&app, code, Some(&format!("{TARGET}:{}", ids::car(id))), &summary).await?;
    }
    let out = app.blocking(move |app| answer(app, &v)).await?;
    Ok(Json(out))
}

fn new_token() -> ApiResult<String> {
    use base64::Engine as _;
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| ApiError::server(format!("random bytes: {e}")))?;
    Ok(format!("{TOKEN_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)))
}

/// `POST /integrations/live-links` `{ car, confirm_password, code? }` -> `201 { ...the view, car, token, link }`.
async fn make(State(app): State<AppState>, Admin(v): Admin, headers: HeaderMap, body: JsonBody) -> ApiResult<Response> {
    body.only(&["car", "confirm_password", "code"])?;
    let (a2, v2) = (app.clone(), v.clone());
    let b2 = body.clone();
    let car = app.blocking(move |_| b2.req_car(&a2, &v2, "car")).await?;
    // the password again: this token sends the car's values
    let password = crate::accounts_admin::confirm_password(Some(&body), &headers)?;
    let code = crate::accounts_admin::confirm_code(Some(&body), &headers)?;
    let v2 = v.clone();
    app.blocking(move |app| Ok(app.accounts.confirm(v2.signed_in(), &password, code.as_deref())?)).await?;
    let token = new_token()?;
    let link = Link {
        car: ids::car(car),
        token_sha256: hex::encode(Sha256::digest(token.as_bytes())),
        made_ms: app.now(),
        made_by: v.name().to_string(),
    };
    let v2 = v.clone();
    let (was, name, mut out) = app
        .blocking(move |app| {
            let mut links = app.live_links.links()?;
            let was = links.iter().any(|l| l.car == link.car);
            links.retain(|l| l.car != link.car);
            links.push(link);
            app.live_links.save(links)?;
            Ok((was, app.car_name(car), answer(app, &v2)?))
        })
        .await?;
    let summary = format!(
        "Made a live link for {name}{}.",
        if was { " (a new token: the older link stops working)" } else { "" }
    );
    v.audit(&app, "live-link-made", Some(&format!("{TARGET}:{}", ids::car(car))), &summary).await?;
    let mut link = out["address"].as_str().map(|a| format!("{a}?token={token}")).unwrap_or_default();
    if let (false, Some(p)) = (link.is_empty(), out["pin"].as_str()) {
        link.push_str(&format!("&pin={p}"));
    }
    out["car"] = json!({ "id": ids::car(car), "name": name });
    out["token"] = json!(token);
    out["link"] = json!(link);
    let mut res = (StatusCode::CREATED, Json(out)).into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}

/// `DELETE /integrations/live-links/{car}`: the car's link off (`404 no_link` when it has none).
async fn off(State(app): State<AppState>, Admin(v): Admin, Path(car): Path<String>) -> ApiResult<Json<Value>> {
    let id = ids::parse_car(&car).filter(|c| v.sees(*c)).ok_or_else(ApiError::no_such_car)?;
    let v2 = v.clone();
    let name = app
        .blocking(move |app| {
            let mut links = app.live_links.links()?;
            let n = links.len();
            links.retain(|l| l.car != ids::car(id));
            if links.len() == n {
                return Err(ApiError::new(404, "no_link", "This car has no live link."));
            }
            app.live_links.save(links)?;
            Ok(app.car_name(id))
        })
        .await?;
    v.audit(
        &app,
        "live-link-off",
        Some(&format!("{TARGET}:{}", ids::car(id))),
        &format!("Turned the live link of {name} off: its token no longer works."),
    )
    .await?;
    let out = app.blocking(move |app| answer(app, &v2)).await?;
    Ok(Json(out))
}

/// The live links and streams as the upload port's live stream reads them: a link's token opens its car's live view,
/// and so does a car's upload token while the car's live stream is on.
struct Sink {
    app: AppState,
}

impl LiveSink for Sink {
    fn open(&self, token: &str) -> Result<Opened, Refused> {
        let link = self.app.live_links.find(token).ok_or(Refused::BadToken)?;
        let car = ids::parse_car(&link.car).ok_or(Refused::NoCar)?;
        let e = self.app.service::<Engine>().map_err(|_| Refused::NoCar)?;
        let wanted = e.live_can_open(car).ok_or(Refused::NoCar)?;
        Ok(Opened { id: stream_id(&link), car: link.car, ids: wanted })
    }

    fn open_upload(&self, token: &ingest::tokens::Token) -> Result<Opened, Refused> {
        let e = self.app.service::<Engine>().map_err(|_| Refused::NoCar)?;
        let car = engine::query::keys::car_of_token(&e, token).ok().flatten().ok_or(Refused::NoCar)?;
        if !self.app.car_exists(car) {
            return Err(Refused::NoCar);
        }
        let id = ids::car(car);
        if !self.app.live_links.stream_on(&id) {
            return Err(Refused::Off);
        }
        let wanted = e.live_can_open(car).ok_or(Refused::NoCar)?;
        Ok(Opened { id: format!("{id}{UPLOAD_STREAM}"), car: id, ids: wanted })
    }

    fn frames(&self, id: &str, frames: &[logfmt::Frame]) -> bool {
        let car: Option<CarId> = id.split(':').next().and_then(ids::parse_car);
        // (a link made again or turned off, or the car's live stream turned off: its stream is refused at its next
        // frames)
        let current = match id.strip_suffix(UPLOAD_STREAM) {
            Some(c) => self.app.live_links.stream_on(c),
            None => self.app.live_links.links().is_ok_and(|ls| ls.iter().any(|l| stream_id(l) == id)),
        };
        match (current, car) {
            (true, Some(car)) => self.app.service::<Engine>().is_ok_and(|e| e.live_can_frames(car, frames)),
            _ => false,
        }
    }
}

/// A link's stream id: its car and the start of its token's SHA-256 (one stream at a time per link).
fn stream_id(l: &Link) -> String {
    format!("{}:{}", l.car, l.token_sha256.get(..16).unwrap_or(""))
}

/// The sink the upload port's live stream hands its frames to.
pub fn sink(app: &AppState) -> Arc<dyn LiveSink> {
    Arc::new(Sink { app: app.clone() })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_long_random_and_marked() {
        let a = new_token().unwrap();
        assert_ne!(a, new_token().unwrap());
        assert!(a.starts_with(TOKEN_PREFIX) && a.len() == TOKEN_PREFIX.len() + 43, "{a}");
    }
}
