#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use ingest::{Conn, Judge, Store, Tokens, Uploads, router};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use tower::ServiceExt;

struct T {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    up: Arc<Uploads>,
    token: String,
}

type MakeStore = fn(std::path::PathBuf, Arc<vault::Vault>) -> Store;

async fn setup_with(store: MakeStore) -> T {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let tokens = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
    let (token, _) = tokens.create("Model Y").await.unwrap();
    let store = store(data.join("can"), v);
    let up = Uploads::new(store.clone(), tokens, Judge::new(store));
    T { _dir: dir, data, up, token }
}

async fn setup() -> T {
    setup_with(|can, v| Store::with_limits(can, v, 0, 200_000, |_| u64::MAX)).await
}

const IP: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 20));

async fn call(
    t: &T,
    method: &str,
    path: &str,
    token: Option<&str>,
    headers: &[(&str, String)],
    body: Vec<u8>,
    tls: bool,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(tok) = token {
        b = b.header("authorization", format!("Bearer {tok}"));
    }
    for (k, v) in headers {
        b = b.header(*k, v);
    }
    let mut req = b.body(Body::from(body)).unwrap();
    req.extensions_mut().insert(Conn { tls, ip: IP });
    let res = router(t.up.clone()).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn put(t: &T, name: &str, bytes: &[u8], offset: usize, chunk: &[u8]) -> (StatusCode, Value) {
    let sha = hex::encode(Sha256::digest(bytes));
    let h = [("upload-offset", offset.to_string()), ("upload-length", bytes.len().to_string()), ("upload-sha256", sha)];
    call(t, "POST", &format!("/api/can/logs/{name}"), Some(&t.token), &h, chunk.to_vec(), true).await
}

async fn status(t: &T, names: &[&str]) -> (StatusCode, Value) {
    call(
        t,
        "POST",
        "/api/can/logs/status",
        Some(&t.token),
        &[("content-type", "application/json".into())],
        serde_json::to_vec(&json!({ "names": names })).unwrap(),
        true,
    )
    .await
}

const LOG: &str = "abcdef123456_20261108T143000Z_1.log.xz";

fn files_ending(dir: &std::path::Path, end: &str, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            files_ending(&p, end, out);
        } else if p.to_string_lossy().ends_with(end) {
            out.push(p);
        }
    }
}

/// A last chunk that arrived but was not sealed: the sealing step fails with an I/O error (here: the
/// `.sealing` path is blocked by a directory), the part keeps every byte, and after the cause is gone no request
/// can finish the upload. Expected: a retry of the last chunk (or a restart at offset 0) completes the file.
#[tokio::test]
async fn a_last_chunk_whose_sealing_failed_can_be_finished_afterwards() {
    let t = setup().await;
    let bytes: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
    let (s, _) = put(&t, LOG, &bytes, 0, &bytes[..400]).await;
    assert_eq!(s, StatusCode::OK);
    let mut parts = Vec::new();
    files_ending(&t.data, ".part", &mut parts);
    let [part] = &parts[..] else { panic!("one upload under way: {parts:?}") };
    let sealing = part
        .with_file_name(format!("{}.sealing", part.file_name().unwrap().to_string_lossy().trim_end_matches(".part")));
    std::fs::create_dir(&sealing).unwrap();
    let (s, _) = put(&t, LOG, &bytes, 400, &bytes[400..]).await;
    assert!(s.is_server_error(), "the sealing fails: {s}");
    std::fs::remove_dir(&sealing).unwrap();

    // the app asks where to resume, then sends what is missing (nothing) or the last chunk again
    let (_, b) = status(&t, &[LOG]).await;
    let received = b["files"][LOG]["received"].as_u64().unwrap() as usize;
    let (s, b) = put(&t, LOG, &bytes, received.min(400), &bytes[received.min(400)..]).await;
    let mut finished = s == StatusCode::CREATED;
    if !finished {
        // or start over from offset 0
        let (s0, _) = put(&t, LOG, &bytes, 0, &bytes[..400]).await;
        finished = s0 == StatusCode::OK || s0 == StatusCode::CREATED;
        let (s1, _) = put(&t, LOG, &bytes, 400, &bytes[400..]).await;
        finished = finished && s1 == StatusCode::CREATED;
    }
    assert!(finished, "stuck: status says received {received} of 1000; retry answered {s} {b}");
}

/// What a car's `uploading/` folder holds.
fn uploading(t: &T) -> Vec<String> {
    let dir = t.data.join("can/abcdef123456/uploading");
    std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
}

/// Ties the token to its car, as the first upload does: a test that makes the car's folder itself comes before one, and a
/// folder nobody's token is tied to is another car's.
async fn tie(t: &T) {
    let token = t.up.tokens.find(&t.token).await.unwrap();
    assert_eq!(t.up.tokens.tie(&token, "abcdef123456").await.unwrap(), "abcdef123456");
}

fn log_bytes(i: u32) -> Vec<u8> {
    format!("made-up CAN log {i}\n").repeat(5000).into_bytes()
}

/// A file that comes whole in one request is sealed once and put in its place, and nothing is left beside it.
#[tokio::test]
async fn a_file_that_comes_whole_is_written_once() {
    use vault::disk::{Op, watch};
    let t = setup().await;
    let can = t.data.join("can");
    let w = watch(&can);
    let side = format!("{LOG}.json");
    for (name, bytes) in [(LOG, log_bytes(1)), (side.as_str(), br#"{"made":"up"}"#.to_vec())] {
        let from = w.ops().len();
        let (s, b) = put(&t, name, &bytes, 0, &bytes).await;
        assert_eq!((s, b["received"].as_u64()), (StatusCode::CREATED, Some(bytes.len() as u64)), "{b}");
        assert_eq!(uploading(&t), Vec::<String>::new());
        let ops = w.ops().split_off(from);
        let sealing = can.join(format!("abcdef123456/uploading/{name}.sealing"));
        let placed = Op::Rename(sealing, can.join(format!("abcdef123456/{name}")));
        assert_eq!(ops.iter().filter(|o| **o == placed).count(), 1, "{ops:#?}");
        assert_eq!(t.up.store.read(name).await.unwrap().unwrap().as_slice(), bytes.as_slice());
    }
    w.end();
    assert_eq!(t.up.store.log_count("abcdef123456").await.unwrap(), 1);
}

/// What came whole and may not be kept is refused as one that came in pieces is, before anything of it is written (the
/// `.sealing` it would be written to is blocked by a directory here, which would be another error).
#[tokio::test]
async fn a_whole_file_that_is_refused_is_never_written() {
    let t = setup().await;
    let store = &t.up.store;
    let side = format!("{LOG}.json");
    let log = log_bytes(1);
    let up_dir = t.data.join("can/abcdef123456/uploading");
    let blocked = [side.as_str(), LOG].map(|n| format!("{n}.sealing"));
    for b in &blocked {
        std::fs::create_dir_all(up_dir.join(b)).unwrap();
    }
    let sha = |b: &[u8]| hex::encode(Sha256::digest(b));
    let trimmed = [b"SMTRIM1\n".as_slice(), &log].concat();
    let refused = [
        (LOG, log.clone(), sha(b"another file"), "sha256_mismatch"),
        (LOG, trimmed.clone(), sha(&trimmed), "bad_log"),
        (side.as_str(), b"not json".to_vec(), sha(b"not json"), "bad_sidecar"),
        (side.as_str(), b"{}".to_vec(), sha(b"another file"), "sha256_mismatch"),
    ];
    for (name, bytes, sha, code) in refused {
        let len = bytes.len() as u64;
        let e = store.receive(name, bytes.into(), 0, len, &sha).await.unwrap_err();
        assert_eq!((e.status.as_u16(), e.code, e.received), (422, code, Some(0)), "{name}");
        assert!(!store.exists(name));
        let mut left = uploading(&t);
        left.sort();
        assert_eq!(left, blocked, "{name}: {code}");
    }
}

/// The sealing of a file that came whole fails with an I/O error: it is not here, nothing says it is on its way, and
/// the same request again takes it.
#[tokio::test]
async fn a_whole_file_whose_sealing_failed_is_sent_again() {
    let t = setup().await;
    tie(&t).await;
    let bytes = log_bytes(1);
    let sealing = t.data.join(format!("can/abcdef123456/uploading/{LOG}.sealing"));
    std::fs::create_dir_all(&sealing).unwrap();
    let (s, _) = put(&t, LOG, &bytes, 0, &bytes).await;
    assert!(s.is_server_error(), "the sealing fails: {s}");
    let (_, b) = status(&t, &[LOG]).await;
    assert_eq!((b["files"][LOG]["state"].as_str(), b["files"][LOG]["received"].as_u64()), (Some("missing"), Some(0)));
    std::fs::remove_dir(&sealing).unwrap();
    let (s, b) = put(&t, LOG, &bytes, 0, &bytes).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(t.up.store.read(LOG).await.unwrap().unwrap().as_slice(), bytes.as_slice());
    assert_eq!(uploading(&t), Vec::<String>::new());
}

/// Bad copies replaced by files that came whole: the first one is kept in `quarantine/`, and the name always holds the
/// newest whole copy.
#[tokio::test]
async fn a_whole_replacement_keeps_the_first_bad_copy() {
    let t = setup().await;
    let store = &t.up.store;
    let copies = [1, 2, 3].map(log_bytes);
    for (i, b) in copies.iter().enumerate() {
        let sha = hex::encode(Sha256::digest(b));
        let r = store.receive_replacing(LOG, b.clone().into(), 0, b.len() as u64, &sha, i > 0).await.unwrap();
        assert!(r.complete && !r.already);
        assert_eq!(r.replaced, i > 0);
        assert_eq!(store.read(LOG).await.unwrap().unwrap().as_slice(), b.as_slice());
    }
    assert_eq!(store.quarantined("abcdef123456").await, vec![LOG.to_string()]);
    assert_eq!(store.read_quarantined(LOG).await.unwrap().unwrap().as_slice(), copies[0].as_slice());
    assert_eq!(store.log_count("abcdef123456").await.unwrap(), 1, "a replacement is not a new log");
    assert_eq!(uploading(&t), Vec::<String>::new());
}

/// A file being sealed counts as on its way, so its name is no gap meanwhile; a `.sealing` a crash left does not.
#[tokio::test]
async fn a_whole_file_is_on_its_way_while_it_is_sealed_and_a_left_over_is_not() {
    use std::sync::Mutex;
    use vault::disk::{Op, watch};
    const KEY: &str = "abcdef123456";
    let t = setup().await;
    tie(&t).await;
    let can = t.data.join("can");
    let left = "abcdef123456_20261108T150000Z_2.log.xz";
    std::fs::create_dir_all(can.join(KEY).join("uploading")).unwrap();
    std::fs::write(can.join(KEY).join(format!("uploading/{left}.sealing")), b"cut off").unwrap();
    assert!(t.up.store.uploading(KEY).await.is_empty());

    // looked at just before the file sealed takes its place
    let seen = Arc::new(Mutex::new(Vec::new()));
    let w = watch(&can);
    let (store, saw, place) = (t.up.store.clone(), seen.clone(), can.join(KEY).join(LOG));
    w.stop_at(move |o| {
        if matches!(o, Op::Rename(_, to) if *to == place) {
            saw.lock().unwrap().push((store.uploading_here(KEY), store.part_exists(LOG)));
        }
        None
    });
    let bytes = log_bytes(1);
    let (s, b) = put(&t, LOG, &bytes, 0, &bytes).await;
    w.end();
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let on_its_way = std::collections::HashSet::from([LOG.to_string()]);
    assert_eq!(*seen.lock().unwrap(), vec![(on_its_way, false)], "sealed with no part of it written");
    assert!(t.up.store.uploading(KEY).await.is_empty());
}
