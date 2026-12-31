//! Who may use which route, checked in one place for every `/api/v1` route before its handler runs.
//!
//! The order: TLS only (`403 https_only`), a request rate per address (`429 throttled`), the CSRF header on every
//! change (`X-Sentry-Mate: 1`, else `403 csrf`; sign-in and setup too), a look at whether the server's data moved away
//! for every change but those of [`OPEN_WHEN_MOVED`] (such a change is counted among the web side's writes from before
//! that look until it is answered, `503 restarting` once the web side stops), on car control's routes no token in
//! place of the session's cookie ([`session_only`], `401 session_only`), the session (`401 not_signed_in`), those
//! changes on a server whose data did move away (`409 moved`: told only to who is signed in, so a stranger gets the
//! answers of any other server; with no account yet, set-up is refused so before the session), an account whose
//! required two-step sign-in is not set up yet reaches only its own pages, the role (`403
//! not_allowed`), and every car the request names: the `{car}` of the path, each car of `cars=`, and `car=`
//! (`404 no_such_car`, the same for a car that doesn't exist and one the account may not see).
//!
//! The rules ([`access`]):
//!
//! - **Public**: `GET`/`POST /setup` (and the setup's move and restore), `POST /session`, `POST /session/two-step`. And
//!   `POST /sentry-usb/logs`, which the Sentry USB in a car signs ([`crate::resources::pi_logs`]).
//! - **Own account** (open even before a required two-step sign-in is set up): `/me` and everything under it,
//!   `DELETE /session`.
//! - **Reading** is for every signed-in account, except [`ADMIN_READS`] (accounts, the audit log, upload tokens,
//!   CAN Bridge keys, `settings/mqtt`, `network`, `system/*`, imports, logs, the two-step rule, `integrations/*`, car control's
//!   pairing).
//! - **Changing** is for admins, except [`WATCH_WRITES`] (saved trips, the places preview, the pack list's own
//!   choice, an account's own car-control steps) and [`CONTROL_WRITES`] (car commands and the ready-by plans, whose handler checks what the
//!   account may do): a route nobody listed is admin-only, so a new route can't forget it.
//!
//! A JSON body on a public route is small and quick ([`public_body`]), and a restore's is read only from a browser that
//! holds the set-up claim: the server keeps a body in memory before its handler can ask who sent it.
//!
//! After the handler, a change that succeeded and that the handler did not record in the audit log itself is
//! recorded as a plain `change` entry (who, from where, "Changed <route words>"): a safety net, every change route
//! writes its own entry (see `audit_codes`).

use crate::ctx::{CarParam, CarsParam, Viewer};
use crate::error::ApiError;
use crate::{AppState, ids};
use axum::extract::{FromRequestParts, MatchedPath, RawPathParams, Request, State};
use axum::http::{HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// The CSRF header every change carries, with the value `1`.
pub const CSRF_HEADER: &str = "x-sentry-mate";
/// The header with the server's clock (epoch ms) on every API answer.
pub const NOW_HEADER: &str = "x-sentry-mate-now-ms";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// No sign-in needed.
    Public,
    /// The signed-in account's own things.
    OwnAccount,
    /// Any signed-in account.
    Signed,
    Admin,
}

/// Reads only an admin may make: route patterns (below `/api/v1`) and everything under them.
pub const ADMIN_READS: &[&str] = &[
    "/accounts",
    "/audit",
    "/two-step-policy",
    "/upload-tokens",
    "/can-keys",
    "/cars/{car}/upload-tokens",
    "/network",
    "/system",
    "/imports",
    "/import-holds",
    "/logs",
    "/cars/{car}/logs",
    "/cars/{car}/app-logs",
    "/cars/{car}/pi-logs",
    "/integrations",
    "/cars/{car}/control/pairing",
];

/// Reads only an admin may make, of exactly these routes (not what is under them).
pub const ADMIN_READS_EXACT: &[&str] = &["/settings/mqtt", "/settings/car-control", "/cars/{car}/removal-preview"];

/// Changes a watch account may make (method, route pattern below `/api/v1`).
pub const WATCH_WRITES: &[(&str, &str)] = &[
    ("POST", "/trips"),
    ("PATCH", "/trips/{trip}"),
    ("DELETE", "/trips/{trip}"),
    ("POST", "/places/preview"),
    ("PUT", "/account/car-control"),
];

/// Car commands and the ready-by plans (method, route pattern below `/api/v1`): for every signed-in account as far as the guard goes; the
/// handler asks [`crate::control::perm::may`].
pub const CONTROL_WRITES: &[(&str, &str)] = &[
    ("POST", "/cars/{car}/commands"),
    ("POST", "/cars/{car}/schedules/commands"),
    ("POST", "/cars/{car}/control/ready"),
    ("PUT", "/cars/{car}/control/ready/{plan}"),
    ("DELETE", "/cars/{car}/control/ready/{plan}"),
];

/// Car control's routes (`p` below `/api/v1`): only a browser's session opens them. A request that brings a token, in
/// `Authorization` or as `?token=`, is refused even with a good cookie beside it, so that no token made for reading
/// ever comes near a command.
pub fn session_only(p: &str) -> bool {
    [
        "/cars/{car}/commands",
        "/cars/{car}/control",
        "/cars/{car}/schedules",
        "/car-control",
        "/settings/car-control",
        "/account/car-control",
        "/accounts/{account}/car-control",
    ]
    .iter()
    .any(|r| under(p, r))
}

/// Whether a request brings a token: an `Authorization` header, or `token` in its query (empty or not).
fn brings_token(parts: &http::request::Parts) -> bool {
    let named = |pair: &str| {
        let name = pair.split('=').next().unwrap_or("");
        percent_encoding::percent_decode_str(name).decode_utf8_lossy().eq_ignore_ascii_case("token")
    };
    parts.headers.contains_key(header::AUTHORIZATION) || parts.uri.query().unwrap_or("").split('&').any(named)
}

fn under(path: &str, rule: &str) -> bool {
    path == rule || path.strip_prefix(rule).is_some_and(|rest| rest.starts_with('/'))
}

/// The Stream Deck link's routes ([`crate::resources::stream_deck`]): no sign-in, their own read-only token, and no
/// session read either (a browser's cookie gives them nothing more). `p` is below `/api/v1`.
pub fn token_route(p: &str) -> bool {
    under(p, crate::resources::stream_deck::READ_PATH)
        || under(p, crate::resources::stream_deck::LIVE_PATH)
        || under(p, crate::resources::stream_deck::WALL_CONNECTOR_PATH)
}

/// The rule of a route (its pattern, as axum matched it, e.g. `/api/v1/cars/{car}/drives`).
pub fn access(method: &Method, pattern: &str) -> Access {
    let p = pattern.strip_prefix("/api/v1").unwrap_or(pattern);
    let m = method.as_str();
    let read = method == Method::GET || method == Method::HEAD;
    let public = matches!((m, p), ("GET" | "HEAD" | "POST", "/setup") | ("POST", "/session" | "/session/two-step"))
        || under(p, "/setup/move")
        || under(p, "/setup/restore")
        || matches!(p, "/setup/claim" | "/setup/fresh" | "/setup/job")
        || under(p, "/setup/move-here")
        || token_route(p)
        || (method == Method::POST && pattern == PI_LOGS_ROUTE);
    if public {
        return Access::Public;
    }
    if under(p, "/me") || (method == Method::DELETE && p == "/session") {
        return Access::OwnAccount;
    }
    if read {
        if ADMIN_READS.iter().any(|r| under(p, r)) || ADMIN_READS_EXACT.contains(&p) {
            return Access::Admin;
        }
        return Access::Signed;
    }
    let signed = WATCH_WRITES.iter().chain(CONTROL_WRITES).any(|(wm, wp)| *wm == m && *wp == p);
    if signed { Access::Signed } else { Access::Admin }
}

/// The changes a server whose data moved away still takes (route patterns below `/api/v1`, and what is under them):
/// the move itself (cancel, undo), export files, showing the recovery key and saying it is saved, signing in and out,
/// and the person's own sessions and preferences. Every other change answers `409 moved` to who is signed in, and to
/// anyone else what it answers on any server ([`guard`]).
pub const OPEN_WHEN_MOVED: &[&str] = &[
    "/system/move",
    "/system/exports",
    "/system/recovery-key/show",
    "/system/recovery-key/saved",
    "/session",
    "/me/sessions",
    "/me/preferences",
];

fn open_when_moved(pattern: &str) -> bool {
    let p = pattern.strip_prefix("/api/v1").unwrap_or(pattern);
    OPEN_WHEN_MOVED.iter().any(|r| under(p, r))
}

fn moved_answer() -> Response {
    let why = "This server's data moved to another server: it takes no changes. Reading still works. To use it again: \
               Settings, Server, Undo the move.";
    ApiError::conflict("moved", why).into_response()
}

fn is_change(m: &Method) -> bool {
    !matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// The session token of a request's cookies.
pub fn session_token(headers: &http::HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(accounts::token_from_cookies)
        .map(str::to_string)
}

/// "Firefox on Windows", from a User-Agent, for the list of signed-in devices.
pub fn device(headers: &http::HeaderMap) -> String {
    let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("");
    let browser = if ua.contains("Firefox/") {
        "Firefox"
    } else if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("Chrome/") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else {
        "Browser"
    };
    let os = if ua.contains("Windows") {
        " on Windows"
    } else if ua.contains("iPhone") || ua.contains("iPad") {
        " on iOS"
    } else if ua.contains("Android") {
        " on Android"
    } else if ua.contains("Mac OS X") {
        " on macOS"
    } else if ua.contains("Linux") {
        " on Linux"
    } else {
        ""
    };
    format!("{browser}{os}")
}

/// `res`, with the cookie of a session that no longer counts cleared; but not when it sets a new session's (signing in
/// with an expired cookie): the browser goes by the last one, and would drop the new session.
fn with_clear_cookie(mut res: Response) -> Response {
    let ours = |v: &HeaderValue| v.to_str().is_ok_and(|v| v.split('=').next() == Some(accounts::COOKIE));
    if res.headers().get_all(header::SET_COOKIE).iter().any(ours) {
        return res;
    }
    if let Ok(v) = HeaderValue::from_str(&accounts::clear_cookie()) {
        res.headers_mut().append(header::SET_COOKIE, v);
    }
    res
}

/// The routes that take an upload's chunks (`PATCH`). A chunk that was stored gives back the request it took from
/// its address's rate: an upload sends one request per chunk (about 1 MB), so on a fast network a big file would
/// otherwise empty the bucket after its first few hundred MB and go on at the rate's pace, a chunk at a time, every
/// refused chunk sent again in full. What a chunk costs the server is bounded already (one at a time per upload, and
/// only an admin's upload or a restore whose recovery key was checked gets one stored); a refused chunk, or any other
/// request, still counts.
pub const UPLOAD_CHUNK_ROUTES: [&str; 2] = ["/api/v1/imports/{import}", "/api/v1/setup/restore"];

/// The logs a car's Sentry USB sends: open without a session, as the upload is signed by the key that was paired. The
/// route reads its own body, with limits of its own ([`crate::resources::pi_logs`]; [`public_body`]'s are for JSON), and
/// no session: a browser's cookie gives it nothing more. A long time without a network leaves it many uploads to send,
/// so one that was taken gives back the request it took from its address's rate, as a chunk does: each Pi has a rate of
/// its own there.
pub const PI_LOGS_ROUTE: &str = "/api/v1/sentry-usb/logs";

fn stored_chunk(method: &Method, pattern: &str, res: &Response) -> bool {
    method == Method::PATCH && res.status().is_success() && UPLOAD_CHUNK_ROUTES.contains(&pattern)
}

/// The start of a restore: its body holds the export file's first 64 KiB.
const RESTORE_ROUTE: &str = "/api/v1/setup/restore";
/// A JSON body on a route open without a session, at most. A sign-in needs the most of them: a password of 1,024 bytes
/// takes 6 KB when every character is written `\uXXXX`.
pub const PUBLIC_BODY: usize = 16 << 10;
/// The same for the start of a restore (64 KiB in base64, a recovery key, a name and a password).
pub const RESTORE_BODY: usize = 128 << 10;
/// Such a small body arrives within this (or within [`crate::Builder::body_timeout`] when that is shorter).
pub const PUBLIC_BODY_TIMEOUT: Duration = Duration::from_secs(10);

/// How large a JSON body, and how long on its way, a route open without a session takes (`within`: what a signed-in
/// route gives). Such a body is kept in memory before anything is known of who sends it, so many at once must stay
/// small.
pub fn public_body(pattern: &str, within: Duration) -> (usize, Duration) {
    if pattern == RESTORE_ROUTE { (RESTORE_BODY, within) } else { (PUBLIC_BODY, within.min(PUBLIC_BODY_TIMEOUT)) }
}

/// The guard every `/api/v1` route runs behind (see the module's notes).
pub async fn guard(State(app): State<AppState>, req: Request, next: Next) -> Response {
    let (mut parts, body) = req.into_parts();
    parts.extensions.insert(crate::ctx::BodyTimeout(app.body_timeout));
    let Some(conn) = parts.extensions.get::<crate::Conn>().copied().filter(|c| c.tls) else {
        return ApiError::new(403, "https_only", "Use HTTPS: this server only answers over TLS.").into_response();
    };
    if let Err(wait) = app.rate.check(conn.ip, Instant::now()) {
        return ApiError::throttled(wait).into_response();
    }
    let pattern = parts.extensions.get::<MatchedPath>().map(|m| m.as_str().to_string()).unwrap_or_default();
    let method = parts.method.clone();
    let rule = access(&method, &pattern);
    if rule == Access::Public {
        let (limit, within) = public_body(&pattern, app.body_timeout);
        parts.extensions.insert(crate::ctx::BodyLimit(limit));
        parts.extensions.insert(crate::ctx::BodyTimeout(within));
    }
    if is_change(&method) && parts.headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok()) != Some("1") {
        return ApiError::csrf().into_response();
    }
    // (the Sentry USB's logs take their place, and look at the move, once the upload is read and known to be the Pi's: a
    // stranger's slow body must not hold up a stop)
    let pi_logs = method == Method::POST && pattern == PI_LOGS_ROUTE;
    // A change takes its place among the web side's writes before the look at the move, and keeps it until it is
    // answered: the move's end waits for the writes under way before the new server looks a last time, so a change is
    // either refused below or still comes along. (Only counted: it waits for nothing, and nothing but a move's end or
    // a stop waits for it.)
    let mut moved = false;
    let _write = if is_change(&method) && !open_when_moved(&pattern) && !pi_logs {
        let place = match app.web_write() {
            Ok(w) => Some(w),
            Err(e) => return e.into_response(),
        };
        moved = crate::moving::site(&app).is_ok_and(|s| moving::old::is_moved(&s.data));
        place
    } else {
        None
    };
    // (with an account, the set-up's own routes refuse every request before they write: `409 setup_done`, as anywhere)
    if moved && rule == Access::Public && app.accounts.needs_setup() {
        return moved_answer();
    }
    if session_only(pattern.strip_prefix("/api/v1").unwrap_or(&pattern)) && brings_token(&parts) {
        return ApiError::new(
            401,
            "session_only",
            "Car control takes no token: sign in to Sentry Mate in a browser and use it there.",
        )
        .into_response();
    }
    // the start of a restore: the claim before its body is read (the handler asks again; without a move side there is
    // no claim, and the handler says so)
    if method == Method::POST && pattern == RESTORE_ROUTE {
        let headers = parts.headers.clone();
        let held = app.blocking_writes(move |app| match crate::moving::site(app) {
            Ok(s) => crate::moving::claimed(app, &s, &headers).map(|_| ()),
            Err(_) => Ok(()),
        });
        if let Err(e) = held.await {
            return e.into_response();
        }
    }
    if pi_logs {
        let res = next.run(Request::from_parts(parts, body)).await;
        if res.status().is_success() {
            app.rate.give_back(conn.ip);
        }
        return res;
    }
    // the Stream Deck link: its own token, checked by its routes; a session cookie is not read (nor its car checks)
    if token_route(pattern.strip_prefix("/api/v1").unwrap_or(&pattern)) {
        return next.run(Request::from_parts(parts, body)).await;
    }
    let token = session_token(&parts.headers);
    let mut viewer = None;
    let mut stale_cookie = false;
    if let Some(token) = token {
        // (a use of the session is written to its journal, which a server whose data moved away leaves alone. Looked
        // at from memory there, never on the disk)
        let weak = app.downgrade();
        app.accounts.no_last_seen_while(move || weak.upgrade().is_some_and(|app| crate::moving::data_moved(&app)));
        let client = conn.client(&device(&parts.headers));
        let t = Zeroizing::new(token);
        let t2 = t.clone();
        match app.blocking_writes(move |app| Ok(app.accounts.authenticate(&t2, &client))).await {
            Ok(Ok(signed)) => {
                if let Some(slot) = parts.extensions.get::<crate::server::ConnSlot>() {
                    slot.signed_in();
                }
                viewer = Some(Viewer::new(signed, t));
            }
            Ok(Err(accounts::Error::TwoStepRequired)) if rule != Access::Public => {
                return with_clear_cookie(ApiError::from(accounts::Error::TwoStepRequired).into_response());
            }
            Ok(Err(e)) if e.status() >= 500 => return ApiError::from(e).into_response(),
            Ok(Err(_)) => stale_cookie = true,
            Err(e) => return e.into_response(),
        }
    }
    let Some(v) = viewer else {
        let res = if rule == Access::Public {
            next.run(Request::from_parts(parts, body)).await
        } else {
            ApiError::not_signed_in().into_response()
        };
        if stored_chunk(&method, &pattern, &res) {
            app.rate.give_back(conn.ip);
        }
        return if stale_cookie { with_clear_cookie(res) } else { res };
    };
    // (after the session: only who is signed in is told that the data moved)
    if moved {
        return moved_answer();
    }
    if v.two_step_setup_only() && !matches!(rule, Access::Public | Access::OwnAccount) {
        return ApiError::new(403, "two_step_setup", "Set up two-step sign-in for your account first.").into_response();
    }
    if rule == Access::Admin && !v.is_admin() {
        return ApiError::admin_only().into_response();
    }
    // every car the request names
    let mut named_car = None;
    if let Ok(raw) = RawPathParams::from_request_parts(&mut parts, &()).await {
        for (name, value) in raw.iter() {
            if name == "car" {
                match ids::parse_car(value).filter(|c| v.sees_existing(&app, *c)) {
                    Some(c) => {
                        named_car = Some(c);
                        parts.extensions.insert(CarParam(c));
                    }
                    None => return ApiError::no_such_car().into_response(),
                }
            }
        }
    }
    let q = match crate::Params::parse(parts.uri.path(), parts.uri.query(), None) {
        Ok(q) => q,
        Err(e) => return e.into_response(),
    };
    let mut named: Option<Vec<model::CarId>> = None;
    for key in ["cars", "car"] {
        let Some(text) = q.get(key) else { continue };
        if key == "cars" && text == "all" {
            continue;
        }
        if key == "cars" && text == "current" {
            // (which cars are sold is the handler's to read; cars that `car=` names go before the word)
            parts.extensions.insert(CarsParam::Current);
            continue;
        }
        for part in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match ids::parse_car(part).filter(|c| v.sees_existing(&app, *c)) {
                Some(c) => named.get_or_insert_with(Vec::new).push(c),
                None => return ApiError::no_such_car().into_response(),
            }
        }
    }
    if let Some(mut list) = named {
        list.sort_unstable();
        list.dedup();
        parts.extensions.insert(CarsParam::Named(list));
    }
    parts.extensions.insert(v.clone());
    let res = next.run(Request::from_parts(parts, body)).await;
    if stored_chunk(&method, &pattern, &res) {
        app.rate.give_back(conn.ip);
    }
    if is_change(&method) && res.status().is_success() && !v.audited() {
        v.mark_audited();
        // a safety net: every change route writes its own entry (tests/audit_log.rs), so this is a route that forgot
        // to; it still says what changed in words, never the method and the path
        tracing::warn!("web: {method} {pattern} changed something without an audit entry of its own");
        let summary = crate::audit_codes::guard_summary(&pattern);
        let target = named_car.map(|c| crate::ctx::target("car", Some(c), ""));
        if let Err(e) = v.audit(&app, "change", target.as_deref(), &summary).await {
            tracing::error!("web: the audit log could not record {summary}: {e}");
        }
    }
    res
}

/// `GET /robots.txt`: no search engine reads this server.
pub async fn robots() -> Response {
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], "User-agent: *\nDisallow: /\n").into_response()
}

/// Headers on every answer: no sniffing, no framing, no search engine's list, no referrer (pack files set
/// their own: [`crate::packs::referrer_policy`]), HSTS, and on API answers no caching, a CSP that allows nothing,
/// and the server's clock; on every answer the build of the UI packs ([`crate::packs::Packs::build`]).
pub async fn headers(State(app): State<AppState>, req: Request, next: Next) -> Response {
    let api = req.uri().path().starts_with("/api/");
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    let mut set = |name: &'static str, value: &str| {
        if !h.contains_key(name)
            && let Ok(v) = HeaderValue::from_str(value)
        {
            h.insert(name, v);
        }
    };
    set("x-content-type-options", "nosniff");
    set("x-frame-options", "DENY");
    set("referrer-policy", "no-referrer");
    set("x-robots-tag", "noindex, nofollow");
    set("strict-transport-security", "max-age=31536000");
    set("cross-origin-opener-policy", "same-origin");
    set("cross-origin-resource-policy", "same-origin");
    set("permissions-policy", "camera=(), microphone=(), geolocation=(), payment=(), usb=()");
    set(crate::packs::BUILD_HEADER, app.packs.build());
    if api {
        set("cache-control", "no-store");
        set("content-security-policy", "default-src 'none'; frame-ancestors 'none'");
        set(NOW_HEADER, &app.now().to_string());
    } else {
        set("content-security-policy", "default-src 'none'; frame-ancestors 'none'");
    }
    res
}

/// `405 method_not_allowed` in the one error shape (axum adds `Allow`).
pub async fn method_not_allowed() -> Response {
    ApiError::new(405, "method_not_allowed", "This address does not answer that method.").into_response()
}

/// What counts as one address for the rate and the connection limits: an IPv4 address, or an IPv6 /64 (one
/// subscriber's network: its hosts are free to pick any address in it).
pub fn address_key(ip: IpAddr) -> IpAddr {
    match accounts::net::canonical(ip) {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

/// A request rate per address (an IPv6 /64 counts as one): a bucket of `burst` requests that fills at
/// `per_minute`. At most [`RateLimit::MAX_TRACKED`] addresses are remembered (full buckets are forgotten first).
pub struct RateLimit {
    per_s: f64,
    burst: f64,
    buckets: Mutex<HashMap<IpAddr, (f64, Instant)>>,
}

impl RateLimit {
    pub const MAX_TRACKED: usize = 100_000;

    pub fn new(per_minute: u32) -> RateLimit {
        let per_s = f64::from(per_minute) / 60.0;
        RateLimit { per_s, burst: (f64::from(per_minute) / 5.0).max(20.0), buckets: Mutex::new(HashMap::new()) }
    }

    fn key(ip: IpAddr) -> IpAddr {
        address_key(ip)
    }

    /// Takes one request; `Err(seconds to wait)` when the bucket is empty.
    pub fn check(&self, ip: IpAddr, now: Instant) -> Result<(), u64> {
        let mut b = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        if b.len() >= Self::MAX_TRACKED {
            let (per_s, burst) = (self.per_s, self.burst);
            b.retain(|_, (tokens, at)| *tokens + now.duration_since(*at).as_secs_f64() * per_s < burst);
            if b.len() >= Self::MAX_TRACKED {
                b.clear();
            }
        }
        let e = b.entry(Self::key(ip)).or_insert((self.burst, now));
        let tokens = (e.0 + now.duration_since(e.1).as_secs_f64() * self.per_s).min(self.burst);
        if tokens < 1.0 {
            e.0 = tokens;
            e.1 = now;
            return Err(((1.0 - tokens) / self.per_s).ceil().max(1.0) as u64);
        }
        *e = (tokens - 1.0, now);
        Ok(())
    }

    /// Gives back the request [`RateLimit::check`] took (for a request that should not count, see
    /// [`UPLOAD_CHUNK_ROUTES`]); never more than a full bucket.
    pub fn give_back(&self, ip: IpAddr) {
        let mut b = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = b.get_mut(&Self::key(ip)) {
            e.0 = (e.0 + 1.0).min(self.burst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        use Access::*;
        let g = Method::GET;
        let post = Method::POST;
        assert_eq!(access(&g, "/api/v1/setup"), Public);
        assert_eq!(access(&post, "/api/v1/session"), Public);
        assert_eq!(access(&Method::DELETE, "/api/v1/session"), OwnAccount);
        assert_eq!(access(&Method::PATCH, "/api/v1/me/preferences"), OwnAccount);
        assert_eq!(access(&g, "/api/v1/cars/{car}/drives"), Signed);
        assert_eq!(access(&g, "/api/v1/accounts/{account}"), Admin);
        // (a rule covers whole path parts: the CAN logs' does not cover the SMO app's)
        for p in
            ["/app-logs", "/app-logs/summary", "/app-logs/file", "/logs", "/pi-logs", "/pi-logs/lines", "/pi-logs/zip"]
        {
            assert_eq!(access(&g, &format!("/api/v1/cars/{{car}}{p}")), Admin, "{p}");
        }
        assert_eq!(access(&Method::DELETE, "/api/v1/cars/{car}/app-logs"), Admin);
        // removing a car, what its dialog reads first, and how far it is
        assert_eq!(access(&Method::DELETE, "/api/v1/cars/{car}"), Admin);
        assert_eq!(access(&g, "/api/v1/cars/{car}/removal-preview"), Admin);
        assert_eq!(access(&g, "/api/v1/system/car-removals"), Admin);
        assert_eq!(access(&g, "/api/v1/cars/{car}"), Signed);
        assert_eq!(access(&g, "/api/v1/cars/{car}/link"), Signed, "signal and times: for whoever sees the car");
        assert_eq!(access(&Method::DELETE, "/api/v1/cars/{car}/pi-logs"), Admin);
        assert_eq!(access(&post, "/api/v1/cars/{car}/pi-logs/ask"), Admin);
        // what a Sentry USB sends is signed; no other method of it, and nothing under it, is open
        assert_eq!(access(&post, PI_LOGS_ROUTE), Public);
        assert_eq!(access(&g, PI_LOGS_ROUTE), Signed);
        assert_eq!(access(&post, "/api/v1/sentry-usb/logs/more"), Admin);
        assert_eq!(access(&g, "/api/v1/settings/mqtt"), Admin);
        assert_eq!(access(&g, "/api/v1/settings/mqtt/status"), Signed);
        assert_eq!(access(&g, "/api/v1/cars/{car}/upload-tokens/{token}"), Admin);
        assert_eq!(access(&g, "/api/v1/accountsx"), Signed);
        assert_eq!(access(&post, "/api/v1/trips"), Signed);
        assert_eq!(access(&Method::PUT, "/api/v1/cars/{car}/drives/{drive}/purpose"), Admin);
        assert_eq!(access(&post, "/api/v1/anything-new"), Admin);
        assert_eq!(access(&post, "/api/v1/setup/restore"), Public);
        // the Stream Deck link: its own token; making it and the plugin are an admin's
        assert_eq!(access(&g, "/api/v1/deck/now"), Public);
        assert_eq!(access(&g, "/api/v1/deck/now/{stat}"), Public);
        assert_eq!(access(&g, "/api/v1/deck/nowhere"), Signed);
        assert_eq!(access(&g, "/api/v1/deck/live"), Public);
        assert_eq!(access(&g, "/api/v1/deck/wall-connector"), Public);
        assert_eq!(access(&g, "/api/v1/deck/wall-connector/{connector}"), Public);
        assert_eq!(access(&g, "/api/v1/deck/wall-connector/{connector}/{stat}"), Public);
        assert_eq!(access(&g, "/api/v1/deck/wall-connectors"), Signed);
        assert_eq!(access(&g, "/api/v1/deck"), Signed);
        assert_eq!(access(&g, "/api/v1/integrations/stream-deck"), Admin);
        assert_eq!(access(&g, "/api/v1/integrations/stream-deck/plugin"), Admin);
        assert_eq!(access(&post, "/api/v1/integrations/stream-deck"), Admin);
        assert_eq!(access(&g, "/api/v1/cars/{car}/control/pairing"), Admin);
        assert_eq!(access(&Method::DELETE, "/api/v1/cars/{car}/control/pairing"), Admin);
        // car control: the commands' own handler says who may; the settings, grants and switches are an admin's
        for (m, p) in CONTROL_WRITES {
            assert!(!WATCH_WRITES.contains(&(*m, *p)) && !token_route(p) && session_only(p), "{p}");
            assert_eq!(access(&m.parse().unwrap(), &format!("/api/v1{p}")), Signed);
        }
        assert_eq!(access(&g, "/api/v1/settings/car-control"), Admin);
        assert_eq!(access(&Method::PUT, "/api/v1/settings/car-control"), Admin);
        assert_eq!(access(&g, "/api/v1/accounts/{account}/car-control"), Admin);
        assert_eq!(access(&Method::PUT, "/api/v1/accounts/{account}/car-control"), Admin);
        assert_eq!(access(&post, "/api/v1/car-control/off"), Admin);
        assert_eq!(access(&post, "/api/v1/cars/{car}/control/off"), Admin);
        assert_eq!(access(&g, "/api/v1/account/car-control"), Signed);
        assert_eq!(access(&Method::PUT, "/api/v1/account/car-control"), Signed);
    }

    #[test]
    fn car_control_takes_no_token() {
        for p in ["/cars/{car}/control/pairing", "/cars/{car}/control", "/cars/{car}/schedules", "/car-control/off"] {
            assert!(session_only(p) && !token_route(p), "{p}");
        }
        for p in ["/cars/{car}", "/cars/{car}/controls", "/accounts/{account}", "/settings/mqtt", "/deck/now"] {
            assert!(!session_only(p), "{p}");
        }
        let brings = |uri: &str, auth: bool| {
            let mut r = http::Request::builder().uri(uri);
            if auth {
                r = r.header(header::AUTHORIZATION, "Bearer x");
            }
            brings_token(&r.body(()).unwrap().into_parts().0)
        };
        assert!(brings("/x", true) && brings("/x?token=a", false) && brings("/x?a=1&token", false));
        assert!(brings("/x?%74oken=a", false) && brings("/x?Token=", false));
        assert!(!brings("/x", false) && !brings("/x?tokens=1&a=token", false));
    }

    #[test]
    fn rate_limit_refills() {
        let r = RateLimit::new(60);
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let t = Instant::now();
        for _ in 0..20 {
            r.check(ip, t).unwrap();
        }
        assert!(r.check(ip, t).is_err());
        assert!(r.check(ip, t + Duration::from_secs(2)).is_ok());
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2::ffff".parse().unwrap();
        for _ in 0..20 {
            r.check(a, t).unwrap();
        }
        assert!(r.check(b, t).is_err(), "one /64 is one address");
    }
}
