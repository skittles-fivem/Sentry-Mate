#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The live stream (`/api/can/live`, an upload token while its car's live stream is on): what to send, the body's
//! frames reach the sink as they come, nothing is stored, the stream ends once its car's stream is turned off or the
//! token is revoked, and a token that is not an upload token (an older live link's) opens nothing.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use ingest::live::{LiveSink, Opened, Refused};
use ingest::{Conn, Judge, Store, Tokens, Uploads, router};
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[derive(Default)]
struct Fake {
    frames: Mutex<Vec<(String, u32, u64)>>,
    /// The upload token's car is gone or sold.
    sold: Mutex<bool>,
    /// The upload token's car's live stream is on.
    on: Mutex<bool>,
    /// The streams the sink was told ended, and why.
    ended: Mutex<Vec<(String, String)>>,
}

impl Fake {
    fn told_ended(&self) -> Vec<(String, String)> {
        self.ended.lock().unwrap().clone()
    }
}

/// The sink told that the car's stream ended for `why`.
fn ended_for(why: &str) -> Vec<(String, String)> {
    vec![(UPLOAD_STREAM.to_string(), why.to_string())]
}

const UPLOAD_STREAM: &str = "c1:upload";

impl LiveSink for Fake {
    fn open_upload(&self, token: &ingest::tokens::Token) -> Result<Opened, Refused> {
        assert_eq!(token.car, "Model Y");
        if *self.sold.lock().unwrap() {
            return Err(Refused::NoCar);
        }
        if !*self.on.lock().unwrap() {
            return Err(Refused::Off);
        }
        Ok(Opened { id: UPLOAD_STREAM.into(), car: "c1".into(), ids: vec![(0x132, false), (0x352, true)] })
    }
    fn frames(&self, key: &str, frames: &[logfmt::Frame]) -> bool {
        if key == UPLOAD_STREAM && !*self.on.lock().unwrap() {
            return false;
        }
        let mut f = self.frames.lock().unwrap();
        f.extend(frames.iter().map(|x| (key.to_string(), x.id, x.time_us)));
        true
    }
    fn ended(&self, key: &str, why: &str) {
        self.ended.lock().unwrap().push((key.to_string(), why.to_string()));
    }
}

struct T {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    up: Arc<Uploads>,
    token: String,
    token_id: String,
}

const IP: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20));

async fn setup() -> T {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let tokens = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
    let (token, made) = tokens.create("Model Y").await.unwrap();
    let store = Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let up = Uploads::new(store.clone(), tokens, Judge::new(store));
    T { _dir: dir, data, up, token, token_id: made.id }
}

async fn call(t: &T, method: &str, path: &str, token: &str, body: Body) -> (StatusCode, Value) {
    let b = Request::builder().method(method).uri(path).header("authorization", format!("Bearer {token}"));
    let mut req = b.body(body).unwrap();
    req.extensions_mut().insert(Conn { tls: true, ip: IP });
    let res = router(t.up.clone()).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(files(&p));
        } else {
            out.push(p);
        }
    }
    out.sort();
    out
}

#[tokio::test]
async fn an_upload_token_while_its_cars_stream_is_on_opens_the_stream() {
    let t = setup().await;
    let (s, b) = call(&t, "GET", "/api/can/live", &t.token, Body::empty()).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::NOT_FOUND, Some("not_found")), "no live streams here");
    let fake = Arc::new(Fake::default());
    t.up.set_live_sink(fake.clone());
    // an upload token: its car's live stream, off until an admin turns it on
    for m in ["GET", "POST"] {
        let (s, b) = call(&t, m, "/api/can/live", &t.token, Body::from("")).await;
        assert_eq!((s, b["code"].as_str()), (StatusCode::NOT_FOUND, Some("live_off")), "{m}: {b}");
        assert!(b["error"].as_str().is_some_and(|e| e.contains("Settings: Cars") && e.contains("Live stream")), "{b}");
    }
    *fake.on.lock().unwrap() = true;
    let (s, b) = call(&t, "GET", "/api/can/live", &t.token, Body::empty()).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["car"], "c1");
    assert_eq!(b["ids"], serde_json::json!(["132", "352"]));
    assert_eq!(b["paged"], serde_json::json!(["352"]));
    // a token that is not an upload token (a made-up one, or an older live link's): no stream
    for wrong in ["smt_not-a-token", "sml_an-older-live-links-token"] {
        let (s, b) = call(&t, "GET", "/api/can/live", wrong, Body::empty()).await;
        assert_eq!((s, b["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("bad_token")), "{wrong}");
    }
    let (_, b) = call(&t, "GET", "/api/can/logs/ping", &t.token, Body::empty()).await;
    assert!(b.get("live").is_none(), "the uploads' ping says nothing of it");
    // its car gone or sold
    *fake.sold.lock().unwrap() = true;
    let (s, b) = call(&t, "POST", "/api/can/live", &t.token, Body::from("")).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::CONFLICT, Some("no_car")));
    *fake.sold.lock().unwrap() = false;
    // a revoked upload token: as a wrong one
    t.up.tokens.revoke(&t.token_id).await.unwrap();
    let (s, b) = call(&t, "GET", "/api/can/live", &t.token, Body::empty()).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("bad_token")));
    // wrong tokens count with the uploads' ones
    for _ in 0..30 {
        call(&t, "GET", "/api/can/live", "smt_wrong", Body::empty()).await;
    }
    let (s, _) = call(&t, "GET", "/api/can/live", "smt_wrong", Body::empty()).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn an_upload_tokens_stream_ends_at_its_next_frames_once_its_cars_stream_is_off() {
    let t = Arc::new(setup().await);
    let fake = Arc::new(Fake::default());
    *fake.on.lock().unwrap() = true;
    t.up.set_live_sink(fake.clone());
    let (mut tx, rx) = http_body_util::channel::Channel::<axum::body::Bytes, axum::Error>::new(8);
    let t2 = t.clone();
    let req = tokio::spawn(async move {
        let token = t2.token.clone();
        call(&t2, "POST", "/api/can/live", &token, Body::new(rx)).await
    });
    tx.send_data("(1700000000.000001) can0 132#0102030405060708\n".into()).await.unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while fake.frames.lock().unwrap().is_empty() {
        assert!(std::time::Instant::now() < until, "the first frame did not come");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    *fake.on.lock().unwrap() = false;
    tx.send_data("(1700000000.000002) can0 132#0102030405060708\n".into()).await.unwrap();
    let (s, b) = req.await.unwrap();
    assert_eq!((s, b["ended"].as_str()), (StatusCode::OK, Some("live_off")), "{b}");
    assert_eq!(fake.frames.lock().unwrap().len(), 1, "nothing after it was turned off");
    assert_eq!(t.up.live_streams(), 0);
    assert_eq!(fake.told_ended(), ended_for("live_off"), "the sink told: it may not come again");
    assert!(ingest::live::turned_off("live_off"));
}

#[tokio::test]
async fn its_frames_reach_the_sink_as_they_come_and_nothing_is_stored() {
    let t = setup().await;
    let fake = Arc::new(Fake::default());
    *fake.on.lock().unwrap() = true;
    t.up.set_live_sink(fake.clone());
    let token = t.token.clone();
    let before = files(&t.data);

    // a body that comes in pieces, a line cut between two
    let (mut tx, rx) = http_body_util::channel::Channel::<axum::body::Bytes, axum::Error>::new(8);
    let body = Body::new(rx);
    let t2 = Arc::new(t);
    let t3 = t2.clone();
    let req = tokio::spawn(async move { call(&t3, "POST", "/api/can/live", &token, body).await });
    tx.send_data("(1700000000.000001) can0 132#0102030405060708\n(1700000000.0".into()).await.unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while fake.frames.lock().unwrap().is_empty() {
        assert!(std::time::Instant::now() < until, "the first frame did not come before the body ended");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    tx.send_data("00002) can1 352#00\n\n".into()).await.unwrap();
    assert_eq!(t2.up.live_streams(), 1);
    drop(tx);
    let (s, b) = req.await.unwrap();
    assert_eq!((s, b["ended"].as_str(), b["frames"].as_u64()), (StatusCode::OK, Some("done"), Some(2)));
    let got = fake.frames.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![
            (UPLOAD_STREAM.to_string(), 0x132, 1_700_000_000_000_001),
            (UPLOAD_STREAM.to_string(), 0x352, 1_700_000_000_000_002)
        ]
    );
    assert_eq!(t2.up.live_streams(), 0);
    assert_eq!(files(&t2.data), before, "a live stream stores nothing");
    // (the bridge's own end: it opens the next)
    assert_eq!(fake.told_ended(), ended_for("done"));
    assert!(!ingest::live::turned_off("done"));
}

#[tokio::test]
async fn an_upload_tokens_stream_ends_once_the_token_is_revoked_while_its_car_stream_is_still_on() {
    let t = Arc::new(setup().await);
    let fake = Arc::new(Fake::default());
    *fake.on.lock().unwrap() = true;
    t.up.set_live_sink(fake.clone());
    let (mut tx, rx) = http_body_util::channel::Channel::<axum::body::Bytes, axum::Error>::new(8);
    let t2 = t.clone();
    let req = tokio::spawn(async move {
        let token = t2.token.clone();
        call(&t2, "POST", "/api/can/live", &token, Body::new(rx)).await
    });
    tx.send_data("(1700000000.000001) can0 132#0102030405060708\n".into()).await.unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while fake.frames.lock().unwrap().is_empty() {
        assert!(std::time::Instant::now() < until, "the first frame did not come");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // only the token is revoked: the car's switch stays on, and the sink would take the frames; the stream looks at its
    // token again within TOKEN_RECHECK, so the data after that ends it
    t.up.tokens.revoke(&t.token_id).await.unwrap();
    tokio::time::sleep(ingest::live::TOKEN_RECHECK + std::time::Duration::from_millis(200)).await;
    tx.send_data("(1700000000.000002) can0 132#0102030405060708\n".into()).await.unwrap();
    let (s, b) = req.await.unwrap();
    assert_eq!((s, b["ended"].as_str()), (StatusCode::OK, Some("bad_token")), "{b}");
    assert_eq!(fake.frames.lock().unwrap().len(), 1, "nothing after it was revoked");
    assert_eq!(t.up.live_streams(), 0);
    assert_eq!(fake.told_ended(), ended_for("bad_token"));
    // (not as turned off: a token file not read for a moment ends a stream so too)
    assert!(!ingest::live::turned_off("bad_token") && !ingest::live::turned_off("no_car"));
}
