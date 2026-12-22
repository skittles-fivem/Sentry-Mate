//! Live stats for a Stream Deck: a read-only link with its own token, made by an admin in Settings: Integrations.
//!
//! - `GET /api/v1/integrations/stream-deck` (admin): whether a link is on, when it was made, its cars, the pin a new
//!   link carries and the stats.
//! - `POST /api/v1/integrations/stream-deck` `{ cars, confirm_password, code? }` (admin, the password again): a new
//!   link for those cars. Its token is answered once (`201`, not cached) and only its SHA-256 is kept; an older link
//!   stops working at once. Audited (`stream-deck-link-made`).
//! - `DELETE /api/v1/integrations/stream-deck` (admin): the link is turned off (`stream-deck-link-off`).
//! - `GET /api/v1/integrations/stream-deck/plugin` (admin): the plugin, a `.streamDeckPlugin` file
//!   (`stream-deck-plugin-downloaded`).
//! - `GET /api/v1/deck/now[/<stat>]` with the link's token (`Authorization: Bearer`, or `?token=`), no sign-in: the
//!   values as JSON, or one as plain text with its unit.
//! - `GET /api/v1/deck/wall-connector[/<connector>[/<stat>]]` with the same token: the live readings of the Wall
//!   Connectors on the link ([`wall_connector`]: one that names cars, all of them the link's, or one that names none when
//!   the link's cars are every car that exists: a sold car left out when the link's maker is, now, an admin who sees
//!   every car).
//!
//! - `GET /api/v1/deck/live` with the same token (and `car=`, the units, as `deck/now`): a stream of `deck/now`'s
//!   answers (`text/event-stream`, event `now`), one each time a stat's text changes, or the way it is shown does (its
//!   age's words, a value older than 2 minutes, `stale`), at most every
//!   [`LIVE_GAP_MS`]: while the car's live feed streams (its frames, in memory only), as soon as a frame changes a
//!   value; else as its Now changes. Counts once against [`PER_MINUTE`]; ends after [`LIVE_STREAM_S`] (event
//!   `again`: the plugin opens the next at once), or when the deck link stops working (event `gone`). At most
//!   [`LIVE_STREAMS`] are open at once (`429` for one more, the token checked first), and one whose reader takes
//!   nothing for 15 s is ended, so its place is free again.
//!
//! While a car's live feed streams ([`super::live_link`]), its values are put over the Now by the Now's own rules
//! ([`engine::query::now::with_live`], for [`engine::Options::live_now_fresh_ms`] after its newest frame, 15 s, the
//! Overview's window too: the feed goes quiet for seconds while it still streams, [`live_of`]), and the answer says `live: true`. A feed turned
//! off is not live from then on, at once (one whose upload token is revoked, or whose car is gone, after the window). A live stream of
//! answers looks again every [`LIVE_RECHECK_MS`] while its last answer was live, so the keys go back to the Now's
//! values once the car's stream stops, and every [`LIVE_AGE_MS`] while it was not, so a value that stops coming ages
//! on the keys (dimmed after 2 minutes, not LIVE, its foot) with no frame to carry its age.
//!
//! The token opens these routes and nothing else (the guard reads no session here, and no other route reads this
//! token).
//!
//! - `GET /api/v1/deck/now?after_ms=<at_ms>&wait=<s>`: the same, but while the car's values are no newer than
//!   `after_ms` (the last answer's `at_ms`) the answer waits up to `wait` seconds ([`MAX_WAIT_S`] at most) for its
//!   next live values, so a deck shows new data as soon as the server has it without asking every second. Only
//!   values newer than `after_ms` end the wait; they are answered [`WATCH_GAP_MS`] after the request came at the
//!   soonest (values that come meanwhile go with them), and the request counts once against its own
//!   [`WATCH_PER_MINUTE`], not [`PER_MINUTE`]. Such a request is never answered from the kept answers: it listens for
//!   the car's next values first and then reads the engine's values as they are, so a value that came between the
//!   deck's last answer and this request is answered at once, not one update late.
//!
//! Each stat carries its own `at_ms` (when the car said that value; null without one), so a deck can tell a value
//! that stopped coming from the rest of the car's values.
//!
//! The token is scoped to the cars the admin picked: an answer never names another car, not even its id. A `car=`
//! that is not one of the link's cars answers as one that does not exist (`404 no_such_car`). The values are the
//! car's Now ([`engine::query::now::now_view`]), worked out at most every [`CACHE_MS`] for a request that does not
//! wait; no position is in them.
//! Wrong tokens are counted per address ([`WRONG_FREE`] in [`WRONG_WINDOW_MS`], then `429`); the right token is never
//! refused for them, and it may ask [`PER_MINUTE`] times a minute. HTTPS only, like every route (the guard's
//! `https_only`); the link's `pin` is the SHA-256 of the server's own certificate, which the plugin checks before
//! it sends the token.

pub mod plugin;
pub mod stats;
pub mod wall_connector;

use crate::ctx::{Admin, Viewer};
use crate::units::{Distance, Pressure, Range, Temperature};
use crate::{ApiError, ApiResult, AppState, Conn, JsonBody, Params, ids};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use engine::Engine;
use model::CarId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use vault::Vault;

/// Where the token is read (below `/api/v1`): the route and everything under it.
pub const READ_PATH: &str = "/deck/now";
/// The live stream of the answers, read with the same token.
pub const LIVE_PATH: &str = "/deck/live";
/// A live stream looks at the car, and sends an answer, at most this often (ms): a key is redrawn twenty times a second
/// at most, and the work of one stream (its answer worked out again) is at most twenty a second however fast the car's
/// frames come.
pub const LIVE_GAP_MS: u64 = 50;
/// A live stream is ended after this (s): the plugin opens the next at once.
pub const LIVE_STREAM_S: u64 = 600;
/// Live streams open at once, at most, for the whole server: a computer's plugin opens one for all its car keys.
/// Together they work out at most this many times what one may ([`LIVE_GAP_MS`]).
pub const LIVE_STREAMS: usize = 16;
/// How long (s) a request for one more live stream than that is told to wait.
const LIVE_FULL_S: u64 = 5;
/// A comment line on a quiet live stream this often (s), so nothing in between closes it; and how long a frame waits
/// for a reader that takes none before the stream is ended.
const LIVE_KEEP_S: u64 = 15;
/// While a live stream's last answer was live, it looks again this often (ms) with no frame or Now to wake it: the
/// car's stream may have stopped.
pub const LIVE_RECHECK_MS: u64 = 1_000;
/// While a live stream's last answer was not live, it looks again this often (ms) with no frame or Now to wake it: a
/// value that stopped coming grows older, and a key is dimmed (and its foot changes) as it passes its ages.
pub const LIVE_AGE_MS: u64 = 5_000;

/// How long a live stream waits (ms) for a frame or Now before it looks again.
fn recheck_ms(live: bool) -> u64 {
    if live { LIVE_RECHECK_MS } else { LIVE_AGE_MS }
}

/// The Wall Connector readings' route, read with the same token.
pub use wall_connector::READ_PATH as WALL_CONNECTOR_PATH;
/// An answer is worked out at most this often (every key of a deck asks every few seconds).
pub const CACHE_MS: u64 = 3_000;
/// Values older than this are `stale` (the car is off, or out of reach).
pub const STALE_S: u64 = 300;
/// The right token may ask this many times a minute (the `deck/now` and `deck/wall-connector` routes together): twice
/// what the plugin asks at its fastest, a car's request and a Wall Connector's once a second each (120 a minute), so a
/// key press, a retry and the key settings' own asks never meet the limit.
pub const PER_MINUTE: u32 = 240;
/// Wrong tokens from one address in [`WRONG_WINDOW_MS`] before it gets `429` for the rest of the window.
pub const WRONG_FREE: u32 = 20;
pub const WRONG_WINDOW_MS: u64 = 10 * 60_000;
/// The longest a request with `wait` waits for newer values (s): below the plugin's 8 s timeout.
pub const MAX_WAIT_S: u64 = 6;
/// A waiting request that newer values end is answered no sooner than this after it came (ms): a deck that asks
/// again after each answer makes at most one request in this time, and values that come in a burst are answered
/// together.
pub const WATCH_GAP_MS: u64 = 250;
/// The right token may make this many waiting requests a minute (their own budget, beside [`PER_MINUTE`]): two decks
/// asking again after each answer at the fastest [`WATCH_GAP_MS`] allows.
pub const WATCH_PER_MINUTE: u32 = 2 * (60_000 / WATCH_GAP_MS) as u32;
/// A token starts with this (so a leaked one is recognisable).
pub const TOKEN_PREFIX: &str = "smd_";

const FILE: &str = "stream-deck.sealed";
const LABEL: &str = "web/stream-deck";
const TARGET: &str = "stream-deck:link";

/// The link as it is kept: the token's SHA-256 only, its cars, when it was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Link {
    /// SHA-256 of the token, hex.
    token_sha256: String,
    /// Car ids (`c1`).
    cars: Vec<String>,
    made_ms: u64,
    made_by: String,
}

#[derive(Default)]
struct Mem {
    /// `None` until read from the file.
    link: Option<Option<Link>>,
    /// `<car>|<units>` -> (when, the answer for that car).
    cache: HashMap<String, (u64, Value)>,
    /// Per car, (when, its Now as worked out then, and its charge history once a live answer needed it): the live
    /// values go over it on every answer.
    views: HashMap<CarId, View>,
    /// Wrong tokens per address: (count, window start).
    wrong: HashMap<IpAddr, (u32, u64)>,
    /// The right token's requests this minute: (count, minute start).
    used: (u32, u64),
    /// The right token's waiting requests this minute: (count, minute start).
    watched: (u32, u64),
}

/// What a request counts against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Budget {
    /// [`PER_MINUTE`].
    Plain,
    /// A waiting request: [`WATCH_PER_MINUTE`].
    Watch,
    /// Nothing: a waiting request's second answer (the same request).
    Not,
}

/// A car's Now kept for [`CACHE_MS`] ([`Mem::views`]).
#[derive(Clone)]
struct View {
    at: u64,
    view: engine::query::now::NowView,
    history: Option<engine::query::now::ChargeHistory>,
}

/// The link's state: the sealed file, and in memory the answers of the last few seconds and the counters.
pub struct Deck {
    path: PathBuf,
    vault: Arc<Vault>,
    mem: Mutex<Mem>,
    /// The places of the live streams ([`LIVE_STREAMS`]). Beside `mem`, which a new link starts again: a stream of the
    /// old link keeps its place until it has ended.
    live: Arc<Semaphore>,
}

impl Deck {
    pub fn open(dir: &std::path::Path, vault: Arc<Vault>) -> Deck {
        let live = Arc::new(Semaphore::new(LIVE_STREAMS));
        Deck { path: dir.join(FILE), vault, mem: Mutex::new(Mem::default()), live }
    }

    fn mem(&self) -> std::sync::MutexGuard<'_, Mem> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The link (read from its file the first time). Blocking.
    fn link(&self) -> ApiResult<Option<Link>> {
        let mut m = self.mem();
        if let Some(l) = &m.link {
            return Ok(l.clone());
        }
        let l = match self.vault.read_file(&self.path, LABEL)? {
            None => None,
            Some(raw) => Some(serde_json::from_slice(&raw).map_err(|e| ApiError::server(format!("stream deck: {e}")))?),
        };
        m.link = Some(l.clone());
        Ok(l)
    }

    /// Keeps `link` (or removes it), and forgets every answer and counter of the old one. Blocking.
    fn set(&self, link: Option<Link>) -> ApiResult<()> {
        let mut m = self.mem();
        match &link {
            Some(l) => self.vault.write_file(&self.path, LABEL, &serde_json::to_vec(l)?)?,
            None => match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            },
        }
        *m = Mem { link: Some(link), ..Mem::default() };
        Ok(())
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/integrations/stream-deck", get(view).post(make).delete(off))
        .route("/api/v1/integrations/stream-deck/plugin", get(download))
        .route("/api/v1/deck/now", get(now_all))
        .route("/api/v1/deck/now/{stat}", get(now_one))
        .route("/api/v1/deck/live", get(live_stream))
        .route("/api/v1/deck/wall-connector", get(wall_connector::list))
        .route("/api/v1/deck/wall-connector/{connector}", get(wall_connector::one))
        .route("/api/v1/deck/wall-connector/{connector}/{stat}", get(wall_connector::one_stat))
}

fn sha256_hex(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

fn new_token() -> ApiResult<String> {
    use base64::Engine as _;
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| ApiError::server(format!("random bytes: {e}")))?;
    Ok(format!("{TOKEN_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)))
}

/// The pin a link carries: `cert:<SHA-256 of the server's certificate, hex>`; `None` when it is not known.
pub fn pin(app: &AppState) -> Option<String> {
    let (_, sha) = super::certificate::running(app)?;
    Some(format!("cert:{}", sha.replace(':', "").to_lowercase()))
}

/// A car's own name (`None` without one). Blocking.
fn own_name(app: &AppState, car: CarId) -> Option<String> {
    let e = app.service::<Engine>().ok()?;
    e.db().car(car).ok().flatten().map(|c| c.name).filter(|n| !n.trim().is_empty())
}

/// The link's cars that still exist.
fn cars_of(app: &AppState, l: &Link) -> Vec<CarId> {
    l.cars.iter().filter_map(|c| ids::parse_car(c)).filter(|c| app.car_exists(*c)).collect()
}

/// Whether the account that made the link, as it is now, is an admin who sees every car: the account of that name
/// exists, was there when the link was made (a later one of the same name is another's), is an admin and is not
/// limited to some cars. Gone, unknown, demoted, or limited to some cars: not (a link of theirs does not read what
/// they cannot see now).
fn made_by_every_car_admin(app: &AppState, l: &Link) -> bool {
    app.accounts.account_named(&l.made_by).is_some_and(|a| maker_sees_every_car(&a, l.made_ms))
}

/// [`made_by_every_car_admin`] of the maker's account `a` and the time the link was made.
fn maker_sees_every_car(a: &accounts::AccountView, made_ms: u64) -> bool {
    a.role == accounts::Role::Admin && a.cars.is_none() && a.created_ms <= made_ms
}

const EVERY_CAR: &str = "Only an admin who sees every car can make a new Stream Deck link, or turn it off, while it reads a car \
     they do not see.";

/// Whether `v` may know of link `l` whole and change it: an admin who sees every car each one, an admin of some cars
/// one whose cars (those that still exist) are all theirs.
fn theirs(app: &AppState, v: &Viewer, l: &Link) -> bool {
    v.sees_every_car() || cars_of(app, l).into_iter().all(|c| v.sees(c))
}

/// Whether the account that made the link may no longer read its cars itself: removed, no longer an admin, or given
/// other cars. The link goes on working (a household's deck is never cut off by itself): the page and a notice say it,
/// and an admin turns it off or makes a new one.
fn maker_gone(app: &AppState, l: &Link) -> bool {
    let Some(a) = crate::accounts_admin::maker_now(app, &l.made_by, l.made_ms) else { return true };
    a.cars.is_some()
        && app.accounts.car_access(a.id).is_ok_and(|seen| cars_of(app, l).into_iter().any(|c| !seen.allows(c)))
}

/// Whether `v` may be told the link's maker by name: an admin of some cars only an account they may know of.
fn maker_told(app: &AppState, v: &Viewer, l: &Link) -> bool {
    if v.sees_every_car() {
        return true;
    }
    let cars = app.accounts.account_named(&l.made_by).and_then(|a| app.accounts.car_access(a.id).ok());
    cars.is_some_and(|c| crate::accounts_admin::account_seen(v, &c))
}

/// The link, when the account `a` made it and it still works though they may no longer read its cars ([`maker_gone`]),
/// as an account's answer lists it; only for an admin who may change it.
pub(crate) fn left_by(app: &AppState, v: &Viewer, a: &accounts::AccountView) -> Option<Value> {
    let made = |l: &Link| l.made_by == a.name && a.created_ms <= l.made_ms;
    let l = app.deck.link().ok().flatten().filter(|l| made(l) && theirs(app, v, l))?;
    maker_gone(app, &l).then(|| json!({ "kind": "stream_deck", "id": null, "name": "Stream Deck link", "car": null }))
}

/// A notice while a link is on whose maker may no longer read its cars ([`maker_gone`]), for an admin who may turn it
/// off. Blocking.
pub(crate) fn notices(app: &AppState, v: &Viewer) -> Option<super::notices::Notice> {
    let l = app.deck.link().ok().flatten().filter(|l| theirs(app, v, l) && maker_gone(app, l))?;
    let by = maker_told(app, v, &l).then_some(l.made_by.as_str());
    let who = by.map(|n| format!(" ({n})")).unwrap_or_default();
    Some(super::notices::Notice {
        code: "stream_deck_maker_gone",
        level: "warning",
        message: format!(
            "The Stream Deck link still works, but the account that made it{who} may no longer see its cars. Make a \
             new link if your deck uses it, or turn it off."
        ),
        since_ms: None,
        fix_link: Some("/settings/integrations#stream-deck".into()),
        detail: Some(json!({ "made_by": by, "made_ms": l.made_ms })),
    })
}

/// The settings page's view of the link for `v`: only the link's cars they see, and when it reads another car, not
/// when or by whom it was made (the link is another admin's) and `changeable` false. Blocking.
fn answer(app: &AppState, v: &Viewer, l: Option<&Link>) -> Value {
    let whole = l.is_none_or(|l| theirs(app, v, l));
    let cars: Vec<Value> = l
        .map(|l| {
            cars_of(app, l)
                .into_iter()
                .filter(|c| v.sees(*c))
                .map(|c| json!({ "id": ids::car(c), "name": own_name(app, c) }))
                .collect()
        })
        .unwrap_or_default();
    let zip = plugin::zip();
    json!({
        "enabled": l.is_some(),
        "made_ms": l.filter(|_| whole).map(|l| l.made_ms),
        "made_by": l.filter(|l| whole && maker_told(app, v, l)).map(|l| l.made_by.as_str()),
        "maker_gone": l.filter(|_| whole).map(|l| maker_gone(app, l)),
        "changeable": whole,
        "cars": cars,
        "pin": pin(app),
        "path": format!("/api/v1{READ_PATH}"),
        "stats": stats::list(),
        "plugin": {
            "file": plugin::FILE_NAME,
            "version": plugin::version(),
            "bytes": zip.len(),
            "sha256": hex::encode(Sha256::digest(&zip)),
        },
    })
}

/// `GET /integrations/stream-deck`.
async fn view(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    app.blocking(move |app| {
        let l = app.deck.link()?;
        Ok(Json(answer(app, &v, l.as_ref())))
    })
    .await
}

/// `POST /integrations/stream-deck` `{ cars, confirm_password, code? }` -> `201 { ...the view, token, link_path }`.
async fn make(State(app): State<AppState>, Admin(v): Admin, headers: HeaderMap, body: JsonBody) -> ApiResult<Response> {
    body.only(&["cars", "confirm_password", "code"])?;
    let cars = match body.cars_checked(&app, &v, "cars")? {
        Some(Some(list)) if !list.is_empty() => list,
        Some(None) => {
            return Err(ApiError::invalid("cars", "Pick the cars one by one: a link is for those cars only."));
        }
        _ => return Err(ApiError::invalid("cars", "Pick at least one car.")),
    };
    // the password again: this token reads the cars' values without signing in
    let password = crate::accounts_admin::confirm_password(Some(&body), &headers)?;
    let code = crate::accounts_admin::confirm_code(Some(&body), &headers)?;
    let v2 = v.clone();
    app.blocking(move |app| Ok(app.accounts.confirm(v2.signed_in(), &password, code.as_deref())?)).await?;
    let token = new_token()?;
    let link = Link {
        token_sha256: sha256_hex(&token),
        cars: cars.iter().map(|c| ids::car(*c)).collect(),
        made_ms: app.now(),
        made_by: v.name().to_string(),
    };
    let v2 = v.clone();
    let (was_on, names, mut out) = app
        .blocking(move |app| {
            let was = app.deck.link()?;
            if was.as_ref().is_some_and(|l| !theirs(app, &v2, l)) {
                v2.every_car(EVERY_CAR)?;
            }
            app.deck.set(Some(link.clone()))?;
            let names: Vec<String> = cars.iter().map(|c| app.car_name(*c)).collect();
            Ok((was.is_some(), names, answer(app, &v2, Some(&link))))
        })
        .await?;
    let summary = format!(
        "Made a Stream Deck link for {}{}.",
        names.join(", "),
        if was_on { " (a new token: the older link stops working)" } else { "" }
    );
    v.audit(&app, "stream-deck-link-made", Some(TARGET), &summary).await?;
    let mut q = format!("/api/v1{READ_PATH}?token={token}");
    if let Some(p) = out["pin"].as_str() {
        q.push_str(&format!("&pin={p}"));
    }
    out["token"] = json!(token);
    out["link_path"] = json!(q);
    let mut res = (StatusCode::CREATED, Json(out)).into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}

/// `DELETE /integrations/stream-deck`: the link off (`404 no_link` when there is none).
async fn off(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    let v2 = v.clone();
    let had = app
        .blocking(move |app| {
            let Some(l) = app.deck.link()? else { return Ok(false) };
            if !theirs(app, &v2, &l) {
                v2.every_car(EVERY_CAR)?;
            }
            app.deck.set(None)?;
            Ok(true)
        })
        .await?;
    if !had {
        return Err(no_link());
    }
    v.audit(&app, "stream-deck-link-off", Some(TARGET), "Turned the Stream Deck link off: its token no longer works.")
        .await?;
    let v2 = v.clone();
    let out = app.blocking(move |app| Ok(answer(app, &v2, None))).await?;
    Ok(Json(out))
}

/// `GET /integrations/stream-deck/plugin`: the `.streamDeckPlugin` file.
async fn download(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Response> {
    let zip = plugin::zip();
    let short: String = hex::encode(Sha256::digest(&zip)).chars().take(12).collect();
    v.audit(
        &app,
        "stream-deck-plugin-downloaded",
        Some("stream-deck:plugin"),
        &format!("Downloaded the Stream Deck plugin {} (SHA-256 {short}…).", plugin::version().unwrap_or_default()),
    )
    .await?;
    let mut res = zip.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(d) = HeaderValue::from_str(&format!("attachment; filename=\"{}\"", plugin::FILE_NAME)) {
        h.insert(header::CONTENT_DISPOSITION, d);
    }
    Ok(res)
}

fn no_link() -> ApiError {
    ApiError::new(404, "no_link", "There is no Stream Deck link: an admin makes one in Settings: Integrations.")
}

fn bad_token() -> ApiError {
    ApiError::new(
        401,
        "bad_token",
        "The Stream Deck link's token is missing or wrong, or the link was turned off: paste the whole link again, or ask an admin for a new one.",
    )
}

/// The token of a request: `Authorization: Bearer`, else `?token=`.
fn token_of(headers: &HeaderMap, p: &Params) -> Option<String> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    bearer.or_else(|| p.get("token").map(|t| t.trim().to_string()).filter(|t| !t.is_empty()))
}

/// The units asked for: `units=km|mi` (all three), each of `distance`, `temperature`, `pressure`, `range` on its
/// own; the server's defaults for the rest.
fn choice(app: &AppState, p: &Params) -> ApiResult<stats::Choice> {
    let d = app.defaults();
    let mut c = stats::Choice { units: d.units, range: d.range };
    let pick = |name: &str, allowed: &[&str]| -> ApiResult<Option<String>> {
        match p.get(name) {
            None | Some("") => Ok(None),
            Some(v) if allowed.contains(&v) => Ok(Some(v.to_string())),
            Some(_) => Err(ApiError::bad_input(name, &format!("Must be one of {}.", allowed.join(", ")))),
        }
    };
    match pick("units", &["km", "mi"])?.as_deref() {
        Some("km") => {
            c.units =
                crate::units::Units { distance: Distance::Km, temperature: Temperature::C, pressure: Pressure::Bar }
        }
        Some(_) => {
            c.units =
                crate::units::Units { distance: Distance::Mi, temperature: Temperature::F, pressure: Pressure::Psi }
        }
        None => {}
    }
    if let Some(v) = pick("distance", crate::units::DISTANCE)? {
        c.units.distance = if v == "km" { Distance::Km } else { Distance::Mi };
    }
    if let Some(v) = pick("temperature", crate::units::TEMPERATURE)? {
        c.units.temperature = if v == "c" { Temperature::C } else { Temperature::F };
    }
    if let Some(v) = pick("pressure", crate::units::PRESSURE)? {
        c.units.pressure = if v == "bar" { Pressure::Bar } else { Pressure::Psi };
    }
    if let Some(v) = pick("range", &[crate::units::RANGE, crate::units::RANGE_ALSO].concat())? {
        c.range = Range::parse(&v).unwrap_or_default();
    }
    Ok(c)
}

/// Whether a counter's window of `ms` that began at `start` still runs. One that began later than now does not: the
/// server's clock was set back since, and it would run for as long as the clock moved.
fn running(start: u64, now: u64, ms: u64) -> bool {
    now.checked_sub(start).is_some_and(|d| d < ms)
}

/// Whether an answer worked out at `at` is one of the last [`CACHE_MS`]. One from later than now is not (see
/// [`running`]).
fn still_kept(at: u64, now: u64) -> bool {
    now.checked_sub(at).is_some_and(|d| d <= CACHE_MS)
}

/// Addresses the wrong-token counter keeps at most.
const WRONG_MAX: usize = 10_000;

/// Counts a wrong token from `addr`: `Err(seconds to wait)` once it had [`WRONG_FREE`] in its window. A new address
/// past [`WRONG_MAX`] first drops the ended windows, and when all are still running, every one (as the guard's rate
/// limit does): the map never grows past the cap, and the sweep runs only for a new address.
fn strike(wrong: &mut HashMap<IpAddr, (u32, u64)>, addr: IpAddr, now: u64) -> Result<(), u64> {
    if !wrong.contains_key(&addr) && wrong.len() >= WRONG_MAX {
        wrong.retain(|_, (_, at)| running(*at, now, WRONG_WINDOW_MS));
        if wrong.len() >= WRONG_MAX {
            wrong.clear();
        }
    }
    let e = wrong.entry(addr).or_insert((0, now));
    if !running(e.1, now, WRONG_WINDOW_MS) {
        *e = (0, now);
    }
    if e.0 >= WRONG_FREE {
        return Err((e.1 + WRONG_WINDOW_MS).saturating_sub(now).div_ceil(1000).max(1));
    }
    e.0 += 1;
    Ok(())
}

/// Counts one request against a budget of `limit` a minute: `Err(seconds to wait)` once the minute's are used.
fn spend(used: &mut (u32, u64), limit: u32, now: u64) -> Result<(), u64> {
    if !running(used.1, now, 60_000) {
        *used = (0, now);
    }
    if used.0 >= limit {
        return Err((used.1 + 60_000).saturating_sub(now).div_ceil(1000).max(1));
    }
    used.0 += 1;
    Ok(())
}

/// Checks the token (and the counters), under the lock; `budget`: what the request counts against. With no link every
/// token is a wrong one, counted and answered as one, so a stranger can't tell whether there is a link. Blocking.
fn admit(app: &AppState, ip: IpAddr, token: Option<&str>, budget: Budget) -> ApiResult<Link> {
    let link = app.deck.link()?;
    if link.is_none() && budget == Budget::Not {
        // (a request whose token was right when it came, looked at again: its link was turned off since)
        return Err(no_link());
    }
    let addr = crate::policy::address_key(ip);
    let right = link.filter(|link| {
        token.is_some_and(|t| {
            let want = hex::decode(&link.token_sha256).unwrap_or_default();
            let got = Sha256::digest(t.as_bytes());
            want.len() == got.len() && bool::from(got.as_slice().ct_eq(&want))
        })
    });
    let mut m = app.deck.mem();
    // (read under the lock: a request never counts at a time before the one counted last, but after a clock set back)
    let now = app.now();
    let Some(link) = right else {
        if let Err(wait) = strike(&mut m.wrong, addr, now) {
            return Err(ApiError::throttled(wait));
        }
        return Err(bad_token());
    };
    let spent = match budget {
        Budget::Not => Ok(()),
        Budget::Plain => spend(&mut m.used, PER_MINUTE, now),
        Budget::Watch => spend(&mut m.watched, WATCH_PER_MINUTE, now),
    };
    spent.map_err(ApiError::throttled)?;
    Ok(link)
}

/// The car's live view while its values stand in for the Now's: its newest frame arrived in the last `fresh_ms`
/// ([`engine::Options::live_now_fresh_ms`], the Overview's window too, by the live view's own clock) and its live
/// stream is on (`on`, asked only then: a stream turned off is not LIVE for the frames it sent before).
pub fn live_of(
    view: Option<engine::live_can::LiveCanNow>,
    fresh_ms: u64,
    on: impl FnOnce() -> bool,
) -> Option<engine::live_can::LiveCanNow> {
    view.filter(|l| l.age_ms <= fresh_ms).filter(|_| on())
}

/// A car's answer (from the last [`CACHE_MS`] when `cached`, else worked out from the engine's values as they are
/// now, and kept; while its live feed streams, its Now (from the last [`CACHE_MS`] when `cached`) with the live
/// values over it, every time). Blocking.
fn car_answer(app: &AppState, car: CarId, c: stats::Choice, cached: bool) -> ApiResult<Value> {
    let key = format!("{}|{}", ids::car(car), c.key());
    let now = app.now();
    let e = app.service::<Engine>()?;
    let live =
        live_of(e.live_can_now(car), e.options().live_now_fresh_ms, || app.live_streams.stream_on(&ids::car(car)));
    if cached
        && live.is_none()
        && let Some((at, v)) = app.deck.mem().cache.get(&key)
        && still_kept(*at, now)
    {
        return Ok(v.clone());
    }
    // (a request that is not answered from the kept answers does not take the kept Now either)
    let kept = if cached { app.deck.mem().views.get(&car).filter(|k| still_kept(k.at, now)).cloned() } else { None };
    // (the car's store read as a Now on the live stream reads it, never waiting long for work that holds it; what a
    // read held so gave, what it gave before or nothing, is never kept as the car's view nor its answer)
    let mut held = false;
    let mut kept = match kept {
        Some(k) => k,
        None => {
            let (view, behind) = engine::query::now::now_view_live(&e, car).map_err(super::now::failed)?;
            held |= behind;
            let k = View { at: now, view, history: None };
            let mut m = app.deck.mem();
            // (by the time now: another request may have kept one since this one began)
            let t = app.now();
            m.views.retain(|_, k| still_kept(k.at, t));
            if !behind {
                m.views.insert(car, k.clone());
            }
            k
        }
    };
    if let Some(l) = &live {
        // (the charge's history only while the car charges: the figures are worked out again from the live values)
        let charging = l.sample.charging.or(l.charging_held) == Some(true) || kept.view.state == "charging";
        if charging && kept.history.is_none() {
            let (h, behind) =
                engine::query::now::charge_history_live(&e, car, &kept.view, now).map_err(super::now::failed)?;
            held |= behind;
            kept.history = Some(h);
            if !behind && let Some(m) = app.deck.mem().views.get_mut(&car) {
                m.history.clone_from(&kept.history);
            }
        }
        engine::query::now::with_live(&mut kept.view, l, kept.history.as_ref(), now);
    }
    let view = kept.view;
    let age = view.at_ms.map(|at| now.saturating_sub(at) / 1000);
    let v = json!({
        "car": { "id": ids::car(car), "name": own_name(app, car) },
        "at_ms": view.at_ms,
        "age_s": age,
        "stale": age.is_none_or(|a| a > STALE_S),
        "units": c.json(),
        "live": live.is_some(),
        "stats": stats::of(&view, c, now),
    });
    if live.is_some() || held {
        return Ok(v);
    }
    let mut m = app.deck.mem();
    if m.cache.len() >= 64 {
        let t = app.now();
        m.cache.retain(|_, (at, _)| still_kept(*at, t));
    }
    m.cache.insert(key, (now, v.clone()));
    Ok(v)
}

/// The answer for a request: its car (`car=` one of the link's, by id or name), else the link's car with the newest
/// values. Blocking.
fn now_answer(app: &AppState, ip: IpAddr, token: Option<String>, p: &Params) -> ApiResult<Value> {
    answer_counted(app, ip, token, p, Budget::Plain, true)
}

/// [`now_answer`]; `budget`: as [`admit`]'s; `cached`: as [`car_answer`]'s.
fn answer_counted(
    app: &AppState,
    ip: IpAddr,
    token: Option<String>,
    p: &Params,
    budget: Budget,
    cached: bool,
) -> ApiResult<Value> {
    let link = admit(app, ip, token.as_deref(), budget)?;
    let c = choice(app, p)?;
    let mine = cars_of(app, &link);
    let cars: Vec<CarId> = match p.get("car").map(str::trim).filter(|s| !s.is_empty()) {
        None => mine,
        Some(want) => {
            let w = want.to_lowercase();
            // only the link's own cars are looked at: any other answers as no car at all
            let hit = mine
                .into_iter()
                .find(|car| ids::car(*car) == w || own_name(app, *car).is_some_and(|n| n.trim().to_lowercase() == w));
            vec![hit.ok_or_else(ApiError::no_such_car)?]
        }
    };
    let mut best: Option<Value> = None;
    for car in cars {
        let a = car_answer(app, car, c, cached)?;
        let newer = |b: &Value| a["at_ms"].as_u64().unwrap_or(0) > b["at_ms"].as_u64().unwrap_or(0);
        if best.as_ref().is_none_or(newer) {
            best = Some(a);
        }
    }
    best.ok_or_else(ApiError::no_such_car)
}

/// `GET /deck/now`: every stat as JSON.
async fn now_all(
    State(app): State<AppState>,
    Extension(conn): Extension<Conn>,
    headers: HeaderMap,
    p: Params,
) -> ApiResult<Response> {
    let token = token_of(&headers, &p);
    let v = answer_when_newer(&app, conn.ip, token, p).await?;
    Ok(Json(v).into_response())
}

/// `after_ms` and `wait` of a request that waits for newer values (`None`: it answers at once).
fn wait_of(p: &Params) -> Option<(u64, u64)> {
    let after = p.get("after_ms")?.trim().parse::<u64>().ok()?;
    let wait = p.get("wait")?.trim().parse::<u64>().ok()?.min(MAX_WAIT_S);
    (wait > 0).then_some((after, wait))
}

/// The kept answers of `car` dropped (its newer values are wanted; other cars' stay).
fn forget(app: &AppState, car: CarId) {
    let mine = format!("{}|", ids::car(car));
    let mut m = app.deck.mem();
    // (and its kept Now with it)
    m.cache.retain(|k, _| !k.starts_with(&mine));
    m.views.remove(&car);
}

/// The answer's `at_ms` (0 without one).
fn at_of(v: &Value) -> u64 {
    v["at_ms"].as_u64().unwrap_or(0)
}

/// [`now_answer`], waiting (when asked: [`wait_of`]) for values of the answer's car newer than the asker has: once
/// the engine's live values of that car (never another car's) are newer than `after_ms`, or the wait's end, it
/// answers again. A Now of the car with values no newer (sent again, a state word that changed, values beside the
/// newest) goes on waiting. Newer values are answered [`WATCH_GAP_MS`] after the request came at the soonest, and
/// the request counts once against [`WATCH_PER_MINUTE`].
///
/// A waiting request listens for the car's next values before it reads any, and its first answer is the engine's
/// values as they are then, never a kept answer: a Now that came between the asker's last answer and this request
/// (which a kept answer of the last [`CACHE_MS`] would not have) is answered at once, and one that comes while the
/// first answer is worked out wakes the wait.
async fn answer_when_newer(app: &AppState, ip: IpAddr, token: Option<String>, p: Params) -> ApiResult<Value> {
    let began = tokio::time::Instant::now();
    let Some((after, secs)) = wait_of(&p) else {
        return app.blocking_reads(move |app| now_answer(app, ip, token, &p)).await;
    };
    let mut rx = app.service::<Engine>().ok().map(|e| e.subscribe());
    let (t, q) = (token.clone(), p.clone());
    // (the deck's Now only reads, as the live Now does: it holds no writer and answers while the history stops,
    // [`AppState::blocking_reads`])
    let v = app.blocking_reads(move |app| answer_counted(app, ip, t, &q, Budget::Watch, false)).await?;
    let Some(rx) = rx.as_mut() else { return Ok(v) };
    let Some(car) = v["car"]["id"].as_str().and_then(ids::parse_car) else { return Ok(v) };
    let until = began + std::time::Duration::from_secs(secs);
    if at_of(&v) <= after {
        loop {
            match tokio::time::timeout_at(until, rx.recv()).await {
                // (a Now of the Overview's live values alone: the deck reads the stream itself)
                Ok(Ok(engine::Event::Now { car: c, now, shown_only: false, .. }))
                    if c == car && now.at_ms.unwrap_or(0) > after =>
                {
                    break;
                }
                // (some missed: newer values may be among them)
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    if at_of(&fresh(app, ip, token.clone(), p.clone(), car).await?) > after {
                        break;
                    }
                }
                Ok(Ok(_)) => {}
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => return Ok(v),
                // the wait is over: the values as they are now (their ages moved on)
                Err(_) => return fresh(app, ip, token, p, car).await,
            }
        }
    }
    // newer values: answered WATCH_GAP_MS after the request came at the soonest, with any that came meanwhile
    tokio::time::sleep_until((began + std::time::Duration::from_millis(WATCH_GAP_MS)).min(until)).await;
    fresh(app, ip, token, p, car).await
}

/// The car's answer as its values are now, not the kept one: the token checked again, not counted again.
async fn fresh(app: &AppState, ip: IpAddr, token: Option<String>, p: Params, car: CarId) -> ApiResult<Value> {
    app.blocking_reads(move |app| {
        forget(app, car);
        answer_counted(app, ip, token, &p, Budget::Not, false)
    })
    .await
}

/// One car of the link's answer, the token checked again (not counted): for a live stream's next answer.
/// Blocking.
fn car_again(app: &AppState, ip: IpAddr, token: Option<&str>, p: &Params, car: CarId) -> ApiResult<Value> {
    let link = admit(app, ip, token, Budget::Not)?;
    if !cars_of(app, &link).contains(&car) {
        return Err(ApiError::no_such_car());
    }
    car_answer(app, car, choice(app, p)?, true)
}

/// The body of a live stream: frames from its task.
struct Frames(tokio::sync::mpsc::Receiver<axum::body::Bytes>);

impl futures_core::Stream for Frames {
    type Item = Result<axum::body::Bytes, std::convert::Infallible>;
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx).map(|o| o.map(Ok))
    }
}

/// How old a key's value may be before the plugin draws the key dimmed with its age (s): the plugin's `OLD_S`.
const OLD_S: u64 = 120;

/// What a key's foot says of a value `sec` seconds old: the plugin's `age()`.
fn age_foot(sec: Option<u64>) -> String {
    let round = |s: u64, per: f64| (s as f64 / per).round() as u64;
    match sec {
        None => String::new(),
        Some(s) if s < 90 => "now".into(),
        Some(s) if s < 5_400 => format!("{} min ago", round(s, 60.0)),
        Some(s) if s < 172_800 => format!("{} h ago", round(s, 3_600.0)),
        Some(s) => format!("{} d ago", round(s, 86_400.0)),
    }
}

/// What the keys show of an answer, as a value that is the same while they would be drawn the same: the answer's
/// `stale` and `live`, and for each stat its text, whether it is older than [`OLD_S`] (dimmed, and not LIVE), and its
/// foot (`LIVE`, `now`, `3 min ago`, ...). A value that changes within the same text and age redraws nothing, and a
/// value that stops coming (the same text, an age that grows) changes its foot, its dimming and its LIVE as it ages.
fn faces(v: &Value) -> Value {
    let (age, at) = (v["age_s"].as_u64(), v["at_ms"].as_u64());
    let (live, stale) = (v["live"] == true, v["stale"] == true);
    let Some(m) = v["stats"].as_object() else { return Value::Null };
    let stats = m.iter().map(|(k, s)| {
        // (a stat's own age by the server's clock: the answer's, and how much older the stat's own time is than the
        // answer's newest value, as the plugin counts it)
        let own = age.map(|a| match (s["at_ms"].as_u64(), at) {
            (Some(sa), Some(da)) => a + (da.saturating_sub(sa) as f64 / 1000.0).round() as u64,
            _ => a,
        });
        let old = own.is_some_and(|o| o > OLD_S);
        let foot = if live && !stale && !old { "LIVE".to_string() } else { age_foot(if old { own } else { age }) };
        (k.clone(), json!([s["text"], old, foot]))
    });
    json!({ "live": live, "stale": stale, "stats": Value::Object(stats.collect()) })
}

fn event(name: &str, data: &Value) -> axum::body::Bytes {
    axum::body::Bytes::from(format!("event: {name}\ndata: {data}\n\n"))
}

/// Hands a frame to a live stream's body. `false`: the stream is over, its body gone or its reader taking nothing for
/// [`LIVE_KEEP_S`].
async fn pass_on(tx: &tokio::sync::mpsc::Sender<axum::body::Bytes>, frame: axum::body::Bytes) -> bool {
    let wait = std::time::Duration::from_secs(LIVE_KEEP_S);
    matches!(tokio::time::timeout(wait, tx.send(frame)).await, Ok(Ok(())))
}

/// `GET /deck/live`: `deck/now`'s answer each time what the keys show of it changes ([`faces`]: a stat's text, its age).
async fn live_stream(
    State(app): State<AppState>,
    Extension(conn): Extension<Conn>,
    headers: HeaderMap,
    p: Params,
) -> ApiResult<Response> {
    let token = token_of(&headers, &p);
    let e = app.service::<Engine>()?;
    // (subscribed before the first answer: a change while it is worked out is not missed)
    let (mut live_rx, mut now_rx) = (e.live_can_subscribe(), e.subscribe());
    let (t, q) = (token.clone(), p.clone());
    let first = app.blocking_reads(move |app| now_answer(app, conn.ip, t, &q)).await?;
    let car = first["car"]["id"].as_str().and_then(ids::parse_car).ok_or_else(ApiError::no_such_car)?;
    // (after the first answer: only the right token is told that the places are taken, or takes one)
    let place = app.deck.live.clone().try_acquire_owned().map_err(|_| ApiError::throttled(LIVE_FULL_S))?;
    let (tx, out) = tokio::sync::mpsc::channel::<axum::body::Bytes>(8);
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        use tokio::time::{Duration, Instant};
        // (given back when this task ends, however it does)
        let _place = place;
        let began = Instant::now();
        let end = began + Duration::from_secs(LIVE_STREAM_S);
        if !pass_on(&tx, event("now", &first)).await {
            return;
        }
        let mut last = faces(&first);
        let mut last_live = first["live"] == true;
        // (when the car was last looked at: a wake with no change in what the keys show also waits for the gap, so a
        // car whose frames come faster than it never makes the stream work out its answer more than 20 times a second)
        let mut looked = Instant::now();
        let mut keep = Instant::now() + Duration::from_secs(LIVE_KEEP_S);
        let mut recheck = Instant::now() + Duration::from_millis(recheck_ms(last_live));
        loop {
            // (woke, and whether by a new Now of the car: then its kept answers are older than it)
            let (woke, newer) = tokio::select! {
                r = live_rx.recv() => match r {
                    Ok(c) => (c == car, false),
                    Err(RecvError::Lagged(_)) => (true, false),
                    Err(RecvError::Closed) => return,
                },
                r = now_rx.recv() => match r {
                    // (the Overview's live values alone: nothing stored changed, the deck reads the stream itself)
                    Ok(engine::Event::Now { shown_only: true, .. }) => (false, false),
                    // (the same Now sent again while long work holds the car's store, once a second: nothing changed)
                    Ok(engine::Event::Now { again: true, .. }) => (false, false),
                    Ok(engine::Event::Now { car: c, .. }) => (c == car, c == car),
                    Ok(_) => (false, false),
                    Err(RecvError::Lagged(_)) => (true, true),
                    Err(RecvError::Closed) => return,
                },
                () = tokio::time::sleep_until(keep.min(end)) => (false, false),
                // (the car's stream may stop while live, and a value ages while it is not: nothing else would wake this)
                () = tokio::time::sleep_until(recheck) => (true, false),
                // (the stream ended: its connection closed, the web port stopped. Seen now, not at the next send up
                // to LIVE_KEEP_S later: the task holds the server's state, its accounts' sessions among it)
                () = tx.closed() => return,
            };
            let now = Instant::now();
            if now >= end {
                pass_on(&tx, event("again", &json!({ "after_s": 0 }))).await;
                return;
            }
            if now >= keep {
                if !pass_on(&tx, axum::body::Bytes::from_static(b": keep\n\n")).await {
                    return;
                }
                keep = now + Duration::from_secs(LIVE_KEEP_S);
            }
            if !woke {
                continue;
            }
            recheck = Instant::now() + Duration::from_millis(recheck_ms(last_live));
            tokio::time::sleep_until(looked + Duration::from_millis(LIVE_GAP_MS)).await;
            let (t, q) = (token.clone(), p.clone());
            let a = app
                .blocking_reads(move |app| {
                    if newer {
                        forget(app, car);
                    }
                    car_again(app, conn.ip, t.as_deref(), &q, car)
                })
                .await;
            looked = Instant::now();
            match a {
                Ok(v) if faces(&v) != last => {
                    last = faces(&v);
                    last_live = v["live"] == true;
                    if !pass_on(&tx, event("now", &v)).await {
                        return;
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    pass_on(&tx, event("gone", &json!({ "code": err.code }))).await;
                    return;
                }
            }
        }
    });
    let mut res = axum::body::Body::from_stream(Frames(out)).into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(res)
}

/// `GET /deck/now/<stat>`: one stat as plain text with its unit (`78%`, `312 km`, `—` without a value).
async fn now_one(
    State(app): State<AppState>,
    Extension(conn): Extension<Conn>,
    Path(stat): Path<String>,
    headers: HeaderMap,
    p: Params,
) -> ApiResult<Response> {
    let stat = stat.strip_suffix(".txt").unwrap_or(&stat).to_string();
    let token = token_of(&headers, &p);
    let text = app
        .blocking_reads(move |app| {
            let v = now_answer(app, conn.ip, token, &p)?;
            if !stats::known(&stat) {
                return Err(ApiError::new(
                    404,
                    "no_such_stat",
                    format!(
                        "There is no such stat. Stats: {}.",
                        stats::STATS.iter().map(|s| s.0).collect::<Vec<_>>().join(", ")
                    ),
                ));
            }
            Ok(v["stats"][&stat]["text"].as_str().unwrap_or("—").to_string())
        })
        .await?;
    let mut res = text.into_response();
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    Ok(res)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// An answer of a car whose newest value is `age` seconds old, with a battery stat of the text `78%` that says
    /// its own time `own_at` (null: none).
    fn answer_aged(age: u64, live: bool, own_at: Option<u64>) -> Value {
        let at = 1_700_000_000_000_u64;
        json!({
            "at_ms": at, "age_s": age, "stale": age > STALE_S, "live": live,
            "stats": {
                "battery": { "text": "78%", "at_ms": at },
                "batteryTemp": { "text": "21.0 °C", "at_ms": own_at },
            },
        })
    }

    #[test]
    fn the_foot_words_are_the_plugins() {
        let words = age_foot;
        assert_eq!(words(None), "");
        assert_eq!((words(Some(0)), words(Some(89))), ("now".to_string(), "now".to_string()));
        assert_eq!(
            (words(Some(90)), words(Some(149)), words(Some(150))),
            ("2 min ago".to_string(), "2 min ago".to_string(), "3 min ago".to_string())
        );
        assert_eq!((words(Some(5_399)), words(Some(5_400))), ("90 min ago".to_string(), "2 h ago".to_string()));
        assert_eq!((words(Some(172_799)), words(Some(172_800))), ("48 h ago".to_string(), "2 d ago".to_string()));
    }

    /// A value that stops coming keeps its text, and its key still changes as it ages: the stream sends a frame when
    /// the foot, the dimming (older than 2 minutes) or `stale` change, not only when a text does.
    #[test]
    fn a_value_that_stops_coming_changes_what_the_keys_show_though_its_text_stays() {
        let at = |age| faces(&answer_aged(age, false, Some(1_700_000_000_000)));
        assert_eq!(at(10), at(60), "the same foot and no dimming: no new frame");
        assert_ne!(at(60), at(95), "the foot goes from `now` to `2 min ago`");
        assert_ne!(at(119), at(121), "dimmed after 2 minutes");
        assert_eq!(at(121), at(140), "the same foot (2 min ago) and still dimmed");
        assert_ne!(at(290), at(310), "stale after 5 minutes");
        // fresh values with the same text bring the foot back (a frame that undims the keys)
        assert_ne!(at(130), at(5));
    }

    /// One stat that stops coming while the car's others go on is dimmed on its own, and the answer being live does not
    /// keep it LIVE.
    #[test]
    fn a_single_stat_that_stops_coming_is_dimmed_and_not_live_on_its_own() {
        let fresh = faces(&answer_aged(1, true, Some(1_700_000_000_000)));
        // the battery temp's own time 200 s before the newest value's
        let behind = faces(&answer_aged(1, true, Some(1_700_000_000_000 - 200_000)));
        assert_ne!(fresh, behind);
        assert_eq!(behind["stats"]["battery"], fresh["stats"]["battery"], "the others are as they were");
        assert_eq!(fresh["stats"]["batteryTemp"][1], false);
        assert_eq!(fresh["stats"]["batteryTemp"][2], "LIVE");
        assert_eq!(behind["stats"]["batteryTemp"][1], true);
        assert_eq!(behind["stats"]["batteryTemp"][2], "3 min ago", "its own age, 201 s");
        // a frame of the answer that is not live
        assert_ne!(faces(&answer_aged(1, true, None)), faces(&answer_aged(1, false, None)));
        // the stat that does not say when has the answer's age
        assert_eq!(faces(&answer_aged(130, false, None))["stats"]["batteryTemp"][1], true);
        assert_eq!(faces(&Value::Null), Value::Null);
    }

    #[test]
    fn tokens_are_long_random_and_marked() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert_ne!(a, b);
        assert!(a.starts_with(TOKEN_PREFIX) && a.len() == TOKEN_PREFIX.len() + 43, "{a}");
        assert_eq!(sha256_hex("x").len(), 64);
    }

    /// A frame waits a while for a slow reader, and not for ever for one that takes nothing: the stream then ends.
    #[tokio::test(start_paused = true)]
    async fn a_live_stream_does_not_wait_for_ever_for_its_reader() {
        let frame = || event("now", &json!({}));
        let wait = std::time::Duration::from_secs(LIVE_KEEP_S);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        assert!(pass_on(&tx, frame()).await, "there is room");
        let began = tokio::time::Instant::now();
        assert!(!pass_on(&tx, frame()).await, "nothing was taken");
        assert_eq!(began.elapsed().as_secs(), LIVE_KEEP_S);
        // one frame taken before the wait is over
        let slow = async {
            tokio::time::sleep(wait / 2).await;
            rx.recv().await
        };
        let (passed, taken) = tokio::join!(pass_on(&tx, frame()), slow);
        assert!(passed && taken.is_some());
        drop(rx);
        let began = tokio::time::Instant::now();
        assert!(!pass_on(&tx, frame()).await, "the reader is gone");
        assert_eq!(began.elapsed().as_secs(), 0, "seen at once");
    }

    #[test]
    fn a_budget_holds_its_limit_a_minute_and_waiting_requests_have_their_own() {
        // a minute that began at 1 s
        let mut used = (0, 1_000);
        for _ in 0..3 {
            assert!(spend(&mut used, 3, 1_000).is_ok());
        }
        assert_eq!(spend(&mut used, 3, 1_000), Err(60));
        assert_eq!(spend(&mut used, 3, 60_999), Err(1));
        assert!(spend(&mut used, 3, 61_000).is_ok(), "a new minute");
    }

    #[test]
    fn a_clock_set_back_starts_the_counters_again_and_drops_the_kept_answers() {
        const T: u64 = 1_790_000_000_000;
        const AHEAD: u64 = T + 3 * 3_600_000;
        // a minute used up while the clock was three hours ahead
        let mut used = (0, 0);
        for _ in 0..3 {
            assert!(spend(&mut used, 3, AHEAD).is_ok());
        }
        assert_eq!(spend(&mut used, 3, AHEAD), Err(60));
        assert!(spend(&mut used, 3, T).is_ok(), "the clock set right: a new minute");
        assert_eq!(used, (1, T));
        // the wrong tokens of an address, the same
        let mut w = HashMap::new();
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        for _ in 0..WRONG_FREE {
            strike(&mut w, a, AHEAD).unwrap();
        }
        assert!(strike(&mut w, a, AHEAD).is_err());
        assert!(strike(&mut w, a, T).is_ok());
        assert_eq!(w[&a], (1, T));
        // and the sweep of a full map drops the windows from then, not the one that runs
        let mut w = HashMap::from([(a, (1, T))]);
        for i in 1..WRONG_MAX as u32 {
            w.insert(IpAddr::V4(std::net::Ipv4Addr::from(i)), (1, AHEAD));
        }
        strike(&mut w, "192.0.2.2".parse().unwrap(), T).unwrap();
        assert_eq!(w.len(), 2);
        // a kept answer: for CACHE_MS, never one from later than now
        assert!(still_kept(T, T) && still_kept(T, T + CACHE_MS));
        assert!(!still_kept(T, T + CACHE_MS + 1));
        assert!(!still_kept(AHEAD, T));
    }

    // a deck asking again after each answer, at the fastest the gap allows, stays within the waiting budget, twice;
    // the gap is short, but bursts still go together
    const _: () = assert!(WATCH_PER_MINUTE as u64 >= 2 * 60_000 / WATCH_GAP_MS);
    const _: () = assert!(WATCH_GAP_MS <= 250 && WATCH_GAP_MS >= 100);
    // the plugin at its fastest (every 1 s) asks for the car and for the Wall Connectors once a second each, 120 a
    // minute, and the plain budget is at least twice that, for key presses, retries and the key settings' asks
    const PLUGIN_FASTEST_PER_MINUTE: u32 = 2 * 60;
    const _: () = assert!(PER_MINUTE >= 2 * PLUGIN_FASTEST_PER_MINUTE);
    // a live stream looks at the car at most 20 times a second (its work per stream is bounded by the gap), and no
    // later than its own recheck
    const _: () = assert!(LIVE_GAP_MS >= 50 && LIVE_GAP_MS <= LIVE_RECHECK_MS);
    const _: () = assert!(1_000 / LIVE_GAP_MS <= 20);

    #[test]
    fn the_wrong_token_counter_stays_within_its_cap() {
        let mut w = HashMap::new();
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        for _ in 0..WRONG_FREE {
            assert!(strike(&mut w, a, 1_000).is_ok());
        }
        assert_eq!(strike(&mut w, a, 1_000), Err(WRONG_WINDOW_MS / 1000));
        assert!(strike(&mut w, a, 1_000 + WRONG_WINDOW_MS).is_ok(), "a new window");
        // a new address per request (a new IPv6 /64 each): never more than the cap
        for i in 0..(WRONG_MAX as u32 * 2) {
            let ip = IpAddr::V6(std::net::Ipv6Addr::new(0x2001, 0xdb8, (i >> 16) as u16, i as u16, 0, 0, 0, 0));
            strike(&mut w, ip, 5_000).unwrap();
            assert!(w.len() <= WRONG_MAX, "{}", w.len());
        }
        // ended windows go first
        let mut w = HashMap::new();
        for i in 0..WRONG_MAX as u32 {
            w.insert(IpAddr::V4(std::net::Ipv4Addr::from(i)), (1, 0));
        }
        strike(&mut w, a, WRONG_WINDOW_MS + 1).unwrap();
        assert_eq!(w.len(), 1);
    }
}
