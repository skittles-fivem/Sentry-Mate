//! A car's live stream: what its CAN Bridge streams its live values to (`/api/can/live` on the upload port, the
//! `ingest::live` routes). The car's upload token opens it while an admin has the car's live stream on (off until
//! then).
//!
//! - `GET /api/v1/integrations/live-links` (admin): the live streams that are on, of the cars the admin sees
//!   (`{ car: { id, name }, since_ms, last_frame_ms, age_ms, overview }`; `last_frame_ms`: when the car's newest live
//!   frame arrived, from its live view in memory; `age_ms`: how long ago that was by the server's own clock, so a page
//!   that polls this never compares `last_frame_ms` with its own clock; both `null` while nothing has arrived;
//!   `overview`: the car's Overview shows the stream's values).
//! - `PATCH /api/v1/integrations/live-links/{car}` `{ stream, confirm_password?, code? }` (admin; the password again
//!   to turn it on): the car's live stream on or off. Off ends a stream of its upload tokens at its next frames, and
//!   turns the Overview's switch off with it. Audited (`live-stream-enabled`, `live-stream-disabled`).
//! - `PATCH /api/v1/integrations/live-links/{car}` `{ overview }` (admin): the car's Overview shows the stream's values
//!   over its Now (about every 5 s) or not. Only while the stream is on (`409 live_off`), never for a sold car
//!   (`409 car_sold`; selling a car turns it off). Audited (`live-overview-enabled`, `live-overview-disabled`).
//!
//! What a car streams is kept in memory only ([`engine::live_can`]): never stored. The Stream Deck reads it, and the
//! car's Overview shows it over the stored Now while its switch is on ([`engine::query::now::shown_view`]).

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
    /// The car's Overview shows the stream's values (off until an admin turns it on; off with the stream).
    #[serde(default)]
    overview: bool,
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

    /// Every item (read from the file the first time, with no lock held: a save meanwhile sets the list, and that list
    /// is then taken, not the one read). Blocking.
    fn all(&self, vault: &Vault) -> ApiResult<Vec<T>> {
        if let Some(l) = &*self.mem() {
            return Ok(l.clone());
        }
        let l: Vec<T> = match vault.read_file(&self.path, self.label)? {
            None => Vec::new(),
            Some(raw) => serde_json::from_slice(&raw).map_err(|e| ApiError::server(format!("{}: {e}", self.label)))?,
        };
        Ok(self.mem().get_or_insert(l).clone())
    }

    /// Writes the list, then keeps it (the lock only for that). The caller saves one at a time.
    fn save(&self, vault: &Vault, items: Vec<T>) -> ApiResult<()> {
        if items.is_empty() {
            match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        } else {
            vault.write_file(&self.path, self.label, &serde_json::to_vec(&items)?)?;
        }
        *self.mem() = Some(items);
        Ok(())
    }
}

/// The cars' live stream switches: their sealed file, read once. (A `live-links.sealed` file that an older version
/// kept, of the cars' live links, is not read: [`forget_old_links`] takes it away.)
pub struct LiveStreams {
    vault: Arc<Vault>,
    stream_file: Sealed<On>,
    /// The cars whose stream is on, as the file says (read with it, set with each save): what a stream's frames are
    /// checked against, at every batch, without going through the file's list. Never held across the file's IO.
    on: std::sync::RwLock<Option<Arc<std::collections::HashSet<String>>>>,
    /// Saves one at a time: held across the file's write, and the set swapped under it after, so an older save never
    /// leaves the set (or the file) holding its list over a newer one. A stream's frames never take it.
    saving: Mutex<()>,
    /// Sold cars whose Overview switch is still to be turned off in the file (it could not be read at the sale): done
    /// at the file's next read, before anything reads the switches.
    sold_clear: Mutex<std::collections::HashSet<String>>,
    /// (tests: run inside a save, before the file is written)
    #[cfg(test)]
    before_write: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl LiveStreams {
    pub fn open(dir: &std::path::Path, vault: Arc<Vault>) -> LiveStreams {
        LiveStreams {
            vault,
            stream_file: Sealed::new(dir.join(STREAMS_FILE), STREAMS_LABEL),
            on: std::sync::RwLock::new(None),
            saving: Mutex::new(()),
            sold_clear: Mutex::new(Default::default()),
            #[cfg(test)]
            before_write: Mutex::new(None),
        }
    }

    /// The cars whose live stream is on (a sold car's Overview switch that is still to go off turned off first, and
    /// saved). Blocking.
    fn streams(&self) -> ApiResult<Vec<On>> {
        let mut l = self.stream_file.all(&self.vault)?;
        self.clear_sold(&mut l)?;
        Ok(l)
    }

    fn sold_clear(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
        self.sold_clear.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Turns off, in `l` and its file, the Overview switch of the sold cars still to be cleared; answers the cars
    /// whose switch was on. They are no longer to be cleared once saved (or found off).
    fn clear_sold(&self, l: &mut [On]) -> ApiResult<Vec<String>> {
        let pending: Vec<String> = self.sold_clear().iter().cloned().collect();
        if pending.is_empty() {
            return Ok(Vec::new());
        }
        let mut cleared = Vec::new();
        for o in l.iter_mut().filter(|o| o.overview && pending.contains(&o.car)) {
            o.overview = false;
            cleared.push(o.car.clone());
        }
        if !cleared.is_empty() {
            self.save(l.to_vec())?;
        }
        let mut p = self.sold_clear();
        for car in &pending {
            p.remove(car);
        }
        Ok(cleared)
    }

    /// A car was sold: its Overview switch off in the file, now, or at the file's next read when it can't be read now
    /// (`Err`). Answers whether it was on.
    fn clear_on_sale(&self, car: &str) -> ApiResult<bool> {
        self.sold_clear().insert(car.to_string());
        let mut l = self.stream_file.all(&self.vault)?;
        Ok(self.clear_sold(&mut l)?.iter().any(|c| c == car))
    }

    fn save(&self, items: Vec<On>) -> ApiResult<()> {
        let set: std::collections::HashSet<String> = items.iter().map(|o| o.car.clone()).collect();
        let _saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(test)]
        if let Some(f) = self.before_write.lock().unwrap_or_else(|e| e.into_inner()).take() {
            f();
        }
        self.stream_file.save(&self.vault, items)?;
        // (the set only once the file has it, briefly: a stream's frames read it meanwhile as it was)
        *self.on.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(set));
        Ok(())
    }

    /// Whether the car's live stream is on (not when its file can't be read). Blocking the first time only, and then
    /// with no lock held across the file's read: a save meanwhile sets the set after its file, and a set read before
    /// it never replaces the saved one.
    fn stream_on(&self, car: &str) -> bool {
        if let Some(set) = self.on.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return set.contains(car);
        }
        // (the file's list as it is: whether a stream is on is no Overview switch, and a save is no frames' business)
        let Ok(streams) = self.stream_file.all(&self.vault) else { return false };
        let set: std::collections::HashSet<String> = streams.into_iter().map(|o| o.car).collect();
        let mut on = self.on.write().unwrap_or_else(|e| e.into_inner());
        on.get_or_insert_with(|| Arc::new(set)).contains(car)
    }
}

/// Tells the engine which cars' Overview shows their live stream: those whose stream and Overview switch are on, that
/// still exist and are not sold. At the start and after each change of a switch or of a car's sale. Blocking.
pub fn set_overview_cars(app: &AppState) -> ApiResult<()> {
    let Ok(e) = app.service::<Engine>() else { return Ok(()) };
    let cars: Vec<CarId> = app
        .live_streams
        .streams()?
        .into_iter()
        .filter(|o| o.overview)
        .filter_map(|o| ids::parse_car(&o.car))
        .filter(|c| app.car_exists(*c) && !engine::query::fleet::is_sold(&e, *c))
        .collect();
    e.set_live_now_cars(cars);
    Ok(())
}

/// At the start: the engine told which cars' Overview shows their live stream ([`set_overview_cars`]). Blocking.
pub fn start(app: &AppState) {
    if let Err(err) = set_overview_cars(app) {
        tracing::warn!("the cars' live streams on their Overview: {}", err.message);
    }
}

/// A car was marked sold (or not): a sold car's Overview switch is turned off (it is not read), and the engine told.
/// Answers the car's name when its switch was on and is now off: in the engine, or in the file. When the file can't
/// be read, the engine's is off all the same and the file's goes off at its next read, before anything reads it (so
/// marking the car not sold later never turns it on again): logged, not answered. Blocking.
pub fn car_sold(app: &AppState, car: CarId) -> ApiResult<Option<String>> {
    let engine = app.service::<Engine>().ok();
    let sold = engine.as_ref().is_some_and(|e| engine::query::fleet::is_sold(e, car));
    // (the engine first, in memory: the car shows no live stream even when the file below can't be read)
    let dropped = match engine.as_ref().filter(|e| sold && e.live_now_on(car)) {
        Some(e) => {
            e.set_live_now_cars(e.live_now_cars().into_iter().filter(|c| *c != car));
            true
        }
        None => false,
    };
    let cleared = if sold {
        match app.live_streams.clear_on_sale(&ids::car(car)) {
            Ok(cleared) => cleared,
            Err(err) => {
                tracing::warn!(
                    "car {car} sold: its Overview's live stream switch, off at the next read: {}",
                    err.message
                );
                return Ok(dropped.then(|| app.car_name(car)));
            }
        }
    } else {
        false
    };
    if let Err(err) = set_overview_cars(app) {
        tracing::warn!("car {car} sold or not: the cars' live streams on their Overview: {}", err.message);
    }
    Ok((dropped || cleared).then(|| app.car_name(car)))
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
                         "last_frame_ms": arrived, "age_ms": age, "overview": o.overview }))
        })
        .collect();
    Ok(json!({ "streams": streams }))
}

/// `GET /integrations/live-links`.
async fn view(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    app.blocking(move |app| Ok(Json(answer(app, &v)?))).await
}

/// `PATCH /integrations/live-links/{car}` `{ stream, confirm_password?, code? }`: the car's live stream on (the
/// password again: its upload tokens then send its values here) or off (a stream of them ends at its next frames, and
/// its Overview switch goes off with it); or `{ overview }`: the car's Overview shows the stream's values or not (only
/// while the stream is on, never for a sold car). Answers the view; a car the admin does not see is `404 no_such_car`,
/// as one that does not exist.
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
    body.only(&["stream", "overview", "confirm_password", "code"])?;
    if body.has("overview") {
        if body.has("stream") {
            return Err(ApiError::bad_input("overview", "One at a time: stream or overview."));
        }
        return overview(app, v, id, &body).await;
    }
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
    let item = On { car: ids::car(id), since_ms: app.now(), by: v.name().to_string(), overview: false };
    // (the car's name, and whether its Overview switch was on and so went off with the stream)
    let changed = app
        .blocking(move |app| {
            let mut streams = app.live_streams.streams()?;
            let was = streams.iter().find(|o| o.car == item.car).map(|o| o.overview);
            if was.is_some() == on {
                return Ok(None);
            }
            streams.retain(|o| o.car != item.car);
            if on {
                streams.push(item);
            }
            app.live_streams.save(streams)?;
            set_overview_cars(app)?;
            Ok(Some((app.car_name(id), was == Some(true))))
        })
        .await?;
    if let Some((name, overview_off)) = changed {
        let target = format!("{TARGET}:{}", ids::car(id));
        if overview_off {
            let summary = format!("Turned the live stream off on the Overview of {name}, with its live stream.");
            v.audit(&app, "live-overview-disabled", Some(&target), &summary).await?;
        }
        let (code, summary) = if on {
            (
                "live-stream-enabled",
                format!("Turned the live stream of {name} on: its upload tokens stream its values."),
            )
        } else {
            ("live-stream-disabled", format!("Turned the live stream of {name} off."))
        };
        v.audit(&app, code, Some(&target), &summary).await?;
    }
    let out = app.blocking(move |app| answer(app, &v)).await?;
    Ok(Json(out))
}

/// `PATCH /integrations/live-links/{car}` `{ overview }`: the car's Overview shows its live stream's values or not.
/// The stream's own password asked when it was turned on is enough: this shows what an admin of the car may already
/// see, only sooner. `409 live_off` while the car's stream is off (turning it off is then nothing to do), `409
/// car_sold` to turn it on for a sold car.
async fn overview(app: AppState, v: Viewer, id: CarId, body: &JsonBody) -> ApiResult<Json<Value>> {
    let on = body.bool("overview")?.ok_or_else(|| ApiError::bad_input("overview", "Required: true or false."))?;
    if on {
        let sold = app
            .blocking(move |app| Ok(app.service::<Engine>().is_ok_and(|e| engine::query::fleet::is_sold(&e, id))))
            .await?;
        if sold {
            return Err(ApiError::conflict(
                "car_sold",
                "A sold car is not read, so its Overview shows no live stream.",
            ));
        }
    }
    let car = ids::car(id);
    let changed = app
        .blocking(move |app| {
            let mut streams = app.live_streams.streams()?;
            let Some(o) = streams.iter_mut().find(|o| o.car == car) else {
                return if on {
                    Err(ApiError::conflict("live_off", "Turn the car's live stream on first."))
                } else {
                    Ok(None)
                };
            };
            if o.overview == on {
                return Ok(None);
            }
            o.overview = on;
            app.live_streams.save(streams)?;
            set_overview_cars(app)?;
            Ok(Some(app.car_name(id)))
        })
        .await?;
    if let Some(name) = changed {
        let (code, summary) = if on {
            ("live-overview-enabled", format!("Turned the live stream on on the Overview of {name}: about every 5 s."))
        } else {
            ("live-overview-disabled", format!("Turned the live stream off on the Overview of {name}."))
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod save_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn on(car: &str) -> On {
        On { car: car.into(), since_ms: 1_790_000_000_000, by: "alex".into(), overview: false }
    }

    /// A stream's frames are checked against the cars whose stream is on at once while a save writes the file (by the
    /// set before it), the set read first or not; once saved, the saved set, never one read meanwhile.
    #[test]
    fn a_streams_frames_are_checked_without_waiting_for_a_save_of_the_file() {
        for cold in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("data");
            std::fs::create_dir_all(&data).unwrap();
            let (v, _) = Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
            let v = Arc::new(v);
            let ls = Arc::new(LiveStreams::open(&data, v.clone()));
            ls.save(vec![on("c1")]).unwrap();
            // (cold: the file not read yet)
            let ls = if cold { Arc::new(LiveStreams::open(&data, v)) } else { ls };
            let (entered_tx, entered_rx) = mpsc::channel();
            let (go_tx, go_rx) = mpsc::channel::<()>();
            *ls.before_write.lock().unwrap() = Some(Box::new(move || {
                entered_tx.send(()).unwrap();
                let _ = go_rx.recv_timeout(Duration::from_secs(10));
            }));
            let ls2 = ls.clone();
            let saver = std::thread::spawn(move || ls2.save(vec![on("c1"), on("c2")]));
            entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let (tx, rx) = mpsc::channel();
            let ls3 = ls.clone();
            std::thread::spawn(move || tx.send((ls3.stream_on("c1"), ls3.stream_on("c2"))).unwrap());
            let got = rx.recv_timeout(Duration::from_secs(2));
            go_tx.send(()).unwrap();
            saver.join().unwrap().unwrap();
            assert_eq!(got.ok(), Some((true, false)), "during the save (cold: {cold})");
            assert!(ls.stream_on("c2"), "after the save (cold: {cold})");
        }
    }
}
