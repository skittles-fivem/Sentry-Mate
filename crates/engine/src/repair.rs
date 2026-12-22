//! Mending a car's damaged drives table: what can be made again is made again, what is kept somewhere else is put
//! back, and what can't be recovered is said, with the time it covered.
//!
//! The table (`drives.snap` and `drives.log`) holds three kinds of rows. What is not in it is not touched: the
//! owner's purposes, relations and notes live in the key/value store (`drives`), by drive id.
//!
//! 1. **Rows made from the logs and the Tesla API** (source `can`) are made again by a rebuild from the stored logs,
//!    from where the damage begins. The ones that read are kept as they are (and keep their ids).
//! 2. **Imported rows** (TeslaMate, TeslaFi) that read are kept. The rest are read again from the uploads kept
//!    for the imports ([`ImportReplay`], given by the web side), each with the id it had; the ones an import's rows
//!    were moved off this car are held out, and every import whose upload is gone is reported with its span.
//!    Rows that came from a local TeslaMate's catch-up have no kept file: they are reported lost.
//! 3. **Typed values** (purposes and notes) are put back on the drive they belong to: a purpose whose drive has no
//!    id of its own any more goes to the drive that overlaps the second its id names; with none, it is kept under
//!    `car/<id>/purposes-unmatched` and reported, never dropped.
//!
//! The damaged files are put aside (never deleted) in the car's `aside` folder first. The report is kept in the key/value
//! store (`engine`, `car/<id>/repair/drives`) and is what `GET /cars/{car}/repair` gives.

use crate::query::logbook;
use crate::records::{self, NS};
use crate::versions::Cause;
use crate::{Engine, Result, lock, now_ms};
use db::Table;
use model::{CarId, Drive, Source};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// What of a car's imports could be read again from the files kept for them.
#[derive(Debug, Clone, Default)]
pub struct Replayed {
    /// The drives the kept uploads give for the car, as an import stores them (their ids are the import's).
    pub drives: Vec<Drive>,
    /// Imports of the car whose rows can't be read again.
    pub gone: Vec<Gone>,
    /// Rows left out because they were moved off the car to another, or to wait for one.
    pub held_out: Vec<HeldOut>,
}

/// An import of the car whose upload can't be read: not kept, or damaged.
#[derive(Debug, Clone)]
pub struct Gone {
    pub source: Source,
    pub name: String,
    pub from_ms: Option<u64>,
    pub to_ms: Option<u64>,
    pub why: String,
}

/// Rows of an import that were moved off the car and so are not put back.
#[derive(Debug, Clone)]
pub struct HeldOut {
    pub source: Source,
    pub name: String,
    pub rows: u64,
    pub from_ms: Option<u64>,
    pub to_ms: Option<u64>,
}

/// Why the imports' kept uploads could not be looked at: not that they hold nothing, so a repair writes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// The web side is going (its server stopping): the repair is left as a stop leaves it, asked for again.
    Stopping,
    /// The imports can't be read (the imports' folder, a job's file): what their kept uploads hold is not known. A
    /// failure, said with `why`, until what can't be read is mended.
    Unreadable { why: String },
}

/// Reads the imports' kept uploads again (the web side keeps them; the engine does not know where).
pub trait ImportReplay: Send + Sync {
    /// The imported drives of `car` the kept uploads give, and what they could not; `Err`: they can't be looked at
    /// now ([`Unavailable`]).
    fn drives(&self, engine: &Engine, car: CarId) -> std::result::Result<Replayed, Unavailable>;

    /// Reads the TeslaFi uploads of `car` again for the updates their rows told of, which are kept as they are read
    /// ([`crate::offers`]).
    fn updates(&self, engine: &Engine, car: CarId) -> std::result::Result<(), Unavailable> {
        self.drives(engine, car).map(drop)
    }
}

/// Something a repair could not give back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lost {
    /// What: `imported drives`, `drives made from logs`, `purposes of drives that are gone`.
    pub what: String,
    /// Where it came from: `teslamate`, `teslafi`, `can`, `owner`.
    pub source: String,
    /// The time it covers (`None` at an end: not known, or up to now).
    pub from_ms: Option<u64>,
    pub to_ms: Option<u64>,
    /// How many there should have been (the car's summary counted them), and how many are there.
    pub expected: Option<u64>,
    pub found: Option<u64>,
    pub why: String,
}

/// What a repair of a car's table did and could not do.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepairReport {
    pub table: String,
    pub started_ms: u64,
    /// When the rebuild and the putting back of purposes that follow were done (`None`: under way).
    pub finished_ms: Option<u64>,
    /// Where the damaged files were put aside, under the data folder.
    pub aside: Option<String>,
    /// What was wrong, as the files read.
    pub damage: Vec<String>,
    /// Rows read from the files as they were.
    pub salvaged: u64,
    /// Imported rows read again from the kept uploads.
    pub reimported: u64,
    /// Rows made from the logs that the rebuild gave (known when it ended).
    pub rebuilt: Option<u64>,
    /// Purposes put on the drive that is theirs now.
    pub relinked: u64,
    /// Purposes kept aside (`car/<id>/purposes-unmatched`) because no drive is theirs.
    pub unmatched: u64,
    /// The rebuild reaches back to here.
    pub rebuild_from_ms: Option<u64>,
    pub lost: Vec<Lost>,
    /// Rows made from the logs the car's summary counted before.
    #[serde(default)]
    pub live_expected: u64,
    /// Of the rows read, those made from logs.
    #[serde(default)]
    pub live_salvaged: u64,
    /// Whether an entry was written to the audit log.
    #[serde(default)]
    pub audited: bool,
    /// Why the repair stopped, when it did before the table was written again (the damaged files were put aside).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    /// Things to know that are not losses (a figure that came out above the summary's, a rebuild that did not end).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Purposes already kept aside before this repair (not counted as lost by it).
    #[serde(default)]
    pub unmatched_before: u64,
    /// Its rebuild did not end, and is not asked for again by itself: it failed or was cancelled, or (a report a server
    /// before ended as the server had stopped) it was asked for once more.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub given_up: bool,
}

/// The note of a report whose rebuild did not end. A server before ended every report so whose rebuild the server's end
/// had cut off before it began ([`Engine::repair_carry_on`]): never worded otherwise.
const NOT_ENDED: &str =
    "the rebuild that follows a repair did not end (it failed, was cancelled, or the server stopped)";
/// What [`Lost::what`] says of rows made from the logs that are not back.
const LOST_LIVE: &str = "drives made from logs";

impl RepairReport {
    /// The rebuild and the putting back are not done yet.
    pub fn running(&self) -> bool {
        self.finished_ms.is_none()
    }

    /// One a server before ended because the server had stopped, its rows made from the logs not back: taken up again
    /// by the next look at the car ([`Engine::repair_carry_on`]).
    pub(crate) fn cut_off(&self) -> bool {
        !self.running()
            && !self.given_up
            && self.notes.iter().any(|n| n == NOT_ENDED)
            && self.lost.iter().any(|l| l.what == LOST_LIVE)
    }
}

fn report_key(car: CarId) -> String {
    format!("car/{car}/repair/drives")
}

/// Whether `err` is damage to the drives table of `car`.
pub fn is_drives_damage(car: CarId, err: &db::Error) -> bool {
    match err {
        db::Error::Damaged { file, .. } => {
            file == &format!("db/cars/{car}/drives.snap") || file == &format!("db/cars/{car}/drives.log")
        }
        _ => false,
    }
}

/// Whether a rebuild of `[from_ms, to_ms)` that had cleared its window by `cleared_ms` is one the report waits for: it
/// cleared after the repair (one that began before it and cleared after it, as a rebuild that meets the damage does, is
/// that) and reaches from where the loss begins to the end.
pub(crate) fn covers(r: &RepairReport, cleared_ms: u64, from_ms: u64, to_ms: u64) -> bool {
    cleared_ms >= r.started_ms && from_ms <= r.rebuild_from_ms.unwrap_or(0) && to_ms == u64::MAX
}

impl Engine {
    /// Gives the engine the way to read the imports' kept uploads again (the web server does, at its start).
    pub fn set_import_replay(&self, r: Arc<dyn ImportReplay>) {
        let owed = {
            let mut replay = lock(&self.inner.replay);
            *replay = Some(r);
            self.inner.updates_look_owed.swap(false, Ordering::SeqCst)
        };
        if owed {
            self.send(crate::Work::UpdatesLook);
        }
    }

    /// [`Engine::import_replay`] for work that must not wait for the web side (it would hold a worker, and the engine
    /// from its rest, for as long as none comes): `None` while it is not there. Is one still to come, the look at the
    /// kept uploads for updates ([`crate::offers::fill_from_uploads`]) is asked for again once it is.
    pub(crate) fn import_replay_now(&self) -> Option<Arc<dyn ImportReplay>> {
        let replay = lock(&self.inner.replay);
        if replay.is_none() && self.inner.replay_expected.load(Ordering::SeqCst) {
            // (noted with the lock held: the web side comes after this, and finds it, or was found above)
            self.inner.updates_look_owed.store(true, Ordering::SeqCst);
        }
        replay.clone()
    }

    /// Says a web side will give the way to read the imports' kept uploads ([`Engine::set_import_replay`]): called
    /// before [`Engine::start`] by a server that has one, since the engine's work starts (a rebuild a restart cut off
    /// carries on) before the web side is there. Until it is, a repair waits for it, however long that takes, rather
    /// than write the table without the imported rows (or give up and leave the car's rebuild undone until the next
    /// start); once the engine is stopping, it writes nothing and is left as a stop leaves it. An engine with no web
    /// side (tools, tests) never calls it: the imports are none.
    ///
    /// The wait has no end of its own: a server that calls this gives the way ([`Engine::set_import_replay`]), says
    /// there is none ([`Engine::forgo_import_replay`]), or tells the engine it is stopping ([`Engine::stopping`], as
    /// when its start fails or it stops and lets the engine go). A repair holds the car's lock while it waits: the web
    /// side's start must never wait for that lock.
    pub fn expect_import_replay(&self) {
        self.inner.replay_expected.store(true, Ordering::SeqCst);
    }

    /// The web side that was expected ([`Engine::expect_import_replay`]) has no imports to give (no imports' service):
    /// a repair takes the imports for none, as with no web side.
    pub fn forgo_import_replay(&self) {
        self.inner.replay_expected.store(false, Ordering::SeqCst);
    }

    /// The way to read the imports' kept uploads, waited for while a web side is expected and not there yet (the
    /// server starting) and the engine is not stopping; `Ok(None)`: no web side is expected (the imports are none).
    pub(crate) fn import_replay(&self) -> std::result::Result<Option<Arc<dyn ImportReplay>>, Unavailable> {
        loop {
            if let Some(r) = lock(&self.inner.replay).clone() {
                return Ok(Some(r));
            }
            if !self.inner.replay_expected.load(Ordering::SeqCst) {
                return Ok(None);
            }
            if self.is_stopping() {
                return Err(Unavailable::Stopping);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// The report of the car's last repair of its drives table.
    pub fn repair_report(&self, car: CarId) -> Result<Option<RepairReport>> {
        records::get(&self.inner.db, NS, &report_key(car))
    }

    /// Whether a repair of the car is under way (asked for and not done).
    pub fn repair_running(&self, car: CarId) -> bool {
        lock(&self.inner.repairing).contains(&car)
    }

    /// The cars whose repair ended and has no audit entry yet (the first call looks at every car's report). A report
    /// still running whose rebuild is not is ended first, or its rebuild asked for ([`Engine::settle_repair`]).
    pub fn repairs_to_audit(&self) -> Vec<(CarId, RepairReport)> {
        let mut todo = lock(&self.inner.repair_audit);
        if !todo.scanned {
            todo.scanned = true;
            let keys = self.inner.db.kv().keys(NS).unwrap_or_default();
            for k in keys.iter().filter(|k| k.starts_with("car/") && k.ends_with("/repair/drives")) {
                if let Some(car) = k.split('/').nth(1).and_then(|c| c.parse::<CarId>().ok()) {
                    todo.cars.insert(car);
                }
            }
        }
        let cars: Vec<CarId> = todo.cars.iter().copied().collect();
        drop(todo);
        cars.into_iter()
            .filter_map(|c| {
                if let Err(e) = self.settle_repair(c) {
                    tracing::warn!("car {c}: ending its repair: {e}");
                }
                match self.repair_report(c) {
                    Ok(Some(r)) if !r.running() && !r.audited => Some((c, r)),
                    _ => None,
                }
            })
            .collect()
    }

    /// Looks after the car's repair report when it is running but nothing is left that would end it: no repair under
    /// way, no rebuild of the car waiting, running or marked, no full rebuild with the car still to do (or the car's
    /// last rebuild failed or was cancelled). Where the rebuild it waits for was tried, the purposes are put back on
    /// what drives there are, and the report says it ended so. Where it never was (the server was killed before it
    /// began, or it was a full rebuild's that ended without the car), it is asked for: the report is noted before the
    /// table is written again, so the rows made from the logs are never left out for good. A full rebuild of other cars
    /// alone is not waited for: when it ends is theirs.
    pub fn settle_repair(&self, car: CarId) -> Result<()> {
        let Some(r) = self.repair_report(car)?.filter(RepairReport::running) else { return Ok(()) };
        if self.repair_running(car) || self.full_rebuild_running_for(&|c| c == car) {
            return Ok(());
        }
        let from_ms = r.rebuild_from_ms.unwrap_or(0);
        let (waiting, failed, tried) = {
            let waiting = lock(&self.inner.pending_jobs).contains_key(&Some(car));
            // (newest first)
            let mut jobs: Vec<crate::Job> = self.jobs();
            jobs.retain(|j| j.car == Some(car) || j.car.is_none());
            let running = jobs.iter().any(|j| j.status == crate::JobStatus::Running);
            // (those since the repair)
            jobs.retain(|j| j.started_ms >= r.started_ms);
            let failed = jobs.first().is_some_and(|j| j.status != crate::JobStatus::Done);
            let whole = crate::jobs::What::WHOLE.word();
            let tried = jobs.iter().find(|j| j.kind == whole && j.from_ms <= from_ms && j.to_ms == u64::MAX);
            (waiting || running, failed, tried.map(|j| j.status))
        };
        if waiting {
            return Ok(());
        }
        let marked = records::rebuild_mark(&self.inner.db, car)?.is_some();
        if marked && !failed {
            return Ok(());
        }
        if self.is_stopping() {
            return Ok(());
        }
        match tried {
            Some(crate::JobStatus::Done) => self.finish_repair(car, None),
            Some(_) => self.finish_repair(car, Some(NOT_ENDED)),
            // (an engine not started asks for it once it is)
            None if self.handle().is_err() => Ok(()),
            None => self.rebuild_repaired(car, &r),
        }
    }

    /// Carries on with the car's repair at a look at the car ([`Engine::settle_repair`]). A report a server before ended
    /// because the server had stopped, its rows made from the logs not back, is taken up again first, once.
    pub(crate) fn repair_carry_on(&self, car: CarId) -> Result<()> {
        if let Some(mut r) = self.repair_report(car)?
            && r.cut_off()
        {
            r.given_up = true;
            r.finished_ms = None;
            r.audited = false;
            r.notes.retain(|n| n != NOT_ENDED);
            r.lost.retain(|l| l.what != LOST_LIVE && !l.what.starts_with("purposes"));
            records::put(&self.inner.db, NS, &report_key(car), &r)?;
            // (made again since, by a rebuild someone asked for)
            if self.live_drives(car)? >= r.live_expected {
                return self.finish_repair(car, None);
            }
        }
        self.settle_repair(car)
    }

    /// Asks for the rebuild that follows the car's repair `r`: what is made from the logs from where the loss begins.
    fn rebuild_repaired(&self, car: CarId, r: &RepairReport) -> Result<()> {
        self.rebuild_because(
            crate::Scope { car: Some(car), from_ms: r.rebuild_from_ms, to_ms: None },
            crate::jobs::What::WHOLE,
            Cause::new(
                "table_repaired",
                "The car's drives table was damaged and repaired: what is made from the logs is made again",
            ),
            false,
        )
        .map(drop)
    }

    /// How many drives made from logs the car has.
    fn live_drives(&self, car: CarId) -> Result<u64> {
        Ok(crate::pipeline::all_rows::<Drive>(&self.inner.db, car, 0, u64::MAX, Some(Source::Live))?.len() as u64)
    }

    /// Notes that the audit entry of the car's repair (`started_ms`) is written.
    pub fn repair_audited(&self, car: CarId, started_ms: u64) -> Result<()> {
        if let Some(mut r) = self.repair_report(car)?
            && r.started_ms == started_ms
        {
            r.audited = true;
            records::put(&self.inner.db, NS, &report_key(car), &r)?;
        }
        Ok(())
    }

    /// Claims the car for a repair about to be started with [`Engine::repair_table`], until the claim is dropped: by
    /// the work that repairs, once it ends, or by whatever gave up before it started. `None`: one is under way already.
    pub fn repair_begin(&self, car: CarId) -> Option<RepairClaim> {
        // (made only once the car is this caller's: a claim dropped frees the car)
        let mine = lock(&self.inner.repairing).insert(car);
        mine.then(|| RepairClaim { engine: self.clone(), car })
    }

    /// [`Engine::repair_table`] of the drives table.
    pub fn repair_drives_table(&self, car: CarId) -> Result<Option<RepairReport>> {
        self.repair_table(car, Table::Drives)
    }

    /// Repairs the car's drives table, if it is damaged: what is lost is read as far as it reads, the imports' kept
    /// uploads are read again, the files are put aside and the table is written again in one step, and the rebuild
    /// that makes the rest again is started (from where the loss begins). `Ok(None)`: nothing is damaged. The
    /// rebuild and the putting back of purposes finish in the background; the report says when.
    pub fn repair_table(&self, car: CarId, table: Table) -> Result<Option<RepairReport>> {
        if table != Table::Drives {
            return Err(crate::Error::Other("only the drives table is repaired".into()));
        }
        // (claimed here unless the caller holds the claim already, which then frees the car)
        let _claim = self.repair_begin(car);
        // (it writes the db by itself, on a thread the engine's stop does not end: none starts once the engine is
        // stopping, and a stop waits for one under way, which ends before it moves anything, the table as it was:
        // the repair is asked for again once the server runs)
        let Some(_writer) = self.writer() else { return Err(crate::Error::Other(crate::STOPPED_HERE.into())) };
        let l = self.car_lock(car);
        let held = lock(&l);
        // (not while the car's TeslaFi rows are being dated again: its kept uploads would be read again at the
        // times an older server read them, beside the rows moved. The car is claimed above, before this looks,
        // as the pass stores its job before it looks for a claim: never both)
        if self.teslafi_utc_pending(car) {
            return Err(crate::Error::Other(crate::import_rezone::TESLAFI_UTC_BUSY.into()));
        }
        let by = self.held_by(car, "the repair of its drives table");
        let done = self.repair_drives_locked(car)?;
        drop(by);
        drop(held);
        if let Some(r) = &done {
            // (a server killed before it begins asks for it at its next start, from the report: [`Engine::settle_repair`])
            self.rebuild_repaired(car, r)?;
        }
        Ok(done)
    }

    /// [`Engine::repair_drives_table`] without the rebuild, as a server killed before it was asked for leaves it (the
    /// report stays running until a rebuild ends it, which [`Engine::settle_repair`] asks for). For tests.
    #[doc(hidden)]
    pub fn repair_drives_table_without_rebuild(&self, car: CarId) -> Result<Option<RepairReport>> {
        let l = self.car_lock(car);
        let _held = lock(&l);
        let _by = self.held_by(car, "the repair of its drives table");
        self.repair_drives_locked(car)
    }

    /// Where else an imported drive read again from an upload is already: on another car (the same import row's id
    /// there, or a drive of the same source over the same time: rows an earlier check moved off this car) or in a lot
    /// held for a car.
    fn copy_elsewhere(&self, d: &Drive, others: &[CarId], lots: &[(Source, u64, u64, String)]) -> Option<String> {
        let db = &self.inner.db;
        let end = d.end_ms.max(d.start_ms + 1);
        let tm = i64::try_from(d.id & 0xFF_FFFF_FFFF).unwrap_or(0);
        for &o in others {
            if db.get::<Drive>(o, crate::importer::imported_id_of(d.source, o, tm)).ok().flatten().is_some() {
                return Some(format!("car {o}"));
            }
            let mut q = db::Query::between(d.start_ms, end).limit(20);
            q.source = Some(d.source);
            let near = db.list::<Drive>(o, &q).map(|p| p.items).unwrap_or_default();
            if near
                .iter()
                .any(|x| x.source == d.source && x.start_ms < end && d.start_ms < x.end_ms.max(x.start_ms + 1))
            {
                return Some(format!("car {o}"));
            }
        }
        lots.iter()
            .find(|(s, a, b, _)| *s == d.source && *a < end && d.start_ms < (*b).max(*a + 1))
            .map(|(_, _, _, lot)| format!("the held lot {lot}"))
    }

    /// [`Engine::repair_table`] without the rebuild, for a caller that rebuilds anyway, with the car's lock held.
    /// `Ok(None)`: the table reads, nothing was done.
    pub(crate) fn repair_drives_locked(&self, car: CarId) -> Result<Option<RepairReport>> {
        let db = &self.inner.db;
        let salvage = db.salvage_table::<Drive>(car)?;
        if !salvage.lost_something() {
            return Ok(None);
        }
        let started_ms = now_ms();
        let tally = db.entry(car)?.map(|e| e.summary.tally).unwrap_or_default();
        let damage = salvage.why();
        let cut_from = salvage.snapshot.found.then_some(salvage.snapshot.lost_from_ms).flatten();
        let rebuild_from = salvage.lost_from_ms().unwrap_or(0);
        tracing::warn!(
            "car {car}: its drives table is damaged ({}): {} rows read, the files are put aside and the table is \
             written again",
            damage.join("; "),
            salvage.rows.len()
        );
        let mut rows = salvage.rows;
        let mut have: HashSet<u64> = rows.iter().map(|d| d.id).collect();
        let mut report = RepairReport {
            table: "drives".into(),
            started_ms,
            damage,
            salvaged: rows.len() as u64,
            rebuild_from_ms: Some(rebuild_from),
            live_expected: u64::try_from(tally.can.drives).unwrap_or(0),
            // (the rebuild clears the rows made from logs from where the loss begins: only the ones before count)
            live_salvaged: rows.iter().filter(|d| !d.source.is_imported() && d.start_ms < rebuild_from).count() as u64,
            unmatched_before: logbook::unmatched_count(db, car).unwrap_or(0),
            ..Default::default()
        };
        // running, noted before anything is moved: whatever happens next is in it
        records::put(db, NS, &report_key(car), &report)?;
        lock(&self.inner.repair_audit).cars.insert(car);
        // the imports' own files, for the imported rows that did not read (only read, before anything is set aside)
        // (at the server's start the web side that reads them may not be there yet: waited for, never taken for none)
        let replayed = self.import_replay().and_then(|r| r.map_or(Ok(Replayed::default()), |r| r.drives(self, car)));
        let replayed = match replayed {
            Ok(r) => r,
            // (the web side going, as at the server's stop before the engine is told: as a stop, the table as it was;
            // writing it without the imported rows would say them lost though their uploads are kept)
            Err(Unavailable::Stopping) => return Err(Self::repair_stopped(db, car, &mut report)),
            // (the imports can't be read while the server runs: the table as it was, and a failure that says why, in
            // the report, the job's status and the engine's last error; as a stop, it would be put off for good)
            Err(Unavailable::Unreadable { .. }) if self.is_stopping() => {
                return Err(Self::repair_stopped(db, car, &mut report));
            }
            Err(Unavailable::Unreadable { why }) => {
                let said = format!(
                    "the imports' kept uploads can't be read again ({why}): nothing was moved, the table is as it \
                     was; mend or discard what can't be read, then ask again"
                );
                report.failed = Some(said.clone());
                report.finished_ms = Some(now_ms());
                records::put(db, NS, &report_key(car), &report)?;
                return Err(crate::Error::Other(format!("car {car}: its drives table is damaged and {said}")));
            }
        };
        let others: Vec<CarId> =
            crate::rehome::car_ids(self).unwrap_or_default().into_iter().filter(|c| *c != car).collect();
        let lots = crate::rehome::held_drive_spans(db).unwrap_or_default();
        // rows an earlier check moved off this car are not put back: where they are, by source and place
        let mut elsewhere: std::collections::HashMap<(Source, String), (u64, u64, u64)> = Default::default();
        let mut reimported = 0u64;
        for d in replayed.drives {
            if have.contains(&d.id) {
                continue;
            }
            if let Some(w) = self.copy_elsewhere(&d, &others, &lots) {
                let e = elsewhere.entry((d.source, w)).or_insert((0, u64::MAX, 0));
                *e = (e.0 + 1, e.1.min(d.start_ms), e.2.max(d.end_ms));
                continue;
            }
            have.insert(d.id);
            rows.push(d);
            reimported += 1;
        }
        report.reimported = reimported;
        // (the last step before anything is moved: the engine stopping ends it here, the table as it was, the report
        // saying so)
        if self.stop_point().is_err() {
            return Err(Self::repair_stopped(db, car, &mut report));
        }
        // the files go aside and the table is written again in one step under the car's lock
        match db.replace_table::<Drive>(car, &report.damage.join("; "), &rows) {
            Ok(aside) => report.aside = aside,
            Err(e) => {
                report.failed = Some(e.to_string());
                report.finished_ms = Some(now_ms());
                records::put(db, NS, &report_key(car), &report)?;
                return Err(e.into());
            }
        }
        for site in [model::ImportSite::Teslamate, model::ImportSite::Teslafi] {
            let source = Source::of_site(site);
            let expected = u64::try_from(tally.of_site(site).drives).unwrap_or(0);
            let found = rows.iter().filter(|d| d.source == source).count() as u64;
            if found > expected {
                report.notes.push(format!(
                    "{} has {found} {} drives now where the car's summary counted {expected}",
                    "the table",
                    site.word()
                ));
            }
            if found >= expected {
                continue;
            }
            let gone: Vec<&Gone> = replayed.gone.iter().filter(|g| g.source == source).collect();
            let held: Vec<&HeldOut> = replayed.held_out.iter().filter(|g| g.source == source).collect();
            let moved: Vec<_> = elsewhere.iter().filter(|((s, _), _)| *s == source).collect();
            let mut why = Vec::new();
            for g in &gone {
                why.push(format!("the upload of the import {} can't be read again: {}", g.name, g.why));
            }
            for h in &held {
                why.push(format!(
                    "{} rows of the import {} were moved off this car and are not put back",
                    h.rows, h.name
                ));
            }
            for ((_, w), (n, _, _)) in &moved {
                why.push(format!("{n} rows are on {w} (moved off this car by an earlier check) and are not put back"));
            }
            if gone.is_empty() && held.is_empty() && moved.is_empty() {
                why.push("no kept upload holds them (rows read from a local TeslaMate, or an import discarded)".into());
            }
            let froms = gone
                .iter()
                .filter_map(|g| g.from_ms)
                .chain(held.iter().filter_map(|h| h.from_ms))
                .chain(moved.iter().map(|(_, v)| v.1));
            let tos = gone
                .iter()
                .filter_map(|g| g.to_ms)
                .chain(held.iter().filter_map(|h| h.to_ms))
                .chain(moved.iter().map(|(_, v)| v.2));
            let (a, b) = (froms.min(), tos.max());
            // a snapshot cut says from where; the imports' own spans say more where they are known
            let from = match (cut_from, a) {
                (Some(c), Some(a)) => Some(c.min(a)),
                (c, a) => c.or(a),
            };
            report.lost.push(Lost {
                what: "imported drives".into(),
                source: site.word().into(),
                from_ms: from,
                to_ms: b,
                expected: Some(expected),
                found: Some(found),
                why: why.join("; "),
            });
        }
        records::put(db, NS, &report_key(car), &report)?;
        Ok(Some(report))
    }

    /// The repair ends before anything is moved, the table as it was: the report says the server stopped (ask
    /// again), and the error is the engine's stop ([`Engine::stop_point`]).
    fn repair_stopped(db: &db::Db, car: CarId, report: &mut RepairReport) -> crate::Error {
        Self::repair_left(
            db,
            car,
            report,
            "the server stopped before the table was written again: nothing was moved; ask again",
        )
    }

    /// [`Engine::repair_stopped`], the report saying `why`: the work is left as a stop leaves it (no failure; what a
    /// rebuild did not do stays marked for the next start).
    fn repair_left(db: &db::Db, car: CarId, report: &mut RepairReport, why: &str) -> crate::Error {
        report.failed = Some(why.into());
        report.finished_ms = Some(now_ms());
        if let Err(e) = records::put(db, NS, &report_key(car), report) {
            return e;
        }
        crate::Error::Other(crate::STOPPED_HERE.into())
    }

    /// A rebuild of `[from_ms, to_ms)` of the car, started at `started_ms`, is done: it ends a repair's report when it
    /// is the one the report waits for ([`covers`]); after a report ended, it puts purposes kept aside back on the
    /// drives it made.
    pub(crate) fn repair_after_rebuild(&self, car: CarId, cleared_ms: u64, from_ms: u64, to_ms: u64) -> Result<()> {
        match self.repair_report(car)? {
            Some(r) if r.running() => {
                if covers(&r, cleared_ms, from_ms, to_ms) {
                    self.finish_repair(car, None)?;
                }
            }
            Some(r) if r.unmatched > 0 => self.relink_again(car, r)?,
            _ => {}
        }
        Ok(())
    }

    /// Purposes kept aside are looked at again (a later rebuild may have made their drives).
    fn relink_again(&self, car: CarId, mut r: RepairReport) -> Result<()> {
        let moved = logbook::relink_purposes(&self.inner.db, car)?;
        if moved.relinked == 0 && moved.unmatched == r.unmatched {
            return Ok(());
        }
        r.relinked += moved.relinked;
        r.unmatched = moved.unmatched;
        r.lost.retain(|l| !l.what.starts_with("purposes"));
        Self::purposes_lost(&mut r, car);
        records::put(&self.inner.db, NS, &report_key(car), &r)?;
        Ok(())
    }

    /// The lost item for purposes with no drive (only those this repair left without one).
    fn purposes_lost(r: &mut RepairReport, car: CarId) {
        let n = r.unmatched.saturating_sub(r.unmatched_before);
        if n > 0 {
            r.lost.push(Lost {
                what: "purposes of drives that are gone".into(),
                source: "owner".into(),
                from_ms: None,
                to_ms: None,
                expected: Some(n),
                found: Some(0),
                why: format!(
                    "no drive is theirs now; they are kept (car/{car}/purposes-unmatched) and go back on a drive that has \
                     their id again"
                ),
            });
        }
    }

    /// The repair of the car's table is done once its rows made from the logs are back: counts them, puts the owner's
    /// purposes on the drives that are theirs now, and says what is lost (`note`: why it ended before its rebuild
    /// did, when it did). Does nothing when no repair is under way.
    pub(crate) fn finish_repair(&self, car: CarId, note: Option<&str>) -> Result<()> {
        let db = &self.inner.db;
        let Some(mut r) = self.repair_report(car)?.filter(RepairReport::running) else { return Ok(()) };
        let live = self.live_drives(car)?;
        let moved = logbook::relink_purposes(db, car)?;
        r.relinked += moved.relinked;
        r.unmatched = moved.unmatched;
        r.rebuilt = Some(live.saturating_sub(r.live_salvaged));
        if let Some(n) = note {
            r.notes.push(n.to_string());
            r.given_up = true;
        }
        if live < r.live_expected {
            r.lost.push(Lost {
                what: LOST_LIVE.into(),
                source: "can".into(),
                from_ms: r.rebuild_from_ms,
                to_ms: None,
                expected: Some(r.live_expected),
                found: Some(live),
                why: if note.is_some() {
                    "its rebuild did not end, so they may only be missing for now".into()
                } else {
                    "the stored logs make fewer drives than the table held (a log that held one is gone or can't be \
                     read)"
                        .into()
                },
            });
        }
        Self::purposes_lost(&mut r, car);
        r.finished_ms = Some(now_ms());
        records::put(db, NS, &report_key(car), &r)?;
        lock(&self.inner.repair_audit).cars.insert(car);
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct AuditList {
    scanned: bool,
    cars: std::collections::BTreeSet<CarId>,
}

/// A car claimed for a repair of its drives table ([`Engine::repair_begin`]), free again once this is dropped, however
/// the work that holds it ends.
#[must_use]
pub struct RepairClaim {
    engine: Engine,
    car: CarId,
}

impl Drop for RepairClaim {
    fn drop(&mut self) {
        lock(&self.engine.inner.repairing).remove(&self.car);
    }
}

#[cfg(test)]
mod tests {
    use super::{RepairReport, covers};

    #[test]
    fn only_a_rebuild_that_started_after_the_repair_and_reaches_back_to_the_loss_ends_it() {
        let r = RepairReport { started_ms: 1000, rebuild_from_ms: Some(500), ..Default::default() };
        assert!(covers(&r, 1000, 500, u64::MAX));
        assert!(covers(&r, 2000, 0, u64::MAX));
        assert!(!covers(&r, 999, 0, u64::MAX), "cleared before the repair");
        assert!(!covers(&r, 2000, 501, u64::MAX), "starts after where the loss begins");
        assert!(!covers(&r, 2000, 0, 10_000), "stops before the end");
    }
}
