//! A car's live stream: what its CAN Bridge streams its live values to (`/api/can/live` on the upload port, the
//! `ingest::live` routes). The car's upload token opens it while an admin has the car's live stream on (off until
//! then).
//!
//! - `GET /api/v1/integrations/live-links` (admin): the live streams that are on, of the cars the admin sees
//!   (`{ car: { id, name }, since_ms, last_frame_ms, age_ms }`; `last_frame_ms`: when the car's newest live frame
//!   arrived, from its live view in memory; `age_ms`: how long ago that was by the server's own clock, so a page that
//!   polls this never compares `last_frame_ms` with its own clock; both `null` while nothing has arrived).
//! - `PATCH /api/v1/integrations/live-links/{car}` `{ stream, confirm_password?, code? }` (admin; the password again
//!   to turn it on): the car's live stream on or off. Off ends a stream of its upload tokens at its next frames.
//!   Audited (`live-stream-enabled`, `live-stream-disabled`).
//!
//! What a car streams is kept in memory only ([`engine::live_can`]): never stored, never on the car's Now or in its
//! history; the Stream Deck reads it.

use crate::ctx::{Admin, Viewer};
use crate::{ApiError, ApiResult, AppState, JsonBody, ids};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, patch};
use axum::{Json, Router};
use engine::Engine;
use ingest::live::{LiveSink, Opened, Refused};
use model::CarId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use vault::Vault;

const STREAMS_FILE: &str = "live-streams.sealed";
const STREAMS_LABEL: &str = "web/live-streams";
/// The file of the cars' live links, which an older version kept ([`forget_old_links`]).
const OLD_LINKS_FILE: &str = "live-links.sealed";
const TARGET: &str = "live-link";
/// The end of the stream id of a car's upload tokens (one stream at a time per car).
const UPLOAD_STREAM: &str = ":upload";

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

/// The cars' live stream switches: their sealed file, read once. (A `live-links.sealed` file that an older version
/// kept, of the cars' live links, is not read: [`forget_old_links`] takes it away.)
pub struct LiveStreams {
    vault: Arc<Vault>,
    stream_file: Sealed<On>,
}

impl LiveStreams {
    pub fn open(dir: &std::path::Path, vault: Arc<Vault>) -> LiveStreams {
        LiveStreams { vault, stream_file: Sealed::new(dir.join(STREAMS_FILE), STREAMS_LABEL) }
    }

    /// The cars whose live stream is on. Blocking.
    fn streams(&self) -> ApiResult<Vec<On>> {
        self.stream_file.all(&self.vault)
    }

    /// Whether the car's live stream is on (not when its file can't be read). Blocking.
    fn stream_on(&self, car: &str) -> bool {
        self.streams().is_ok_and(|s| s.iter().any(|o| o.car == car))
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/integrations/live-links", get(view))
        .route("/api/v1/integrations/live-links/{car}", patch(switch))
}

fn answer(app: &AppState, v: &Viewer) -> ApiResult<Value> {
    // only the cars the admin sees, and that still exist
    let seen = |car: &str| ids::parse_car(car).filter(|c| app.car_exists(*c) && v.sees(*c));
    // when the car's newest live frame arrived (its live view, memory only: none after 10 minutes without one)
    let engine = app.service::<Engine>().ok();
    let last = |car: CarId| engine.as_ref().and_then(|e| e.live_can_now(car)).map(|n| (n.arrived_ms, n.age_ms));
    let streams: Vec<Value> = app
        .live_streams
        .streams()?
        .into_iter()
        .filter_map(|o| {
            let car = seen(&o.car)?;
            let (arrived, age) = last(car).unzip();
            Some(json!({ "car": { "id": o.car, "name": app.car_name(car) }, "since_ms": o.since_ms,
                         "last_frame_ms": arrived, "age_ms": age }))
        })
        .collect();
    Ok(json!({ "streams": streams }))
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
        // a sold car is not read (its stream would open nothing): it is not turned on, and the page says so
        let sold = app
            .blocking(move |app| Ok(app.service::<Engine>().is_ok_and(|e| engine::query::fleet::is_sold(&e, id))))
            .await?;
        if sold {
            return Err(ApiError::conflict("car_sold", "A sold car is not read, so its live stream stays off."));
        }
        let password = crate::accounts_admin::confirm_password(Some(&body), &headers)?;
        let code = crate::accounts_admin::confirm_code(Some(&body), &headers)?;
        let v2 = v.clone();
        app.blocking(move |app| Ok(app.accounts.confirm(v2.signed_in(), &password, code.as_deref())?)).await?;
    }
    let item = On { car: ids::car(id), since_ms: app.now(), by: v.name().to_string() };
    let changed = app
        .blocking(move |app| {
            let mut streams = app.live_streams.streams()?;
            let was = streams.iter().any(|o| o.car == item.car);
            if was == on {
                return Ok(None);
            }
            streams.retain(|o| o.car != item.car);
            if on {
                streams.push(item);
            }
            app.live_streams.stream_file.save(&app.live_streams.vault, streams)?;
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

/// Takes away the `live-links.sealed` file that an older version kept (the cars' live links: nothing reads it any
/// more; it holds hashes of tokens only). Best effort, once at start; never on a server whose data moved away.
pub fn forget_old_links(app: &AppState) {
    let _ = std::fs::remove_file(app.dir.join(OLD_LINKS_FILE));
}

/// The live streams as the upload port's live stream reads them: a car's upload token opens its car's live view while
/// the car's live stream is on.
struct Sink {
    app: AppState,
}

impl LiveSink for Sink {
    fn open_upload(&self, token: &ingest::tokens::Token) -> Result<Opened, Refused> {
        let e = self.app.service::<Engine>().map_err(|_| Refused::NoCar)?;
        let car = engine::query::keys::car_of_token(&e, token).ok().flatten().ok_or(Refused::NoCar)?;
        if !self.app.car_exists(car) {
            return Err(Refused::NoCar);
        }
        let id = ids::car(car);
        if !self.app.live_streams.stream_on(&id) {
            return Err(Refused::Off);
        }
        let wanted = e.live_can_open(car).ok_or(Refused::NoCar)?;
        Ok(Opened { id: format!("{id}{UPLOAD_STREAM}"), car: id, ids: wanted })
    }

    fn frames(&self, id: &str, frames: &[logfmt::Frame]) -> bool {
        let car: Option<CarId> = id.split(':').next().and_then(ids::parse_car);
        // (the car's live stream turned off: its stream is refused at its next frames)
        let current = id.strip_suffix(UPLOAD_STREAM).is_some_and(|c| self.app.live_streams.stream_on(c));
        match (current, car) {
            (true, Some(car)) => self.app.service::<Engine>().is_ok_and(|e| e.live_can_frames(car, frames)),
            _ => false,
        }
    }
}

/// The sink the upload port's live stream hands its frames to.
pub fn sink(app: &AppState) -> Arc<dyn LiveSink> {
    Arc::new(Sink { app: app.clone() })
}
