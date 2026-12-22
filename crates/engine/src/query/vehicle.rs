//! The car's build for `/cars/{car}` (`vehicle`): what its own CAN frames report of it, put together with its VIN,
//! the Tesla API's `vehicle_config`, an import's car row and what an admin typed ([`model::vehicle::vehicle_info`],
//! offline, built-in tables only).
//!
//! The gateway sends its configuration (`0x7FF GTW_carConfig`, four pages) every few seconds while the vehicle bus
//! is awake, and the pack its energy (0x352) and brick numbers (0x332). They are decoded from the car's newest stored
//! logs, the newest [`DAYS`] record days with decoded logs (at most [`LOGS_PER_DAY`] logs each, newest first), and
//! kept per day in the db's sealed key/value store ([`NS`]) with the logs they came from, so a day is decoded again
//! only when its logs change. A newer day's value of a signal wins; an older day fills what it did not send.
//!
//! The lists over the cars (`/cars`, `/fleet/attention`) read the days' readings as kept, whatever logs they came from
//! ([`can_build_kept`]): they decode nothing and write nothing, so a backlog of logs arriving (each one changing its
//! day's logs) never has a list decode a car's newest log, or wait on the key/value store's writes, car after car.
//!
//! The car's Now (the live stream, `/now`) reads them as kept too: a send never decodes a log nor waits on a write.
//! A thread of its own brings the days' readings up to date ([`can_build_days`], [`crate::Engine::build_fresh_soon`])
//! after a lane run of the car's logs that changed a day and after a look at the car (every car at the start), then
//! sends the car's Now, so a new car's placard shows within one lane run.

use super::{QResult, decoding};
use crate::records::{self, Outcome};
use crate::{Engine, lock};
use model::vehicle::{CanBuild, TextBuild, WheelCode};
use model::{Car, CarId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The key/value namespace of the build readings kept per day (and an import's car row).
pub const NS: &str = "vehicle";
/// Record days looked at, newest first.
const DAYS: usize = 3;
/// Logs of one day decoded at most (newest first).
const LOGS_PER_DAY: usize = 2;
/// Record days looked back at most for the day a wheel code began, once, as its record is written ([`looked_back`]).
const LOOK_BACK_DAYS: u32 = 60;
/// Bytes of lines read of one log at most (the configuration pages come every few seconds).
const LOG_BYTES: u64 = 64 << 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct BuildDay {
    stamp: String,
    can: CanBuild,
    /// A log of the day is here but damaged, so the readings lack its own: it is looked at again each time the day is
    /// asked for (and read again once it is another file, [`DAMAGED`]), as a good copy may take its place with the
    /// day's stamp the same.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unread: bool,
}

/// A stored log decoded frame by frame, keeping the build's signals; `None` when it is gone or its file damaged.
fn decode_build(e: &Engine, profile: dbc::Profile, name: &str) -> QResult<Option<CanBuild>> {
    // (a damaged file is as one that is gone: it costs its own readings, not the whole answer)
    let read = |n: &str| e.store().read_found_here(n).map_err(|x| crate::Error::Store(x.to_string()));
    let Some(bytes) = read(name)? else { return Ok(None) };
    let side: Value = read(&format!("{name}.json"))?.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut decoder = dbc::Decoder::new(profile, &side);
    let mut b = CanBuild::default();
    decoding::read(&bytes, LOG_BYTES, |l| {
        if let logfmt::Line::Frame(fr) = logfmt::Line::parse(l)
            && matches!(fr.id, 0x7FF | 0x352 | 0x332)
        {
            for (sig, v) in decoder.decode(&fr) {
                b.take(&sig.name, v);
            }
        }
    })?;
    Ok(Some(b))
}

/// The build readings of one UTC record day: the kept ones while the day's logs are the same, else decoded and kept;
/// and the damaged logs whose readings they lack ([`BuildDay::unread`]).
fn day_build(e: &Engine, c: &Car, d: u32) -> QResult<(Option<CanBuild>, Vec<Damaged>)> {
    let (can, _, damaged) = day_build_noting(e, c, d)?;
    Ok((can, damaged))
}

/// A damaged log, and which copy of it: the same one reads the same again, so only another is read.
type Damaged = (String, Option<ingest::store::Version>);

/// The name each damaged log's copy is kept under in memory (a start reads each once more).
const DAMAGED: &str = "vehicle-build-damaged";

/// [`day_build`], with whether it kept readings other than those kept for the day before (none kept before counts as
/// other: the build as kept changed, [`can_build_kept`]) ahead of the damaged logs whose readings are lacking.
fn day_build_noting(e: &Engine, c: &Car, d: u32) -> QResult<(Option<CanBuild>, bool, Vec<Damaged>)> {
    let rec = records::day_shared(e.db(), c.id, d)?;
    let mut logs: Vec<(&String, &records::LogEntry)> =
        rec.logs.iter().filter(|(_, en)| en.usable && matches!(en.outcome, Outcome::Decoded { .. })).collect();
    if logs.is_empty() {
        return Ok((None, false, Vec::new()));
    }
    logs.sort_by(|a, b| (b.1.span().1, b.0).cmp(&(a.1.span().1, a.0)));
    logs.truncate(LOGS_PER_DAY);
    let mut h = Sha256::new();
    for (n, en) in &logs {
        h.update(n.as_bytes());
        h.update(en.done_ms.to_be_bytes());
        h.update(en.profile.as_bytes());
    }
    let stamp: String = h.finalize()[..12].iter().map(|b| format!("{b:02x}")).collect();
    let key = format!("car/{}/day/{d}", c.id);
    let was = match records::kept::<BuildDay>(e.db(), NS, &key)? {
        Some(kept) if kept.stamp == stamp && !kept.unread => return Ok((Some(kept.can), false, Vec::new())),
        kept => kept,
    };
    let profile = dbc::Profile::from_name(c.profile().dbc_name());
    let mut can = CanBuild::default();
    let mut damaged: Vec<Damaged> = Vec::new();
    for (n, en) in &logs {
        // a log's own readings are kept in memory as it was worked on: the day's newest logs change with every
        // log that arrives, and only the new one is read then
        let (log, at) = (crate::memo::key(n), crate::memo::key(&(en.done_ms, &en.profile, profile.name())));
        let b = match e.stamped::<Option<CanBuild>>(c.id, "vehicle-build-log", log, at) {
            Some(b) => b,
            None => {
                // (looked at before the read: a copy put in place meanwhile is another one)
                let copy = e.store().version(n);
                let before = e.stamped::<Option<ingest::store::Version>>(c.id, DAMAGED, log, at);
                if copy.is_some() && before.is_some_and(|b| *b == copy) {
                    damaged.push(((*n).clone(), copy));
                    continue;
                }
                crate::live::note_build_decoded();
                let b = std::sync::Arc::new(decode_build(e, profile, n)?);
                // (a log that is gone stays so; one that is here but damaged is not noted as read)
                if b.is_none() && !matches!(e.store().read_here(n), Ok(None)) {
                    e.keep_stamped(c.id, DAMAGED, log, at, std::sync::Arc::new(copy));
                    damaged.push(((*n).clone(), copy));
                } else {
                    e.keep_stamped(c.id, "vehicle-build-log", log, at, b.clone());
                }
                b
            }
        };
        if let Some(b) = &*b {
            can.fill_from(b);
        }
    }
    // (a query cancelled meanwhile, or the engine stopping under a look-back: nothing written)
    decoding::go_on()?;
    // (an engine whose data moved away writes nothing: what was read is given, not kept)
    if e.is_moved_away() {
        return Ok((Some(can), false, damaged));
    }
    let changed = was.as_ref().map(|k| &k.can) != Some(&can);
    let day = BuildDay { stamp, can: can.clone(), unread: !damaged.is_empty() };
    // (a damaged log read again and still damaged: kept as it is already)
    if was.as_ref() == Some(&day) {
        return Ok((Some(can), false, damaged));
    }
    crate::live::note_build_written();
    if changed {
        records::put(e.db(), NS, &key, &day)?;
    } else {
        // (only the day's newest logs moved, their readings the same: the lists' digest keeps the placard)
        records::put_noted(e.db(), NS, &key, &day, || crate::digest::Note::BuildSame)?;
    }
    Ok((Some(can), changed, damaged))
}

/// How a car's build is read from its frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildRead {
    /// As kept ([`can_build_kept`]): nothing decoded, nothing written, no look-back started. The list of cars and
    /// the attention list, which go over every car of a page or of the fleet; and the car's Now (the live stream's
    /// sends and tick, `/now`), so no send decodes a log or waits on a write, and the stream and `/now` agree.
    Kept,
    /// Brought up to date ([`can_build`]): a day whose logs changed is decoded again and kept. A car's own pages (its
    /// build, its settings), MQTT, and the thread that brings the car's build up to date after a lane run that changed a
    /// day or a look at the car ([`crate::Engine::build_fresh_soon`]).
    Fresh,
}

/// [`can_build`] or [`can_build_kept`], as `read` says.
pub(crate) fn can_build_as(e: &Engine, c: &Car, read: BuildRead) -> QResult<CanBuild> {
    match read {
        BuildRead::Kept => can_build_kept(e, c),
        BuildRead::Fresh => can_build(e, c),
    }
}

/// Record days looked at, newest first, for the readings kept ([`can_build_kept`]): a day whose readings were never
/// kept (its logs came after the car's build was last asked for) is passed over.
const KEPT_LOOK_DAYS: usize = 3 * DAYS;

/// What the car's own frames report of its build as last kept: the readings kept of the newest [`DAYS`] record days
/// that have some (among the newest [`KEPT_LOOK_DAYS`]), whatever logs they were read from (a day whose logs changed
/// since gives what it gave then), and the message its VIN came in. Nothing is decoded or written, the wheel setting's
/// record is left as it is and no look-back starts: the car's own pages bring them up to date ([`can_build`]).
pub(crate) fn can_build_kept(e: &Engine, c: &Car) -> QResult<CanBuild> {
    can_build_kept_of(e, c, &records::meta(e.db(), c.id)?)
}

/// [`can_build_kept`] with the car's meta record as read (by a list, once for the car).
pub(crate) fn can_build_kept_of(e: &Engine, c: &Car, meta: &records::CarMeta) -> QResult<CanBuild> {
    let mut can = CanBuild::default();
    let mut read = 0;
    for &d in meta.days.iter().rev().take(KEPT_LOOK_DAYS) {
        if read == DAYS {
            break;
        }
        if let Some(kept) = records::kept::<BuildDay>(e.db(), NS, &format!("car/{}/day/{d}", c.id))? {
            can.fill_from(&kept.can);
            read += 1;
        }
    }
    can.vin_via = c.vin.as_ref().map(|v| v.via).filter(|v| matches!(v, 0x405 | 0x508));
    Ok(can)
}

/// Record days read for a car's build, each with the wheel code it sent, newest first.
type WheelDays = Vec<(u32, Option<u32>)>;

/// The newest [`DAYS`] record days' build readings brought up to date (a day whose logs changed decoded again and
/// kept), with the meta read and each day's wheel code, newest first; and whether a day's readings kept changed
/// ([`day_build_noting`]).
fn days_build(e: &Engine, c: &Car) -> QResult<(records::CarMeta, CanBuild, WheelDays, bool)> {
    let meta = records::meta(e.db(), c.id)?;
    let mut can = CanBuild::default();
    let mut wheel_days: Vec<(u32, Option<u32>)> = Vec::new();
    let mut changed = false;
    for &d in meta.days.iter().rev().take(DAYS) {
        let (b, day_changed, _) = day_build_noting(e, c, d)?;
        changed |= day_changed;
        if let Some(b) = b {
            wheel_days.push((d, b.wheel_type));
            can.fill_from(&b);
        }
    }
    Ok((meta, can, wheel_days, changed))
}

/// After a lane run of the car's logs that changed a day, or a look at the car ([`crate::Engine::build_fresh_soon`]):
/// the newest days' build readings brought up to date and kept, as [`can_build`] brings them, so the car's Now, which
/// reads them as kept ([`can_build_kept`]), shows the new car's placard. The wheel setting's record and its look-back
/// are left to the car's own pages ([`can_build`]), as before. What the days read give, as [`can_build_kept`] reads it
/// after.
pub(crate) fn can_build_days(e: &Engine, c: &Car) -> QResult<CanBuild> {
    let (_, mut can, _, _) = days_build(e, c)?;
    can.vin_via = c.vin.as_ref().map(|v| v.via).filter(|v| matches!(v, 0x405 | 0x508));
    Ok(can)
}

/// What the car's own frames report of its build: the newest record days' readings, and the message its VIN came in.
/// The wheel setting's record ([`wheel_code`]) is brought up to date with the days read. A day's readings kept that
/// changed here (a car's own pages, MQTT: before the thread that brings the build up to date came to the car) have the
/// car's Now sent by that thread all the same ([`crate::Engine::build_fresh_owed`]), so the stream's last Now never
/// keeps the build from before while `/now` reads the new one.
pub(crate) fn can_build(e: &Engine, c: &Car) -> QResult<CanBuild> {
    let (meta, mut can, wheel_days, changed) = days_build(e, c)?;
    if changed {
        e.build_fresh_owed(c.id);
    }
    let start = {
        // (read, changed and written one at a time with the look-back's own write: neither undoes the other)
        let mut looking = lock(&e.inner.wheel_look_back);
        let mut kept = kept_wheel(e, c.id)?;
        if let Some(w) = next_wheel_code(kept.as_ref().map(|k| k.w), &wheel_days) {
            // the code's first day among the car's stored days before those read, once, as the record is written
            // (the days read may all send it already, as on the first build: their oldest is not the day it
            // changed): on the engine's background threads, as those days may each need decoding, and never here,
            // in a page's request. Kept with the record, in the same write, until it is done.
            let newest = wheel_days.first().map_or(0, |d| d.0);
            let oldest = wheel_days.last().map_or(0, |d| d.0);
            let older: Vec<u32> = meta
                .days
                .iter()
                .rev()
                .copied()
                .filter(|&d| d < oldest && d.saturating_add(LOOK_BACK_DAYS) >= newest)
                .collect();
            let other = wheel_days.iter().any(|&(_, x)| x.is_some_and(|x| x != w.code));
            let look_back = (!older.is_empty() && !other).then(|| LookBack { days: wheel_days.clone(), older });
            let k = KeptWheel { w, look_back };
            records::put(e.db(), NS, &wheel_code_key(c.id), &k)?;
            kept = Some(k);
        }
        // a look-back still to do (its record new, or one cut short by a stop, an error or a crash) starts now
        kept.filter(|k| due(e, &mut looking, c.id, k))
    };
    if let Some(k) = start {
        look_back_soon(e, c.clone(), k);
    }
    can.vin_via = c.vin.as_ref().map(|v| v.via).filter(|v| matches!(v, 0x405 | 0x508));
    Ok(can)
}

/// The wheel setting's record as kept: the record, and the look-back still to do for it.
///
/// It is history the server noted as it read the car's newest days, not a working value made from the logs alone (it
/// remembers a change long after the days read moved past it, and the logs before it may be gone): a full rebuild
/// keeps it as it is (`full::KEPT`, only the days' readings are made again), so the history after a rebuild is the
/// one before it. Which change it holds does not depend on when the builds came while they come at least once in the
/// days read ([`DAYS`] record days): a change away and back between two builds is seen in the days read
/// ([`next_wheel_code`]), and the day a code began before them is looked back for ([`looked_back`], at most
/// [`LOOK_BACK_DAYS`]). A car whose build is not asked for over longer than that (no page, no Overview, no MQTT
/// publish) keeps the change it last saw until the next one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct KeptWheel {
    #[serde(flatten)]
    w: WheelCode,
    /// The look-back for the day its code began ([`looked_back`]) while it is not done: written with the record and
    /// taken off only once the look-back ends with no error and no day lacking a damaged log's readings. A record kept
    /// by an older version has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    look_back: Option<LookBack>,
}

/// What [`looked_back`] looks at: the days read as the record was written (newest first, each one's code) and the
/// car's stored days before them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct LookBack {
    days: Vec<(u32, Option<u32>)>,
    older: Vec<u32>,
}

fn kept_wheel(e: &Engine, car: CarId) -> QResult<Option<KeptWheel>> {
    Ok(records::kept(e.db(), NS, &wheel_code_key(car))?)
}

/// The name the damaged logs a car's last look-back lacked are kept under in memory.
const LACKED: &str = "wheel-look-back-lacked";

/// Which look-back it is, of the code it is for: what [`LACKED`] is kept with.
fn look_back_stamp(code: u32, lb: &LookBack) -> u64 {
    crate::memo::key(&(code, lb))
}

/// Whether the look-back `lb` ran already and lacked only damaged logs that are still the same files: it would find
/// the same again, and read every older day for it at each page that asks for the build.
fn still_lacks(e: &Engine, car: CarId, code: u32, lb: &LookBack) -> bool {
    e.stamped::<Vec<Damaged>>(car, LACKED, 0, look_back_stamp(code, lb))
        .is_some_and(|logs| logs.iter().all(|(n, copy)| copy.is_some() && e.store().version(n) == *copy))
}

/// Whether the look-back of the record `k` is to start now: it has one still to do that can find more than its last
/// run did ([`still_lacks`]), the engine can run it (a runtime, not stopping) and none is under way for the car, which
/// is then marked as having one (`looking`, held).
fn due(e: &Engine, looking: &mut std::collections::HashSet<CarId>, car: CarId, k: &KeptWheel) -> bool {
    k.look_back.as_ref().is_some_and(|lb| !still_lacks(e, car, k.w.code, lb))
        && e.handle().is_ok()
        && !e.is_stopping()
        && looking.insert(car)
}

/// The car's mark in [`crate::Inner::wheel_look_back`], taken off when dropped unless done already: a look-back
/// that panics, or never starts (its thread not made, its job dropped), leaves no mark behind.
struct Looking {
    e: Engine,
    car: CarId,
    done: bool,
}

impl Looking {
    /// Takes the mark off (`looking`: the marks, held).
    fn off(&mut self, looking: &mut std::collections::HashSet<CarId>) {
        looking.remove(&self.car);
        self.done = true;
    }
}

impl Drop for Looking {
    fn drop(&mut self) {
        if !self.done {
            lock(&self.e.inner.wheel_look_back).remove(&self.car);
        }
    }
}

/// Looks back over the car's older days for the day the code of the wheel setting's record `k` began
/// ([`looked_back`]) on a thread of its own, then writes the record found (no look-back left to do) while `k` is
/// still the one kept. Counted as the engine's work meanwhile ([`Engine::idle`]). The car is in
/// [`crate::Inner::wheel_look_back`] (one look-back per car at a time, put there by [`due`]) until it ends. A stop,
/// an error or a panic writes nothing: the record keeps its look-back to do, and the next build starts it again. A
/// damaged log costs its own readings: what the other days show is written, and the look-back stays to do as well,
/// until the log is another file or the server starts again ([`still_lacks`]).
/// A newer record kept meanwhile with a look-back to do has it started as this one ends.
fn look_back_soon(e: &Engine, c: Car, k: KeptWheel) {
    let mut mark = Looking { e: e.clone(), car: c.id, done: false };
    let job: Box<dyn FnOnce() + Send> = Box::new(move || {
        let eng = mark.e.clone();
        let found: Option<Result<(WheelCode, Vec<Damaged>), String>> = match (&k.look_back, eng.is_stopping()) {
            (Some(lb), false) => {
                let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if eng.inner.wheel_look_back_panic.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        #[allow(clippy::panic)]
                        {
                            panic!("a test's panic in the wheel setting's look-back");
                        }
                    }
                    let mut lacked = Vec::new();
                    let w = looked_back(k.w, &lb.days, &lb.older, |d| {
                        // (tests: a day that takes a while)
                        let pause = eng.inner.wheel_look_back_day_pause_ms.load(std::sync::atomic::Ordering::SeqCst);
                        if pause > 0 {
                            std::thread::sleep(std::time::Duration::from_millis(pause));
                        }
                        // (the engine stopping: no further day, nothing written; the look-back stays to do)
                        decoding::go_on()?;
                        let (b, damaged) = day_build(&eng, &c, d)?;
                        lacked.extend(damaged);
                        Ok(b.and_then(|b| b.wheel_type))
                    })?;
                    Ok::<_, super::QueryError>((w, lacked))
                }));
                Some(match run {
                    Ok(r) => r.map_err(|err| err.to_string()),
                    Err(_) => Err("it panicked".into()),
                })
            }
            _ => None,
        };
        let (wrote, next) = {
            let mut looking = lock(&eng.inner.wheel_look_back);
            mark.off(&mut looking);
            match kept_wheel(&eng, c.id) {
                // (the engine stopping: nothing written once its stop may have ended; the look-back stays to do)
                _ if eng.is_stopping() => (Ok(()), None),
                Ok(Some(now)) if now == k => match &found {
                    Some(Ok((w, lacked))) => {
                        let look_back = k.look_back.clone().filter(|_| !lacked.is_empty());
                        let stamp = look_back.as_ref().map(|lb| look_back_stamp(w.code, lb));
                        let done = KeptWheel { w: *w, look_back };
                        let wrote = if done == k {
                            Ok(())
                        } else {
                            records::put(eng.db(), NS, &wheel_code_key(c.id), &done).map_err(|e| e.to_string())
                        };
                        // (only with what it found kept: else the next build's look-back finds it again)
                        if let (Ok(()), Some(stamp)) = (&wrote, stamp) {
                            eng.keep_stamped(c.id, LACKED, 0, stamp, std::sync::Arc::new(lacked.clone()));
                        }
                        (wrote, None)
                    }
                    _ => (Ok(()), None),
                },
                // a newer record was kept meanwhile (no look-back could start for it while this one ran)
                Ok(Some(now)) => (Ok(()), Some(now).filter(|n| due(&eng, &mut looking, c.id, n))),
                Ok(None) => (Ok(()), None),
                Err(err) => (Err(err.to_string()), None),
            }
        };
        // (a look-back ended by the engine stopping is no trouble: the next start's build does it)
        let found = found.filter(|_| !eng.is_stopping());
        for err in [found.and_then(Result::err), wrote.err()].into_iter().flatten() {
            tracing::warn!(car = c.id, "the wheel setting's look-back (tried again at the next build): {err}");
        }
        if let Some(next) = next {
            look_back_soon(&eng, c, next);
        }
    });
    let mut held = lock(&e.inner.wheel_look_back_held);
    match &mut *held {
        Some(jobs) => jobs.push(job),
        None => {
            drop(held);
            start_look_back(e, job);
        }
    }
}

/// Starts a look-back of [`look_back_soon`] on a thread of its own below the server's other threads (as
/// [`Engine::background`], never on the runtime's blocking threads: the look-back's decoding waits on the runtime),
/// counted as the engine's work until it ends. A thread that cannot be made drops the job (its record keeps the
/// look-back to do).
pub(crate) fn start_look_back(e: &Engine, job: Box<dyn FnOnce() + Send>) {
    struct Done(Engine);
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.inner.outstanding_sub();
        }
    }
    // (it writes the data folder by itself: none starts once the engine is stopping, the record keeping its look-back
    // to do for the next start's build, and a stop waits for one under way, [`Engine::stop_writers`])
    let Some(writer) = e.writer() else { return };
    e.inner.outstanding_add();
    let done = Done(e.clone());
    let stopping = e.inner.stopping.clone();
    let spawned = std::thread::Builder::new().name("engine-wheel-look-back".into()).spawn(move || {
        let _done = done;
        let _writer = writer;
        #[cfg(unix)]
        let _ = rustix::process::nice(crate::BACKGROUND_NICE);
        // (the engine stopping ends it before its next day, and stops a decoding under way)
        decoding::with_cancel(stopping, job);
    });
    if let Err(err) = spawned {
        tracing::warn!("the wheel setting's look-back: no thread for it: {err}");
    }
}

fn wheel_code_key(car: CarId) -> String {
    format!("car/{car}/wheel-code")
}

/// The car's wheel setting as its logs have shown it over time (kept apart from the days' readings: those cover only
/// the newest [`DAYS`], and a change would be lost a few days after it).
pub(crate) fn wheel_code(e: &Engine, car: CarId) -> QResult<Option<WheelCode>> {
    Ok(kept_wheel(e, car)?.map(|k| k.w))
}

/// The wheel setting's record once the newest record days were read (`days`: each one's `GTW_wheelType`, newest
/// first), or `None` while it stays as `kept`. A new code is first seen on the oldest of the days read that sends it
/// with no other code between; the code before it is the one an older day read sends, else the one kept.
fn next_wheel_code(kept: Option<WheelCode>, days: &[(u32, Option<u32>)]) -> Option<WheelCode> {
    let mut seen = days.iter().filter_map(|&(d, c)| c.map(|c| (d, c)));
    let (mut first, code) = seen.next()?;
    let mut before = None;
    for (d, c) in seen {
        if c != code {
            before = Some((d, c));
            break;
        }
        first = d;
    }
    let (other_day, before) = (before.map(|b| b.0), before.map(|b| b.1));
    match kept {
        // the code kept, and another one among the days read after the day it was kept from: the car changed away
        // and back between two builds (whenever they came, the days read show it)
        Some(k) if k.code == code && other_day.is_some_and(|d| d >= k.first_seen_day) => {
            Some(WheelCode { code, first_seen_day: first, previous_code: before })
        }
        Some(k) if k.code == code => None,
        Some(k) => Some(WheelCode { code, first_seen_day: first, previous_code: before.or(Some(k.code)) }),
        None => Some(WheelCode { code, first_seen_day: first, previous_code: before }),
    }
}

/// The wheel setting's record `w` about to be written from the days read (`days`, newest first), with the day its
/// code began found among the car's stored days before them (`older`, newest first, at most [`LOOK_BACK_DAYS`] before
/// the newest day read; `code_of` a day's `GTW_wheelType`) when the days read show no other code: the oldest day that
/// sends it with no other code between, and the code before it where an older day sends one. Days that send no code
/// are passed over. It starts from the days read, whatever an earlier look-back that lacked a damaged log found.
fn looked_back(
    mut w: WheelCode,
    days: &[(u32, Option<u32>)],
    older: &[u32],
    mut code_of: impl FnMut(u32) -> QResult<Option<u32>>,
) -> QResult<WheelCode> {
    if days.iter().any(|&(_, c)| c.is_some_and(|c| c != w.code)) {
        return Ok(w);
    }
    if let Some(&(d, _)) = days.iter().rev().find(|(_, c)| *c == Some(w.code)) {
        w.first_seen_day = d;
    }
    for &d in older {
        match code_of(d)? {
            Some(c) if c == w.code => w.first_seen_day = d,
            Some(c) => {
                w.previous_code = Some(c);
                break;
            }
            None => {}
        }
    }
    Ok(w)
}

fn import_key(car: CarId) -> String {
    format!("car/{car}/teslamate")
}

/// What a TeslaMate import said of the car's build (kept when it is imported).
pub(crate) fn put_imported(db: &db::Db, car: CarId, b: &TextBuild) -> crate::Result<()> {
    records::put(db, NS, &import_key(car), b)
}

pub(crate) fn imported(e: &Engine, car: CarId) -> QResult<Option<TextBuild>> {
    Ok(records::get(e.db(), NS, &import_key(car))?)
}

/// The Tesla API's `vehicle_config`, as kept beside its samples.
pub(crate) fn from_api(api: &tesla::ApiMeta) -> TextBuild {
    TextBuild {
        car_type: api.car_type.clone(),
        trim_badging: api.trim_badging.clone(),
        exterior_color: api.exterior_color.clone(),
        wheel_type: api.wheel_type.clone(),
        roof_color: api.roof_color.clone(),
        spoiler_type: api.spoiler_type.clone(),
        right_hand_drive: api.right_hand_drive,
        lfp_battery: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One damaged log among a car's newest costs its own readings: the car's build is still answered.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_damaged_log_does_not_take_the_cars_build_with_it() {
        const NAME: &str = "0dd1000000a4_20260102T010000Z_100.log.xz";
        const FROM: u64 = 1_767_315_600_000;
        let (dir, e) = super::super::dayparts::tests::engine();
        let car = super::super::dayparts::tests::a_car(&e);
        let folder = dir.path().join("data").join("can").join("0dd1000000a4");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(NAME), b"not a sealed file").unwrap();
        assert!(e.store().read_here(NAME).is_err(), "the file is damaged");
        let facts = timeline::LogFacts::new(FROM, FROM + 600_000, timeline::Closed::Rotate);
        let entry = records::LogEntry {
            key: "0dd1000000a4".into(),
            outcome: Outcome::Decoded { facts, samples_from_ms: None, samples_to_ms: None, samples: 0 },
            profile: "tesla-3y".into(),
            rules: 1,
            usable: true,
            status: "verified".into(),
            reason: None,
            done_ms: 1,
            internal_gps: None,
        };
        let day = records::day_of(FROM);
        let mut rec = records::DayRec::default();
        rec.logs.insert(NAME.into(), entry);
        records::put_day(e.db(), car, day, &rec).unwrap();
        records::put_meta(e.db(), car, &records::CarMeta { days: [day].into(), ..records::CarMeta::default() })
            .unwrap();
        let c = e.db().car(car).unwrap().unwrap();
        can_build(&e, &c).unwrap();
        assert!(decode_build(&e, dbc::Profile::from_name("tesla-3y"), NAME).unwrap().is_none());
    }

    /// The record after reading on each of `days` (day, code), as `can_build` does: the newest [`DAYS`] days up to it.
    fn walk(days: &[(u32, u32)]) -> Option<WheelCode> {
        let mut kept = None;
        for i in 0..days.len() {
            let read: Vec<(u32, Option<u32>)> =
                days[..=i].iter().rev().take(DAYS).map(|&(d, c)| (d, Some(c))).collect();
            if let Some(w) = next_wheel_code(kept, &read) {
                kept = Some(w);
            }
        }
        kept
    }

    #[test]
    fn a_wheel_setting_change_is_kept_long_after_the_days_read_have_moved_past_it() {
        // code 16 on days 1-3, 37 from day 5 on: read every day, the change stays known on day 12, long after the
        // newest three days have all been 37
        let days = [(1, 16), (2, 16), (3, 16), (5, 37), (6, 37), (7, 37), (8, 37), (12, 37)];
        assert_eq!(walk(&days), Some(WheelCode { code: 37, first_seen_day: 5, previous_code: Some(16) }));
        // read only now and then: the change is seen whenever the next read comes, from the code kept before it
        let mut kept = next_wheel_code(None, &[(3, Some(16)), (2, Some(16)), (1, Some(16))]);
        assert_eq!(kept, Some(WheelCode { code: 16, first_seen_day: 1, previous_code: None }));
        let w = next_wheel_code(kept, &[(14, Some(37)), (13, Some(37)), (10, Some(37))]);
        assert_eq!(w, Some(WheelCode { code: 37, first_seen_day: 10, previous_code: Some(16) }));
        kept = w;
        // nothing new: the record stays as it is (no write); a day with no reading of the code changes nothing
        assert_eq!(next_wheel_code(kept, &[(15, Some(37)), (14, None), (13, Some(37))]), None);
        assert_eq!(next_wheel_code(kept, &[]), None);
        // changed back: the code before is the one kept
        assert_eq!(
            next_wheel_code(kept, &[(20, Some(16))]),
            Some(WheelCode { code: 16, first_seen_day: 20, previous_code: Some(37) })
        );
        // changed away and back between two builds, both within the days read: the change back is kept (as a
        // build on each day would have kept it), and the next builds keep it as it is
        let w = next_wheel_code(kept, &[(17, Some(37)), (16, Some(16)), (15, Some(37))]);
        assert_eq!(w, Some(WheelCode { code: 37, first_seen_day: 17, previous_code: Some(16) }));
        assert_eq!(walk(&[(10, 37), (11, 37), (12, 37), (15, 37), (16, 16), (17, 37)]), w);
        assert_eq!(next_wheel_code(w, &[(18, Some(37)), (17, Some(37)), (16, Some(16))]), None);
        assert_eq!(next_wheel_code(w, &[(19, Some(37)), (18, Some(37)), (17, Some(37))]), None);
        // another code before the day the kept code was first seen is the change kept already
        let kept = Some(WheelCode { code: 37, first_seen_day: 16, previous_code: Some(16) });
        assert_eq!(next_wheel_code(kept, &[(17, Some(37)), (16, Some(37)), (15, Some(16))]), None);
        // a first record that already sees two codes in its days
        assert_eq!(
            next_wheel_code(None, &[(9, Some(37)), (8, Some(37)), (7, Some(16))]),
            Some(WheelCode { code: 37, first_seen_day: 8, previous_code: Some(16) })
        );
    }

    /// The record `can_build` writes on its first build on `newest`, of a car whose stored days `1..=newest` send
    /// `code(day)` (`None`: no reading that day): the newest [`DAYS`] read, then the days before looked back at.
    fn first_build(newest: u32, code: impl Fn(u32) -> Option<u32>) -> (WheelCode, Vec<u32>) {
        let days: Vec<(u32, Option<u32>)> = (1..=newest).rev().take(DAYS).map(|d| (d, code(d))).collect();
        let w = next_wheel_code(None, &days).unwrap();
        let oldest = days.last().unwrap().0;
        let older: Vec<u32> = (1..oldest).rev().filter(|&d| d + LOOK_BACK_DAYS >= newest).collect();
        let mut asked = Vec::new();
        let w = looked_back(w, &days, &older, |d| {
            asked.push(d);
            Ok(code(d))
        })
        .unwrap();
        (w, asked)
    }

    #[test]
    fn the_first_build_finds_the_day_the_wheel_code_changed_before_the_days_it_reads() {
        // code 16 to day 10, 37 from day 11 (a day with no reading on day 14), first built on day 30: the days read
        // (28-30) all send 37, and the change is found on day 11, the days before it no longer read
        let (w, asked) = first_build(30, |d| {
            if d == 14 {
                None
            } else if d <= 10 {
                Some(16)
            } else {
                Some(37)
            }
        });
        assert_eq!(w, WheelCode { code: 37, first_seen_day: 11, previous_code: Some(16) });
        assert_eq!(asked.last(), Some(&10), "{asked:?}");
        // changed yesterday (day 29, from 16): the days read show it, nothing older is read
        let (w, asked) = first_build(30, |d| Some(if d >= 29 { 37 } else { 16 }));
        assert_eq!(w, WheelCode { code: 37, first_seen_day: 29, previous_code: Some(16) });
        assert!(asked.is_empty(), "{asked:?}");
        // the same code as far back as it looks: its first day the oldest looked at, no code before it
        let (w, asked) = first_build(100, |_| Some(37));
        assert_eq!(w, WheelCode { code: 37, first_seen_day: 40, previous_code: None });
        assert_eq!((asked.first(), asked.last(), asked.len()), (Some(&97), Some(&40), 58));
        // a change found late, from a record kept: the day it began, not the oldest day read
        let kept = Some(WheelCode { code: 16, first_seen_day: 1, previous_code: None });
        let days = [(30, Some(37)), (29, Some(37)), (28, Some(37))];
        let w = next_wheel_code(kept, &days).unwrap();
        let w = looked_back(w, &days, &[27, 26, 25, 24], |d| Ok(Some(if d >= 26 { 37 } else { 16 }))).unwrap();
        assert_eq!(w, WheelCode { code: 37, first_seen_day: 26, previous_code: Some(16) });
    }
}
