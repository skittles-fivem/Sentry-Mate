#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The live stream (`/api/can/live`, a live link's own token): what to send, the body's frames reach the sink as
//! they come, nothing is stored, upload tokens open nothing here.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use ingest::live::{LiveSink, Opened, Refused};
use ingest::{Conn, Judge, Store, Tokens, Uploads, router};
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const LIVE: &str = "sml_live-token";

#[derive(Default)]
struct Fake {
    frames: Mutex<Vec<(String, u32, u64)>>,
    sold: Mutex<bool>,
}

impl LiveSink for Fake {
    fn open(&self, token: &str) -> Result<Opened, Refused> {
        if token != LIVE {
            return Err(Refused::BadToken);
        }
        if *self.sold.lock().unwrap() {
            return Err(Refused::NoCar);
        }
        Ok(Opened { id: "link-c1".into(), car: "c1".into(), ids: vec![(0x132, false), (0x352, true)] })
    }
    fn frames(&self, key: &str, frames: &[logfmt::Frame]) -> bool {
        let mut f = self.frames.lock().unwrap();
        f.extend(frames.iter().map(|x| (key.to_string(), x.id, x.time_us)));
        true
    }
}

struct T {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    up: Arc<Uploads>,
    token: String,
}

const IP: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20));

async fn setup() -> T {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let tokens = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
    let (token, _) = tokens.create("Model Y").await.unwrap();
    let store = Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let up = Uploads::new(store.clone(), tokens, Judge::new(store));
    T { _dir: dir, data, up, token }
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
async fn only_a_live_links_token_opens_the_stream() {
    let t = setup().await;
    let (s, b) = call(&t, "GET", "/api/can/live", LIVE, Body::empty()).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::NOT_FOUND, Some("not_found")), "no live links here");
    let fake = Arc::new(Fake::default());
    t.up.set_live_sink(fake.clone());
    let (s, b) = call(&t, "POST", "/api/can/live", &t.token, Body::from("")).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("bad_token")), "an upload token");
    let (_, b) = call(&t, "GET", "/api/can/logs/ping", &t.token, Body::empty()).await;
    assert!(b.get("live").is_none(), "the uploads' ping says nothing of it");
    let (s, b) = call(&t, "GET", "/api/can/live", LIVE, Body::empty()).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["ids"], serde_json::json!(["132", "352"]));
    assert_eq!(b["paged"], serde_json::json!(["352"]));
    assert_eq!(b["car"], "c1");
    *fake.sold.lock().unwrap() = true;
    let (s, b) = call(&t, "POST", "/api/can/live", LIVE, Body::from("")).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::CONFLICT, Some("no_car")));
    // wrong tokens count with the uploads' ones
    for _ in 0..30 {
        call(&t, "GET", "/api/can/live", "sml_wrong", Body::empty()).await;
    }
    let (s, _) = call(&t, "GET", "/api/can/live", "sml_wrong", Body::empty()).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn its_frames_reach_the_sink_as_they_come_and_nothing_is_stored() {
    let t = setup().await;
    let fake = Arc::new(Fake::default());
    t.up.set_live_sink(fake.clone());
    let before = files(&t.data);

    // a body that comes in pieces, a line cut between two
    let (mut tx, rx) = http_body_util::channel::Channel::<axum::body::Bytes, axum::Error>::new(8);
    let body = Body::new(rx);
    let t2 = Arc::new(t);
    let t3 = t2.clone();
    let req = tokio::spawn(async move { call(&t3, "POST", "/api/can/live", LIVE, body).await });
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
            ("link-c1".to_string(), 0x132, 1_700_000_000_000_001),
            ("link-c1".to_string(), 0x352, 1_700_000_000_000_002)
        ]
    );
    assert_eq!(t2.up.live_streams(), 0);
    assert_eq!(files(&t2.data), before, "a live stream stores nothing");
}
