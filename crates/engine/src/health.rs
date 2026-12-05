//! The battery health tests of a car: found from its stored samples by [`timeline::health_test`] each time a window of
//! its timeline is built, kept apart from the window's rows (a test lasts 12 to 48 hours: longer than a window).
//!
//! Which part of the history is looked at: where a window has no second that could start a test, and no stored test
//! touches it, nothing but dropping the stored tests that started in it (they were there before the data changed).
//! Otherwise the samples from the start of the first stored test that touches the window (or the window's start)
//! on to the window's end, and on to the car's newest data while a test is still open there (a window rebuilt in the
//! middle of a test sees its end). The detector is warmed up on [`WARMUP_MS`] of samples before the first one. The
//! tests found replace the stored ones that started in what was looked at. What the owner read in the Service mode
//! is kept apart ([`records::health_service`]), so a rebuild keeps it.

use crate::records::{self, CarMeta, DAY_MS};
use crate::{Engine, Result, lock};
use model::{CarId, HealthTest, Input, Sample, Stream};
use std::collections::BTreeMap;
use timeline::health_test::{BLIP_LEAD_MS, Detector, Rules, might_start};

/// A stored test touches a window when its last second is this close to it or inside it (ms): a test goes on across
/// the gaps of its data (the car quiet, a log lost), which the windows are cut at.
pub(crate) const LINK_MS: u64 = timeline::health_test::GAP_CARRY_MS;

/// How much of the samples before a window is fed to the detector first, so it does not start fresh at the window's
/// start (ms): it then knows a plug-in blip seen up to [`BLIP_LEAD_MS`] (15 min) before a pattern that starts in
/// the window, and the highest battery % of a stretch of CHARGE_COMPLETE, which tells a drain that began at the
/// charge limit (and has fallen 10 points under it, [`timeline::health_test::BELOW_LIMIT_PCT`]) from the pattern.
/// A load of more than 3 kW takes 10 points (up to about 10 kWh) in under 3.5 hours; 6 hours is that with the
/// start-up of the pattern and the blip's lead, and room to spare.
pub(crate) const WARMUP_MS: u64 = 6 * 3_600_000;
const _: () = assert!(WARMUP_MS > BLIP_LEAD_MS);

impl Engine {
    /// The live inputs' samples of `[from, to)` made one in the car's order, as a window's timeline is built from them
    /// (SMO's from the kept days): the Tesla API, TeslaFi and TeslaMate carry a test on while the CAN data is silent.
    fn fused_points(&self, car: CarId, from: u64, to: u64) -> Result<Vec<Sample>> {
        let db = &self.inner.db;
        let fp = &self.inner.opts.fuse;
        let order = self.source_order(car);
        let mut by = Vec::new();
        for (rank, input) in order.iter().enumerate() {
            let m = fp.read_margin_ms(input, rank);
            let (lo, hi) = (from.saturating_sub(m), to.saturating_add(m));
            let pts = match input {
                Input::Smo => self.smo_points(car, lo, hi)?,
                Input::TeslamateLocal => Engine::teslamate_points(db, car, lo, hi)?,
                _ => db.read_points::<Sample>(car, Stream::from(input), lo, hi)?,
            };
            by.push((pts, input));
        }
        let by: Vec<(&[Sample], Input)> = by.iter().map(|(v, i)| (v.as_slice(), *i)).collect();
        let mut f = timeline::fuse_ordered(&by, &order, fp);
        f.samples.retain(|s| s.t_ms >= from && s.t_ms < to);
        Ok(f.samples)
    }

    /// Works the car's battery health tests out again from its stored samples of `[from_ms, to_ms)` (and on while a
    /// test is open there), as the rebuild of a window does. For a repair, and for tests that store samples directly.
    pub fn refresh_health_tests(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<()> {
        let l = self.car_lock(car);
        let _held = lock(&l);
        let _by = self.held_by(car, "its battery health tests worked out again");
        let meta = records::meta(&self.inner.db, car)?;
        let samples = self.fused_points(car, from_ms, to_ms)?;
        self.health_tests_after(car, &meta, from_ms, to_ms, &samples)
    }

    /// Brings the car's stored tests up to date with the window `[from, to)` just built (`samples` its seconds).
    pub(crate) fn health_tests_after(
        &self,
        car: CarId,
        meta: &CarMeta,
        from: u64,
        to: u64,
        samples: &[Sample],
    ) -> Result<()> {
        let db = &self.inner.db;
        let rules = Rules::default();
        let stored = records::health_tests(db, car)?;
        let touching: Vec<&HealthTest> = stored
            .iter()
            .filter(|t| t.start_ms < to && t.last_ms.max(t.end_ms.unwrap_or(0)).saturating_add(LINK_MS) >= from)
            .collect();
        if touching.is_empty() && !might_start(samples, rules) {
            let kept: Vec<HealthTest> =
                stored.iter().filter(|t| t.start_ms < from || t.start_ms >= to).cloned().collect();
            if kept.len() != stored.len() {
                records::put_health_tests(db, car, &kept)?;
            }
            return Ok(());
        }
        let lo = touching.iter().map(|t| t.start_ms).min().map_or(from, |m| m.min(from));
        let mut d = Detector::new(car, rules);
        // (a test that starts in the warm-up is the window's too, when the earlier window could not see it yet: its
        // plug-in blip was there, the load not. No stored test starts there, one would have been touching the window)
        let first = lo.saturating_sub(WARMUP_MS);
        let newest = meta.newest_ms.map_or(to, |n| n.saturating_add(1));
        let hi = feed_window(&mut d, first, to, newest, &mut |a, b| self.fused_points(car, a, b))?;
        let mut found = d.tests();
        found.retain(|x| x.start_ms >= first && x.start_ms < hi);
        let mut all: Vec<HealthTest> =
            stored.iter().filter(|x| x.start_ms < first || x.start_ms >= hi).cloned().collect();
        all.extend(found);
        all.sort_by_key(|x| x.start_ms);
        if all != stored {
            // what the owner read for a test whose start was worked out again (a late log with its blip, a rebuild)
            // goes to the test that took its place
            let mut service = records::health_service(db, car)?;
            let moved = carry_service(&stored, &all, &mut service);
            records::put_health_tests(db, car, &all)?;
            if moved {
                records::put_health_service(db, car, &service)?;
            }
        }
        Ok(())
    }
}

/// Feeds the detector the samples from `first` to `to`, and on while a test is still open there, up to `newest` (the
/// car's newest data): a window rebuilt in the middle of a test sees its end, and no more than that, so a full rebuild
/// does not read the rest of the history at every window. `read(a, b)` gives the fused samples of `[a, b)`, a day at
/// a time. Returns the end of what was looked at.
fn feed_window(
    d: &mut Detector,
    first: u64,
    to: u64,
    newest: u64,
    read: &mut dyn FnMut(u64, u64) -> Result<Vec<Sample>>,
) -> Result<u64> {
    let end = newest.max(to);
    let mut t = first;
    'days: while t < end {
        if t >= to && !d.is_open() {
            break;
        }
        let next = t.saturating_add(DAY_MS).min(if t < to { to } else { end });
        for s in read(t, next)? {
            d.feed(&s);
            if s.t_ms >= to && !d.is_open() {
                t = s.t_ms.saturating_add(1);
                break 'days;
            }
        }
        t = next;
    }
    Ok(t.max(to))
}

/// A test's time: from its start to its last second (or its end).
fn span(t: &HealthTest) -> (u64, u64) {
    (t.start_ms, t.last_ms.max(t.end_ms.unwrap_or(0)).max(t.start_ms))
}

/// Moves the Service mode % of each of the `old` tests that is no longer there (its id is not among the `new`
/// tests') to the new test that overlaps it and has none, the nearest start first. Returns whether anything moved.
fn carry_service(old: &[HealthTest], new: &[HealthTest], service: &mut BTreeMap<u64, f64>) -> bool {
    let mut moved = false;
    let mut dropped: Vec<&HealthTest> =
        old.iter().filter(|o| service.contains_key(&o.id) && !new.iter().any(|n| n.id == o.id)).collect();
    dropped.sort_by_key(|o| o.start_ms);
    for o in dropped {
        let (a, b) = span(o);
        let target = new
            .iter()
            .filter(|n| !service.contains_key(&n.id))
            .filter(|n| {
                let (x, y) = span(n);
                x <= b && y >= a
            })
            .min_by_key(|n| n.start_ms.abs_diff(o.start_ms));
        if let (Some(n), Some(v)) = (target, service.get(&o.id).copied()) {
            service.remove(&o.id);
            service.insert(n.id, v);
            moved = true;
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use model::SampleExtra;

    const H: u64 = 3_600_000;
    const T0: u64 = 1_767_225_600_000;

    /// A car plugged in and loaded (a test's pattern) until `until`, then unplugged and at rest, one second in ten.
    fn car_at(until: u64, a: u64, b: u64) -> Vec<Sample> {
        (a.div_ceil(10_000)..b.div_ceil(10_000))
            .map(|i| i * 10_000)
            .map(|t| Sample {
                t_ms: t,
                soc: Some(50.0),
                battery_power_kw: Some(if t < until { 6.0 } else { 0.0 }),
                speed_kmh: Some(0.0),
                extra: SampleExtra {
                    plugged_in: Some(t < until),
                    bms_charge_status: Some(if t < until { 4 } else { 0 }),
                    battery_heating_active: Some(t < until),
                    charge_limit_pct: Some(90.0),
                    ..SampleExtra::default()
                },
                ..Sample::default()
            })
            .collect()
    }

    #[test]
    fn a_window_with_a_test_open_at_its_end_reads_on_only_until_the_test_ends() {
        // a year of history; a test in the second month, loaded from day 40 for two hours, then unplugged
        let (start, year) = (T0 + 40 * 24 * H, T0 + 365 * 24 * H);
        let mut read_ms = 0;
        let mut reads = 0;
        let mut d = Detector::new(1, Rules::default());
        let to = start + H; // the window ends in the middle of the test
        let hi = feed_window(&mut d, start - WARMUP_MS, to, year, &mut |a, b| {
            read_ms += b - a;
            reads += 1;
            Ok(car_at(start + 2 * H, a, b))
        })
        .unwrap();
        let tests = d.tests();
        assert_eq!(tests.len(), 1, "{tests:?}");
        assert_eq!(tests[0].outcome, model::HealthOutcome::Aborted);
        assert_eq!(tests[0].abort_reason.as_deref(), Some("unplugged"));
        // the end of the test, a day more at most, not the 300 days after it
        assert!(hi > start + 2 * H && hi <= start + 2 * H + 60_000, "{hi}");
        assert!(read_ms <= WARMUP_MS + 2 * H + DAY_MS && reads <= 3, "{read_ms} ms in {reads} reads");
    }

    #[test]
    fn a_window_with_no_test_open_reads_only_itself() {
        let mut reads = Vec::new();
        let mut d = Detector::new(1, Rules::default());
        let hi = feed_window(&mut d, T0 - WARMUP_MS, T0 + 2 * DAY_MS, T0 + 300 * DAY_MS, &mut |a, b| {
            reads.push((a, b));
            Ok(car_at(0, a, b))
        })
        .unwrap();
        assert_eq!(hi, T0 + 2 * DAY_MS);
        assert_eq!(reads.last().unwrap().1, T0 + 2 * DAY_MS);
    }

    fn test(id: u64, start: u64, last: u64) -> HealthTest {
        HealthTest {
            id,
            car: 1,
            start_ms: start,
            discharge_end_ms: None,
            charge_start_ms: None,
            end_ms: None,
            last_ms: last,
            phase: model::HealthPhase::Discharge,
            outcome: model::HealthOutcome::Ongoing,
            abort_reason: None,
            soc_start: None,
            soc_floor: None,
            soc_end: None,
            nfp_before_kwh: None,
            nfp_after_kwh: None,
            discharged_kwh: None,
            charged_kwh: None,
            peak_load_kw: None,
            mean_load_kw: None,
            odometer_km: None,
            load_kw: None,
            can_silent_since_ms: None,
            detected_by: model::HealthDetected::Pattern,
        }
    }

    #[test]
    fn the_service_percentage_follows_a_test_whose_start_was_worked_out_again() {
        // the start moved 15 minutes back (a late log with the blip); another test far away is untouched
        let old = vec![test(10, 10 * H, 40 * H), test(20, 100 * H, 130 * H)];
        let new = vec![test(11, 10 * H - 900_000, 40 * H), test(20, 100 * H, 130 * H)];
        let mut service = BTreeMap::from([(10, 91.5), (20, 88.0)]);
        assert!(carry_service(&old, &new, &mut service));
        assert_eq!(service, BTreeMap::from([(11, 91.5), (20, 88.0)]));
        // nothing dropped, nothing moves
        assert!(!carry_service(&new, &new, &mut service));
        // a test that has its own value is not given another's; the nearest start without one is
        let old = vec![test(1, 10 * H, 30 * H)];
        let new = vec![test(2, 5 * H, 12 * H), test(3, 9 * H, 14 * H), test(4, 20 * H, 40 * H)];
        let mut service = BTreeMap::from([(1, 90.0), (3, 80.0)]);
        assert!(carry_service(&old, &new, &mut service));
        assert_eq!(service, BTreeMap::from([(2, 90.0), (3, 80.0)]));
        // nothing overlapping: the value stays where it is
        let mut service = BTreeMap::from([(1, 90.0)]);
        assert!(!carry_service(&old, &[test(5, 100 * H, 110 * H)], &mut service));
        assert_eq!(service, BTreeMap::from([(1, 90.0)]));
    }
}
