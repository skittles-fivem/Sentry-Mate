//! Imported rows that are another car's, told by the odometer alone: a drive or charge that reads far above several of
//! the car's own later readings (an odometer never runs back), a single charge too. [`crate::rehome::strays`] looked
//! once, at drives in a row only; this looks at drives and charges together, at the first start after the update and
//! again after each import.
//!
//! The car's own readings are the longest series of its drives and charges whose odometer never runs back: one or a
//! few wrong readings are not in it, wherever they are, so they speak against no other row. A row is another car's
//! only when it is outside that series and at least [`MIN_AGAINST`] readings of it, all later, are [`WIDE_KM`] or more
//! lower. Whatever is not that plain stays as it is: rows that are not far fewer than the readings against them, a
//! short run next to the car's own rows with nothing else to tell it by, a reading in the wrong unit, rows an admin
//! gave the car.
//!
//! The rows go with the states around them (the car's history would still start at those), to a held lot
//! ([`crate::rehome`]): nothing is deleted, and an admin can give them back. A lot goes on to another car by itself only
//! when that car's own readings before and after leave no doubt ([`sure_car`]).
//!
//! A rebuild in place takes a car's logged drives and charges away and makes them again, over hours maybe: weighed
//! meanwhile, another car's rows would be missed, or the car's own taken for another's. So a car waits until its rebuild
//! is done ([`look`]).

use crate::rehome::{self, Dest, HoldAs, Move};
use crate::{Engine, Result};
use db::{Db, StateRow};
use model::{CarId, Charge, Drive, Sample, Source, State};

/// The pass over every car's imported rows, marked done for the server ([`rehome::done_once`]).
pub const FOREIGN_ROWS: &str = "strays-v2";

/// How far below a row's odometer a later reading of the car must be to speak against it, km.
const WIDE_KM: f64 = 1000.0;
/// Readings of the car that must speak against a row.
const MIN_AGAINST: usize = 5;
/// A run of fewer rows is left alone when the car has rows of its own before it, or within [`NEAR_MS`] of it (a wrong
/// reading of the car itself looks the same), unless this many of its own samples read as it does.
const SHORT_RUN: usize = 3;
const NEAR_MS: u64 = 24 * 3_600_000;
const MIN_SAMPLES: usize = 5;
/// States further apart than this do not carry on from one another.
const STATE_GAP_MS: u64 = 6 * 3_600_000;
/// Samples are read this much at a time.
const CHUNK_MS: u64 = 7 * 24 * 3_600_000;
/// How far apart a car's readings before and after rows may be for them to be surely its own, km.
const SURE_KM: f64 = 5000.0;
const BACK_KM: f64 = import::teslafi::ODO_BACK_KM;

/// Rows of one source on a car that are another car's.
#[derive(Debug, Clone, PartialEq)]
pub struct Foreign {
    pub source: Source,
    /// What to take off the car (inclusive): the rows, and the states and samples that go with them.
    pub span: (u64, u64),
    pub drives: usize,
    pub charges: usize,
    pub first_odo_km: Option<f64>,
    pub last_odo_km: Option<f64>,
}

/// A drive or charge, as far as its odometer tells.
#[derive(Debug, Clone)]
struct Row {
    charge: bool,
    source: Source,
    start: u64,
    end: u64,
    /// Where it starts and ends (either stands in for the other).
    odo: Option<f64>,
    odo_end: Option<f64>,
}

/// What a row is to the car.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Is {
    Own,
    /// Imported, with no odometer: nothing tells.
    Blank,
    Other,
}

fn reading(km: Option<f64>) -> Option<f64> {
    km.filter(|v| (0.0..2_000_000.0).contains(v))
}

/// Every drive and charge of the car, by start.
fn rows_of(db: &Db, car: CarId) -> Result<Vec<Row>> {
    let mut out = Vec::new();
    for d in crate::pipeline::all_rows::<Drive>(db, car, 0, u64::MAX, None)? {
        let (a, z) = (reading(d.start_odometer_km), reading(d.end_odometer_km));
        out.push(Row {
            charge: false,
            source: d.source,
            start: d.start_ms,
            end: d.end_ms.max(d.start_ms),
            odo: a.or(z),
            odo_end: z.or(a),
        });
    }
    for c in crate::pipeline::all_rows::<Charge>(db, car, 0, u64::MAX, None)? {
        let odo = reading(c.position.as_ref().and_then(|p| p.odometer_km));
        out.push(Row {
            charge: true,
            source: c.source,
            start: c.start_ms,
            end: c.end_ms.max(c.start_ms),
            odo,
            odo_end: odo,
        });
    }
    out.sort_by_key(|r| (r.start, r.end));
    Ok(out)
}

/// The rows of the longest series whose odometer never runs back (by more than a rounding), as their places in `rows`.
fn own_series(rows: &[Row]) -> Vec<usize> {
    const NONE: usize = usize::MAX;
    let read: Vec<(usize, f64)> = rows.iter().enumerate().filter_map(|(i, r)| Some((i, r.odo?))).collect();
    let mut levels: Vec<f64> = read.iter().map(|r| r.1).collect();
    levels.sort_by(f64::total_cmp);
    levels.dedup();
    // (length, place in `read`) of the longest series ending at a level or lower: a Fenwick tree over the levels
    let mut best: Vec<(usize, usize)> = vec![(0, NONE); levels.len() + 1];
    let mut before = vec![NONE; read.len()];
    let mut top = (0, NONE);
    for (n, &(_, km)) in read.iter().enumerate() {
        let mut longest = (0, NONE);
        let mut k = levels.partition_point(|l| *l <= km + BACK_KM);
        while k > 0 {
            if best[k].0 > longest.0 {
                longest = best[k];
            }
            k &= k - 1;
        }
        before[n] = longest.1;
        let mine = (longest.0 + 1, n);
        if mine.0 > top.0 {
            top = mine;
        }
        let mut k = levels.partition_point(|l| *l < km) + 1;
        while k < best.len() {
            if mine.0 > best[k].0 {
                best[k] = mine;
            }
            k += k & k.wrapping_neg();
        }
    }
    let mut out = Vec::with_capacity(top.0);
    let mut n = top.1;
    while n != NONE {
        out.push(read[n].0);
        n = before[n];
    }
    out.reverse();
    out
}

/// The car's own readings to count: (start, the highest up to it), one where two inputs saw the same drive.
fn levels_of(rows: &[Row], own: &[usize]) -> Vec<(u64, f64)> {
    let mut out: Vec<(u64, f64)> = Vec::new();
    let mut until = None;
    for r in own.iter().map(|&i| &rows[i]) {
        let Some(km) = r.odo else { continue };
        if until.is_some_and(|u| r.start < u) {
            continue;
        }
        until = Some(r.end);
        out.push((r.start, out.last().map_or(km, |l| l.1.max(km))));
    }
    out
}

/// How many of the car's own readings after the row are far below it.
fn against(r: &Row, levels: &[(u64, f64)]) -> usize {
    let Some(km) = r.odo else { return 0 };
    let after = levels.partition_point(|l| l.0 <= r.end);
    levels.partition_point(|l| l.1 <= km - WIDE_KM).saturating_sub(after)
}

/// Whether one figure may be the other in the wrong unit, or with a digit too many: a wrong reading of the car itself.
fn wrong_unit(km: f64, own: f64) -> bool {
    [1.609_344, 10.0].iter().any(|f| (km / (own * f) - 1.0).abs() < 0.005)
}

/// The stretch of the car's history between two of its own rows that holds rows of another car.
struct Gap<'a> {
    source: Source,
    /// The end of what is the car's own before it (0: nothing is) and the start of what is after it.
    from: u64,
    to: u64,
    /// The car's own next odometer.
    next_km: f64,
    /// The other car's rows, and those of the source that nothing tells of.
    others: Vec<&'a Row>,
    blanks: Vec<&'a Row>,
}

/// The imported rows on `car` that its own odometer shows to be another car's. Nothing is changed.
pub fn foreign(e: &Engine, car: CarId) -> Result<Vec<Foreign>> {
    let db = e.db();
    let rows = rows_of(db, car)?;
    let own = own_series(&rows);
    let levels = levels_of(&rows, &own);
    let mut is: Vec<Is> = rows
        .iter()
        .map(|r| match r.odo {
            _ if !r.source.is_imported() => Is::Own,
            None => Is::Blank,
            Some(_) if against(r, &levels) >= MIN_AGAINST => Is::Other,
            Some(_) => Is::Own,
        })
        .collect();
    for &i in &own {
        is[i] = Is::Own;
    }
    if !is.contains(&Is::Other) {
        return Ok(Vec::new());
    }
    // (live rows are the car's, whatever they read: where several contradict the series too, it is not the car's own
    // but the rows of another one that was imported here, and nothing tells which of the rest are whose)
    if rows.iter().filter(|r| !r.source.is_imported() && against(r, &levels) >= MIN_AGAINST).count() >= SHORT_RUN {
        return Ok(Vec::new());
    }
    // (an admin gave the car these rows: whatever they read)
    let given: Vec<(Source, u64, u64)> = rehome::held_all(db)?
        .into_iter()
        .filter(|h| h.status == "assigned" && h.to_car == Some(car))
        .filter_map(|h| Some((h.source, h.held.first_ms?, h.held.last_ms?)))
        .collect();
    for (r, is) in rows.iter().zip(&mut is) {
        if given.iter().any(|g| g.0 == r.source && (g.1..=g.2).contains(&r.start)) {
            *is = Is::Own;
        }
    }
    let others = is.iter().filter(|x| **x == Is::Other).count();
    let need = MIN_AGAINST.max(2 * others);
    let mut out = Vec::new();
    for source in Source::ALL.into_iter().filter(|s| s.is_imported()) {
        let (mut from, mut first, mut held) = (0u64, 0usize, Vec::new());
        for (i, (r, what)) in rows.iter().zip(&is).enumerate() {
            match what {
                Is::Other if r.source == source => held.push(r),
                Is::Own => {
                    let next_km = own.get(own.partition_point(|&k| k < i)).and_then(|&k| rows[k].odo);
                    if let (false, Some(next_km)) = (held.is_empty(), next_km) {
                        let blanks =
                            (first..i).filter(|&k| is[k] == Is::Blank && rows[k].source == source).map(|k| &rows[k]);
                        let gap = Gap {
                            source,
                            from,
                            to: r.start,
                            next_km,
                            others: std::mem::take(&mut held),
                            blanks: blanks.collect(),
                        };
                        out.extend(in_gap(db, car, &gap, &levels, need)?);
                    }
                    held.clear();
                    from = from.max(r.end.saturating_add(1));
                    first = i + 1;
                }
                _ => {}
            }
        }
    }
    out.sort_by_key(|f| f.span);
    Ok(out)
}

/// The other car's rows of a gap, in runs that nothing of the car's own comes between, each with its states.
fn in_gap(db: &Db, car: CarId, g: &Gap<'_>, levels: &[(u64, f64)], need: usize) -> Result<Vec<Foreign>> {
    let Some(first) = g.others.first() else { return Ok(Vec::new()) };
    let mut states = crate::pipeline::all_rows::<StateRow>(db, car, g.from, g.to, Some(g.source))?;
    states.retain(|s| (g.from..g.to).contains(&s.span.start_ms));
    states.sort_by_key(|s| (s.span.start_ms, s.span.end_ms));
    let begin =
        if g.from > 0 { g.from } else { states.first().map_or(first.start, |s| s.span.start_ms.min(first.start)) };
    let samples = samples_of(db, car, g, begin)?;
    // the moments the car itself was read: no more than its next odometer
    let own: Vec<u64> =
        samples.iter().filter(|s| s.1.is_some_and(|km| km <= g.next_km + BACK_KM)).map(|s| s.0).collect();
    let own_in = |a: u64, z: u64| own.get(own.partition_point(|t| *t < a)).is_some_and(|t| *t <= z);
    let mut runs: Vec<Vec<&Row>> = vec![Vec::new()];
    // (a row the car itself was read in has a wrong odometer: it is the car's)
    let mut kept: Vec<&Row> = g.blanks.clone();
    for &r in &g.others {
        if own_in(r.start, r.end) {
            kept.push(r);
            runs.push(Vec::new());
            continue;
        }
        if runs.last().and_then(|run| run.last()).is_some_and(|last| own_in(last.end, r.start)) {
            runs.push(Vec::new());
        }
        if let Some(run) = runs.last_mut() {
            run.push(r);
        }
    }
    let mut out = Vec::new();
    for run in runs {
        out.extend(run_of(g, &run, &kept, &states, &samples, &own).filter(|_| {
            // (by the row the fewest readings speak against)
            run.iter().map(|r| against(r, levels)).min().is_some_and(|n| n >= need)
        }));
    }
    Ok(out)
}

/// The gap's samples of the source from `begin` on: when, and the odometer.
fn samples_of(db: &Db, car: CarId, g: &Gap<'_>, begin: u64) -> Result<Vec<(u64, Option<f64>)>> {
    let mut out = Vec::new();
    let mut a = begin;
    while a < g.to {
        let b = a.saturating_add(CHUNK_MS).min(g.to);
        let some = db.read_points::<Sample>(car, g.source, a, b)?;
        out.extend(some.iter().map(|s| (s.t_ms, reading(s.odometer_km))));
        a = b;
    }
    Ok(out)
}

/// A run of another car's rows with what goes with it, `None` when it may be the car's own after all. `kept`: rows of
/// the gap that stay; `own`: when the car itself was read.
fn run_of(
    g: &Gap<'_>,
    run: &[&Row],
    kept: &[&Row],
    states: &[StateRow],
    samples: &[(u64, Option<f64>)],
    own: &[u64],
) -> Option<Foreign> {
    let (first, last) = (run.first()?, run.last()?);
    let end = run.iter().map(|r| r.end).max()?;
    let charges = run.iter().filter(|r| r.charge).count();
    let drives = run.len() - charges;
    if charges == 0 && drives < SHORT_RUN {
        return None;
    }
    // what is the car's own, or may be, on either side: never reached
    let mut lo = g.from;
    let mut hi = g.to;
    if let Some(t) = own.partition_point(|t| *t < first.start).checked_sub(1).and_then(|k| own.get(k)) {
        lo = lo.max(t.saturating_add(1));
    }
    if let Some(&t) = own.get(own.partition_point(|t| *t <= end)) {
        hi = hi.min(t);
    }
    for r in kept {
        if r.start < first.start {
            lo = lo.max(r.end.saturating_add(1));
        } else if r.start > last.start {
            hi = hi.min(r.start);
        }
    }
    if lo > first.start || hi <= end {
        return None;
    }
    let theirs = |s: &&(u64, Option<f64>)| s.1.is_some_and(|km| km > g.next_km + WIDE_KM);
    if run.len() < SHORT_RUN {
        let read = |r: &&Row| samples.iter().filter(|s| (r.start..=r.end).contains(&s.0)).filter(theirs).count();
        let near = g.from > 0 || (lo > 0 && first.start - lo < NEAR_MS) || hi - end < NEAR_MS;
        if near && run.iter().map(read).sum::<usize>() < MIN_SAMPLES {
            return None;
        }
        if run.iter().any(|r| r.odo.is_some_and(|km| wrong_unit(km, g.next_km))) {
            return None;
        }
    } else if last.odo_end.is_some_and(|km| wrong_unit(km, g.next_km)) {
        // a whole file read in the wrong unit ends where the car's own readings go on
        return None;
    }
    // as far as the other car was read around them
    let read = || samples.iter().filter(move |s| (lo..hi).contains(&s.0)).filter(theirs).map(|s| s.0);
    let a = read().min().map_or(first.start, |t| t.min(first.start));
    let z = read().max().map_or(end, |t| t.max(end));
    Some(Foreign {
        source: g.source,
        span: with_states((a, z), (lo, hi), states, samples),
        drives,
        charges,
        first_odo_km: first.odo,
        last_odo_km: last.odo_end,
    })
}

/// The span `(a, z)` with the states that go with it, inside `(lo, hi)` (`hi` not in it): those that carry on from it
/// with no gap, up to one. Where they run into the car's own time with no gap, whose they are is not known: then only
/// a sleep that follows the other car's (nobody read the car until it woke) goes along.
fn with_states(
    (a, z): (u64, u64),
    (lo, hi): (u64, u64),
    states: &[StateRow],
    samples: &[(u64, Option<f64>)],
) -> (u64, u64) {
    let end_of = |s: &StateRow| s.span.end_ms.max(s.span.start_ms);
    // the one it begins in
    let mut from = states
        .iter()
        .filter(|s| (lo..a).contains(&s.span.start_ms) && end_of(s) > a)
        .map(|s| s.span.start_ms)
        .min()
        .unwrap_or(a);
    let mut back = from;
    let mut meets = None;
    for s in states.iter().rev().filter(|s| s.span.start_ms < from) {
        if end_of(s).saturating_add(STATE_GAP_MS) < back {
            meets = Some(false);
            break;
        }
        if s.span.start_ms < lo {
            meets = Some(true);
            break;
        }
        back = s.span.start_ms;
    }
    if !meets.unwrap_or(lo > 0 && back.saturating_sub(lo) <= STATE_GAP_MS) {
        from = back;
    }

    let mut reach =
        states.iter().filter(|s| (from..=z).contains(&s.span.start_ms)).map(end_of).max().map_or(z, |t| t.max(z));
    let mut next: Vec<&StateRow> = Vec::new();
    let mut meets = None;
    for s in states.iter().filter(|s| s.span.start_ms > z) {
        if s.span.start_ms > reach.saturating_add(STATE_GAP_MS) {
            meets = Some(false);
            break;
        }
        if s.span.start_ms >= hi || (s.span.state == State::Online && end_of(s) > hi) {
            meets = Some(true);
            break;
        }
        reach = reach.max(end_of(s));
        next.push(s);
    }
    if meets.unwrap_or(hi.saturating_sub(reach) <= STATE_GAP_MS) {
        next.truncate(next.iter().take_while(|s| s.span.state != State::Online).count());
    }
    let mut to = next.last().map_or(z, |s| s.span.start_ms);
    // (what was read in the last of them, for a day at most: a sleep goes on until the car is read again)
    let until = states.iter().filter(|s| (from..=to).contains(&s.span.start_ms)).map(end_of).max().unwrap_or(to);
    let until = until.min(to.saturating_add(NEAR_MS));
    let stays = states.iter().map(|s| s.span.start_ms).find(|t| *t > to).unwrap_or(u64::MAX).min(hi);
    to = samples.iter().map(|s| s.0).filter(|t| *t > to && *t <= until && *t < stays).max().unwrap_or(to);
    (from, to)
}

/// Whether [`set_aside`] has something to do for the car, or a move off it was cut off ([`rehome::finish_move`]).
pub fn anything(e: &Engine, car: CarId) -> Result<bool> {
    Ok(rehome::move_cut_off(e.db(), car)? || !foreign(e, car)?.is_empty())
}

/// What there is to do for a car ([`look`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Nothing,
    /// [`set_aside`] has something to do ([`anything`]).
    Found,
    /// Its history is being made again, or is about to be: to be looked at once that is done.
    Waits,
}

/// Whether a rebuild of the car is under way: a full one, a repair of its drives table, or one in place, whose mark
/// says so from before its first row goes.
pub fn under_rebuild(e: &Engine, car: CarId) -> Result<bool> {
    Ok(e.rebuild_holds(car)? || crate::records::rebuild_mark(e.db(), car)?.is_some())
}

/// Looks for rows of another car on `car`; nothing is changed. It waits while a rebuild of the car is under way or asked
/// for. Rows found wait for the other cars made again in place too: which of them the rows are of is told by theirs
/// ([`sure_car`]).
pub fn look(e: &Engine, car: CarId) -> Result<Look> {
    let waits = || Ok::<bool, crate::Error>(e.rebuild_holds(car)? || e.remade_in_place(car)?);
    if waits()? {
        return Ok(Look::Waits);
    }
    let found = anything(e, car)?;
    // (one that began while the rows were read: they may not have been all there)
    if waits()? {
        return Ok(Look::Waits);
    }
    if !found {
        return Ok(Look::Nothing);
    }
    for other in rehome::car_ids(e)?.into_iter().filter(|c| *c != car) {
        if e.remade_in_place(other)? {
            return Ok(Look::Waits);
        }
    }
    Ok(Look::Found)
}

/// Moves the car's rows that are another car's ([`foreign`]) to lots of their own, to wait for a car. Refused while the
/// car's TeslaFi rows are being dated again; once a rebuild of the car is under way ([`under_rebuild`]) no more are
/// moved, and the caller looks again later. The caller holds imports off, and asks for the car to be made again.
pub fn set_aside(e: &Engine, car: CarId) -> Result<Vec<Move>> {
    let _times = e.teslafi_utc_hold_off(car)?;
    let mut out = Vec::new();
    for f in foreign(e, car)? {
        e.stop_point()?;
        // (its rows may have been going while they were read; one only asked for has taken none yet, and the first move
        // here asks for one itself)
        if under_rebuild(e, car)? {
            break;
        }
        let how = HoldAs {
            from_car: Some(car),
            first_odo_km: f.first_odo_km,
            last_odo_km: f.last_odo_km,
            why: "odometer".into(),
            ..Default::default()
        };
        out.extend(rehome::move_rows(e, car, &Dest::Hold(how), f.source, &[f.span])?);
    }
    Ok(out)
}

/// The car the rows of a lot [`set_aside`] opened are surely of: the one the same rows were given before (the file was
/// read again: within that lot's time and odometer), else the one car with no drive or charge of its own in their time,
/// whose own last reading before them and first one after them have theirs in between and are no more than [`SURE_KM`]
/// apart. None while another car is being made again in place: its own readings may be away.
pub fn sure_car(e: &Engine, lot: &str) -> Result<Option<CarId>> {
    let db = e.db();
    let Some(h) = rehome::held(db, lot)?.filter(|h| h.status == "waiting" && h.import.is_none()) else {
        return Ok(None);
    };
    let (Some(from), Some(a), Some(z)) = (h.from_car, h.held.first_ms, h.held.last_ms) else { return Ok(None) };
    for o in rehome::held_all(db)?.into_iter().rev() {
        let same = o.status == "assigned" && o.import.is_none() && o.source == h.source && o.from_car == h.from_car;
        let over = o.held.first_ms.is_some_and(|t| t <= a) && o.held.last_ms.is_some_and(|t| t >= z);
        let reads = match (h.first_odo_km, h.last_odo_km, o.first_odo_km, o.last_odo_km) {
            (Some(lo), Some(hi), Some(first), Some(last)) => lo >= first - BACK_KM && hi <= last + BACK_KM,
            _ => false,
        };
        if let Some(to) = o.to_car.filter(|c| same && over && reads && *c != from)
            && db.car(to)?.is_some()
        {
            return Ok(Some(to));
        }
    }
    let (Some(lo), Some(hi)) = (h.first_odo_km, h.last_odo_km) else { return Ok(None) };
    let mut fits = Vec::new();
    for car in rehome::car_ids(e)?.into_iter().filter(|c| *c != from) {
        if surely(&rows_of(db, car)?, (a, z), (lo, hi)) {
            fits.push(car);
        }
        // (after the read: a rebuild's mark is there before its first row goes)
        if crate::records::rebuild_mark(db, car)?.is_some() || e.repair_running(car) {
            return Ok(None);
        }
    }
    Ok(if let [one] = fits[..] { Some(one) } else { None })
}

/// Whether rows from `a` to `z` that read `lo` to `hi` km are surely of the car with these rows ([`sure_car`]).
fn surely(rows: &[Row], (a, z): (u64, u64), (lo, hi): (f64, f64)) -> bool {
    if rows.iter().any(|r| r.start <= z && r.end >= a) {
        return false;
    }
    let own = own_series(rows);
    if own.len() < MIN_AGAINST {
        return false;
    }
    let k = own.partition_point(|&i| rows[i].start < a);
    let before = k.checked_sub(1).and_then(|k| own.get(k)).and_then(|&i| rows[i].odo_end);
    let after = own.get(k).and_then(|&i| rows[i].odo);
    let (Some(before), Some(after)) = (before, after) else { return false };
    lo >= before - BACK_KM && hi <= after + BACK_KM && after - before <= SURE_KM
}

/// Rows are about to be imported: what they bring is to be looked at, by the import's end or, cut off before, by the
/// next start. Whether every car was looked at before.
pub fn look_again(db: &Db) -> Result<bool> {
    let was = rehome::done_once(db, FOREIGN_ROWS)?;
    if was {
        db.kv().delete(crate::records::NS, &format!("rehome/{FOREIGN_ROWS}"))?;
    }
    Ok(was)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const H: u64 = 3_600_000;

    fn rows(odo: &[f64]) -> Vec<Row> {
        (0u64..)
            .zip(odo)
            .map(|(i, &km)| Row {
                charge: false,
                source: Source::Teslamate,
                start: i * 24 * H,
                end: i * 24 * H + H,
                odo: Some(km),
                odo_end: Some(km + 10.0),
            })
            .collect()
    }

    #[test]
    fn the_cars_own_series_leaves_out_what_does_not_fit_wherever_it_is() {
        // another car's before, a low and a high reading among its own
        let r = rows(&[80_000.0, 20_000.0, 20_010.0, 5.0, 20_020.0, 70_000.0, 20_030.0, 20_040.0]);
        assert_eq!(own_series(&r), [1, 2, 4, 6, 7]);
        // a rounding back is none
        assert_eq!(own_series(&rows(&[100.0, 99.5, 101.0])), [0, 1, 2]);
        assert!(own_series(&[]).is_empty());
    }

    #[test]
    fn only_later_readings_far_below_speak_against_a_row() {
        let r = rows(&[21_500.0, 20_000.0, 20_010.0, 20_020.0, 20_600.0, 60_000.0]);
        let levels = levels_of(&r, &own_series(&r));
        assert_eq!(levels.len(), 5);
        // (20,600 is less than 1,000 km below it, 60,000 above)
        assert_eq!(against(&r[0], &levels), 3);
        assert_eq!(against(&r[5], &levels), 0);
        // two inputs that saw the same drive speak once
        let mut twice = r.clone();
        twice.extend(r.iter().cloned());
        twice.sort_by_key(|r| (r.start, r.end));
        let levels = levels_of(&twice, &own_series(&twice));
        assert_eq!(against(&twice[0], &levels), 3);
    }

    #[test]
    fn a_reading_in_miles_or_with_a_digit_too_many_is_the_cars_own() {
        assert!(wrong_unit(32_187.0, 20_000.0) && wrong_unit(200_100.0, 20_000.0));
        assert!(!wrong_unit(36_000.0, 20_000.0) && !wrong_unit(36_000.0, 0.0));
    }

    #[test]
    fn rows_are_surely_of_a_car_only_between_two_near_readings_of_its_own() {
        let r = rows(&[30_000.0, 30_100.0, 30_200.0, 30_900.0, 31_000.0]);
        let gap = (2 * 24 * H + 2 * H, 2 * 24 * H + 3 * H);
        assert!(surely(&r, gap, (30_500.0, 30_500.0)));
        assert!(!surely(&r, gap, (31_500.0, 31_500.0)), "above the next");
        assert!(!surely(&r, gap, (30_100.0, 30_100.0)), "below the last");
        assert!(!surely(&r, (2 * 24 * H, 2 * 24 * H + H), (30_500.0, 30_500.0)), "a drive of its own then");
        assert!(!surely(&r, (90 * 24 * H, 90 * 24 * H + H), (31_050.0, 31_050.0)), "nothing after them");
        assert!(!surely(&rows(&[30_000.0, 30_100.0, 30_200.0, 60_000.0, 60_010.0]), gap, (40_000.0, 40_000.0)));
        assert!(!surely(&r[..4], gap, (30_500.0, 30_500.0)), "too few readings");
    }
}
