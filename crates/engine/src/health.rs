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
        // (a test that starts in the warm-up is the window's too, when the earlier window could not see it yet: its plug-in
        // blip was there, the load not. No stored test starts there, one would have been touching the window)
        let first = lo.saturating_sub(WARMUP_MS);
        let mut t = first;
        let mut hi = to;
        loop {
            while t < hi {
                let next = t.saturating_add(DAY_MS).min(hi);
                for s in self.fused_points(car, t, next)? {
                    d.feed(&s);
                }
                t = next;
            }
            // a test still open at the window's end goes on in the data after it, when there is some
            let newest = meta.newest_ms.map_or(hi, |n| n.saturating_add(1));
            if d.is_open() && newest > hi {
                hi = newest;
                continue;
            }
            break;
        }
        let mut found = d.tests();
        found.retain(|x| x.start_ms >= first && x.start_ms < hi);
        let mut all: Vec<HealthTest> =
            stored.iter().filter(|x| x.start_ms < first || x.start_ms >= hi).cloned().collect();
        all.extend(found);
        all.sort_by_key(|x| x.start_ms);
        if all != stored {
            records::put_health_tests(db, car, &all)?;
        }
        Ok(())
    }
}
