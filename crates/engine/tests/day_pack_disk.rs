//! What packing a long day of real-size logs frees on disk, and what a page of logs costs before and after
//! (docs/plans/storage.md, "A long day's sidecars"). Made-up logs (random bytes, as hard to pack as an xz file) with
//! signed sidecars of a made-up key.
//!
//! `cargo test --release -p engine --test day_pack_disk -- --ignored --nocapture`; `PACK_LOGS` logs (700) of
//! `PACK_LOG_KB` KB (233).
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used, clippy::print_stdout)]

use engine::query::system::{LogFilter, logs_where};
use engine::query::{Paging, Period};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

const KEY: &str = "feedc0ffee42";
const DAY: &str = "2026-03-02";

fn env(name: &str, or: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or)
}

/// Log `i` of the day, a minute after the one before.
fn name(i: u64) -> String {
    format!("{KEY}_20260302T{:02}{:02}00Z_{}.log.xz", i / 60, i % 60, i + 1)
}

fn log_bytes(i: u64, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 32);
    let mut block = Sha256::digest(i.to_le_bytes());
    while out.len() < len {
        out.extend_from_slice(&block);
        block = Sha256::digest(block);
    }
    out.truncate(len);
    out
}

/// A sidecar as the bridge writes it.
fn sidecar(signer: &mut synth::Signer, i: u64, log: &[u8]) -> Vec<u8> {
    let n = name(i);
    let start = 1_772_409_600_000 + i * 60_000;
    let integrity = signer.sign(KEY, &n, log);
    serde_json::to_vec_pretty(&serde_json::json!({
        "format": "canbridge-columns-xz/2",
        "file": n,
        "start_wall_ms": start,
        "end_wall_ms": start + 60_000,
        "start_mono_ns": 5_000_000_000u64 + i * 60_000_000_000,
        "end_mono_ns": 65_000_000_000u64 + i * 60_000_000_000,
        "frames": 125_000 + i * 37 % 900,
        "dropped_chunks": 0,
        "closed_because": "rotate",
        "app_version": "0.2.150",
        "app_build": 150,
        "device": "Screenmate_One",
        "ts_source": "helper-receive",
        "jitter": { "median_ms": 1.2, "p99_ms": 6.0, "max_ms": 19.0, "measured": true },
        "bus": { "can0": "vehicle (inferred from IDs)", "can1": "chassis (inferred from IDs)" },
        "dbc": [{ "name": "Model3CAN.dbc", "source": "bundled" }],
        "integrity": integrity,
    }))
    .unwrap()
}

/// Files under `dir`, and what they take on disk (whole blocks).
fn on_disk(dir: &Path) -> (u64, u64) {
    let (mut files, mut bytes) = (0, 0);
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let m = e.metadata().unwrap();
        if m.is_dir() {
            let (f, b) = on_disk(&e.path());
            (files, bytes) = (files + f, bytes + b);
        } else {
            (files, bytes) = (files + 1, bytes + db::allocated(&m));
        }
    }
    (files, bytes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement: run with --release -- --ignored --nocapture"]
async fn measure_a_long_day_packed() {
    let count = env("PACK_LOGS", 700).clamp(50, 1440);
    let len = env("PACK_LOG_KB", 233).clamp(1, 8 << 10) as usize * 1000;
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let can = data.join("can");
    let store = Store::new(&can, v.clone());
    let judge = Judge::new(store.clone());
    let mut signer = synth::Signer::from_seed(b"a long day, packed");
    let mut side_bytes = 0;
    for i in 0..count {
        let log = log_bytes(i, len);
        let side = sidecar(&mut signer, i, &log);
        side_bytes += side.len();
        for (n, b) in [(name(i), log), (format!("{}.json", name(i)), side)] {
            let sha = hex::encode(Sha256::digest(&b));
            let whole = b.len() as u64;
            assert!(store.receive(&n, b.into(), 0, whole, &sha).await.unwrap().complete);
            judge.arrived(&n).await.unwrap();
        }
    }
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(model::Car {
            id: 0,
            name: "Made-up car".into(),
            vehicle_keys: vec![KEY.into()],
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(false),
            efficiency_wh_km: None,
            created_ms: 1_772_409_600_000,
            inputs: model::Inputs::SMO,
        })
        .unwrap()
        .id;

    // a server just started on the folder each time: nothing of the packs in memory (the system's file cache is warm)
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let median = |f: &dyn Fn(&Store) -> f64| {
        let mut all: Vec<f64> = (0..9).map(|_| f(&Store::new(&can, v.clone()))).collect();
        all.sort_by(f64::total_cmp);
        all[4]
    };
    let one_sidecar = |s: &Store| {
        let t = Instant::now();
        assert!(s.read_here(&format!("{}.json", name(count - 1))).unwrap().is_some());
        ms(t)
    };
    let page = |s: &Store| {
        let e = Engine::new(db.clone(), s.clone(), Options::default());
        // (the check results are read first: they are the same before and after)
        e.judge().book_here(KEY);
        let t = Instant::now();
        let rows = logs_where(&e, car, &Period::all(), &LogFilter::default(), &Paging::first(50)).unwrap().body.items;
        let took = ms(t);
        assert!(rows.len() == 50 && rows.iter().all(|r| r.format.as_deref() == Some("columns")));
        took
    };
    println!("{count} logs of {len} bytes, sidecars of {} bytes on average", side_bytes as u64 / count);
    println!("| | Files | On disk (bytes) | One sidecar, cold (ms) | A page of 50 logs, cold (ms) |");
    println!("|---|---:|---:|---:|---:|");
    tokio::task::block_in_place(|| {
        let line = |what: &str| {
            let (files, bytes) = on_disk(&can.join(KEY));
            println!("| {what} | {files} | {bytes} | {:.2} | {:.2} |", median(&one_sidecar), median(&page));
        };
        line("as uploaded");
        let t = Instant::now();
        let r = store.pack_day(KEY, DAY).unwrap();
        let took = ms(t);
        line("packed");
        let (files, was, now) = (r.files, r.before_bytes, r.after_bytes);
        println!("packing the day took {took:.0} ms: {files} files into one, {was} to {now} bytes");
        let t = Instant::now();
        assert_eq!(store.pack_day(KEY, DAY).unwrap().files, 0);
        println!("the next pass over it: {:.2} ms", ms(t));
    });
}
