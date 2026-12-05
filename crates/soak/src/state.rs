//! What the run knows, shared by its parts: each car's posted data waiting to show on its Overview (marks), the
//! latencies, the stalls, the chaos actions running and done, the restarts, the live stream's health.

use crate::util::{lk, now_ms};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

/// The most latencies kept for the whole run's quantiles (the minute's are kept apart).
const LAT_KEEP: usize = 2_000_000;
/// The most marks a car keeps waiting (older ones are dropped and counted).
const MARKS_KEEP: usize = 2_000;
/// The chaos actions kept in the "recently done" ring.
const DONE_KEEP: usize = 300;

/// Data posted for a car that its Overview must show: shown once a `now` of the car on the live stream has an
/// `at_ms` at or past `target_ms`.
#[derive(Debug, Clone)]
pub struct Mark {
    pub target_ms: u64,
    pub posted_ms: u64,
    /// The log's name.
    pub what: String,
    pub stall: Option<usize>,
}

#[derive(Debug, Default)]
pub struct CarTrack {
    pub id: String,
    pub key: String,
    pub live: bool,
    pub marks: VecDeque<Mark>,
    pub marks_dropped: u64,
    /// The newest `now.at_ms` the live stream carried for the car, and when it came.
    pub sse_at_ms: u64,
    pub sse_seen_ms: u64,
    pub posted: u64,
    pub shown: u64,
    pub lat: Vec<u32>,
    pub open_stall: Option<usize>,
    pub last_ack_ms: u64,
    /// The Overview's connections row (`smo:<car>`): its `last_ok_ms` at the last look.
    pub overview_last_ok_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Stall {
    pub n: usize,
    pub car: String,
    pub what: String,
    pub target_ms: u64,
    pub posted_ms: u64,
    pub detected_ms: u64,
    pub ended_ms: Option<u64>,
    /// A server restart (or its grace after) overlapped it.
    pub around_restart: bool,
    pub chaos_running: Vec<String>,
    pub report: String,
    pub verdict: String,
    pub captures: u32,
    pub last_capture_ms: u64,
}

impl Stall {
    pub fn json(&self) -> Value {
        json!({
            "n": self.n, "car": self.car, "what": self.what, "target_ms": self.target_ms,
            "posted_ms": self.posted_ms, "detected_ms": self.detected_ms, "ended_ms": self.ended_ms,
            "lasted_ms": self.ended_ms.unwrap_or_else(now_ms).saturating_sub(self.posted_ms),
            "around_restart": self.around_restart, "chaos_running": self.chaos_running,
            "verdict": self.verdict, "report": self.report, "captures": self.captures,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Running {
    pub name: String,
    pub detail: String,
    pub started_ms: u64,
}

#[derive(Debug, Default, Clone)]
pub struct ActionStats {
    pub started: u64,
    pub ok: u64,
    pub refused: u64,
    pub failed: u64,
    pub outcomes: BTreeMap<String, u64>,
    pub max_ms: u64,
}

#[derive(Debug, Default)]
pub struct SseStats {
    pub connected: bool,
    pub connects: u64,
    pub drops: u64,
    pub silent_drops: u64,
    pub refused: BTreeMap<u16, u64>,
    pub last_byte_ms: u64,
    pub events: u64,
    pub now_events: u64,
    pub last_error: String,
}

#[derive(Debug, Clone)]
pub struct Restart {
    pub kind: &'static str,
    pub at_ms: u64,
    pub stop_ms: u64,
    pub down_ms: u64,
}

#[derive(Debug, Default)]
pub struct Shared {
    pub cars: BTreeMap<String, CarTrack>,
    pub running: BTreeMap<u64, Running>,
    pub next_running: u64,
    pub done: VecDeque<Value>,
    pub actions: BTreeMap<String, ActionStats>,
    pub restarts: Vec<Restart>,
    /// The server is being restarted since then.
    pub down_since: Option<u64>,
    pub last_up_ms: u64,
    pub sse: SseStats,
    pub stalls: Vec<Stall>,
    pub lat_all: Vec<u32>,
    pub lat_minute: Vec<u32>,
    pub posted_minute: u64,
    pub posted: u64,
    pub backlog_posted: u64,
    pub upload_errors: BTreeMap<String, u64>,
    pub live_frames: u64,
    pub live_ended: BTreeMap<String, u64>,
    pub overview_behind: u64,
    pub overview_reads: u64,
    pub notes: VecDeque<String>,
}

pub type S = Arc<Mutex<Shared>>;

impl Shared {
    pub fn mark(&mut self, car: &str, target_ms: u64, what: String) {
        let Some(t) = self.cars.get_mut(car) else { return };
        let now = now_ms();
        t.posted += 1;
        t.last_ack_ms = now;
        // (already shown: a live stream ahead of the log)
        if t.sse_at_ms >= target_ms {
            t.shown += 1;
            t.lat.push(0);
            return;
        }
        if t.marks.len() >= MARKS_KEEP {
            t.marks.pop_front();
            t.marks_dropped += 1;
        }
        t.marks.push_back(Mark { target_ms, posted_ms: now, what, stall: None });
    }

    /// A `now` of `car` with `at_ms` came on the live stream: the marks it shows are done.
    pub fn shown(&mut self, car: &str, at_ms: u64) {
        let now = now_ms();
        let Some(t) = self.cars.get_mut(car) else { return };
        t.sse_seen_ms = now;
        if at_ms <= t.sse_at_ms {
            return;
        }
        t.sse_at_ms = at_ms;
        let mut ended_stall = None;
        while t.marks.front().is_some_and(|m| m.target_ms <= at_ms) {
            let Some(m) = t.marks.pop_front() else { break };
            let lat = now.saturating_sub(m.posted_ms).min(u64::from(u32::MAX)) as u32;
            t.shown += 1;
            t.lat.push(lat);
            if t.lat.len() > 100_000 {
                t.lat.drain(..50_000);
            }
            if self.lat_all.len() < LAT_KEEP {
                self.lat_all.push(lat);
            }
            self.lat_minute.push(lat);
            if m.stall.is_some() {
                ended_stall = m.stall;
            }
        }
        if let Some(i) = ended_stall {
            // still behind: the newest waiting mark is as old as a stall's, so the stall goes on with it
            let threshold = STALL_MS.load(std::sync::atomic::Ordering::Relaxed);
            match t.marks.front_mut() {
                Some(m) if now.saturating_sub(m.posted_ms) > threshold => m.stall = Some(i),
                _ => {
                    t.open_stall = None;
                    if let Some(s) = self.stalls.get_mut(i) {
                        s.ended_ms = Some(now);
                    }
                }
            }
        }
    }

    pub fn begin(&mut self, name: &str, detail: String) -> u64 {
        self.next_running += 1;
        let id = self.next_running;
        self.running.insert(id, Running { name: name.into(), detail, started_ms: now_ms() });
        self.actions.entry(name.into()).or_default().started += 1;
        id
    }

    /// An action ended: `ok`, `refused:<code>` (the server said no, as it may) or `stopped` (the run ended first), or
    /// anything else (a failure).
    pub fn end(&mut self, id: u64, outcome: &str) {
        let Some(r) = self.running.remove(&id) else { return };
        let took = now_ms().saturating_sub(r.started_ms);
        let s = self.actions.entry(r.name.clone()).or_default();
        if outcome == "ok" {
            s.ok += 1;
        } else if outcome.starts_with("refused") || outcome == "stopped" {
            s.refused += 1;
        } else {
            s.failed += 1;
        }
        s.max_ms = s.max_ms.max(took);
        let key: String = outcome.chars().take(80).collect();
        *s.outcomes.entry(key).or_default() += 1;
        if self.done.len() >= DONE_KEEP {
            self.done.pop_front();
        }
        self.done.push_back(json!({ "action": r.name, "detail": r.detail, "started_ms": r.started_ms,
                                    "took_ms": took, "outcome": outcome }));
    }

    pub fn running_names(&self) -> Vec<String> {
        let now = now_ms();
        self.running
            .values()
            .map(|r| format!("{} {} ({} s)", r.name, r.detail, now.saturating_sub(r.started_ms) / 1000))
            .collect()
    }

    pub fn note(&mut self, s: String) {
        if self.notes.len() >= 200 {
            self.notes.pop_front();
        }
        self.notes.push_back(format!("{} {s}", crate::util::utc(now_ms())));
    }
}

/// The stall threshold (ms), set once at the start.
pub static STALL_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(5_000);

pub fn shared() -> S {
    Arc::new(Mutex::new(Shared::default()))
}

pub fn with<T>(s: &S, f: impl FnOnce(&mut Shared) -> T) -> T {
    f(&mut lk(s))
}
