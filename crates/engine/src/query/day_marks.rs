//! What a day's record ([`crate::records::DayRec`]) says about a car's data, small: where its decoded logs have data,
//! and where the records say data is missing or frames were lost, each with why. Data health, the gaps, the drives'
//! gap marks and the statistics read this of every day of their period, and a day's whole record is big (a car in
//! sentry mode makes about 1,250 entries a day, each with several strings): opened, unpacked and read into a
//! `DayRec` for a few spans. Each day's marks are kept in memory ([`Engine::keep_grouped`], bounded there) with a stamp
//! of the record's file ([`records::day_stamp`]), so a day is read again only once its record was written.

use super::QResult;
use super::timeline::{Why, hole_why};
use crate::Engine;
use crate::records::{self, Outcome};
use model::CarId;
use std::sync::Arc;

/// The name the days' marks are kept under in memory.
const NAME: &str = "day-marks";

/// The reason of a log that lost frames.
pub(crate) const DROPPED: &str = "dropped_frames";

/// One day's marks.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct DayMarks {
    /// The span of each decoded log.
    data: Vec<(u64, u64)>,
    /// What the records say is missing or lost, each with the span of the log that says it, by that log's start (and
    /// name).
    whys: Vec<((u64, u64), Why)>,
}

/// Whether a log of this span counts for `[a, b)`.
fn meets((x, y): (u64, u64), a: u64, b: u64) -> bool {
    y >= a && x < b
}

impl DayMarks {
    fn of(rec: &records::DayRec) -> DayMarks {
        let mut m = DayMarks::default();
        for en in rec.logs.values() {
            let span = en.span();
            match &en.outcome {
                Outcome::Hole { from_ms, to_ms, reason } => {
                    let (reason, cause) = hole_why(reason);
                    m.whys.push((span, Why { from_ms: *from_ms, to_ms: *to_ms, reason, cause }));
                }
                Outcome::Decoded { facts, .. } => {
                    m.data.push(span);
                    for n in &facts.not_recorded {
                        let from_ms = n.paused_ms.map_or(n.at_ms.saturating_sub(1), |p| n.at_ms.saturating_sub(p));
                        let (reason, cause) = ("not_recorded", "not_recorded");
                        m.whys.push((span, Why { from_ms, to_ms: n.at_ms, reason, cause }));
                    }
                    if facts.dropped > 0 {
                        let (from_ms, to_ms) = span;
                        m.whys.push((span, Why { from_ms, to_ms, reason: DROPPED, cause: "unknown" }));
                    }
                }
            }
        }
        // (the logs are in the order of their names: those of one start stay in it)
        m.whys.sort_by_key(|(span, _)| span.0);
        m
    }

    /// The decoded logs that count for `[a, b)`.
    pub(crate) fn data(&self, a: u64, b: u64) -> impl Iterator<Item = (u64, u64)> {
        self.data.iter().copied().filter(move |&s| meets(s, a, b))
    }

    /// What the logs that count for `[a, b)` say is missing or lost, by the logs' starts.
    pub(crate) fn whys(&self, a: u64, b: u64) -> impl Iterator<Item = &Why> {
        self.whys.iter().filter(move |(s, _)| meets(*s, a, b)).map(|(_, w)| w)
    }

    fn bytes(&self) -> usize {
        std::mem::size_of_val(self.data.as_slice()) + std::mem::size_of_val(self.whys.as_slice()) + 128
    }
}

/// The marks of the car's record day `d`.
fn day(e: &Engine, car: CarId, d: u32) -> QResult<Arc<DayMarks>> {
    // (the stamp before the record: one written meanwhile has another)
    let stamp = records::day_stamp(e.db(), car, d)?;
    if let Some(st) = stamp
        && let Some(m) = e.grouped::<DayMarks>(car, NAME, u64::from(d), st)
    {
        return Ok(m);
    }
    let rec = records::day_read(e.db(), car, d, stamp.is_some())?;
    let m = Arc::new(DayMarks::of(&rec));
    if let Some(st) = stamp {
        e.keep_grouped(car, NAME, u64::from(d), st, m.clone(), m.bytes());
    }
    Ok(m)
}

/// The marks of the car's record days that can hold logs meeting `[a, b)`, oldest first (a log's data spills a day
/// either side of its start's day).
pub(crate) fn over(e: &Engine, car: CarId, meta: &records::CarMeta, a: u64, b: u64) -> QResult<Vec<Arc<DayMarks>>> {
    let (lo, hi) = (records::day_of(a).saturating_sub(1), records::day_of(b.saturating_sub(1).max(a)));
    meta.days.range(lo..=hi).map(|&d| day(e, car, d)).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::dayparts::tests::{a_car, engine};
    use super::*;
    use crate::records::{CarMeta, DayRec, LogEntry};
    use timeline::{Closed, LogFacts, NotRecorded};

    const T: u64 = 20_454 * records::DAY_MS;

    fn entry(outcome: Outcome) -> LogEntry {
        LogEntry {
            key: "0dd1000000a4".into(),
            outcome,
            profile: "tesla-3y".into(),
            rules: 1,
            usable: true,
            status: "verified".into(),
            reason: None,
            done_ms: 1,
            internal_gps: None,
        }
    }

    fn decoded(from: u64, to: u64, dropped: u32, paused: Vec<NotRecorded>) -> LogEntry {
        let mut facts = LogFacts::new(from, to, Closed::Rotate);
        (facts.dropped, facts.not_recorded) = (dropped, paused);
        entry(Outcome::Decoded { facts, samples_from_ms: None, samples_to_ms: None, samples: 0 })
    }

    fn a_day() -> DayRec {
        let mut rec = DayRec::default();
        let hole = |reason: &str| Outcome::Hole { from_ms: T, to_ms: T + 60_000, reason: reason.into() };
        rec.logs.insert("a".into(), decoded(T + 300_000, T + 360_000, 2, Vec::new()));
        rec.logs.insert("b".into(), entry(hole("unreadable: cut short")));
        rec.logs.insert("c".into(), entry(hole("other_vin")));
        let paused = vec![
            NotRecorded { at_ms: T + 120_000, paused_ms: Some(30_000) },
            NotRecorded { at_ms: T + 130_000, paused_ms: None },
        ];
        rec.logs.insert("d".into(), decoded(T + 120_000, T + 180_000, 0, paused));
        rec
    }

    #[test]
    fn a_days_marks_are_what_its_record_says_by_the_logs_starts() {
        let m = DayMarks::of(&a_day());
        assert_eq!(m.data(0, u64::MAX).collect::<Vec<_>>(), [(T + 300_000, T + 360_000), (T + 120_000, T + 180_000)]);
        let whys: Vec<_> = m.whys(0, u64::MAX).map(|w| (w.from_ms - T, w.to_ms - T, w.reason, w.cause)).collect();
        let want = [
            (0, 60_000, "unreadable", "unknown"),
            (0, 60_000, "other_vin", "unknown"),
            (90_000, 120_000, "not_recorded", "not_recorded"),
            (129_999, 130_000, "not_recorded", "not_recorded"),
            (300_000, 360_000, "dropped_frames", "unknown"),
        ];
        assert_eq!(whys, want);
        // a log counts by its own span, touching the stretch's start and not its end
        assert_eq!(m.whys(T + 180_000, T + 300_000).count(), 2);
        assert_eq!(m.data(T + 180_001, T + 300_000).count(), 0);
        assert_eq!(m.whys(T + 200_000, T + 300_001).count(), 1);
    }

    /// A day's marks are kept and its record not read again, until the record is written (or held in memory by a
    /// rebuild), however soon after.
    #[test]
    fn a_days_marks_are_read_again_once_its_record_is_written() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        let d = records::day_of(T);
        let meta = CarMeta { days: [d].into(), ..CarMeta::default() };
        let marks = || over(&e, car, &meta, 0, u64::MAX).unwrap();
        let mut rec = a_day();
        records::put_day(e.db(), car, d, &rec).unwrap();
        // (a record's file stands for it once it has rested a moment)
        super::super::dayparts::tests::until(|| records::day_stamp(e.db(), car, d).unwrap().is_some());
        let first = marks();
        assert_eq!(*first[0], DayMarks::of(&rec));
        let reads = e.db().kv().reads();
        assert!(Arc::ptr_eq(&first[0], &marks()[0]), "kept");
        assert_eq!(e.db().kv().reads(), reads, "and nothing read for it");
        for i in 0..20u64 {
            rec.logs.insert(format!("e{i}"), decoded(T + i, T + i + 1, 1, Vec::new()));
            records::put_day(e.db(), car, d, &rec).unwrap();
            assert_eq!(*marks()[0], DayMarks::of(&rec), "{i}");
        }
        // a record held in memory is what counts while it is held
        let hold = records::Hold::of(e.db(), Some(car));
        let mut held = rec.clone();
        held.logs.retain(|name, _| name == "a");
        records::put_day(e.db(), car, d, &held).unwrap();
        assert_eq!(*marks()[0], DayMarks::of(&held));
        drop(hold);
        assert_eq!(*marks()[0], DayMarks::of(&rec), "a hold let go unwritten leaves the record as it was");
    }
}
