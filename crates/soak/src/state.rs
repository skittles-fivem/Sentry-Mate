//! What the run knows, shared by its parts: each car's logs due and waiting to show on its Overview (marks), the
//! latencies, the stalls, the chaos actions running and done, the restarts, the full rebuild's time, the live
//! stream's health.
//!
//! A mark is made when a car's log is due (its minute is over and the bridge sends it), before it is delivered, and
//! its clock starts then: a server that is slow to take the log, or refuses it, shows as a stall the same as one
//! that took it and did not show it.

use crate::util::{lk, now_ms, utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

/// The most latencies kept for the whole run's quantiles (the minute's are kept apart).
const LAT_KEEP: usize = 2_000_000;
/// The most marks a car keeps waiting (older ones are dropped and counted).
const MARKS_KEEP: usize = 2_000;
/// The chaos actions kept in the "recently done" ring.
const DONE_KEEP: usize = 300;
/// The page draws its live values at most once a second: a log the live stream showed must be drawn this long after
/// (its pace and a margin), and a page mark gets this much more than the threshold from its due time.
pub const PAGE_SLACK_MS: u64 = 2_000;

/// A log a car's Overview must show: shown once a `now` of the car carries a value read from the car (`sources`
/// SMO) at or past `target_ms`, the log's newest sample.
#[derive(Debug, Clone)]
pub struct Mark {
    pub target_ms: u64,
    /// When the bridge sends the log (a second and a half after its last frame): the stall clock starts here.
    pub due_ms: u64,
    /// When the server accepted it (`None`: not yet).
    pub accepted_ms: Option<u64>,
    /// The log's name.
    pub what: String,
    pub stall: Option<usize>,
    /// When the live stream showed it (page marks only): a page stall is counted from here, so a log the stream
    /// was late with is the data stall's, not the page's too.
    pub streamed_ms: Option<u64>,
}

/// A car's upload under way: the log, since when, the tries and the last answer.
#[derive(Debug, Clone, Default)]
pub struct Uploading {
    pub what: String,
    pub due_ms: u64,
    pub tries: u32,
    pub last: String,
}

#[derive(Debug, Default)]
pub struct CarTrack {
    pub id: String,
    pub key: String,
    pub live: bool,
    /// What else this car is for: `full rate`, `years of API data before its CAN`, `CAN logger stops` (none: a car).
    pub role: Vec<&'static str>,
    /// Its logs are measured from this time on (0: from the start of the measured run): a car that came back in the
    /// run is measured once its backlog is sent.
    pub measured_from_ms: u64,
    pub marks: VecDeque<Mark>,
    pub marks_dropped: u64,
    /// Each measured log of the car, in order (the newest 100 000 kept): when it was due, and when the server took it
    /// (`None`: not yet). A stall a restart excuses whose log the stopped server had taken must end before the car's
    /// next log is due ([`Shared::excused_too_late`]).
    pub logs: Vec<(u64, Option<u64>)>,
    /// The car's Now as the live stream built it (its first `now` whole, then each delta merged in).
    pub now_doc: Value,
    /// The car's Now as the stream before this one built it (a stream opened again starts its own afresh): what a
    /// `now` or a REST Now is new against until this stream sends the car's.
    pub prev_doc: Value,
    /// The newest `now.at_ms` the live stream carried for the car (any input), and when its latest `now` came (the
    /// stream's only: not a REST read's).
    pub sse_at_ms: u64,
    pub sse_seen_ms: u64,
    /// The newest time of a value read from the car (SMO) in any `now` seen of the car (for the report: a mark is
    /// shown by each `now`'s own SMO time, [`Shared::shown`]).
    pub smo_at_ms: u64,
    /// The SMO time of the latest `now` on the stream that brought values from the car (`crate::watch::fresh_smo`):
    /// what the stream shows now, which a stall capture judges it by (a `now` can carry an older SMO time than one
    /// before it). Not a REST read's.
    pub smo_last_ms: u64,
    /// Logs due in the measured run, and accepted by the server.
    pub due: u64,
    pub posted: u64,
    pub shown: u64,
    pub lat: Vec<u32>,
    /// Due to accepted, ms.
    pub upload_lat: Vec<u32>,
    pub open_stall: Option<usize>,
    pub last_ack_ms: u64,
    /// The longest time without an accepted log (from the measured run's start, to its end), and when it ended.
    pub max_gap_ms: u64,
    pub max_gap_end_ms: u64,
    /// What the car's sender is delivering now (a log or a sidecar), its tries and last answer.
    pub uploading: Option<Uploading>,
    /// Logs due and not yet delivered (queued for the sender, or being sent).
    pub to_send: u64,
    /// The car's CAN logger stopped for good at this time (its API data goes on).
    pub logger_stopped_ms: Option<u64>,
    /// The Overview's connections row (`smo:<car>`): its `last_ok_ms` at the last look.
    pub overview_last_ok_ms: Option<u64>,
    /// That row whole as the last look read it, and the answer's `read_ms` (what a stall capture shows of the
    /// connections page: it never asks for the whole page itself).
    pub overview_row: Value,
    pub overview_read_ms: u64,
    /// The browser's Overview page of the car (with `--browser`): marks waiting for the page to draw them, its
    /// latencies (due to drawn) and the newest SMO time it drew.
    pub page: bool,
    pub page_marks: VecDeque<Mark>,
    pub page_lat: Vec<u32>,
    pub page_at_ms: u64,
    pub page_draws: u64,
    /// Exceptions in the page (`pageerror`; the first 50 kept, all counted): each fails the run.
    pub page_errors: Vec<String>,
    pub page_exceptions: u64,
    /// The watcher's own trouble (a page sent away, reloading): noted only.
    pub watch_errors: Vec<String>,
    /// The watcher's lines of the car it could not read (each also a watch error).
    pub watch_unread: u64,
}

#[derive(Debug, Clone)]
pub struct Stall {
    pub n: usize,
    pub car: String,
    /// `data` (the live stream did not show it) or `page` (the stream did, the browser's page did not draw it).
    pub kind: &'static str,
    pub what: String,
    pub target_ms: u64,
    pub due_ms: u64,
    /// When the server accepted the log, as known when the stall was found (`None`: not accepted then).
    pub accepted_ms: Option<u64>,
    pub detected_ms: u64,
    pub ended_ms: Option<u64>,
    pub chaos_running: Vec<String>,
    /// The full rebuild's state when found (`running copying`, `idle` ...).
    pub full_rebuild: String,
    pub report: String,
    pub verdict: String,
    /// What held the car's lock at the first capture (`/system/health` `engine.holds`).
    pub held_by: String,
    /// From found to the first capture's first answer, ms.
    pub capture_delay_ms: Option<u64>,
    pub captures: u32,
    pub last_capture_ms: u64,
    /// What ended it: `stream` (a `now` on the live stream), `stream_opening` (one of the `now` events the stream sent
    /// as it opened, before its `nows` event), `rest_sweep` (a REST Now of the sweep as the stream opened) or
    /// `page_draw` (a draw of the page). `None`: still open.
    pub ended_by: Option<&'static str>,
    /// When the server took the log whose showing ended it (`None`: not known taken).
    pub taken_ms: Option<u64>,
}

/// How a stall in a restart's window ended ([`Stall::restart_end`]): the REST sweep as the stream opened again read
/// the Now, the stream opened again sent it among the cars' newest Nows before its `nows` event (`stream_opening`),
/// the server's start handed the log the stop left back to its car and the stream carried its Now later (a lane
/// re-queue: the log was taken before the server listened again), the stream carried a Now of a log the server
/// took once it was back, the old process's stream carried it before the server went down (it ended before the server
/// listened again), or a page drew it.
pub const RESTART_ENDS: [&str; 6] =
    ["rest_sweep", "stream_opening", "lane_requeue", "stream", "stream_before_down", "page_draw"];

/// When a restart excuses a stall (or a gap), set once at the start.
#[derive(Debug, Clone, Copy)]
pub struct Rules {
    /// A stall that ended within this long after the server listened again is the restart's.
    pub grace_ms: u64,
    /// The stall threshold.
    pub threshold_ms: u64,
    /// A restart that took longer than this from its start to listening again (or a graceful stop that needed the
    /// kill) excuses nothing: it is a failure of its own.
    pub restart_max_ms: u64,
}

impl Default for Rules {
    fn default() -> Rules {
        Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 }
    }
}

/// A watcher tick (200 ms) that took longer than this is a host freeze.
pub const FREEZE_MS: u64 = 5_000;

/// A host slows before its watcher tick first takes over [`FREEZE_MS`]: a span may begin this long before a freeze
/// and still be its; freezes this close together are one freeze.
pub const FREEZE_LEAD_MS: u64 = 30_000;

/// Whether a span `[from, to]` (a stall from its due time, or a gap from its last log) is a host freeze's: it could
/// not have been one more than [`FREEZE_LEAD_MS`] before the freeze began, and it ended within the grace after it.
/// Freezes less than [`FREEZE_LEAD_MS`] apart count as one, from the first one's start to the last one's end. The
/// index of the run's first freeze.
pub fn freeze_span(freezes: &[(u64, u64)], rules: &Rules, from: u64, allowed: u64, to: u64) -> Option<usize> {
    let mut i = 0;
    while i < freezes.len() {
        let (a, mut b) = freezes[i];
        let mut j = i + 1;
        while j < freezes.len() && freezes[j].0 <= b + FREEZE_LEAD_MS {
            b = b.max(freezes[j].1);
            j += 1;
        }
        if a <= to && from + allowed + FREEZE_LEAD_MS >= a && to <= b + rules.grace_ms {
            return Some(i);
        }
        i = j;
    }
    None
}

/// Whether a span `[from, to]` (a stall from its due time, or a gap from its last log) is a restart's: it could not
/// have been a stall (or a gap) before the restart began (`from + allowed >= at`, `allowed` the threshold or the gap
/// allowed), it ended within the grace after the server listened again, and no restart it overlapped was too long.
/// The restart's index.
pub fn excused_span(restarts: &[Restart], rules: &Rules, from: u64, allowed: u64, to: u64) -> Option<usize> {
    let overlaps = |r: &Restart| r.at_ms <= to && from <= r.at_ms + r.down_ms;
    if restarts.iter().any(|r| overlaps(r) && r.bad(rules.restart_max_ms)) {
        return None;
    }
    // (a bad restart is never the one that excuses a span, even one that began after the server was back)
    restarts.iter().position(|r| {
        let back = r.at_ms + r.down_ms;
        !r.bad(rules.restart_max_ms) && r.at_ms <= to && from + allowed >= r.at_ms && to <= back + rules.grace_ms
    })
}

/// The measured logs' upload latencies told apart from the restarts: a log due or under way while the server was down
/// is sent again every second until it listens again (the bridge's retry of an unreachable server), so its time from
/// due to accepted is mostly the down window, not the server queueing it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct UploadSplit {
    /// Due to accepted, ms, of the logs whose upload overlapped no restart.
    pub outside: Vec<u32>,
    /// For each restart, of the logs whose upload overlapped it (the last one begun before it was accepted, when it
    /// overlapped more): from when the server listened again (or the log was due, when later) to accepted, ms.
    pub after_back: Vec<Vec<u32>>,
}

/// [`UploadSplit`] of `uploads` (each a log's due and accepted times).
pub fn upload_split(uploads: &[(u64, u64)], restarts: &[Restart]) -> UploadSplit {
    let mut out = UploadSplit { outside: Vec::new(), after_back: vec![Vec::new(); restarts.len()] };
    for &(due, accepted) in uploads {
        let hit = restarts
            .iter()
            .enumerate()
            .filter(|(_, r)| r.at_ms <= accepted && due <= r.back_ms())
            .max_by_key(|(_, r)| r.at_ms);
        match hit {
            Some((i, r)) => out.after_back[i].push(ms32(accepted.saturating_sub(due.max(r.back_ms())))),
            None => out.outside.push(ms32(accepted.saturating_sub(due))),
        }
    }
    out
}

/// How far a car's CAN Bridge row on the connections page may lag its last accepted upload, and how old that upload
/// must be at the read, before the row is behind.
pub const OVERVIEW_LAG_MS: u64 = 30_000;

/// Whether a car's CAN Bridge row on the connections page is behind its uploads at a read (`read`, the answer's
/// `read_ms`): its last accepted upload (`last_ack`) is over [`OVERVIEW_LAG_MS`] old and the row's `last_ok` (None:
/// no contact) over [`OVERVIEW_LAG_MS`] older than it. Excused when a kill (a restart of `kind` `kill`) began at or
/// after that upload and the read is within the grace after the server was back: a kill loses the contacts the
/// server had not saved yet, and the row is right again at the car's next upload. A graceful restart excuses
/// nothing (its stop saves the contacts, so a row behind after it is behind), nor does a bad restart.
pub fn overview_behind(last_ack: u64, ok: Option<u64>, read: u64, restarts: &[Restart], rules: &Rules) -> bool {
    let behind = last_ack > 0 && last_ack + OVERVIEW_LAG_MS < read && ok.is_none_or(|o| o + OVERVIEW_LAG_MS < last_ack);
    behind
        && !restarts.iter().any(|r| {
            r.kind == "kill"
                && !r.bad(rules.restart_max_ms)
                && r.at_ms >= last_ack
                && read <= r.at_ms + r.down_ms + rules.grace_ms
        })
}

impl Stall {
    /// Excused by a restart: it ended within the grace after the server was listening again from a restart it
    /// overlapped, and it was not a stall yet when the restart began (one already late then was not the restart's).
    /// A stall still open, one that lasted past that grace, or one overlapping a restart that was too long, counts.
    pub fn excused(&self, restarts: &[Restart], rules: &Rules) -> Option<usize> {
        let end = self.ended_ms?;
        let allowed = rules.threshold_ms + if self.kind == "page" { PAGE_SLACK_MS } else { 0 };
        excused_span(restarts, rules, self.due_ms, allowed, end)
    }

    /// Excused by a host freeze, as by a restart.
    pub fn freeze_excused(&self, freezes: &[(u64, u64)], rules: &Rules) -> Option<usize> {
        let end = self.ended_ms?;
        let allowed = rules.threshold_ms + if self.kind == "page" { PAGE_SLACK_MS } else { 0 };
        freeze_span(freezes, rules, self.due_ms, allowed, end)
    }

    /// Counted: excused by neither a restart nor a host freeze.
    pub fn counted(&self, restarts: &[Restart], freezes: &[(u64, u64)], rules: &Rules) -> bool {
        self.excused(restarts, rules).is_none() && self.freeze_excused(freezes, rules).is_none()
    }

    /// The restart whose window (from its start until the grace after the server listened again) the stall ended in,
    /// and what ended it there ([`RESTART_ENDS`]). None: still open, or it ended in no restart's window (one that
    /// ran on past the window is not counted: the check of the car's next log grades it).
    pub fn restart_end(&self, restarts: &[Restart], rules: &Rules) -> Option<(usize, &'static str)> {
        let end = self.ended_ms?;
        let i = restarts.iter().rposition(|r| r.at_ms <= end && end <= r.back_ms() + rules.grace_ms)?;
        let back = restarts[i].back_ms();
        let how = match self.ended_by? {
            "rest_sweep" => "rest_sweep",
            "page_draw" => "page_draw",
            _ if end < back => "stream_before_down",
            "stream_opening" => "stream_opening",
            _ if self.taken_ms.is_some_and(|t| t < back) => "lane_requeue",
            _ => "stream",
        };
        Some((i, how))
    }

    pub fn json(&self, restarts: &[Restart], freezes: &[(u64, u64)], rules: &Rules) -> Value {
        let excused = self.excused(restarts, rules);
        let frozen = self.freeze_excused(freezes, rules);
        let restart_end = self.restart_end(restarts, rules);
        json!({
            "n": self.n, "car": self.car, "kind": self.kind, "what": self.what, "target_ms": self.target_ms,
            "due_ms": self.due_ms, "accepted_ms": self.accepted_ms, "detected_ms": self.detected_ms,
            "ended_ms": self.ended_ms,
            "lasted_ms": self.ended_ms.unwrap_or_else(now_ms).saturating_sub(self.due_ms),
            "excused_by_restart": excused.map(|i| i + 1), "excused_by_freeze": frozen.map(|i| i + 1),
            "counted": excused.is_none() && frozen.is_none(),
            "chaos_running": self.chaos_running, "full_rebuild": self.full_rebuild,
            "verdict": self.verdict, "held_by": self.held_by, "capture_delay_ms": self.capture_delay_ms,
            "report": self.report, "captures": self.captures,
            "ended_by": self.ended_by, "taken_ms": self.taken_ms,
            "restart_window": restart_end.map(|(i, _)| i + 1),
            "ended_in_restart_window_by": restart_end.map(|(_, how)| how),
        })
    }
}

/// How many stalls in a restart's window each way ended ([`Stall::restart_end`]), every one of [`RESTART_ENDS`].
pub fn restart_ends(stalls: &[Stall], restarts: &[Restart], rules: &Rules) -> BTreeMap<&'static str, u64> {
    let mut out: BTreeMap<&'static str, u64> = RESTART_ENDS.iter().map(|k| (*k, 0)).collect();
    for (_, how) in stalls.iter().filter_map(|s| s.restart_end(restarts, rules)) {
        *out.entry(how).or_default() += 1;
    }
    out
}

/// A sweep of REST Now reads as the live stream opened (again): each car's `GET /cars/{car}/now`, a few at a time.
#[derive(Debug, Clone, Default)]
pub struct Sweep {
    pub started_ms: u64,
    /// `None`: cut off (the stream dropped again, or the run ended) before every read was back.
    pub ended_ms: Option<u64>,
    pub cars: usize,
    /// Each read's time from going out to its answer (or error), ms, in the order they came back.
    pub reads_ms: Vec<u32>,
    pub errors: u64,
    /// Stalls a read of this sweep ended.
    pub stalls_ended: u64,
}

impl Sweep {
    pub fn json(&self, restarts: &[Restart]) -> Value {
        let mut r = self.reads_ms.clone();
        let mean = if r.is_empty() { 0 } else { r.iter().map(|&x| u64::from(x)).sum::<u64>() / r.len() as u64 };
        // (the restart it followed: the last one the server was back from as it began)
        let after = restarts.iter().rposition(|x| x.back_ms() <= self.started_ms).map(|i| i + 1);
        json!({
            "started_ms": self.started_ms, "started": utc(self.started_ms), "ended_ms": self.ended_ms,
            "took_ms": self.ended_ms.map(|e| e.saturating_sub(self.started_ms)), "cut_off": self.ended_ms.is_none(),
            "cars": self.cars, "reads": r.len(), "errors": self.errors, "stalls_ended": self.stalls_ended,
            "after_restart": after,
            "read_ms": { "mean": mean, "p50": crate::util::quantile(&mut r, 0.5), "p99": crate::util::quantile(&mut r, 0.99),
                         "max": r.iter().max() },
        })
    }
}

/// How the live stream's opening (again) brought each car's Now ([`crate::watch::events`]): the server's opening
/// `now` events up to its `nows` event, then a REST read only of the cars not among them (`nows_complete`, or
/// `nows_incomplete` when the `nows` said not complete), or the REST sweep of every car (`sweep`: no `nows` came in
/// time).
#[derive(Debug, Clone, Default)]
pub struct Reopen {
    pub opened_ms: u64,
    /// The `now` events before the `nows` event (or before the wait for it ended).
    pub opening_nows: u64,
    /// When the `nows` event came (`None`: none in time).
    pub nows_ms: Option<u64>,
    /// `nows_complete`, `nows_incomplete` or `sweep`; empty while it waits for the `nows` event.
    pub how: &'static str,
    /// For a sweep: `no_nows`.
    pub why: &'static str,
    /// The cars read over REST ([`Reopen::sweep`]): all of them for a sweep, those not received with a `nows`.
    pub rest_cars: usize,
    /// The REST reads' sweep ([`Shared::sweeps`]), when any went out.
    pub sweep: Option<usize>,
    /// When every car's Now was in (`None`: cut off, the stream dropped again or the run ended first).
    pub ended_ms: Option<u64>,
}

impl Reopen {
    pub fn json(&self) -> Value {
        json!({
            "opened_ms": self.opened_ms, "opened": utc(self.opened_ms),
            "how": if self.how.is_empty() { Value::Null } else { json!(self.how) },
            "why": if self.why.is_empty() { Value::Null } else { json!(self.why) },
            "opening_nows": self.opening_nows,
            "nows_after_ms": self.nows_ms.map(|t| t.saturating_sub(self.opened_ms)),
            "rest_cars": self.rest_cars, "rest_sweep": self.sweep,
            "took_ms": self.ended_ms.map(|e| e.saturating_sub(self.opened_ms)), "cut_off": self.ended_ms.is_none(),
        })
    }
}

/// `report.json`'s `stream_reopens`: each reopen ([`Reopen`]) and how many recovered each way.
pub fn reopens_json(reopens: &[Reopen]) -> Value {
    let n = |how: &str| reopens.iter().filter(|r| r.how == how).count();
    let took = |how: &str| {
        let mut t: Vec<u32> = reopens
            .iter()
            .filter(|r| r.how == how)
            .filter_map(|r| r.ended_ms.map(|e| ms32(e.saturating_sub(r.opened_ms))))
            .collect();
        json!({ "p50": crate::util::quantile(&mut t, 0.5), "max": t.iter().max() })
    };
    json!({
        "nows_complete": n("nows_complete"), "nows_incomplete": n("nows_incomplete"), "sweep": n("sweep"),
        "cut_off": reopens.iter().filter(|r| r.ended_ms.is_none()).count(),
        "took_ms": {
            "nows_complete": took("nows_complete"), "nows_incomplete": took("nows_incomplete"), "sweep": took("sweep"),
        },
        "each": reopens.iter().map(Reopen::json).collect::<Vec<_>>(),
    })
}

/// The stall captures that did not go as planned (`report.json`'s `captures`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CaptureStats {
    /// Captures that waited over their limit for a slot (a first one is taken all the same, named late).
    pub late: u64,
    /// Of those, the repeats left out (the stall's next minute's comes).
    pub late_left_out: u64,
    /// Captures left out because their stall had ended before they began.
    pub ended_left_out: u64,
    /// Captures the server did not answer while it was down for a restart (taken again once it was back).
    pub server_down: u64,
}

impl CaptureStats {
    pub fn json(&self) -> Value {
        json!({ "late": self.late, "late_left_out": self.late_left_out, "ended_left_out": self.ended_left_out,
                "server_down": self.server_down })
    }
}

#[derive(Debug, Clone)]
pub struct Running {
    pub name: String,
    pub detail: String,
    pub started_ms: u64,
}

/// What a waiting action's detail ends with (see [`Shared::waiting`]).
pub const WAITING: &str = " (waiting its turn)";

/// How an import's outcome begins when the server refused it as another import held its one import slot (`409
/// import_running`): a failure, as the chaos runs one import at a time (see [`Shared::leaked_imports`]).
pub const LEAKED_IMPORT: &str = "failed:import_running";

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
    /// The cars' Nows read over REST as the stream opened (again), as the page does: their answers, and the reads that
    /// got none.
    pub rest_nows: u64,
    pub rest_now_errors: u64,
    pub last_error: String,
}

#[derive(Debug, Clone)]
pub struct Restart {
    pub kind: &'static str,
    /// Why: `chaos` (at random) or `inside a full rebuild`.
    pub why: &'static str,
    pub at_ms: u64,
    pub stop_ms: u64,
    /// From the restart's start until both ports listened again.
    pub down_ms: u64,
    /// A graceful stop (SIGTERM) that did not end in time and was killed.
    pub needed_kill: bool,
    /// The server did not come back.
    pub failed: bool,
}

impl Restart {
    /// When the server listened again.
    pub fn back_ms(&self) -> u64 {
        self.at_ms + self.down_ms
    }

    /// Too long (start to listening over `max_ms`), a graceful stop that needed the kill, or no server after it: a
    /// failure of its own, excusing nothing.
    pub fn bad(&self, max_ms: u64) -> bool {
        self.failed || self.needed_kill || self.down_ms > max_ms
    }

    pub fn json(&self, max_ms: u64) -> Value {
        json!({ "kind": self.kind, "why": self.why, "at_ms": self.at_ms, "stop_ms": self.stop_ms,
                "down_ms": self.down_ms, "needed_kill": self.needed_kill, "failed": self.failed,
                "too_long": self.bad(max_ms) })
    }
}

/// A restart under way (begun, the server not listening again yet): kept so one still under way when the run ends
/// is recorded all the same ([`Shared::abandon_restart`]).
#[derive(Debug, Clone)]
pub struct OpenRestart {
    pub kind: &'static str,
    pub why: &'static str,
    pub at_ms: u64,
    /// Its running action.
    pub id: u64,
}

/// The full rebuild as the run saw it (`GET /system/full-rebuild` every few seconds).
#[derive(Debug, Default, Clone)]
pub struct FullSeen {
    /// `idle`, `running`, `done` ...; with its phase and hold.
    pub state: String,
    pub phase: String,
    pub hold: String,
    /// Running and not held (paused, put off): working.
    pub working: bool,
    pub running_ms: u64,
    pub working_ms: u64,
    pub longest_working_ms: u64,
    pub this_working_ms: u64,
    pub last_look_ms: u64,
    pub phases_ms: BTreeMap<String, u64>,
    pub runs_seen: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
pub struct Shared {
    pub cars: BTreeMap<String, CarTrack>,
    pub running: BTreeMap<u64, Running>,
    pub next_running: u64,
    pub done: VecDeque<Value>,
    pub actions: BTreeMap<String, ActionStats>,
    pub restarts: Vec<Restart>,
    /// When a restart excuses a stall.
    pub rules: Rules,
    /// The server is being restarted since then.
    pub down_since: Option<u64>,
    /// The restart under way, if any.
    pub open_restart: Option<OpenRestart>,
    /// The car that came back from days away in the run (`--return-after-mins`): how it went (`null`: none yet).
    pub returning: Value,
    pub last_up_ms: u64,
    pub sse: SseStats,
    pub stalls: Vec<Stall>,
    /// How the stall captures went (late, left out, the server down).
    pub capture_stats: CaptureStats,
    /// Host freezes: spans (from, to) over which the watcher's 200 ms tick took more than [`FREEZE_MS`] (the machine
    /// itself stood still: memory pressure, a paused VM); a stall overlapping one is excused as a restart's is.
    pub freezes: Vec<(u64, u64)>,
    pub lat_all: Vec<u32>,
    pub lat_minute: Vec<u32>,
    /// From the server's send of each `now` on the live stream (its `sent_ms`, when the server sends one) to its
    /// arrival here (ms): the stream's delivery alone, apart from the server's lag that `lat_*` include
    /// ([`Shared::delivered`]). The run's (the first [`LAT_KEEP`]), this minute's, and each minute's figures so far.
    pub delivery_all: Vec<u32>,
    pub delivery_minute: Vec<u32>,
    pub delivery_minutes: Vec<Value>,
    pub upload_lat_all: Vec<u32>,
    /// Each measured log's due and accepted times (the first [`LAT_KEEP`]): its upload latency told apart from the
    /// restarts' down windows ([`upload_split`]).
    pub uploads: Vec<(u64, u64)>,
    pub page_lat_all: Vec<u32>,
    pub posted_minute: u64,
    pub posted: u64,
    pub backlog_posted: u64,
    pub history_posted: u64,
    pub upload_errors: BTreeMap<String, u64>,
    pub live_frames: u64,
    pub live_ended: BTreeMap<String, u64>,
    pub overview_behind: u64,
    /// Lines of the browser watcher read as none of its kinds (each also a watch error of its car): a check fails.
    pub browser_unread: u64,
    pub overview_reads: u64,
    pub full: FullSeen,
    pub mqtt: BTreeMap<String, u64>,
    pub notes: VecDeque<String>,
    /// The lists probe's timed reads of the list of cars and the attention list ([`crate::lists`]).
    pub lists: Vec<crate::lists::Probe>,
    /// The page-load probe's timed cold loads ([`crate::pageload`]).
    pub page_loads: Vec<crate::pageload::Load>,
    /// What went wrong in its pages after they were drawn: how often, and the first ones.
    pub page_load_after_n: u64,
    pub page_load_after: Vec<String>,
    /// Its rounds whose session the server did not end.
    pub page_load_sign_out_failed: u64,
    /// The REST sweeps as the live stream opened (again) ([`Sweep`]).
    pub sweeps: Vec<Sweep>,
    /// How each opening (again) of the live stream brought the cars' Nows ([`Reopen`]).
    pub reopens: Vec<Reopen>,
    /// When the server's process now running was started (this run's spawn of it; 0: not yet).
    pub server_started_ms: u64,
    /// Each minute's CPU of the soak itself and of its browsers beside the latency (`crate::cpu`).
    pub cpu_minutes: Vec<Value>,
}

pub type S = Arc<Mutex<Shared>>;

fn keep(v: &mut Vec<u32>, x: u32) {
    v.push(x);
    if v.len() > 100_000 {
        v.drain(..50_000);
    }
}

fn ms32(x: u64) -> u32 {
    x.min(u64::from(u32::MAX)) as u32
}

impl Shared {
    /// A measured log is due: its mark, made before it is delivered.
    pub fn mark(&mut self, car: &str, target_ms: u64, due_ms: u64, what: String) {
        let Some(t) = self.cars.get_mut(car) else { return };
        t.due += 1;
        if t.logs.len() >= 100_000 {
            t.logs.drain(..50_000);
        }
        t.logs.push((due_ms, None));
        let m = Mark { target_ms, due_ms, accepted_ms: None, what, stall: None, streamed_ms: None };
        if t.page {
            if t.page_marks.len() >= MARKS_KEEP {
                t.page_marks.pop_front();
            }
            t.page_marks.push_back(m.clone());
        }
        if t.marks.len() >= MARKS_KEEP {
            t.marks.pop_front();
            t.marks_dropped += 1;
        }
        t.marks.push_back(m);
    }

    /// The server took a measured log (`what`), due at `due_ms`.
    pub fn accepted(&mut self, car: &str, what: &str, due_ms: u64) {
        let now = now_ms();
        let Some(t) = self.cars.get_mut(car) else { return };
        t.posted += 1;
        self.posted += 1;
        self.posted_minute += 1;
        let gap = now.saturating_sub(t.last_ack_ms.max(due_ms.saturating_sub(60_000)));
        if t.last_ack_ms > 0 && gap > t.max_gap_ms {
            t.max_gap_ms = gap;
            t.max_gap_end_ms = now;
        }
        t.last_ack_ms = now;
        if let Some(l) = t.logs.iter_mut().rev().find(|l| l.0 == due_ms && l.1.is_none()) {
            l.1 = Some(now);
        }
        let up = ms32(now.saturating_sub(due_ms));
        keep(&mut t.upload_lat, up);
        if self.upload_lat_all.len() < LAT_KEEP {
            self.upload_lat_all.push(up);
            self.uploads.push((due_ms, now));
        }
        for m in t.marks.iter_mut().chain(t.page_marks.iter_mut()) {
            if m.what == what {
                m.accepted_ms = Some(now);
            }
        }
    }

    /// A `now` on the live stream the server sent at `sent_ms` (its `sent_ms`) came at `seen_ms`: its delivery.
    pub fn delivered(&mut self, sent_ms: u64, seen_ms: u64) {
        let d = ms32(seen_ms.saturating_sub(sent_ms));
        if self.delivery_all.len() < LAT_KEEP {
            self.delivery_all.push(d);
        }
        self.delivery_minute.push(d);
    }

    /// The minute's deliveries ([`Shared::delivered`]) ended: kept for `report.json` (`delivery_minutes`), and their
    /// words for its `summary.log` line (`delivery n 0` when the server sent no `sent_ms`).
    pub fn delivery_minute_done(&mut self, minute: u64) -> String {
        let mut d = std::mem::take(&mut self.delivery_minute);
        let (p50, p99, max) =
            (crate::util::quantile(&mut d, 0.5), crate::util::quantile(&mut d, 0.99), d.iter().max().copied());
        self.delivery_minutes.push(json!({ "minute": minute, "n": d.len(), "p50": p50, "p99": p99, "max": max }));
        format!("delivery n {} p50 {p50} ms p99 {p99} ms max {} ms", d.len(), max.unwrap_or(0))
    }

    /// A `now` of `car` (on the live stream, or read over REST as it opened); `smo_at` the newest time of a value read
    /// from the car that it brought (the values new against the Now the stream had: `crate::watch::fresh_smo`, never
    /// the Now's whole, whose newest time can be a log's before), `at_ms` its own top-level time (the stream's only).
    /// Each `now` shows the marks its own SMO time reaches, even one older than a `now` before it carried: a mark made
    /// after that one (its log due later, its values older) is shown by the next `now` that brings them.
    #[cfg(test)]
    pub fn shown(&mut self, car: &str, smo_at: u64, at_ms: Option<u64>) {
        self.shown_by(car, smo_at, at_ms, "stream");
    }

    /// [`Shared::shown`], by a `now` that came `by` (`stream`, `stream_opening`: one the stream sent as it opened, or
    /// `rest_sweep`: a REST read of the sweep): a stall it ends says so. Whether it ended one.
    pub fn shown_by(&mut self, car: &str, smo_at: u64, at_ms: Option<u64>, by: &'static str) -> bool {
        let now = now_ms();
        let Some(t) = self.cars.get_mut(car) else { return false };
        if let Some(a) = at_ms {
            t.sse_at_ms = t.sse_at_ms.max(a);
        }
        t.smo_at_ms = t.smo_at_ms.max(smo_at);
        for m in t.page_marks.iter_mut().filter(|m| m.target_ms <= smo_at && m.streamed_ms.is_none()) {
            m.streamed_ms = Some(now);
        }
        let mut ended_stall = None;
        let mut taken = None;
        while t.marks.front().is_some_and(|m| m.target_ms <= smo_at) {
            let Some(m) = t.marks.pop_front() else { break };
            let lat = ms32(now.saturating_sub(m.due_ms));
            t.shown += 1;
            keep(&mut t.lat, lat);
            if self.lat_all.len() < LAT_KEEP {
                self.lat_all.push(lat);
            }
            self.lat_minute.push(lat);
            if m.stall.is_some() {
                ended_stall = m.stall;
                taken = m.accepted_ms;
            }
        }
        if let Some(i) = ended_stall {
            // still behind: the newest waiting mark is as old as a stall's, so the stall goes on with it
            let threshold = STALL_MS.load(std::sync::atomic::Ordering::Relaxed);
            match t.marks.front_mut() {
                Some(m) if now.saturating_sub(m.due_ms) > threshold => m.stall = Some(i),
                _ => {
                    t.open_stall = None;
                    if let Some(s) = self.stalls.get_mut(i) {
                        s.ended_ms = Some(now);
                        s.ended_by = Some(by);
                        // (the mark's time, else the car's log of the stall's own due time)
                        s.taken_ms = taken.or_else(|| {
                            t.logs.iter().rev().find(|l| l.0 == s.due_ms).and_then(|l| l.1).or(s.accepted_ms)
                        });
                        return true;
                    }
                }
            }
        }
        false
    }

    /// The log data stall `i` waits on now, its name and target: the car's oldest waiting mark, which the stall goes
    /// on with while it is late too ([`Shared::shown`]), not the mark it opened on (`None`: the stall has ended, or
    /// is a page stall).
    pub fn waits_on(&self, i: usize) -> Option<(String, u64)> {
        let st = self.stalls.get(i).filter(|s| s.kind == "data" && s.ended_ms.is_none())?;
        let t = self.cars.get(&st.car).filter(|t| t.open_stall == Some(i))?;
        // (the front carries the stall, or does from the next look once an older mark was dropped)
        t.marks.front().map(|m| (m.what.clone(), m.target_ms))
    }

    /// The stalls a restart excused whose log the stopped server had taken that ended only after their car's next log
    /// was due once the server was back: the log the restart left was shown by the next one, not by the server's start
    /// (a start hands the logs a stop left waiting back to their cars at once). The restart judged is the one that left
    /// the log: the first the server took it before listening again from, while the stall lasted. The next log is the
    /// car's first due after the stalled one and a threshold or more after the server listened again (its start had
    /// that long to show the left one); a page stall has the page's slack more. A stall whose log the server took only
    /// once it was back (one due while it was down, sent again until it listened), or never took, left nothing and is
    /// not judged: the restart's grace alone excuses it. One line each, for the run's failures; none for a stall
    /// excused by a host freeze alone, or with no log due after.
    pub fn excused_too_late(&self) -> Vec<String> {
        let rules = &self.rules;
        let mut out = Vec::new();
        for st in &self.stalls {
            let Some(end) = st.ended_ms else { continue };
            if st.excused(&self.restarts, rules).is_none() {
                continue;
            }
            let Some(t) = self.cars.get(&st.car) else { continue };
            let taken = t.logs.iter().rev().find(|l| l.0 == st.due_ms).and_then(|l| l.1).or(st.accepted_ms);
            let Some(taken) = taken else { continue };
            let Some(i) = self.restarts.iter().position(|r| taken < r.back_ms() && r.at_ms <= end) else { continue };
            let back = self.restarts[i].back_ms();
            let next = t.logs.iter().map(|l| l.0).filter(|&d| d > st.due_ms && d >= back + rules.threshold_ms).min();
            let Some(next) = next else { continue };
            let slack = if st.kind == "page" { PAGE_SLACK_MS } else { 0 };
            if end > next + slack {
                out.push(format!(
                    "stall {} ({} {}, {}): its log, taken at {}, was left by restart {} (back at {}), and the stall \
                     ended at {}, after the car's next log was due ({}): the server's start did not show the log the \
                     restart left",
                    st.n + 1,
                    st.car,
                    st.kind,
                    st.what,
                    utc(taken),
                    i + 1,
                    utc(back),
                    utc(end),
                    utc(next)
                ));
            }
        }
        out
    }

    /// The browser's page of `car` drew its live values at `drawn_ms`, its newest SMO time then `smo_at` (its whole
    /// Now's: the page says no more). Each draw shows the marks that time reaches, even one older than a draw before:
    /// by a time newer than any drawn before (new values), or once the log was taken by the server by the draw, or
    /// carried by the stream (a draw before either is of the Now before the log, whose newest time can be past it: a
    /// log due later whose values are older).
    pub fn page_drawn(&mut self, car: &str, smo_at: u64, drawn_ms: u64) {
        let Some(t) = self.cars.get_mut(car) else { return };
        t.page_draws += 1;
        let new = smo_at > t.page_at_ms;
        t.page_at_ms = t.page_at_ms.max(smo_at);
        let mut ended = None;
        while t.page_marks.front().is_some_and(|m| {
            m.target_ms <= smo_at && (new || m.accepted_ms.is_some_and(|a| a <= drawn_ms) || m.streamed_ms.is_some())
        }) {
            let Some(m) = t.page_marks.pop_front() else { break };
            let lat = ms32(drawn_ms.saturating_sub(m.due_ms));
            keep(&mut t.page_lat, lat);
            if self.page_lat_all.len() < LAT_KEEP {
                self.page_lat_all.push(lat);
            }
            if m.stall.is_some() {
                ended = m.stall;
            }
        }
        if let Some(i) = ended {
            let threshold = STALL_MS.load(std::sync::atomic::Ordering::Relaxed) + PAGE_SLACK_MS;
            match t.page_marks.front_mut() {
                Some(m) if drawn_ms.saturating_sub(m.due_ms) > threshold => m.stall = Some(i),
                _ => {
                    if let Some(s) = self.stalls.get_mut(i) {
                        s.ended_ms = Some(drawn_ms);
                        s.ended_by = Some("page_draw");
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

    /// The action waits its turn (an import behind the one running): it is listed as waiting, not as running.
    pub fn waiting(&mut self, id: u64) {
        if let Some(r) = self.running.get_mut(&id)
            && !r.detail.ends_with(WAITING)
        {
            r.detail.push_str(WAITING);
        }
    }

    /// The action got its turn: no longer waiting, and its time counts from now (not from when it was picked).
    pub fn began(&mut self, id: u64) {
        if let Some(r) = self.running.get_mut(&id) {
            if let Some(d) = r.detail.strip_suffix(WAITING) {
                r.detail = d.to_string();
            }
            r.started_ms = now_ms();
        }
    }

    /// An action ended: `ok`, `refused:<code>` (the server said no, as it may) or `stopped` (the run ended first), or
    /// anything else (a failure).
    pub fn end(&mut self, id: u64, outcome: &str) {
        let Some(r) = self.running.remove(&id) else { return };
        let took = now_ms().saturating_sub(r.started_ms);
        let s = self.actions.entry(r.name.clone()).or_default();
        if outcome == "ok" {
            s.ok += 1;
        } else if outcome.starts_with("refused") || outcome.starts_with("stopped") {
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

    /// A restart that was still under way when the run ended (its task was stopped before the server listened
    /// again, or a SIGTERM was still hanging): recorded as a failed restart of its own, so it is neither lost nor
    /// excusing anything, and its action ends. Returns whether there was one.
    pub fn abandon_restart(&mut self, now: u64) -> bool {
        let Some(o) = self.open_restart.take() else { return false };
        let took = now.saturating_sub(o.at_ms);
        self.down_since = None;
        self.note(format!(
            "restart {} ({}): still under way when the run ended, after {:.1} s",
            self.restarts.len() + 1,
            o.kind,
            took as f64 / 1000.0
        ));
        self.restarts.push(Restart {
            kind: o.kind,
            why: o.why,
            at_ms: o.at_ms,
            stop_ms: took,
            down_ms: took,
            needed_kill: false,
            failed: true,
        });
        self.end(o.id, "failed:still restarting when the run ended");
        true
    }

    /// The imports refused because another import held the server's one import slot ([`LEAKED_IMPORT`]), one line
    /// per kind: failures of the run (the chaos runs one import at a time, so that one was left behind).
    pub fn leaked_imports(&self) -> Vec<String> {
        self.actions
            .iter()
            .filter_map(|(name, a)| {
                let n: u64 = a.outcomes.iter().filter(|(k, _)| k.starts_with(LEAKED_IMPORT)).map(|(_, v)| v).sum();
                (n > 0).then(|| {
                    format!(
                        "{name}: refused {n} times as an import left behind held the server's one import slot (the \
                         notes name it)"
                    )
                })
            })
            .collect()
    }

    pub fn note(&mut self, s: String) {
        if self.notes.len() >= 200 {
            self.notes.pop_front();
        }
        self.notes.push_back(format!("{} {s}", crate::util::utc(now_ms())));
    }

    /// The full rebuild in words, for a stall.
    pub fn full_words(&self) -> String {
        let f = &self.full;
        let mut w = f.state.clone();
        if !f.phase.is_empty() {
            w.push(' ');
            w.push_str(&f.phase);
        }
        if !f.hold.is_empty() {
            w.push_str(&format!(" (held: {})", f.hold));
        }
        w
    }

    /// A REST sweep of `cars` reads begins now: its index.
    pub fn sweep_begin(&mut self, cars: usize) -> usize {
        self.sweeps.push(Sweep { started_ms: now_ms(), cars, ..Sweep::default() });
        self.sweeps.len() - 1
    }

    /// A read of sweep `i` came back after `ms` (`ok`: answered), and whether it ended a stall.
    pub fn sweep_read(&mut self, i: usize, ms: u64, ok: bool, ended_stall: bool) {
        let Some(w) = self.sweeps.get_mut(i) else { return };
        w.reads_ms.push(ms32(ms));
        w.errors += u64::from(!ok);
        w.stalls_ended += u64::from(ended_stall);
    }

    /// Sweep `i` has every read back.
    pub fn sweep_end(&mut self, i: usize) {
        if let Some(w) = self.sweeps.get_mut(i) {
            w.ended_ms = Some(now_ms());
        }
    }

    /// The live stream opened (again) now: its reopen's index ([`Reopen`]).
    pub fn reopen_begin(&mut self) -> usize {
        self.reopens.push(Reopen { opened_ms: now_ms(), ..Reopen::default() });
        self.reopens.len() - 1
    }

    /// A `now` event of reopen `i` before its `nows` event was decided on.
    pub fn reopen_now(&mut self, i: usize) {
        if let Some(r) = self.reopens.get_mut(i) {
            r.opening_nows += 1;
        }
    }

    /// Reopen `i` recovers `how` (`why`, for a sweep), its `nows` event come at `nows_ms`, reading `rest_cars` over
    /// REST in `sweep`.
    pub fn reopen_decided(
        &mut self,
        i: usize,
        how: &'static str,
        why: &'static str,
        nows_ms: Option<u64>,
        rest_cars: usize,
        sweep: Option<usize>,
    ) {
        if let Some(r) = self.reopens.get_mut(i) {
            (r.how, r.why, r.nows_ms, r.rest_cars, r.sweep) = (how, why, nows_ms, rest_cars, sweep);
        }
    }

    /// Reopen `i` has every car's Now (the `nows` event's, and the REST reads it needed back).
    pub fn reopen_end(&mut self, i: usize) {
        if let Some(r) = self.reopens.get_mut(i) {
            r.ended_ms = Some(now_ms());
        }
    }

    /// What a record of the server's health (a capture's `/system/health`, the settle's reads) is labelled with: the
    /// process it came from (its start, as this run spawned it, and its uptime by then; the server's own `uptime_ms`
    /// when `health` says it) and the restarts before it (one under way named too).
    pub fn server_label(&self, now: u64, health: &Value) -> Value {
        let started = (self.server_started_ms > 0).then_some(self.server_started_ms);
        json!({
            "process_started_ms": started, "process_started": started.map(utc),
            "uptime_ms": started.map(|s| now.saturating_sub(s)), "server_uptime_ms": health["uptime_ms"],
            "restarts_before": self.restarts.len(), "restarting": self.down_since.is_some(),
        })
    }

    /// [`Shared::server_label`] in words, for a line of the log.
    pub fn server_words(&self, now: u64) -> String {
        let up = if self.server_started_ms == 0 {
            "not started".to_string()
        } else {
            format!("up {} s", now.saturating_sub(self.server_started_ms) / 1000)
        };
        format!(
            "server {up}, {} restarts before{}",
            self.restarts.len(),
            if self.down_since.is_some() { ", restarting" } else { "" }
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    fn stall(due: u64, ended: Option<u64>) -> Stall {
        Stall {
            n: 0,
            car: "c1".into(),
            kind: "data",
            what: String::new(),
            target_ms: due,
            due_ms: due,
            accepted_ms: None,
            detected_ms: due + 5_000,
            ended_ms: ended,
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
        }
    }

    fn restart(at_ms: u64, down_ms: u64) -> Restart {
        Restart { kind: "kill", why: "chaos", at_ms, stop_ms: 10, down_ms, needed_kill: false, failed: false }
    }

    #[test]
    fn an_import_refused_as_one_left_behind_held_the_slot_is_a_failure_of_the_run() {
        let mut sh = Shared::default();
        for (name, outcome) in [
            ("import_teslamate", "ok"),
            ("import_teslafi", "refused:import_running(here, 30 min)"),
            ("import_can", &*format!("{LEAKED_IMPORT} (a made-up job left behind)")),
            ("import_can", "stopped"),
        ] {
            let id = sh.begin(name, String::new());
            sh.end(id, outcome);
        }
        // a failure in the tally, not a refusal
        assert_eq!((sh.actions["import_can"].failed, sh.actions["import_can"].refused), (1, 1));
        let leaks = sh.leaked_imports();
        assert_eq!(leaks.len(), 1, "{leaks:?}");
        assert!(leaks[0].starts_with("import_can: refused 1 times"), "{leaks:?}");
    }

    #[test]
    fn a_restart_excuses_only_a_stall_it_began_and_that_ended_within_its_grace() {
        // down from 100 s to 130 s, a grace of 90 s: back at 130 s, excused until 220 s; a threshold of 5 s
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        let r = [restart(100_000, 30_000)];
        assert_eq!(stall(110_000, Some(150_000)).excused(&r, &rules), Some(0));
        // due just before the restart, so not yet late when it began: the restart's
        assert_eq!(stall(96_000, Some(200_000)).excused(&r, &rules), Some(0));
        // already late when the restart began: not the restart's, though it ended in the grace
        assert_eq!(stall(94_000, Some(200_000)).excused(&r, &rules), None);
        // due an hour before the restart and cleared by it (the owner's case: a long hold a restart ends)
        let r2 = [restart(3_700_000, 30_000)];
        assert_eq!(stall(100_000, Some(3_750_000)).excused(&r2, &rules), None);
        // lasted past the grace (a full rebuild resumed on boot holds the car)
        assert_eq!(stall(110_000, Some(3_600_000)).excused(&r, &rules), None);
        // still open at the end
        assert_eq!(stall(110_000, None).excused(&r, &rules), None);
        // ended before the restart began
        assert_eq!(stall(50_000, Some(90_000)).excused(&r, &rules), None);
        // began after the grace
        assert_eq!(stall(230_000, Some(240_000)).excused(&r, &rules), None);
    }

    #[test]
    fn a_stall_begun_as_the_host_slowed_is_the_freeze_run_that_followed() {
        let rules = Rules::default();
        // the 64-car run: a stall due 12 s before the first freeze, freezes a few s apart ending 609 s later
        let f = vec![
            (12_000, 25_500),
            (30_000, 40_000),
            (41_000, 52_000),
            (52_000, 92_500),
            (100_000, 121_500),
            (121_500, 730_400),
        ];
        assert_eq!(freeze_span(&f, &rules, 0, 5_000, 750_000), Some(0));
        // as is a short one ending within the first freeze
        assert_eq!(freeze_span(&f, &rules, 0, 5_000, 20_000), Some(0));
        // one that began well before the host slowed is not
        assert_eq!(freeze_span(&[(100_000, 110_000)], &rules, 0, 5_000, 120_000), None);
        // nor one that outlasted the run's end past the grace
        assert_eq!(freeze_span(&f, &rules, 0, 5_000, 730_400 + rules.grace_ms + 1), None);
        // freezes far apart stay apart
        let g = vec![(0, 10_000), (200_000, 210_000)];
        assert_eq!(freeze_span(&g, &rules, 180_000, 5_000, 215_000), Some(1));
        assert_eq!(freeze_span(&g, &rules, 0, 5_000, 215_000), None);
    }

    #[test]
    fn a_host_freeze_excuses_the_stalls_it_made_as_a_restart_does() {
        // the watcher stood still from 100 s to 400 s; a grace of 90 s: excused until 490 s; a threshold of 5 s
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        let f = [(100_000, 400_000)];
        assert_eq!(stall(110_000, Some(420_000)).freeze_excused(&f, &rules), Some(0));
        assert!(!stall(110_000, Some(420_000)).counted(&[], &f, &rules));
        // already a stall when the freeze began, lasted past the grace, still open, or after it: counted
        assert_eq!(stall(50_000, Some(420_000)).freeze_excused(&f, &rules), None);
        assert_eq!(stall(110_000, Some(600_000)).freeze_excused(&f, &rules), None);
        assert_eq!(stall(110_000, None).freeze_excused(&f, &rules), None);
        assert!(stall(500_000, Some(510_000)).counted(&[], &f, &rules));
    }

    #[test]
    fn a_restart_too_long_or_that_needed_the_kill_excuses_nothing() {
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        // down 10 minutes (a slow boot): a stall in it counts
        let r = [restart(100_000, 600_000)];
        assert!(r[0].bad(rules.restart_max_ms));
        assert_eq!(stall(110_000, Some(650_000)).excused(&r, &rules), None);
        // a graceful stop that hung until the kill
        let mut k = restart(100_000, 30_000);
        k.needed_kill = true;
        assert_eq!(stall(110_000, Some(150_000)).excused(&[k.clone()], &rules), None);
        // a good restart beside a bad one it also overlapped excuses nothing either
        assert_eq!(stall(110_000, Some(150_000)).excused(&[restart(100_000, 30_000), k], &rules), None);
        // a gap: excused only when it could not have been a gap before the restart began
        let r = [restart(100_000, 30_000)];
        assert_eq!(excused_span(&r, &rules, 90_000, 125_000, 200_000), Some(0));
        let late = [restart(3_700_000, 30_000)];
        assert_eq!(excused_span(&late, &rules, 100_000, 125_000, 3_750_000), None);
    }

    #[test]
    fn a_connections_row_behind_after_a_restart_that_lost_its_last_contact_is_excused_within_the_grace() {
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        // the car's upload accepted at 100 s, the row's last contact a minute before it, read at 140 s
        let (ack, ok) = (100_000, Some(40_000));
        // no restart: behind
        assert!(overview_behind(ack, ok, 140_000, &[], &rules));
        // a row up to date, or an upload too new to judge: not behind
        assert!(!overview_behind(ack, Some(99_000), 140_000, &[], &rules));
        assert!(!overview_behind(ack, ok, 120_000, &[], &rules));
        // killed 2 s after the upload (before the contacts were saved), down 10 s: excused until 102 + 10 + 90 s
        let kill = [restart(102_000, 10_000)];
        assert!(!overview_behind(ack, ok, 140_000, &kill, &rules));
        assert!(!overview_behind(ack, ok, 202_000, &kill, &rules));
        // read after the grace (the next upload did not catch it up): behind
        assert!(overview_behind(ack, ok, 202_001, &kill, &rules));
        // a restart before the upload lost nothing of it: behind
        assert!(overview_behind(ack, ok, 140_000, &[restart(90_000, 5_000)], &rules));
        // a bad restart (too long, or a stop that needed the kill) excuses nothing
        assert!(overview_behind(ack, ok, 140_000, &[restart(102_000, 600_000)], &rules));
        let mut hung = restart(102_000, 10_000);
        hung.needed_kill = true;
        assert!(overview_behind(ack, ok, 140_000, &[hung], &rules));
        // a graceful restart saves the contacts as it stops, so it loses none: a row behind after it is behind
        let mut clean = restart(102_000, 10_000);
        clean.kind = "graceful";
        assert!(overview_behind(ack, ok, 140_000, &[clean], &rules));
    }

    #[test]
    fn an_action_waiting_its_turn_is_listed_as_waiting_and_timed_from_when_it_began() {
        let mut sh = Shared::default();
        let id = sh.begin("import_can", "c1".into());
        sh.running.get_mut(&id).unwrap().started_ms = 1_000;
        sh.waiting(id);
        sh.waiting(id);
        assert!(sh.running_names()[0].contains("c1 (waiting its turn) ("), "{:?}", sh.running_names());
        assert_eq!(sh.running_names()[0].matches("waiting").count(), 1);
        sh.began(id);
        let r = &sh.running[&id];
        assert_eq!(r.detail, "c1");
        assert!(r.started_ms > 1_000);
        assert!(!sh.running_names()[0].contains("waiting"));
        // its duration is the time it ran, not the time it waited
        sh.end(id, "ok");
        assert!(sh.actions["import_can"].max_ms < 60_000, "{}", sh.actions["import_can"].max_ms);
    }

    #[test]
    fn a_stall_waits_on_the_next_late_log_once_its_first_is_shown() {
        let mut sh = Shared::default();
        sh.cars.insert("c7".into(), CarTrack::default());
        // two logs long late, and one not due yet
        sh.mark("c7", 1_000, 0, "a".into());
        sh.mark("c7", 2_000, 0, "b".into());
        sh.mark("c7", 3_000, now_ms() + 600_000, "c".into());
        sh.stalls.push(Stall { car: "c7".into(), ..stall(0, None) });
        let t = sh.cars.get_mut("c7").unwrap();
        t.open_stall = Some(0);
        t.marks[0].stall = Some(0);
        assert_eq!(sh.waits_on(0), Some(("a".into(), 1_000)));
        // the first shown: the stall goes on with the second, and waits on it (not on the target it opened on)
        sh.shown("c7", 1_500, None);
        assert!(sh.stalls[0].ended_ms.is_none());
        assert_eq!(sh.waits_on(0), Some(("b".into(), 2_000)));
        // the second shown, the next not late: the stall has ended
        sh.shown("c7", 2_500, None);
        assert!(sh.stalls[0].ended_ms.is_some());
        assert_eq!(sh.waits_on(0), None);
        // a page stall is the page's marks', never waited on here
        sh.stalls.push(Stall { car: "c7".into(), kind: "page", ..stall(0, None) });
        assert_eq!(sh.waits_on(1), None);
    }

    #[test]
    fn a_restart_still_under_way_at_the_end_is_recorded_as_failed() {
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        let mut sh = Shared::default();
        assert!(!sh.abandon_restart(1_000));
        let at = now_ms().saturating_sub(130_000);
        sh.down_since = Some(at);
        let id = sh.begin("restart_graceful", "chaos".into());
        sh.open_restart = Some(OpenRestart { kind: "graceful", why: "chaos", at_ms: at, id });
        assert!(sh.abandon_restart(at + 125_000));
        assert!(sh.down_since.is_none() && sh.open_restart.is_none() && sh.running.is_empty());
        assert_eq!(sh.restarts.len(), 1);
        let r = &sh.restarts[0];
        assert!(r.failed && r.bad(rules.restart_max_ms) && r.down_ms == 125_000);
        assert_eq!(sh.actions["restart_graceful"].failed, 1);
        // it excuses nothing, and is not recorded twice
        assert_eq!(stall(at + 10_000, Some(at + 20_000)).excused(&sh.restarts, &rules), None);
        assert!(!sh.abandon_restart(at + 130_000));
        assert_eq!(sh.restarts.len(), 1);
    }

    #[test]
    fn a_bad_restart_excuses_no_stall_that_began_after_the_server_was_back() {
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        // a SIGTERM that hung 120 s and was killed: down from 100 s to 220 s, back at 220 s
        let mut k = restart(100_000, 120_000);
        k.needed_kill = true;
        // a stall due 20 s after the server listens again, ending 60 s later: no restart is overlapped, yet it counts
        assert_eq!(stall(240_000, Some(300_000)).excused(&[k.clone()], &rules), None);
        // a boot that took 10 minutes, a stall due 20 s after it is back
        let slow = restart(100_000, 600_000);
        assert_eq!(stall(720_000, Some(780_000)).excused(&[slow], &rules), None);
        // the same stall after a good restart is excused
        assert_eq!(stall(150_000, Some(210_000)).excused(&[restart(100_000, 30_000)], &rules), Some(0));
        // a later good restart still excuses what it began, beside the bad one
        let both = [k, restart(400_000, 10_000)];
        assert_eq!(stall(405_000, Some(450_000)).excused(&both, &rules), Some(1));
    }

    #[test]
    fn a_stall_a_restart_excuses_fails_the_run_when_it_ended_only_after_the_cars_next_log_was_due() {
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        let mut sh = Shared { rules, ..Shared::default() };
        // down from 100 s to 130 s; the car's logs due every minute from 70 s, the one due at 96 s taken at 97 s, before
        // the restart: the next due after it and 5 s or more after the server was back is the one at 190 s
        sh.restarts.push(restart(100_000, 30_000));
        let logs =
            vec![(70_000, Some(70_300)), (96_000, Some(97_000)), (130_000, None), (190_000, None), (250_000, None)];
        sh.cars.insert("c1".into(), CarTrack { id: "c1".into(), logs, ..Default::default() });
        let ended = |at| Stall { car: "c1".into(), what: "log-b".into(), ..stall(96_000, Some(at)) };
        // shown 8 s after the server was back: the start showed it
        sh.stalls.push(ended(138_000));
        assert!(sh.excused_too_late().is_empty());
        // shown only once the next log came: excused, but the run fails, naming it
        sh.stalls.push(Stall { n: 1, ..ended(191_500) });
        let late = sh.excused_too_late();
        assert_eq!(late.len(), 1, "{late:?}");
        assert!(late[0].starts_with("stall 2 (c1 data, log-b): its log, taken at "), "{late:?}");
        assert!(late[0].contains("was left by restart 1"), "{late:?}");
        // a page stall has the page's slack more
        sh.stalls[1].kind = "page";
        assert!(sh.excused_too_late().is_empty());
        sh.stalls[1].ended_ms = Some(190_000 + PAGE_SLACK_MS + 1);
        assert_eq!(sh.excused_too_late().len(), 1);
        // a stall the restart does not excuse is counted already, and one with no log due after is not judged
        sh.stalls[1] = Stall { n: 1, ..stall(10_000, Some(600_000)) };
        assert!(sh.excused_too_late().is_empty());
        sh.cars.get_mut("c1").unwrap().logs.truncate(2);
        sh.stalls[1] = Stall { n: 1, ..ended(200_000) };
        assert!(sh.excused_too_late().is_empty());
    }

    #[test]
    fn a_stall_whose_log_the_server_took_only_once_it_was_back_is_left_to_the_restarts_grace() {
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        let mut sh = Shared { rules, ..Shared::default() };
        // down from 100 s to 130 s; logs due at 80 s, 140 s and 200 s, the one at 140 s taken at 140.3 s, after the
        // server was back, and shown at 150 s while the start still went through the cars: within the grace, not
        // a log the restart left, though the car's first log due 5 s after the server was back is that one itself
        sh.restarts.push(restart(100_000, 30_000));
        let logs = vec![(80_000, Some(80_300)), (140_000, Some(140_300)), (200_000, None)];
        sh.cars.insert("c1".into(), CarTrack { id: "c1".into(), logs, ..Default::default() });
        sh.stalls.push(stall(140_000, Some(150_000)));
        assert_eq!(sh.stalls[0].excused(&sh.restarts, &rules), Some(0));
        assert!(sh.excused_too_late().is_empty());
        // due while the server was down, sent again every second and taken 4 s after it was back, shown 2 s later,
        // after the car's next log was due (5.5 s after it was back): it never waited in a lane the stop left
        sh.cars.get_mut("c1").unwrap().logs = vec![(110_000, Some(134_000)), (135_500, Some(135_800))];
        sh.stalls[0] = stall(110_000, Some(136_000));
        assert_eq!(sh.stalls[0].excused(&sh.restarts, &rules), Some(0));
        assert!(sh.excused_too_late().is_empty());
        // never taken (no answer before the run ended): nothing left either
        sh.cars.get_mut("c1").unwrap().logs = vec![(110_000, None), (135_500, None)];
        assert!(sh.excused_too_late().is_empty());
        // a log the restart left shown before the car's next log was due passes, and the next log's own stall (taken
        // once the server was back) is not judged
        sh.cars.get_mut("c1").unwrap().logs = vec![(96_000, Some(96_400)), (150_000, Some(150_200)), (210_000, None)];
        sh.stalls[0] = stall(96_000, Some(140_000));
        sh.stalls.push(Stall { n: 1, ..stall(150_000, Some(160_000)) });
        assert!(sh.excused_too_late().is_empty());
    }

    #[test]
    fn a_stall_over_two_restarts_is_judged_by_the_one_that_left_its_log() {
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        let mut sh = Shared { rules, ..Shared::default() };
        // down from 100 s to 110 s, then from 150 s to 160 s; the log due at 145 s taken at 146 s, left by the second
        sh.restarts.push(restart(100_000, 10_000));
        sh.restarts.push(restart(150_000, 10_000));
        let logs = vec![(85_000, Some(85_200)), (145_000, Some(146_000)), (205_000, None)];
        sh.cars.insert("c1".into(), CarTrack { id: "c1".into(), logs, ..Default::default() });
        // the first restart is the one that excuses it (the first that does), yet the start's hand-off after the
        // second showed it 5 s after that one was back: before the car's next log, at 205 s
        sh.stalls.push(stall(145_000, Some(165_000)));
        assert_eq!(sh.stalls[0].excused(&sh.restarts, &rules), Some(0));
        assert!(sh.excused_too_late().is_empty());
        // shown only by the next log: named as the second restart's
        sh.stalls[0].ended_ms = Some(206_000);
        let late = sh.excused_too_late();
        assert_eq!(late.len(), 1, "{late:?}");
        assert!(late[0].contains("was left by restart 2"), "{late:?}");
    }

    #[test]
    fn upload_latency_over_a_restart_counts_from_when_the_server_was_back() {
        // down from 100 s to 130 s, then from 400 s to 410 s
        let r = [restart(100_000, 30_000), restart(400_000, 10_000)];
        let uploads = [
            // outside both: due to accepted
            (10_000, 10_400),
            // due while down, retried every second, taken 1.2 s after the server was back
            (110_000, 131_200),
            // in flight as the server went down
            (99_500, 130_300),
            // due after the first was back
            (200_000, 200_250),
            // due in the second
            (405_000, 412_000),
        ];
        let split = upload_split(&uploads, &r);
        assert_eq!(split.outside, vec![400, 250]);
        assert_eq!(split.after_back, vec![vec![1_200, 300], vec![2_000]]);
        // no restart: everything outside
        assert_eq!(upload_split(&uploads, &[]).outside.len(), uploads.len());
    }

    #[test]
    fn a_now_with_an_older_smo_time_than_one_before_still_shows_the_marks_it_reaches() {
        let mut sh = Shared::default();
        sh.cars.insert("c1".into(), CarTrack { id: "c1".into(), page: true, ..Default::default() });
        sh.shown("c1", 40_000, None);
        // a log due after that `now`, its values older than it, long late: a stall waits on it
        sh.mark("c1", 38_000, now_ms() - 61_000, "log-a".into());
        sh.stalls.push(Stall { car: "c1".into(), ..stall(0, None) });
        let t = sh.cars.get_mut("c1").unwrap();
        t.open_stall = Some(0);
        t.marks[0].stall = Some(0);
        // the next `now` reaches it, though its SMO time is older than the one before
        sh.shown("c1", 39_151, None);
        let t = &sh.cars["c1"];
        assert!(t.marks.is_empty() && t.shown == 1);
        assert!(t.page_marks[0].streamed_ms.is_some());
        assert!(sh.stalls[0].ended_ms.is_some() && t.open_stall.is_none());
        // the report keeps the newest SMO time seen
        assert_eq!(t.smo_at_ms, 40_000);
    }

    #[test]
    fn a_draw_with_an_older_smo_time_than_one_before_draws_a_log_it_reaches_once_the_log_is_in() {
        let mut sh = Shared::default();
        sh.cars.insert("c1".into(), CarTrack { id: "c1".into(), page: true, ..Default::default() });
        sh.page_drawn("c1", 40_000, 1_000);
        let due = now_ms() - 61_000;
        sh.mark("c1", 38_000, due, "log-a".into());
        // a draw of the Now before the log (its newest time past the log's): not the log
        sh.page_drawn("c1", 40_000, 2_000);
        assert_eq!(sh.cars["c1"].page_marks.len(), 1);
        // the server took it; a draw after that reaches it, though older than the newest drawn
        sh.accepted("c1", "log-a", due);
        sh.page_drawn("c1", 39_151, now_ms());
        let t = &sh.cars["c1"];
        assert!(t.page_marks.is_empty() && t.page_lat.len() == 1 && t.page_at_ms == 40_000);
        // a newer time than any drawn before reaches a log at once
        sh.mark("c1", 41_000, now_ms(), "log-b".into());
        sh.page_drawn("c1", 41_000, now_ms());
        assert!(sh.cars["c1"].page_marks.is_empty());
    }

    #[test]
    fn a_mark_counts_from_its_due_time_and_is_shown_by_smo_values_only() {
        let s = shared();
        with(&s, |sh| {
            sh.cars.insert("c1".into(), CarTrack { id: "c1".into(), ..Default::default() });
            let due = now_ms() - 10_000;
            sh.mark("c1", due - 2_000, due, "log-a".into());
            sh.accepted("c1", "log-a", due);
            // the upload took ten seconds: that is upload latency, and the stall clock ran all the while
            assert!(sh.upload_lat_all[0] >= 9_000);
            // an API input's newer time does not show it
            sh.shown("c1", due - 30_000, Some(due + 1_000));
            assert_eq!(sh.cars["c1"].marks.len(), 1);
            sh.shown("c1", due - 2_000, None);
            assert!(sh.cars["c1"].marks.is_empty());
            assert!(sh.lat_all[0] >= 9_000, "{:?}", sh.lat_all);
        });
    }

    #[test]
    fn a_stall_in_a_restarts_window_is_labelled_by_what_ended_it() {
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        // down from 100 s to 101 s
        let r = [restart(100_000, 1_000)];
        let ended = |by: &'static str, taken: Option<u64>| Stall {
            ended_by: Some(by),
            taken_ms: taken,
            ..stall(96_000, Some(130_000))
        };
        // the REST sweep as the stream opened again read the Now
        assert_eq!(ended("rest_sweep", Some(97_000)).restart_end(&r, &rules), Some((0, "rest_sweep")));
        // the log taken before the server listened again, its Now on the stream: the start handed it back (a lane
        // re-queue)
        assert_eq!(ended("stream", Some(97_000)).restart_end(&r, &rules), Some((0, "lane_requeue")));
        // taken once the server was back (sent again): the stream
        assert_eq!(ended("stream", Some(102_000)).restart_end(&r, &rules), Some((0, "stream")));
        // the stream opened again sent it among its opening Nows: its own label, never a lane re-queue
        assert_eq!(ended("stream_opening", Some(97_000)).restart_end(&r, &rules), Some((0, "stream_opening")));
        let opening_before = Stall { ended_by: Some("stream_opening"), ..stall(96_000, Some(100_500)) };
        assert_eq!(opening_before.restart_end(&r, &rules), Some((0, "stream_before_down")));
        assert_eq!(ended("stream", None).restart_end(&r, &rules), Some((0, "stream")));
        assert_eq!(ended("page_draw", Some(97_000)).restart_end(&r, &rules), Some((0, "page_draw")));
        // ended on the old process's stream before the server listened again: not a lane re-queue
        let before = Stall { ended_by: Some("stream"), taken_ms: Some(97_000), ..stall(96_000, Some(100_500)) };
        assert_eq!(before.restart_end(&r, &rules), Some((0, "stream_before_down")));
        // outside every restart's window, or still open: no label
        assert_eq!(Stall { ended_by: Some("stream"), ..stall(300_000, Some(310_000)) }.restart_end(&r, &rules), None);
        // due in the window but ended long after it (after the car's next log): not the window's
        let late = Stall { ended_by: Some("stream"), taken_ms: Some(97_000), ..stall(96_000, Some(800_000)) };
        assert_eq!(late.restart_end(&r, &rules), None);
        // ended right at the window's end (back at 101 s, grace 90 s): still in it
        let edge = Stall { ended_by: Some("stream"), taken_ms: Some(150_000), ..stall(96_000, Some(191_000)) };
        assert_eq!(edge.restart_end(&r, &rules), Some((0, "stream")));
        assert_eq!(stall(96_000, None).restart_end(&r, &rules), None);
        // counted by label for the summary, every label there
        let stalls = [
            ended("rest_sweep", None),
            ended("stream", Some(97_000)),
            ended("stream", Some(97_500)),
            ended("stream_opening", Some(97_000)),
        ];
        let got = restart_ends(&stalls, &r, &rules);
        assert_eq!(got.get("lane_requeue"), Some(&2));
        assert_eq!(got.get("stream_opening"), Some(&1));
        assert_eq!(got.get("rest_sweep"), Some(&1));
        assert_eq!(got.get("stream"), Some(&0));
        assert_eq!(got.get("stream_before_down"), Some(&0));
        assert_eq!(got.len(), RESTART_ENDS.len());
        // in the stall's own record
        let j = ended("stream", Some(97_000)).json(&r, &[], &rules);
        assert_eq!((j["ended_by"].clone(), j["restart_window"].clone()), (json!("stream"), json!(1)));
        assert_eq!(j["ended_in_restart_window_by"], "lane_requeue");
    }

    #[test]
    fn a_stall_says_whether_the_stream_or_the_rest_sweep_ended_it() {
        let mut sh = Shared::default();
        sh.cars.insert("c1".into(), CarTrack { id: "c1".into(), ..Default::default() });
        let due = now_ms() - 60_000;
        sh.mark("c1", 1_000, due, "log-a".into());
        sh.accepted("c1", "log-a", due);
        sh.stalls.push(Stall { car: "c1".into(), ..stall(due, None) });
        let t = sh.cars.get_mut("c1").unwrap();
        t.open_stall = Some(0);
        t.marks[0].stall = Some(0);
        assert!(sh.shown_by("c1", 1_000, None, "rest_sweep"));
        let st = &sh.stalls[0];
        assert_eq!(st.ended_by, Some("rest_sweep"));
        assert!(st.taken_ms.is_some_and(|t| t >= due), "{:?}", st.taken_ms);
        // a `now` that ends nothing says so
        assert!(!sh.shown_by("c1", 2_000, None, "stream"));
    }

    #[test]
    fn a_rest_sweep_keeps_its_start_end_and_each_reads_time() {
        let mut sh = Shared::default();
        sh.restarts.push(restart(1_000, 500));
        let i = sh.sweep_begin(3);
        sh.sweep_read(i, 900, true, true);
        sh.sweep_read(i, 1_100, true, false);
        sh.sweep_read(i, 30_000, false, false);
        let j = sh.sweeps[i].json(&sh.restarts);
        assert_eq!((j["cut_off"].clone(), j["reads"].clone(), j["errors"].clone()), (json!(true), json!(3), json!(1)));
        assert_eq!(j["stalls_ended"], 1);
        assert_eq!(j["read_ms"], json!({ "mean": 10_666, "p50": 1_100, "p99": 30_000, "max": 30_000 }));
        // it followed the restart the server was back from as it began
        assert_eq!(j["after_restart"], 1);
        sh.sweep_end(i);
        let j = sh.sweeps[i].json(&sh.restarts);
        assert_eq!(j["cut_off"], false);
        assert!(j["took_ms"].as_u64().is_some());
        // (an unknown sweep is ignored)
        sh.sweep_read(9, 1, true, false);
        sh.sweep_end(9);
    }

    #[test]
    fn a_health_record_names_the_server_process_and_the_restarts_before_it() {
        let mut sh = Shared::default();
        assert_eq!(sh.server_label(5_000, &json!({}))["process_started_ms"], Value::Null);
        assert_eq!(sh.server_words(5_000), "server not started, 0 restarts before");
        sh.server_started_ms = 1_000;
        sh.restarts.push(restart(500, 200));
        let j = sh.server_label(61_000, &json!({ "uptime_ms": 59_500 }));
        assert_eq!(j["uptime_ms"], 60_000);
        assert_eq!(j["server_uptime_ms"], 59_500);
        assert_eq!(j["restarts_before"], 1);
        assert_eq!(j["restarting"], false);
        assert_eq!(j["process_started"], "1970-01-01T00:00:01Z");
        sh.down_since = Some(60_000);
        assert_eq!(sh.server_words(61_000), "server up 60 s, 1 restarts before, restarting");
    }

    /// The stream's delivery (the server's `sent_ms` to the `now`'s arrival) is kept apart from the marks' latency,
    /// per minute: a minute's words and figures, then the next minute's from nothing.
    #[test]
    fn the_streams_delivery_is_reported_per_minute_apart_from_the_latency() {
        let s = shared();
        with(&s, |sh| {
            for d in [10, 20, 30, 4_000] {
                sh.delivered(1_000_000, 1_000_000 + d);
            }
            // (a server clock a moment ahead of this one's: no delivery under nothing)
            sh.delivered(2_000_000, 1_999_990);
            assert!(sh.lat_all.is_empty() && sh.lat_minute.is_empty());
            let line = sh.delivery_minute_done(1);
            assert_eq!(line, "delivery n 5 p50 20 ms p99 4000 ms max 4000 ms");
            assert_eq!(sh.delivery_minute_done(2), "delivery n 0 p50 0 ms p99 0 ms max 0 ms");
            assert_eq!(sh.delivery_minutes[0], json!({ "minute": 1, "n": 5, "p50": 20, "p99": 4000, "max": 4000 }));
            assert_eq!(sh.delivery_minutes[1]["n"], 0);
            assert_eq!(sh.delivery_all.len(), 5);
        });
    }
}
