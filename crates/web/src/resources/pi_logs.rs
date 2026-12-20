//! The logs of the Sentry USB (the Pi in the car), `docs/sentry-usb-logs.md`: it sends them here by itself, and the
//! admins who see the car read them under Logs. [`ingest::pi_logs`] keeps them.
//!
//! - `POST /sentry-usb/logs`: an upload. No session: a list the Pi signed with the key that was paired, then the packed
//!   parts. Its own answers are the contract's (section 3).
//! - `GET /cars/{car}/pi-logs`: what there is of each file, when the Pi last sent something, whether it can be asked.
//! - `GET /cars/{car}/pi-logs/lines` (`?name=&q=&from_ms=&to_ms=`): a log's lines, newest first, a page at a time.
//! - `GET /cars/{car}/pi-logs/state` (`?name=&version=`): a state file at one version, and its versions.
//! - `GET /cars/{car}/pi-logs/file` (`?name=`), `GET /cars/{car}/pi-logs/zip`: one file, or all of them. Audited
//!   (`pi-log-downloaded`).
//! - `POST /cars/{car}/pi-logs/ask`: the Pi is asked to send what it has now. Audited (`pi-log-asked`).
//! - `DELETE /cars/{car}/pi-logs`: all of the car's. Audited (`pi-log-deleted`).
//!
//! Open pages hear of what came in, and of a delete, by the live event `pi_log`.
//!
//! **What a stranger can make the server do** with the open route: the guard's checks come first, then the headers, and
//! of the body only the signed line is read (64 KiB, within 10 s). Until it is known to be signed by a paired Pi, for
//! this server, nothing is written or counted but the request itself, and every other sender gets one and the same
//! answer (the rest of its body is read for a few seconds, for nothing). Only a paired Pi's parts are read, one
//! upload of it at a time and a few over the whole server, and none unpacks to more than the signed list says.
//!
//! Nothing a log or an upload's list says goes into the server's own log.

use super::app_logs::refused;
use super::logs::{attachment, streamed};
use crate::control::pairing::{self, Paired};
use crate::control::service;
use crate::ctx::{Admin, body_too_slow, target};
use crate::events::Event;
use crate::{ApiError, ApiResult, AppState, CarParam, JsonBody, Params, ids};
use axum::body::{Body, BodyDataStream};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use carlink::keys::{Side, check_public, parse_key_text};
use carlink::pilogs::{self, FileKind, MAX_BODY, MAX_ENVELOPE, MAX_PART, Part, Refused, Upload};
use engine::Engine;
use futures_core::Stream;
use ingest::pi_logs::{About, Cursor, Failed, Filter, KEEP_DAYS, Kind, MAX_BYTES, PiLogs, Piece};
use model::CarId;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// What an upload's body is called.
const CONTENT_TYPE: &str = "application/x-sentry-usb-logs";
/// The parts of a paired Pi's upload arrive within this, counted from when it is their turn. (The signed line before
/// them: within [`crate::policy::PUBLIC_BODY_TIMEOUT`].)
const UPLOAD_TIME: Duration = Duration::from_secs(60);
/// The uploads taken from one Pi in [`WINDOW`].
const PER_PI: usize = 600;
const WINDOW: Duration = Duration::from_secs(10 * 60);
/// So many uploads are read and unpacked at once (each up to 2 MiB packed and 16 MiB unpacked), and so long another
/// waits for its turn.
const AT_ONCE: usize = 4;
const TURN: Duration = Duration::from_secs(5);
/// How long the rest of a refused upload's body is read once the answer is on its way: a connection closed with bytes
/// unread is reset, and the answer lost with its `Retry-After`.
const DRAIN: Duration = Duration::from_secs(5);
/// What a Pi is told to wait while its last upload is still being taken, and when too many others are.
const BUSY_AGAIN_S: u64 = 2;
const TURN_AGAIN_S: u64 = 5;
/// What a Pi is told to wait when this server can't store now, and when its disk is full.
const AGAIN_S: u64 = 60;
const FULL_AGAIN_S: u64 = 10 * 60;
/// The system verb that asks the Pi to send what it has (section 6).
const PUSH_NOW: &str = "log-push-now";
/// The longest name or version a query may give.
const NAME_MAX: usize = 100;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/sentry-usb/logs", post(receive))
        .route("/api/v1/cars/{car}/pi-logs", get(overview).delete(remove))
        .route("/api/v1/cars/{car}/pi-logs/lines", get(lines))
        .route("/api/v1/cars/{car}/pi-logs/state", get(state))
        .route("/api/v1/cars/{car}/pi-logs/file", get(download))
        .route("/api/v1/cars/{car}/pi-logs/zip", get(download_all))
        .route("/api/v1/cars/{car}/pi-logs/ask", post(ask))
}

// ---- whose turn it is

/// A Pi's uploads lately.
#[derive(Default)]
struct Pi {
    at: VecDeque<Instant>,
    busy: bool,
}

/// The uploads being taken now, and each Pi's rate, by the kid of its key. Only Pis whose signature was checked get in,
/// so a stranger can neither fill this nor take a Pi's turn.
pub struct Taking {
    pis: Arc<Mutex<HashMap<String, Pi>>>,
    turns: Arc<Semaphore>,
}

impl Default for Taking {
    fn default() -> Taking {
        Taking { pis: Arc::default(), turns: Arc::new(Semaphore::new(AT_ONCE)) }
    }
}

/// A Pi's one upload under way, over when dropped.
struct Place {
    pis: Arc<Mutex<HashMap<String, Pi>>>,
    kid: String,
}

impl Drop for Place {
    fn drop(&mut self) {
        if let Some(p) = self.pis.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&self.kid) {
            p.busy = false;
        }
    }
}

impl Taking {
    /// Counts an upload of the Pi: `429` over its rate, `503` while its last one is still being taken.
    fn begin(&self, kid: &str, now: Instant) -> ApiResult<Place> {
        let mut pis = self.pis.lock().unwrap_or_else(|e| e.into_inner());
        let lately = |t: &Instant| now.saturating_duration_since(*t) < WINDOW;
        pis.retain(|_, p| p.busy || p.at.back().is_some_and(lately));
        let p = pis.entry(kid.to_string()).or_default();
        while p.at.front().is_some_and(|t| !lately(t)) {
            p.at.pop_front();
        }
        if let Some(first) = p.at.front().filter(|_| p.at.len() >= PER_PI) {
            let wait = WINDOW.saturating_sub(now.saturating_duration_since(*first));
            return Err(ApiError::throttled(wait.as_secs() + 1));
        }
        p.at.push_back(now);
        if p.busy {
            return Err(busy("The last upload of this Sentry USB is still being taken.", BUSY_AGAIN_S));
        }
        p.busy = true;
        Ok(Place { pis: self.pis.clone(), kid: kid.to_string() })
    }

    /// How many Pis have an upload under way now.
    pub fn under_way(&self) -> usize {
        self.pis.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|p| p.busy).count()
    }

    async fn turn(&self) -> ApiResult<OwnedSemaphorePermit> {
        match tokio::time::timeout(TURN, self.turns.clone().acquire_owned()).await {
            Ok(Ok(t)) => Ok(t),
            _ => Err(busy("The server is taking other uploads. Try again in a moment.", TURN_AGAIN_S)),
        }
    }
}

// ---- an upload's answers

fn busy(why: &str, again_s: u64) -> ApiError {
    ApiError::new(503, "busy", why).header(header::RETRY_AFTER, &again_s.to_string())
}

/// The one answer to whoever is not a Pi paired here: never which part was wrong.
fn not_paired() -> ApiError {
    ApiError::new(401, "not_paired", "This upload is not signed by a Sentry USB that is paired here.")
}

/// `what`: a word of this server's or the contract's, nothing the sender wrote.
fn bad_upload(what: &str) -> ApiError {
    ApiError::new(400, "bad_upload", format!("The upload is not as it must be ({what})."))
}

fn moved() -> ApiError {
    ApiError::conflict("moved", "This server's data moved to another server: it takes no more logs.")
}

/// Why an upload was refused as a whole: the contract's answer, and what goes beside its `error`.
struct Refusal {
    answer: ApiError,
    beside: Map<String, Value>,
}

impl From<ApiError> for Refusal {
    fn from(e: ApiError) -> Refusal {
        // (the contract knows no 500, and nothing of such an upload was stored: the Pi tries again)
        let answer = if e.status == 500 { busy("The server had a problem with this upload.", AGAIN_S) } else { e };
        let mut beside = Map::new();
        if answer.status == 413 {
            beside.insert("max_body".into(), MAX_BODY.into());
        }
        Refusal { answer, beside }
    }
}

impl Refusal {
    /// `gens`: the newest generation there ever was of each file, for a Pi that lost its own marks.
    fn old(last_n: u64, gens: BTreeMap<String, u64>) -> Refusal {
        let why = "An upload with this number, or a higher one, was taken already.";
        let gens: Map<String, Value> = gens.into_iter().map(|(name, gen_no)| (name, gen_no.into())).collect();
        let beside = Map::from_iter([("last_n".to_string(), last_n.into()), ("gens".to_string(), gens.into())]);
        Refusal { answer: ApiError::conflict("old_upload", why), beside }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut body = self.answer.body();
        if let Some(o) = body.as_object_mut() {
            o.extend(self.beside);
        }
        let mut res = self.answer.into_response();
        *res.body_mut() = Body::from(body.to_string());
        res
    }
}

// ---- an upload's body

/// A body read a piece at a time.
struct Incoming {
    body: BodyDataStream,
    ended: bool,
}

impl Incoming {
    /// The next piece (`None`: the end), `408` when none came until `until`.
    async fn next(&mut self, until: tokio::time::Instant) -> ApiResult<Option<Bytes>> {
        if self.ended {
            return Ok(None);
        }
        let piece = std::future::poll_fn(|cx| Pin::new(&mut self.body).poll_next(cx));
        let got = tokio::time::timeout_at(until, piece).await;
        // (one that came too slowly has not ended: [`Incoming::drain`] reads on, so that the answer arrives)
        self.ended = matches!(got, Ok(None | Some(Err(_))));
        match got {
            Ok(Some(Ok(b))) => Ok(Some(b)),
            Ok(None) => Ok(None),
            Ok(Some(Err(_))) => Err(bad_upload("the body broke off")),
            Err(_) => Err(body_too_slow()),
        }
    }

    /// The line up to the first line feed, and what of the body came after it already. Never holds more than the
    /// longest line there may be and one piece. A line that has not ended by then, or by `until`, is none: `400` (the
    /// contract's `408` and `413` are for the parts of a Pi that is known).
    async fn line(&mut self, until: tokio::time::Instant) -> ApiResult<(Vec<u8>, Bytes)> {
        let mut line: Vec<u8> = Vec::new();
        loop {
            let piece = match self.next(until).await {
                Ok(Some(piece)) => piece,
                Err(e) if e.status != 408 => return Err(e),
                _ => return Err(bad_upload("no line feed")),
            };
            let end = piece.iter().position(|b| *b == b'\n');
            let more = piece.slice(..end.unwrap_or(piece.len()));
            if line.len() + more.len() > MAX_ENVELOPE {
                return Err(bad_upload("no line feed"));
            }
            line.extend_from_slice(&more);
            if let Some(end) = end {
                return Ok((line, piece.slice(end + 1..)));
            }
        }
    }

    /// The rest of the body after `first`: exactly `size` bytes.
    async fn rest(&mut self, first: &[u8], size: usize, until: tokio::time::Instant) -> ApiResult<Vec<u8>> {
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(first);
        while out.len() <= size {
            match self.next(until).await? {
                Some(b) => out.extend_from_slice(&b),
                None if out.len() == size => return Ok(out),
                None => break,
            }
        }
        Err(bad_upload("the body's length"))
    }

    /// Reads on for nothing, for a while and not without end.
    async fn drain(mut self) {
        let until = tokio::time::Instant::now() + DRAIN;
        let mut read = 0;
        while read <= MAX_BODY {
            match self.next(until).await {
                Ok(Some(b)) => read += b.len(),
                _ => return,
            }
        }
    }
}

/// `Content-Type` and `Content-Length` as the contract has them: the body's length.
fn headers_of(h: &HeaderMap) -> ApiResult<u64> {
    let kind = h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !kind.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case(CONTENT_TYPE) {
        return Err(ApiError::new(415, "bad_type", format!("Send the logs as {CONTENT_TYPE}.")));
    }
    let length = h.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| ids::number(v.trim()));
    match length {
        None => Err(ApiError::bad_input("Content-Length", "Required: a whole number of bytes.")),
        Some(n) if n > MAX_BODY as u64 => Err(ApiError::too_large(MAX_BODY)),
        Some(n) => Ok(n),
    }
}

/// Whose upload the signed line is: the car, the kid of its Pi's key, and what the line says. From blocking work.
fn sender(app: &AppState, line: &[u8]) -> ApiResult<(CarId, String, Upload)> {
    let no = |r: Refused| match r {
        Refused::NotPaired => not_paired(),
        Refused::Bad(pilogs::TOO_LARGE) => ApiError::too_large(MAX_BODY),
        Refused::Bad(what) => bad_upload(what),
    };
    let Some(kid) = pilogs::kid_of(line) else { return Err(bad_upload("the signed line")) };
    let e = app.service::<Engine>()?;
    // (one key may be pinned for more than one car: the signed list says which it means. The state of a pairing does
    // not matter, nor what the link or the switches are: one that needs a repair still has the key and the kid)
    let mut pairings: Vec<(String, Paired)> = Vec::new();
    for (car, p) in pairing::load(&e)?.cars {
        if let Some(d) = p.paired.filter(|d| d.pi_kid == kid) {
            pairings.push((car, d));
        }
    }
    let Some(pi_pub) = pairings.first().map(|(_, d)| d.pi_pub.clone()) else { return Err(not_paired()) };
    let key = parse_key_text(Side::Pi, &pi_pub).and_then(|b| check_public(&b));
    let key = key.map_err(|e| ApiError::server(format!("the key of a paired Sentry USB: {}", e.message())))?;
    let up = pilogs::open(line, &kid, &key).map_err(no)?;
    let car = pairings.iter().find(|(car, d)| d.pi_pub == pi_pub && up.is_for(car, &d.sm_kid));
    let car = car.and_then(|(car, _)| ids::parse_car(car)).filter(|c| app.car_exists(*c)).ok_or_else(not_paired)?;
    Ok((car, kid, up))
}

/// A part's bytes: one gzip stream with nothing after it that holds just as many as the list says, and the right ones.
/// Never unpacks more than that and one byte.
fn unpacked(part: &Part, packed: &[u8]) -> Option<Vec<u8>> {
    let size = usize::try_from(part.to.checked_sub(part.from)?).ok().filter(|n| *n <= MAX_PART)?;
    let mut unpack = flate2::bufread::GzDecoder::new(packed);
    let mut out = Vec::with_capacity(size + 1);
    Read::by_ref(&mut unpack).take(size as u64 + 1).read_to_end(&mut out).ok()?;
    let whole = out.len() == size && unpack.into_inner().is_empty();
    (whole && hex::encode(Sha256::digest(&out)) == part.sha256).then_some(out)
}

/// The parts as they are stored, in their order; one whose bytes are wrong has none.
fn pieces_of(files: Vec<Part>, packed: &[u8]) -> Vec<Piece> {
    let mut rest = packed;
    let mut out = Vec::with_capacity(files.len());
    for p in files {
        let cut = usize::try_from(p.packed).ok().and_then(|n| rest.split_at_checked(n));
        let (own, after) = cut.unwrap_or_default();
        rest = after;
        let bytes = unpacked(&p, own);
        let kind = match p.kind {
            FileKind::Log => Kind::Log,
            FileKind::State => Kind::State,
        };
        let Part { name, gen_no, boot, from, to, lost, .. } = p;
        out.push(Piece { name, kind, gen_no, boot, from, to, lost, bytes });
    }
    out
}

fn tell(app: &AppState, car: CarId) {
    let data = Arc::new(json!({ "car": ids::car(car) }));
    app.events.publish(Event::Live { name: "pi_log", car: Some(car), admins_only: true, every_car: false, data });
}

/// `POST /sentry-usb/logs`.
async fn receive(State(app): State<AppState>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let mut body = Incoming { body: body.into_data_stream(), ended: false };
    match take(&app, &parts.headers, &mut body).await {
        Ok(v) => Json(v).into_response(),
        Err(r) => {
            // (the answer goes out at once, so that a Pi that reads while it sends can stop; the connection stays open
            // for as long as its body is held)
            tokio::spawn(body.drain());
            r.into_response()
        }
    }
}

/// An upload from its headers to the signed line; [`take_from`] does the rest once it is known to be a paired Pi's.
async fn take(app: &AppState, headers: &HeaderMap, body: &mut Incoming) -> Result<Value, Refusal> {
    let start = tokio::time::Instant::now();
    let length = headers_of(headers)?;
    let within = crate::policy::PUBLIC_BODY_TIMEOUT.min(app.body_timeout);
    let (line, first) = body.line(start + within).await?;
    // (the line and its line feed came, so the body is at least as long)
    let rest = length.checked_sub(line.len() as u64 + 1).ok_or_else(|| bad_upload("the body's length"))?;
    let (car, kid, up) = app.blocking_reads(move |app| sender(app, &line)).await?;
    take_from(app, car, kid, up, first, rest, body).await
}

async fn take_from(
    app: &AppState,
    car: CarId,
    kid: String,
    up: Upload,
    first: Bytes,
    rest: u64,
    body: &mut Incoming,
) -> Result<Value, Refusal> {
    if crate::moving::data_moved(app) {
        return Err(moved().into());
    }
    let logs = app.service::<PiLogs>()?;
    let place = app.pi_uploads.begin(&kid, Instant::now())?;
    let turn = app.pi_uploads.turn().await?;
    let n = up.n;
    let (l, slug, k) = (logs.clone(), ids::car(car), kid.clone());
    let last = app.blocking_reads(move |_| Ok(l.last_n(&slug, &k)?)).await?;
    if n <= last {
        return Err(old_upload(app, logs, car, kid, last).await);
    }
    if up.files.iter().fold(0u64, |a, p| a.saturating_add(p.packed)) != rest {
        return Err(bad_upload("packed").into());
    }
    let size = usize::try_from(rest).map_err(|_| ApiError::too_large(MAX_BODY))?;
    let packed = body.rest(&first, size, tokio::time::Instant::now() + UPLOAD_TIME).await?;
    let about = About { at_ms: up.at_ms, synced: up.synced, boot: up.boot, tz_min: up.tz_min, more: up.more };
    let files = up.files;
    let pieces = app.blocking_reads(move |_| Ok(pieces_of(files, &packed))).await?;
    let pass = ingest::api::enter_gate(&logs.gate, ingest::api::GATE_WAIT).await.map_err(refused)?;
    let (l, k) = (logs.clone(), kid.clone());
    // (what is held goes with the work: a Pi that goes away meanwhile does not stop it, nor gets a second one in)
    let stored = app
        .blocking_writes(move |app| {
            let _held = (pass, place, turn);
            // (looked at again now that this counts among the writes a move waits for)
            if crate::moving::data_moved(app) {
                return Err(moved());
            }
            let stored = l.store(&ids::car(car), &k, n, &about, pieces, app.now());
            if stored.as_ref().is_ok_and(|all| all.iter().any(|a| a.code == "ok")) {
                tell(app, car);
            }
            Ok(stored)
        })
        .await?;
    match stored {
        Ok(files) => Ok(json!({ "ok": true, "n": n, "max_body": MAX_BODY, "files": files })),
        Err(Failed::Old(last)) => Err(old_upload(app, logs, car, kid, last).await),
        Err(Failed::Full) => {
            let why = "The server's disk has too little room for more logs.";
            let full = ApiError::new(503, "no_space", why).header(header::RETRY_AFTER, &FULL_AGAIN_S.to_string());
            Err(full.into())
        }
        Err(Failed::Io(e)) => {
            // (its kind alone: an error's text may name a file of the Pi)
            tracing::error!("the logs of a Sentry USB could not be stored: {}", e.kind());
            Err(busy("The server could not store this upload.", AGAIN_S).into())
        }
    }
}

/// The answer to an upload whose number is not above `last`, with what a Pi without its marks needs to go on.
async fn old_upload(app: &AppState, logs: Arc<PiLogs>, car: CarId, kid: String, last: u64) -> Refusal {
    match app.blocking_reads(move |_| Ok(logs.gens(&ids::car(car), &kid)?)).await {
        Ok(gens) => Refusal::old(last, gens),
        Err(e) => e.into(),
    }
}

// ---- what the pages read

/// The name a query asks for (`400` without one).
fn name_of(p: &Params) -> ApiResult<String> {
    let name = p.text("name", NAME_MAX)?.ok_or_else(|| ApiError::bad_input("name", "Required: a file's name."))?;
    Ok(name.to_string())
}

fn no_such_log() -> ApiError {
    ApiError::not_found("no_such_log")
}

fn known(logs: &PiLogs, car: CarId, name: &str) -> ApiResult<()> {
    if logs.names(&ids::car(car))?.iter().any(|n| n == name) { Ok(()) } else { Err(no_such_log()) }
}

async fn overview(State(app): State<AppState>, Admin(_): Admin, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    let logs = app.service::<PiLogs>()?;
    app.blocking_reads(move |app| {
        let pi = service::pi_now(app, car, PUSH_NOW)?;
        let mut out = serde_json::to_value(logs.overview(&ids::car(car))?)?;
        out["paired"] = pi.paired.into();
        out["online"] = pi.online.into();
        out["can_ask"] = (pi.online && pi.knows).into();
        out["keep_days"] = KEEP_DAYS.into();
        out["max_bytes"] = MAX_BYTES.into();
        Ok(Json(out))
    })
    .await
}

async fn lines(
    State(app): State<AppState>,
    Admin(_): Admin,
    CarParam(car): CarParam,
    p: Params,
) -> ApiResult<Json<Value>> {
    let period = p.period(app.now(), None)?;
    let f = Filter {
        name: name_of(&p)?,
        text: p.text("q", 200)?.map(str::to_string),
        // (only what was asked: a Pi whose clock is ahead has lines of after now)
        from_ms: period.from_given.then_some(period.from_ms),
        to_ms: period.to_given.then_some(period.to_ms),
    };
    let limit = p.paging()?.limit;
    let after: Option<Cursor> = app.cursor(&p)?;
    let logs = app.service::<PiLogs>()?;
    let page = app
        .blocking_reads(move |_| {
            known(&logs, car, &f.name)?;
            Ok(logs.lines(&ids::car(car), &f, after.as_ref(), limit)?)
        })
        .await?;
    let next = page.next.map(|n| app.next_cursor(&p, &n)).transpose()?;
    Ok(Json(json!({ "items": page.items, "next": next })))
}

async fn state(
    State(app): State<AppState>,
    Admin(_): Admin,
    CarParam(car): CarParam,
    p: Params,
) -> ApiResult<Json<Value>> {
    let name = name_of(&p)?;
    let version = p.text("version", NAME_MAX)?.map(str::to_string);
    let logs = app.service::<PiLogs>()?;
    let found = app.blocking_reads(move |_| Ok(logs.state(&ids::car(car), &name, version.as_deref())?)).await?;
    Ok(Json(serde_json::to_value(found.ok_or_else(no_such_log)?)?))
}

fn today(app: &AppState) -> String {
    let now = chrono::DateTime::from_timestamp_millis(app.now() as i64);
    now.map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

/// One file as it is: every generation of a log, the newest version of a state file.
async fn download(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    p: Params,
) -> ApiResult<Response> {
    let name = name_of(&p)?;
    let logs = app.service::<PiLogs>()?;
    let (l, n) = (logs.clone(), name.clone());
    app.blocking_reads(move |_| known(&l, car, &n)).await?;
    // (the turn first: a download refused for being one too many is not in the audit log)
    let turn = app.heavy.download_turn(v.id()).await?;
    let words = format!("Downloaded {name} of the Sentry USB of {}.", app.car_name_now(car).await);
    v.audit(&app, "pi-log-downloaded", Some(&target("car", Some(car), "")), &words).await?;
    let file = format!("sentry-usb-{}-{}-{name}", ids::car(car), today(&app));
    let res = streamed(move |sink| {
        let _turn = turn;
        if let Err(e) = logs.each_raw(&ids::car(car), &name, sink) {
            // one that could not be read to its end says so at its end, never passes for a whole one
            tracing::warn!("a download of a Sentry USB's log stopped: {}", e.kind());
            let _ = sink(b"\n[stopped: this log could not be read further]\n");
        }
    });
    Ok(attachment(res, "text/plain; charset=utf-8", &file))
}

async fn download_all(State(app): State<AppState>, Admin(v): Admin, CarParam(car): CarParam) -> ApiResult<Response> {
    let logs = app.service::<PiLogs>()?;
    let l = logs.clone();
    let names = app.blocking_reads(move |_| Ok(l.names(&ids::car(car))?)).await?;
    if names.is_empty() {
        return Err(no_such_log());
    }
    let turn = app.heavy.download_turn(v.id()).await?;
    let words = format!("Downloaded all logs of the Sentry USB of {}.", app.car_name_now(car).await);
    v.audit(&app, "pi-log-downloaded", Some(&target("car", Some(car), "")), &words).await?;
    let file = format!("sentry-usb-logs-{}-{}.zip", ids::car(car), today(&app));
    let res = streamed(move |sink| {
        let _turn = turn;
        zip_of(&names, sink, ZIP_MOST, |name, out| logs.each_raw(&ids::car(car), name, out));
    });
    Ok(attachment(res, "application/zip", &file))
}

async fn ask(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&[])?;
    let offline = || ApiError::conflict("pi_offline", "The Sentry USB in the car is offline.");
    // (the entry with what it is about: a browser that goes away does not stop it in between)
    app.blocking(move |app| {
        let pi = service::pi_now(app, car, PUSH_NOW)?;
        if !pi.paired {
            return Err(ApiError::conflict("not_paired", "This car is not paired with a Sentry USB."));
        }
        if !pi.online {
            return Err(offline());
        }
        if !pi.knows {
            let why = "The Sentry USB's software is too old to be asked for its logs. Update it first.";
            return Err(ApiError::conflict("not_supported", why));
        }
        service::system(app, car, PUSH_NOW, Map::new(), "sys", None)?.ok_or_else(offline)?;
        let words = format!("Asked the Sentry USB of {} for its logs.", app.car_name(car));
        v.record(app, "pi-log-asked", Some(&target("car", Some(car), "")), &words)?;
        Ok(Json(json!({ "asked": true })))
    })
    .await
}

async fn remove(State(app): State<AppState>, Admin(v): Admin, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    let logs = app.service::<PiLogs>()?;
    let pass = ingest::api::enter_gate(&logs.gate, ingest::api::GATE_WAIT).await.map_err(refused)?;
    let deleted = app
        .blocking_writes(move |app| {
            let _pass = pass;
            let bytes = logs.remove(&ids::car(car))?;
            if bytes == 0 {
                v.mark_audited();
            } else {
                tell(app, car);
                let (name, kb) = (app.car_name(car), bytes.div_ceil(1024));
                let words = format!("Deleted the Sentry USB logs of {name} ({kb} KB).");
                v.record(app, "pi-log-deleted", Some(&target("car", Some(car), "")), &words)?;
            }
            Ok(bytes)
        })
        .await?;
    Ok(Json(json!({ "deleted_bytes": deleted })))
}

// ---- every file in one zip, written as it is read

/// An archive without zip64 holds less than 4 GiB, each file in it too: what would not fit is left out, and said.
const ZIP_MOST: u64 = 3_900_000_000;
/// What says so in the archive (no name of a file of the Pi has capitals).
const ZIP_NOTE: &str = "INCOMPLETE.txt";
/// After a local file header's signature, and in the directory: the version it needs, its flags (names in UTF-8, the
/// sizes after the data), deflate, and 1980-01-01 00:00, the format's first day.
const ZIP_HEAD: [u16; 5] = [20, 0x0808, 8, 0, 0x21];

struct Zip<'a> {
    sink: &'a mut dyn FnMut(&[u8]) -> bool,
    /// Bytes written.
    at: u64,
    /// About so many of them at most, and of a file before it is packed.
    most: u64,
    gone: bool,
    central: Vec<u8>,
    files: u16,
}

impl Zip<'_> {
    /// Hands bytes on; false once nobody takes them any more.
    fn put(&mut self, b: &[u8]) -> bool {
        if !b.is_empty() && !self.gone {
            self.at += b.len() as u64;
            self.gone = !(self.sink)(b);
        }
        !self.gone
    }

    /// One file, its bytes as `read` gives them: packed, its sizes after it (they are not known before). Whether all of
    /// it is in.
    fn file(
        &mut self,
        name: &str,
        read: impl FnOnce(&mut dyn FnMut(&[u8]) -> bool) -> io::Result<()>,
    ) -> io::Result<bool> {
        let name_len = u16::try_from(name.len()).map_err(io::Error::other)?;
        let start = u32_of(self.at);
        let mut head = 0x0403_4b50u32.to_le_bytes().to_vec();
        head.extend(ZIP_HEAD.iter().flat_map(|v| v.to_le_bytes()));
        head.extend([0u8; 12]);
        head.extend(name_len.to_le_bytes());
        head.extend([0u8; 2]);
        head.extend(name.as_bytes());
        self.put(&head);

        let from = self.at;
        let mut pack = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut crc = crc32fast::Hasher::new();
        let (mut size, mut all) = (0u64, true);
        let done = read(&mut |b: &[u8]| {
            if size + b.len() as u64 > self.most || self.at > self.most || pack.write_all(b).is_err() {
                all = false;
                return false;
            }
            size += b.len() as u64;
            crc.update(b);
            let packed = std::mem::take(pack.get_mut());
            self.put(&packed)
        });
        let last = pack.finish()?;
        self.put(&last);

        let mut sizes = crc.finalize().to_le_bytes().to_vec();
        sizes.extend(u32_of(self.at - from).to_le_bytes());
        sizes.extend(u32_of(size).to_le_bytes());
        let mut after = 0x0807_4b50u32.to_le_bytes().to_vec();
        after.extend(&sizes);
        self.put(&after);

        self.central.extend(0x0201_4b50u32.to_le_bytes());
        self.central.extend(((3u16 << 8) | 20).to_le_bytes());
        self.central.extend(ZIP_HEAD.iter().flat_map(|v| v.to_le_bytes()));
        self.central.extend(&sizes);
        self.central.extend(name_len.to_le_bytes());
        // (no extra field, no comment, the first disk, no attributes of its own)
        self.central.extend([0u8; 8]);
        self.central.extend((0o100_644u32 << 16).to_le_bytes());
        self.central.extend(start.to_le_bytes());
        self.central.extend(name.as_bytes());
        self.files = self.files.saturating_add(1);
        Ok(all && done.is_ok())
    }

    /// The directory of what was written, and the end.
    fn end(mut self) {
        let (at, central) = (u32_of(self.at), std::mem::take(&mut self.central));
        self.put(&central);
        let mut end = 0x0605_4b50u32.to_le_bytes().to_vec();
        end.extend([0u8; 4]);
        end.extend(self.files.to_le_bytes());
        end.extend(self.files.to_le_bytes());
        end.extend(u32_of(central.len() as u64).to_le_bytes());
        end.extend(at.to_le_bytes());
        end.extend([0u8; 2]);
        self.put(&end);
    }
}

fn u32_of(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// A zip of the files `names`, each as `read` gives it, handed to `sink` as it is made: never more of it in memory than
/// a piece of one file. One that could not be read to its end, or did not fit, is named in a note at the end.
fn zip_of(
    names: &[String],
    sink: &mut dyn FnMut(&[u8]) -> bool,
    most: u64,
    read: impl Fn(&str, &mut dyn FnMut(&[u8]) -> bool) -> io::Result<()>,
) {
    let mut zip = Zip { sink, at: 0, most, gone: false, central: Vec::new(), files: 0 };
    let mut cut: Vec<&str> = Vec::new();
    for name in names {
        // (the format counts its files in 16 bits, and the note needs a place too)
        let fits = zip.at <= most && zip.files < u16::MAX - 1;
        let whole = fits && zip.file(name, |out| read(name, out)).unwrap_or(false);
        if zip.gone {
            return;
        }
        if !whole {
            cut.push(name);
        }
    }
    if !cut.is_empty() {
        tracing::warn!("a download of a Sentry USB's logs is not whole: {} file(s)", cut.len());
        let note = format!("These logs are not whole in this archive:\n{}\n", cut.join("\n"));
        // (whatever was the most: there is room for it below the format's own limit)
        zip.most = u64::from(u32::MAX);
        let _ = zip.file(ZIP_NOTE, |out| {
            out(note.as_bytes());
            Ok(())
        });
    }
    zip.end();
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::packs::zip::{self, Limits};

    fn gzip(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    fn part(bytes: &[u8], packed: &[u8]) -> Part {
        Part {
            name: "archiveloop.log".into(),
            kind: FileKind::Log,
            gen_no: 1,
            boot: None,
            from: 10,
            to: 10 + bytes.len() as u64,
            lost: false,
            sha256: hex::encode(Sha256::digest(bytes)),
            packed: packed.len() as u64,
        }
    }

    #[test]
    fn a_part_is_one_stream_of_just_its_bytes() {
        let bytes = b"a made-up line\n".repeat(100);
        let packed = gzip(&bytes);
        assert_eq!(unpacked(&part(&bytes, &packed), &packed), Some(bytes.clone()));
        // a byte after it, a second stream, one cut short, a damaged one, none
        let after = |more: &[u8]| [packed.as_slice(), more].concat();
        let mut damaged = packed.clone();
        let at = damaged.len() - 6;
        damaged[at] ^= 1;
        for wrong in [after(b"x"), after(&gzip(b"")), packed[..packed.len() - 1].to_vec(), damaged, Vec::new()] {
            assert_eq!(unpacked(&part(&bytes, &wrong), &wrong), None, "{} bytes", wrong.len());
        }
        // more or fewer bytes than the list says, and other ones
        let end = 10 + bytes.len() as u64;
        for to in [9, 10, end - 1, end + 1, u64::MAX] {
            assert_eq!(unpacked(&Part { to, ..part(&bytes, &packed) }, &packed), None, "{to}");
        }
        assert_eq!(unpacked(&Part { sha256: "0".repeat(64), ..part(&bytes, &packed) }, &packed), None);
        // a bomb: it says 1 MiB and holds 64
        let bomb = gzip(&vec![0; 64 << 20]);
        assert_eq!(unpacked(&part(&vec![0; MAX_PART], &bomb), &bomb), None);
    }

    #[test]
    fn a_wrong_part_does_not_shift_the_next() {
        let (a, b) = (gzip(b"one\n"), gzip(b"two\n"));
        let files = vec![Part { sha256: "0".repeat(64), ..part(b"one\n", &a) }, part(b"two\n", &b)];
        let pieces = pieces_of(files, &[a, b].concat());
        assert_eq!(pieces.len(), 2);
        assert_eq!((&pieces[0].bytes, pieces[1].bytes.as_deref()), (&None, Some(b"two\n".as_slice())));
    }

    #[test]
    fn a_pi_has_one_upload_at_a_time_and_a_rate() {
        let (t, now) = (Taking::default(), Instant::now());
        let first = t.begin("a", now).ok().unwrap();
        let e = t.begin("a", now).err().unwrap();
        assert_eq!((e.status, e.code), (503, "busy"));
        assert!(t.begin("b", now).is_ok(), "another Pi's");
        drop(first);
        // (the refused one counts as well)
        for _ in 2..PER_PI {
            assert!(t.begin("a", now).is_ok());
        }
        let e = t.begin("a", now + Duration::from_secs(60)).err().unwrap();
        assert_eq!((e.status, e.code), (429, "throttled"));
        let wait = e.headers.iter().find(|(k, _)| *k == header::RETRY_AFTER).map(|(_, v)| v.to_str().unwrap());
        assert_eq!(wait, Some("541"));
        assert!(t.begin("b", now).is_ok());
        assert!(t.begin("a", now + WINDOW).is_ok());
        assert_eq!(t.pis.lock().unwrap().len(), 1, "a Pi not heard of lately is forgotten");
    }

    const L: Limits = Limits { max_entries: 10, max_entry_bytes: 10 << 20, max_total_bytes: 20 << 20 };

    fn files() -> Vec<(String, Vec<u8>)> {
        let mut long = String::new();
        for i in 0..60_000 {
            long.push_str(&format!("a made-up line {i}\n"));
        }
        vec![("a.log".into(), b"one\ntwo\n".to_vec()), ("b.txt".into(), Vec::new()), ("c.log".into(), long.into())]
    }

    /// What is in the zip of [`files`] of which `fails` can't be read past its first piece.
    fn zipped(most: u64, fails: &str) -> Vec<zip::Entry> {
        let all = files();
        let names: Vec<String> = all.iter().map(|(n, _)| n.clone()).collect();
        let mut out = Vec::new();
        let mut sink = |b: &[u8]| {
            out.extend_from_slice(b);
            true
        };
        zip_of(&names, &mut sink, most, |name, put| {
            let (_, bytes) = all.iter().find(|(n, _)| n.as_str() == name).unwrap();
            for piece in bytes.chunks(64 << 10) {
                if !put(piece) {
                    return Ok(());
                }
                if name == fails {
                    return Err(io::Error::other("made up"));
                }
            }
            Ok(())
        });
        zip::read(&out, L).unwrap()
    }

    #[test]
    fn the_zip_reads_back() {
        let got: Vec<(String, Vec<u8>)> = zipped(ZIP_MOST, "").into_iter().map(|e| (e.name, e.data)).collect();
        assert!(got == files(), "{:?}", got.iter().map(|(n, b)| (n, b.len())).collect::<Vec<_>>());
    }

    #[test]
    fn a_zip_that_is_not_whole_says_so() {
        for (most, fails) in [(ZIP_MOST, "c.log"), (200_000, "")] {
            let got = zipped(most, fails);
            let names: Vec<&str> = got.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, ["a.log", "b.txt", "c.log", ZIP_NOTE]);
            let (some, all) = (&got[2].data, &files()[2].1);
            assert!(!some.is_empty() && some.len() < all.len() && all.starts_with(some), "what could be read is there");
            let note = String::from_utf8(got[3].data.clone()).unwrap();
            assert!(note.contains("c.log") && !note.contains("a.log"), "{note}");
        }
    }

    #[test]
    fn a_zip_stops_with_its_download() {
        let mut got = 0;
        let names = ["a.log".to_string(), "b.log".to_string()];
        let mut sink = |b: &[u8]| {
            got += b.len();
            false
        };
        zip_of(&names, &mut sink, ZIP_MOST, |_, put| {
            while put(&[b'x'; 1000]) {}
            Ok(())
        });
        assert_eq!(got, 30 + "a.log".len(), "only the first file's header was taken");
    }
}
