//! Watching the Overview as the pages do: the live stream (`/api/v1/events`, its `now` events: a car's first is its
//! whole Now, later ones what changed, merged in as the page merges them) opened again 3 s after it drops
//! (`retry: 3000`), and the Overview's REST answers read beside it.
//!
//! A log is shown once the car's Now has a value read from the car (`sources` SMO: once API inputs feed the Now its
//! top-level `at_ms` moves with any of them) at the log's newest sample. A car whose oldest waiting log was due longer
//! ago than the threshold is a stall: what the server was doing is captured at once into a report of its own (by a
//! client of its own, unpaced, each capture slot's reads from a loopback address of its own, never waiting for the
//! run's hold on the server), and again every minute while it lasts: one capture of a car at a time, none while the
//! server is being restarted, and none of a stall that ended before its capture could begin. A stall's report gets
//! its end once the run saw it end.

use crate::http::{Item, Web, sse};
use crate::state::{PAGE_SLACK_MS, S, STALL_MS, with};
use crate::util::{Res, Stop, lk, nap, now_ms, stopped, utc};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A stream that sent nothing (not even its 15 s keep-alive) for this long is taken as dead and opened again.
const SILENT: Duration = Duration::from_secs(40);
/// Captures at once at most (at most one of each car: [`Queue`]).
const CAPTURES_AT_ONCE: usize = 16;
/// The reads a capture has out at once (`/system/health`, the car's Now and health, the full rebuild).
const READS_PER_CAPTURE: usize = 4;
/// The server's connections from one client address at most (`web::server::MAX_PER_ADDRESS`; the soak does not build
/// the web crate: a test reads it from the server's source). It drops a connection beyond without a word.
pub(crate) const SERVER_MAX_PER_ADDRESS: usize = 32;
/// Capture slot `n`'s reads come from 127.0.0.<this + n> (the server is on loopback): 16 captures of 4 reads each
/// from one address were over the server's limit, and the reads beyond it were reset, not answered.
pub(crate) const CAPTURE_SRC_BASE: u8 = 10;
// (one slot on each address, [`Slots`]: an address has a capture's reads at most, under the server's limit while
// neither changes)
const _: () = assert!(READS_PER_CAPTURE <= SERVER_MAX_PER_ADDRESS);
const _: () = assert!(CAPTURE_SRC_BASE as usize + CAPTURES_AT_ONCE <= 255);
/// A read reset or closed this soon after it went out, with no answer, was refused (the server dropped the
/// connection as it came, its limit per address say), not a server that took it and did not answer.
const REFUSED_MS: u64 = 50;
/// A REST Now with the log's values from the car whose own `at_ms` is this much older than the log was read while
/// the engine was writing it (a half-written Now): its values say nothing of whether the stream carried them.
const MID_MERGE_MS: u64 = 30_000;
/// A capture that waited longer than this for its slot is late: a repeat is left out (the stall's next minute's
/// comes), a stall's first is taken all the same and named late (`report.json`'s `captures`).
const LATE_MS: u64 = 30_000;
/// How long a capture waits for its reads beside `/now` and `/system/health` (the car's health, the full rebuild):
/// it is written once those two answered, with what the others said by then.
const EXTRA_WAIT: Duration = Duration::from_secs(5);
/// A read refused (or reset, or closed) this soon after a restart's server listened again is still that restart's.
const DOWN_SLACK_MS: u64 = 2_000;
/// A read out longer than this when a restart began had got no answer already: the server not answering it was not
/// the restart's, even when the restart's stop then cut it off.
const DOWN_LEAD_MS: u64 = 5_000;

/// Merges a `now` delta into the car's Now as the page does: a key set to null is gone, an object merged key by key,
/// but a value read from the car (`{ value, at_ms, sources }`) and anything else replaced whole.
pub fn merge(dst: &mut Value, delta: &Value) {
    match (dst, delta) {
        (Value::Object(d), Value::Object(p)) if !(p.contains_key("at_ms") && p.contains_key("value")) => {
            for (k, v) in p {
                if v.is_null() {
                    d.remove(k);
                    continue;
                }
                match d.get_mut(k) {
                    Some(x) if x.is_object() && v.is_object() => merge(x, v),
                    _ => {
                        d.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (d, p) => *d = p.clone(),
    }
}

/// The newest time of a value read from the car in a Now: each `{ value, at_ms, sources }` whose source is SMO. 0
/// when none. (Not the buses' times: a bus's `at_ms` is the end of its newest timeline span, and spans are built
/// from stored API data too, so API data alone moves it. Not `charge.plugged` either: when the car's own plug
/// value is missing the engine falls back to the TeslaMate one, stamped with the Now's top-level time, which API
/// data moves forward, and labelled with the origin of `charging`, SMO by default.)
pub fn smo_at(now: &Value) -> u64 {
    fresh_smo(&Value::Null, now)
}

/// The newest SMO time ([`smo_at`]) of the values in `now` (a `now` delta, a whole one, or a REST Now) that are not
/// in `base` as they are (the car's Now as the stream had it): what `now` brought. A Now's whole newest time can be a
/// log's before the one waited on (a log due later whose values are older): a `now` that brought nothing of the car
/// (API data alone, say) shows no log.
pub fn fresh_smo(base: &Value, now: &Value) -> u64 {
    fn walk(b: Option<&Value>, v: &Value, parent: &str, best: &mut u64) {
        match v {
            Value::Object(m) => {
                if let (Some(at), Some(src)) = (m.get("at_ms").and_then(Value::as_u64), m.get("sources"))
                    && m.contains_key("value")
                {
                    if b != Some(v) && src.as_array().is_some_and(|a| a.iter().any(|s| s["kind"] == "smo")) {
                        *best = (*best).max(at);
                    }
                    return;
                }
                for (k, x) in m {
                    if k != "inputs" && k != "buses" && !(parent == "charge" && k == "plugged") {
                        walk(b.and_then(|b| b.get(k)), x, k, best);
                    }
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    walk(b.and_then(|b| b.get(i)), x, parent, best);
                }
            }
            _ => {}
        }
    }
    let mut best = 0;
    walk(Some(base).filter(|b| !b.is_null()), now, "", &mut best);
    best
}

/// A `now` of `car` on the live stream (`now`: the event's, its first of the stream whole, then deltas): merged into
/// the car's Now as the page does, and shown by the values it brought ([`fresh_smo`]: new against the stream's Now,
/// or the stream's before for its first). `by`: `stream`, or `stream_opening` for one the stream sent as it opened
/// (before its `nows` event), a stall it ends labelled so ([`crate::state::Stall::restart_end`]).
pub fn stream_now(sh: &mut crate::state::Shared, car: &str, now: &Value, by: &'static str) {
    let Some(t) = sh.cars.get_mut(car) else { return };
    let smo = if t.now_doc.is_null() {
        let smo = fresh_smo(&t.prev_doc, now);
        t.now_doc = now.clone();
        smo
    } else {
        let smo = fresh_smo(&t.now_doc, now);
        merge(&mut t.now_doc, now);
        smo
    };
    t.sse_seen_ms = now_ms();
    if smo > 0 {
        t.smo_last_ms = smo;
    }
    let at = t.now_doc["at_ms"].as_u64();
    sh.shown_by(car, smo, at, by);
}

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
        let reopen = with(&s, |sh| {
            sh.sse.connected = true;
            sh.sse.connects += 1;
            sh.sse.last_byte_ms = now_ms();
            // (a new stream sends each car's whole Now first; what it brings is judged against the one before)
            for t in sh.cars.values_mut() {
                if !t.now_doc.is_null() {
                    t.prev_doc = std::mem::take(&mut t.now_doc);
                }
            }
            sh.reopen_begin()
        });
        // as the page does: the stream opens with each car's newest Now, then a `nows` event; only the cars not among
        // them are read over REST, complete or not, and each car's only with no `nows` in time ([`after_opening`])
        let mut opening = Some(Opening { cars: BTreeSet::new(), until: tokio::time::Instant::now() + NOWS_WAIT });
        let mut rest: Option<tokio::task::JoinHandle<()>> = None;
        let why = loop {
            let until = opening.as_ref().map_or_else(tokio::time::Instant::now, |o| o.until);
            let next = tokio::select! {
                r = tokio::time::timeout(SILENT, stream.next()) => r,
                () = tokio::time::sleep_until(until), if opening.is_some() => {
                    if let Some(o) = opening.take() {
                        rest = Some(recover(&web, &s, reopen, None, &o.cars));
                    }
                    continue;
                }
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
                    let j: Value = if name == "now" || name == "nows" {
                        serde_json::from_str(&data).unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    };
                    with(&s, |sh| {
                        sh.sse.last_byte_ms = now;
                        sh.sse.events += 1;
                        if name != "now" {
                            return;
                        }
                        sh.sse.now_events += 1;
                        // (the server's send time, when it says it: the stream's delivery apart from its lag)
                        if let Some(sent) = j["sent_ms"].as_u64() {
                            sh.delivered(sent, now);
                        }
                        let Some(car) = j["car"].as_str() else { return };
                        let by = if let Some(o) = &mut opening {
                            o.cars.insert(car.to_string());
                            sh.reopen_now(reopen);
                            "stream_opening"
                        } else {
                            "stream"
                        };
                        stream_now(sh, car, &j["now"], by);
                    });
                    // (a later `nows`, none is sent but as a stream opens, changes nothing)
                    if name == "nows"
                        && let Some(o) = opening.take()
                    {
                        let complete = j["complete"].as_bool().unwrap_or(false);
                        rest = Some(recover(&web, &s, reopen, Some(complete), &o.cars));
                    }
                }
            }
        };
        if let Some(rest) = rest {
            rest.abort();
        }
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

/// The cars' Nows read at once at most as a stream opens ([`rest_nows`]).
const REST_NOWS_AT_ONCE: usize = 8;
/// How long a stream that opened is given for its `nows` event before each car's Now is read over REST, as the
/// Overview gives it.
const NOWS_WAIT: Duration = Duration::from_secs(10);

/// A stream that opened, before its `nows` event: the cars it sent a `now` of, and until when it is waited for.
struct Opening {
    cars: BTreeSet<String>,
    until: tokio::time::Instant,
}

/// How a stream that opened brings each of `cars`' Now, as the Overview decides it (ui/shared/live.js, `settle`),
/// after its `nows` event said `complete` (`None`: none came within [`NOWS_WAIT`]) and it sent a `now` of each of
/// `received`: how (`nows_complete`, `nows_incomplete`, `sweep`), why (a sweep's: `no_nows`), and the cars to read
/// over REST (with a `nows` event, complete or not, only those not received, as the page reads no more: a car whose
/// opening Now is stale stays stalled here as it stays on the page; with none, every car).
pub(crate) fn after_opening(
    complete: Option<bool>,
    cars: Vec<String>,
    received: &BTreeSet<String>,
) -> (&'static str, &'static str, Vec<String>) {
    let not_received = || cars.iter().filter(|c| !received.contains(*c)).cloned().collect();
    match complete {
        Some(true) => ("nows_complete", "", not_received()),
        Some(false) => ("nows_incomplete", "", not_received()),
        None => ("sweep", "no_nows", cars),
    }
}

/// Reopen `reopen`'s REST reads, once its `nows` event came (`complete`) or did not in time (`None`).
fn recover(
    web: &Arc<Web>,
    s: &S,
    reopen: usize,
    complete: Option<bool>,
    received: &BTreeSet<String>,
) -> tokio::task::JoinHandle<()> {
    let nows_ms = complete.map(|_| now_ms());
    let cars: Vec<String> = with(s, |sh| sh.cars.keys().cloned().collect());
    let (how, why, read) = after_opening(complete, cars, received);
    let n = read.len();
    let sweep = with(s, |sh| {
        // (the sweep recorded: its start, its end, each read's time; one cut off by the stream dropping again keeps
        // no end, `cut_off` in `report.json`)
        let sweep = (n > 0).then(|| sh.sweep_begin(n));
        sh.reopen_decided(reopen, how, why, nows_ms, n, sweep);
        if sweep.is_none() {
            sh.reopen_end(reopen);
        }
        sweep
    });
    let (web, s) = (web.clone(), s.clone());
    tokio::spawn(async move {
        if let Some(sweep) = sweep {
            rest_nows(web, s.clone(), read, sweep).await;
            with(&s, |sh| sh.reopen_end(reopen));
        }
    })
}

/// Reads each of `cars`' Now over REST (`GET /cars/{car}/now`) as the live stream opened (again), as the Overview
/// does when its stream reconnects ([`after_opening`]), and shows what it carries ([`rest_now_shown`]): a car the
/// stream sent no Now of as it opened (the server had none of it yet, or no `nows` came) gets its Now from the stream
/// only with the car's next change, so a log the server showed while the stream was down (a restart) is shown by this
/// read, not by the car's next log. Recorded as sweep `sweep`.
async fn rest_nows(web: Arc<Web>, s: S, cars: Vec<String>, sweep: usize) {
    let slots = Arc::new(tokio::sync::Semaphore::new(REST_NOWS_AT_ONCE));
    let mut reads = tokio::task::JoinSet::new();
    for car in cars {
        let (web, s, slots) = (web.clone(), s.clone(), slots.clone());
        reads.spawn(async move {
            let Ok(_slot) = slots.acquire().await else { return };
            let t0 = std::time::Instant::now();
            let r = web.get(&format!("/api/v1/cars/{car}/now")).await;
            let ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
            match r {
                Ok(r) if r.ok() => {
                    let now = r.json();
                    with(&s, |sh| {
                        let ended = rest_now_shown(sh, &car, &now);
                        sh.sweep_read(sweep, ms, true, ended);
                    });
                }
                _ => with(&s, |sh| {
                    sh.sse.rest_now_errors += 1;
                    sh.sweep_read(sweep, ms, false, false);
                }),
            }
        });
    }
    while reads.join_next().await.is_some() {}
    with(&s, |sh| sh.sweep_end(sweep));
}

/// A car's Now read over REST (`now`, as `GET /cars/{car}/now` answers it) shown as the page shows it: by the values
/// from the car it has that the stream's Now (or, before this stream sent the car's, the stream's before) had not
/// ([`fresh_smo`]), as a `now` on the stream is. The stream's own labels (its latest `now`, its time) are not a
/// REST read's. Whether it ended a stall (which then says the sweep ended it).
pub fn rest_now_shown(sh: &mut crate::state::Shared, car: &str, now: &Value) -> bool {
    sh.sse.rest_nows += 1;
    let Some(t) = sh.cars.get(car) else { return false };
    let base = if t.now_doc.is_null() { &t.prev_doc } else { &t.now_doc };
    let smo = fresh_smo(base, now);
    sh.shown_by(car, smo, None, "rest_sweep")
}

/// What a stall capture needs.
pub struct Capture {
    /// Its own client, signed in on its own from its own address; each capture slot's reads use its session from the
    /// slot's own address ([`slot_source`]).
    pub web: Arc<Web>,
    pub s: S,
    /// The server's log (read directly: a restart holding the server does not hold a capture).
    pub log: PathBuf,
    pub dir: PathBuf,
}

/// The stall captures to take: at most one of each car queued or under way at a time (a car's next waits its turn,
/// once each: a stall wanted again while it waits is still one capture), in the order they were wanted.
#[derive(Debug, Default)]
struct Queue {
    wanted: Vec<usize>,
    busy: BTreeSet<String>,
}

impl Queue {
    /// Stall `i` wants a capture.
    fn want(&mut self, i: usize) {
        if !self.wanted.contains(&i) {
            self.wanted.push(i);
        }
    }

    /// The captures to start now (stall, car): each wanted one whose car has none under way (`car_of`: a stall's car;
    /// none, a stall unknown, is dropped). Their cars are busy until [`Queue::done`].
    fn take(&mut self, car_of: impl Fn(usize) -> Option<String>) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        let busy = &mut self.busy;
        self.wanted.retain(|&i| {
            let Some(car) = car_of(i) else { return false };
            if !busy.insert(car.clone()) {
                return true;
            }
            out.push((i, car));
            false
        });
        out
    }

    /// A capture of `car` ended: its next may start.
    fn done(&mut self, car: &str) {
        self.busy.remove(car);
    }
}

/// The loopback address capture slot `n`'s reads come from.
fn slot_source(n: u8) -> Ipv4Addr {
    Ipv4Addr::new(127, 0, 0, CAPTURE_SRC_BASE + n)
}

/// The capture slots: [`CAPTURES_AT_ONCE`], each with its own address ([`slot_source`]), so no address has more than
/// [`READS_PER_CAPTURE`] connections of the captures at once.
struct Slots {
    permits: tokio::sync::Semaphore,
    free: Mutex<Vec<u8>>,
}

/// A capture slot held: given back as it is dropped.
struct Slot<'a> {
    n: u8,
    slots: &'a Slots,
    _permit: tokio::sync::SemaphorePermit<'a>,
}

impl Slots {
    fn new() -> Slots {
        Slots {
            permits: tokio::sync::Semaphore::new(CAPTURES_AT_ONCE),
            free: Mutex::new((0..CAPTURES_AT_ONCE as u8).rev().collect()),
        }
    }

    /// A free slot, once there is one (`None`: closed).
    async fn take(&self) -> Option<Slot<'_>> {
        let permit = self.permits.acquire().await.ok()?;
        // (a permit held is a slot free)
        let n = lk(&self.free).pop()?;
        Some(Slot { n, slots: self, _permit: permit })
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        lk(&self.slots.free).push(self.n);
    }
}

/// Why a capture is left out as it gets its slot: its stall had ended (nothing of it is left to see), or it is a
/// repeat (`repeat`) that waited over [`LATE_MS`] for the slot (`late`; the stall's next minute's comes). A stall's
/// first capture, late or not, is taken while the stall lasts.
fn left_out(ended: bool, repeat: bool, late: bool) -> Option<&'static str> {
    if ended {
        Some("ended")
    } else if repeat && late {
        Some("late")
    } else {
        None
    }
}

/// What a capture's read did when the server was not there to answer it (`{ "error", "took_ms" }`: refused, reset or
/// closed). A read that got no answer in time (`timed_out`) is not one: the server took it (a capture starts only
/// once the server listens) and did not answer, which no restart explains. An HTTP answer, even an error, is an
/// answer.
fn no_answer(v: &Value) -> bool {
    v.as_object().is_some_and(|m| m.contains_key("error") && m.keys().all(|k| k == "error" || k == "took_ms"))
}

/// Why a capture's read got no answer ([`no_answer`]), when that says more than `unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unanswered {
    /// Reset or closed within [`REFUSED_MS`] of going out (ms): the server took the connection and dropped it as it
    /// came (over its connections from one address, say).
    Dropped(u64),
    /// Its connection was refused: nothing listened on the server's port.
    NotListening,
    /// Never sent: its socket or source address failed here.
    NotSent,
}

fn unanswered(v: &Value) -> Option<Unanswered> {
    if !no_answer(v) {
        return None;
    }
    let e = v["error"].as_str().unwrap_or("");
    if e.starts_with("socket: ") || e.starts_with("bind ") {
        return Some(Unanswered::NotSent);
    }
    if e.starts_with("connect to ") && e.to_ascii_lowercase().contains("connection refused") {
        return Some(Unanswered::NotListening);
    }
    v["took_ms"].as_u64().filter(|&ms| ms < REFUSED_MS).map(Unanswered::Dropped)
}

/// The restart (its number, 1 on) the server was down for while a capture's reads were out (`from` to `to`), for a
/// read the server was not there to answer ([`no_answer`]): a recorded one whose down window (until it listened again,
/// and [`DOWN_SLACK_MS`]) overlaps them, else the one under way (`open`: begun then) when it began before they ended;
/// either only when it began within [`DOWN_LEAD_MS`] of the reads going out (reads out longer had got no answer
/// before it). None: the server was not known to be down.
pub fn down_for(restarts: &[crate::state::Restart], open: Option<u64>, from: u64, to: u64) -> Option<usize> {
    let began_in_time = |at: u64| at <= to && at <= from + DOWN_LEAD_MS;
    if let Some(i) = restarts.iter().rposition(|r| began_in_time(r.at_ms) && from <= r.back_ms() + DOWN_SLACK_MS) {
        return Some(i + 1);
    }
    open.filter(|&at| began_in_time(at)).map(|_| restarts.len() + 1)
}

/// Looks for stalls 5 times a second; captures each (and again every minute while it lasts, up to 5 times), at most
/// one of each car at a time ([`Queue`]); none starts while the server is being restarted (its captures wait until
/// it listens again), and one the server did not answer while it was down for a restart is taken again after.
pub async fn stalls(c: Arc<Capture>, mut stop: Stop) {
    let slots = Arc::new(Slots::new());
    // (the stalls whose report has its end)
    let mut ends_written = BTreeSet::new();
    // (the batch of them being written: the stalls whose end failed to be written, and why)
    let mut writing: Option<tokio::task::JoinHandle<Vec<(usize, String)>>> = None;
    // (each capture gives back its car, and its stall when it is to be taken again)
    let mut work: tokio::task::JoinSet<(String, Option<usize>)> = tokio::task::JoinSet::new();
    let mut queue = Queue::default();
    let threshold = STALL_MS.load(Ordering::Relaxed);
    let mut last_tick = now_ms();
    while !nap(&mut stop, Duration::from_millis(200)).await {
        let now = now_ms();
        // a tick that took far over its 200 ms: the host stood still (a freeze), noted so its stalls are excused
        if now.saturating_sub(last_tick) > crate::state::FREEZE_MS {
            let (from, load, free) = (last_tick, host_load(), host_free_mb());
            with(&c.s, |sh| {
                sh.freezes.push((from, now));
                sh.note(format!(
                    "host freeze: the watcher's 200 ms tick took {} ms (load {load}, free {free} MB)",
                    now - from
                ));
            });
        }
        last_tick = now;
        let mut todo = Vec::new();
        with(&c.s, |sh| {
            let running = sh.running_names();
            let full = sh.full_words();
            let mut new = Vec::new();
            for (id, t) in sh.cars.iter_mut() {
                if let Some(m) = t.marks.front_mut()
                    && now.saturating_sub(m.due_ms) > threshold
                {
                    if let Some(i) = m.stall.or(t.open_stall) {
                        m.stall = Some(i);
                        t.open_stall = Some(i);
                    } else {
                        new.push((id.clone(), "data", m.what.clone(), m.target_ms, m.due_ms, m.accepted_ms));
                    }
                }
                // the page: a log the live stream showed and the page did not draw within its pace (a second, and a
                // margin), once it is late from its due time (a stream that was late and a page that adds to it are a
                // page stall; a log the stream has not shown yet is the data stall's)
                if let Some(m) = t.page_marks.front_mut()
                    && m.stall.is_none()
                    && now.saturating_sub(m.due_ms) > threshold + PAGE_SLACK_MS
                    && m.streamed_ms.is_some_and(|at| now.saturating_sub(at) > PAGE_SLACK_MS)
                {
                    new.push((id.clone(), "page", m.what.clone(), m.target_ms, m.due_ms, m.accepted_ms));
                    m.stall = Some(usize::MAX);
                }
            }
            for (car, kind, what, target_ms, due_ms, accepted_ms) in new {
                let n = sh.stalls.len();
                sh.stalls.push(crate::state::Stall {
                    n,
                    car: car.clone(),
                    kind,
                    what,
                    target_ms,
                    due_ms,
                    accepted_ms,
                    detected_ms: now,
                    ended_ms: None,
                    chaos_running: running.clone(),
                    full_rebuild: full.clone(),
                    report: String::new(),
                    verdict: String::new(),
                    held_by: String::new(),
                    capture_delay_ms: None,
                    captures: 0,
                    last_capture_ms: now,
                    ended_by: None,
                    taken_ms: None,
                });
                if let Some(t) = sh.cars.get_mut(&car) {
                    let m = if kind == "page" {
                        t.page_marks.front_mut()
                    } else {
                        t.open_stall = Some(n);
                        t.marks.front_mut()
                    };
                    if let Some(m) = m {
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
        while let Some(r) = work.try_join_next() {
            if let Ok((car, again)) = r {
                queue.done(&car);
                if let Some(i) = again {
                    queue.want(i);
                }
            }
        }
        for i in todo {
            queue.want(i);
        }
        // (none starts while the server is being restarted: it would get no answer)
        let start = with(&c.s, |sh| {
            if sh.down_since.is_some() {
                return Vec::new();
            }
            queue.take(|i| sh.stalls.get(i).map(|st| st.car.clone()))
        });
        for (i, car) in start {
            let (c2, slots, queued) = (c.clone(), slots.clone(), now_ms());
            work.spawn(async move {
                let Some(slot) = slots.take().await else { return (car, None) };
                match capture(&c2, i, queued, slot_source(slot.n)).await {
                    Ok(again) => (car, again),
                    Err(e) => {
                        with(&c2.s, |sh| sh.note(format!("stall {i}: capture failed: {e}")));
                        (car, None)
                    }
                }
            });
        }
        // a stall that ended: its report gets its end, once no capture of its car is under way (that one writes it; a
        // capture of a stall that ended writes nothing). Written off the tick, one batch at a time (a report is up to
        // a megabyte, and many end at once after a restart: a tick held by them would look like a host freeze)
        if writing.as_ref().is_some_and(tokio::task::JoinHandle::is_finished)
            && let Some(h) = writing.take()
            && let Ok(failed) = h.await
        {
            note_unwritten(&c.s, failed);
        }
        if writing.is_none() {
            let ended: Vec<(usize, PathBuf, Value)> = with(&c.s, |sh| {
                sh.stalls
                    .iter()
                    .filter(|st| st.ended_ms.is_some() && !st.report.is_empty() && !ends_written.contains(&st.n))
                    .filter(|st| !queue.busy.contains(&st.car))
                    .map(|st| (st.n, PathBuf::from(&st.report), st.json(&sh.restarts, &sh.freezes, &sh.rules)))
                    .collect()
            });
            if !ended.is_empty() {
                ends_written.extend(ended.iter().map(|e| e.0));
                writing = Some(tokio::task::spawn_blocking(move || rewrite_stalls(ended)));
            }
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(60), async { while work.join_next().await.is_some() {} }).await;
    work.abort_all();
    if let Some(h) = writing.take()
        && let Ok(failed) = h.await
    {
        note_unwritten(&c.s, failed);
    }
    // each report's stall as the run ends (its end, and what excuses it, known now)
    let last: Vec<(usize, PathBuf, Value)> = with(&c.s, |sh| {
        sh.stalls
            .iter()
            .filter(|st| !st.report.is_empty())
            .map(|st| (st.n, PathBuf::from(&st.report), st.json(&sh.restarts, &sh.freezes, &sh.rules)))
            .collect()
    });
    let _ = tokio::task::spawn_blocking(move || rewrite_stalls(last)).await;
}

/// Each report's `stall` (stall, report, as it is now) written ([`rewrite_stall`]): the ones that failed, and why.
fn rewrite_stalls(reports: Vec<(usize, PathBuf, Value)>) -> Vec<(usize, String)> {
    reports.into_iter().filter_map(|(n, file, stall)| rewrite_stall(&file, stall).err().map(|e| (n, e))).collect()
}

fn note_unwritten(s: &S, failed: Vec<(usize, String)>) {
    with(s, |sh| {
        for (n, e) in failed {
            sh.note(format!("stall {n}: its end not written to its report: {e}"));
        }
    });
}

/// A stall report (`file`, written by its captures) with its `stall` as it is now.
fn rewrite_stall(file: &Path, stall: Value) -> Res<()> {
    let b = std::fs::read(file).map_err(|e| e.to_string())?;
    let mut doc: Value = serde_json::from_slice(&b).map_err(|e| e.to_string())?;
    doc["stall"] = stall;
    std::fs::write(file, serde_json::to_vec_pretty(&doc).unwrap_or_default()).map_err(|e| e.to_string())
}

/// The host's load averages (1, 5, 15 min), as /proc/loadavg says.
fn host_load() -> String {
    std::fs::read_to_string("/proc/loadavg")
        .map(|s| s.split(' ').take(3).collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

/// The host's available memory, MB (/proc/meminfo `MemAvailable`; 0: unknown).
fn host_free_mb() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("MemAvailable:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
        })
        .map_or(0, |kb| kb / 1024)
}

/// A capture's read: its answer, an HTTP error's status and code, `{ "error", "took_ms" }` when the server was not
/// there to answer it ([`no_answer`]), or `{ "error", "timed_out": true, "took_ms" }` when it got no answer within
/// `wait`. From `src`, the capture slot's own address.
async fn read_within(web: &Web, src: Ipv4Addr, path: &str, wait: Duration) -> Value {
    let t0 = std::time::Instant::now();
    let r = tokio::time::timeout(wait, web.call_from(src, "GET", path, None, wait)).await;
    let took = t0.elapsed();
    match r {
        Ok(Ok(r)) if r.ok() => r.json(),
        Ok(Ok(r)) => json!({ "status": r.status, "code": r.code(), "body": r.short() }),
        Ok(Err(e)) => read_error(e, took),
        Err(_) => read_error(format!("GET {path}: no answer in {} s", wait.as_secs()), took),
    }
}

/// A read's error as a capture keeps it, with how long after it went out (`took`): one that got no answer in time
/// (the client's `no answer in N s`) is `timed_out`, never [`no_answer`].
fn read_error(e: String, took: Duration) -> Value {
    let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
    if e.contains(": no answer in ") {
        json!({ "error": e, "timed_out": true, "took_ms": ms })
    } else {
        json!({ "error": e, "took_ms": ms })
    }
}

/// The last `lines` lines of a log file.
pub fn log_tail(path: &std::path::Path, lines: usize) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let len = f.metadata().map_or(0, |m| m.len());
    if f.seek(SeekFrom::Start(len.saturating_sub(512 * 1024))).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// What held the car in `/system/health`'s `engine.holds` (its lock's holder, and the work items of the car).
fn held_by(health: &Value, car: &str) -> String {
    let holds = &health["engine"]["holds"];
    let now = now_ms();
    let mut out: Vec<String> = holds["cars"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|h| h["car"] == car)
        .map(|h| {
            format!(
                "lock: {} for {} s{}",
                h["what"].as_str().unwrap_or("?"),
                now.saturating_sub(h["since_ms"].as_u64().unwrap_or(now)) / 1000,
                if h["live_waiting"] == true { " (live work waiting)" } else { "" }
            )
        })
        .collect();
    out.extend(holds["working"].as_array().into_iter().flatten().filter(|w| w["car"] == car).map(|w| {
        format!(
            "working: {} for {} s",
            w["what"].as_str().unwrap_or("?"),
            now.saturating_sub(w["since_ms"].as_u64().unwrap_or(now)) / 1000
        )
    }));
    if out.is_empty() {
        match unanswered(health) {
            Some(Unanswered::Dropped(ms)) => {
                return format!("unknown (/system/health refused: reset or closed {ms} ms after it went out)");
            }
            Some(Unanswered::NotListening) => {
                return "unknown (/system/health: nothing listened on the server's port)".into();
            }
            Some(Unanswered::NotSent) => return "unknown (/system/health not sent: it failed here)".into(),
            None => {}
        }
        if health.get("engine").is_none() {
            return "unknown (no /system/health answer)".into();
        }
        return "nothing holds the car".into();
    }
    out.join("; ")
}

/// The newest SMO time the live stream had shown of a stalled car before a capture's REST reads and after them, and
/// the time the values of the log the stall waited on as the capture began must reach (a later log than it opened
/// on, once that one was shown and the next was late too; [`crate::state::Shared::waits_on`]); `ended`: the stall
/// had ended before the capture began.
#[derive(Debug, Clone, Copy)]
struct Stream {
    at_t0: u64,
    after: u64,
    target: u64,
    ended: bool,
}

impl Stream {
    fn caught_up_during(self) -> bool {
        !self.ended && self.at_t0 < self.target && self.after >= self.target
    }
}

/// What a capture's `GET /cars/{car}/now` said: its newest SMO time ([`smo_at`]; `None`: no value from the car, or
/// no answer), its own top-level `at_ms`, and why it got no answer ([`unanswered`]).
#[derive(Debug, Clone, Copy, Default)]
struct RestNow {
    smo: Option<u64>,
    at: Option<u64>,
    unanswered: Option<Unanswered>,
}

impl RestNow {
    fn of(now: &Value) -> RestNow {
        RestNow { smo: Some(smo_at(now)).filter(|t| *t > 0), at: now["at_ms"].as_u64(), unanswered: unanswered(now) }
    }
}

/// A stall's verdict once the server accepted its log: whether `GET /cars/{car}/now` had the data the live stream
/// had not carried. A stream that caught up while the REST reads were out leaves the order of the two unknown, and
/// says so: the REST Now may have been read after the stream's delta was sent. A REST Now with the log's values from
/// the car but its own `at_ms` over [`MID_MERGE_MS`] older than the log was read half-written: it says nothing of the
/// stream. Only a stall the run had seen end is `ended`: a stream past the log the stall opened on is not, while the
/// next is late. A REST read reset or closed within [`REFUSED_MS`] is `refused`, one that found nothing listening is
/// `not listening` (a restart's is [`down_verdict`]'s, before this), never the server's limit ([`unanswered`]).
fn data_verdict(rest: RestNow, stream: Stream, held: &str) -> String {
    if stream.ended {
        return "ended: the live stream had carried the stall's logs before the capture began".to_string();
    }
    let during = stream.caught_up_during();
    match rest.smo {
        Some(a) if a >= stream.target && rest.at.is_some_and(|at| at + MID_MERGE_MS < stream.target) => format!(
            "data: /now read mid-merge: GET /cars/{{car}}/now has the log's values from the car, but its at_ms is {} s \
             older than the log (a half-written Now; whether the stream carried them is not known); {held}",
            stream.target.saturating_sub(rest.at.unwrap_or(0)) / 1000
        ),
        Some(a) if a >= stream.target && during => {
            "stream (caught up during the capture): GET /cars/{car}/now has the data, the live stream carried it while \
             the REST reads were out (which came first is not known)"
                .to_string()
        }
        Some(a) if a >= stream.target => {
            "stream: GET /cars/{car}/now has the data, the live stream did not carry it".to_string()
        }
        Some(_) if during => format!(
            "data (the stream caught up during the capture): GET /cars/{{car}}/now was behind too when read (the \
             engine had not made the Now yet); {held}"
        ),
        Some(_) => format!("data: GET /cars/{{car}}/now is behind too (the engine has not made the Now yet); {held}"),
        None => match rest.unanswered {
            Some(Unanswered::Dropped(ms)) => format!(
                "refused: GET /cars/{{car}}/now was reset or closed {ms} ms after it went out, unanswered (the server \
                 dropped the connection as it came: over its connections from one address, say)"
            ),
            Some(Unanswered::NotListening) => "not listening: GET /cars/{car}/now found nothing listening on the \
                                               server's port (connection refused) outside a restart"
                .to_string(),
            Some(Unanswered::NotSent) => {
                "unknown: GET /cars/{car}/now was never sent (it failed here: `rest_now_error`)".to_string()
            }
            None => "unknown: GET /cars/{car}/now did not answer".to_string(),
        },
    }
}

/// A capture of stall `i` gets its slot after `waited` ms (`ended`: the log it waited on was shown already): counted
/// late when that was over [`LATE_MS`], and left out ([`left_out`], why returned) when its stall ended (a stall with
/// no verdict yet, or only a [`DOWN`] one, then gets `ended`: one the server was down for is not taken again, and no
/// capture of it got an answer) or it is a late repeat.
fn begin_capture(sh: &mut crate::state::Shared, i: usize, ended: bool, waited: u64) -> Option<&'static str> {
    let st = sh.stalls.get_mut(i)?;
    let late = waited > LATE_MS;
    let why = left_out(ended || st.ended_ms.is_some(), st.captures > 0, late);
    if why == Some("ended") && (st.verdict.is_empty() || st.verdict.starts_with(DOWN)) {
        let what =
            if st.kind == "page" { "the page drew the log" } else { "the live stream had carried the stall's logs" };
        if st.verdict.is_empty() {
            st.verdict = format!("ended: {what} before its capture began (none taken)");
        } else {
            // (its capture met a restart, and the stall ended before it could be taken again: nothing of it was seen)
            let n = down_restart(&st.verdict).unwrap_or("?").to_string();
            st.verdict = format!(
                "ended: {what} before it could be captured again (its capture got no answer while the server was \
                 down for restart {n}; none taken)"
            );
            if st.held_by.starts_with(DOWN_HELD) {
                st.held_by = "unknown (no capture got an answer)".into();
            }
        }
    }
    let cs = &mut sh.capture_stats;
    cs.late += u64::from(late);
    match why {
        Some("late") => cs.late_left_out += 1,
        Some(_) => cs.ended_left_out += 1,
        None => {}
    }
    why
}

/// Captures stall `i` (its capture queued at `queued_ms`), its reads from `src` (its slot's address). Returns the
/// stall again when the server did not answer because it was down for a restart: it is captured again once the
/// server is back.
async fn capture(c: &Capture, i: usize, queued_ms: u64, src: Ipv4Addr) -> Res<Option<usize>> {
    // (what the live stream showed of the car before the REST reads, by its latest `now`: read only after them, a
    // stream that caught up meanwhile would make a REST Now read before it look ahead of the stream; and the log the
    // stall waited on then)
    let Some((st, stream_t0, waits_on)) = with(&c.s, |sh| {
        let st = sh.stalls.get(i).cloned()?;
        let stream_t0 = sh.cars.get(&st.car).map_or(0, |t| t.smo_last_ms);
        Some((st, stream_t0, sh.waits_on(i)))
    }) else {
        return Ok(None);
    };
    let car = st.car.clone();
    let t0 = now_ms();
    let ended = st.kind == "data" && waits_on.is_none();
    let waited = t0.saturating_sub(queued_ms);
    let late = waited > LATE_MS;
    if with(&c.s, |sh| begin_capture(sh, i, ended, waited)).is_some() {
        return Ok(None);
    }
    let (what, target) = waits_on.clone().unwrap_or_else(|| (st.what.clone(), st.target_ms));
    // (the log's tail first: it is the server's state now, whatever answers)
    let log = log_tail(&c.log, 400);
    let (now_path, health_path) = (format!("/api/v1/cars/{car}/now"), format!("/api/v1/cars/{car}/health"));
    // written once `/system/health` and the car's Now answered, with what the other two said by then; the
    // connections page's row is the 15 s look's (the whole page is no read of a capture's); [`READS_PER_CAPTURE`]
    let wait = Duration::from_secs(30);
    // (as many as it counts, or this does not build)
    let reads: [(&str, Duration); READS_PER_CAPTURE] = [
        ("/api/v1/system/health", wait),
        (&now_path, wait),
        (&health_path, EXTRA_WAIT),
        ("/api/v1/system/full-rebuild", EXTRA_WAIT),
    ];
    let [(p0, w0), (p1, w1), (p2, w2), (p3, w3)] = reads;
    let (health, rest_now, car_health, full) = tokio::join!(
        read_within(&c.web, src, p0, w0),
        read_within(&c.web, src, p1, w1),
        read_within(&c.web, src, p2, w2),
        read_within(&c.web, src, p3, w3),
    );
    let answered = now_ms();
    // the car's Now as this stream had built it (its first `now` whole, each delta merged in), and when its last `now`
    // came (none: this stream has sent none of the car yet). Not the car's live values (its CAN Bridge's live
    // stream): a signed-in read has them only in `GET /cars/{car}/now` while the car's Overview live switch is on,
    // which the soak leaves off (they would be in the Now it measures), and a Stream Deck link's reads
    // (`/api/v1/deck/now`) are formatted stats, capped a minute, from a link that would replace any other
    let (row, row_read_ms, stream_now, stream_now_ms) = with(&c.s, |sh| {
        sh.cars.get(&car).map_or((Value::Null, 0, Value::Null, None), |t| {
            let seen = (!t.now_doc.is_null()).then_some(t.sse_seen_ms);
            (t.overview_row.clone(), t.overview_read_ms, t.now_doc.clone(), seen)
        })
    });
    // refused, reset or closed while the server was down for a restart: the restart's, never `unknown`; taken again
    // once it is back (a read that timed out was taken by a server that listened, and is not the restart's)
    let down = if no_answer(&rest_now) || no_answer(&health) {
        with(&c.s, |sh| down_for(&sh.restarts, sh.open_restart.as_ref().map(|o| o.at_ms), t0, answered))
    } else {
        None
    };
    let rest = RestNow::of(&rest_now);
    let held = held_by(&health, &car);
    let (track, sse, running, done, restarts, upload, accepted, to_send, stream_after) = with(&c.s, |sh| {
        let t = sh.cars.get(&car);
        let to_send = t.map_or(0, |t| t.to_send);
        let stream_after = t.map_or(0, |t| t.smo_last_ms);
        let track = t.map(|t| {
            json!({
                "to_send": t.to_send,
                "sse_at_ms": t.sse_at_ms, "smo_at_ms": t.smo_at_ms, "smo_last_ms": t.smo_last_ms,
                "sse_seen_ms": t.sse_seen_ms,
                "last_ack_ms": t.last_ack_ms, "waiting_marks": t.marks.len(), "page_at_ms": t.page_at_ms,
                "oldest_waiting": t.marks.front().map(|m| json!({ "what": m.what, "target_ms": m.target_ms, "due_ms": m.due_ms, "accepted_ms": m.accepted_ms })),
                "newest_waiting": t.marks.back().map(|m| json!({ "what": m.what, "target_ms": m.target_ms, "due_ms": m.due_ms, "accepted_ms": m.accepted_ms })),
            })
        });
        let upload = t.and_then(|t| t.uploading.clone());
        // (the log the stall waits on accepted by now?)
        let accepted = t
            .and_then(|t| t.marks.iter().chain(t.page_marks.iter()).find(|m| m.what == what))
            .map_or(Some(t0), |m| m.accepted_ms);
        let sse = json!({ "connected": sh.sse.connected, "connects": sh.sse.connects, "drops": sh.sse.drops,
                          "last_byte_ms": sh.sse.last_byte_ms, "events": sh.sse.events, "last_error": sh.sse.last_error });
        let done: Vec<Value> = sh.done.iter().rev().take(40).cloned().collect();
        let restarts: Vec<Value> = sh
            .restarts
            .iter()
            .rev()
            .take(5)
            .map(|r| json!({ "kind": r.kind, "why": r.why, "at_ms": r.at_ms, "down_ms": r.down_ms }))
            .collect();
        (track, sse, sh.running_names(), done, restarts, upload, accepted, to_send, stream_after)
    });
    let stream = Stream { at_t0: stream_t0, after: stream_after, target, ended };
    // (the server process `/system/health` came from: its start, uptime and the restarts before it)
    let server = with(&c.s, |sh| sh.server_label(t0, &health));
    // (what `/system/health` said when it answered, though the car's Now did not)
    let held = match down {
        Some(n) if no_answer(&health) => format!("{DOWN_HELD}{n}"),
        _ => held,
    };
    let verdict = if let Some(n) = down {
        down_verdict(n)
    } else if st.kind == "page" {
        "page: the live stream carried the log's values, the browser's Overview did not draw them".to_string()
    } else if accepted.is_none() {
        match upload.as_ref() {
            Some(u) if u.what == what => format!(
                "upload: the server has not accepted the log ({} tries, last answer: {}; {to_send} logs due not sent)",
                u.tries,
                if u.last.is_empty() { "none yet" } else { u.last.as_str() }
            ),
            Some(u) => format!(
                "upload: the log waits behind {} the bridge is still sending ({} tries, last answer: {}; {to_send} logs \
                 due not sent)",
                u.what,
                u.tries,
                if u.last.is_empty() { "none yet" } else { u.last.as_str() }
            ),
            None => format!("upload: the server has not accepted the log ({to_send} logs due not sent)"),
        }
    } else {
        data_verdict(rest, stream, &held)
    };
    let shot = json!({
        "at_ms": t0, "at": utc(t0), "took_ms": answered.saturating_sub(t0),
        "stream_smo_at_ms": { "before_rest": stream.at_t0, "after_rest": stream.after,
                              "caught_up_during_capture": stream.caught_up_during() },
        "waits_on": waits_on.map(|(what, target_ms)| json!({ "what": what, "target_ms": target_ms })),
        "found_to_capture_ms": t0.saturating_sub(st.detected_ms),
        "waited_for_slot_ms": waited, "late": late,
        "verdict": verdict, "held_by": held, "source_address": src.to_string(),
        "rest_now_smo_at_ms": rest.smo, "rest_now_at_ms": rest_now["at_ms"], "rest_now_error": rest_now["error"],
        "rest_now_received_ms": rest_now["received_ms"], "rest_now_state": rest_now["state"],
        "rest_now_inputs": rest_now["inputs"], "car": track, "upload": upload.map(|u| json!({ "what": u.what, "due_ms": u.due_ms, "tries": u.tries, "last": u.last })),
        "sse": sse, "chaos_running": running, "chaos_recent": done, "restarts": restarts,
        "server": server, "system_health": health, "car_health": car_health, "full_rebuild": full, "overview_row": row,
        "overview_row_read_ms": row_read_ms, "stream_now": stream_now, "stream_now_seen_ms": stream_now_ms,
        "server_log_tail": log.lines().collect::<Vec<_>>(),
        "host": { "load": host_load(), "mem_available_mb": host_free_mb() },
    });
    let file = c.dir.join(format!("stall-{:04}-{car}.json", i + 1));
    let doc_stall =
        with(&c.s, |sh| sh.stalls.get(i).map(|s| s.json(&sh.restarts, &sh.freezes, &sh.rules))).unwrap_or(Value::Null);
    let mut doc: Value = std::fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({ "stall": doc_stall.clone(), "captures": [] }));
    if let Some(a) = doc["captures"].as_array_mut() {
        a.push(shot);
    }
    doc["stall"] = doc_stall;
    std::fs::write(&file, serde_json::to_vec_pretty(&doc).unwrap_or_default()).map_err(|e| e.to_string())?;
    with(&c.s, |sh| {
        sh.capture_stats.server_down += u64::from(down.is_some());
        if let Some(s) = sh.stalls.get_mut(i) {
            // (a capture the server was down for names the stall's verdict only until the next: one it answered, or
            // one a later restart met)
            if s.verdict.is_empty() || s.verdict.starts_with(DOWN) {
                s.verdict = verdict.clone();
                s.held_by = held.clone();
            }
            s.report = file.display().to_string();
            if down.is_none() {
                s.capture_delay_ms.get_or_insert(t0.saturating_sub(s.detected_ms));
                s.captures += 1;
            }
            s.last_capture_ms = now_ms();
        }
    });
    Ok(down.map(|_| i))
}

/// How a verdict the server was down for begins ([`down_verdict`]).
const DOWN: &str = "down: ";

/// The verdict of a capture the server did not answer while it was down for restart `n` (1 on): the restart's, and
/// the stall is captured again once the server is back.
fn down_verdict(n: usize) -> String {
    format!("{DOWN}{DOWN_FOR}{n} (captured again once it was back)")
}

const DOWN_FOR: &str = "no answer while the server was down for restart ";

/// The restart a [`down_verdict`] names.
fn down_restart(verdict: &str) -> Option<&str> {
    verdict.strip_prefix(DOWN)?.strip_prefix(DOWN_FOR)?.split(' ').next()
}

/// How a capture's `held_by` begins when `/system/health` did not answer either while the server was down for a
/// restart (its number follows).
const DOWN_HELD: &str = "nothing: the server was down for restart ";

/// Reads the Overview's connections every 15 s: a car's CAN Bridge row whose `last_ok_ms` is far behind its last
/// accepted upload is counted (the connections page is behind, not the car's Overview), unless a kill since that
/// upload explains it ([`crate::state::overview_behind`]). Each car's row is kept for its stall captures, which never
/// read the whole page themselves.
pub async fn overview(web: Arc<Web>, s: S, mut stop: Stop) {
    while !nap(&mut stop, Duration::from_secs(15)).await {
        let Ok(r) = web.get("/api/v1/integrations/overview").await else { continue };
        if !r.ok() {
            continue;
        }
        let j = r.json();
        with(&s, |sh| overview_read(sh, &j));
    }
}

/// What a read of the Overview's connections (`j`) says of each car: its row kept, and whether it was behind.
pub fn overview_read(sh: &mut crate::state::Shared, j: &Value) {
    let read = j["read_ms"].as_u64().unwrap_or_else(now_ms);
    sh.overview_reads += 1;
    let mut behind = 0;
    for row in j["connections"].as_array().into_iter().flatten() {
        let Some(car) = row["id"].as_str().and_then(|i| i.strip_prefix("smo:")) else { continue };
        let Some(t) = sh.cars.get_mut(car) else { continue };
        let ok = row["last_ok_ms"].as_u64();
        t.overview_last_ok_ms = ok;
        // (what a stall capture shows of the page)
        t.overview_row = row.clone();
        t.overview_read_ms = read;
        if crate::state::overview_behind(t.last_ack_ms, ok, read, &sh.restarts, &sh.rules) {
            behind += 1;
        }
    }
    sh.overview_behind += behind;
}

/// Looks at the full rebuild every 5 s: how long one was running, and working (running and not paused or put off),
/// in all and at most at a stretch, and in which phases.
pub async fn full_rebuild(web: Arc<Web>, s: S, mut stop: Stop) {
    while !nap(&mut stop, Duration::from_secs(5)).await {
        let Ok(r) = web.get("/api/v1/system/full-rebuild").await else { continue };
        if !r.ok() {
            continue;
        }
        let j = r.json();
        let now = now_ms();
        with(&s, |sh| {
            let f = &mut sh.full;
            let step = if f.last_look_ms == 0 { 0 } else { now.saturating_sub(f.last_look_ms).min(30_000) };
            // (the time since the last look counts as what was seen then)
            if f.state == "running" {
                f.running_ms += step;
                *f.phases_ms.entry(f.phase.clone()).or_default() += step;
            }
            if f.working {
                f.working_ms += step;
                f.this_working_ms += step;
                f.longest_working_ms = f.longest_working_ms.max(f.this_working_ms);
            }
            f.last_look_ms = now;
            f.state = j["state"].as_str().unwrap_or("").to_string();
            f.phase = j["phase"].as_str().unwrap_or("").to_string();
            f.hold = j["hold"]["kind"].as_str().unwrap_or("").to_string();
            if j["cancelling"] == true {
                f.hold = "cancelling".into();
            }
            // (queued, it waits for its turn and does nothing heavy: not working)
            let working = f.state == "running" && f.hold.is_empty() && f.phase != "queued";
            if !working {
                f.this_working_ms = 0;
            }
            f.working = working;
            if let Some(id) = j["id"].as_str() {
                f.runs_seen.insert(id.to_string(), f.state.clone());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(at: u64, kind: &str) -> Value {
        json!({ "value": 1.0, "at_ms": at, "sources": [{ "kind": kind, "label": "x" }] })
    }

    #[test]
    fn deltas_merge_as_the_page_merges_them_and_only_smo_values_count() {
        let mut now = json!({ "at_ms": 10, "soc_pct": v(9, "teslamate_local"), "pack_v": v(8, "smo"),
                              "location": { "lat": v(7, "smo"), "lon": v(7, "smo") }, "buses": [{ "bus": "vehicle", "at_ms": 6 }],
                              "inputs": [{ "kind": "smo", "last_ms": 99 }] });
        assert_eq!(smo_at(&now), 8);
        // an API value moves the Now's time, not its SMO time
        merge(&mut now, &json!({ "at_ms": 20, "soc_pct": v(20, "teslamate_local") }));
        assert_eq!(smo_at(&now), 8);
        merge(&mut now, &json!({ "location": { "lat": v(30, "smo") } }));
        assert_eq!(smo_at(&now), 30);
        assert_eq!(now["location"]["lon"]["at_ms"], 7);
        // a bus's time (the newest timeline span, which stored API data builds too) never shows a log
        merge(&mut now, &json!({ "buses": [{ "bus": "vehicle", "at_ms": 40 }] }));
        assert_eq!(smo_at(&now), 30);
        merge(&mut now, &json!({ "location": null, "pack_v": null }));
        assert_eq!(smo_at(&now), 0);
    }

    #[test]
    fn a_stream_that_caught_up_during_the_capture_is_named_in_its_verdict() {
        let s = |at_t0, after| Stream { at_t0, after, target: 100, ended: false };
        let r = |smo: Option<u64>| RestNow { smo, ..RestNow::default() };
        // the stream behind before and after the REST reads: the REST Now decides
        assert!(data_verdict(r(Some(100)), s(50, 60), "h").starts_with("stream: "));
        assert!(data_verdict(r(Some(90)), s(50, 60), "h").starts_with("data: "));
        // it caught up while the REST reads were out: the order is not known, and the verdict says so
        assert!(data_verdict(r(Some(100)), s(50, 100), "h").starts_with("stream (caught up during the capture)"));
        let got = data_verdict(r(Some(90)), s(50, 120), "h");
        assert!(got.starts_with("data (the stream caught up during the capture)"), "{got}");
        // the stall had ended before the capture began
        let ended = Stream { ended: true, ..s(100, 100) };
        assert!(data_verdict(r(Some(100)), ended, "h").starts_with("ended: ") && !ended.caught_up_during());
        assert!(data_verdict(r(None), s(50, 60), "h").starts_with("unknown: "));
        assert!(s(50, 100).caught_up_during() && !s(50, 99).caught_up_during() && !s(100, 120).caught_up_during());
    }

    #[test]
    fn a_rest_now_refused_at_once_or_read_mid_merge_is_named_so() {
        let s = Stream { at_t0: 50_000, after: 50_000, target: 100_000, ended: false };
        // reset 3 ms after it went out (the server dropped the connection as it came): refused, not unknown
        let quick = read_error("GET /api/v1/cars/c1/now: no HTTP answer".into(), Duration::from_millis(3));
        assert_eq!(unanswered(&quick), Some(Unanswered::Dropped(3)));
        let got = data_verdict(RestNow::of(&quick), s, "h");
        assert!(got.starts_with("refused: ") && got.contains("3 ms"), "{got}");
        let tls = read_error("TLS to 8443: unexpected end of file".into(), Duration::from_millis(1));
        assert_eq!(unanswered(&tls), Some(Unanswered::Dropped(1)));
        // closed after a while, or no answer in time: not refused
        let slow = read_error("GET /api/v1/cars/c1/now: no HTTP answer".into(), Duration::from_millis(900));
        assert_eq!(unanswered(&slow), None);
        assert!(data_verdict(RestNow::of(&slow), s, "h").starts_with("unknown: "));
        let timed = read_error("GET /api/v1/cars/c1/now: no answer in 30 s".into(), Duration::from_millis(1));
        assert_eq!(unanswered(&timed), None);
        assert_eq!(unanswered(&json!({ "status": 503, "code": "starting", "body": "", "took_ms": 1 })), None);
        // nothing listening (a server that stopped outside a restart): not the server's limit
        let gone = read_error("connect to 8443: Connection refused (os error 111)".into(), Duration::from_millis(1));
        assert_eq!(unanswered(&gone), Some(Unanswered::NotListening));
        let got = data_verdict(RestNow::of(&gone), s, "h");
        assert!(got.starts_with("not listening: "), "{got}");
        assert!(held_by(&gone, "c1").contains("nothing listened"), "{}", held_by(&gone, "c1"));
        // a source address that failed here: never sent
        let local = read_error("bind 127.0.0.12: Cannot assign requested address (os error 99)".into(), Duration::ZERO);
        assert_eq!(unanswered(&local), Some(Unanswered::NotSent));
        assert!(data_verdict(RestNow::of(&local), s, "h").starts_with("unknown: GET /cars/{car}/now was never sent"));
        // /system/health refused: what held the car is not known, and says why
        assert!(held_by(&quick, "c1").starts_with("unknown (/system/health refused: "), "{}", held_by(&quick, "c1"));
        assert_eq!(held_by(&json!({}), "c1"), "unknown (no /system/health answer)");
        // the log's values from the car in a Now whose own time is a minute older: read half-written
        let half = json!({ "at_ms": 40_000, "pack_v": v(100_500, "smo") });
        let got = data_verdict(RestNow::of(&half), s, "h");
        assert!(got.starts_with("data: /now read mid-merge"), "{got}");
        assert!(got.contains("60 s older") && got.ends_with("; h"), "{got}");
        // a whole one is the stream's
        let whole = json!({ "at_ms": 101_000, "pack_v": v(100_500, "smo") });
        assert!(data_verdict(RestNow::of(&whole), s, "h").starts_with("stream: "));
        // one behind is behind, whatever its own time
        let behind = json!({ "at_ms": 40_000, "pack_v": v(40_000, "smo") });
        assert!(data_verdict(RestNow::of(&behind), s, "h").starts_with("data: GET "));
    }

    #[test]
    fn each_capture_slot_reads_from_its_own_address_under_the_servers_limit() {
        // the server's limit, read from its source (the soak does not build the web crate)
        let server = include_str!("../../web/src/server.rs");
        let limit: usize = server
            .lines()
            .find_map(|l| l.strip_prefix("pub const MAX_PER_ADDRESS: usize = "))
            .and_then(|v| v.trim_end_matches(';').trim().parse().ok())
            .expect("the server's MAX_PER_ADDRESS");
        assert_eq!(limit, SERVER_MAX_PER_ADDRESS);
        // a capture's reads at once are its slot's connections
        let src = include_str!("watch.rs");
        let body = &src[src.find("async fn capture(").unwrap()..src.find("fn down_verdict(").unwrap()];
        assert_eq!(body.matches(concat!("read_within", "(&c.web, src,")).count(), READS_PER_CAPTURE);
        assert!(READS_PER_CAPTURE <= limit);
        // (from one address, as before, the captures were over it)
        assert!(CAPTURES_AT_ONCE * READS_PER_CAPTURE > limit);
        // each slot its own address, none of them the run's own (127.0.0.1, .2) or a bridge's (127.1.x.x)
        let addrs: BTreeSet<Ipv4Addr> = (0..CAPTURES_AT_ONCE as u8).map(slot_source).collect();
        assert_eq!(addrs.len(), CAPTURES_AT_ONCE);
        assert!(addrs.iter().all(|a| a.octets()[..3] == [127, 0, 0] && a.octets()[3] >= 10), "{addrs:?}");
    }

    #[tokio::test]
    async fn a_capture_slot_is_given_back_for_the_next() {
        let slots = Slots::new();
        let mut held = Vec::new();
        for _ in 0..CAPTURES_AT_ONCE {
            held.push(slots.take().await.unwrap());
        }
        let mut ns: Vec<u8> = held.iter().map(|s| s.n).collect();
        ns.sort_unstable();
        assert_eq!(ns, (0..CAPTURES_AT_ONCE as u8).collect::<Vec<_>>());
        assert!(tokio::time::timeout(Duration::from_millis(20), slots.take()).await.is_err(), "all taken");
        let n = held.swap_remove(3).n;
        assert_eq!(slots.take().await.map(|s| s.n), Some(n));
    }

    #[test]
    fn a_stall_report_gets_its_end() {
        let dir = std::env::temp_dir().join(format!("soak-report-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("stall-0001-c1.json");
        let shot = json!({ "verdict": "data: x" });
        let doc = json!({ "stall": { "ended_ms": null }, "captures": [shot.clone()] });
        std::fs::write(&file, serde_json::to_vec(&doc).unwrap()).unwrap();
        let mut st = stall(0, "c1");
        st.ended_ms = Some(9_000);
        let rules = crate::state::Rules::default();
        rewrite_stall(&file, st.json(&[], &[], &rules)).unwrap();
        let doc: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!((doc["stall"]["ended_ms"].clone(), doc["stall"]["lasted_ms"].clone()), (json!(9_000), json!(8_000)));
        assert_eq!(doc["captures"], json!([shot]), "its captures kept");
        assert!(rewrite_stall(&dir.join("none.json"), Value::Null).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_complete_nows_event_leaves_only_the_cars_not_received_to_rest() {
        let cars = || vec!["c1".to_string(), "c2".to_string(), "c3".to_string()];
        let got: BTreeSet<String> = ["c1".to_string(), "c3".to_string()].into();
        // complete: only the car the stream sent none of is read
        assert_eq!(after_opening(Some(true), cars(), &got), ("nows_complete", "", vec!["c2".to_string()]));
        // complete and every car received: no REST read at all
        let all: BTreeSet<String> = cars().into_iter().collect();
        assert_eq!(after_opening(Some(true), cars(), &all), ("nows_complete", "", Vec::new()));
        // not complete: as the page, only the car the stream sent none of (none when every car came)
        assert_eq!(after_opening(Some(false), cars(), &got), ("nows_incomplete", "", vec!["c2".to_string()]));
        assert_eq!(after_opening(Some(false), cars(), &all), ("nows_incomplete", "", Vec::new()));
        // none in time: the sweep of every car, whatever came
        assert_eq!(after_opening(None, cars(), &got), ("sweep", "no_nows", cars()));
        // a car the stream sent that the soak does not measure changes nothing
        let other: BTreeSet<String> = ["c9".to_string()].into();
        assert_eq!(after_opening(Some(true), cars(), &other).2, cars());
    }

    #[tokio::test]
    async fn a_reopen_whose_nows_came_complete_with_every_car_ends_at_once_and_reads_nothing() {
        let s: S = Arc::new(Mutex::new(crate::state::Shared::default()));
        with(&s, |sh| {
            for c in ["c1", "c2"] {
                sh.cars.insert(c.into(), crate::state::CarTrack { id: c.into(), ..Default::default() });
            }
        });
        // (a client of a port nothing listens on: a read is refused at once)
        let (tls, _pin) = crate::http::client().unwrap();
        let web = Arc::new(Web::new(tls, 1, "made-up-admin", "made-up-password", 1000.0));
        let i = with(&s, |sh| sh.reopen_begin());
        with(&s, |sh| {
            sh.reopen_now(i);
            sh.reopen_now(i);
        });
        let got: BTreeSet<String> = ["c1".to_string(), "c2".to_string()].into();
        recover(&web, &s, i, Some(true), &got).await.unwrap();
        let j = with(&s, |sh| crate::state::reopens_json(&sh.reopens));
        assert!(with(&s, |sh| sh.sweeps.is_empty()), "no REST read went out");
        assert_eq!(
            (j["nows_complete"].clone(), j["nows_incomplete"].clone(), j["sweep"].clone(), j["cut_off"].clone()),
            (json!(1), json!(0), json!(0), json!(0))
        );
        let r = &j["each"][0];
        assert_eq!((r["how"].clone(), r["why"].clone()), (json!("nows_complete"), Value::Null));
        assert_eq!(
            (r["opening_nows"].clone(), r["rest_cars"].clone(), r["rest_sweep"].clone()),
            (json!(2), json!(0), Value::Null)
        );
        assert!(r["took_ms"].as_u64().is_some() && r["nows_after_ms"].as_u64().is_some());
        // a reopen with no `nows` in time: every car read over REST, recorded as a sweep of them
        let k = with(&s, |sh| sh.reopen_begin());
        recover(&web, &s, k, None, &BTreeSet::new()).await.unwrap();
        let j = with(&s, |sh| crate::state::reopens_json(&sh.reopens));
        assert_eq!(
            (j["nows_complete"].clone(), j["nows_incomplete"].clone(), j["sweep"].clone(), j["cut_off"].clone()),
            (json!(1), json!(0), json!(1), json!(0))
        );
        let r = &j["each"][1];
        assert_eq!((r["how"].clone(), r["why"].clone()), (json!("sweep"), json!("no_nows")));
        assert_eq!(
            (r["rest_cars"].clone(), r["rest_sweep"].clone(), r["nows_after_ms"].clone()),
            (json!(2), json!(0), Value::Null)
        );
        let sweep = with(&s, |sh| sh.sweeps[0].clone());
        assert_eq!((sweep.cars, sweep.reads_ms.len(), sweep.errors), (2, 2, 2));
        assert!(sweep.ended_ms.is_some());
        // one the stream dropped before it decided stays undecided and cut off
        with(&s, |sh| sh.reopen_begin());
        let j = with(&s, |sh| crate::state::reopens_json(&sh.reopens));
        assert_eq!((j["cut_off"].clone(), j["each"][2]["how"].clone()), (json!(1), Value::Null));
    }

    /// A car whose opening `now` brings nothing new (a stale Now, a later one's send lost) is not read over REST once
    /// `nows` came, complete or not, as the page reads nothing then: its stall stays open, the lost Now shows.
    #[tokio::test]
    async fn a_car_whose_opening_now_is_stale_is_not_read_over_rest_and_stays_stalled() {
        for complete in [true, false] {
            let s: S = Arc::new(Mutex::new(crate::state::Shared::default()));
            let due = now_ms() - 60_000;
            with(&s, |sh| {
                sh.cars.insert("c1".into(), crate::state::CarTrack { id: "c1".into(), ..Default::default() });
                sh.mark("c1", due - 2_000, due, "log-a".into());
                sh.stalls.push(crate::state::Stall {
                    n: 0,
                    car: "c1".into(),
                    kind: "data",
                    what: "log-a".into(),
                    target_ms: due - 2_000,
                    due_ms: due,
                    accepted_ms: None,
                    detected_ms: due + 5_000,
                    ended_ms: None,
                    chaos_running: Vec::new(),
                    full_rebuild: String::new(),
                    report: String::new(),
                    verdict: String::new(),
                    held_by: String::new(),
                    capture_delay_ms: None,
                    captures: 0,
                    last_capture_ms: 0,
                    ended_by: None,
                    taken_ms: None,
                });
                let t = sh.cars.get_mut("c1").unwrap();
                t.open_stall = Some(0);
                t.marks[0].stall = Some(0);
            });
            let (tls, _pin) = crate::http::client().unwrap();
            let web = Arc::new(Web::new(tls, 1, "made-up-admin", "made-up-password", 1000.0));
            let i = with(&s, |sh| sh.reopen_begin());
            // the opening Now: its values older than the log's
            with(&s, |sh| {
                sh.reopen_now(i);
                stream_now(
                    sh,
                    "c1",
                    &json!({ "at_ms": due - 30_000, "pack_v": v(due - 30_000, "smo") }),
                    "stream_opening",
                );
            });
            let got: BTreeSet<String> = ["c1".to_string()].into();
            recover(&web, &s, i, Some(complete), &got).await.unwrap();
            with(&s, |sh| {
                assert!(sh.sweeps.is_empty(), "no REST read went out ({complete})");
                assert_eq!(sh.cars["c1"].marks.len(), 1, "the log still unshown ({complete})");
                assert_eq!(sh.stalls[0].ended_by, None, "the stall stays open ({complete})");
                let j = crate::state::reopens_json(&sh.reopens);
                let how = if complete { "nows_complete" } else { "nows_incomplete" };
                assert_eq!((j["each"][0]["how"].clone(), j["each"][0]["rest_cars"].clone()), (json!(how), json!(0)));
            });
        }
    }

    #[test]
    fn a_rest_now_read_as_the_stream_opens_shows_what_the_stream_has_not_sent() {
        let mut sh = crate::state::Shared::default();
        sh.cars.insert("c3".into(), crate::state::CarTrack { id: "c3".into(), ..Default::default() });
        let due = now_ms() - 20_000;
        sh.mark("c3", due - 2_000, due, "log-a".into());
        // the server showed the log while the stream was down; the new stream sends nothing of the car yet
        let rest = json!({ "at_ms": due, "soc_pct": v(due, "teslamate_local") });
        rest_now_shown(&mut sh, "c3", &rest);
        assert_eq!(sh.cars["c3"].marks.len(), 1, "an API value alone shows no log");
        let rest = json!({ "at_ms": due, "pack_v": v(due - 2_000, "smo") });
        rest_now_shown(&mut sh, "c3", &rest);
        assert!(sh.cars["c3"].marks.is_empty() && sh.cars["c3"].shown == 1);
        assert_eq!(sh.sse.rest_nows, 2);
        // an older Now read after the stream moved on takes nothing back
        sh.shown("c3", due + 60_000, None);
        rest_now_shown(&mut sh, "c3", &rest);
        assert_eq!(sh.cars["c3"].smo_at_ms, due + 60_000);
        // the stream's labels are its own: a REST read sets none of them
        assert_eq!((sh.cars["c3"].sse_seen_ms, sh.cars["c3"].smo_last_ms, sh.cars["c3"].sse_at_ms), (0, 0, 0));
    }

    #[test]
    fn a_now_shows_a_log_by_the_values_it_brought_not_by_the_nows_whole() {
        let mut sh = crate::state::Shared::default();
        sh.cars.insert("c1".into(), crate::state::CarTrack { id: "c1".into(), ..Default::default() });
        // the stream's first `now` of the car: its Now whole, newest SMO time 40 000
        stream_now(
            &mut sh,
            "c1",
            &json!({ "at_ms": 41_000, "speed": v(40_000, "smo"), "pack_v": v(30_000, "smo") }),
            "stream",
        );
        assert_eq!((sh.cars["c1"].smo_last_ms, sh.cars["c1"].sse_at_ms), (40_000, 41_000));
        // a log due after it whose values are older
        sh.mark("c1", 38_000, now_ms() - 10_000, "log-b".into());
        // API data alone: the Now still at 40 000, nothing of the log in it
        stream_now(&mut sh, "c1", &json!({ "at_ms": 46_000, "soc_pct": v(46_000, "teslamate_local") }), "stream");
        stream_now(&mut sh, "c1", &json!({ "at_ms": 47_000 }), "stream");
        assert_eq!(sh.cars["c1"].marks.len(), 1, "a now that brought nothing from the car showed the log");
        assert_eq!(sh.cars["c1"].smo_last_ms, 40_000);
        // the log's values, older than the newest the Now has: shown
        stream_now(&mut sh, "c1", &json!({ "at_ms": 48_000, "pack_v": v(39_151, "smo") }), "stream");
        let t = &sh.cars["c1"];
        assert!(t.marks.is_empty() && t.shown == 1);
        assert_eq!((t.smo_at_ms, t.smo_last_ms, t.now_doc["pack_v"]["at_ms"].clone()), (40_000, 39_151, json!(39_151)));
        // a stream opened again sends the car's Now whole: judged against the one before, it brings nothing
        sh.mark("c1", 39_500, now_ms(), "log-c".into());
        let before = sh.cars["c1"].now_doc.clone();
        let t = sh.cars.get_mut("c1").unwrap();
        t.prev_doc = std::mem::take(&mut t.now_doc);
        stream_now(&mut sh, "c1", &before, "stream");
        assert_eq!(sh.cars["c1"].marks.len(), 1);
        // a REST read of the Now with the log in it, before the new stream sent the car's: shown
        let mut with_c = before.clone();
        with_c["speed"] = v(39_600, "smo");
        let t = sh.cars.get_mut("c1").unwrap();
        t.now_doc = Value::Null;
        rest_now_shown(&mut sh, "c1", &with_c);
        assert!(sh.cars["c1"].marks.is_empty());
    }

    fn stall(n: usize, car: &str) -> crate::state::Stall {
        crate::state::Stall {
            n,
            car: car.into(),
            kind: "data",
            what: format!("log-{n}"),
            target_ms: 1_000,
            due_ms: 1_000,
            accepted_ms: Some(1_500),
            detected_ms: 7_000,
            ended_ms: None,
            chaos_running: Vec::new(),
            full_rebuild: String::new(),
            report: String::new(),
            verdict: String::new(),
            held_by: String::new(),
            capture_delay_ms: None,
            captures: 0,
            last_capture_ms: 7_000,
            ended_by: None,
            taken_ms: None,
        }
    }

    fn restart(at_ms: u64, down_ms: u64) -> crate::state::Restart {
        crate::state::Restart {
            kind: "kill",
            why: "chaos",
            at_ms,
            stop_ms: 10,
            down_ms,
            needed_kill: false,
            failed: false,
        }
    }

    #[test]
    fn a_capture_the_server_was_down_for_is_the_restarts_never_unknown() {
        // refused, reset or closed: the server was not there; an HTTP error is an answer
        let ms = Duration::from_millis(2_000);
        let refused = read_error("GET /api/v1/cars/c1/now: connection refused".into(), ms);
        assert!(no_answer(&refused) && refused.get("timed_out").is_none());
        assert!(no_answer(&read_error("GET /api/v1/cars/c1/now: connection reset by peer".into(), ms)));
        assert!(!no_answer(&json!({ "status": 503, "code": "starting", "body": "" })));
        assert!(!no_answer(&json!({ "at_ms": 5, "error": "a field of the answer" })));
        // no answer in time (the client's own timeout, or the capture's): a server that took the read and did not
        // answer it, never a restart's
        for e in ["GET /api/v1/cars/c1/now: no answer in 30 s", "POST /api/v1/session: no answer in 30 s"] {
            let t = read_error(e.into(), ms);
            assert!(!no_answer(&t) && t["timed_out"] == true, "{t}");
        }
        // restarts down from 100 s to 130 s and from 300 s to 310 s
        let r = [restart(100_000, 30_000), restart(300_000, 10_000)];
        assert_eq!(down_for(&r, None, 120_000, 150_000), Some(1), "reads out while it was down");
        assert_eq!(down_for(&r, None, 97_000, 101_000), Some(1), "it went down while they were out");
        assert_eq!(down_for(&r, None, 131_000, 135_000), Some(1), "refused just as it came back");
        assert_eq!(down_for(&r, None, 305_000, 340_000), Some(2), "the later restart");
        assert_eq!(down_for(&r, None, 140_000, 170_000), None, "the server was up: unknown, as before");
        // reads out long before the restart began (a /now that hung, then cut off by the stop) are not its
        assert_eq!(down_for(&r, None, 75_000, 101_000), None, "out 25 s when it began");
        assert_eq!(down_for(&r, None, 95_000, 101_000), Some(1), "out 5 s when it began");
        assert_eq!(down_for(&r, None, 94_999, 101_000), None);
        // the restart under way, not recorded yet
        assert_eq!(down_for(&r, Some(400_000), 401_000, 431_000), Some(3));
        assert_eq!(down_for(&r, Some(500_000), 401_000, 431_000), None, "begun after the reads ended");
        assert_eq!(down_for(&r, Some(420_000), 401_000, 431_000), None, "begun 19 s into the reads");
        let v = down_verdict(2);
        assert!(v.starts_with(DOWN) && v.contains("restart 2") && !v.contains("unknown"), "{v}");
        assert_eq!(
            (down_restart(&v), down_restart(&down_verdict(14)), down_restart("data: x")),
            (Some("2"), Some("14"), None)
        );
    }

    #[test]
    fn a_stall_whose_capture_met_a_restart_and_that_ended_before_the_retake_says_so() {
        let mut sh = crate::state::Shared { stalls: vec![stall(0, "c3"), stall(1, "c4")], ..Default::default() };
        // stall 0's capture got no answer from the server down for restart 4; stall 1's /system/health answered
        for st in sh.stalls.iter_mut() {
            st.verdict = down_verdict(4);
        }
        sh.stalls[0].held_by = format!("{DOWN_HELD}4");
        sh.stalls[1].held_by = "lock: rebuild for 70 s".into();
        // the restart cleared them: the retakes get their slots once the logs were shown
        assert_eq!(begin_capture(&mut sh, 0, true, 1_000), Some("ended"));
        assert_eq!(begin_capture(&mut sh, 1, true, 1_000), Some("ended"));
        let v = &sh.stalls[0].verdict;
        assert!(v.starts_with("ended: ") && v.contains("restart 4") && v.contains("none taken"), "{v}");
        assert!(!v.contains("captured again once it was back") && !v.starts_with(DOWN), "{v}");
        assert_eq!(sh.stalls[0].held_by, "unknown (no capture got an answer)");
        assert_eq!(sh.stalls[1].held_by, "lock: rebuild for 70 s", "what /system/health said is kept");
        assert_eq!(sh.capture_stats.ended_left_out, 2);
    }

    #[test]
    fn one_capture_of_a_car_at_a_time_each_stall_once() {
        let cars = ["c1", "c1", "c2", "c1"];
        let car_of = |i: usize| cars.get(i).map(|c| c.to_string());
        let mut q = Queue::default();
        for i in [0, 1, 2, 0, 3, 9] {
            q.want(i);
        }
        assert_eq!(q.wanted, [0, 1, 2, 3, 9], "a stall wanted again while it waits is one capture");
        assert_eq!(q.take(car_of), [(0, "c1".to_string()), (2, "c2".to_string())]);
        assert_eq!(q.wanted, [1, 3], "c1's others wait for its capture; an unknown stall is dropped");
        assert!(q.take(car_of).is_empty(), "c1 still busy");
        q.want(2);
        assert!(q.take(car_of).is_empty(), "c2's again waits for its capture under way");
        q.done("c1");
        assert_eq!(q.take(car_of), [(1, "c1".to_string())]);
        q.done("c2");
        assert_eq!(q.take(car_of), [(2, "c2".to_string())]);
        q.done("c1");
        assert_eq!(q.take(car_of), [(3, "c1".to_string())]);
        assert!(q.wanted.is_empty());
    }

    #[test]
    fn a_capture_of_a_stall_that_ended_or_a_late_repeat_is_left_out_and_counted() {
        assert_eq!(left_out(true, false, false), Some("ended"));
        assert_eq!(left_out(false, true, true), Some("late"));
        assert_eq!(left_out(false, false, true), None, "a stall's first capture is taken, late or not");
        assert_eq!(left_out(false, true, false), None);
        let mut sh = crate::state::Shared {
            stalls: vec![stall(0, "c1"), stall(1, "c2"), stall(2, "c3"), stall(3, "c4")],
            ..Default::default()
        };
        sh.stalls[1].ended_ms = Some(9_000);
        sh.stalls[2].captures = 1;
        sh.stalls[3].captures = 1;
        sh.stalls[3].ended_ms = Some(9_000);
        sh.stalls[3].verdict = "data: GET /cars/{car}/now is behind too".into();
        // a first capture, 40 s after it was queued: taken, and late
        assert_eq!(begin_capture(&mut sh, 0, false, 40_000), None);
        // one whose stall ended (by the run, or as the log it waited on was shown), and a late repeat
        assert_eq!(begin_capture(&mut sh, 1, false, 1_000), Some("ended"));
        assert!(sh.stalls[1].verdict.starts_with("ended: ") && sh.stalls[1].verdict.contains("none taken"));
        assert_eq!(begin_capture(&mut sh, 0, true, 1_000), Some("ended"));
        assert_eq!(begin_capture(&mut sh, 2, false, LATE_MS + 1), Some("late"));
        assert_eq!(begin_capture(&mut sh, 2, false, LATE_MS), None, "on time");
        // an ended stall keeps the verdict its capture gave it
        assert_eq!(begin_capture(&mut sh, 3, false, 1_000), Some("ended"));
        assert!(sh.stalls[3].verdict.starts_with("data: "));
        let cs = sh.capture_stats;
        assert_eq!((cs.late, cs.late_left_out, cs.ended_left_out, cs.server_down), (2, 1, 3, 0));
        assert_eq!(sh.capture_stats.json()["late"], 2);
        const { assert!(CAPTURES_AT_ONCE >= 16) };
    }

    #[test]
    fn a_capture_shows_the_connections_row_of_the_last_look_and_never_reads_the_page() {
        let mut sh = crate::state::Shared::default();
        sh.cars.insert("c1".into(), crate::state::CarTrack { id: "c1".into(), ..Default::default() });
        let page = json!({ "read_ms": 50_000, "connections": [
            { "id": "smo:c1", "last_ok_ms": 49_000, "status": "live" },
            { "id": "smo:c9", "last_ok_ms": 1 },
            { "id": "mqtt", "status": "off" } ] });
        overview_read(&mut sh, &page);
        let t = &sh.cars["c1"];
        assert_eq!((t.overview_row["status"].clone(), t.overview_read_ms), (json!("live"), 50_000));
        assert_eq!(t.overview_last_ok_ms, Some(49_000));
        assert_eq!(sh.overview_reads, 1);
        // the capture's own reads: the server's health, the car's Now, its health and the full rebuild, never the page
        let src = include_str!("watch.rs");
        let body = &src[src.find("async fn capture(").unwrap()..src.find("fn down_verdict(").unwrap()];
        assert!(!body.contains(concat!("/integrations", "/overview")), "a capture reads the whole connections page");
    }

    #[test]
    fn the_plug_fallback_never_counts_as_an_smo_time() {
        // the engine can stamp `charge.plugged` (the TeslaMate fallback) with the Now's time and an SMO origin
        let now = json!({ "at_ms": 50, "charge": { "plugged": v(50, "smo"), "power_kw": v(12, "smo") } });
        assert_eq!(smo_at(&now), 12);
        let only = json!({ "at_ms": 50, "charge": { "plugged": v(50, "smo") } });
        assert_eq!(smo_at(&only), 0);
    }
}
