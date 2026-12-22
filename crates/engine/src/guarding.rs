//! The car's gate ([`timeline::guard::Gate`]) in front of its Now and its live view: every input's samples pass it on
//! their way there ([`Engine::guarded`]; SMO's live stream: [`Engine::live_can_frames`]), so a value the car can't have
//! come to is held back whoever sent it, and the last good one stays with its own time. What is stored is never
//! changed by it: the history leaves out what can't be right when it reads the samples ([`settled`], and
//! [`crate::stream_out`] for the records that name none of their values).
//!
//! A gate is in memory, one per car, begun with the car's stored Now after a start. How many readings of each input
//! were left out is counted (`car/<id>/left_out`) and shown on the car's Data health.
//!
//! What file imports brought never comes through a gate. It is judged where the history reads it
//! ([`Engine::points_read`], [`Engine::fields_read`], [`Engine::row_read`], [`timeline::guard::imported`]), so an import
//! made long ago is covered with nothing to import again. Whatever moves or writes stored data reads it as it is.

use crate::pipeline::{self, AHEAD_LOG_MS};
use crate::records::{self, DAY_MS, NS};
use crate::{Engine, Result, lock, now_ms};
use model::{CarId, Charge, Drive, Input, Sample, Stream};
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use timeline::guard::{Gate, Judged, imported};

/// The counts are written at most this often (ms).
const PUT_EVERY_MS: u64 = 60_000;

/// An API's reading dated further ahead of the server's clock than this (ms) is not the car's: its time is something
/// else's. (Two clocks a little apart are within it.)
const AHEAD_MS: u64 = 120_000;
/// The same of TeslaFi's, whose times are wall times: read in another zone than the account's, they are hours ahead
/// until the zone is put right, which dates them again.
const AHEAD_ZONED_MS: u64 = 26 * 3_600_000;

/// How far around what is asked for samples are read to know which jump away and come back (ms).
pub(crate) const AROUND_MS: u64 = 600_000;

/// By what rules an import's readings are judged as the history reads them: part of the stamps of what is worked out
/// from an import's days and kept, so a change to them (and the first of them) makes that again, and nothing else.
pub(crate) const IMPORTS_JUDGED: u32 = 1;

/// The readings of one input that were left out of a car's values because they could not be right.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOut {
    pub input: Input,
    /// How many, since `since_ms`.
    pub readings: u64,
    /// When the first and the newest one came (the server's clock, ms).
    pub since_ms: u64,
    pub last_ms: u64,
}

/// A car's gate and what it left out.
#[derive(Debug, Default)]
pub(crate) struct Guarded {
    gate: Gate,
    /// Begun with the car's stored Now.
    begun: bool,
    left_out: Vec<LeftOut>,
    put_ms: u64,
}

impl Guarded {
    /// [`Gate::judge`] of SMO's live stream (counted with its logs: the same seconds come in them).
    pub(crate) fn live(&mut self, s: &Sample) -> Judged {
        self.gate.judge(Input::Smo, true, s)
    }

    /// Counts `n` readings of `input` left out; the counts, when they are to be written now.
    fn count(&mut self, input: Input, n: u64, now: u64) -> Option<Vec<LeftOut>> {
        match self.left_out.iter_mut().find(|l| l.input == input) {
            Some(l) => {
                l.readings = l.readings.saturating_add(n);
                l.last_ms = now;
            }
            None => self.left_out.push(LeftOut { input, readings: n, since_ms: now, last_ms: now }),
        }
        if now.saturating_sub(self.put_ms) < PUT_EVERY_MS {
            return None;
        }
        self.put_ms = now;
        Some(self.left_out.clone())
    }
}

fn key(car: CarId) -> String {
    format!("car/{car}/left_out")
}

/// One input's samples of `[lo, hi)` as the history takes them: what `read` gives, without the values no car can have
/// ([`timeline::guard::drop_impossible`]) and those that jump away and come back ([`timeline::guard::settle`]).
pub(crate) fn settled<E>(
    lo: u64,
    hi: u64,
    read: impl FnOnce(u64, u64) -> std::result::Result<Vec<Sample>, E>,
) -> std::result::Result<Vec<Sample>, E> {
    let mut v = read(lo.saturating_sub(AROUND_MS), hi.saturating_add(AROUND_MS))?;
    settle_live(&mut v);
    cut(&mut v, lo, hi);
    Ok(v)
}

/// Takes out of a live input's samples the values no car can have and those that jump away and come back.
fn settle_live(v: &mut [Sample]) {
    for s in v.iter_mut() {
        timeline::guard::drop_impossible(s);
    }
    timeline::guard::settle(v);
}

/// An error of the db as itself, any other in its words.
fn as_db(e: crate::Error) -> db::Error {
    match e {
        crate::Error::Db(e) => e,
        e => db::Error::Invalid(e.to_string()),
    }
}

/// Keeps the samples of `[lo, hi)` alone.
fn cut(v: &mut Vec<Sample>, lo: u64, hi: u64) {
    v.truncate(v.partition_point(|s| s.t_ms < hi));
    v.drain(..v.partition_point(|s| s.t_ms < lo));
}

thread_local! {
    /// How often this thread's reads looked at the day after the one asked for ([`looked_after`]).
    static LOOKED_AFTER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How often the reads of this thread ([`Engine::fields_read`], and [`Engine::points_read`] but of an API input) had
/// to look at the UTC day after the days asked for, to know which of their last readings jump away and come back. What
/// is kept of a day rests on the files of the day after it only where making it moved this on, which is rare: with
/// those files in every day's stamp, yesterday would be made again whenever today is written.
pub(crate) fn looked_after() -> u64 {
    LOOKED_AFTER.get()
}

/// What `read` gives of `[from, to)` and the [`AROUND_MS`] around it. The UTC days before and after are read for that
/// only when something jumps (`jumps`: in a stretch of what was read) near the end of the days asked for: a query of
/// whole days would else read three for each. (At their start in twice as long a stretch: a wrong reading in the first
/// [`AROUND_MS`] may go back as long after.) One of them that is damaged is done without.
fn with_around<T>(
    from: u64,
    to: u64,
    read: impl Fn(u64, u64) -> db::Result<T>,
    jumps: impl Fn(&T, u64, u64) -> bool,
) -> db::Result<T> {
    let (lo, hi) = (from.saturating_sub(AROUND_MS), to.saturating_add(AROUND_MS));
    let a = lo.max(from / DAY_MS * DAY_MS);
    let b = hi.min((to.saturating_sub(1) / DAY_MS + 1).saturating_mul(DAY_MS));
    let v = read(a, b)?;
    let before = a > lo && jumps(&v, a, a.saturating_add(2 * AROUND_MS));
    let after = b < hi && jumps(&v, b.saturating_sub(AROUND_MS), b);
    if after {
        LOOKED_AFTER.set(LOOKED_AFTER.get().wrapping_add(1));
    }
    if before || after {
        match read(lo, hi) {
            Err(e) if e.is_damage() => {}
            wide => return wide,
        }
    }
    Ok(v)
}

/// `samples` of the API `input` without those dated so far ahead of the server's clock that their time can't be right:
/// stored, they would be the car's newest data until the clock got there, and every true reading older than it.
pub(crate) fn not_ahead(input: Input, samples: &[Sample]) -> Vec<Sample> {
    let limit = now_ms().saturating_add(if input == Input::TeslafiApi { AHEAD_ZONED_MS } else { AHEAD_MS });
    samples.iter().filter(|s| s.t_ms <= limit).cloned().collect()
}

impl Engine {
    /// The car's gate, in memory (not begun yet when nothing asked for it with [`Engine::guard_begun`]).
    pub(crate) fn guard(&self, car: CarId) -> Arc<Mutex<Guarded>> {
        lock(&self.inner.guards).entry(car).or_default().clone()
    }

    /// The car's gate, begun with its stored Now. Reads the car's Now once, with no lock held.
    pub(crate) fn guard_begun(&self, car: CarId) -> Result<Arc<Mutex<Guarded>>> {
        let g = self.guard(car);
        if lock(&g).begun {
            return Ok(g);
        }
        let db = self.db();
        let now = self.now_kept(car)?;
        let (at, from) = (records::now_at(db, car)?, records::now_from(db, car)?);
        let left_out: Vec<LeftOut> = records::get(db, NS, &key(car))?.unwrap_or_default();
        {
            let mut g = lock(&g);
            if !g.begun {
                if let Some(mut n) = now {
                    // (one an older server stored may hold what no car can have: nothing to hold the next against)
                    timeline::guard::drop_out_of_bounds(&mut n.sample);
                    timeline::guard::drop_empty(&mut n.sample);
                    // (a value with no time or input of its own noted: SMO alone, the Now's second)
                    let of =
                        |f: &str| (at.get(f).copied().unwrap_or(n.at_ms), from.get(f).copied().unwrap_or(Input::Smo));
                    g.gate.seed(&n.sample, of);
                }
                // (a gate begun again goes on counting: what is stored is up to a minute older)
                if g.left_out.is_empty() {
                    g.left_out = left_out;
                }
                g.begun = true;
            }
        }
        Ok(g)
    }

    /// The car's gate begins again with the car's stored Now, which was just put right.
    pub(crate) fn guard_again(&self, car: CarId) {
        let g = self.guard(car);
        let mut g = lock(&g);
        (g.gate, g.begun) = (Gate::default(), false);
    }

    /// `samples` of `input` (in time order) as the car's Now takes them: without what can't be right. The same samples
    /// come twice (the live fast path, then the store): each is judged and counted once. A log's dated far ahead of the
    /// server's clock never reach the Now, so they are not judged; an API's dated ahead is judged as of now, as the Now
    /// takes it (with its own time every other input's would be older than the car's newest by hours, and pass).
    pub(crate) fn guarded<'a>(&self, car: CarId, samples: &'a [Sample], input: Input) -> Result<Cow<'a, [Sample]>> {
        if samples.is_empty() {
            return Ok(Cow::Borrowed(samples));
        }
        let g = self.guard_begun(car)?;
        let now = now_ms();
        let far = |s: &Sample| input == Input::Smo && s.t_ms > now.saturating_add(AHEAD_LOG_MS);
        let ahead = |s: &Sample| input != Input::Smo && s.t_ms > now.saturating_add(pipeline::AHEAD_MS);
        let mut out: Vec<(usize, Judged)> = Vec::new();
        let (mut n, mut set_aside) = (0, false);
        {
            let mut g = lock(&g);
            for (i, s) in samples.iter().enumerate().filter(|&(_, s)| !far(s)) {
                let j = if ahead(s) {
                    let here = now - now % 1000;
                    let mut s = Sample { t_ms: here, ..s.clone() };
                    s.extra.signal_ms.values_mut().for_each(|t| *t = (*t).min(here));
                    g.gate.judge(input, false, &s)
                } else {
                    g.gate.judge(input, false, s)
                };
                n += u64::from(j.left_out);
                set_aside |= j.set_aside;
                if !j.clean() {
                    out.push((i, j));
                }
            }
        }
        if n > 0 {
            self.note_left_out(car, input, n)?;
        }
        if set_aside {
            tracing::warn!(car, ?input, "readings that can't be right came one after another: left out for a while");
        }
        if out.is_empty() {
            return Ok(Cow::Borrowed(samples));
        }
        let mut out = out.into_iter().peekable();
        let kept = samples.iter().enumerate().filter_map(|(i, s)| {
            let mut s = s.clone();
            out.next_if(|o| o.0 == i).is_none_or(|(_, j)| j.strip(&mut s)).then_some(s)
        });
        Ok(Cow::Owned(kept.collect()))
    }

    /// [`Engine::smo_points`] as the history takes them ([`settled`]), without what an older server stored of a waking
    /// car's empty frames ([`timeline::guard::drop_empty`]).
    pub(crate) fn smo_settled(&self, car: CarId, lo: u64, hi: u64) -> Result<Vec<Sample>> {
        settled(lo, hi, |a, b| {
            let mut v = self.smo_points(car, a, b)?;
            v.iter_mut().for_each(timeline::guard::drop_empty);
            Ok::<_, crate::Error>(v)
        })
    }

    /// The car's stored samples of `stream` in `[from, to)` as every answer shows them: without what can't be right,
    /// a live input's as the history takes them ([`Engine::input_points`]), an import's by the rules of what files
    /// brought ([`imported::settle_samples`]).
    pub(crate) fn points_read(
        &self,
        car: CarId,
        stream: impl Into<Stream>,
        from: u64,
        to: u64,
    ) -> db::Result<Vec<Sample>> {
        self.points_read_of(car, stream.into(), (from, to), false)
    }

    /// [`Engine::points_read`] for a page, which damage must cost no more than what is in it: without the days that
    /// do not read ([`db::Db::read_points_past_damage`]).
    pub(crate) fn points_read_past_damage(
        &self,
        car: CarId,
        stream: impl Into<Stream>,
        from: u64,
        to: u64,
    ) -> db::Result<Vec<Sample>> {
        self.points_read_of(car, stream.into(), (from, to), true)
    }

    fn points_read_of(
        &self,
        car: CarId,
        stream: Stream,
        (from, to): (u64, u64),
        past: bool,
    ) -> db::Result<Vec<Sample>> {
        if let Some(input) = Input::apis().find(|i| Stream::from(*i) == stream) {
            return self.input_points_of(car, input, (from, to), past).map_err(as_db);
        }
        let read = |a: u64, b: u64| -> db::Result<Vec<Sample>> {
            let mut v = match past {
                true => self.db().read_points_past_damage::<Sample>(car, stream, a, b)?,
                false => self.db().read_points::<Sample>(car, stream, a, b)?,
            };
            if stream == Stream::Smo {
                v.iter_mut().for_each(timeline::guard::drop_empty);
            }
            Ok(v)
        };
        if from >= to {
            return read(from, to);
        }
        if !stream.is_imported() {
            let mut v = with_around(from, to, read, |v: &Vec<Sample>, a, b| timeline::guard::jumps_in(v, a, b))?;
            settle_live(&mut v);
            cut(&mut v, from, to);
            return Ok(v);
        }
        // (one or two readings alone could all be of a jump)
        let jumps = |v: &Vec<Sample>, a: u64, b: u64| (1..=2).contains(&v.len()) || imported::jumps_in(v, a, b);
        let mut v = with_around(from, to, read, jumps)?;
        imported::settle_samples(&mut v);
        cut(&mut v, from, to);
        Ok(v)
    }

    /// [`db::Db::read_fields`] of the car's samples as every answer shows them ([`Engine::points_read`]): a value that
    /// can't be right, or of a second left out ([`Engine::stream_out`]), is none. Of a battery % read with its basis
    /// (`soc_basis`), Sentry Mate's own estimates are none too.
    pub(crate) fn fields_read(
        &self,
        car: CarId,
        stream: impl Into<Stream>,
        from: u64,
        to: u64,
        names: &[&str],
    ) -> db::Result<db::Fields> {
        self.fields_read_of(car, stream.into(), (from, to), names, false)
    }

    /// [`Engine::fields_read`] past damage, as [`Engine::points_read_past_damage`].
    pub(crate) fn fields_read_past_damage(
        &self,
        car: CarId,
        stream: impl Into<Stream>,
        from: u64,
        to: u64,
        names: &[&str],
    ) -> db::Result<db::Fields> {
        self.fields_read_of(car, stream.into(), (from, to), names, true)
    }

    fn fields_read_of(
        &self,
        car: CarId,
        stream: Stream,
        (from, to): (u64, u64),
        names: &[&str],
        past: bool,
    ) -> db::Result<db::Fields> {
        let out = self.stream_out(car, stream).map_err(as_db)?;
        let at = |n: &str| names.iter().position(|x| *x == n);
        let soc = at("soc").zip(at("soc_basis"));
        let read = |a: u64, b: u64| -> db::Result<db::Fields> {
            let mut f = match past {
                true => self.db().read_fields_past_damage::<Sample>(car, stream, a, b, names)?,
                false => self.db().read_fields::<Sample>(car, stream, a, b, names)?,
            };
            if out.within(a, b).next().is_some() {
                for (i, _) in f.t_ms.iter().enumerate().filter(|(_, t)| out.has(**t)) {
                    for x in f.values.iter_mut().filter_map(|(_, col)| col.get_mut(i)) {
                        *x = None;
                    }
                }
            }
            if let Some((soc, basis)) = soc {
                let estimate = |b: Option<f64>| b.and_then(db::soc_basis_of).is_some_and(model::SocBasis::is_estimate);
                for i in 0..f.t_ms.len() {
                    if estimate(f.values[basis].1.get(i).copied().flatten())
                        && let Some(x) = f.values[soc].1.get_mut(i)
                    {
                        *x = None;
                    }
                }
            }
            Ok(f)
        };
        if from >= to {
            return read(from, to);
        }
        let live = !stream.is_imported();
        // (an import's days before and after are read with its whole samples, where a column has something odd)
        let jumps = |f: &db::Fields, a: u64, b: u64| live && timeline::guard::columns_jump_in(&f.t_ms, &f.values, a, b);
        let mut f = with_around(from, to, read, jumps)?;
        if live {
            timeline::guard::settle_columns(&f.t_ms, &mut f.values, stream == Stream::Smo);
        } else if (1..=2).contains(&f.t_ms.len())
            || f.values.iter().any(|(name, col)| imported::column_odd(name, &f.t_ms, col))
        {
            let judged = self.points_read_of(car, stream, (from, to), past)?;
            for (name, col) in &mut f.values {
                imported::keep_judged(name, &f.t_ms, col, &judged);
            }
        }
        let (a, b) = (f.t_ms.partition_point(|&t| t < from), f.t_ms.partition_point(|&t| t < to));
        f.t_ms.truncate(b);
        f.t_ms.drain(..a);
        for (_, col) in &mut f.values {
            col.truncate(b);
            col.drain(..a.min(col.len()));
        }
        Ok(f)
    }

    /// A row as the history shows it. An import's drive or charge is without what can't be right, put right by its own
    /// samples ([`imported::settle_drive`]; those are read only for a row that looks odd); any other's is without the
    /// values no car can have ([`crate::query::possible::row`]).
    pub(crate) fn row_read<T: db::Item>(&self, mut row: T) -> T {
        if !row.source().is_imported() {
            return crate::query::possible::row(row);
        }
        let any: &mut dyn Any = &mut row;
        if let Some(d) = any.downcast_mut::<Drive>() {
            if imported::drive_odd(d) {
                // (samples that can't be read tell nothing: what no car can have goes all the same)
                let to = d.end_ms.max(d.start_ms).saturating_add(1);
                let samples = self.points_read(d.car, d.source, d.start_ms, to).unwrap_or_default();
                imported::settle_drive(d, &samples);
            }
        } else if let Some(ch) = any.downcast_mut::<Charge>()
            && imported::charge_odd(ch)
        {
            let points = crate::costs::curve_of(self, ch.car, ch).unwrap_or_default();
            imported::settle_charge(ch, &points);
        }
        row
    }

    /// Counts `n` readings of `input` left out of the car's values. (Not in a full rebuild's shadow, which reads the
    /// car's whole history again.)
    pub(crate) fn note_left_out(&self, car: CarId, input: Input, n: u64) -> Result<()> {
        if n == 0 || lock(&self.inner.rx).is_some() {
            return Ok(());
        }
        let g = self.guard_begun(car)?;
        let put = lock(&g).count(input, n, now_ms());
        put.map_or(Ok(()), |v| records::put(self.db(), NS, &key(car), &v))
    }

    /// Of an API's samples just come, counts those with a value no car can have. (Not a position: some cars send a
    /// placeholder for one while they have none.)
    pub(crate) fn note_impossible(&self, car: CarId, input: Input, samples: &[Sample]) {
        let bad = |s: &&Sample| {
            let mut s = Sample { lat: None, lon: None, ..(*s).clone() };
            timeline::guard::drop_impossible(&mut s)
        };
        let n = samples.iter().filter(bad).count() as u64;
        if let Err(e) = self.note_left_out(car, input, n) {
            tracing::debug!(car, "readings left out not counted: {e}");
        }
    }

    /// Per input, the readings left out of the car's values because they could not be right.
    pub fn left_out(&self, car: CarId) -> Vec<LeftOut> {
        self.guard_begun(car).map(|g| lock(&g).left_out.clone()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_read_wider_to_know_what_jumps_back() {
        const T: u64 = 1_700_000_000_000;
        let s = |i: u64, soc: f64| Sample { t_ms: T + i * 1000, soc: Some(soc), ..Sample::default() };
        // the window begins on the reading that jumped away
        let all = [s(0, 80.0), s(1, 80.0), s(2, 3.0), s(3, 80.0), s(4, 80.0)];
        let read = |lo: u64, hi: u64| {
            Ok::<_, ()>(all.iter().filter(|s| s.t_ms >= lo && s.t_ms < hi).cloned().collect::<Vec<_>>())
        };
        let got = settled(T + 2000, T + 4000, read).unwrap();
        assert_eq!(got.iter().map(|s| (s.t_ms - T, s.soc)).collect::<Vec<_>>(), [(2000, None), (3000, Some(80.0))]);
    }

    /// What every answer reads of old stored data, whole or as columns, on either side of a midnight.
    #[test]
    fn stored_values_no_car_can_have_are_none_in_every_read() {
        const MIDNIGHT: u64 = 19_700 * DAY_MS;
        let (_dir, e, car) = crate::live_can::tests::kit();
        let all: Vec<Sample> = (0..120)
            .map(|i| Sample {
                t_ms: MIDNIGHT - 60_000 + i * 1000,
                soc: Some(if (58..63).contains(&i) { 3.0 } else { 80.0 }),
                range_km: Some(if i == 20 { -57.0 } else { 400.0 }),
                speed_kmh: Some(if i == 100 { 900.0 } else { 50.0 }),
                outside_temp_c: Some(if i == 101 { -400.0 } else { 9.0 }),
                ..Sample::default()
            })
            .collect();
        for stream in [Stream::Smo, Stream::TeslaApi, Stream::Teslafi] {
            let (before, after) = all.split_at(60);
            e.db().write_points(car, stream, MIDNIGHT - DAY_MS, MIDNIGHT, before).unwrap();
            e.db().write_points(car, stream, MIDNIGHT, MIDNIGHT + DAY_MS, after).unwrap();
            for (from, to) in [(MIDNIGHT - DAY_MS, MIDNIGHT), (MIDNIGHT, MIDNIGHT + DAY_MS)] {
                let points = e.points_read(car, stream, from, to).unwrap();
                let names = ["soc", "range_km", "speed_kmh", "outside_temp_c"];
                let columns = e.fields_read(car, stream, from, to, &names).unwrap();
                assert_eq!(points.len(), 60, "{stream:?}: every second is there");
                assert_eq!(points.iter().map(|p| p.t_ms).collect::<Vec<_>>(), columns.t_ms);
                let fields: [fn(&Sample) -> Option<f64>; 4] =
                    [|p| p.soc, |p| p.range_km, |p| p.speed_kmh, |p| p.outside_temp_c];
                let good = [80.0, 400.0, 50.0, 9.0];
                for ((read, (name, col)), good) in fields.iter().zip(&columns.values).zip(good) {
                    assert_eq!(&points.iter().map(read).collect::<Vec<_>>(), col, "{stream:?}: {name}");
                    assert!(col.iter().flatten().all(|v| *v == good), "{stream:?}: {name}");
                    let gone = col.iter().filter(|x| x.is_none()).count();
                    assert!(gone <= 3, "{stream:?}: {name}: nothing else is left out");
                }
            }
        }
    }

    /// Few readings about a midnight, minutes or hours apart: a wrong one is left out of its day read alone too.
    #[test]
    fn a_wrong_reading_far_from_the_next_is_left_out_on_either_side_of_a_midnight() {
        const MIDNIGHT: u64 = 19_700 * DAY_MS;
        const MIN: i64 = 60_000;
        let (_dir, e, car) = crate::live_can::tests::kit();
        // (a car waking up says 0; one says 3 % for two minutes)
        let woke = [(-300, 60.0), (-1, 0.0), (1, 58.0), (2, 58.0)];
        let odd = [(-1, 80.0), (9, 3.0), (11, 80.0), (30, 80.0)];
        for (all, right) in [
            (woke, [vec![Some(60.0), None], vec![Some(58.0); 2]]),
            (odd, [vec![Some(80.0)], vec![None, Some(80.0), Some(80.0)]]),
        ] {
            let v: Vec<Sample> = all
                .iter()
                .map(|&(min, soc)| Sample {
                    t_ms: MIDNIGHT.saturating_add_signed(min * MIN),
                    soc: Some(soc),
                    ..Sample::default()
                })
                .collect();
            for stream in [Stream::Smo, Stream::Teslamate] {
                e.db().write_points(car, stream, MIDNIGHT - DAY_MS, MIDNIGHT + DAY_MS, &v).unwrap();
                for (from, right) in [MIDNIGHT - DAY_MS, MIDNIGHT].into_iter().zip(&right) {
                    let points = e.points_read(car, stream, from, from + DAY_MS).unwrap();
                    assert_eq!(&points.iter().map(|p| p.soc).collect::<Vec<_>>(), right, "{stream:?}");
                    let f = e.fields_read(car, stream, from, from + DAY_MS, &["soc"]).unwrap();
                    assert_eq!(&f.values[0].1, right, "{stream:?}");
                }
            }
        }
    }

    /// TeslaFi read in a zone hours off: the car's other inputs are judged as before, and the poll as of now.
    #[test]
    fn an_input_dated_hours_ahead_does_not_open_the_gate_for_the_others() {
        let (_dir, e, car) = crate::live_can::tests::kit();
        // (as once started: one that never was, a full rebuild's shadow, counts nothing)
        drop(lock(&e.inner.rx).take());
        let t = now_ms() - 60_000;
        let s = |t_ms: u64, soc: f64| Sample { t_ms, soc: Some(soc), range_km: Some(soc * 5.0), ..Sample::default() };
        let socs =
            |input: Input, v: &[Sample]| e.guarded(car, v, input).unwrap().iter().map(|s| s.soc).collect::<Vec<_>>();
        assert_eq!(socs(Input::Smo, &[s(t, 80.0)]), [Some(80.0)]);
        assert_eq!(socs(Input::TeslafiApi, &[s(t + 5 * 3_600_000, 80.0)]), [Some(80.0)]);
        assert_eq!(socs(Input::TeslafiApi, &[s(t + 5 * 3_600_000 + 60_000, 3.0)]), [None]);
        assert_eq!(socs(Input::Smo, &[s(t + 1000, 30.0), s(t + 2000, 80.0)]), [None, Some(80.0)]);
        assert_eq!(e.left_out(car).iter().map(|l| l.readings).sum::<u64>(), 2);
    }

    /// What an import stored long ago is judged as it is read: samples, columns, a charge and a drive; the db is as it
    /// was, and a right row is given as stored.
    #[test]
    fn what_an_import_stored_is_judged_as_it_is_read() {
        const T: u64 = 1_700_000_000_000 / 86_400_000 * 86_400_000 + 3_600_000;
        let (_dir, e, car) = crate::live_can::tests::kit();
        let stream = Stream::Teslamate;
        let good = |i: u64| Sample {
            t_ms: T + i * 1000,
            speed_kmh: Some(36.0),
            soc: Some(80.0),
            range_km: Some(400.0),
            odometer_km: Some(20_000.0 + i as f64 * 0.01),
            ..Sample::default()
        };
        let mut v: Vec<Sample> = (0..=1800).map(good).collect();
        v[900] = Sample { soc: Some(3.0), range_km: Some(-57.0), ..good(900) };
        e.db().write_points(car, stream, T, T + 1_801_000, &v).unwrap();
        let kept = Sample { soc: None, range_km: None, ..good(900) };
        // the whole time, and a few seconds of it that hold nothing right to tell by
        let all = e.points_read(car, stream, T, T + 1_801_000).unwrap();
        assert_eq!(all.len(), 1801);
        assert_eq!(all[900], kept);
        assert!(all.iter().enumerate().all(|(i, s)| i == 900 || *s == v[i]));
        assert_eq!(e.points_read(car, stream, T + 900_000, T + 901_000).unwrap(), std::slice::from_ref(&kept));
        for (lo, hi) in [(T, T + 1_801_000), (T + 900_000, T + 902_000), (T + 1000, T + 3000)] {
            let f = e.fields_read(car, stream, lo, hi, &["speed_kmh", "soc"]).unwrap();
            let whole = e.points_read(car, stream, lo, hi).unwrap();
            assert_eq!(f.t_ms, whole.iter().map(|s| s.t_ms).collect::<Vec<_>>());
            assert_eq!(f.values[0].1, whole.iter().map(|s| s.speed_kmh).collect::<Vec<_>>());
            assert_eq!(f.values[1].1, whole.iter().map(|s| s.soc).collect::<Vec<_>>());
        }
        // a wrong stretch the asked time ends in: what comes after it tells
        let mut w: Vec<Sample> = (0..=1800).map(good).collect();
        for s in &mut w[1500..1510] {
            s.soc = Some(3.0);
        }
        e.db().write_points(car, Stream::Teslafi, T, T + 1_801_000, &w).unwrap();
        let cut = e.points_read(car, Stream::Teslafi, T, T + 1_505_000).unwrap();
        assert_eq!(cut.len(), 1505);
        assert!(cut.iter().enumerate().all(|(i, s)| s.soc == (i < 1500).then_some(80.0)));
        let f = e.fields_read(car, Stream::Teslafi, T, T + 1_505_000, &["soc"]).unwrap();
        assert_eq!(f.values[0].1, cut.iter().map(|s| s.soc).collect::<Vec<_>>());
        // a live input's by its own rules, to the same end here
        e.db().write_points(car, Input::Smo, T, T + 1_801_000, &v).unwrap();
        assert_eq!(e.points_read(car, Input::Smo, T + 900_000, T + 901_000).unwrap(), [kept]);
        assert_eq!(e.db().read_points::<Sample>(car, stream, T, T + 1_801_000).unwrap(), v, "stored as it came");

        let row = |start: u64, soc: f64| -> Drive {
            serde_json::from_value(serde_json::json!({
                "id": 1, "car": car, "start_ms": start, "end_ms": T + 1_800_000, "start": null, "end": null,
                "start_place": null, "end_place": null, "start_address": null, "end_address": null,
                "start_odometer_km": 20_009.0, "end_odometer_km": 20_018.0, "distance_km": 9.0,
                "speed_max_kmh": 36.0, "power_max_kw": null, "power_min_kw": null, "energy_used_kwh": 1.5,
                "start_soc": soc, "end_soc": 80.0, "start_range_km": null, "end_range_km": null,
                "outside_temp_avg_c": null, "inside_temp_avg_c": null, "ascent_m": null, "descent_m": null,
                "source": "teslamate", "rules_version": 0,
            }))
            .unwrap()
        };
        let right = row(T + 900_000, 80.0);
        assert_eq!(e.row_read(right.clone()), right);
        assert_eq!(e.row_read(row(T + 900_000, 3.0)), right);
        let live = Drive { source: model::Source::Live, ..row(T + 900_000, 3.0) };
        assert_eq!(e.row_read(live.clone()), live, "a live row was judged as it was made");
    }

    /// A read past a damaged day gives the others judged; one of those others alone does not fail for it, and tells
    /// that it was judged without the day beside it.
    #[test]
    fn readings_beside_a_damaged_day_are_judged_too() {
        // (2023-12-09T00:00:00Z, made-up readings)
        const MIDNIGHT: u64 = 19_700 * DAY_MS;
        let (dir, e, car) = crate::live_can::tests::kit();
        let names = ["soc", "range_km"];
        let (from, to) = (MIDNIGHT - DAY_MS, MIDNIGHT + DAY_MS);
        // (the second day begins with a 0, so the first is looked at too)
        let all: Vec<Sample> = (0..120)
            .map(|i| Sample {
                t_ms: MIDNIGHT - 60_000 + i * 1000,
                soc: Some(if i == 90 { 3.0 } else { 80.0 }),
                range_km: Some(match i {
                    60 => 0.0,
                    100 => -57.0,
                    _ => 400.0,
                }),
                ..Sample::default()
            })
            .collect();
        let streams = [Stream::Smo, Stream::Teslamate];
        for stream in streams {
            e.db().write_points(car, stream, from, to, &all).unwrap();
        }
        e.db().settle(car, u64::MAX).unwrap();
        for stream in streams {
            let folder = dir.path().join(format!("data/db/cars/{car}/seg/samples.{}", stream.dir_name()));
            std::fs::write(folder.join("2023-12-08.snap"), b"not a day").unwrap();
            assert!(e.points_read(car, stream, from, to).unwrap_err().is_damage());
            assert!(e.fields_read(car, stream, from, to, &names).unwrap_err().is_damage());
            let points = e.points_read_past_damage(car, stream, from, to).unwrap();
            assert_eq!(points.len(), 60, "{stream:?}: the day that reads");
            let no_soc: Vec<u64> = points.iter().filter(|p| p.soc.is_none()).map(|p| p.t_ms).collect();
            assert_eq!(no_soc, [MIDNIGHT + 30_000]);
            assert!(points.iter().all(|p| p.range_km.is_none_or(|km| km == 400.0)));
            assert_eq!(points.iter().filter(|p| p.range_km.is_none()).count(), 2);
            let met = e.db().damage_met(car);
            assert_eq!(e.points_read(car, stream, MIDNIGHT, to).unwrap(), points);
            assert!(e.db().damage_met(car) > met, "{stream:?}: the day before was looked at");
            for f in [
                e.fields_read_past_damage(car, stream, from, to, &names).unwrap(),
                e.fields_read(car, stream, MIDNIGHT, to, &names).unwrap(),
            ] {
                assert_eq!(f.t_ms, points.iter().map(|p| p.t_ms).collect::<Vec<_>>());
                assert_eq!(f.values[0].1, points.iter().map(|p| p.soc).collect::<Vec<_>>());
                assert_eq!(f.values[1].1, points.iter().map(|p| p.range_km).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn counts_are_kept_per_input_and_written_now_and_then() {
        let mut g = Guarded::default();
        assert!(g.count(Input::TeslaApi, 2, 100_000).is_some(), "the first at once");
        assert!(g.count(Input::TeslaApi, 1, 101_000).is_none());
        let all = g.count(Input::Smo, 1, 161_000).unwrap();
        assert_eq!(all[0], LeftOut { input: Input::TeslaApi, readings: 3, since_ms: 100_000, last_ms: 101_000 });
        assert_eq!(all[1].input, Input::Smo);
    }
}
