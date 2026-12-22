//! `GET /sw.js`: the service worker every pack registers (the script is [`sw.js`](sw.js), embedded here).
//!
//! It is served by the server itself, not by a pack, so its scope is the whole site (`/`) and an uploaded pack
//! cannot change it. `no-cache` with an `ETag` (`304` when unchanged): the browser checks it for updates on every
//! load. The same CSP as the pack files (never naming a tile server). Brotli or gzip when the request accepts it.
//!
//! What the worker keeps: the page (`index.html`) in `sm-shell-v2`, answered at once and checked again behind (the
//! network first for a full load past the cache, `?_fresh=`, and when the kept page is of another build than an
//! answer said the server runs, `X-Sentry-Mate-Build`; such a kept page is replaced by the page the server sends
//! now); the files under
//! `/_v/<version>/` in `sm-assets-v2`, cache first (they never change; only answers the server sends `immutable`
//! are kept, never an older version's address answered with the current file; after an update a file kept of the
//! older version is used again only when the server answers its tag with `304`); the last JSON answer of
//! each API `GET` in the worker's memory only, for a page that asks for it (`X-Sentry-Mate-Stale-Ok: 1`) or when
//! offline. Signing out or in, a change of preferences (but for `last_car` alone) or packs, and any `401` clear what
//! it keeps.
//!
//! A navigation always ends in an answer: the network's, the kept page, or a short page of the worker's own (never
//! a failed `respondWith`, which a browser shows as "This site can't be reached" with no way past the worker). When
//! the worker's own request for a navigation fails with no page kept, it drops its caches and unregisters itself,
//! and its page loads the address again past it; with a page kept, offline, the kept page is drawn. A worker whose
//! own requests fail while the page reaches `/health` past it (the page checks once it is drawn,
//! ui/shared/offline.js) lets go of the site the same way, and the page registers no worker for a day.
//! [`reset`] (`GET /sw-reset`) drops the copy from the server's side, with `Clear-Site-Data`.

use crate::packs::{self, compress};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

/// The script.
pub const SCRIPT: &str = include_str!("sw.js");

struct Copies {
    etag: String,
    br: Option<Vec<u8>>,
    gz: Option<Vec<u8>>,
}

static COPIES: LazyLock<Copies> = LazyLock::new(|| {
    let raw = SCRIPT.as_bytes();
    let etag = format!("\"sw-{}\"", hex::encode(&Sha256::digest(raw)[..12]));
    let br = compress::brotli(raw, 11);
    let gz = compress::gzip(raw, 9);
    Copies {
        etag,
        br: compress::worth(raw.len(), br.len()).then_some(br),
        gz: compress::worth(raw.len(), gz.len()).then_some(gz),
    }
});

/// `GET /sw.js`.
pub async fn script(headers: HeaderMap) -> Response {
    let c = &*COPIES;
    let (br, gz) = packs::Encoding::accepted(&headers);
    let (name, body): (Option<&'static str>, &[u8]) = match (&c.br, &c.gz) {
        (Some(b), _) if br => (Some("br"), b),
        (_, Some(g)) if gz => (Some("gzip"), g),
        _ => (None, SCRIPT.as_bytes()),
    };
    // each encoding is its own representation, with its own tag
    let etag = match name {
        Some(e) => format!("{}.{e}\"", c.etag.trim_end_matches('"')),
        None => c.etag.clone(),
    };
    let fresh = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim().trim_start_matches("W/") == etag || t.trim() == "*"));
    let mut res = if fresh { StatusCode::NOT_MODIFIED.into_response() } else { body.to_vec().into_response() };
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8"));
    if let Some(e) = name {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(e));
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // (the worker never fetches from another site, and anyone may read this answer: no tile server is named in it)
    if let Ok(v) = HeaderValue::from_str(&packs::csp(&[])) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static(packs::referrer_policy(&[])));
    res
}

/// The address of the reset: `GET /sw-reset` (the worker lets it through to the network, `RESET` in sw.js).
pub const RESET: &str = "/sw-reset";

/// What the reset asks the browser to drop: the HTTP cache and the site's storage (Cache Storage, the service
/// worker's registration, `localStorage`). Not `"cookies"`: the session stays, so nobody is signed out by it.
pub const CLEAR_SITE_DATA: &str = "\"cache\", \"storage\"";

/// `GET /sw-reset`: this browser's copy of the site is dropped (`Clear-Site-Data`, [`CLEAR_SITE_DATA`]) and the
/// page goes home. For a phone whose service worker could not reach the server: a worker of this build lets it
/// through and lets go of the site itself as well. An older worker (before this reset) answers it from its kept
/// page unless the load asks the network first (`/sw-reset?_fresh=1`), and even then only when that worker's own
/// request reaches the server: none of this can reach an older worker whose requests fail (its page load ends in
/// "This site can't be reached", and the browser's check for a new `/sw.js` fails the same way). There only
/// clearing the site's data in the browser's settings helps. `no-store`: no worker keeps it as the page.
pub async fn reset() -> Response {
    let body = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
        <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
        <meta http-equiv=\"refresh\" content=\"1; url=/\"><title>Sentry Mate</title></head>\
        <body><p>This browser\u{2019}s offline copy of Sentry Mate was dropped. You stay signed in.</p>\
        <p><a href=\"/\">Open Sentry Mate</a></p></body></html>";
    let mut res = body.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::HeaderName::from_static("clear-site-data"), HeaderValue::from_static(CLEAR_SITE_DATA));
    res
}
