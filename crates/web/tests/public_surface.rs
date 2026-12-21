#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used, clippy::result_large_err)]
//! What a stranger on the web port gets: every route the source registers is asked without a session and must answer
//! `401 not_signed_in`, except the short list written here ([`PUBLIC`]), so a new route nobody thought of fails. And
//! no answer to a stranger names an account or the owner's tile server, says that the data moved to another server, is
//! listed by a search engine, or lets them make the server hold large bodies. Made-up names only.

use axum::http::Method;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use web::policy::{Access, access};
use web::testkit::{ADMIN_PASSWORD, Res, TestServer, read_until};

/// Every route open without a session. Add one here only when a stranger on the internet may ask it.
const PUBLIC: &[(&str, &str)] = &[
    ("GET", "/health"),
    ("GET", "/robots.txt"),
    ("GET", "/original"),
    ("GET", "/original/off"),
    ("GET", "/sw.js"),
    ("GET", "/sw-reset"),
    // the first set-up, and signing in
    ("GET", "/api/v1/setup"),
    ("POST", "/api/v1/setup"),
    ("POST", "/api/v1/session"),
    ("POST", "/api/v1/session/two-step"),
    // a new server's set-up page: each asks the set-up code's claim, and none works once there is an account
    ("POST", "/api/v1/setup/claim"),
    ("POST", "/api/v1/setup/fresh"),
    ("POST", "/api/v1/setup/move-here"),
    ("POST", "/api/v1/setup/move-here/finish"),
    ("GET", "/api/v1/setup/job"),
    ("DELETE", "/api/v1/setup/job"),
    ("POST", "/api/v1/setup/restore"),
    ("PATCH", "/api/v1/setup/restore"),
    // the Stream Deck link: each asks the link's own token
    ("GET", "/api/v1/deck/now"),
    ("GET", "/api/v1/deck/now/{stat}"),
    ("GET", "/api/v1/deck/live"),
    ("GET", "/api/v1/deck/wall-connector"),
    ("GET", "/api/v1/deck/wall-connector/{connector}"),
    ("GET", "/api/v1/deck/wall-connector/{connector}/{stat}"),
    // the logs of a car's Sentry USB: signed by the key that was paired
    ("POST", "/api/v1/sentry-usb/logs"),
];

/// A made-up tile server of the owner's.
const TILES: &str = "https://tiles.example.org:8443";

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The arguments of a call whose `(` was just read: up to its `)`, over nested calls and text in quotes.
fn arguments(s: &str) -> &str {
    let (mut depth, mut quoted, mut escaped) = (1, false, false);
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return &s[..i];
                }
            }
            _ => {}
        }
    }
    panic!("a .route( call that never ends: {}", s.chars().take(80).collect::<String>());
}

/// Whether `s` calls the function `name`.
fn calls(s: &str, name: &str) -> bool {
    let alone = |i: usize| s[..i].chars().next_back().is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
    s.match_indices(&format!("{name}(")).any(|(i, _)| alone(i))
}

/// Every route the source of `dir` registers, as (method, path). A `.route(` call this can't read fails the test.
fn registered(dir: &str) -> BTreeSet<(String, String)> {
    let mut files = Vec::new();
    rust_files(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(dir), &mut files);
    let mut out = BTreeSet::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let code: Vec<&str> = text.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
        let code = code.join("\n");
        for other in [".route_service(", ".nest(", ".nest_service("] {
            assert!(!code.contains(other), "{}: teach this test to read {other}", f.display());
        }
        let mut rest = code.as_str();
        while let Some(at) = rest.find(".route(") {
            rest = &rest[at + ".route(".len()..];
            let call = arguments(rest).trim_start();
            let path = match call.strip_prefix('"') {
                Some(p) => p.split('"').next().unwrap(),
                None if call.starts_with("sw::RESET") => web::sw::RESET,
                None => panic!("{}: teach this test to read the path of .route({call})", f.display()),
            };
            for m in ["any", "on", "head", "options", "trace", "connect"] {
                assert!(!calls(call, m), "{}: teach this test to read {m}( of {path}", f.display());
            }
            let methods = ["get", "post", "put", "patch", "delete"].into_iter().filter(|m| calls(call, m));
            let before = out.len();
            out.extend(methods.map(|m| (m.to_uppercase(), path.to_string())));
            assert!(out.len() > before, "{}: no new method read for {path}", f.display());
        }
    }
    out
}

/// A path a request can ask for the pattern `p`: `c1` for its car, `1` for anything else.
fn filled(p: &str) -> String {
    let part = |s: &str| match s {
        "{car}" => "c1".to_string(),
        s if s.starts_with('{') => "1".to_string(),
        s => s.to_string(),
    };
    p.split('/').map(part).collect::<Vec<_>>().join("/")
}

fn names(r: &Res, what: &str) -> bool {
    r.text().contains(what) || r.headers.iter().any(|(_, v)| v.contains(what))
}

/// A server with a move side (its set-up routes answer), set up or not.
async fn server() -> (TestServer, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&keys).unwrap();
    let site = Arc::new(web::moving::MoveSite::new(data, keys, env!("CARGO_PKG_VERSION")));
    let cars = web::FixedCars([1, 2].into_iter().collect());
    let s = TestServer::start_with(move |b| b.cars(Arc::new(cars)).service(site).requests_per_minute(1_000_000)).await;
    (s, dir)
}

#[tokio::test]
async fn a_stranger_gets_nothing_but_the_public_routes() {
    let (s, _dir) = server().await;
    let mut admin = s.admin().await;
    let _ = s.admin_named(&mut admin, "meadow-lark", &[1]).await;
    s.app.set_tiles(vec![TILES.into()]);
    let public: BTreeSet<(String, String)> = PUBLIC.iter().map(|(m, p)| (m.to_string(), p.to_string())).collect();
    let here = registered("src");
    // (the program adds these behind the same guard; this server is without them, so they may be missing here)
    let program = registered("../sentry-mate/src");
    assert!(here.len() > 150 && !program.is_empty(), "the source scan found the routes: {here:?} {program:?}");
    let gone: Vec<_> = public.difference(&here).collect();
    assert!(gone.is_empty(), "public routes that no longer exist: {gone:?}");
    for (m, p) in here.union(&program) {
        let open = public.contains(&(m.clone(), p.clone()));
        let method: Method = m.parse().unwrap();
        if p.starts_with("/api/") {
            assert_eq!(access(&method, p) == Access::Public, open, "{m} {p}: the guard's rule");
            if m == "GET" {
                assert_eq!(access(&Method::HEAD, p) == Access::Public, open, "HEAD {p}: the guard's rule");
            }
        } else {
            assert!(open, "{m} {p}: a route outside the guard, open to everyone");
        }
        let body: Option<&[u8]> = (m != "GET").then_some(b"{}");
        let r = s.client().request(m, &filled(p), body, &[("Content-Type", "application/json")]).await;
        let code = r.code();
        if open {
            // (a Stream Deck's routes look at the engine first, which this server is without)
            let no_engine = r.status == 503 && code.as_deref() == Some("not_ready") && p.starts_with("/api/v1/deck");
            assert!((200..500).contains(&r.status) || no_engine, "{m} {p}: {} {}", r.status, r.text());
        } else if here.contains(&(m.clone(), p.clone())) {
            assert_eq!((r.status, code.as_deref()), (401, Some("not_signed_in")), "{m} {p}: {}", r.text());
        } else {
            assert!(matches!(r.status, 401 | 404 | 405), "{m} {p}: {} {}", r.status, r.text());
        }
        for secret in ["meadow-lark", "tiles.example.org"] {
            assert!(!names(&r, secret), "{m} {p} tells a stranger {secret}: {:?} {}", r.headers, r.text());
        }
    }
}

#[tokio::test]
async fn no_search_engine_lists_the_server() {
    let (s, _dir) = server().await;
    let mut admin = s.admin().await;
    let r = s.client().get("/robots.txt").await;
    assert_eq!((r.status, r.text().as_str()), (200, "User-agent: *\nDisallow: /\n"));
    assert!(r.header("content-type").unwrap().starts_with("text/plain"), "{:?}", r.headers);
    for p in ["/robots.txt", "/", "/sign-in", "/nope.js", "/sw.js", "/health", "/original", "/api/v1/setup", "/api/x"] {
        assert_eq!(s.client().get(p).await.header("x-robots-tag"), Some("noindex, nofollow"), "{p}");
    }
    for p in ["/", "/api/v1/me", "/api/v1/ui-packs"] {
        assert_eq!(admin.get(p).await.header("x-robots-tag"), Some("noindex, nofollow"), "{p}");
    }
}

/// The owner's own tile server is named in the policy of a signed-in person's page alone.
#[tokio::test]
async fn only_a_signed_in_page_names_the_tile_server() {
    let (s, _dir) = server().await;
    let mut admin = s.admin().await;
    s.app.set_tiles(vec![TILES.into()]);
    let mut nobody = s.client();
    let before = nobody.get("/").await;
    let file = format!("/_v/{}", before.text().split("/_v/").nth(1).unwrap().split('"').next().unwrap());
    // (a cookie of the right form that is no session)
    let mut made_up = s.client();
    made_up.cookies = admin.cookies.iter().map(|(k, _)| (k.clone(), format!("sms_{}", "A".repeat(43)))).collect();
    assert!(!made_up.cookies.is_empty());
    for c in [&nobody, &made_up] {
        for p in ["/", "/sign-in", "/sw.js", "/original", "/api/v1/setup", file.as_str()] {
            for m in ["GET", "HEAD"] {
                // (`/original` sets a cookie: each request with what this client came with)
                let r = c.clone().request(m, p, None, &[]).await;
                assert!(r.status < 400, "{m} {p}: {}", r.status);
                assert!(!names(&r, "tiles.example.org"), "{m} {p}: {:?}", r.headers);
                assert_eq!(r.header("referrer-policy"), Some("no-referrer"), "{m} {p}");
            }
        }
    }
    // signed in: the page's policy, and no other file's
    let page = admin.get("/").await;
    assert!(page.header("content-security-policy").unwrap().contains(TILES), "{:?}", page.headers);
    assert_eq!(page.header("referrer-policy"), Some("strict-origin"));
    for p in [file.as_str(), "/sw.js"] {
        let r = admin.get(p).await;
        assert_eq!(r.status, 200, "{p}");
        assert!(!names(&r, "tiles.example.org"), "{p}: {:?}", r.headers);
    }
    // the page a browser kept from before it signed in is not the one it gets now
    let (was, now) = (before.header("etag").unwrap(), page.header("etag").unwrap());
    assert_eq!(admin.request("GET", "/", None, &[("If-None-Match", was)]).await.status, 200);
    assert_eq!(admin.request("GET", "/", None, &[("If-None-Match", now)]).await.status, 304);
    assert_eq!(nobody.request("GET", "/", None, &[("If-None-Match", now)]).await.status, 200);
}

/// The page of a signed-in request says that it is one (boot.js then sends the session's reads at once), and nothing
/// else: no other file says it, and no request without a session hears it.
#[tokio::test]
async fn only_a_signed_in_page_says_so() {
    let (s, _dir) = server().await;
    let mut admin = s.admin().await;
    let mut nobody = s.client();
    let mut made_up = s.client();
    made_up.cookies = admin.cookies.iter().map(|(k, _)| (k.clone(), format!("sms_{}", "A".repeat(43)))).collect();
    let page = admin.get("/cars/c1").await;
    assert_eq!(page.header("server-timing"), Some("signed-in"), "{:?}", page.headers);
    let file = format!("/_v/{}", page.text().split("/_v/").nth(1).unwrap().split('"').next().unwrap());
    for p in [file.as_str(), "/sw.js", "/api/v1/me", "/favicon.svg"] {
        assert_eq!(admin.get(p).await.header("server-timing"), None, "{p}");
    }
    for c in [&mut nobody, &mut made_up] {
        for p in ["/", "/cars/c1", "/sign-in", file.as_str()] {
            assert_eq!(c.get(p).await.header("server-timing"), None, "{p}");
        }
    }
    // the same page otherwise, under another tag: a browser that kept the one never takes it for the other
    let plain = nobody.get("/cars/c1").await;
    assert_eq!(plain.body, page.body);
    let (out, inside) = (plain.header("etag").unwrap(), page.header("etag").unwrap());
    assert_ne!(out, inside);
    assert_eq!(nobody.request("GET", "/", None, &[("If-None-Match", inside)]).await.status, 200);
    let kept = admin.request("GET", "/", None, &[("If-None-Match", inside)]).await;
    assert_eq!((kept.status, kept.header("server-timing")), (304, Some("signed-in")));
}

/// Bodies are kept in memory before anything is known of who sends them: small ones only without a session.
#[tokio::test]
async fn a_body_before_the_sign_in_is_small() {
    let (s, _dir) = server().await;
    let mut admin = s.admin().await;
    let json = [("Content-Type", "application/json")];
    let mut nobody = s.client();
    let large = " ".repeat(17 << 10);
    for p in ["/api/v1/session", "/api/v1/session/two-step", "/api/v1/setup", "/api/v1/setup/claim"] {
        let r = nobody.request("POST", p, Some(large.as_bytes()), &json).await;
        assert_eq!((r.status, r.code().as_deref()), (413, Some("too_large")), "{p}: {}", r.text());
        assert!(r.text().contains("16 KB"), "{}", r.text());
    }
    // the longest password there may be, written the longest way, still signs in
    let account = json!({ "name": "meadow-lark", "password": "a".repeat(1024), "role": "watch", "cars": ["c1"],
                          "confirm_password": ADMIN_PASSWORD });
    let r = admin.post("/api/v1/accounts", account).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let body = format!("{{\"name\":\"meadow-lark\",\"password\":\"{}\"}}", "\\u0061".repeat(1024));
    let r = s.client().request("POST", "/api/v1/session", Some(body.as_bytes()), &json).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // a signed-in route takes what it took
    let big = " ".repeat(500 << 10);
    let r = admin.request("PATCH", "/api/v1/me/preferences", Some(big.as_bytes()), &json).await;
    assert_ne!(r.status, 413, "{}", r.text());
}

/// The start of a restore takes a larger body, so it is refused without the claim before any of it is waited for.
#[tokio::test]
async fn a_restore_without_the_claim_is_refused_before_its_body() {
    let (s, _dir) = server().await;
    let want = |code: &'static str| {
        let (addr, tls) = (s.addr, s.tls.clone());
        async move {
            let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
            let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
            let mut tls = tokio_rustls::TlsConnector::from(tls).connect(name, tcp).await.unwrap();
            // the body it says it has never comes
            let head = "POST /api/v1/setup/restore HTTP/1.1\r\nHost: localhost\r\nX-Sentry-Mate: 1\r\n\
                        Content-Type: application/json\r\nContent-Length: 90000\r\n\r\n{";
            tls.write_all(head.as_bytes()).await.unwrap();
            let got = read_until(&mut tls, code, 10_000).await;
            assert!(got.contains(code), "{code}: {got}");
        }
    };
    want("not_claimed").await;
    s.admin().await;
    want("setup_done").await;
    // (the same for a whole body)
    let r = s.client().post("/api/v1/setup/restore", json!({})).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("setup_done")), "{}", r.text());
}

/// Changes a stranger tries, each with the answer of any set-up server.
fn strangers_changes() -> Vec<(&'static str, &'static str, Value, (u16, &'static str))> {
    let (private, set_up) = ((401, "not_signed_in"), (409, "setup_done"));
    vec![
        ("POST", "/api/v1/trips", json!({ "name": "Made up" }), private),
        ("PATCH", "/api/v1/settings", json!({ "version": 1 }), private),
        ("POST", "/api/v1/accounts", json!({ "name": "madeup", "role": "watch" }), private),
        ("DELETE", "/api/v1/places/1", json!({}), private),
        ("POST", "/api/v1/cars/c1/commands", json!({ "verb": "honk" }), private),
        ("POST", "/api/v1/setup", json!({ "code": "x", "name": "madeup", "password": "a made-up password" }), set_up),
        ("POST", "/api/v1/setup/claim", json!({ "setup_code": "x" }), set_up),
        ("POST", "/api/v1/setup/fresh", json!({ "name": "madeup", "password": "a made-up password" }), set_up),
        ("DELETE", "/api/v1/setup/job", json!({}), set_up),
        ("POST", "/api/v1/setup/restore", json!({}), set_up),
    ]
}

/// On a server whose data moved away every change is refused, but only who is signed in is told why: a stranger gets
/// what any other server answers.
#[tokio::test]
async fn a_stranger_is_not_told_that_the_data_moved() {
    let (s, dir) = server().await;
    let mut admin = s.admin().await;
    let mut made_up = s.client();
    made_up.cookies = admin.cookies.iter().map(|(k, _)| (k.clone(), format!("sms_{}", "A".repeat(43)))).collect();
    let strangers = [s.client(), made_up];
    let json = [("Content-Type", "application/json")];
    let mut before = Vec::new();
    for moved in [false, true] {
        if moved {
            moving::old::mark_moved_for_tests(&dir.path().join("data"), &s.app.vault, "192.0.2.5:10100", true).unwrap();
        }
        let mut got = Vec::new();
        for c in &strangers {
            for (method, path, body, want) in strangers_changes() {
                let r = c.clone().request(method, path, Some(body.to_string().as_bytes()), &json).await;
                let code = r.code().unwrap_or_default();
                assert_eq!((r.status, code.as_str()), want, "moved {moved}, {method} {path}: {}", r.text());
                got.push((method, path, r.text()));
            }
        }
        if moved {
            assert_eq!(got, before, "word for word the same");
        }
        before = got;
    }
    assert_eq!(s.app.accounts.count(), 1, "no account was made");
    assert_eq!(s.app.web_writes.running(), 0, "a refused change keeps no place");
    // the owner is told, on a set-up route too, and still reads
    for (method, path, body, _) in strangers_changes().into_iter().filter(|c| c.1 != "/api/v1/setup/restore") {
        let r = admin.request(method, path, Some(body.to_string().as_bytes()), &json).await;
        assert_eq!((r.status, r.code().as_deref()), (409, Some("moved")), "{method} {path}: {}", r.text());
    }
    assert_eq!(admin.get("/api/v1/me").await.status, 200);
}

/// A moved server nobody set up makes no first admin: its data is on the other server.
#[tokio::test]
async fn a_moved_server_without_an_account_is_not_set_up() {
    let (s, dir) = server().await;
    moving::old::mark_moved_for_tests(&dir.path().join("data"), &s.app.vault, "192.0.2.5:10100", true).unwrap();
    let body = json!({ "code": s.setup_code, "name": "madeup", "password": ADMIN_PASSWORD });
    let r = s.client().post("/api/v1/setup", body).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("moved")), "{}", r.text());
    assert!(s.app.accounts.needs_setup());
}
