//! TeslaFi imports an older server read as UTC, dated again where the car was, once, by itself.
//!
//! TeslaFi writes local wall time without a zone. Until the import read a car with no zone of its own where its rows
//! were ([`import::teslafi::Options::zone_at`]), a TeslaFi file imported into a new car (or a car with no zone set and
//! no position yet) on a server whose default zone was still UTC was read as UTC: everything it stored (drives,
//! charges, states, updates, positions, charge curves) is hours early (5 h in Central daylight time, 6 h in standard
//! time), so a Supercharger invoice (right times) finds no charge within its slack. No one has to import again:
//! [`Engine::teslafi_utc_repair`], run at each start (the web's start-up pass, after the import's own checks), dates
//! those stretches again in place, once.
//!
//! **Which stretches.** Each stretch of a car's time a TeslaFi file brought ([`import::teslafi::Piece`]) keeps the
//! zone it was read in; one read by an older server keeps no word of where that zone came from (`zone_from`). A
//! stretch is dated again only when it was read in a zone that reads as UTC ([`crate::rezone::same_zone`]), by an
//! older server (no `zone_from`), on a car whose owner did not set UTC (its own zone). What an import's start said
//! is no sign of a choice: the import page always sent the zone its check read, which on such a server was the
//! default, UTC. Each stretch is read again in the zone the car was really in when it is known and is not UTC: the
//! owner's zone of the car, else the zone most of the stretch's days were in (each day's first position: a trip away
//! at a month's start never decides it, TeslaFi writing a month in its account's zone; the positions are right where
//! the times are not; looked up in the boundaries built in, never sent anywhere), else that of the nearest stretch
//! with a position, else the zone of the car's newest position. A stretch none of these tell (or that was in a zone
//! reading as UTC) is left as it is, and said. In the hour the clocks go back the stored times can't tell the two
//! passes apart: each is read with the first offset.
//!
//! **How.** Each time stored in those stretches is read as the local time it was in UTC and read again in its
//! stretch's zone ([`crate::rezone::redate`]: across a change of daylight saving time each keeps its own offset), a
//! time outside them never moves (a drive joined over a month's end with a stretch read right keeps the end it has).
//! The rows get the ids a run in the right zone gives them (a TeslaFi row's id is its start in seconds: a later import
//! joining a drive over a month's end finds it), with what the owner entered on them (a drive's purpose and note, a
//! charge's cost, a cost kept before a typed one, a charge kept without a cost), as they are when the stretch is taken
//! off (one entered while the others were kept goes with its row): a cost moves to the month its charge now starts
//! in. The stretches in the car's import state are dated again with them (their edges too: a later month
//! joins on), and say `zone_from: repair`; the rest of the state (TeslaMate's marks, other stretches) is kept as it is
//! then. What is built from them (days, the timeline, the drives and charges lists) is built again over the old times
//! and the new (asked for again at each start until a rebuild of it ended done); an invoice is matched when it is
//! read, so it finds its charge once the rows moved. Only rows of the `teslafi` source are read or written: live rows
//! and TeslaMate's never move.
//!
//! **Crash-safe and once.** The repair of a car is a job kept in the db (`car/<id>/teslafi-utc-repair`), in three
//! steps over all its stretches: every stretch's rows as they were are kept in the job first
//! (`car/<id>/teslafi-utc-repair/part/<n>`, a [`crate::rehome::Bundle`] each), then all are taken off, then all are
//! written dated again, each stretch's step noted. Nothing is written dated again before every stretch was read and
//! taken off, so a row moved never lands among rows not moved yet, whichever way each stretch moves (in a zone at UTC
//! in winter and an hour on in summer, some do not move at all). A step done again after a crash (or an error) comes
//! out the same, never moved twice. A job a restart cut off is carried on at the next pass. Once done, it is noted
//! (`car/<id>/teslafi-utc-repaired`) and the pass is marked done for the server (`rehome/teslafi-utc-v1`): a later
//! pass carries on only jobs cut off. A car a full rebuild, a rebuild by day or a repair of its drives table holds is
//! left to a later pass (the web tries again every few minutes, and each start does), and the pass is not marked done
//! until it is done. A stop ends a job between two stretches. While a pass runs, or a car's job is stored, nothing
//! else writes the car's TeslaFi rows or its import state: the web refuses an import, a held lot given to the car, a
//! repair of its drives table and an owner's entry on its TeslaFi rows ([`Engine::teslafi_utc_busy`]); a held lot is
//! refused here too, a full rebuild waits ([`Engine::rezone_pending`]), and the local TeslaMate catch-up waits for the
//! pass, and is refused while a job of one of its cars is stored.

use crate::importer::{import_state, imported_id_of, put_import_state};
use crate::records::{self, NS};
use crate::rehome::{self, Bundle};
use crate::rezone::{redate, same_zone};
use crate::{Engine, Error, Event, Result, lock, now_ms};
use chrono_tz::Tz;
use import::ImportState;
use model::{CarId, Sample, Source};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const DAY_MS: u64 = 86_400_000;
/// How far before a stretch a row is looked for that ends in it (a drive or state joined over a month's end).
const LOOK_BACK_MS: u64 = 2 * DAY_MS;
/// How near a stretch read right ends to the start of one read as UTC after it, for its end to have been cut there.
const GAP_SLACK_MS: u64 = 30 * 60_000;
/// The pass marked done for the server ([`rehome::done_once`]).
const MARK: &str = "teslafi-utc-v1";
const SRC: Source = Source::Teslafi;
/// Why a write of a car's TeslaFi rows is refused while they are being dated again ([`Engine::teslafi_utc_busy`]).
pub const TESLAFI_UTC_BUSY: &str = "The server is correcting the times of TeslaFi rows an older version read as \
                                    UTC: try again once it is done.";

fn job_key(car: CarId) -> String {
    format!("car/{car}/teslafi-utc-repair")
}

fn part_key(car: CarId, n: u32) -> String {
    format!("car/{car}/teslafi-utc-repair/part/{n}")
}

fn done_key(car: CarId) -> String {
    format!("car/{car}/teslafi-utc-repaired")
}

/// What a car's repair did, as noted when it is done.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UtcRepaired {
    pub car: CarId,
    /// The zone the stretches were read in (`UTC`, or a name for it).
    pub from: String,
    /// The zone they are read in now (the zones, `, ` between them, when the stretches were in several).
    pub to: String,
    /// Each stretch dated again as it was (first and last poll, ms) and the zone it is read in now.
    #[serde(default)]
    pub zones: Vec<(u64, u64, String)>,
    /// What told it: `owner` (the car's zone the owner set), `position` (where the stretches' positions are) or
    /// `car` (the car's newest position).
    pub zone_from: String,
    /// `shifted`: each time dated again in place.
    pub how: String,
    /// Stretches (TeslaFi files' months) dated again.
    pub pieces: u64,
    pub drives: u64,
    pub charges: u64,
    pub states: u64,
    pub updates: u64,
    pub positions: u64,
    pub charge_points: u64,
    /// Purposes, notes and costs the owner (or the import) had put on the rows, gone with them.
    pub owner_entries: u64,
    /// What the stretches spanned before and after (ms).
    pub old_from_ms: u64,
    pub old_to_ms: u64,
    pub new_from_ms: u64,
    pub new_to_ms: u64,
    pub at_ms: u64,
    /// What follows (the audit entry, the import's report) was done by the caller
    /// ([`Engine::teslafi_utc_followed_up`]).
    #[serde(default)]
    pub followed_up: bool,
    /// Times (ms, as they are now) a month read right just before a stretch read as UTC may lack rows in: the older
    /// server cut that month off (or replaced its rows) where the stretch read as UTC began, hours before it really
    /// did. Importing that month again brings them back.
    #[serde(default)]
    pub gaps: Vec<(u64, u64)>,
    /// What is built from the rows is still to be built again: asked for again at each start until a rebuild of it
    /// ended done (a crash before that leaves it).
    #[serde(default)]
    pub rebuild_owed: bool,
}

impl UtcRepaired {
    /// The zone a stretch overlapping `[a, b]` is read in now (the first such), else [`UtcRepaired::to`].
    pub fn zone_over(&self, a: u64, b: u64) -> &str {
        self.zones.iter().find(|z| z.0 <= b && z.1 >= a).map_or(self.to.as_str(), |z| z.2.as_str())
    }

    /// A time as the repair dated it again: one in a stretch it dated (as it was before), read again in that
    /// stretch's zone; any other as it is.
    pub fn redate(&self, t: u64) -> u64 {
        let windows: Vec<(u64, u64)> = self.zones.iter().map(|z| (z.0, z.1)).collect();
        match window_of(&windows, t) {
            Some(k) => redate(t, Tz::UTC, crate::tz::zone(&self.zones[k].2), None),
            None => t,
        }
    }

    /// A TeslaFi drive of `car` as the older server read it (read again from its kept file in the zone that server
    /// read it in), as the repair dated it again: its times, and the id a run in the right zone gives it.
    pub fn redate_drive(&self, car: CarId, d: &mut model::Drive) {
        let f = |t: u64| self.redate(t);
        let a = f(d.start_ms);
        d.end_ms = f(d.end_ms).max(a);
        d.start_ms = a;
        for p in [&mut d.start, &mut d.end].into_iter().flatten() {
            p.t_ms = f(p.t_ms);
        }
        d.id = new_id(car, d.id, &f);
    }
}

/// What a pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UtcPass {
    /// Cars repaired now (a job cut off before, carried on, too).
    pub repaired: Vec<UtcRepaired>,
    /// Cars with stretches read as UTC left as they are, with why.
    pub left: Vec<(CarId, String)>,
    /// Cars left to the next start (a rebuild holds them, or the server is stopping).
    pub deferred: Vec<CarId>,
    /// Cars whose repair failed part way, with why (carried on at the next pass).
    pub failed: Vec<(CarId, String)>,
}

/// The repair a car needs.
enum Plan {
    Nothing,
    /// Stretches read as UTC it can't have dated again, with why.
    Left(String),
    Job(Box<Job>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Step {
    /// Each stretch's rows as they were kept in the job's parts.
    Keep,
    /// Each taken off.
    Clear,
    /// Each written dated again.
    Write,
    /// The car's import state dated again ([`Job::state`]), then noted done.
    State,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Job {
    zone_from: String,
    /// The stretches read as UTC to date again (inclusive, sorted, as they were), and the zone each is read in now.
    windows: Vec<(u64, u64)>,
    zones: Vec<String>,
    step: Step,
    /// The stretch the step is at (or next).
    next: usize,
    /// The parts each stretch kept, in order: its first part's number and how many.
    parts: Vec<(u32, u32)>,
    /// The highest part number written plus one (all deleted at the end).
    parts_max: u32,
    /// Charges of each stretch kept without a cost ([`crate::costs::kept_none`]).
    kept_none: Vec<Vec<u64>>,
    /// The stretches (from the first) whose kept parts took the owner's entries as they are just before the stretch
    /// is taken off: a purpose, note or cost entered while the others were kept goes with its row.
    #[serde(default)]
    fresh: usize,
    /// The car's import state dated again, once the rows are (written as it is again after a crash).
    #[serde(default)]
    state: Option<ImportState>,
    done: UtcRepaired,
}

impl Job {
    /// The function dating a time again: a time in a stretch read as UTC, read again in that stretch's zone.
    fn f(&self) -> impl Fn(u64) -> u64 + '_ {
        let zones: Vec<Tz> = self.zones.iter().map(|z| crate::tz::zone(z)).collect();
        move |t| match window_of(&self.windows, t) {
            Some(k) => redate(t, Tz::UTC, zones[k], None),
            None => t,
        }
    }

    /// The parts stretch `i` kept.
    fn parts_of(&self, e: &Engine, car: CarId, i: usize) -> Result<Vec<Bundle>> {
        let (first, n) = self.parts.get(i).copied().unwrap_or((0, 0));
        let mut out = Vec::new();
        for k in first..first + n {
            match records::get::<Bundle>(&e.inner.db, NS, &part_key(car, k))? {
                Some(p) => out.push(p),
                None => return Err(Error::Damaged(format!("car {car}: a part of its TeslaFi repair is gone"))),
            }
        }
        Ok(out)
    }
}

/// The stretch `t` is in.
fn window_of(w: &[(u64, u64)], t: u64) -> Option<usize> {
    let k = w.partition_point(|x| x.1 < t);
    w.get(k).is_some_and(|x| x.0 <= t).then_some(k)
}

fn in_windows(w: &[(u64, u64)], t: u64) -> bool {
    window_of(w, t).is_some()
}

/// Whether a stretch was read as UTC by an older server.
fn read_as_utc(p: &import::teslafi::Piece) -> bool {
    p.zone_from.is_none() && p.zone.as_deref().and_then(|z| z.parse::<Tz>().ok()).is_some_and(|z| same_zone(z, Tz::UTC))
}

fn utc_like(z: &str) -> bool {
    z.parse::<Tz>().is_ok_and(|z| same_zone(z, Tz::UTC))
}

/// An imported row's id with its import id (a start in seconds) dated again.
fn new_id(car: CarId, old: u64, f: &dyn Fn(u64) -> u64) -> u64 {
    let secs = old & 0xFF_FFFF_FFFF;
    let t = f(secs.saturating_mul(1000)) / 1000;
    imported_id_of(SRC, car, i64::try_from(t).unwrap_or(0))
}

/// The bundle dated again: every time through `f`, every id with it.
fn dated(car: CarId, b: &Bundle, f: &dyn Fn(u64) -> u64) -> Bundle {
    let pos = |p: &mut Option<model::Position>| {
        if let Some(p) = p {
            p.t_ms = f(p.t_ms);
        }
    };
    let span = |a: u64, z: u64| {
        let a2 = f(a);
        (a2, f(z).max(a2))
    };
    let mut n = b.clone();
    for d in &mut n.drives {
        (d.start_ms, d.end_ms) = span(d.start_ms, d.end_ms);
        pos(&mut d.start);
        pos(&mut d.end);
        d.id = new_id(car, d.id, f);
    }
    for c in &mut n.charges {
        (c.start_ms, c.end_ms) = span(c.start_ms, c.end_ms);
        pos(&mut c.position);
        c.id = new_id(car, c.id, f);
    }
    for s in &mut n.states {
        (s.span.start_ms, s.span.end_ms) = span(s.span.start_ms, s.span.end_ms);
        s.id = new_id(car, s.id, f);
    }
    for u in &mut n.updates {
        u.update.start_ms = f(u.update.start_ms);
        u.update.end_ms = u.update.end_ms.map(|e| f(e).max(u.update.start_ms));
        u.id = new_id(car, u.id, f);
    }
    for p in &mut n.samples {
        p.t_ms = f(p.t_ms);
    }
    for p in &mut n.points {
        p.t_ms = f(p.t_ms);
    }
    // a place's price was the one at the old time: the charge gets that of its new time once it is moved
    n.costs.retain(|(_, start, cost)| cost.source != "tariff" || f(*start) == *start);
    for (id, start, cost) in &mut n.costs {
        *id = new_id(car, *id, f);
        *start = f(*start);
        if let Some(of) = &mut cost.of {
            of.end_ms = f(of.end_ms);
        }
    }
    for (id, _) in &mut n.costs_before {
        *id = new_id(car, *id, f);
    }
    for (id, start, _) in &mut n.purposes {
        *id = new_id(car, *id, f);
        *start = f(*start);
    }
    for t in &mut n.charger_types {
        (t.start_ms, t.end_ms) = span(t.start_ms, t.end_ms);
    }
    for t in &mut n.not_logged_costs {
        (t.from_ms, t.to_ms) = span(t.from_ms, t.to_ms);
    }
    crate::offers::dated(&mut n.update_offers, f);
    n.spans = n.spans.iter().map(|&(a, z)| span(a, z)).collect();
    n
}

/// The car's import state as it is now dated again: the stretches dated again in their zones (`zone_from: repair`),
/// every edge and update id with them; everything else (TeslaMate's marks, stretches read right) kept.
fn state_dated(s: &ImportState, job: &Job, f: &dyn Fn(u64) -> u64) -> ImportState {
    let mut s = s.clone();
    let Some(tf) = s.teslafi.as_mut() else { return s };
    for p in &mut tf.pieces {
        let zone = window_of(&job.windows, p.first_ms).filter(|_| read_as_utc(p)).map(|k| job.zones[k].clone());
        p.first_ms = f(p.first_ms);
        p.last_ms = f(p.last_ms).max(p.first_ms);
        for v in [&mut p.first_version, &mut p.last_version].into_iter().flatten() {
            v.0 = f(v.0);
        }
        for e in &mut p.edges {
            e.seg.redate(f);
            e.until_ms = e.until_ms.map(f);
        }
        if let Some(z) = zone {
            p.zone = Some(z);
            p.zone_from = Some("repair".into());
        }
    }
    tf.pieces.sort_by_key(|p| p.first_ms);
    for id in &mut tf.updates {
        let t = u64::try_from(*id).unwrap_or(0).saturating_mul(1000);
        *id = i64::try_from(f(t) / 1000).unwrap_or(*id);
    }
    s
}

fn row_touches(w: (u64, u64), all: &[(u64, u64)], a: u64, z: u64) -> bool {
    let inside = |t: u64| (w.0..=w.1).contains(&t);
    // a row is the stretch's when it starts in it, or ends in it having started outside every stretch moved
    inside(a) || (inside(z) && !in_windows(all, a))
}

/// Each stretch's zone from those known (`None`: no position in it): the nearest earlier stretch's, else the nearest
/// later's. `None` when no stretch has one.
fn fill_zones(found: &[Option<String>]) -> Option<Vec<String>> {
    let mut out: Vec<Option<String>> = found.to_vec();
    let mut last = None;
    for z in &mut out {
        if z.is_some() {
            last.clone_from(z);
        } else {
            z.clone_from(&last);
        }
    }
    let mut next = None;
    for z in out.iter_mut().rev() {
        if z.is_some() {
            next.clone_from(z);
        } else {
            z.clone_from(&next);
        }
    }
    out.into_iter().collect()
}

impl Engine {
    /// Makes a TeslaFi repair fail after `writes` more of its writes, as a kill or an error there would (tests only).
    #[doc(hidden)]
    pub fn teslafi_utc_fail_after(&self, writes: Option<u64>) {
        self.inner.teslafi_utc_fail.store(writes.unwrap_or(u64::MAX), std::sync::atomic::Ordering::SeqCst);
    }

    fn teslafi_utc_wrote(&self) -> Result<()> {
        use std::sync::atomic::Ordering;
        match self.inner.teslafi_utc_fail.load(Ordering::SeqCst) {
            u64::MAX => Ok(()),
            0 => {
                self.inner.teslafi_utc_fail.store(u64::MAX, Ordering::SeqCst);
                Err(Error::Other("a made-up failure in the middle of a TeslaFi repair".into()))
            }
            n => {
                self.inner.teslafi_utc_fail.store(n - 1, Ordering::SeqCst);
                Ok(())
            }
        }
    }

    /// Tests: the car's TeslaFi stretches as an older server kept them (no word of where their zone came from).
    #[doc(hidden)]
    pub fn teslafi_as_older_server_for_tests(&self, car: CarId) -> Result<()> {
        let Some(mut s) = import_state(&self.inner.db, car)? else { return Ok(()) };
        for p in s.teslafi.iter_mut().flat_map(|t| t.pieces.iter_mut()) {
            p.zone_from = None;
        }
        records::put(&self.inner.db, NS, &format!("car/{car}/import"), &s)
    }

    /// Tests: the pass not marked done (as on a server updated from an older version, whose data an older server
    /// wrote).
    #[doc(hidden)]
    pub fn teslafi_utc_pass_again_for_tests(&self) -> Result<()> {
        self.inner.db.kv().delete(NS, &format!("rehome/{MARK}"))?;
        Ok(())
    }

    /// The repairs done (see the module docs), each car's.
    pub fn teslafi_utc_repaired(&self) -> Result<Vec<UtcRepaired>> {
        let mut out = Vec::new();
        for car in rehome::car_ids(self)? {
            if let Some(d) = records::get::<UtcRepaired>(&self.inner.db, NS, &done_key(car))? {
                out.push(d);
            }
        }
        Ok(out)
    }

    /// The car's repair, when one was done.
    pub fn teslafi_utc_done(&self, car: CarId) -> Result<Option<UtcRepaired>> {
        records::get::<UtcRepaired>(&self.inner.db, NS, &done_key(car))
    }

    /// What follows a car's repair (its audit entry, its import's report) was done.
    pub fn teslafi_utc_followed_up(&self, car: CarId) -> Result<()> {
        let key = done_key(car);
        if let Some(mut d) = records::get::<UtcRepaired>(&self.inner.db, NS, &key)? {
            d.followed_up = true;
            records::put(&self.inner.db, NS, &key, &d)?;
        }
        Ok(())
    }

    /// Whether a car's repair is under way (cut off, to be carried on): no import may start for it meanwhile (it
    /// would write the rows and the import state the repair is moving).
    pub fn teslafi_utc_pending(&self, car: CarId) -> bool {
        // (a job that can't be read counts as one: nothing starts beside it)
        !matches!(self.inner.db.kv().get(NS, &job_key(car)), Ok(None))
    }

    /// Whether TeslaFi rows of `car` must not be written now: a pass runs ([`Engine::teslafi_utc_repair`]), or the
    /// car's repair is stored. Nothing that writes them (a held lot given to the car, a repair of its drives table,
    /// a purpose or cost on one of them) is done meanwhile.
    pub fn teslafi_utc_busy(&self, car: CarId) -> bool {
        self.teslafi_utc_running() || self.teslafi_utc_pending(car)
    }

    /// Whether a pass ([`Engine::teslafi_utc_repair`]) runs now (or waits to).
    pub fn teslafi_utc_running(&self) -> bool {
        self.inner.teslafi_utc_on.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Holds the pass off while the caller writes TeslaFi rows of `car` (the pass waits for the caller), or refuses
    /// when one runs or the car's repair is stored ([`Engine::teslafi_utc_busy`]). Waits only for what else holds the
    /// pass's lock (a local TeslaMate catch-up), never for a pass: one says so before it waits
    /// for the lock.
    pub(crate) fn teslafi_utc_hold_off(&self, car: CarId) -> Result<std::sync::MutexGuard<'_, ()>> {
        let busy = || Error::Other(TESLAFI_UTC_BUSY.into());
        let g = loop {
            if self.teslafi_utc_running() {
                return Err(busy());
            }
            match self.inner.teslafi_utc_pass.try_lock() {
                Ok(g) => break g,
                Err(std::sync::TryLockError::Poisoned(p)) => break p.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        };
        if self.teslafi_utc_running() || self.teslafi_utc_pending(car) {
            return Err(busy());
        }
        Ok(g)
    }

    /// The pass's lock, waited for (a writer of the cars' import states that must not run beside a pass: the local
    /// TeslaMate catch-up).
    pub(crate) fn teslafi_utc_wait(&self) -> std::sync::MutexGuard<'_, ()> {
        lock(&self.inner.teslafi_utc_pass)
    }

    /// Asks for the rebuild of what is built from a car's repaired rows ([`UtcRepaired::rebuild_owed`]), and notes it
    /// done once a rebuild of it ended done.
    fn teslafi_utc_rebuild(&self, done: &UtcRepaired) {
        let car = done.car;
        let lo = done.old_from_ms.min(if done.new_from_ms == 0 { done.old_from_ms } else { done.new_from_ms });
        let hi = done.old_to_ms.max(done.new_to_ms);
        let (a, z) = (lo.saturating_sub(DAY_MS), hi.saturating_add(DAY_MS));
        let Ok(h) = self.handle() else { return };
        // (once a process: a pass tried again asks for no second rebuild beside the first)
        if !lock(&self.inner.teslafi_utc_asked).insert(car) {
            return;
        }
        let again = move |e: &Engine| {
            lock(&e.inner.teslafi_utc_asked).remove(&car);
        };
        let job = match self.rebuild_because(
            crate::jobs::Scope { car: Some(car), from_ms: Some(a), to_ms: Some(z) },
            crate::jobs::What::WHOLE,
            crate::versions::Cause::import_rezoned(),
            false,
        ) {
            Ok(j) => j.id,
            Err(x) => {
                again(self);
                tracing::warn!(car, error = %x, "rebuild after TeslaFi rows were dated again (asked again later)");
                return;
            }
        };
        let e = self.clone();
        Engine::background_no_writes(&h, "engine-teslafi-utc-rebuilt", move || {
            loop {
                if e.is_stopping() {
                    return;
                }
                match e.job(job).map(|j| j.status) {
                    Some(crate::jobs::JobStatus::Running) => std::thread::sleep(std::time::Duration::from_millis(500)),
                    Some(crate::jobs::JobStatus::Done) => break,
                    // (failed or cancelled: asked again by a later pass, or at the next start)
                    _ => {
                        again(&e);
                        return;
                    }
                }
            }
            let Some(_writer) = e.writer() else { return };
            let key = done_key(car);
            if let Ok(Some(mut d)) = records::get::<UtcRepaired>(&e.inner.db, NS, &key)
                && d.rebuild_owed
            {
                d.rebuild_owed = false;
                if let Err(x) = records::put(&e.inner.db, NS, &key, &d) {
                    tracing::warn!(car, error = %x, "noting the rebuild after a TeslaFi repair done");
                }
            }
        });
    }

    /// Whether a pass ([`Engine::teslafi_utc_repair`]) has a car to look at: a repair cut off, or, until the pass was
    /// done once, a stretch an older server read as UTC. Without one a pass only notes itself done, and an import may
    /// run beside it (the stretches it writes say where their zone came from).
    pub fn teslafi_utc_needed(&self) -> Result<bool> {
        let db = &self.inner.db;
        let planning = !rehome::done_once(db, MARK)?;
        for car in rehome::car_ids(self)? {
            if self.teslafi_utc_pending(car) {
                return Ok(true);
            }
            if planning
                && let Some(s) = import_state(db, car)?
                && s.teslafi.iter().flat_map(|t| t.pieces.iter()).any(read_as_utc)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Dates again the TeslaFi stretches an older server read as UTC (see the module docs): carries on the repairs a
    /// restart cut off, and, until the pass was done once for the server, plans and does the others. Refused once the
    /// engine is stopping (the next start does it).
    pub fn teslafi_utc_repair(&self) -> Result<UtcPass> {
        // (said before the lock is waited for: a writer of TeslaFi rows that would wait for it refuses instead)
        struct On<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for On<'_> {
            fn drop(&mut self) {
                self.0.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
        self.inner.teslafi_utc_on.store(true, std::sync::atomic::Ordering::SeqCst);
        let _on = On(&self.inner.teslafi_utc_on);
        let _one = lock(&self.inner.teslafi_utc_pass);
        let Some(_writer) = self.writer() else { return Err(Error::Other(crate::STOPPED_HERE.into())) };
        let db = &self.inner.db;
        let planning = !rehome::done_once(db, MARK)?;
        let mut pass = UtcPass::default();
        for car in rehome::car_ids(self)? {
            // a rebuild a crash cut off before it ended done, asked for again
            if !self.is_stopping()
                && !self.teslafi_utc_pending(car)
                && let Some(d) = records::get::<UtcRepaired>(db, NS, &done_key(car))?
                && d.rebuild_owed
            {
                self.teslafi_utc_rebuild(&d);
            }
            if self.is_stopping() {
                pass.deferred.push(car);
                continue;
            }
            let job = match records::get::<Job>(db, NS, &job_key(car))? {
                Some(j) => Some(j),
                None if planning => {
                    if self.rebuild_holds(car)? {
                        pass.deferred.push(car);
                        continue;
                    }
                    match self.teslafi_utc_plan(car)? {
                        Plan::Job(j) => Some(*j),
                        Plan::Nothing => None,
                        Plan::Left(why) => {
                            tracing::info!(car, why = %why, "TeslaFi stretches read as UTC left as they are");
                            pass.left.push((car, why));
                            None
                        }
                    }
                }
                None => None,
            };
            let Some(job) = job else { continue };
            if self.rebuild_holds(car)? {
                // (its job is carried on at the next start)
                pass.deferred.push(car);
                continue;
            }
            match self.teslafi_utc_run(car, job) {
                Ok(done) => pass.repaired.push(done),
                Err(_) if self.is_stopping() => pass.deferred.push(car),
                // (its job stays stored: carried on at the next pass; the pass is not noted done meanwhile)
                Err(e) => {
                    tracing::warn!(car, error = %e, "dating TeslaFi rows read as UTC again");
                    pass.failed.push((car, e.to_string()));
                }
            }
        }
        if planning && pass.deferred.is_empty() && pass.failed.is_empty() && !self.is_stopping() {
            rehome::mark_done(db, MARK)?;
        }
        Ok(pass)
    }

    /// A full rebuild of the car, or a rebuild by day holding its records, is under way.
    pub(crate) fn rebuild_holds(&self, car: CarId) -> Result<bool> {
        let full = self
            .full_rebuild_status()?
            .is_some_and(|r| r.running() && (r.cars.contains(&car) || r.queued.iter().any(|p| p.car == car)));
        // (a repair of the car's drives table claims the car before it looks for a stored job, as the pass stores its
        // job before it looks here: never both)
        Ok(full || records::holds_car(&self.inner.db, car) || self.repair_running(car))
    }

    /// The zone most of the days of `[a, z]` were in (each day's first position stored; the earliest of those as
    /// often), if any: a trip away at the start of a month never decides the month (TeslaFi writes a month in its
    /// account's zone, where the car mostly is).
    fn teslafi_utc_zone_in(&self, car: CarId, a: u64, z: u64) -> Result<Option<String>> {
        let mut days: Vec<(&'static str, u32)> = Vec::new();
        let mut from = a;
        while from <= z {
            let to = from.saturating_add(DAY_MS).min(z.saturating_add(1));
            let pts = self.inner.db.read_points::<Sample>(car, SRC, from, to)?;
            if let Some(p) = pts.iter().find(|p| p.lat.is_some() && p.lon.is_some())
                && let Some(zone) = crate::tz::zone_at(p.lat.unwrap_or(0.0), p.lon.unwrap_or(0.0))
            {
                match days.iter_mut().find(|d| d.0 == zone) {
                    Some(d) => d.1 += 1,
                    None => days.push((zone, 1)),
                }
            }
            from = to;
        }
        // (the first of the most: max_by_key keeps the last of equals, so the list is walked from its end)
        Ok(days.iter().rev().max_by_key(|d| d.1).map(|d| d.0.to_string()))
    }

    /// The repair a car needs (its job stored, before anything moves), or why it gets none.
    fn teslafi_utc_plan(&self, car: CarId) -> Result<Plan> {
        let db = &self.inner.db;
        let Some(state) = import_state(db, car)? else { return Ok(Plan::Nothing) };
        let Some(tf) = state.teslafi.as_ref() else { return Ok(Plan::Nothing) };
        let mut windows: Vec<(u64, u64)> =
            tf.pieces.iter().filter(|p| read_as_utc(p)).map(|p| (p.first_ms, p.last_ms.max(p.first_ms))).collect();
        if windows.is_empty() {
            return Ok(Plan::Nothing);
        }
        let Some(c) = db.car(car)? else { return Ok(Plan::Nothing) };
        if c.typed_zone().is_some_and(utc_like) {
            return Ok(Plan::Left("its owner set its zone to UTC".into()));
        }
        windows.sort_unstable();
        // the zone each stretch was in: the owner's, else where its first position is (as an import of it alone reads
        // it now), else the nearest stretch's with one, else the car's newest position's
        let typed = c.typed_zone().filter(|z| crate::tz::is_zone(z)).map(String::from);
        let (zones, zone_from) = if let Some(z) = typed {
            (vec![z; windows.len()], "owner")
        } else {
            let mut found = Vec::with_capacity(windows.len());
            for &(a, z) in &windows {
                found.push(self.teslafi_utc_zone_in(car, a, z)?);
            }
            match fill_zones(&found) {
                Some(z) => (z, "position"),
                None => match crate::importer::car_zone_of(self, car) {
                    Some(z) => (vec![z; windows.len()], "car"),
                    None => return Ok(Plan::Left("no position of it tells the zone it was in".into())),
                },
            }
        };
        // a stretch in a zone reading as UTC was read right: left as it is
        let (windows, zones): (Vec<(u64, u64)>, Vec<String>) =
            windows.into_iter().zip(zones).filter(|(_, z)| !utc_like(z)).unzip();
        let Some(first) = zones.first().cloned() else {
            return Ok(Plan::Left("it was in a zone that reads as UTC".into()));
        };
        let mut names: Vec<&str> = Vec::new();
        for z in &zones {
            if !names.contains(&z.as_str()) {
                names.push(z);
            }
        }
        let from =
            tf.pieces.iter().find(|p| read_as_utc(p)).and_then(|p| p.zone.clone()).unwrap_or_else(|| "UTC".into());
        // a stretch read right just before one read as UTC that moves on: the older server cut it off (or replaced its
        // rows) where the stretch read as UTC began, hours before it really did; those hours may be missing
        let mut gaps = Vec::new();
        for (w, z) in windows.iter().zip(&zones) {
            let to = redate(w.0, Tz::UTC, crate::tz::zone(z), None);
            let before = tf
                .pieces
                .iter()
                .filter(|p| !in_windows(&windows, p.first_ms) && p.first_ms < w.0)
                .max_by_key(|p| p.first_ms);
            if to > w.0
                && let Some(p) = before
                && p.last_ms.saturating_add(GAP_SLACK_MS) >= w.0
            {
                gaps.push((p.last_ms.min(w.0), to));
            }
        }
        let done = UtcRepaired {
            car,
            from,
            to: if names.len() == 1 { first } else { names.join(", ") },
            zones: windows.iter().zip(&zones).map(|(w, z)| (w.0, w.1, z.clone())).collect(),
            zone_from: zone_from.into(),
            how: "shifted".into(),
            pieces: windows.len() as u64,
            old_from_ms: windows.iter().map(|w| w.0).min().unwrap_or(0),
            old_to_ms: windows.iter().map(|w| w.1).max().unwrap_or(0),
            gaps,
            ..UtcRepaired::default()
        };
        let job = Job {
            zone_from: zone_from.into(),
            windows,
            zones,
            step: Step::Keep,
            next: 0,
            parts: Vec::new(),
            parts_max: 0,
            kept_none: Vec::new(),
            fresh: 0,
            state: None,
            done,
        };
        tracing::info!(car, to = %job.done.to, from = %job.zone_from, stretches = job.windows.len(),
            "TeslaFi stretches an older server read as UTC: dating them again");
        records::put(db, NS, &job_key(car), &job)?;
        Ok(Plan::Job(Box::new(job)))
    }

    /// Does a car's job from where it is.
    fn teslafi_utc_run(&self, car: CarId, mut job: Job) -> Result<UtcRepaired> {
        let db = &self.inner.db;
        let key = job_key(car);
        let l = self.car_lock(car);
        let n = job.windows.len();
        // every stretch's rows as they were, kept in the job first (nothing moved yet: a stop here loses nothing)
        while job.step == Step::Keep && job.next < n {
            if self.is_stopping() {
                return Err(Error::Other(crate::STOPPED_HERE.into()));
            }
            let _held = lock(&l);
            let i = job.next;
            let w = job.windows[i];
            let mut b = rehome::collect(db, car, SRC, &[(w.0.saturating_sub(LOOK_BACK_MS), w.1)])?;
            let all = &job.windows;
            let keep = |a: u64, z: u64| row_touches(w, all, a, z);
            b.drives.retain(|d| keep(d.start_ms, d.end_ms));
            b.charges.retain(|c| keep(c.start_ms, c.end_ms));
            b.states.retain(|s| keep(s.span.start_ms, s.span.end_ms));
            b.updates.retain(|u| keep(u.update.start_ms, u.update.end_ms.unwrap_or(u.update.start_ms)));
            let inside = |t: u64| (w.0..=w.1).contains(&t);
            b.samples.retain(|p| inside(p.t_ms));
            b.points.retain(|p| inside(p.t_ms));
            let charges: BTreeSet<u64> = b.charges.iter().map(|c| c.id).collect();
            let drives: BTreeSet<u64> = b.drives.iter().map(|d| d.id).collect();
            b.costs.retain(|x| charges.contains(&x.0));
            b.costs_before.retain(|x| charges.contains(&x.0));
            b.purposes.retain(|x| drives.contains(&x.0));
            b.charger_types = crate::charger_types::on(db, car, SRC, &b.charges)?;
            b.update_offers.retain(|o| inside(o.first_ms));
            b.not_logged_costs.retain(|t| inside(t.from_ms) && inside(t.to_ms));
            b.spans = vec![w];
            let mut kept_none = Vec::new();
            for &c in &charges {
                if crate::costs::kept_none(self, car, c)? {
                    kept_none.push(c);
                }
            }
            // (a stretch kept again after a crash writes its parts from the same number)
            job.parts.truncate(i);
            job.kept_none.truncate(i);
            let first = job.parts.last().map_or(0, |p| p.0 + p.1);
            let parts = b.split();
            for (k, p) in parts.iter().enumerate() {
                records::put(db, NS, &part_key(car, first + k as u32), p)?;
            }
            job.parts.push((first, parts.len() as u32));
            job.parts_max = job.parts_max.max(first + parts.len() as u32);
            job.kept_none.push(kept_none);
            job.next += 1;
            records::put(db, NS, &key, &job)?;
            self.teslafi_utc_wrote()?;
        }
        if job.step == Step::Keep {
            job.step = Step::Clear;
            job.next = 0;
            records::put(db, NS, &key, &job)?;
        }
        // every stretch taken off as it was, before any is written dated again: a row moved never lands among rows
        // not taken off yet, whichever way each stretch moves
        while job.step == Step::Clear && job.next < n {
            // (a stop ends it here, at a step a restart carries on from)
            if self.is_stopping() {
                return Err(Error::Other(crate::STOPPED_HERE.into()));
            }
            let _held = lock(&l);
            let i = job.next;
            if job.fresh <= i {
                // the owner's entries on the stretch's rows as they are now, kept with them (one entered or changed
                // since the stretch was kept goes with its row, never left on an id no row has); once only, before
                // anything of the stretch is taken off
                let (first, count) = job.parts.get(i).copied().unwrap_or((0, 0));
                let mut kept_none = Vec::new();
                for (k, mut p) in (first..first + count).zip(job.parts_of(self, car, i)?) {
                    rehome::refresh_owned(db, car, &mut p)?;
                    for c in &p.charges {
                        if crate::costs::kept_none(self, car, c.id)? {
                            kept_none.push(c.id);
                        }
                    }
                    records::put(db, NS, &part_key(car, k), &p)?;
                }
                job.kept_none[i] = kept_none;
                job.fresh = i + 1;
                records::put(db, NS, &key, &job)?;
                self.teslafi_utc_wrote()?;
            }
            for p in &job.parts_of(self, car, i)? {
                rehome::detach(db, car, p)?;
            }
            for &c in &job.kept_none[i] {
                crate::costs::put_kept_none(self, car, c, false)?;
            }
            job.next += 1;
            records::put(db, NS, &key, &job)?;
            self.teslafi_utc_wrote()?;
        }
        if job.step == Step::Clear {
            job.step = Step::Write;
            job.next = 0;
            records::put(db, NS, &key, &job)?;
        }
        // each written dated again
        while job.step == Step::Write && job.next < n {
            if self.is_stopping() {
                return Err(Error::Other(crate::STOPPED_HERE.into()));
            }
            let _held = lock(&l);
            let i = job.next;
            let parts = job.parts_of(self, car, i)?;
            let f = job.f();
            let mut c = UtcRepaired::default();
            let (mut lo, mut hi) = (u64::MAX, 0u64);
            for p in &parts {
                let d = dated(car, p, &f);
                rehome::attach(db, car, &d)?;
                c.drives += d.drives.len() as u64;
                c.charges += d.charges.len() as u64;
                c.states += d.states.len() as u64;
                c.updates += d.updates.len() as u64;
                c.positions += d.samples.len() as u64;
                c.charge_points += d.points.len() as u64;
                c.owner_entries += (d.costs.len() + d.purposes.len() + d.costs_before.len()) as u64;
                for &(a, z) in &d.spans {
                    lo = lo.min(a);
                    hi = hi.max(z);
                }
            }
            for &x in &job.kept_none[i] {
                crate::costs::put_kept_none(self, car, new_id(car, x, &f), true)?;
            }
            drop(f);
            let kept_none = job.kept_none[i].len() as u64;
            let t = &mut job.done;
            t.drives += c.drives;
            t.charges += c.charges;
            t.states += c.states;
            t.updates += c.updates;
            t.positions += c.positions;
            t.charge_points += c.charge_points;
            t.owner_entries += c.owner_entries + kept_none;
            if lo <= hi {
                t.new_from_ms = if t.new_from_ms == 0 { lo } else { t.new_from_ms.min(lo) };
                t.new_to_ms = t.new_to_ms.max(hi);
            }
            job.next += 1;
            records::put(db, NS, &key, &job)?;
            self.teslafi_utc_wrote()?;
        }
        // the car's TeslaFi stretches as they are now, those of the job dated again (a later month joins on), kept in
        // the job first: done again after a crash, the same stretches are written (TeslaMate's marks stay as stored)
        {
            let _held = lock(&l);
            if job.step != Step::State {
                let now = import_state(db, car)?;
                let f = job.f();
                let state = now.map(|s| state_dated(&s, &job, &f));
                drop(f);
                job.state = state;
                job.step = Step::State;
                records::put(db, NS, &key, &job)?;
                self.teslafi_utc_wrote()?;
            }
            if let Some(state) = &job.state {
                put_import_state(db, car, SRC, state)?;
            }
        }
        self.teslafi_utc_wrote()?;
        let mut done = job.done.clone();
        done.at_ms = now_ms();
        // (noted with it: the rebuild is asked for again at each start until one ended done, a crash before that
        // never leaving what is built from the rows at their old times)
        done.rebuild_owed = true;
        records::put(db, NS, &done_key(car), &done)?;
        for k in 0..job.parts_max {
            db.kv().delete(NS, &part_key(car, k))?;
        }
        db.kv().delete(NS, &key)?;
        tracing::info!(car, to = %done.to, drives = done.drives, charges = done.charges,
            "TeslaFi stretches an older server read as UTC dated again");
        // what is built from them, again over the old times and the new
        let lo = done.old_from_ms.min(if done.new_from_ms == 0 { done.old_from_ms } else { done.new_from_ms });
        let hi = done.old_to_ms.max(done.new_to_ms);
        let (a, z) = (lo.saturating_sub(DAY_MS), hi.saturating_add(DAY_MS));
        self.emit(Event::Rows {
            car,
            kinds: vec!["drives", "charges", "updates", "visits", "states"],
            from_ms: a,
            to_ms: z,
        });
        self.place_costs_in(car, a, z);
        self.teslafi_utc_rebuild(&done);
        if !self.is_stopping() {
            self.warm(Some(car));
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn t(s: &str) -> u64 {
        let d = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
        u64::try_from(d.and_utc().timestamp_millis()).unwrap()
    }

    fn job(windows: Vec<(u64, u64)>, zones: &[&str]) -> Job {
        Job {
            zone_from: "position".into(),
            windows,
            zones: zones.iter().map(|z| z.to_string()).collect(),
            step: Step::Keep,
            next: 0,
            parts: Vec::new(),
            parts_max: 0,
            kept_none: Vec::new(),
            fresh: 0,
            state: None,
            done: UtcRepaired::default(),
        }
    }

    /// A place's price belongs to the time a charge had: it goes with a move in time; a typed cost and the import's
    /// own go with the charge, as does the place's of a charge that stays where it was.
    #[test]
    fn a_moved_charge_leaves_its_places_price_behind() {
        let cost = |source: &str| -> crate::records::CostEntry {
            serde_json::from_value(serde_json::json!({
                "amount": 3.0, "currency": "USD", "source": source, "mode": null, "entered": null,
                "energy_basis": null, "place": null, "session_fee": null, "gap_ms": 0, "at_ms": 1,
            }))
            .unwrap()
        };
        let mut b = Bundle::new(SRC);
        let id = |n: i64| crate::importer::imported_id_of(SRC, 7, n);
        b.costs = vec![
            (id(1), 1_000, cost("tariff")),
            (id(2), 1_000, cost("manual")),
            (id(3), 1_000, cost("teslafi")),
            (id(4), 9_000, cost("tariff")),
        ];
        let n = dated(7, &b, &|t| if t < 5_000 { t + 60_000 } else { t });
        let left: Vec<(&str, u64)> = n.costs.iter().map(|c| (c.2.source.as_str(), c.1)).collect();
        assert_eq!(left, [("manual", 61_000), ("teslafi", 61_000), ("tariff", 9_000)]);
    }

    #[test]
    fn only_times_in_the_stretches_move_each_with_its_own_offset() {
        let w = vec![(t("2026-07-01 00:00"), t("2026-07-31 23:59")), (t("2026-12-01 00:00"), t("2026-12-31 23:59"))];
        let j = job(w, &["America/Chicago", "America/Chicago"]);
        let f = j.f();
        assert_eq!(f(t("2026-07-10 10:00")), t("2026-07-10 15:00"));
        assert_eq!(f(t("2026-12-10 10:00")), t("2026-12-10 16:00"));
        assert_eq!(f(t("2026-09-10 10:00")), t("2026-09-10 10:00"), "outside every stretch: kept");
        // a row's id is its start in seconds: dated with it
        let id = imported_id_of(SRC, 3, i64::try_from(t("2026-07-10 10:00") / 1000).unwrap());
        assert_eq!(new_id(3, id, &f), imported_id_of(SRC, 3, i64::try_from(t("2026-07-10 15:00") / 1000).unwrap()));
    }

    #[test]
    fn each_stretch_moves_in_its_own_zone() {
        // a winter in Denver, a summer in Chicago; a London summer moves back, its winter not at all
        let w = vec![
            (t("2022-01-01 00:00"), t("2022-01-31 23:59")),
            (t("2023-07-01 00:00"), t("2023-07-31 23:59")),
            (t("2024-01-01 00:00"), t("2024-01-31 23:59")),
            (t("2024-07-01 00:00"), t("2024-07-31 23:59")),
        ];
        let j = job(w, &["America/Denver", "America/Chicago", "Europe/London", "Europe/London"]);
        let f = j.f();
        assert_eq!(f(t("2022-01-10 10:00")), t("2022-01-10 17:00"));
        assert_eq!(f(t("2023-07-10 10:00")), t("2023-07-10 15:00"));
        assert_eq!(f(t("2024-01-10 10:00")), t("2024-01-10 10:00"));
        assert_eq!(f(t("2024-07-01 00:30")), t("2024-06-30 23:30"));
    }

    #[test]
    fn a_stretch_with_no_position_takes_the_nearest_ones_zone() {
        let s = |z: &str| Some(z.to_string());
        assert_eq!(
            fill_zones(&[None, s("America/Denver"), None, s("America/Chicago"), None]).unwrap(),
            ["America/Denver", "America/Denver", "America/Denver", "America/Chicago", "America/Chicago"]
        );
        assert_eq!(fill_zones(&[None, None]), None);
    }

    #[test]
    fn a_row_is_the_stretch_it_starts_in() {
        let w = [(100, 200), (300, 400)];
        assert!(row_touches(w[0], &w, 150, 350));
        assert!(!row_touches(w[1], &w, 150, 350), "started in the first: the first's");
        assert!(row_touches(w[1], &w, 250, 350), "started outside both: the one it ends in");
    }
}
