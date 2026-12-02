#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used, clippy::result_large_err)]
//! `GET /sw.js` (web::sw): the service worker every pack registers, served by the server itself at the root.
//! Made-up data only.

use std::io::Read as _;
use web::testkit::TestServer;

#[tokio::test]
async fn the_service_worker_is_served_at_the_root_and_checked_every_time() {
    let s = TestServer::start(&[]).await;
    let mut c = s.client();
    let sw = c.get("/sw.js").await;
    assert_eq!(sw.status, 200);
    assert_eq!(sw.header("content-type"), Some("text/javascript; charset=utf-8"));
    assert_eq!(sw.header("cache-control"), Some("no-cache"), "the browser checks it for updates");
    assert_eq!(sw.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(sw.header("content-security-policy"), Some(web::packs::csp(&[]).as_str()), "as the pack files");
    assert_eq!(sw.text(), web::sw::SCRIPT);
    let etag = sw.header("etag").unwrap().to_string();

    let again = c.request("GET", "/sw.js", None, &[("If-None-Match", &etag)]).await;
    assert_eq!(again.status, 304);
    assert!(again.body.is_empty());

    let br = c.request("GET", "/sw.js", None, &[("Accept-Encoding", "br")]).await;
    assert_eq!(br.header("content-encoding"), Some("br"));
    assert_ne!(br.header("etag"), Some(etag.as_str()), "each encoding has its own tag");
    let mut out = String::new();
    brotli::Decompressor::new(&br.body[..], 4096).read_to_string(&mut out).unwrap();
    assert_eq!(out, web::sw::SCRIPT);

    // not a pack file: not under the pack's versioned addresses, and the same for whoever asks
    let index = c.get("/").await.text();
    assert!(!index.contains("sw.js"), "the packs register it from their modules, not from index.html");
    let version = index.split("/_v/").nth(1).unwrap().split('/').next().unwrap().to_string();
    let under = c.get(&format!("/_v/{version}/sw.js")).await;
    assert_ne!(under.text(), web::sw::SCRIPT);
    let mut admin = s.admin().await;
    assert_eq!(admin.get("/sw.js").await.text(), web::sw::SCRIPT);
    assert_eq!(c.request("POST", "/sw.js", Some(b""), &[]).await.status, 405);
}

/// What can be told from the script itself: the cache names, the rules for each kind of address, the contract
/// with ui/shared/api.js.
#[test]
fn the_script_keeps_to_its_rules() {
    let js = web::sw::SCRIPT;
    for want in [
        // versioned cache names; older names go on activation
        "const SHELL = 'sm-shell-v2';",
        "const ASSETS = 'sm-assets-v2';",
        "if (!CURRENT.includes(name)) await caches.delete(name);",
        "self.skipWaiting()",
        "self.clients.claim()",
        // the versioned files, cache first
        "const VERSIONED = /^\\/_v\\/([^/]+)\\//;",
        "if (VERSIONED.test(path)) return event.respondWith(asset(event, req, url));",
        // the page: only navigations that are no file
        "if (req.mode === 'navigate' && !last.includes('.')) return event.respondWith(shell(event, req));",
        "path === '/original' || path === '/original/off'",
        // after an update the new page runs: a full load past the cache and a kept page of another build than the
        // server runs ask the network first, an answer naming another build drops such a kept page, and only a
        // version's own files (immutable) are kept under its address
        "const BUILD = 'X-Sentry-Mate-Build';",
        "const FRESH = '_fresh';",
        "const other = serverBuild !== null && keptBuild !== null && keptBuild !== serverBuild;",
        "if (fresh || other) {",
        "if (!was || was === serverBuild) return;",
        "await keepShell(page, gen, kept);",
        "if (lasting(res)) event.waitUntil(keepFile(key, res.clone(), gen));",
        "if (lasting(res)) await keepFile(key, res, gen);",
        "return keepable(res) && /\\bimmutable\\b/i.test(res.headers.get('cache-control') || '');",
        // the API: the live stream as it is, answers in memory only
        "if (path === '/api/v1/events' || path.startsWith('/api/v1/events/')) return;",
        "const memory = new Map();",
        "const MEMORY_ENTRIES = 300;",
        "const MEMORY_BYTES = 4 << 20;",
        "const MEMORY_AGE_MS = 10 * 60 * 1000;",
        "const STALE_OK = 'X-Sentry-Mate-Stale-Ok';",
        "const STALE = 'X-Sentry-Mate-Stale';",
        "if (req.headers.get(STALE_OK) === '1') {",
        // a stale-ok read with nothing kept joins the read under way (one without a tag) instead of a second request
        "const w = underway.get(key);",
        "req.headers.has('if-none-match') || underway.has(key) ? null : { joiners: [] };",
        "for (const j of mine?.joiners || []) j.resolve(res.clone());",
        "if (/no-store/i.test(res.headers.get('cache-control') || '')) return;",
        // who is signed in
        "if (res.status === 401) {",
        "const out = req.method === 'DELETE' && path === '/api/v1/session';",
        "path === '/api/v1/me/preferences'",
        "path.startsWith('/api/v1/ui-packs/')",
        "if (type === 'sentry-mate:clear') event.waitUntil(clear({ files: true })",
    ] {
        assert!(js.contains(want), "sw.js: {want}");
    }
    // the page's side of it (ui/shared/build.js): the same full-load parameter, and the same name of the build's
    // <meta> as the server puts in index.html
    let page = include_str!("../../../ui/shared/build.js");
    assert!(page.contains("export const FRESH_PARAM = '_fresh';"), "build.js FRESH_PARAM");
    assert!(
        page.contains(&format!("export const BUILD_META = '{}';", web::packs::index::BUILD_META)),
        "build.js BUILD_META"
    );
    // an immutable file may come from the browser's own cache with the build it was first fetched from: the worker
    // takes the server's build from no file under /_v/
    let asset = &js[js.find("async function asset").unwrap()..];
    let asset = &asset[..asset.find("\nasync function file").unwrap()];
    assert!(!asset.contains("noteBuild"), "{asset}");
    let warm = &js[js.find("async function warm").unwrap()..];
    let warm = &warm[..warm.find("\n/* ---").unwrap()];
    assert!(!warm.contains("noteBuild"), "{warm}");
    // a worker that replaces one with the older cache names loads no tab itself (the tab may be drawn and typed in, and
    // it may not be the one the update was found by): it tells each window, and the page decides (build.js)
    let activate = &js[js.find("'activate'").unwrap()..];
    let activate = &activate[..activate.find("\nself.addEventListener('message'").unwrap()];
    assert!(
        activate.contains("name.startsWith('sm-shell-') && !CURRENT.includes(name)")
            && activate.contains("await self.clients.claim();")
            && activate.contains("if (handedOver) await tellWindows();")
            && activate.contains("self.clients.matchAll({ type: 'window' })")
            && activate.contains("tab.postMessage({ type: UPDATED })")
            && !activate.contains(".navigate(")
            && !js.contains(".navigate("),
        "{activate}"
    );
    assert!(js.contains("const UPDATED = 'sentry-mate:updated';"), "the message the pages listen for");
    assert!(
        page.contains("export const WORKER_UPDATED = 'sentry-mate:updated';")
            && page.contains("export function workerUpdated()")
            && page.contains("sw.addEventListener('message'"),
        "build.js hears it"
    );
    // the page the worker keeps in place of a dropped one is the server's now, asked with the session's cookie
    let note = &js[js.find("function noteBuild").unwrap()..];
    let note = &note[..note.find("\n}\n").unwrap()];
    assert!(
        note.contains("fetch('/', { credentials: 'same-origin', cache: 'no-cache', redirect: 'manual' })")
            && !note.contains("cache.delete"),
        "{note}"
    );
    // API answers stay in memory: the function that keeps them never opens Cache Storage
    let remember = &js[js.find("async function remember").unwrap()..];
    let remember = &remember[..remember.find("\nfunction ").unwrap()];
    assert!(!remember.contains("caches") && remember.contains("memory.set("), "{remember}");
    assert!(!js.contains("eval(") && !js.contains("importScripts("), "nothing loaded or run from strings");
}

/// A browser asks for a service worker's script with `Service-Worker: script`. Only `/sw.js` answers it: a pack's
/// own script registered as a worker would take over the whole site and outlive the pack (and `/original`).
#[tokio::test]
async fn no_pack_file_is_served_as_a_service_worker() {
    let s = TestServer::start(&[]).await;
    let mut c = s.client();
    let index = c.get("/").await.text();
    let version = index.split("/_v/").nth(1).unwrap().split('/').next().unwrap().to_string();
    let module = index
        .split(&format!("/_v/{version}/"))
        .skip(1)
        .map(|s| s.split('"').next().unwrap())
        .find(|f| f.ends_with(".js"))
        .unwrap()
        .to_string();
    for path in [format!("/_v/{version}/{module}"), format!("/{module}"), "/keeper.js".to_string(), "/".to_string()] {
        let r = c.request("GET", &path, None, &[("Service-Worker", "script")]).await;
        assert_eq!(r.status, 404, "{path}");
    }
    let plain = c.get(&format!("/_v/{version}/{module}")).await;
    assert_eq!(plain.status, 200, "a pack's module loads as before");
    let sw = c.request("GET", "/sw.js", None, &[("Service-Worker", "script")]).await;
    assert_eq!((sw.status, sw.text()), (200, web::sw::SCRIPT.to_string()));
}
