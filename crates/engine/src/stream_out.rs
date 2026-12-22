//! The seconds of a car's stored Tesla API samples that are no reading of the car, left out of everything worked out
//! from them ([`Engine::input_points`]). Servers before took Tesla's streaming records by the place of their items
//! alone, so one laid out otherwise was stored as values of other things: the heading as the latitude, a small number
//! as the battery %. New ones are refused as they come ([`tesla::stream::parse_record`]); this finds those stored.
//!
//! Once per car, after an update ([`Engine::work_stream_check`]), a day at a time, the newest first: the bad seconds of
//! the day ([`timeline::streamed::bad_seconds`]) are noted (`car/<id>/stream_out`), the windows they are in noted to be
//! built again as an input's new data is ([`records::note_api_stored`]: a full rebuild under way builds them in at
//! its switch), and their values taken out of the car's Now. The stored samples themselves are never changed, and no
//! other day is built again. The car is marked done last (`car/<id>/stream_checked`): cut off, it is all done again to
//! the same end.

use crate::guarding::settled;
use crate::records::{self, DAY_MS, NS};
use crate::{Engine, Result, lock};
use model::{CarId, Input, Sample, Stream};
use std::sync::Arc;
use timeline::streamed::{NEAR_MS, bad_seconds, is_record, needs_others};

/// The version of the check: a car marked with an older one is checked again.
const CHECK: u32 = 1;

fn out_key(car: CarId) -> String {
    format!("car/{car}/stream_out")
}

fn checked_key(car: CarId) -> String {
    format!("car/{car}/stream_checked")
}

/// Seconds left out: runs of them `(first, last)`, each a second after the one before, in time order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Out(Vec<(u64, u64)>);

impl Out {
    /// Whether the sample of `t_ms` is left out.
    pub(crate) fn has(&self, t_ms: u64) -> bool {
        let i = self.0.partition_point(|r| r.1 < t_ms);
        self.0.get(i).is_some_and(|r| r.0 <= t_ms)
    }

    /// The runs that meet `[from, to)`.
    pub(crate) fn within(&self, from: u64, to: u64) -> impl Iterator<Item = &(u64, u64)> {
        let i = self.0.partition_point(|r| r.1 < from);
        self.0[i..].iter().take_while(move |r| r.0 < to)
    }

    /// These and the seconds `more`.
    fn with(&self, more: &[u64]) -> Out {
        let mut runs: Vec<(u64, u64)> = self.0.iter().copied().chain(more.iter().map(|&t| (t, t))).collect();
        runs.sort_unstable();
        let mut out: Vec<(u64, u64)> = Vec::new();
        for (a, b) in runs {
            match out.last_mut() {
                Some(l) if a <= l.1.saturating_add(1000) => l.1 = l.1.max(b),
                _ => out.push((a, b)),
            }
        }
        Out(out)
    }
}

impl Engine {
    /// The seconds of the car's stored samples of `stream` left out: only the Tesla API's ever have some.
    pub(crate) fn stream_out(&self, car: CarId, stream: Stream) -> Result<Arc<Out>> {
        if stream != Stream::TeslaApi {
            return Ok(Arc::default());
        }
        let mut kept = lock(&self.inner.stream_out);
        if let Some(o) = kept.get(&car) {
            return Ok(o.clone());
        }
        let o = Arc::new(Out(records::get(&self.inner.db, NS, &out_key(car))?.unwrap_or_default()));
        kept.insert(car, o.clone());
        Ok(o)
    }

    /// Looks for bad streaming records in the stored samples of every car not looked at yet.
    pub(crate) fn work_stream_check(&self) -> Result<()> {
        let mut first_err = None;
        for car in crate::rehome::car_ids(self)? {
            // (the server stopping: the next start goes on)
            if self.is_stopping() {
                break;
            }
            if let Err(e) = self.check_stored_records(car) {
                first_err.get_or_insert(e);
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    fn check_stored_records(&self, car: CarId) -> Result<()> {
        let db = &self.inner.db;
        if records::get::<u32>(db, NS, &checked_key(car))?.is_some_and(|v| v >= CHECK) {
            return Ok(());
        }
        let mut days: Vec<u64> = db.days::<Sample>(car, Stream::TeslaApi)?.into_iter().map(|d| d.start_ms).collect();
        days.sort_unstable();
        let (mut found, mut unread) = (0, None);
        for day in days.into_iter().rev() {
            if self.is_stopping() {
                return Ok(());
            }
            match self.bad_records(car, day, day.saturating_add(DAY_MS)) {
                Ok(bad) if bad.is_empty() => {}
                Ok(bad) => found += self.leave_out(car, &bad)?,
                // (a day that does not read keeps no other from its check; the next start tries it again)
                Err(e) => unread = Some(e),
            }
        }
        if found > 0 {
            tracing::info!(car, seconds = found, "records of Tesla's stream that were no reading of the car left out");
        }
        if let Some(e) = unread {
            return Err(e);
        }
        records::put(db, NS, &checked_key(car), &CHECK)
    }

    /// Looks for bad streaming records in the Tesla API's data that came since the car's last build of it: each was
    /// judged as it came, by what was known before it; now by what came after it too. (Of data that takes more than a
    /// day, a full rebuild's or an older server's, the check of the stored samples is.)
    pub(crate) fn check_new_records(&self, car: CarId) -> Result<()> {
        for (from, to) in crate::pipeline::join_spans(records::api_dirty(&self.inner.db, car)?) {
            if to.saturating_sub(from) > DAY_MS {
                continue;
            }
            // (and those just before: what came after them came now)
            let bad = self.bad_records(car, from.saturating_sub(NEAR_MS), to)?;
            if bad.is_empty() {
                continue;
            }
            let known = self.stream_out(car, Stream::TeslaApi)?;
            if !bad.iter().all(|&t| known.has(t)) {
                self.leave_out(car, &bad)?;
            }
        }
        Ok(())
    }

    /// The seconds of `[from, to)` that hold a bad streaming record.
    fn bad_records(&self, car: CarId, from: u64, to: u64) -> Result<Vec<u64>> {
        let db = &self.inner.db;
        // (what is around the first and last seconds counts for them)
        let (lo, hi) = (from.saturating_sub(2 * NEAR_MS), to.saturating_add(2 * NEAR_MS));
        let tesla = db.read_points::<Sample>(car, Stream::TeslaApi, lo, hi)?;
        if !tesla.iter().any(is_record) {
            return Ok(Vec::new());
        }
        // the inputs that name their values and don't take them from Tesla's stream, as the owner's own TeslaMate does
        let (mut teslafi, mut smo) = (Vec::new(), Vec::new());
        if needs_others(&tesla) {
            teslafi = db.read_points::<Sample>(car, Stream::TeslafiApi, lo, hi)?;
            smo = db.read_points::<Sample>(car, Stream::Smo, lo, hi)?;
            for s in &mut smo {
                // (its position rests on the car's GPS layout, and a % of Sentry Mate's own is an estimate)
                (s.soc, s.lat, s.lon) = (s.car_soc(), None, None);
            }
        }
        let mut bad = bad_seconds(&tesla, &[&teslafi, &smo]);
        bad.retain(|t| (from..to).contains(t));
        Ok(bad)
    }

    /// Leaves the seconds `bad` (in time order) out from now on, and has what was worked out from them made again. How
    /// many were not left out yet: only the windows of those are noted (a car looked at again builds nothing twice).
    fn leave_out(&self, car: CarId, bad: &[u64]) -> Result<usize> {
        let db = &self.inner.db;
        let (out, new) = {
            let l = self.car_lock(car);
            let _held = self.lock_live_named(car, &l, "bad records of Tesla's stream left out");
            let old = self.stream_out(car, Stream::TeslaApi)?;
            let new: Vec<u64> = bad.iter().copied().filter(|&t| !old.has(t)).collect();
            // (the seconds near them took values from them too)
            let near = self.inner.opts.fuse.lower_margin_ms();
            let meta = records::meta(db, car)?;
            let spans = Out::default().with(&new).0.into_iter().map(|(a, b)| {
                let from = a.saturating_sub(near).max(meta.first_ms.unwrap_or(a)).min(a);
                let to = b.saturating_add(1000 + near).min(meta.newest_ms.unwrap_or(b)).max(b + 1000);
                (from, to)
            });
            for span in crate::pipeline::join_spans(spans.collect()) {
                records::note_api_stored(db, car, span)?;
            }
            // (after their windows are noted: cut off between the two, the seconds are found and noted again; the
            // car's lock is held, so no window is built in between)
            let out = Arc::new(old.with(&new));
            let mut kept = lock(&self.inner.stream_out);
            records::put(db, NS, &out_key(car), &out.0)?;
            kept.insert(car, out.clone());
            (out, new.len())
        };
        self.inner.live.forget_api_fix(car);
        if self.now_without(car, &out)? {
            self.guard_again(car);
            self.emit_now(car);
        }
        self.schedule_api(car);
        Ok(new)
    }

    /// An API input's stored samples in `[lo, hi)`, as everything worked out from them reads them: the local
    /// TeslaMate's without its carried battery % ([`Engine::teslamate_judged`]), the Tesla API's without the seconds
    /// left out, SMO's without a waking car's empty frames; of every one without the values that can't be right
    /// ([`crate::guarding::settled`]).
    pub(crate) fn input_points(&self, car: CarId, input: Input, lo: u64, hi: u64) -> Result<Vec<Sample>> {
        self.input_points_of(car, input, (lo, hi), false)
    }

    /// [`Engine::input_points`] for a page, which damage must cost no more than what is in it: without the days that
    /// do not read ([`db::Db::read_points_past_damage`]). Never for what is built and stored.
    pub(crate) fn input_points_past_damage(&self, car: CarId, input: Input, lo: u64, hi: u64) -> Result<Vec<Sample>> {
        self.input_points_of(car, input, (lo, hi), true)
    }

    /// [`Engine::input_points`], or with `past` [`Engine::input_points_past_damage`].
    pub(crate) fn input_points_of(
        &self,
        car: CarId,
        input: Input,
        (lo, hi): (u64, u64),
        past: bool,
    ) -> Result<Vec<Sample>> {
        let db = &self.inner.db;
        let stream = Stream::from(input);
        let out = self.stream_out(car, stream)?;
        settled(lo, hi, |lo, hi| {
            let read = |lo: u64, hi: u64| match past {
                true => db.read_points_past_damage::<Sample>(car, stream, lo, hi),
                false => db.read_points::<Sample>(car, stream, lo, hi),
            };
            if input == Input::TeslamateLocal {
                return Ok(Engine::teslamate_judged(db, car, lo, read(lo, hi)?)?);
            }
            let mut points = read(lo, hi)?;
            points.retain(|p| !out.has(p.t_ms));
            if input == Input::Smo {
                points.iter_mut().for_each(timeline::guard::drop_empty);
            }
            Ok(points)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_left_out_are_runs() {
        let out = Out::default().with(&[5_000, 6_000, 9_000]);
        assert_eq!(out.0, [(5_000, 6_000), (9_000, 9_000)]);
        assert!([5_000, 6_000, 9_000].iter().all(|t| out.has(*t)));
        assert!(![4_000, 7_000, 8_000, 10_000].iter().any(|t| out.has(*t)));
        let more = out.with(&[7_000, 9_000]);
        assert_eq!(more.0, [(5_000, 7_000), (9_000, 9_000)]);
        assert_eq!(more.with(&[7_000]), more, "the same again changes nothing");
        assert_eq!(more.within(7_000, 9_000).count(), 1);
        assert_eq!(more.within(6_000, 9_001).count(), 2);
        assert_eq!(more.within(10_000, 20_000).count(), 0);
    }
}
