//! The made-up CAN Bridges: each car's logs made by `synth` as its day goes (a log a minute, the car kept awake so
//! it always has one), each uploaded over the real upload port when its minute is over, then its signed sidecar, as
//! the bridge sends them.
//!
//! Before the run each car's bridge sends its history at once, as one back from days away does: days of logs of the
//! same car and key (its chain unbroken into the live logs). In the run a log is a mark from the moment it is due,
//! before it is delivered: its Overview must show the log's newest sample. The bridges come from several loopback
//! addresses (the server counts its limits per client address, and a fleet's bridges are each on their own
//! network), at most 8 cars to an address.

use crate::http::{Resp, Tls, request_from};
use crate::state::{S, Uploading, with};
use crate::util::{Res, Stop, nap, now_ms, stopped};
use sha2::{Digest, Sha256};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// The bridge sends a log when it is closed: a second and a half after its last frame.
pub const SEND_AFTER_MS: u64 = 1_500;
/// Cars to a loopback address.
pub const CARS_PER_ADDRESS: usize = 8;
/// Uploads at once from one address (the upload port takes at most 32 connections per address).
const SLOTS_PER_ADDRESS: usize = 24;

pub struct Uploader {
    pub tls: Tls,
    pub port: u16,
    pub src: Option<Ipv4Addr>,
    pub slots: Semaphore,
}

/// The uploaders, one per loopback address.
pub struct Pool(pub Vec<Arc<Uploader>>);

impl Pool {
    /// Enough addresses for `cars` bridges (and the spares on the first): 127.0.0.10, .11, ...
    pub fn new(tls: &Tls, port: u16, cars: usize) -> Pool {
        let n = cars.div_ceil(CARS_PER_ADDRESS).clamp(1, 200);
        Pool(
            (0..n)
                .map(|i| {
                    Arc::new(Uploader {
                        tls: tls.clone(),
                        port,
                        src: Some(Ipv4Addr::new(127, 0, 0, 10 + i as u8)),
                        slots: Semaphore::new(SLOTS_PER_ADDRESS),
                    })
                })
                .collect(),
        )
    }

    pub fn for_car(&self, i: usize) -> Arc<Uploader> {
        let n = self.0.len().max(1);
        self.0[(i / CARS_PER_ADDRESS) % n].clone()
    }
}

/// How a delivery went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivered {
    Stored,
    /// The server had it already (a try that timed out had stored it): delivered all the same.
    AlreadyHere,
}

impl Uploader {
    /// One chunk: `bytes[offset..]` of a file of `bytes.len()` (its SHA-256 the whole file's, as the bridge sends).
    pub async fn put(&self, token: &str, name: &str, bytes: &[u8], offset: usize, sha: &str) -> Res<Resp> {
        let _slot = self.slots.acquire().await.map_err(|e| e.to_string())?;
        let h = [
            ("Authorization", format!("Bearer {token}")),
            ("Content-Type", "application/octet-stream".to_string()),
            ("Upload-Offset", offset.to_string()),
            ("Upload-Length", bytes.len().to_string()),
            ("Upload-SHA256", sha.to_string()),
        ];
        let body = bytes.get(offset..).unwrap_or(&[]);
        request_from(
            &self.tls,
            self.src,
            self.port,
            "POST",
            &format!("/api/can/logs/{name}"),
            &h,
            body,
            Duration::from_secs(120),
        )
        .await
    }

    /// Sends a file until the server has it (or the run stops): waits out a restart, `429` and `503 moving`, goes on
    /// from where the server says it is after a try that broke part way (`409 offset_mismatch`), tries again while an
    /// earlier try is still being written (`409 busy`). `seen` is told each answer. `Err` with the server's code when
    /// it refuses the file for good.
    pub async fn deliver(
        &self,
        token: &str,
        name: &str,
        bytes: &[u8],
        s: &S,
        stop: &mut Stop,
        mut seen: impl FnMut(&str),
    ) -> Res<Delivered> {
        let sha = hex::encode(Sha256::digest(bytes));
        let mut tries = 0u32;
        let mut offset = 0usize;
        loop {
            if stopped(stop) {
                return Err("stopped".into());
            }
            seen(SENT);
            let r = self.put(token, name, bytes, offset, &sha).await;
            let wait = match r {
                Ok(r) if r.ok() => {
                    seen("ok");
                    let already = r.json()["already"].as_bool() == Some(true);
                    if already {
                        count(s, "2xx already here");
                    }
                    return Ok(if already { Delivered::AlreadyHere } else { Delivered::Stored });
                }
                Ok(r) if r.status == 429 || r.status == 503 => {
                    let what = format!("{} {}", r.status, r.code());
                    count(s, &what);
                    seen(&what);
                    r.retry_after().unwrap_or(Duration::from_secs(5)).min(Duration::from_secs(60))
                }
                Ok(r) if r.status == 409 && (r.code() == "offset_mismatch" || r.code() == "busy") => {
                    let what = format!("409 {}", r.code());
                    count(s, &what);
                    seen(&what);
                    if let Some(at) = r.json()["received"].as_u64() {
                        // (a file all here but not sealed is sealed by any chunk: its last byte)
                        offset = (at as usize).min(bytes.len().saturating_sub(1));
                    }
                    Duration::from_secs(1)
                }
                Ok(r) if r.status >= 500 => {
                    let what = format!("{} {}", r.status, r.code());
                    count(s, &what);
                    seen(&what);
                    Duration::from_secs(2)
                }
                Ok(r) => {
                    let what = format!("{} {}", r.status, r.code());
                    count(s, &what);
                    seen(&what);
                    return Err(what);
                }
                Err(e) => {
                    // (the server is restarting, or busy past the timeout)
                    count(s, "unreachable");
                    seen(&format!("unreachable: {}", e.chars().take(80).collect::<String>()));
                    Duration::from_secs(1)
                }
            };
            tries += 1;
            if tries > 5000 {
                return Err("gave up".into());
            }
            nap(stop, wait).await;
        }
    }
}

/// What `seen` is told as a try is sent (its answer follows).
pub const SENT: &str = "sent, no answer yet";

fn count(s: &S, what: &str) {
    with(s, |sh| *sh.upload_errors.entry(what.to_string()).or_default() += 1);
}

/// The time of a log's newest sample as the server keeps it (the start of the second of its newest frame), less a
/// second: the last second of a log may hold only a frame or two the Now has no value of. `None` when it has no
/// frame.
pub fn newest_sample_ms(bytes: &[u8]) -> Option<u64> {
    let mut newest = 0u64;
    logfmt::read_lines(bytes, logfmt::Limits::default(), |l| {
        if let logfmt::Line::Frame(f) = l {
            newest = newest.max(f.time_us);
        }
    })
    .ok()?;
    (newest > 0).then(|| (newest / 1000) / 1000 * 1000 - 1000)
}

/// One measured car's bridge.
pub struct Bridge {
    pub car: String,
    pub token: String,
    pub logs: Option<synth::Logs>,
    /// A log made already and not sent (the first after the history).
    pub first: Option<synth::LogFile>,
    pub up: Arc<Uploader>,
    /// Its CAN logger stops for good at this time (the car's API data goes on).
    pub stops_at_ms: Option<u64>,
}

/// The car's scenario: awake all along (a log every minute) from `start_ms`, at the light rates or the car's own
/// (`full`: frames 10 ms to 1 s apart).
pub fn scenario(seed: u64, car: u32, start_ms: u64, days: u32, full: bool) -> synth::Scenario {
    synth::Scenario::new(seed)
        .car(car)
        .start(start_ms)
        .days(days)
        .rates(if full { synth::Rates::Realistic } else { synth::Rates::Light })
        .xz_preset(1)
        .stays_awake(true)
}

/// The next log of a car (made on a blocking thread), with its newest sample's time when `target`.
async fn next_log(logs: synth::Logs, target: bool) -> Option<(synth::Logs, Option<(synth::LogFile, Option<u64>)>)> {
    tokio::task::spawn_blocking(move || {
        let mut it = logs;
        let l = it.next().map(|l| {
            let t = if target { newest_sample_ms(&l.bytes) } else { None };
            (l, t)
        });
        (it, l)
    })
    .await
    .ok()
}

/// Logs of the history sent at once by one bridge (as its `maxParallel` lets it).
const HISTORY_AT_ONCE: usize = 3;

/// Sends the car's history: its logs due before `until_ms`, at once (a few at a time, as the bridge does; made on a
/// thread of their own meanwhile). How many; the iterator goes on to the live logs.
pub async fn history(b: &mut Bridge, until_ms: u64, s: &S, stop: &mut Stop) -> Res<u64> {
    let Some(logs) = b.logs.take() else { return Ok(0) };
    let (tx, mut rx) = tokio::sync::mpsc::channel::<synth::LogFile>(64);
    let maker = tokio::task::spawn_blocking(move || {
        let mut logs = logs;
        let mut pending = None;
        for log in logs.by_ref() {
            if log.end_ms + SEND_AFTER_MS >= until_ms {
                pending = Some(log);
                break;
            }
            if tx.blocking_send(log).is_err() {
                break;
            }
        }
        (logs, pending)
    });
    let mut n = 0;
    let mut sending = tokio::task::JoinSet::new();
    let mut failed = None;
    while let Some(log) = rx.recv().await {
        while sending.len() >= HISTORY_AT_ONCE {
            if let Some(Ok(Err(e))) = sending.join_next().await {
                failed = Some(e);
            }
        }
        if failed.is_some() {
            break;
        }
        let (up, token, s2, mut stop2) = (b.up.clone(), b.token.clone(), s.clone(), stop.clone());
        sending.spawn(async move {
            up.deliver(&token, &log.name, &log.bytes, &s2, &mut stop2, |_| {}).await?;
            up.deliver(&token, &log.sidecar_name(), &log.sidecar_bytes(), &s2, &mut stop2, |_| {}).await?;
            with(&s2, |sh| sh.history_posted += 1);
            Ok::<(), String>(())
        });
        n += 1;
    }
    drop(rx);
    while let Some(r) = sending.join_next().await {
        if let Ok(Err(e)) = r {
            failed = Some(e);
        }
    }
    let (logs, pending) = maker.await.map_err(|e| e.to_string())?;
    if let Some(e) = failed {
        return Err(e);
    }
    if stopped(stop) {
        return Err("stopped".into());
    }
    b.logs = Some(logs);
    // (the first log not of the history goes back in front: it is the run's)
    b.first = pending;
    Ok(n)
}

/// Uploads the car's logs as their minutes end, until the run stops (or its logger stops). Logs due before
/// `live_from_ms` are the backlog (sent at once, not measured).
pub async fn run(mut b: Bridge, s: S, mut stop: Stop, live_from_ms: u64) {
    let mut logs = b.logs.take();
    let mut first = b.first.take();
    loop {
        let (log, target) = match first.take() {
            Some(l) => {
                let t = tokio::task::spawn_blocking({
                    let bytes = l.bytes.clone();
                    move || newest_sample_ms(&bytes)
                })
                .await
                .ok()
                .flatten();
                (l, t)
            }
            None => {
                let Some(it) = logs.take() else { return };
                let Some((it, next)) = next_log(it, true).await else { return };
                logs = Some(it);
                let Some(l) = next else {
                    with(&s, |sh| sh.note(format!("{}: its scenario ran out of days", b.car)));
                    return;
                };
                l
            }
        };
        let due = log.end_ms + SEND_AFTER_MS;
        let now = now_ms();
        if due > now && nap(&mut stop, Duration::from_millis(due - now)).await {
            return;
        }
        if let Some(at) = b.stops_at_ms
            && due >= at
        {
            with(&s, |sh| {
                if let Some(t) = sh.cars.get_mut(&b.car) {
                    t.logger_stopped_ms = Some(now_ms());
                }
                sh.note(format!("{}: its CAN logger stopped (its API data goes on)", b.car));
            });
            return;
        }
        let measured = due >= live_from_ms;
        if measured {
            let target = target.unwrap_or(log.end_ms.saturating_sub(5_000));
            with(&s, |sh| {
                sh.mark(&b.car, target, due, log.name.clone());
                if let Some(t) = sh.cars.get_mut(&b.car) {
                    t.uploading =
                        Some(Uploading { what: log.name.clone(), due_ms: due, tries: 0, last: String::new() });
                }
            });
        }
        let (car, s2) = (b.car.clone(), s.clone());
        let seen = move |what: &str| {
            if !measured {
                return;
            }
            with(&s2, |sh| {
                if let Some(u) = sh.cars.get_mut(&car).and_then(|t| t.uploading.as_mut()) {
                    if what == SENT {
                        u.tries += 1;
                    }
                    u.last = what.to_string();
                }
            });
        };
        if let Err(e) = b.up.deliver(&b.token, &log.name, &log.bytes, &s, &mut stop, seen).await {
            if stopped(&stop) {
                return;
            }
            // (its mark stays: a log refused for good is never shown, and that is a stall)
            with(&s, |sh| sh.note(format!("{}: log {} refused: {e}", b.car, log.name)));
            continue;
        }
        if measured {
            with(&s, |sh| sh.accepted(&b.car, &log.name, due));
        } else {
            with(&s, |sh| sh.backlog_posted += 1);
        }
        let side = log.sidecar_bytes();
        if let Err(e) = b.up.deliver(&b.token, &log.sidecar_name(), &side, &s, &mut stop, |_| {}).await {
            if stopped(&stop) {
                return;
            }
            with(&s, |sh| sh.note(format!("{}: sidecar of {} refused: {e}", b.car, log.name)));
        }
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
    let sc = scenario(seed, car, start_ms, 1, false);
    let key = sc.vehicle_key();
    let until = start_ms + hours * 3_600_000;
    let logs: Vec<synth::LogFile> =
        tokio::task::spawn_blocking(move || sc.logs().take_while(|l| l.end_ms <= until).collect())
            .await
            .map_err(|e| e.to_string())?;
    for log in logs {
        up.deliver(&token, &log.name, &log.bytes, &s, &mut stop, |_| {}).await?;
        up.deliver(&token, &log.sidecar_name(), &log.sidecar_bytes(), &s, &mut stop, |_| {}).await?;
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logs_target_is_its_newest_frame_not_its_end() {
        let sc = scenario(3, 1, 1_780_000_000_000, 1, false);
        for log in sc.logs().take(5) {
            let t = newest_sample_ms(&log.bytes);
            let Some(t) = t else { continue };
            assert!(t <= log.end_ms, "{t} {}", log.end_ms);
            assert!(t + 1000 >= log.start_ms, "{t} {}", log.start_ms);
            assert_eq!(t % 1000, 0);
        }
    }
}
