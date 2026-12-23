//! Where the car was at a logged charge that no input had a position for (SMO without a GPS fix, no API reading):
//! the place it stood at before and after, when it never moved between.
//!
//! - **When** ([`stood_at`]): the logged drive or charge before it and the one after it both have a position, at the
//!   same place ([`SAME_M`]), no drive between them, and the odometer read the same when the two were taken
//!   ([`SAME_KM`]): the reading of the fix itself, since a drive's last fix may be kilometres before its end (a tunnel,
//!   a garage). With any of these missing the charge stays without a position: a guess would give it a place and a cost.
//! - **What**: the position of before, with its own time and the odometer; nothing else of that moment is the charge's.
//! - **Undone**: a drive that a late log brings between that position and the charge takes it off again. The time of
//!   the position tells: a charge's own is never from before a drive.
//! - **Its cost** goes with it: a place's price notes the position from before the charge that it is by
//!   ([`records::CostEntry::stood`]), and is dropped once the charge has none, or one elsewhere, whatever wrote the
//!   charge since. A cost typed in is the owner's and stays.
//! - **Imported charges** ([`settle_imported`]) that came without a position get theirs the same way, by the rows shown
//!   around them; nothing an import brought is ever taken off.
//! - **The odometer** of a logged charge that has a position but no reading with it (none came in that one second) is
//!   filled the same way ([`odometers`]): the last reading before it, when the first one after it is the same
//!   ([`SAME_KM`]). Nothing else of the charge changes, and nothing marks it: an odometer never runs back, so the
//!   reading holds whatever drive a late log brings between the two.
//! - **Run** ([`settle`]) with the background pricing of charges ([`crate::place_costs`]), which then prices them: over
//!   every charge at the server's start, so those logged before are put right too, and over those a window just written
//!   tells of ([`Engine::stayed_soon`]). While a rebuild makes the car's rows again nothing is given or taken off: the
//!   run at its end does so, with every row back.

use crate::pipeline::all_rows;
use crate::query::QResult;
use crate::query::drives::{each, each_by};
use crate::query::system::Shown;
use crate::records::{self, CostEntry};
use crate::{Engine, Error, Result, costs};
use db::Query;
use model::{CarId, Charge, Drive, Position, Source};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Two positions this close (m) are one place: a fix in a garage is off by a good deal.
pub(crate) const SAME_M: f64 = 150.0;
/// Two odometer readings this close (km) are the same: an input may round its own, or read it a little before the car
/// stopped. A car that did move went no further than the one place ([`SAME_M`]), there and back.
const SAME_KM: f64 = 0.3;
/// How far before or after an imported stretch an imported charge may still get its position by what the stretch
/// brought (one further off gets it at the server's next start).
const IMPORT_NEAR_MS: u64 = 30 * records::DAY_MS;

/// A drive or a charge, as far as it says where the car was.
struct Seen<'a> {
    start_ms: u64,
    /// Where the car was when it began and when it ended.
    at: (Option<&'a Position>, Option<&'a Position>),
    /// A charge without a position of its own.
    blind: bool,
}

/// Whether the car drove off between a charge's position and the charge.
fn left_since(p: &Position, c: &Charge, drives: &[Drive]) -> bool {
    p.t_ms < c.start_ms && drives.iter().any(|d| d.start_ms > p.t_ms && d.start_ms < c.start_ms)
}

/// Whether a charge's position was taken during it: no other row has a say in it.
fn own(c: &Charge) -> bool {
    c.position.as_ref().is_some_and(|p| p.t_ms >= c.start_ms)
}

/// Whether no other row can say more of where the car was at a charge: [`own`], with the odometer.
fn whole(c: &Charge) -> bool {
    own(c) && c.position.as_ref().is_some_and(|p| p.odometer_km.is_some())
}

/// The odometer as a drive or a charge began and as it ended.
struct Reading {
    start_ms: u64,
    began: Option<f64>,
    ended: Option<f64>,
    /// The charge without a reading (its index) that is to get one.
    asked: Option<usize>,
}

/// Gives the charges that have a position without the odometer the last reading before them, when the first one after
/// them is the same. A drive's readings are those it began and ended with, so none lies between; one without them, or
/// only one side, says nothing. Answers the ids of the charges given one.
fn odometers(charges: &mut [Charge], drives: &[Drive]) -> HashSet<u64> {
    // (a position a drive left behind is none of the charge's any more)
    let holds = |c: &Charge| c.position.as_ref().filter(|p| !left_since(p, c, drives)).map(|p| p.odometer_km);
    if !charges.iter().any(|c| holds(c) == Some(None)) {
        return HashSet::new();
    }
    let mut rows: Vec<Reading> = drives
        .iter()
        .map(|d| Reading { start_ms: d.start_ms, began: d.start_odometer_km, ended: d.end_odometer_km, asked: None })
        .collect();
    for (i, c) in charges.iter().enumerate() {
        match holds(c) {
            Some(Some(km)) => {
                rows.push(Reading { start_ms: c.start_ms, began: Some(km), ended: Some(km), asked: None });
            }
            Some(None) => rows.push(Reading { start_ms: c.start_ms, began: None, ended: None, asked: Some(i) }),
            None => {}
        }
    }
    rows.sort_by_key(|x| x.start_ms);
    let mut before: HashMap<usize, f64> = HashMap::new();
    let mut last: Option<f64> = None;
    for &Reading { ended, asked, .. } in &rows {
        match asked {
            Some(i) => before.extend(last.map(|km| (i, km))),
            None => last = ended,
        }
    }
    let mut given = HashSet::new();
    let mut next: Option<f64> = None;
    for &Reading { began, asked, .. } in rows.iter().rev() {
        let Some(i) = asked else {
            next = began;
            continue;
        };
        let same = |a: &f64| next.is_some_and(|b| (b - a).abs() <= SAME_KM);
        let Some(km) = before.get(&i).copied().filter(same) else { continue };
        if let Some(c) = charges.get_mut(i)
            && let Some(p) = &mut c.position
        {
            p.odometer_km = Some(km);
            given.insert(c.id);
        }
    }
    given
}

/// The position of the car at the charge `rows[i]`, one without its own (see the module's notes).
fn stood_at(rows: &[Seen], i: usize) -> Option<Position> {
    let a = rows.get(..i)?.iter().rev().find(|x| !x.blind)?.at.1?;
    let b = rows.get(i + 1..)?.iter().find(|x| !x.blind)?.at.0?;
    between(a, b)
}

/// Where the car stood from the position `a` to the later `b`, when it never moved between them.
fn between(a: &Position, b: &Position) -> Option<Position> {
    let (from, to) = (a.odometer_km?, b.odometer_km?);
    let same = places::distance_m(a.lat, a.lon, b.lat, b.lon) <= SAME_M && (to - from).abs() <= SAME_KM;
    same.then(|| Position {
        t_ms: a.t_ms,
        lat: a.lat,
        lon: a.lon,
        elevation_m: a.elevation_m,
        odometer_km: Some(from),
        ..Position::default()
    })
}

/// The span of the rows that `[from, to)` may tell of: back to the last drive before it, or charge with a position and
/// odometer of its own, and on to the first after it. However long the car stood, every run finds the same rows.
fn reach(e: &Engine, car: CarId, from: u64, to: u64) -> Result<(u64, u64)> {
    let db = e.db();
    let live = |q: Query, limit: usize| Query { source: Some(Source::Live), ..q.limit(limit) };
    let mut a = 0;
    if from > 0 {
        let mut q = live(Query::between(0, from), 2);
        a = db.list::<Drive>(car, &q)?.items.iter().map(|d| d.start_ms).filter(|s| *s < from).max().unwrap_or(0);
        q.limit = 20;
        'pages: loop {
            let page = db.list::<Charge>(car, &q)?;
            for c in &page.items {
                if c.start_ms <= a || (c.start_ms < from && whole(c)) {
                    a = a.max(c.start_ms);
                    break 'pages;
                }
            }
            let Some(next) = page.next else { break };
            q.after = Some(next);
        }
    }
    let mut b = u64::MAX;
    if to < u64::MAX {
        // (the rows that go on into it come first)
        let mut q = live(Query::between(to, u64::MAX).oldest_first(), 5);
        loop {
            let page = db.list::<Drive>(car, &q)?;
            if let Some(d) = page.items.iter().find(|d| d.start_ms >= to) {
                b = d.start_ms;
                break;
            }
            let Some(next) = page.next else { break };
            q.after = Some(next);
        }
        let mut q = live(Query::between(to, u64::MAX).oldest_first(), 20);
        'pages: loop {
            let page = db.list::<Charge>(car, &q)?;
            for c in &page.items {
                if c.start_ms >= b || (c.start_ms >= to && whole(c)) {
                    b = b.min(c.start_ms);
                    break 'pages;
                }
            }
            let Some(next) = page.next else { break };
            q.after = Some(next);
        }
    }
    Ok((a, b.saturating_add(1)))
}

/// A logged charge to be stored again.
struct Due {
    charge: Charge,
    /// Its position is another, or its cost is that of another one: not the odometer alone.
    moved: bool,
}

/// The logged charges that `[from, to)` tells of and that change: with the position they get, or none any more, or the
/// odometer theirs lacks; or as they are, a cost kept of them being that of another position.
fn due(e: &Engine, car: CarId, from: u64, to: u64) -> Result<Vec<Due>> {
    // (while a rebuild makes the car's rows again, a drive or charge that is not there may only not be made yet: its end
    // asks for a run over the whole car)
    if records::rebuild_mark(e.db(), car)?.is_some() {
        return Ok(Vec::new());
    }
    let (from, to) = reach(e, car, from, to)?;
    let mut charges: Vec<Charge> = all_rows(e.db(), car, from, to, Some(Source::Live))?;
    // (most cars have none to look at: no drive is read then)
    let drives: Vec<Drive> =
        if charges.iter().all(whole) { Vec::new() } else { all_rows(e.db(), car, from, to, Some(Source::Live))? };
    // (first: a reading filled in lets the charge beside it be placed)
    let read = odometers(&mut charges, &drives);
    let mut rows: Vec<(Seen, Option<&Charge>)> = Vec::with_capacity(drives.len() + charges.len());
    for d in &drives {
        rows.push((Seen { start_ms: d.start_ms, at: (d.start.as_ref(), d.end.as_ref()), blind: false }, None));
    }
    for c in &charges {
        let p = c.position.as_ref().filter(|p| !left_since(p, c, &drives));
        rows.push((Seen { start_ms: c.start_ms, at: (p, p), blind: p.is_none() }, Some(c)));
    }
    rows.sort_by_key(|x| x.0.start_ms);
    let (seen, whose): (Vec<Seen>, Vec<Option<&Charge>>) = rows.into_iter().unzip();
    let mut out = Vec::new();
    let mut kept: (String, BTreeMap<u64, CostEntry>) = Default::default();
    for (i, c) in whose.into_iter().enumerate() {
        let Some(c) = c else { continue };
        let blind = seen.get(i).is_some_and(|x| x.blind);
        let position = if blind { stood_at(&seen, i) } else { c.position.clone() };
        let changed = position != c.position;
        let now = Charge { position, ..c.clone() };
        let month = records::month_of(c.start_ms);
        if kept.0 != month {
            kept = (month, records::costs(e.db(), car, c.start_ms)?);
        }
        let moved = changed || kept.1.get(&c.id).map_or(Ok(false), |k| costs::elsewhere(e, k, &now))?;
        if moved || read.contains(&c.id) {
            out.push(Due { charge: now, moved });
        }
    }
    Ok(out)
}

/// Gives the logged charges that `[from, to)` tells of and that have no position the one the car stood at, or theirs
/// the odometer it lacks, and takes a position off that no longer holds, with its cost. Answers the span of the charges
/// changed. The car must not be held.
pub(crate) fn settle(e: &Engine, car: CarId, from: u64, to: u64) -> Result<Option<(u64, u64)>> {
    if due(e, car, from, to)?.is_empty() {
        return Ok(None);
    }
    let l = e.car_lock(car);
    let Some(_held) = e.lock_live_with(car, &l, || !e.is_stopping()) else {
        return Err(Error::Other(crate::STOPPED_HERE.into()));
    };
    // (looked at again now that nothing else writes the car's rows)
    let changed = due(e, car, from, to)?;
    let places = e.places();
    let mut span: Option<(u64, u64)> = None;
    let mut rows = Vec::with_capacity(changed.len());
    for Due { charge: mut c, moved } in changed {
        if moved {
            c.place = c.position.as_ref().and_then(|p| places.place_at(p.lat, p.lon)).map(|p| p.id);
            if costs::drop_elsewhere(e, &c)? {
                c.cost = None;
            }
        }
        let (a, b) = span.unwrap_or((u64::MAX, 0));
        span = Some((a.min(c.start_ms), b.max(c.end_ms.max(c.start_ms) + 1)));
        rows.push(c);
    }
    e.db().upsert(car, &rows)?;
    Ok(span)
}

/// The first row shown that starts in `[a, b)`, newest or oldest, that `keep` takes (a few read at a time: it is near).
fn nearest<T: db::Item>(
    e: &Engine,
    car: CarId,
    (a, b): (u64, u64),
    shown: &Shown,
    newest_first: bool,
    keep: impl Fn(&T) -> bool,
) -> QResult<Option<T>> {
    let mut out = None;
    each_by::<T>(e, car, a, b, None, shown, newest_first, 8, |row| {
        out = Some(row).filter(&keep);
        Ok(out.is_none())
    })?;
    Ok(out)
}

/// The position of the car at an imported charge without one, by the rows shown before and after it, whichever import or
/// input they are of.
fn stood_at_import(e: &Engine, shown: &Shown, c: &Charge) -> QResult<Option<Position>> {
    let (car, at) = (c.car, c.start_ms);
    let placed = |x: &Charge| x.position.is_some();
    let d = nearest::<Drive>(e, car, (0, at), shown, true, |_| true)?;
    let from = d.as_ref().map_or(0, |d| d.start_ms);
    let a = match nearest::<Charge>(e, car, (from, at), shown, true, placed)? {
        Some(x) => x.position,
        None => d.and_then(|d| d.end),
    };
    // (a drive that went on into the charge says nothing of where it was)
    let Some(a) = a.filter(|p| p.t_ms <= at) else { return Ok(None) };
    let d = nearest::<Drive>(e, car, (at, u64::MAX), shown, false, |_| true)?;
    let to = d.as_ref().map_or(u64::MAX, |d| d.start_ms);
    let b = match nearest::<Charge>(e, car, (at, to), shown, false, placed)? {
        Some(x) => x.position,
        None => d.and_then(|d| d.start),
    };
    Ok(b.and_then(|b| between(&a, &b)))
}

/// Gives the imported charges shown from shortly before `from` to shortly after `to` that came without a position the
/// one the car stood at. Only that: a position an import brought is never taken off, nor is a cost. A charge read again
/// without its position gets it again with the run after the import. Answers the span of the charges changed. The car
/// must not be held.
pub(crate) fn settle_imported(e: &Engine, car: CarId, from: u64, to: u64) -> QResult<Option<(u64, u64)>> {
    // (as [`due`]: a logged drive between may only not be made again yet)
    if records::rebuild_mark(e.db(), car)?.is_some() {
        return Ok(None);
    }
    let shown = Shown::new(e, car, None)?;
    let mut blind: Vec<Charge> = Vec::new();
    let (a, b) = (from.saturating_sub(IMPORT_NEAR_MS), to.saturating_add(IMPORT_NEAR_MS));
    each::<Charge>(e, car, a, b, None, &shown, false, |c| {
        if c.source.is_imported() && c.position.is_none() {
            blind.push(c);
        }
        Ok(!e.is_stopping())
    })?;
    let mut given: HashMap<u64, (u64, Position)> = HashMap::new();
    for c in &blind {
        if e.is_stopping() {
            return Err(Error::Other(crate::STOPPED_HERE.into()).into());
        }
        if let Some(p) = stood_at_import(e, &shown, c)? {
            given.insert(c.id, (c.start_ms, p));
        }
    }
    if given.is_empty() {
        return Ok(None);
    }
    let l = e.car_lock(car);
    let Some(_held) = e.lock_live_with(car, &l, || !e.is_stopping()) else {
        return Err(Error::Other(crate::STOPPED_HERE.into()).into());
    };
    let places = e.places();
    // (an import writes its rows without holding the car: only the row as it is stored at the write is changed, still
    // without one, and one an import took away meanwhile does not come back)
    let ids: Vec<u64> = given.keys().copied().collect();
    let rows = e.db().change::<Charge>(car, &ids, |c| {
        let (start_ms, p) = given.get(&c.id)?;
        (c.position.is_none() && c.start_ms == *start_ms).then(|| Charge {
            place: places.place_at(p.lat, p.lon).map(|x| x.id),
            position: Some(p.clone()),
            ..c.clone()
        })
    })?;
    let from = rows.iter().map(|c| c.start_ms).min();
    Ok(from.zip(rows.iter().map(|c| c.end_ms.max(c.start_ms) + 1).max()))
}

impl Engine {
    /// Queues [`settle`], and the pricing after it, where the window `[from, to)` just written lets a charge have a
    /// position or its odometer, or takes a position off; and where it meets a charge no input logged that has a typed
    /// cost: what came may be that charge ([`crate::query::not_logged::hand_over`]).
    pub(crate) fn stayed_soon(&self, car: CarId, from: u64, to: u64) -> Result<()> {
        for Due { charge: c, .. } in due(self, car, from, to)? {
            self.place_costs_in(car, c.start_ms, c.start_ms + 1);
        }
        for (a, b) in crate::query::not_logged::typed_windows(self.db(), car, from, to)? {
            self.place_costs_in(car, a, b);
        }
        Ok(())
    }
}
