//! Watching the Overview as the pages do: the live stream (`/api/v1/events`, its `now` events: a car's first is its
//! whole Now, later ones what changed) opened again 3 s after it drops (`retry: 3000`), and the Overview's REST
//! answers read beside it. A car whose oldest waiting mark is older than the threshold is a stall: what the server
//! was doing is captured at once into a report of its own, and again every minute while it lasts.

use crate::http::{Item, Web, sse};
use crate::server::Server;
use crate::state::{S, STALL_MS, with};
use crate::util::{Res, Stop, nap, now_ms, stopped, utc};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, mpsc};

/// A stream that sent nothing (not even its 15 s keep-alive) for this long is taken as dead and opened again.
const SILENT: Duration = Duration::from_secs(40);

pub async fn events(web: Arc<Web>, s: S, mut stop: Stop) {
    while !stopped(&stop) {
        let opened = sse(web.tls(), web.port, "/api/v1/events", &web.cookie(), Duration::from_secs(30)).await;
        let mut stream = match opened {
            Ok((200, Some(st))) => st,
            Ok((status, _)) => {
                with(&s, |sh| *sh.sse.refused.entry(status).or_default() += 1);
                if status == 401 {
                    let _ = web.sign_in().await;
                }
                nap(&mut stop, Duration::from_secs(3)).await;
                continue;
            }
            Err(e) => {
                with(&s, |sh| sh.sse.last_error = e);
                nap(&mut stop, Duration::from_secs(3)).await;
                continue;
            }
        };
        with(&s, |sh| {
            sh.sse.connected = true;
            sh.sse.connects += 1;
            sh.sse.last_byte_ms = now_ms();
        });
        let why = loop {
            let next = tokio::select! {
                r = tokio::time::timeout(SILENT, stream.next()) => r,
                _ = stop.changed() => break "stopped".to_string(),
            };
            match next {
                Err(_) => {
                    with(&s, |sh| sh.sse.silent_drops += 1);
                    break format!("silent for {} s", SILENT.as_secs());
                }
                Ok(Err(e)) => break e,
                Ok(Ok(Item::Comment)) => with(&s, |sh| sh.sse.last_byte_ms = now_ms()),
                Ok(Ok(Item::Event { name, data })) => {
                    let now = now_ms();
                    let j: Value =
                        if name == "now" { serde_json::from_str(&data).unwrap_or(Value::Null) } else { Value::Null };
                    with(&s, |sh| {
                        sh.sse.last_byte_ms = now;
                        sh.sse.events += 1;
                        if name == "now" {
                            sh.sse.now_events += 1;
                            if let (Some(car), Some(at)) = (j["car"].as_str(), j["now"]["at_ms"].as_u64()) {
                                sh.shown(car, at);
                            } else if let Some(car) = j["car"].as_str()
                                && let Some(t) = sh.cars.get_mut(car)
                            {
                                t.sse_seen_ms = now;
                            }
                        }
                    });
                }
            }
        };
        with(&s, |sh| {
            sh.sse.connected = false;
            if why != "stopped" {
                sh.sse.drops += 1;
                sh.sse.last_error = why;
            }
        });
        // the pages' EventSource opens it again after `retry: 3000`
        nap(&mut stop, Duration::from_secs(3)).await;
    }
}

/// What a stall capture needs.
pub struct Capture {
    pub web: Arc<Web>,
    pub s: S,
    pub server: Arc<AsyncMutex<Server>>,
    pub dir: PathBuf,
    pub grace_ms: u64,
}

/// Looks for stalls 5 times a second; captures each (and again every minute while it lasts, up to 5 times).
pub async fn stalls(c: Arc<Capture>, mut stop: Stop) {
    let (tx, mut rx) = mpsc::channel::<usize>(1024);
    let c2 = c.clone();
    // one capture at a time: the server is already in trouble, and its reads are paced
    let worker = tokio::spawn(async move {
        while let Some(i) = rx.recv().await {
            if let Err(e) = capture(&c2, i).await {
                with(&c2.s, |sh| sh.note(format!("stall {i}: capture failed: {e}")));
            }
        }
    });
    let threshold = STALL_MS.load(Ordering::Relaxed);
    while !nap(&mut stop, Duration::from_millis(200)).await {
        let now = now_ms();
        let mut todo = Vec::new();
        with(&c.s, |sh| {
            let running = sh.running_names();
            let restart_near = sh.down_since.is_some() || now.saturating_sub(sh.last_up_ms) < c.grace_ms;
            let mut new = Vec::new();
            for (id, t) in sh.cars.iter_mut() {
                let Some(m) = t.marks.front_mut() else { continue };
                if now.saturating_sub(m.posted_ms) <= threshold {
                    continue;
                }
                if let Some(i) = m.stall.or(t.open_stall) {
                    m.stall = Some(i);
                    t.open_stall = Some(i);
                    continue;
                }
                new.push((id.clone(), m.what.clone(), m.target_ms, m.posted_ms));
            }
            for (car, what, target_ms, posted_ms) in new {
                let n = sh.stalls.len();
                let around_restart = restart_near
                    || sh.restarts.iter().any(|r| r.at_ms + r.down_ms + c.grace_ms >= posted_ms && r.at_ms <= now);
                sh.stalls.push(crate::state::Stall {
                    n,
                    car: car.clone(),
                    what,
                    target_ms,
                    posted_ms,
                    detected_ms: now,
                    ended_ms: None,
                    around_restart,
                    chaos_running: running.clone(),
                    report: String::new(),
                    verdict: String::new(),
                    captures: 0,
                    last_capture_ms: 0,
                });
                if let Some(t) = sh.cars.get_mut(&car) {
                    t.open_stall = Some(n);
                    if let Some(m) = t.marks.front_mut() {
                        m.stall = Some(n);
                    }
                }
                todo.push(n);
            }
            // again while it lasts
            for st in sh.stalls.iter_mut() {
                if st.ended_ms.is_none() && st.captures > 0 && st.captures < 5 && now >= st.last_capture_ms + 60_000 {
                    st.last_capture_ms = now;
                    todo.push(st.n);
                }
            }
        });
        for i in todo {
            if tx.try_send(i).is_err() {
                with(&c.s, |sh| sh.note(format!("stall {i}: capture queue full")));
            }
        }
    }
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(60), worker).await;
}

async fn read(web: &Web, path: &str) -> Value {
    match web.get(path).await {
        Ok(r) if r.ok() => r.json(),
        Ok(r) => json!({ "status": r.status, "code": r.code(), "body": r.short() }),
        Err(e) => json!({ "error": e }),
    }
}

async fn capture(c: &Capture, i: usize) -> Res<()> {
    let Some(st) = with(&c.s, |sh| sh.stalls.get(i).cloned()) else { return Ok(()) };
    let car = st.car.clone();
    let t0 = now_ms();
    let health = read(&c.web, "/api/v1/system/health").await;
    let rest_now = read(&c.web, &format!("/api/v1/cars/{car}/now")).await;
    let car_health = read(&c.web, &format!("/api/v1/cars/{car}/health")).await;
    let full = read(&c.web, "/api/v1/system/full-rebuild").await;
    let overview = read(&c.web, "/api/v1/integrations/overview").await;
    let row = overview["connections"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["id"] == format!("smo:{car}"))
        .cloned()
        .unwrap_or(Value::Null);
    let rest_at = rest_now["at_ms"].as_u64();
    let log = c.server.lock().await.log_tail(400);
    let (track, sse, running, done, restarts) = with(&c.s, |sh| {
        let t = sh.cars.get(&car).map(|t| {
            json!({
                "sse_at_ms": t.sse_at_ms, "sse_seen_ms": t.sse_seen_ms, "last_ack_ms": t.last_ack_ms,
                "waiting_marks": t.marks.len(),
                "oldest_waiting": t.marks.front().map(|m| json!({ "what": m.what, "target_ms": m.target_ms, "posted_ms": m.posted_ms })),
                "newest_waiting": t.marks.back().map(|m| json!({ "what": m.what, "target_ms": m.target_ms, "posted_ms": m.posted_ms })),
            })
        });
        let sse = json!({ "connected": sh.sse.connected, "connects": sh.sse.connects, "drops": sh.sse.drops,
                          "last_byte_ms": sh.sse.last_byte_ms, "events": sh.sse.events, "last_error": sh.sse.last_error });
        let done: Vec<Value> = sh.done.iter().rev().take(40).cloned().collect();
        let restarts: Vec<Value> = sh
            .restarts
            .iter()
            .rev()
            .take(5)
            .map(|r| json!({ "kind": r.kind, "at_ms": r.at_ms, "down_ms": r.down_ms }))
            .collect();
        (t, sse, sh.running_names(), done, restarts)
    });
    // the data is there but the stream did not carry it, or the data itself is behind
    let verdict = match rest_at {
        Some(a) if a >= st.target_ms => "stream: GET /cars/{car}/now has the data, the live stream did not carry it",
        Some(_) => "data: GET /cars/{car}/now is behind too (the engine has not made the Now yet)",
        None => "unknown: GET /cars/{car}/now did not answer",
    };
    let shot = json!({
        "at_ms": t0, "at": utc(t0), "took_ms": now_ms().saturating_sub(t0),
        "verdict": verdict, "rest_now_at_ms": rest_at, "rest_now_received_ms": rest_now["received_ms"],
        "rest_now_state": rest_now["state"], "car": track, "sse": sse, "chaos_running": running,
        "chaos_recent": done, "restarts": restarts,
        "system_health": health, "car_health": car_health, "full_rebuild": full, "overview_row": row,
        "server_log_tail": log.lines().collect::<Vec<_>>(),
    });
    let file = c.dir.join(format!("stall-{:04}-{car}.json", i + 1));
    let mut doc: Value = std::fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({ "stall": st.json(), "captures": [] }));
    if let Some(a) = doc["captures"].as_array_mut() {
        a.push(shot);
    }
    doc["stall"] = with(&c.s, |sh| sh.stalls.get(i).map(|s| s.json())).unwrap_or(Value::Null);
    std::fs::write(&file, serde_json::to_vec_pretty(&doc).unwrap_or_default()).map_err(|e| e.to_string())?;
    with(&c.s, |sh| {
        if let Some(s) = sh.stalls.get_mut(i) {
            if s.verdict.is_empty() {
                s.verdict = verdict.to_string();
            }
            s.report = file.display().to_string();
            s.captures += 1;
            s.last_capture_ms = now_ms();
        }
    });
    Ok(())
}

/// Reads the Overview's connections every 15 s: a car's CAN Bridge row whose `last_ok_ms` is far behind its last
/// accepted upload is counted (the connections page is behind, not the car's Overview).
pub async fn overview(web: Arc<Web>, s: S, mut stop: Stop) {
    while !nap(&mut stop, Duration::from_secs(15)).await {
        let Ok(r) = web.get("/api/v1/integrations/overview").await else { continue };
        if !r.ok() {
            continue;
        }
        let j = r.json();
        let read = j["read_ms"].as_u64().unwrap_or_else(now_ms);
        with(&s, |sh| {
            sh.overview_reads += 1;
            let mut behind = 0;
            for row in j["connections"].as_array().into_iter().flatten() {
                let Some(car) = row["id"].as_str().and_then(|i| i.strip_prefix("smo:")) else { continue };
                let Some(t) = sh.cars.get_mut(car) else { continue };
                let ok = row["last_ok_ms"].as_u64();
                t.overview_last_ok_ms = ok;
                if t.last_ack_ms > 0 && t.last_ack_ms + 30_000 < read && ok.is_none_or(|o| o + 30_000 < t.last_ack_ms) {
                    behind += 1;
                }
            }
            sh.overview_behind += behind;
        });
    }
}
