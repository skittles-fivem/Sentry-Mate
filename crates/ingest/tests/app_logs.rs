#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The SMO app's own log on the upload port (`POST /api/can/app-logs`): stored once, refused as the contract says, and
//! apart from the CAN logs both ways: it changes nothing of theirs, and at its own limit, or with no room for it, a
//! CAN log still uploads with the same token. Made-up data.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use ingest::app_logs::{AppLogs, Limits, MAX_BODY, MAX_REQUESTS};
use ingest::{Conn, Judge, Store, Tokens, Uploads, router};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tower::ServiceExt;

const PATH: &str = "/api/can/app-logs";
const KEY: &str = "abcdef123456";
const LOG: &str = "abcdef123456_20261108T143000Z_1.log.xz";
const LOG2: &str = "abcdef123456_20261108T144000Z_1.log.xz";
const RUN: &str = "9f2c4e10a7b3d852";

struct T {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    up: Arc<Uploads>,
    token: String,
    id: String,
}

/// An upload side with a token tied to [`KEY`], the app logs' free disk as `free` says.
async fn setup_with(free: fn(&std::path::Path) -> u64) -> T {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let tokens = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
    let (token, t) = tokens.create("Blue").await.unwrap();
    tokens.tie(&t, KEY).await.unwrap();
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let gate = gate::Gate::memory();
    let logs = AppLogs::with_limits(&data, v, gate.clone(), Limits { free_space: free, ..Limits::default() });
    let wait = std::time::Duration::from_millis(200);
    let up = Uploads::with_app_logs(store.clone(), tokens, Judge::new(store), gate, wait, logs);
    T { _dir: dir, data, up, token, id: t.id }
}

async fn setup() -> T {
    setup_with(|_| u64::MAX).await
}

struct Answer {
    status: u16,
    body: Value,
    retry_after: Option<u64>,
}

impl Answer {
    fn code(&self) -> (u16, &str) {
        (self.status, self.body["code"].as_str().unwrap_or_default())
    }
}

async fn send(t: &T, req: axum::http::request::Builder, token: &str, body: Vec<u8>) -> Answer {
    let mut req = req.header("authorization", format!("Bearer {token}")).body(Body::from(body)).unwrap();
    req.extensions_mut().insert(Conn { tls: true, ip: "192.0.2.20".parse().unwrap() });
    let res = router(t.up.clone()).oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let retry_after = res.headers().get("retry-after").map(|v| v.to_str().unwrap().parse().unwrap());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Answer { status, body: serde_json::from_slice(&bytes).unwrap_or(Value::Null), retry_after }
}

async fn post(t: &T, token: &str, body: &str) -> Answer {
    let req = Request::builder()
        .method("POST")
        .uri(PATH)
        .header("content-type", "application/x-ndjson")
        .header("content-length", body.len());
    send(t, req, token, body.as_bytes().to_vec()).await
}

async fn ping(t: &T) -> Value {
    let a = send(t, Request::builder().uri("/api/can/logs/ping"), &t.token, vec![]).await;
    assert_eq!(a.status, 200, "{}", a.body);
    a.body
}

async fn upload(t: &T, name: &str, bytes: &[u8]) -> Answer {
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/can/logs/{name}"))
        .header("upload-offset", "0")
        .header("upload-length", bytes.len().to_string())
        .header("upload-sha256", hex::encode(Sha256::digest(bytes)));
    send(t, req, &t.token, bytes.to_vec()).await
}

fn line(seq: u64) -> String {
    json!({ "run": RUN, "seq": seq, "t": 1_797_530_400_123u64 + seq, "level": "info", "tag": "app", "msg": "made up" })
        .to_string()
}

#[tokio::test]
async fn the_ping_offers_it_and_lines_are_stored_once() {
    let t = setup().await;
    assert_eq!(ping(&t).await["appLogs"], json!({ "version": 1, "maxBody": 262_144 }));
    let body = format!("{}\n{{\"run\":\"half a li\n{}\n", line(1), line(2));
    let a = post(&t, &t.token, &body).await;
    assert_eq!((a.status, a.body), (200, json!({ "ok": true, "saved": 2, "duplicates": 0, "bad": 1 })));
    let a = post(&t, &t.token, &body).await;
    assert_eq!((a.status, a.body), (200, json!({ "ok": true, "saved": 0, "duplicates": 2, "bad": 1 })));
    let a = post(&t, &t.token, "").await;
    assert_eq!((a.status, a.body), (200, json!({ "ok": true, "saved": 0, "duplicates": 0, "bad": 0 })));
}

#[tokio::test]
async fn who_and_what_is_refused() {
    let t = setup().await;
    let a = post(&t, "smt_wrong", &line(1)).await;
    assert_eq!(a.code(), (401, "bad_token"));
    // a token without a car
    let (fresh, _) = t.up.tokens.create("").await.unwrap();
    assert_eq!(post(&t, &fresh, &line(1)).await.code(), (409, "no_car"));
    // too large, told by its length and (with none given) by what comes
    let big = "x".repeat(MAX_BODY + 1);
    assert_eq!(post(&t, &t.token, &big).await.code(), (413, "too_large"));
    let req = Request::builder().method("POST").uri(PATH);
    assert_eq!(send(&t, req, &t.token, big.into_bytes()).await.code(), (413, "too_large"));
    // exactly the most is taken
    let mut most = line(1);
    most.push_str(&" ".repeat(MAX_BODY - most.len()));
    assert_eq!(post(&t, &t.token, &most).await.body["saved"], 1);
    // plain HTTP, and another method
    let mut req = Request::builder().method("POST").uri(PATH).body(Body::empty()).unwrap();
    req.extensions_mut().insert(Conn { tls: false, ip: "192.0.2.20".parse().unwrap() });
    assert_eq!(router(t.up.clone()).oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    // a key whose car is not here (any more)
    struct NoCars;
    impl ingest::app_logs::Cars for NoCars {
        fn has_car(&self, _: &str) -> bool {
            false
        }
    }
    t.up.app_logs.set_cars(Arc::new(NoCars));
    assert_eq!(post(&t, &t.token, &line(2)).await.code(), (409, "no_car"));
    // revoked
    assert!(t.up.tokens.revoke(&t.id).await.unwrap());
    assert_eq!(post(&t, &t.token, &line(2)).await.code(), (401, "bad_token"));
}

#[tokio::test]
async fn at_its_own_limit_a_can_log_still_uploads() {
    let t = setup().await;
    for i in 1..=MAX_REQUESTS as u64 {
        assert_eq!(post(&t, &t.token, &line(i)).await.status, 200, "{i}");
    }
    let a = post(&t, &t.token, &line(999)).await;
    assert_eq!(a.code(), (429, "slow_down"));
    assert!(a.retry_after.is_some_and(|s| (500..=601).contains(&s)), "{:?}", a.retry_after);
    assert_eq!(upload(&t, LOG, b"abc").await.status, 201);
    ping(&t).await;
    // another token of the car has a window of its own
    let (second, s) = t.up.tokens.create_for("Blue", &[KEY.to_string()]).await.unwrap();
    t.up.tokens.tie(&s, KEY).await.unwrap();
    assert_eq!(post(&t, &second, &line(999)).await.body["saved"], 1);
}

#[tokio::test]
async fn the_uploads_allowance_is_not_used_up_by_it() {
    let t = setup().await;
    // as many app log requests as fit, then all of the uploads' own: the last one is still let in
    for i in 1..=MAX_REQUESTS as u64 {
        post(&t, &t.token, &line(i)).await;
    }
    for i in 0..ingest::api::MAX_REQUESTS_PER_TOKEN {
        let a = send(&t, Request::builder().uri("/api/can/logs/ping"), &t.token, vec![]).await;
        assert_eq!(a.status, 200, "{i}");
    }
}

#[tokio::test]
async fn with_no_room_for_it_a_can_log_still_uploads() {
    let t = setup_with(|_| ingest::app_logs::MIN_FREE - 1).await;
    let a = post(&t, &t.token, &line(1)).await;
    assert_eq!((a.code(), a.retry_after), ((503, "no_space"), Some(600)));
    assert_eq!(upload(&t, LOG, b"abc").await.status, 201);
    assert!(!t.data.join("app-logs").exists(), "nothing made");
}

#[tokio::test]
async fn a_paused_or_moved_server_says_when_to_try_again() {
    let t = setup().await;
    let pause = t.up.gate.clone();
    let five = std::time::Duration::from_secs(5);
    let held = tokio::task::spawn_blocking(move || pause.pause(five).unwrap()).await.unwrap();
    let a = post(&t, &t.token, &line(1)).await;
    assert_eq!(a.code(), (503, "moving"));
    assert!(a.retry_after.is_some());
    drop(held);
    assert_eq!(post(&t, &t.token, &line(1)).await.body["saved"], 1, "the line refused was not taken for stored");
}

/// The files under `dir`, with their bytes.
fn files(dir: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for f in rd.flatten() {
        if f.path().is_dir() {
            files(&f.path(), out);
        } else {
            out.push((f.path().to_string_lossy().into_owned(), std::fs::read(f.path()).unwrap()));
        }
    }
    out.sort();
}

#[tokio::test]
async fn it_changes_nothing_of_the_can_logs() {
    let t = setup().await;
    // before any CAN log: the car key is not made known by it
    assert_eq!(post(&t, &t.token, &line(1)).await.body["saved"], 1);
    assert!(!t.up.judge.known(KEY));
    assert!(!t.data.join("can").join(KEY).exists());
    assert_eq!(t.up.tokens.contacts().key(KEY), None, "no contact of the uploads");
    assert_eq!(upload(&t, LOG, b"abc").await.status, 201);
    assert_eq!(upload(&t, LOG2, b"abcd").await.status, 201);
    // a log the server lost is wanted
    std::fs::remove_file(t.data.join("can").join(KEY).join(LOG)).unwrap();
    t.up.judge.scan_missing(KEY, Default::default()).await.unwrap();
    let before = (ping(&t).await, t.up.tokens.contacts().key(KEY));
    let mut disk = Vec::new();
    files(&t.data.join("can"), &mut disk);
    for i in 2..20 {
        assert_eq!(post(&t, &t.token, &line(i)).await.status, 200);
    }
    let mut now = Vec::new();
    files(&t.data.join("can"), &mut now);
    assert!(disk == now, "a file of the CAN logs changed");
    assert_eq!(t.up.tokens.contacts().key(KEY), before.1);
    assert_eq!(ping(&t).await, before.0);
}

#[tokio::test]
async fn each_cars_token_reaches_its_own_log_only() {
    let t = setup().await;
    let (red, r) = t.up.tokens.create("Red").await.unwrap();
    t.up.tokens.tie(&r, "0123456789ab").await.unwrap();
    assert_eq!(post(&t, &t.token, &line(1)).await.body["saved"], 1);
    // the body names another car: it is ignored, the line is the token's car's (and no duplicate of the other's)
    let mut l: Value = serde_json::from_str(&line(1)).unwrap();
    (l["car"], l["vehicleKey"]) = ("c1".into(), KEY.into());
    assert_eq!(post(&t, &red, &l.to_string()).await.body["saved"], 1);
    let logs = t.up.app_logs.clone();
    let count = move |k: &str| logs.summary(&[k.to_string()], 0).unwrap().lines;
    let (a, b) = tokio::task::spawn_blocking(move || (count(KEY), count("0123456789ab"))).await.unwrap();
    assert_eq!((a, b), (1, 1));
}
