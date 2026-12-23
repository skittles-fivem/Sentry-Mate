//! A car's odometer as one clean series, for every figure read from it (`/statistics`, `/mileage`, `/totals`,
//! `/compare?metric=odometer`).
//!
//! The readings are the shown drives' start and end odometers, oldest first. A reading is kept only where it can be
//! true beside the car's other readings: at most [`MAX_KM`] (a 32-bit "not available" reads 4,294,967 km), never
//! below an earlier kept one, and no further on than the car could have driven in between. The chain of readings
//! that each agree with the one before them and hold the most readings is kept, the rest dropped. So a stretch of
//! another car's rows, a distance read in the wrong unit or a single bad value (too high or too low) is left out
//! however early it comes, and on its own: the readings after it are not (the first reading of a period no longer
//! decides the period's distance). The chain never ends on a reading further on from the one before it than the
//! drives logged in between: a single high reading as the newest, or followed by one reading only, is not kept until
//! a reading after it agrees. Each reading looks back a bounded number of readings and runs, so the cost is linear
//! in the readings. The series is kept per car while its data stays the same ([`crate::memo`]).
//!
//! It also says what the odometer moved between two drives, with no log of it ([`Odometer::between_drives`]): the one
//! figure Statistics, Mileage, the totals and the logbook all show as not logged.

use super::drives::each;
use super::system::Shown;
use super::{QResult, SourceFilter};
use crate::Engine;
use model::{CarId, Drive};
use std::sync::Arc;

/// No car's odometer reads more.
pub(crate) const MAX_KM: f64 = 2_000_000.0;
/// Faster than any car keeps up between two readings.
const MAX_KMH: f64 = 400.0;
/// Rounding, and readings a few seconds apart.
const SLACK_KM: f64 = 2.0;
/// How many readings back a reading looks for the one it follows.
const WINDOW: usize = 256;
/// How far a reading may be on from the one before it in the chain, over the km the drives logged in between (an
/// odometer reads a little more than the GPS), for the chain to end on it: the allowance a drive's replacement for a
/// wrong end odometer has too.
const LOGGED_OVER: f64 = timeline::ODOMETER_OVER_GPS;
/// How many runs back a reading also looks, at each run's last reading, for the one it follows: past a bad stretch
/// longer than [`WINDOW`] (the chain of a sane history breaks rarely).
const LOOK_BACK: usize = 200;
/// What the odometer moved between two drives, below this, is rounding (it and the logged start agree within 50 m).
pub(crate) const GAP_KM: f64 = 0.05;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Reading {
    t: u64,
    km: f64,
    /// The drive it is of (its index in reading order): readings of one drive are interpolated between.
    drive: usize,
    /// The km the drives logged up to it (its own drive's too for its end reading), and how many of those drives
    /// logged no distance.
    logged: f64,
    unlogged: usize,
    /// It is the drive's end's, not its start's.
    end: bool,
}

/// The kept readings, oldest first and never going down, and when each dropped one was.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Odometer {
    kept: Vec<Reading>,
    dropped: Vec<u64>,
    /// Every shown drive's start, oldest first, with the km the drives logged up to and with it (each its
    /// `distance_km`, none or below 0 as 0, as [`Reading::logged`] counts them): what [`Odometer::odo_at`] adds after
    /// a kept reading.
    logged: Vec<(u64, f64)>,
    /// Every shown drive's start and id, oldest first, with what the odometer moved since the drive before it, less the
    /// km of the drives in between that have no kept reading: none where that is not known (the car's first drive, or a
    /// drive with no kept reading at its start).
    before: Vec<(u64, u64, Option<f64>)>,
    /// Every shown drive's start and id, oldest first, with the odometer at its start and at its end: the kept reading,
    /// else worked out from the drive's other one and its distance ([`Odometer::ends_of`]).
    ends: Vec<(u64, u64, Ends)>,
}

/// The odometer at a drive's start and at its end, each where it is known.
pub(crate) type Ends = (Option<f64>, Option<f64>);

/// A shown drive as the steps between drives are worked out from ([`Odometer::with_drives`]).
#[derive(Debug, Clone, Copy)]
struct Step {
    start_ms: u64,
    id: u64,
    distance_km: Option<f64>,
}

fn agree(a: &Reading, b: &Reading) -> bool {
    let hours = b.t.saturating_sub(a.t) as f64 / 3_600_000.0;
    b.km >= a.km - SLACK_KM && b.km - a.km <= SLACK_KM + MAX_KMH * hours
}

/// Whether `b`, following `a` in the chain, is no further on than the drives logged in between (always so where a
/// drive in between logged no distance: nothing to weigh it against).
fn confirmed(a: &Reading, b: &Reading) -> bool {
    b.unlogged != a.unlogged || b.km - a.km <= SLACK_KM + LOGGED_OVER * (b.logged - a.logged)
}

impl Odometer {
    /// The series of `readings` (any order).
    fn clean(mut all: Vec<Reading>) -> Odometer {
        all.sort_by(|a, b| a.t.cmp(&b.t).then(a.drive.cmp(&b.drive)));
        let mut dropped = Vec::new();
        let mut ok = Vec::with_capacity(all.len());
        for x in all {
            if x.km.is_finite() && (0.0..=MAX_KM).contains(&x.km) {
                ok.push(x);
            } else {
                dropped.push(x.t);
            }
        }
        // runs of readings that agree with the one before: only to reach back past a long bad stretch
        let mut run_end: Vec<usize> = Vec::new(); // the last reading of each run
        let mut run_of: Vec<usize> = Vec::with_capacity(ok.len()); // the run each reading is in
        for i in 0..ok.len() {
            match run_end.last_mut() {
                Some(e) if agree(&ok[*e], &ok[i]) => *e = i,
                _ => run_end.push(i),
            }
            run_of.push(run_end.len() - 1);
        }
        // the chain of readings holding the most, each agreeing with the one it follows: a reading follows the best
        // of the [`WINDOW`] readings before it, or of the last readings of the [`LOOK_BACK`] runs before its own, so
        // one wrong reading, too high or too low, is passed over by itself and the readings after it still follow
        // the ones before it
        let mut best: Vec<(usize, Option<usize>)> = Vec::with_capacity(ok.len());
        for i in 0..ok.len() {
            let mut b = (1, None);
            let consider = |j: usize, b: &mut (usize, Option<usize>)| {
                let n = best[j].0 + 1;
                if n > b.0 && agree(&ok[j], &ok[i]) {
                    *b = (n, Some(j));
                }
            };
            // (nearest first: of equal chains the one through the nearest reading)
            for j in (i.saturating_sub(WINDOW)..i).rev() {
                consider(j, &mut b);
            }
            let r = run_of[i];
            for &j in run_end[r.saturating_sub(LOOK_BACK)..r].iter().rev() {
                if j + WINDOW < i {
                    consider(j, &mut b);
                }
            }
            best.push(b);
        }
        let mut chosen = vec![false; ok.len()];
        // the first of the best (an earlier chain wins a tie: it came first), never ending on a reading further on
        // from the one before it than the drives logged: a high reading with no reading after it to agree with it
        // (the newest, or one whose only reading after it is passed over) is not kept on its own
        let ends = (0..ok.len()).filter(|&i| best[i].1.is_none_or(|j| confirmed(&ok[j], &ok[i])));
        let mut at = ends.fold(None, |m: Option<usize>, i| match m {
            Some(k) if best[k].0 >= best[i].0 => Some(k),
            _ => Some(i),
        });
        while let Some(i) = at {
            chosen[i] = true;
            at = best[i].1;
        }
        let mut kept: Vec<Reading> = Vec::with_capacity(ok.len());
        for (x, on) in ok.iter().zip(chosen) {
            if on {
                // within the slack a reading may dip a little: the series never goes down
                let km = kept.last().map_or(x.km, |p| p.km.max(x.km));
                kept.push(Reading { km, ..*x });
            } else {
                dropped.push(x.t);
            }
        }
        dropped.sort_unstable();
        Odometer { kept, dropped, logged: Vec::new(), before: Vec::new(), ends: Vec::new() }
    }

    /// The series with the shown drives, oldest first and numbered as their readings are ([`Reading::drive`]): what
    /// they logged, and what the odometer moved between them.
    fn with_drives(mut self, drives: &[Step]) -> Odometer {
        // each drive's kept readings, at its start and at its end
        let mut ends: Vec<Ends> = vec![(None, None); drives.len()];
        for x in &self.kept {
            match ends.get_mut(x.drive) {
                Some(at) if x.end => at.1 = Some(x.km),
                Some(at) => at.0 = Some(x.km),
                None => {}
            }
        }
        let mut sum = 0.0;
        // the last kept reading, and the km logged since by drives (or the rest of one) without a reading
        let mut last: Option<(f64, f64)> = None;
        for (d, (start, end)) in drives.iter().zip(ends) {
            sum += d.distance_km.unwrap_or(0.0).max(0.0);
            self.logged.push((d.start_ms, sum));
            let gap = last.zip(start).map(|((km, since), s)| (s - km - since).max(0.0));
            self.before.push((d.start_ms, d.id, gap));
            // (the most the odometer may have moved over the drive, so that a missing reading never makes a move)
            let most = d.distance_km.map(|k| k.max(0.0) * LOGGED_OVER);
            let at_start = start.or(end.zip(most).map(|(km, k)| km - k));
            let at_end = end.or(start.zip(most).map(|(km, k)| km + k));
            self.ends.push((d.start_ms, d.id, (at_start, at_end)));
            last = match end {
                Some(km) => Some((km, 0.0)),
                // a drive with no reading at its end and no distance: nothing says what lies after it
                None => start.map(|s| (s, 0.0)).or(last).zip(d.distance_km).map(|((km, x), k)| (km, x + k.max(0.0))),
            };
        }
        self
    }

    /// What the odometer moved between the shown drive `id` that started at `start_ms` and the one before it, with no
    /// log of it (km, 0 and up): none for the car's first drive, or where a reading is missing.
    pub(crate) fn gap_before(&self, start_ms: u64, id: u64) -> Option<f64> {
        let i = self.before.partition_point(|x| x.0 < start_ms);
        self.before[i..].iter().take_while(|x| x.0 == start_ms).find(|x| x.1 == id)?.2
    }

    /// The odometer at the start and at the end of the shown drive `id` that started at `start_ms`: its kept readings;
    /// for a missing one, the other and the most its distance may have moved the odometer.
    pub(crate) fn ends_of(&self, start_ms: u64, id: u64) -> Ends {
        let i = self.ends.partition_point(|x| x.0 < start_ms);
        let at = self.ends[i..].iter().take_while(|x| x.0 == start_ms).find(|x| x.1 == id);
        at.map_or((None, None), |x| x.2)
    }

    /// The odometer at the end of the last shown drive that started before `t`, and at the start of the first one that
    /// started at or after it: what a reading taken at `t`, on no drive, lies between.
    pub(crate) fn drives_beside(&self, t: u64) -> Ends {
        let i = self.ends.partition_point(|x| x.0 < t);
        let before = i.checked_sub(1).and_then(|i| self.ends[i].2.1);
        (before, self.ends.get(i).and_then(|x| x.2.0))
    }

    /// `km`, read at `t` on no drive (a charge's, or the car's newest), where it can be true beside the drives either
    /// side ([`Odometer::drives_beside`]).
    pub(crate) fn fitting(&self, t: u64, km: f64) -> Option<f64> {
        let (before, after) = self.drives_beside(t);
        let fits = (0.0..=MAX_KM).contains(&km)
            && before.is_none_or(|b| km >= b - SLACK_KM)
            && after.is_none_or(|a| km <= a + SLACK_KM);
        fits.then_some(km)
    }

    /// What the odometer moved between drives, with no log of it, over the drives that started in `[a, b)` (each such
    /// gap belongs to the drive after it, so periods that meet add up): the gaps over [`GAP_KM`], as the logbook lists
    /// them, each rounded as its row is.
    pub(crate) fn between_drives(&self, a: u64, b: u64) -> f64 {
        let i = self.before.partition_point(|x| x.0 < a);
        let gaps = self.before[i..].iter().take_while(|x| x.0 < b).filter_map(|x| super::r(x.2, 3));
        // (`+ 0.0` turns an empty sum's -0 into 0)
        gaps.filter(|g| *g > GAP_KM).sum::<f64>() + 0.0
    }

    /// Whether a drive's reading at `t` was left out, and none at that moment kept.
    pub(crate) fn dropped_at(&self, t: u64) -> bool {
        self.dropped.binary_search(&t).is_ok() && self.kept.binary_search_by_key(&t, |x| x.t).is_err()
    }

    /// The odometer at `t`: the newest kept reading by then (in step with the drive's distance across a drive going
    /// on at `t`); before the first, the first.
    pub(crate) fn at(&self, t: u64) -> Option<f64> {
        let i = self.kept.partition_point(|x| x.t <= t);
        if i == 0 {
            return self.kept.first().map(|x| x.km);
        }
        let a = &self.kept[i - 1];
        match self.kept.get(i) {
            Some(b) if b.drive == a.drive && b.t > a.t => {
                let part = (t - a.t) as f64 / (b.t - a.t) as f64;
                Some(a.km + (b.km - a.km) * part.clamp(0.0, 1.0))
            }
            _ => Some(a.km),
        }
    }

    /// The first and the last kept reading, with when the last was.
    pub(crate) fn first(&self) -> Option<f64> {
        self.kept.first().map(|x| x.km)
    }

    pub(crate) fn last(&self) -> Option<(f64, u64)> {
        self.kept.last().map(|x| (x.km, x.t))
    }

    /// The newest kept reading in `[a, b)`.
    pub(crate) fn last_in(&self, a: u64, b: u64) -> Option<f64> {
        let i = self.kept.partition_point(|x| x.t < b);
        self.kept[..i].last().filter(|x| x.t >= a).map(|x| x.km)
    }

    /// The oldest kept reading in `[a, b)`.
    pub(crate) fn first_in(&self, a: u64, b: u64) -> Option<f64> {
        let i = self.kept.partition_point(|x| x.t < a);
        self.kept.get(i).filter(|x| x.t < b).map(|x| x.km)
    }

    /// How many readings in `[a, b)` were left out.
    pub(crate) fn dropped_in(&self, a: u64, b: u64) -> u64 {
        (self.dropped.partition_point(|&t| t < b) - self.dropped.partition_point(|&t| t < a)) as u64
    }

    /// Whether the newest reading at or before `t` was left out (a kept one at the same moment wins).
    pub(crate) fn left_out_at(&self, t: u64) -> bool {
        let Some(&d) = self.dropped[..self.dropped.partition_point(|&x| x <= t)].last() else { return false };
        let k = self.kept.partition_point(|x| x.t <= t);
        k == 0 || self.kept[k - 1].t < d
    }

    /// The km the shown drives that started before `t` logged.
    fn logged_upto(&self, t: u64) -> f64 {
        self.logged[..self.logged.partition_point(|x| x.0 < t)].last().map_or(0.0, |x| x.1)
    }

    /// The km the shown drives that started in `[a, b)` logged (exactly 0 when none logged any).
    pub(crate) fn logged_between(&self, a: u64, b: u64) -> f64 {
        if b <= a { 0.0 } else { self.logged_upto(b) - self.logged_upto(a) }
    }

    /// The odometer at the bound `t` of a period: every period's distance is `odo_at(end) - odo_at(start)`, so periods
    /// of any length that meet at `t` share its value, they add up exactly, and none depends on the span or page asked.
    /// It is the newest kept reading at or before `t` plus the km the shown drives logged since that reading (a drive
    /// counted from its start; the reading's own drive too when the reading is its start), never past the next kept
    /// reading; across a drive whose start and end were both kept, the series' own value ([`Odometer::at`]). So a
    /// drive without an odometer, or with its readings left out, moves the odometer when it was driven, not at the
    /// next kept reading. Before the first kept reading, that reading.
    pub(crate) fn odo_at(&self, t: u64) -> Option<f64> {
        let k = self.kept.partition_point(|x| x.t <= t);
        let Some(a) = k.checked_sub(1).map(|i| &self.kept[i]) else { return self.kept.first().map(|x| x.km) };
        let next = self.kept.get(k);
        if next.is_some_and(|b| b.drive == a.drive && b.t > a.t) {
            return self.at(t);
        }
        let km = a.km + (self.logged_upto(t) - a.logged).max(0.0);
        Some(next.map_or(km, |b| km.min(b.km)))
    }

    /// Whether `[a, b)` had readings and every one was left out: the odometer says nothing of its distance (its two
    /// ends are the same kept reading from before, which would read as 0 km).
    pub(crate) fn none_kept_in(&self, a: u64, b: u64) -> bool {
        self.dropped_in(a, b) > 0 && self.last_in(a, b).is_none()
    }
}

/// The car's odometer series as `source` shows its drives (null: as the lists show them by default), a live drive's
/// missing reading filled by the import that fills it there ([`super::gapfill`]).
pub(crate) fn of(e: &Engine, car: CarId, source: Option<SourceFilter>) -> QResult<Arc<Odometer>> {
    let shown = Shown::new(e, car, source)?;
    let gaps = super::gapfill::Gaps::new(e, car, source)?;
    // (which side of an overlap shows and what an import fills are choices the car's version does not count)
    let key = crate::memo::key(&(format!("{source:?}"), shown.key(), gaps.key()));
    e.memo(car, "odometer", crate::memo::On::All, key, || {
        let mut drives = Drives::default();
        each::<Drive>(e, car, 0, u64::MAX, source, &shown, false, |mut d| {
            gaps.odometers(&mut d)?;
            drives.push(&d);
            Ok(true)
        })?;
        Ok(drives.series())
    })
}

/// The shown drives a series is made from, given oldest first.
#[derive(Default)]
pub(crate) struct Drives {
    readings: Vec<Reading>,
    steps: Vec<Step>,
    logged: f64,
    unlogged: usize,
}

impl Drives {
    pub(crate) fn push(&mut self, d: &Drive) {
        let drive = self.steps.len();
        self.steps.push(Step { start_ms: d.start_ms, id: d.id, distance_km: d.distance_km });
        let start = (d.start_ms, d.start_odometer_km, self.logged, self.unlogged);
        match d.distance_km {
            Some(km) => self.logged += km.max(0.0),
            None => self.unlogged += 1,
        }
        let end = (d.end_ms.max(d.start_ms), d.end_odometer_km, self.logged, self.unlogged);
        for ((t, km, logged, unlogged), end) in [(start, false), (end, true)] {
            if let Some(km) = km {
                self.readings.push(Reading { t, km, drive, logged, unlogged, end });
            }
        }
    }

    pub(crate) fn series(self) -> Odometer {
        Odometer::clean(self.readings).with_drives(&self.steps)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const H: u64 = 3_600_000;
    const DAY: u64 = 24 * H;
    const MI: f64 = 1.609_344;

    /// A reading of `km` at `t` of `drive`, its drives having logged as far as the odometer read.
    fn rd(t: u64, km: f64, drive: usize) -> Reading {
        Reading { t, km, drive, logged: km, unlogged: 0, end: false }
    }

    /// One drive a day of `km` from `from` km, starting at day `d0`, as (start, end) readings.
    fn days(d0: u64, n: u64, from: f64, km: f64, drive0: usize) -> Vec<Reading> {
        (0..n)
            .flat_map(|i| {
                let t = (d0 + i) * DAY + 8 * H;
                let o = from + i as f64 * km;
                let drive = drive0 + i as usize;
                [rd(t, o, drive), rd(t + H, o + km, drive)]
            })
            .collect()
    }

    #[test]
    fn a_month_of_another_cars_readings_is_left_out() {
        // January: a sold car's rows at 145,600 km (90,470 mi); from February the car itself from 53,100 km
        let mut all = days(0, 31, 90_470.0 * MI, 50.0, 0);
        all.extend(days(31, 300, 53_100.0, 50.0, 31));
        let o = Odometer::clean(all);
        assert_eq!(o.first(), Some(53_100.0));
        assert_eq!(o.dropped_in(0, 31 * DAY), 62, "every reading of the other car");
        // the year's distance by odometer: last minus first kept reading, not zero
        let (a, b) = (o.at(0).unwrap(), o.at(331 * DAY).unwrap());
        assert!((b - a - 300.0 * 50.0).abs() < 1e-6, "{a} {b}");
        assert_eq!(o.last_in(0, 31 * DAY), None, "January has no reading of this car");
    }

    #[test]
    fn a_not_available_value_and_a_value_in_the_wrong_unit_are_dropped() {
        let mut all = days(0, 10, 41_000.0, 30.0, 0);
        all.push(rd(3 * DAY + 12 * H, 4_294_967.295, 100));
        // a reading in miles stored as km, in the middle
        all.push(rd(5 * DAY + 12 * H, 41_150.0 / MI, 101));
        let o = Odometer::clean(all);
        assert_eq!(o.dropped_in(0, 10 * DAY), 2);
        assert_eq!(o.first(), Some(41_000.0));
        assert_eq!(o.last().map(|l| l.0), Some(41_300.0));
        let kept: Vec<f64> = o.kept.iter().map(|x| x.km).collect();
        assert!(kept.windows(2).all(|w| w[1] >= w[0]), "monotonic");
    }

    #[test]
    fn small_dips_are_kept_flat_and_a_drive_is_interpolated() {
        let all = vec![rd(0, 100.0, 0), rd(H, 150.0, 0), rd(2 * H, 149.9, 1), rd(3 * H, 160.0, 1)];
        let o = Odometer::clean(all);
        assert_eq!(o.dropped_in(0, u64::MAX), 0);
        assert_eq!(o.at(H / 2), Some(125.0));
        assert_eq!(o.at(2 * H), Some(150.0), "never down");
        assert_eq!(o.at(10 * H), Some(160.0));
        assert_eq!(Odometer::clean(Vec::new()).at(5), None);
    }

    #[test]
    fn a_long_gap_with_a_believable_distance_is_kept() {
        let mut all = days(0, 5, 10_000.0, 20.0, 0);
        // thirty days later, 3,000 km on: possible
        all.extend(days(35, 5, 13_100.0, 20.0, 5));
        let o = Odometer::clean(all);
        assert_eq!(o.dropped_in(0, u64::MAX), 0);
    }

    #[test]
    fn one_high_reading_does_not_drop_every_reading_after_it() {
        let mut all = days(0, 30, 89_000.0, 60.0, 0);
        // a drive's end read 500 km too high after an overnight gap (a GPS tail, or another input's odometer)
        all.push(rd(30 * DAY + 8 * H, 90_800.0 + 500.0, 30));
        all.extend(days(31, 7, 90_800.0, 60.0, 31));
        let o = Odometer::clean(all);
        assert_eq!(o.dropped_in(0, u64::MAX), 1, "only the spike");
        let (a, b) = (o.at(31 * DAY).unwrap(), o.at(38 * DAY).unwrap());
        assert!((b - a - 420.0).abs() < 1e-6, "{a} {b}");
    }

    #[test]
    fn one_low_end_reading_does_not_drop_every_reading_after_it() {
        let mut all = days(0, 30, 89_000.0, 60.0, 0);
        all.push(rd(30 * DAY + 8 * H, 90_800.0, 30));
        // its end 10 km below its own start
        all.push(rd(30 * DAY + 9 * H, 90_790.0, 30));
        all.extend(days(31, 7, 90_800.0, 60.0, 31));
        let o = Odometer::clean(all);
        assert_eq!(o.dropped_in(0, u64::MAX), 1, "only the low end");
        let (a, b) = (o.at(31 * DAY).unwrap(), o.at(38 * DAY).unwrap());
        assert!((b - a - 420.0).abs() < 1e-6, "{a} {b}");
    }

    /// A drive's start read 500 km too high after an overnight gap (its drives logged 90,800 km by then).
    fn high_start() -> Reading {
        Reading { t: 30 * DAY + 8 * H, km: 91_300.0, drive: 30, logged: 90_800.0, unlogged: 0, end: false }
    }

    #[test]
    fn what_the_odometer_moved_between_drives_is_counted_once_and_by_the_drive_after() {
        // drive 0: 10 km; 4 km not logged; drive 1 has a start reading alone and logs 5 km; drive 2 no reading and
        // 7 km; drive 3 starts 3 km further on than those say; drive 4 follows it to the metre
        let odo = [
            (Some(100.0), Some(110.0), 10.0),
            (Some(114.0), None, 5.0),
            (None, None, 7.0),
            (Some(129.0), Some(139.0), 10.0),
            (Some(139.04), Some(149.0), 10.0),
        ];
        let (mut all, mut drives, mut logged) = (Vec::new(), Vec::new(), 0.0);
        for (i, (start, end, km)) in odo.into_iter().enumerate() {
            let t = i as u64 * DAY;
            drives.push(Step { start_ms: t, id: i as u64, distance_km: Some(km) });
            all.extend(start.map(|km| Reading { t, km, drive: i, logged, unlogged: 0, end: false }));
            logged += km;
            all.extend(end.map(|km| Reading { t: t + H, km, drive: i, logged, unlogged: 0, end: true }));
        }
        let o = Odometer::clean(all).with_drives(&drives);
        let gap = |i: u64| super::super::r(o.gap_before(i * DAY, i), 3);
        assert_eq!([gap(0), gap(1), gap(2), gap(3), gap(4)], [None, Some(4.0), None, Some(3.0), Some(0.04)]);
        // a gap is its later drive's, and one below 50 m is rounding
        assert_eq!((o.between_drives(0, DAY), o.between_drives(DAY, 2 * DAY)), (0.0, 4.0));
        assert_eq!(o.between_drives(0, u64::MAX), 7.0);
        assert!(!o.dropped_at(0) && !o.dropped_at(5));
        // each drive's ends: a missing one no nearer than the drive's distance may have moved the odometer
        assert_eq!(o.ends_of(0, 0), (Some(100.0), Some(110.0)));
        assert_eq!(o.ends_of(DAY, 1), (Some(114.0), Some(114.0 + 5.0 * LOGGED_OVER)));
        assert_eq!((o.ends_of(2 * DAY, 2), o.ends_of(0, 9)), ((None, None), (None, None)));
        assert_eq!(o.drives_beside(DAY), (Some(110.0), Some(114.0)));
        // a reading between the two drives, and ones that cannot be true there
        let fitting = |km: f64| o.fitting(DAY / 2, km);
        assert_eq!((fitting(112.0), fitting(90.0), fitting(130.0)), (Some(112.0), None, None));
    }

    #[test]
    fn a_high_newest_reading_is_not_kept_on_its_own() {
        let mut all = days(0, 30, 89_000.0, 60.0, 0);
        all.push(high_start());
        let o = Odometer::clean(all);
        assert_eq!(o.dropped_in(0, u64::MAX), 1, "only the spike");
        assert_eq!(o.last().map(|l| l.0), Some(90_800.0));
    }

    #[test]
    fn a_high_reading_followed_by_one_true_reading_gives_way_to_it() {
        let mut all = days(0, 30, 89_000.0, 60.0, 0);
        all.push(high_start());
        // the drive's true end, 60 km on
        all.push(rd(30 * DAY + 9 * H, 90_860.0, 30));
        let o = Odometer::clean(all);
        assert_eq!(o.dropped_in(0, u64::MAX), 1, "only the spike");
        assert_eq!(o.last().map(|l| l.0), Some(90_860.0));
    }
}
