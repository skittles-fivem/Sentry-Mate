//! The made-up CAN Bridges: each car's logs made by `synth` as its day goes (a log a minute, the car kept awake so
//! it always has one), each uploaded over the real upload port when its minute is over, then its signed sidecar, as
//! the bridge sends them. A log posted is a mark: its Overview must show its newest values.

use crate::http::{Resp, Tls, request};
use crate::state::{S, with};
use crate::util::{Res, Stop, nap, now_ms, stopped};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// How far before a log's end its newest values are taken to be (the Now's `at_ms` is its newest sample; a quiet
/// message's last frame may be a little before the log's end).
const LOG_SLACK_MS: u64 = 5_000;

pub struct Uploader {
    pub tls: Tls,
    pub port: u16,
    /// The upload port takes at most 32 connections per address: the made-up bridges all come from 127.0.0.1.
    pub slots: Semaphore,
}

impl Uploader {
    pub async fn put(&self, token: &str, name: &str, bytes: &[u8]) -> Res<Resp> {
        let _slot = self.slots.acquire().await.map_err(|e| e.to_string())?;
        let h = [
            ("Authorization", format!("Bearer {token}")),
            ("Content-Type", "application/octet-stream".to_string()),
            ("Upload-Offset", "0".to_string()),
            ("Upload-Length", bytes.len().to_string()),
            ("Upload-SHA256", hex::encode(Sha256::digest(bytes))),
        ];
        request(&self.tls, self.port, "POST", &format!("/api/can/logs/{name}"), &h, bytes, Duration::from_secs(120))
            .await
    }

    /// Sends a file until the server has it (or the run stops): waits out a restart, `429` and `503 moving`.
    /// `Err` with the server's code when it refuses the file for good.
    pub async fn deliver(&self, token: &str, name: &str, bytes: &[u8], s: &S, stop: &mut Stop) -> Res<()> {
        let mut tries = 0u32;
        loop {
            if stopped(stop) {
                return Err("stopped".into());
            }
            let wait = match self.put(token, name, bytes).await {
                Ok(r) if r.ok() => return Ok(()),
                Ok(r) if r.status == 429 || r.status == 503 => {
                    count(s, &format!("{} {}", r.status, r.code()));
                    r.retry_after().unwrap_or(Duration::from_secs(5)).min(Duration::from_secs(60))
                }
                Ok(r) if r.status >= 500 => {
                    count(s, &format!("{} {}", r.status, r.code()));
                    Duration::from_secs(2)
                }
                Ok(r) => {
                    count(s, &format!("{} {}", r.status, r.code()));
                    return Err(format!("{} {}", r.status, r.code()));
                }
                Err(_) => {
                    // (the server is restarting, or busy past the timeout)
                    count(s, "unreachable");
                    Duration::from_secs(1)
                }
            };
            tries += 1;
            if tries > 2000 {
                return Err("gave up".into());
            }
            nap(stop, wait).await;
        }
    }
}

fn count(s: &S, what: &str) {
    with(s, |sh| *sh.upload_errors.entry(what.to_string()).or_default() += 1);
}

/// One measured car's bridge.
pub struct Bridge {
    pub car: String,
    pub token: String,
    pub scenario: synth::Scenario,
}

/// The car's scenario: awake all along (a log every minute), its day starting `backlog` before now.
pub fn scenario(seed: u64, car: u32, start_ms: u64, days: u32) -> synth::Scenario {
    synth::Scenario::new(seed)
        .car(car)
        .start(start_ms)
        .days(days)
        .rates(synth::Rates::Light)
        .xz_preset(1)
        .stays_awake(true)
}

/// Uploads the car's logs as their minutes end, until the run stops. Logs older than `live_from_ms` are the
/// backlog (sent at once, not measured).
pub async fn run(b: Bridge, up: Arc<Uploader>, s: S, mut stop: Stop, live_from_ms: u64) {
    let mut logs = Some(b.scenario.logs());
    loop {
        let Some(it) = logs.take() else { return };
        let made = tokio::task::spawn_blocking(move || {
            let mut it = it;
            let l = it.next();
            (it, l)
        })
        .await;
        let Ok((it, next)) = made else { return };
        logs = Some(it);
        let Some(log) = next else {
            with(&s, |sh| sh.note(format!("{}: its scenario ran out of days", b.car)));
            return;
        };
        // the bridge sends a log when it is closed: a second or two after its last frame
        let due = log.end_ms + 1_500;
        let now = now_ms();
        if due > now && nap(&mut stop, Duration::from_millis(due - now)).await {
            return;
        }
        if let Err(e) = up.deliver(&b.token, &log.name, &log.bytes, &s, &mut stop).await {
            if stopped(&stop) {
                return;
            }
            with(&s, |sh| sh.note(format!("{}: log {} refused: {e}", b.car, log.name)));
            continue;
        }
        let side = log.sidecar_bytes();
        if let Err(e) = up.deliver(&b.token, &log.sidecar_name(), &side, &s, &mut stop).await {
            if stopped(&stop) {
                return;
            }
            with(&s, |sh| sh.note(format!("{}: sidecar of {} refused: {e}", b.car, log.name)));
        }
        let backlog = log.end_ms < live_from_ms;
        with(&s, |sh| {
            if backlog {
                sh.backlog_posted += 1;
            } else {
                sh.posted += 1;
                sh.posted_minute += 1;
                sh.mark(&b.car, log.end_ms.saturating_sub(LOG_SLACK_MS), log.name.clone());
            }
        });
    }
}

/// A bridge whose key no car has yet (the chaos ties it to cars and takes it away): its `hours` of logs from
/// `start_ms`, sent once. Its key.
#[allow(clippy::too_many_arguments)]
pub async fn spare_key(
    seed: u64,
    car: u32,
    start_ms: u64,
    hours: u64,
    token: String,
    up: Arc<Uploader>,
    s: S,
    mut stop: Stop,
) -> Res<String> {
    let sc = scenario(seed, car, start_ms, 1);
    let key = sc.vehicle_key();
    let until = start_ms + hours * 3_600_000;
    let logs: Vec<synth::LogFile> =
        tokio::task::spawn_blocking(move || sc.logs().take_while(|l| l.end_ms <= until).collect())
            .await
            .map_err(|e| e.to_string())?;
    for log in logs {
        up.deliver(&token, &log.name, &log.bytes, &s, &mut stop).await?;
        up.deliver(&token, &log.sidecar_name(), &log.sidecar_bytes(), &s, &mut stop).await?;
    }
    Ok(key)
}
