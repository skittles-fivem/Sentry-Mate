//! TeslaFi's live data read as UTC while its zone was not set right, found in the data itself and dated again, once,
//! by itself.
//!
//! TeslaFi writes local time without a zone. While an account's zone was not known (no zone of its own, and the
//! server's default not followed) its polls were read as UTC and stored hours early, up to the moment the zone was
//! set right; what came after is right. [`Engine::api_rezone`] dates such data again, but an admin has to ask for it
//! and give the moment. [`Engine::teslafi_live_shift`], run at each start until the car is settled, finds the moment
//! from the data and asks for it.
//!
//! **The evidence** is the odometer, which only ever goes up. The car's right-dated data (SMO, the Tesla API, a
//! TeslaMate, live or imported, a TeslaFi import read in the account's zone) says between which readings the car was
//! at any time. Each TeslaFi sample is held against it twice ([`sign`]): at the time it is stored at, and at that time
//! read again in the account's zone. One that cannot be right as stored and fits once dated again was read as UTC; the
//! other way round it was read right; a parked car that fits both ways says nothing. That the distance is the zone's
//! and no other is told by the samples of a drive: they fit neither half an hour before nor after it.
//!
//! **The moment.** [`Engine::api_rezone`] moves all the input stored before a moment, with no lower bound, so all of it
//! must be shown to be early ([`judge`]). A zone set right leaves a hole in the stored times at least as long as the
//! zone's offset: the last poll read as UTC is dated that much early, the first one read right is not. The data is cut
//! at its holes of that length; between two of them it was all read the same way. It is dated again only when from its
//! very first part up to a hole no part speaks for the times as stored, enough samples in all speak against them, none
//! of the data is further than [`COVER_MS`] from a sample that does, and what follows the hole is shown to be right.
//! What no sample tells after the last early one, up to the first hole, is of the same part and moves with it; what is
//! after that hole stays. Anything else (too few samples, no right-dated data beside them, parts that contradict each
//! other, a zone ahead of UTC) changes nothing.
//!
//! **Once.** A car is noted settled (`car/<id>/teslafi-live-shift`) when its data was dated again, when it is right
//! from its start, or when a re-dating of it is on record (an admin's, or one a crash cut off, carried on first). One
//! with thin evidence is looked at again at the next start (an import may bring the data to compare with), one a
//! rebuild holds, or makes again in place (its logged samples may be away), is tried again later. The
//! re-dating itself is [`crate::rezone`]'s job: crash-safe, never moved twice.
//! A car with no live TeslaFi data has nothing written.

use crate::records::{self, NS};
use crate::rezone::{Rezoned, cut_of, redate, same_zone};
use crate::{Engine, Error, Result, now_ms};
use chrono_tz::Tz;
use model::{CarId, Input, Sample, Stream};
use serde::{Deserialize, Serialize};

const DAY_MS: u64 = records::DAY_MS;
const MIN_MS: u64 = 60_000;
/// How far TeslaFi's time of a poll may be from the time of the other data (each reads the car at its own moment).
const SLACK_MS: u64 = 2 * MIN_MS;
/// How far (km) two odometers of the car may read apart at one moment.
const TOL_KM: f64 = 1.0;
/// Right-dated readings before and after a moment this near to each other tell where the car was, moving or not.
const NEAR_MS: u64 = 10 * MIN_MS;
/// A sample of a drive fits its right time only: this much before and after it does not.
const DECOY_MS: u64 = 30 * MIN_MS;
/// The least offset of a zone looked for.
const ZONE_LEAST_MS: u64 = 30 * MIN_MS;
/// How much shorter than the zone's offset the hole a zone set right leaves may be: the last poll is handed on once
/// more in the new zone, and a look counts for its second.
const HOLE_SLACK_MS: u64 = MIN_MS;
/// The samples that must be shown to be early, those of them that tell the offset, and the samples after the hole that
/// must be shown to be right.
const EARLY_LEAST: u64 = 20;
const PINNED_LEAST: u64 = 5;
const RIGHT_LEAST: u64 = 10;
/// No data moved is further than this from a sample shown to be early.
const COVER_MS: u64 = 3 * DAY_MS;
/// How many days before and after a day of TeslaFi's the right-dated data is read.
const LOOK_DAYS: u32 = 7;
/// The most days of TeslaFi's data looked at.
const DAYS_MOST: usize = 90;
/// Right-dated readings kept: one where the odometer moved this far, this long after the one before.
const STEP_KM: f64 = 0.1;
const STEP_MS: u64 = 10_000;

fn done_key(car: CarId) -> String {
    format!("car/{car}/teslafi-live-shift")
}

/// A car settled: how (`moved`, `right` or `on_record`) and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Settled {
    how: String,
    at_ms: u64,
}

/// What a look at a car's live TeslaFi data came to ([`Engine::teslafi_live_shift`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveShift {
    /// Settled before, or a re-dating of it is on record.
    Settled,
    /// It is right from its start: settled now.
    Right,
    /// Read as UTC up to a moment: dated again now.
    Moved(Rezoned),
    /// Left as it is, with why; looked at again at the next start.
    Unsettled(&'static str),
    /// A rebuild holds the car: to be tried again later.
    Waits,
}

/// What a TeslaFi sample says of the time it is stored at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sign {
    /// Nothing: it fits both ways, or there is too little beside it.
    Silent,
    /// Read as UTC: it cannot be right as stored, and is once dated again. `pinned`: nor half an hour off that.
    Early { pinned: bool },
    /// It is right as stored, and cannot be once dated again.
    Right,
    /// Neither way.
    Odd,
}

/// Something TeslaFi's input stored: a sample (`from` is `to`), or a stretch of a state (which says nothing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ev {
    from: u64,
    to: u64,
    sign: Sign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Not told yet by the data so far.
    More,
    Thin(&'static str),
    Right,
    /// All of it up to `reach` (inclusive) was read as UTC; the next is stored at `next` (none in between).
    Early {
        reach: u64,
        next: u64,
    },
}

/// The right-dated odometer readings, in order of time.
#[derive(Debug, Default)]
struct Refs {
    pts: Vec<(u64, f64)>,
    /// The newest reading not kept (the odometer stood): kept once it moves on, so a stand's end is known.
    held: Option<(u64, f64)>,
}

impl Refs {
    fn push(&mut self, t: u64, km: f64) {
        match self.pts.last() {
            Some(&(lt, lkm)) if (km - lkm).abs() < STEP_KM || t < lt + STEP_MS => self.held = Some((t, km)),
            _ => {
                self.settle();
                self.pts.push((t, km));
            }
        }
    }

    /// Keeps the reading held.
    fn settle(&mut self) {
        if let Some(h) = self.held.take()
            && self.pts.last().is_none_or(|l| l.0 < h.0)
        {
            self.pts.push(h);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    /// The car's odometer cannot have read that then.
    Against,
    /// It did, as far as the readings around tell.
    Tight,
    /// Not told.
    Loose,
}

/// Whether the car's odometer can have read `km` at `t`.
fn fit(refs: &[(u64, f64)], t: u64, km: f64) -> Fit {
    let before = refs.partition_point(|r| r.0 + SLACK_MS <= t).checked_sub(1).and_then(|i| refs.get(i));
    let after = refs.get(refs.partition_point(|r| r.0 < t + SLACK_MS));
    // (readings that go back tell nothing)
    if let (Some(b), Some(a)) = (before, after)
        && a.1 < b.1 - TOL_KM
    {
        return Fit::Loose;
    }
    if before.is_some_and(|b| km < b.1 - TOL_KM) || after.is_some_and(|a| km > a.1 + TOL_KM) {
        return Fit::Against;
    }
    match (before, after) {
        (Some(b), Some(a)) if a.0 - b.0 <= NEAR_MS || a.1 - b.1 <= TOL_KM => Fit::Tight,
        _ => Fit::Loose,
    }
}

/// What a sample stored at `t` reading `km` says, against the right-dated readings.
fn sign(refs: &[(u64, f64)], t: u64, km: f64, zone: Tz) -> Sign {
    let there = redate(t, Tz::UTC, zone, None);
    if there < t + ZONE_LEAST_MS {
        return Sign::Silent;
    }
    match (fit(refs, t, km), fit(refs, there, km)) {
        (Fit::Against, Fit::Tight) => {
            let off = |t: u64| fit(refs, t, km) == Fit::Against;
            Sign::Early { pinned: off(there - DECOY_MS) && off(there + DECOY_MS) }
        }
        (Fit::Tight, Fit::Against) => Sign::Right,
        (Fit::Against, Fit::Against) => Sign::Odd,
        _ => Sign::Silent,
    }
}

/// A part of the data with no hole of the zone's offset in it: all of it read the same way, or turned from right to
/// early inside it (which leaves no hole, but signs of both).
#[derive(Debug, Clone, Default)]
struct Part {
    from: u64,
    reach: u64,
    early: u64,
    pinned: u64,
    right: u64,
    odd: u64,
    /// The samples saying `Right` with none saying otherwise between them: now, and the most.
    row: u64,
    longest: u64,
}

impl Part {
    fn quiet(&self) -> bool {
        self.early == 0 && self.right == 0 && self.odd == 0
    }

    /// Shown to be early: a stray sample is let be (a poll that repeats an old odometer), a stretch read right never.
    fn is_early(&self) -> bool {
        self.early > 3 * (self.right + self.odd) && self.longest < 3
    }

    fn is_right(&self) -> bool {
        self.right > 3 * (self.early + self.odd)
    }
}

/// `ev` (in order of `from`) cut at its holes at least as long as the zone's offset.
fn parts_of(ev: &[Ev], zone: Tz) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    for e in ev {
        let apart = parts.last().is_none_or(|p| {
            e.from + HOLE_SLACK_MS >= p.reach + ZONE_LEAST_MS
                && e.from + HOLE_SLACK_MS >= redate(p.reach, Tz::UTC, zone, None)
        });
        if apart {
            parts.push(Part { from: e.from, reach: e.to, ..Part::default() });
        }
        let Some(p) = parts.last_mut() else { continue };
        p.reach = p.reach.max(e.to);
        match e.sign {
            Sign::Silent => {}
            Sign::Early { pinned } => {
                p.early += 1;
                p.pinned += u64::from(pinned);
                p.row = 0;
            }
            Sign::Right => {
                p.right += 1;
                p.row += 1;
                p.longest = p.longest.max(p.row);
            }
            Sign::Odd => {
                p.odd += 1;
                p.row = 0;
            }
        }
    }
    parts
}

/// Whether some of `ev` is further than [`COVER_MS`] from every sample of it shown to be early.
fn uncovered(ev: &[Ev]) -> bool {
    let mut bare: Vec<(u64, u64)> = Vec::new();
    let mut from = 0;
    for e in ev.iter().filter(|e| matches!(e.sign, Sign::Early { .. })) {
        let to = e.from.saturating_sub(COVER_MS);
        if to > from {
            bare.push((from, to));
        }
        from = e.from + COVER_MS;
    }
    bare.push((from, u64::MAX));
    ev.iter().any(|e| bare.iter().any(|b| e.from < b.1 && e.to > b.0))
}

/// What the data (all TeslaFi's input stored from its start, in order of `from`) says; see the module docs.
fn judge(ev: &[Ev], zone: Tz) -> Verdict {
    let parts = parts_of(ev, zone);
    let (Some(first), Some(last)) = (parts.first(), parts.last()) else { return Verdict::More };
    // the last part shown to be early, and the samples after it shown to be right
    let (mut at, mut right) = (None, 0);
    for (i, p) in parts.iter().enumerate() {
        if p.quiet() {
            continue;
        }
        if p.is_early() && right == 0 {
            at = Some(i);
        } else if p.is_right() {
            right += p.right;
            if right >= RIGHT_LEAST {
                break;
            }
        } else if i + 1 == parts.len() {
            // (the rest of the part may tell)
            return Verdict::More;
        } else {
            return Verdict::Thin("its samples contradict each other");
        }
    }
    if right < RIGHT_LEAST {
        if at.is_none() && right == 0 && last.reach.saturating_sub(first.from) > COVER_MS {
            return Verdict::Thin("nothing tells how its first days were read");
        }
        return Verdict::More;
    }
    let Some(at) = at else {
        // (what comes before the first sample that tells may have been read otherwise: an import may show it later)
        return if first.quiet() { Verdict::Thin("nothing tells how its first data was read") } else { Verdict::Right };
    };
    let (Some(end), Some(next)) = (parts.get(at), parts.get(at + 1)) else { return Verdict::More };
    let (mut early, mut pinned, mut other) = (0, 0, 0);
    for p in parts.iter().take(at + 1) {
        early += p.early;
        pinned += p.pinned;
        other += p.right + p.odd;
    }
    if early < EARLY_LEAST || pinned < PINNED_LEAST {
        return Verdict::Thin("too few samples show it was read as UTC");
    }
    if other * 20 > early {
        return Verdict::Thin("its samples contradict each other");
    }
    let moved = ev.partition_point(|e| e.from <= end.reach);
    if uncovered(ev.get(..moved).unwrap_or(ev)) {
        return Verdict::Thin("some of its first days are too far from a sample that shows it was read as UTC");
    }
    Verdict::Early { reach: end.reach, next: next.from }
}

/// The odometer of a sample, when it can be one.
fn odometer(s: &Sample) -> Option<f64> {
    s.odometer_km.filter(|k| k.is_finite() && *k > 0.0)
}

impl Engine {
    /// Looks at the live TeslaFi data of `car`, whose account's times are read in `zone` now, and dates what was read
    /// as UTC before that zone was set again (see the module docs). Does nothing once the car is settled.
    pub fn teslafi_live_shift(&self, car: CarId, zone: &str) -> Result<LiveShift> {
        const INPUT: Input = Input::TeslafiApi;
        let db = &self.inner.db;
        if records::get::<Settled>(db, NS, &done_key(car))?.is_some() {
            return Ok(LiveShift::Settled);
        }
        if db.car(car)?.is_none() || records::meta(db, car)?.api_days_of(INPUT).is_none_or(|d| d.is_empty()) {
            return Ok(LiveShift::Unsettled("it has no live TeslaFi data"));
        }
        let Some(_writer) = self.writer() else { return Err(Error::Other(crate::STOPPED_HERE.into())) };
        // (one in place has the car's logged samples away, which its TeslaFi times are held against)
        if self.rebuild_holds(car)? || self.remade_in_place(car)? {
            return Ok(LiveShift::Waits);
        }
        let settle = |how: &str| records::put(db, NS, &done_key(car), &Settled { how: how.into(), at_ms: now_ms() });
        // one cut off (this pass's, or an admin's) is done first, as it was asked
        let carried = self.rezone_carry_on(INPUT, car)?;
        if carried.is_some() || self.rezone_on_record(INPUT, car)? {
            settle("on_record")?;
            return Ok(LiveShift::Settled);
        }
        if !crate::tz::is_zone(zone) {
            return Ok(LiveShift::Unsettled("the zone of its account is not known"));
        }
        let tz = crate::tz::zone(zone);
        if same_zone(tz, Tz::UTC) {
            return Ok(LiveShift::Unsettled("its account is read in UTC"));
        }
        let (reach, next) = match self.live_shift_verdict(car, tz)? {
            Verdict::Early { reach, next } => (reach, next),
            Verdict::Right => {
                settle("right")?;
                return Ok(LiveShift::Right);
            }
            Verdict::Thin(why) => return Ok(LiveShift::Unsettled(why)),
            Verdict::More => return Ok(LiveShift::Unsettled("too little to compare it with")),
        };
        // the moment whose cut is just after the last data read as UTC
        let before_ms = redate(reach + 1000, Tz::UTC, tz, None);
        let cut = cut_of(before_ms, Tz::UTC, tz);
        if cut <= reach || cut > next {
            return Ok(LiveShift::Unsettled("the clocks change where its zone was set right"));
        }
        tracing::info!(car, zone, before_ms, "live TeslaFi data was read as UTC up to a moment: dating it again");
        match self.api_rezone(INPUT, car, "UTC", zone, before_ms) {
            Ok(r) => {
                settle("moved")?;
                Ok(if r.already { LiveShift::Settled } else { LiveShift::Moved(r) })
            }
            // (one that began meanwhile)
            Err(_) if self.rebuild_holds(car)? => Ok(LiveShift::Waits),
            Err(e) => Err(e),
        }
    }

    /// Holds the car's TeslaFi samples against its right-dated data, a day at a time from the first, until they tell.
    fn live_shift_verdict(&self, car: CarId, zone: Tz) -> Result<Verdict> {
        let db = &self.inner.db;
        let meta = records::meta(db, car)?;
        let Some(days) = meta.api_days_of(Input::TeslafiApi) else { return Ok(Verdict::More) };
        let Some(&first) = days.first() else { return Ok(Verdict::More) };
        // the right-dated streams; a TeslaFi import only when each stretch of it was read in the account's zone
        // (one still read as UTC is no witness)
        let mut streams = vec![Stream::Smo, Stream::TeslaApi, Stream::TeslamateLocal, Stream::Teslamate];
        let state = crate::importer::import_state(db, car)?;
        let pieces = state.as_ref().and_then(|s| s.teslafi.as_ref()).map(|t| t.pieces.as_slice()).unwrap_or_default();
        let in_zone = |z: &str| z.parse::<Tz>().is_ok_and(|z| same_zone(z, zone));
        if !pieces.is_empty() && pieces.iter().all(|p| p.zone.as_deref().is_some_and(in_zone)) {
            streams.push(Stream::Teslafi);
        }
        let mut refs = Refs::default();
        let mut read_to = first.saturating_sub(LOOK_DAYS);
        let mut ev: Vec<Ev> = Vec::new();
        for &d in days.iter().take(DAYS_MOST) {
            // (a long time with no TeslaFi data: what the car did in it is not read)
            read_to = read_to.max(d.saturating_sub(LOOK_DAYS));
            while read_to <= d.saturating_add(LOOK_DAYS) {
                self.stop_point()?;
                let (a, z) = (u64::from(read_to) * DAY_MS, (u64::from(read_to) + 1) * DAY_MS);
                let mut day: Vec<(u64, f64)> = Vec::new();
                for &s in &streams {
                    // (a day that does not read tells nothing)
                    let pts = db.read_points_past_damage::<Sample>(car, s, a, z)?;
                    day.extend(pts.iter().filter_map(|p| Some((p.t_ms, odometer(p)?))));
                }
                day.sort_by_key(|p| p.0);
                for (t, km) in day {
                    refs.push(t, km);
                }
                refs.settle();
                read_to += 1;
            }
            self.stop_point()?;
            let (a, z) = (u64::from(d) * DAY_MS, (u64::from(d) + 1) * DAY_MS);
            let mut day: Vec<Ev> = db
                .read_points::<Sample>(car, Stream::TeslafiApi, a, z)?
                .iter()
                .map(|s| Ev {
                    from: s.t_ms,
                    to: s.t_ms,
                    sign: odometer(s).map_or(Sign::Silent, |km| sign(&refs.pts, s.t_ms, km, zone)),
                })
                .collect();
            let spans = records::api_day(db, car, Input::TeslafiApi, d)?;
            day.extend(spans.iter().map(|s| Ev { from: s.start_ms, to: s.end_ms, sign: Sign::Silent }));
            day.sort_by_key(|e| e.from);
            ev.append(&mut day);
            match judge(&ev, zone) {
                Verdict::More => {}
                told => return Ok(told),
            }
        }
        Ok(Verdict::More)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 3_600_000;
    /// 2025-02-10T00:00:00Z: Chicago is 6 h behind.
    const T0: u64 = 1_739_145_600_000;

    fn chicago() -> Tz {
        crate::tz::zone("America/Chicago")
    }

    fn at(from: u64, n: u64, sign: Sign) -> Vec<Ev> {
        (0..n).map(|i| Ev { from: from + i * MIN_MS, to: from + i * MIN_MS, sign }).collect()
    }

    fn early(from: u64, n: u64) -> Vec<Ev> {
        at(from, n, Sign::Early { pinned: true })
    }

    #[test]
    fn the_odometer_tells_a_sample_read_as_utc_from_one_read_right() {
        // parked at 500 km, driving 12:00 to 12:20 (30 km), parked until it drives on in the evening
        let mut refs = vec![(T0, 500.0), (T0 + 11 * H, 500.0)];
        refs.extend((0..=20u64).map(|i| (T0 + 12 * H + i * MIN_MS, 500.0 + i as f64 * 1.5)));
        refs.extend([(T0 + 20 * H, 530.0), (T0 + 21 * H, 560.0), (T0 + 23 * H, 560.0)]);
        let z = chicago();
        let half = T0 + 12 * H + 10 * MIN_MS;
        assert_eq!(sign(&refs, half - 6 * H, 515.0, z), Sign::Early { pinned: true });
        // parked after the drive: early too, though half an hour more would fit as well
        assert_eq!(sign(&refs, T0 + 7 * H, 530.0, z), Sign::Early { pinned: false });
        assert_eq!(sign(&refs, half, 515.0, z), Sign::Right, "read right: 6 h on the car was elsewhere");
        assert_eq!(sign(&refs, T0 + 2 * H, 500.0, z), Sign::Silent, "parked both times");
        // an hour off is no 6 h: the drive's samples fit neither way
        assert_eq!(sign(&refs, half - H, 515.0, z), Sign::Odd);
        // no other data beside it
        assert_eq!(sign(&[], half - 6 * H, 515.0, z), Sign::Silent);
        // a zone ahead of UTC is not looked for
        assert_eq!(sign(&refs, half - 6 * H, 515.0, crate::tz::zone("Europe/Berlin")), Sign::Silent);
    }

    #[test]
    fn all_before_the_hole_is_early_and_all_after_it_right() {
        let mut ev = at(T0, 60, Sign::Silent);
        ev.extend(early(T0 + 2 * H, 30));
        let reach = ev.last().unwrap().from;
        assert_eq!(judge(&ev, chicago()), Verdict::More, "nothing shows it was set right yet");
        // the last poll handed on once more in the right zone, then right ones
        ev.extend(at(reach + 6 * H, 30, Sign::Silent));
        assert_eq!(judge(&ev, chicago()), Verdict::More);
        ev.extend(at(reach + 7 * H, 12, Sign::Right));
        assert_eq!(judge(&ev, chicago()), Verdict::Early { reach, next: reach + 6 * H });
        // one stray sample among many says nothing
        ev[70].sign = Sign::Right;
        assert_eq!(judge(&ev, chicago()), Verdict::Early { reach, next: reach + 6 * H });
        // three in a row do
        for e in &mut ev[70..73] {
            e.sign = Sign::Right;
        }
        assert!(matches!(judge(&ev, chicago()), Verdict::Thin(_)));
    }

    #[test]
    fn right_data_first_is_never_moved() {
        let mut ev = at(T0, 30, Sign::Right);
        ev.extend(early(T0 + DAY_MS, 60));
        ev.extend(at(T0 + 2 * DAY_MS, 60, Sign::Right));
        assert_eq!(judge(&ev, chicago()), Verdict::Right);
        // a few right samples first are not enough to settle it, and enough to leave it
        ev.drain(..25);
        assert!(!matches!(judge(&ev, chicago()), Verdict::Early { .. }));
    }

    /// Data nothing tells of, then right data: not moved, and not settled (an import may still show the first of it).
    #[test]
    fn a_start_nothing_tells_of_is_not_called_right() {
        let right = at(T0 + 20 * H, 30, Sign::Right);
        let mut ev = at(T0, 30, Sign::Silent);
        ev.extend(right.iter().copied());
        assert!(matches!(judge(&ev, chicago()), Verdict::Thin(_)));
        // shown to be early after all: dated again
        let mut ev = early(T0, 30);
        ev.extend(right.iter().copied());
        assert!(matches!(judge(&ev, chicago()), Verdict::Early { .. }));
        // of the same part as right data, it was read right too
        let mut ev = at(T0 + 19 * H, 30, Sign::Silent);
        ev.extend(right);
        assert_eq!(judge(&ev, chicago()), Verdict::Right);
    }

    #[test]
    fn early_and_right_with_no_hole_between_them_is_left() {
        let mut ev = early(T0, 60);
        ev.extend(at(T0 + 2 * H, 60, Sign::Right));
        ev.extend(at(T0 + DAY_MS, 60, Sign::Right));
        assert!(matches!(judge(&ev, chicago()), Verdict::Thin(_)));
    }

    #[test]
    fn thin_evidence_is_left() {
        let right = at(T0 + 9 * DAY_MS, 30, Sign::Right);
        let with = |mut ev: Vec<Ev>| {
            ev.extend(right.iter().copied());
            judge(&ev, chicago())
        };
        assert!(matches!(with(early(T0, 19)), Verdict::Thin(_)), "too few");
        assert!(matches!(with(at(T0, 60, Sign::Early { pinned: false })), Verdict::Thin(_)), "no drive tells how far");
        assert!(matches!(with(early(T0, 60)), Verdict::Early { .. }));
        // days before the first sample that tells, and a long sleep between two: not shown to be early
        let mut ev = at(T0, 5, Sign::Silent);
        ev.extend(early(T0 + 4 * DAY_MS, 60));
        assert!(matches!(with(ev), Verdict::Thin(_)));
        let mut ev = early(T0, 30);
        ev.push(Ev { from: T0 + H, to: T0 + 7 * DAY_MS, sign: Sign::Silent });
        ev.extend(early(T0 + 7 * DAY_MS, 30));
        assert!(matches!(with(ev), Verdict::Thin(_)));
        // days that say nothing: not looked through to the end
        assert!(matches!(judge(&at(T0, 5000, Sign::Silent), chicago()), Verdict::Thin(_)));
        assert_eq!(judge(&[], chicago()), Verdict::More);
    }

    #[test]
    fn what_no_sample_tells_after_the_first_hole_stays() {
        let mut ev = early(T0, 60);
        let reach = ev.last().unwrap().from;
        ev.extend(at(T0 + 10 * H, 10, Sign::Silent));
        ev.extend(at(T0 + 20 * H, 20, Sign::Right));
        assert_eq!(judge(&ev, chicago()), Verdict::Early { reach, next: T0 + 10 * H });
        // a sleep through the night is no hole
        let mut ev = early(T0, 60);
        ev.push(Ev { from: T0 + H, to: T0 + 10 * H, sign: Sign::Silent });
        ev.extend(at(T0 + 20 * H, 20, Sign::Right));
        assert_eq!(judge(&ev, chicago()), Verdict::Early { reach: T0 + 10 * H, next: T0 + 20 * H });
    }

    #[test]
    fn a_stands_end_is_kept_of_the_readings() {
        let mut r = Refs::default();
        for i in 0..100u64 {
            r.push(T0 + i * 60_000, 800.0);
        }
        r.push(T0 + H * 5, 840.0);
        r.settle();
        assert_eq!(r.pts, vec![(T0, 800.0), (T0 + 99 * 60_000, 800.0), (T0 + H * 5, 840.0)]);
    }
}
