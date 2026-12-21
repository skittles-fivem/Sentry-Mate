#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! How good the SMO app's connection is, on the upload port (`POST /api/can/link`, docs/smo-link.md): stored once,
//! refused as the contract says, and apart from the CAN logs and the app's own log: at its own limit, or with no room
//! for it, both still go up with the same token. Made-up data.

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use ingest::app_logs::{AppLogs, Limits};
use ingest::link::{Links, MAX_BODY, MAX_REQUESTS, limits};
use ingest::link_view::{State, Why};
use ingest::{Conn, Judge, Store, Tokens, Uploads, router};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tower::ServiceExt;

const PATH: &str = "/api/can/link";
const KEY: &str = "abcdef123456";
const LOG: &str = "abcdef123456_20261108T143000Z_1.log.xz";
const RUN: &str = "9f2c4e10a7b3d852";

struct T {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    up: Arc<Uploads>,
    token: String,
}

/// An upload side with a token tied to [`KEY`], the readings' free disk as `free` says.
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
    let roomy = Limits { free_space: |_| u64::MAX, ..Limits::default() };
    let logs = AppLogs::with_limits(&data, v.clone(), gate.clone(), roomy);
    let link = Links::with_limits(&data, v, gate.clone(), Limits { free_space: free, ..limits() });
    let wait = std::time::Duration::from_millis(200);
    let up = Uploads::with_link(store.clone(), tokens, Judge::new(store), gate, wait, logs, link);
    T { _dir: dir, data, up, token }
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

async fn post_to(t: &T, path: &str, token: &str, body: &str) -> Answer {
    let req = Request::builder().method("POST").uri(path).header("content-length", body.len());
    send(t, req, token, body.as_bytes().to_vec()).await
}

async fn post(t: &T, body: &Value) -> Answer {
    post_to(t, PATH, &t.token, &body.to_string()).await
}

async fn upload(t: &T, bytes: &[u8]) -> Answer {
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/can/logs/{LOG}"))
        .header("upload-offset", "0")
        .header("upload-length", bytes.len().to_string())
        .header("upload-sha256", hex::encode(Sha256::digest(bytes)));
    send(t, req, &t.token, bytes.to_vec()).await
}

fn app_line() -> String {
    json!({ "run": RUN, "seq": 1, "t": 1_797_530_400_123u64, "level": "info", "tag": "app", "msg": "x" }).to_string()
}

/// The reading `seq`, taken `ago` ms ago.
fn reading(seq: u64, ago: u64) -> Value {
    let t = ingest::store::now_ms() - ago;
    json!({ "seq": seq, "t": t, "up_s": 8120, "event": "tick", "net": "wifi", "rssi_dbm": -71, "level": 2,
            "internet": true, "rtt_ms": 84, "can_age_ms": 40, "logs_waiting": 0 })
}

fn body(readings: Vec<Value>) -> Value {
    json!({ "run": RUN, "readings": readings })
}

#[tokio::test]
async fn the_ping_offers_it_and_readings_are_stored_once() {
    let t = setup().await;
    let a = send(&t, Request::builder().uri("/api/can/logs/ping"), &t.token, vec![]).await;
    assert_eq!(a.body["link"], json!({ "version": 1, "maxBody": 65_536 }));
    assert_eq!(a.body["appLogs"]["version"], 1);
    assert!(!t.data.join("link").exists(), "nothing written before the first reading");
    let sent = body(vec![reading(1, 2000), reading(2, 1000), json!({ "seq": 3 })]);
    let a = post(&t, &sent).await;
    assert_eq!((a.status, a.body), (200, json!({ "ok": true, "saved": 2, "duplicates": 0, "bad": 1 })));
    let a = post(&t, &sent).await;
    assert_eq!((a.status, a.body), (200, json!({ "ok": true, "saved": 0, "duplicates": 2, "bad": 1 })));
    let a = post(&t, &body(vec![])).await;
    assert_eq!((a.status, a.body), (200, json!({ "ok": true, "saved": 0, "duplicates": 0, "bad": 0 })));
    let link = t.up.link.clone();
    let v = tokio::task::spawn_blocking(move || link.view(&[KEY.to_string()], ingest::store::now_ms())).await;
    let v = v.unwrap().unwrap();
    assert_eq!((v.state, v.last.unwrap().seq, v.recent.len()), (State::Ok, 2, 2));
}

#[tokio::test]
async fn who_and_what_is_refused() {
    let t = setup().await;
    let one = body(vec![reading(1, 0)]).to_string();
    assert_eq!(post_to(&t, PATH, "smt_wrong", &one).await.code(), (401, "bad_token"));
    let (fresh, _) = t.up.tokens.create("").await.unwrap();
    assert_eq!(post_to(&t, PATH, &fresh, &one).await.code(), (409, "no_car"));
    assert_eq!(post_to(&t, PATH, &t.token, "{\"run\":").await.code(), (400, "bad_request"));
    // too large, told by its length and (with none given) by what comes; exactly the most is taken
    let big = one.clone() + &" ".repeat(MAX_BODY + 1 - one.len());
    assert_eq!(post_to(&t, PATH, &t.token, &big).await.code(), (413, "too_large"));
    let req = Request::builder().method("POST").uri(PATH);
    assert_eq!(send(&t, req, &t.token, big.clone().into_bytes()).await.code(), (413, "too_large"));
    assert_eq!(post_to(&t, PATH, &t.token, &big[..MAX_BODY]).await.body["saved"], 1);
    // plain HTTP
    let mut req = Request::builder().method("POST").uri(PATH).body(Body::empty()).unwrap();
    req.extensions_mut().insert(Conn { tls: false, ip: "192.0.2.20".parse().unwrap() });
    assert_eq!(router(t.up.clone()).oneshot(req).await.unwrap().status().as_u16(), 403);
}

#[tokio::test]
async fn at_its_own_limit_the_logs_still_go_up() {
    let t = setup().await;
    for i in 1..=MAX_REQUESTS as u64 {
        assert_eq!(post(&t, &body(vec![reading(i, 0)])).await.status, 200, "{i}");
    }
    let a = post(&t, &body(vec![reading(999, 0)])).await;
    assert_eq!(a.code(), (429, "slow_down"));
    assert!(a.retry_after.is_some_and(|s| (400..=601).contains(&s)), "{:?}", a.retry_after);
    assert_eq!(post_to(&t, "/api/can/app-logs", &t.token, &app_line()).await.body["saved"], 1);
    assert_eq!(upload(&t, b"abc").await.status, 201);
    // and all of the uploads' own allowance is there but for that one
    for i in 1..ingest::api::MAX_REQUESTS_PER_TOKEN {
        let a = send(&t, Request::builder().uri("/api/can/logs/ping"), &t.token, vec![]).await;
        assert_eq!(a.status, 200, "{i}");
    }
}

#[tokio::test]
async fn with_no_room_for_it_the_logs_still_go_up() {
    let t = setup_with(|_| ingest::app_logs::MIN_FREE - 1).await;
    let a = post(&t, &body(vec![reading(1, 0)])).await;
    assert_eq!((a.code(), a.retry_after), ((503, "no_space"), Some(600)));
    assert!(!t.data.join("link").exists(), "nothing made");
    assert_eq!(post_to(&t, "/api/can/app-logs", &t.token, &app_line()).await.body["saved"], 1);
    assert_eq!(upload(&t, b"abc").await.status, 201);
}

#[tokio::test]
async fn it_is_no_can_log_and_no_contact_of_the_bridge() {
    let t = setup().await;
    assert_eq!(post(&t, &body(vec![reading(1, 0)])).await.body["saved"], 1);
    assert!(!t.up.judge.known(KEY));
    assert!(!t.data.join("can").join(KEY).exists());
    assert_eq!(t.up.tokens.contacts().key(KEY), None);
}

#[tokio::test]
async fn a_paused_server_says_when_to_try_again() {
    let t = setup().await;
    let pause = t.up.gate.clone();
    let five = std::time::Duration::from_secs(5);
    let held = tokio::task::spawn_blocking(move || pause.pause(five).unwrap()).await.unwrap();
    let a = post(&t, &body(vec![reading(1, 0)])).await;
    assert_eq!((a.code(), a.retry_after.is_some()), ((503, "moving"), true));
    drop(held);
    assert_eq!(post(&t, &body(vec![reading(1, 0)])).await.body["saved"], 1);
}

/// Readings kept without a connection come in later, at once, with their own times: the app ran all the while.
#[tokio::test]
async fn an_offline_spell_told_of_afterwards() {
    let t = setup().await;
    let link = t.up.link.clone();
    let v = tokio::task::spawn_blocking(move || {
        let now = 1_797_530_400_000u64;
        let min = 60_000;
        let at = |seq: u64, t: u64, net: &str| json!({ "seq": seq, "t": t, "event": "tick", "net": net });
        let store = |readings: Vec<Value>, at: u64| {
            link.store(KEY, body(readings).to_string().as_bytes(), at).unwrap();
        };
        store(vec![at(1, now, "wifi")], now);
        let mut kept: Vec<Value> = (0..20).map(|i| at(2 + i, now + (1 + i) * 15_000, "none")).collect();
        kept.push(at(30, now + 6 * min, "wifi"));
        store(kept, now + 6 * min);
        link.view(&[KEY.to_string()], now + 6 * min).unwrap()
    })
    .await
    .unwrap();
    assert_eq!((v.state, v.recent.len(), v.outages.len()), (State::Ok, 22, 1));
    let o = &v.outages[0];
    assert_eq!((o.why, o.alive, o.end_ms - o.start_ms), (Why::Signal, true, 6 * 60_000));
}
