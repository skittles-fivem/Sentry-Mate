//! What an account that does not see every car is shown of the full rebuild: **a run of their cars alone**.
//!
//! A full rebuild is one run across cars (one worker, one car at a time, each ask joining the run under way), so
//! anything the run says as a whole (when it began and why, its phase, its counts, its id, when it ends) is also
//! about the other cars in it. Hiding fields one by one leaves the shape of the gaps as a clue. Instead each car of a
//! run keeps its own part ([`CarPart`]: when and why it was taken in, how it ended and its own counts then), and an
//! account that does not see every car is shown a record made of its cars' parts alone ([`seen_by`]), exactly the
//! record a run of those cars alone, with the same steps at the same times, would have:
//!
//! - its cars are theirs, in the run's order; it began when the first of them was taken in, for that ask's reason,
//!   and its causes are their cars' asks;
//! - while another car is under way, or keeps its turn put off or paused, their next car waits for its turn
//!   (`queued`, its counts those of their cars done so far), as a run of theirs waits for the server's one worker:
//!   that their car waits its turn is all they read of the cars before it; once their last car is done, their run is
//!   done (when that car was), whatever the run goes on with;
//! - a car of theirs taken in after the last of theirs ended starts another run of theirs ([`segments`]): what came
//!   before it is a past run, in their history, as it would be;
//! - a run that ends before their car's turn ended theirs cancelled, when it ended (a failure is only theirs when it
//!   was their car's); a run asked to stop ended theirs then, whatever the car under way does until the run ends
//!   ([`FullRecord::cancel_at`]);
//! - asks taken while a run is being cancelled ([`FullRecord::queued`]) are a run of their own, queued, when none of
//!   theirs is under way;
//! - a run kept by the server before cars had parts (their parts made up with the run's start and causes, any car's:
//!   [`CarPart::mended`]) is shown only to an account that sees every car of it.
//!
//! The past runs ([`entries_seen`]) are made of the same parts, so a run of theirs reads the same while it runs,
//! once it is done, and in the history.

use crate::full::{CarPart, FullRecord, FullStatus, PartEnd, Phase};
use crate::history::Run;
use crate::versions::Cause;
use model::CarId;

/// The parts `sees` lets through (indices into `parts`), split into runs of those cars alone: a part taken in after
/// the one of theirs before it ended starts another. The parts made up for a run kept before cars had them
/// ([`CarPart::mended`]: the run's start and causes, any car's) only when every car of the run is theirs.
fn segments(parts: &[CarPart], sees: &dyn Fn(CarId) -> bool) -> Vec<Vec<usize>> {
    let legacy_hidden = parts.iter().any(|p| p.mended) && !parts.iter().all(|p| sees(p.car));
    let mut out: Vec<Vec<usize>> = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if !sees(p.car) || (legacy_hidden && p.mended) {
            continue;
        }
        let prev = out.last().and_then(|s| s.last()).map(|j| &parts[*j]);
        match out.last_mut() {
            Some(seg) if !prev.and_then(|q| q.end).is_some_and(|e| p.taken_ms > e.at_ms) => seg.push(i),
            _ => out.push(vec![i]),
        }
    }
    out
}

/// How a run of these parts ended, and when (`None`: one is still to do): the first that did not end done (a
/// failure, or the cancel of the cars from it on), else done when the last was.
fn ending(parts: &[&CarPart]) -> Option<(usize, PartEnd)> {
    let ends: Vec<PartEnd> = parts.iter().map(|p| p.end).collect::<Option<_>>()?;
    match ends.iter().position(|e| e.status != FullStatus::Done) {
        Some(k) => Some((k, ends[k])),
        None => {
            let last = ends.iter().max_by_key(|e| e.at_ms).copied()?;
            Some((ends.len(), last))
        }
    }
}

/// The counts of the cars of a run done so far: what the record of a run of them alone holds once the last of them
/// moved on (its totals are those of the cars before it, done, and the last's total, as the record adds them up).
#[derive(Default)]
struct Sums {
    logs: u64,
    failed: u64,
    bytes: u64,
    days: u64,
    logs_total: u64,
    bytes_total: u64,
    days_total: u64,
    last_progress_ms: Option<u64>,
}

fn sums(parts: &[&CarPart]) -> Sums {
    let mut s = Sums::default();
    let mut last: Option<PartEnd> = None;
    for e in parts.iter().filter_map(|p| p.end) {
        s.logs += e.logs_done;
        s.failed += e.logs_failed;
        s.bytes += e.bytes_done;
        s.days += e.days_done;
        last = Some(e);
    }
    if let Some(e) = last {
        s.logs_total = s.logs - e.logs_done + e.logs_total;
        s.bytes_total = s.bytes - e.bytes_done + e.bytes_total;
        s.days_total = s.days - e.days_done + e.days_total;
        s.last_progress_ms = Some(e.last_progress_ms);
    }
    s
}

/// The causes of these parts, each once.
fn causes_of(parts: &[&CarPart]) -> Vec<Cause> {
    let mut out = Vec::new();
    for p in parts {
        for c in &p.causes {
            Cause::add(&mut out, c.clone());
        }
    }
    out
}

/// The record of a run of the parts `seg` of `r` alone (see the module's words).
fn project(r: &FullRecord, seg: &[usize]) -> FullRecord {
    let parts: Vec<&CarPart> = seg.iter().map(|i| &r.parts[*i]).collect();
    let mut v = r.clone();
    v.queued = Vec::new();
    v.queued_by = None;
    v.queued_all = false;
    v.all = false;
    v.cars = parts.iter().map(|p| p.car).collect();
    v.parts = parts.iter().map(|p| (*p).clone()).collect();
    v.by = None;
    v.causes = causes_of(&parts);
    if let Some(first) = parts.iter().min_by_key(|p| p.taken_ms) {
        v.started_ms = first.taken_ms;
        v.reason = first.reason;
    }
    // (their cars' errors from this run of theirs alone: one of an earlier run of theirs in the same run, before
    // their car was taken in again, is that run's, in their history)
    let span_end = parts.iter().map(|p| p.end.map(|e| e.at_ms)).collect::<Option<Vec<_>>>();
    let span_end = span_end.and_then(|ends| ends.into_iter().max()).unwrap_or(u64::MAX);
    let since = v.started_ms;
    v.errors.retain(|e| e.car.is_some_and(|c| v.cars.contains(&c)) && e.at_ms >= since && e.at_ms <= span_end);
    // where it stands: their car under way (the run's own), the first of theirs still to do, or how it ended
    let (k, current, status, finished) = match ending(&parts) {
        None => {
            let k = parts.iter().position(|p| p.end.is_none()).unwrap_or(parts.len());
            (k, seg.get(k) == Some(&r.index) && r.running(), FullStatus::Running, None)
        }
        // (their car the run ended on: a car cancelled before its turn, when the run was asked to stop, is not the
        // run's even once the run reaches it, [`FullRecord::cancel_at`])
        Some((k, e)) => {
            let on = seg.get(k) == Some(&r.index) && r.finished_ms == Some(e.at_ms);
            (k, on && e.status != FullStatus::Done, e.status, Some(e.at_ms))
        }
    };
    let before = sums(&parts[..k.min(parts.len())]);
    v.index = k;
    v.status = status;
    v.finished_ms = finished;
    v.car_base_logs = before.logs;
    v.car_base_bytes = before.bytes;
    v.car_base_failed = before.failed;
    v.car_base_days = before.days;
    // (while the car is queued, its last progress is that of the car of theirs before it, or the run's start)
    let queued_since = before.last_progress_ms.unwrap_or(v.started_ms);
    if current {
        let own = |x: u64, base: u64| x.saturating_sub(base);
        v.logs_done = before.logs + own(r.logs_done, r.car_base_logs);
        v.logs_total = before.logs + own(r.logs_total, r.car_base_logs);
        v.logs_failed = before.failed + own(r.logs_failed, r.car_base_failed);
        v.bytes_done = before.bytes + own(r.bytes_done, r.car_base_bytes);
        v.bytes_total = before.bytes + own(r.bytes_total, r.car_base_bytes);
        v.days_done = before.days + own(r.days_done, r.car_base_days);
        v.days_total = before.days + own(r.days_total, r.car_base_days);
        v.base_logs = before.logs + own(r.base_logs, r.car_base_logs);
        v.base_bytes = before.bytes + own(r.base_bytes, r.car_base_bytes);
        v.base_days = before.days + own(r.base_days, r.car_base_days);
        if r.phase == Phase::Queued {
            v.last_progress_ms = queued_since;
        }
        if status != FullStatus::Failed {
            v.error = None;
            v.switch_unfinished = false;
        }
    } else {
        // their next car waits for its turn (or never had it): what a run of theirs holds once the car before moved on
        v.phase = Phase::Queued;
        v.logs_done = before.logs;
        v.logs_total = before.logs_total;
        v.logs_failed = before.failed;
        v.bytes_done = before.bytes;
        v.bytes_total = before.bytes_total;
        v.days_done = before.days;
        v.days_total = before.days_total;
        v.base_logs = before.logs;
        v.base_bytes = before.bytes;
        v.base_days = before.days;
        v.bytes_copied = 0;
        v.last_progress_ms = queued_since;
        v.car_started_ms = queued_since;
        v.phase_started_ms = queued_since;
        v.switch_step = None;
        v.switch_records_done = false;
        v.switch_remake = false;
        v.switch_waiting_for = None;
        v.switch_bytes = 0;
        v.switch_attempts = 0;
        v.retry_at_ms = None;
        v.switch_unfinished = false;
        v.error = None;
    }
    if status != FullStatus::Running {
        v.hold = None;
    }
    v
}

/// A run of these asks alone, kept while another run is being cancelled: queued, as it starts.
fn queued_run(r: &FullRecord, parts: Vec<CarPart>) -> FullRecord {
    let refs: Vec<&CarPart> = parts.iter().collect();
    let first = refs.iter().min_by_key(|p| p.taken_ms).map(|p| (p.taken_ms, p.reason));
    // (held as it will start: each car by its own grace, kept on its part)
    let mut v = FullRecord::begin(0, Vec::new(), false, r.reason, None, None, r.version.clone(), r.started_ms);
    v.id = r.id;
    v.causes = causes_of(&refs);
    v.cars = parts.iter().map(|p| p.car).collect();
    if let Some((at, reason)) = first {
        v.started_ms = at;
        v.reason = reason;
        v.car_started_ms = at;
        v.phase_started_ms = at;
        v.last_progress_ms = at;
    }
    v.parts = parts;
    v
}

/// The full rebuild `r` as an account that sees only the cars `sees` lets through is shown it: a run of their cars
/// alone (see the module's words). `None`: it holds none of their cars (their last run is another's to say).
pub fn seen_by(r: &FullRecord, sees: &dyn Fn(CarId) -> bool) -> Option<FullRecord> {
    let segs = segments(&r.parts, sees);
    let still = |s: &Vec<usize>| s.iter().any(|i| r.parts[*i].end.is_none());
    if let Some(last) = segs.last().filter(|s| still(s)) {
        return Some(project(r, last));
    }
    // (kept while the run is being cancelled, or after it ended, while one of the asks kept waits for a re-dating)
    let queued: Vec<CarPart> = r.queued.iter().filter(|p| sees(p.car)).cloned().collect();
    if !queued.is_empty() {
        return Some(queued_run(r, queued));
    }
    segs.last().map(|s| project(r, s))
}

fn state_word(s: FullStatus) -> &'static str {
    match s {
        FullStatus::Failed => "failed",
        FullStatus::Cancelled => "cancelled",
        _ => "done",
    }
}

/// The past run of the parts `seg` of `parts` alone (all ended).
fn run_of(parts: &[CarPart], seg: &[usize]) -> Option<Run> {
    let mine: Vec<&CarPart> = seg.iter().map(|i| &parts[*i]).collect();
    let (_, end) = ending(&mine)?;
    let started = mine.iter().map(|p| p.taken_ms).min()?;
    Some(Run {
        kind: "full".into(),
        cars: mine.iter().map(|p| p.car).collect(),
        all: false,
        causes: causes_of(&mine),
        state: state_word(end.status).into(),
        started_ms: started,
        finished_ms: end.at_ms,
        logs: mine.iter().filter_map(|p| p.end).map(|e| e.logs_done).sum(),
        parts: mine.iter().map(|p| (*p).clone()).collect(),
    })
}

/// The runs of theirs that ended in the full rebuild under way `r`, as the history will have them once it ends.
pub fn ended_runs(r: &FullRecord, sees: &dyn Fn(CarId) -> bool) -> Vec<Run> {
    segments(&r.parts, sees).iter().filter_map(|s| run_of(&r.parts, s)).rev().collect()
}

/// The rebuilds' history (`kept`, newest first) as an account that sees only the cars `sees` lets through is shown
/// it, newest first and filtered before any is left out: each past run of theirs ([`entries_seen`]), and the runs of
/// theirs that ended in the full rebuild under way (`current`), as they will be once it ended.
pub fn history_seen(current: Option<&FullRecord>, kept: &[Run], sees: &dyn Fn(CarId) -> bool) -> Vec<Run> {
    let mut out = Vec::new();
    if let Some(r) = current
        && r.running()
        // (its end is noted in the history just before its record says it ended)
        && !kept.iter().any(|x| x.kind == "full" && x.started_ms == r.started_ms && x.cars == r.cars)
    {
        out.extend(ended_runs(r, sees));
    }
    for x in kept {
        out.extend(entries_seen(x, sees));
    }
    out.sort_by_key(|x| std::cmp::Reverse(x.finished_ms));
    out
}

/// A past rebuild as an account that sees only the cars `sees` lets through is shown it, newest first: a full
/// rebuild as each run of their cars alone it held (none when it held none of their cars); another kind (of one car)
/// only when it is of their car. A full rebuild kept before cars had parts shows only when every car of it is theirs.
pub fn entries_seen(x: &Run, sees: &dyn Fn(CarId) -> bool) -> Vec<Run> {
    if x.kind == "full" && !x.parts.is_empty() {
        return segments(&x.parts, sees).iter().filter_map(|s| run_of(&x.parts, s)).rev().collect();
    }
    if !x.cars.is_empty() && x.cars.iter().all(|c| sees(*c)) && !x.all {
        return vec![x.clone()];
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::full::Reason;

    /// A run kept by the server before cars had parts (each car's start and causes made up as the whole run's, any
    /// car's): an account that does not see every car of it is shown nothing of it (not another car's start, causes
    /// or reason as theirs), while it runs, once it ended and in the history; one that sees them all sees it as it is.
    #[test]
    fn a_run_kept_before_cars_had_parts_shows_only_to_whoever_sees_all_its_cars() {
        let gps = Cause::new("gps_layout", "The car's GPS layout changed: its positions are read again");
        let mut r = FullRecord::begin(
            7,
            vec![(2, vec![gps.clone()]), (1, vec![Cause::owner(Some("alice"))])],
            false,
            Reason::Owner,
            Some("alice".into()),
            None,
            "v".into(),
            1_000,
        );
        r.parts.clear();
        r.mend_parts();
        let only_1 = |c: CarId| c == 1;
        assert_eq!(seen_by(&r, &only_1), None, "another car's start and causes shown as theirs");
        let all = seen_by(&r, &|_| true).expect("the run");
        assert!(all.causes.contains(&gps));
        r.end_at(FullStatus::Cancelled, 9_000);
        assert_eq!(seen_by(&r, &only_1), None);
        let kept = Run {
            kind: "full".into(),
            cars: r.cars.clone(),
            all: false,
            causes: r.causes.clone(),
            state: "cancelled".into(),
            started_ms: r.started_ms,
            finished_ms: 9_000,
            logs: 0,
            parts: r.parts.clone(),
        };
        assert!(entries_seen(&kept, &only_1).is_empty());
        assert_eq!(entries_seen(&kept, &|_| true).len(), 1);
    }
}
