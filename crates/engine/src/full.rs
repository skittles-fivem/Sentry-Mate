//! A **full rebuild**: everything the server worked out for a car (or every car) thrown away and made again from the
//! raw inputs it keeps, beside the history in use, then switched to at once. For when the derived history is wrong
//! and nothing else would mend it: a decoder fixed (every stored CAN log decoded again with the DBC and decoder of
//! now), rules changed, or a history that went wrong some other way.
//!
//! **What is made again**: every stored CAN log decoded again (its samples, positions, charge points, firmware
//! fingerprints, the values no CAN message carries are the APIs' and stay as they came); the Tesla API's, TeslaFi's
//! and local TeslaMate's stored data fused in again; the timeline (states, drives, charges, visits, updates found
//! from fingerprints); the pack's day readings (battery and efficiency figures); and every kept working value of the
//! car is dropped (the long periods' day parts, the charges' import fills, the vehicle's build days), so nothing
//! stale is answered (the pages work them out again, and the background pass does it ahead). Places are matched
//! when read and statistics are worked out from the rows, so they follow.
//!
//! **What stays as it is**: the raw inputs (the CAN logs, their sidecars, signatures and trust records, the APIs'
//! stored samples and readings, imported rows: an import's source file is not kept, so its rows are what it left)
//! and everything an owner entered: charge costs (typed or kept from the price then), places and their prices,
//! typed versions and firmware names, the drives' purposes and rules, the car's settings, record and Now, overlap
//! choices, source order, sold status, accounts.
//!
//! **How** ([`Engine::full_rebuild`]): one car at a time, one full rebuild at a time. For each car a shadow db is
//! started ([`db::Db::shadow`]: the car's folder copied without its SMO series, its kept keys copied in), a second
//! engine over it ([`Engine::shadow_of`]) clears what was worked out from CAN logs and decodes every log again as a
//! rebuild does, then works out the pack's day readings, then decodes into it the logs that arrived meanwhile (a
//! catch-up, over and over until a few are left: [`Engine::full_catch_up`]), then the car is switched to it: the
//! inputs' series copied in while the car is in use ([`db::Db::adopt_prepare`]), then under its lock, for seconds, the
//! last few logs that came, what changed in the series since, the swap ([`db::Db::adopt_finish`]) and its records (the
//! derived keys replaced, the kept ones left; the drives and charges made again take the ids they have in the
//! history in use first, so the costs and purposes kept by id stay with them). Until the switch the pages read the
//! old history, and new logs keep going into it as they come; the same logs are in the new history when it goes in,
//! each once (the shadow makes its own SMO series). A failure, a cancel or a crash before the switch leaves it as it
//! was. The job's record is kept (`engine` / `full-rebuild`), so a restart carries on where it was: decoding goes
//! on with the logs the shadow has not recorded, a switch cut off is finished.
//!
//! **A power cut** loses nothing either: the copy is on the disk before the run leaves its copying, everything in the
//! shadow before the swap's note, the car's records before the run notes them switched
//! (`switch_records_done`), and that before the shadow goes; the shadow goes by one rename
//! ([`db::Db::remove_shadow`]), so it is found whole or not at all. What a server from before that may have left half
//! removed or half written is told by what the run's record lacks: the car's records are compared
//! ([`Engine::full_records_there`]), or the car is made again from its copy ([`Engine::full_car_at`]); one whose folder
//! that server may have switched already is then made again whatever is asked meanwhile
//! ([`FullRecord::switch_remake`]), as a switch under way is finished; so is one a run before left half switched
//! ([`Engine::full_half_switched`]).
//!
//! **Its writes** are not waited for one by one while the copy is made, decoded and worked out (most of a run's time
//! on a hard disk): they are put on the disk all at once before the switch, and when the run stops part way (a pause,
//! a stop of the server), [`Engine::full_settle`]. Until then the run's record says the copy is not on the disk
//! ([`Seed::unsynced`]), and whoever finds that (after a kill, a power cut or a failed disk) makes the car again from
//! its copy, its writes waited for that time. So it is only where one sync covers the file system
//! ([`vault::disk::whole_syncs`]); elsewhere each write is waited for. The history in use, the run's record and the
//! switch are never written so.
//!
//! **Versions** ([`derived_version`]): the decoder's version, the timeline's rules and a digest of the DBC sets the
//! history was made with are kept per car (in its record's meta). A server whose decoding differs finds the cars made
//! with another at its start ([`Engine::version_stale`]); their logs are then not decoded again in place for that
//! alone, and a full rebuild is offered (or run by itself, the server's choice: the web side's).
//!
//! **At most once per version, never stacked** ([`Engine::full_rebuild_auto_plan`]): the one a new version calls
//! for is planned once, each car on its own (noted `engine` / `full-auto`, and `full-auto-cars` while a car's
//! re-dating holds its plan back: a plain restart plans nothing), with a grace before it starts (start now, tonight or
//! pause: [`Engine::full_rebuild_when`]). A car's new version is noted only when its switch is done. A restart under
//! way carries on where it was; one after an update that changed the version again carries its cars still to do on in
//! the same run, and the other cars now out of date join it as they are planned ([`Engine::full_resume`]). An admin's
//! ask while one runs joins it
//! (its cars added, its cause noted): one run, never two back to back. Each run says why it runs ([`Cause`]) and is
//! kept in the rebuilds' history when it ends ([`crate::history`]).

use crate::jobs::JobState;
use crate::records::{self, CarMeta, NS};
use crate::versions::{self, Cause};
use crate::{Engine, Event, Result, Work, lock, now_ms};
use db::Db;
use model::{CarId, Source};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The shadow's folder in the data folder (a dot first: a move or an export never carries it).
pub const SHADOW: &str = ".full-rebuild";
/// The logs that came during a car's run left for its switch to decode under its hold, at most: the catch-up before
/// the switch goes on until no more are left ([`Engine::full_catch_up`]).
pub const CATCH_UP_LAST: usize = 5;
/// Times the switch, once it has the car, lets it go again to decode the logs that came while it waited for it (more
/// than [`CATCH_UP_LAST`]) with the car not held ([`Engine::full_switch`]).
const CATCH_UP_ROUNDS: u32 = 3;
/// The logs the switch decodes under its hold at most, however many came while it waited for the car (once it let the
/// car go [`CATCH_UP_ROUNDS`] times): the rest are decoded into the new history right after the switch, in place.
pub const CATCH_UP_HELD_MAX: usize = 4 * CATCH_UP_LAST;

/// How long the switch's look under its hold of the car waits for a key the judge holds (a long judging of every log
/// of it, a re-pin's or an owner's choice to use unsigned logs, holds it for minutes): past that the car is let go
/// and the key read without it ([`Engine::full_switch`]).
const HELD_JUDGE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Logs a catch-up decodes into the new history: each one's start, key and name, oldest first.
type Pending = Vec<(u64, String, String)>;
/// Kept in the shadow once its days are worked out whole: a pause or a stop in the catch-up after them does not work
/// them out again.
const DAYS_DONE_KEY: &str = "full-days-done";
/// Kept in the shadow: every log the judge judged before this time is in the shadow already (decoded by its decoding,
/// or by a catch-up pass that went through all it found), so a catch-up looks only at the logs judged since
/// ([`Engine::full_pending`]). Set when the car is copied, moved on after each whole pass.
const CATCH_UP_SINCE_KEY: &str = "full-catch-up-since";
/// How far before a book's read the next catch-up looks again: a log's record is written a moment after it is judged.
const CATCH_UP_SLACK_MS: u64 = 60_000;
/// The job's record.
const KEY: &str = "full-rebuild";
/// A job's errors kept at most.
const MAX_ERRORS: usize = 50;
/// No progress for this long while running: the status says it is stalled.
pub const STALL_MS: u64 = 120_000;
/// A test's stop of the worker (see [`Engine::full_rebuild_crash_at`]).
pub(crate) const CRASHED: &str = "stopped as by a crash, for a test";
/// The worker's stop when the server is stopping ([`Engine::stopping`]): its run is left as it stands.
pub(crate) const STOPPING: &str = "the server is stopping: the full rebuild carries on at the next start";

/// Whether `err` is a stop that leaves the run as it stands for the next start (not a failure of the run).
pub(crate) fn left_for_restart(err: &crate::Error) -> bool {
    let s = err.to_string();
    // (a db's test crash too: `db::Error::Crashed`, the renames of a switch cut off as by a kill)
    s.contains(CRASHED) || s.contains(STOPPING) || matches!(err, crate::Error::Db(db::Error::Crashed(_)))
}

/// A test's hook at the worker's end ([`Engine::full_rebuild_exit_hook`]).
pub type ExitHook = Arc<dyn Fn() + Send + Sync>;
/// Called by a full rebuild's catch-up before each log it decodes the car not held, with how many it decoded before in
/// that catch-up; `true` stops the worker there as a crash would (tests).
pub type CatchUpHook = Arc<dyn Fn(u64) -> bool + Send + Sync>;
/// The job's record is written at most this often while it moves on (and at every phase).
const NOTE_EVERY_MS: u64 = 2_000;
/// The logs of one run of a full rebuild's windows at most ([`Engine::full_by_day`]): a day of a car in sentry mode
/// is about 1,250 tiny logs, a day of one-minute logs 1,440; a window holds its logs' samples about twice.
pub const FULL_RUN_LOGS: usize = 3_000;
/// The version whose automatic full rebuild was planned (once per version).
const AUTO_KEY: &str = "full-auto";
/// The cars whose automatic full rebuild was planned for a version (with that version) while another car out of date
/// waited for a re-dating of its data: each car is planned once, on its own ([`Engine::full_rebuild_auto_plan`]).
const AUTO_CARS_KEY: &str = "full-auto-cars";
/// How long a new version's full rebuild waits before it starts by itself (an admin can start it now, put it off
/// until tonight or pause it meanwhile).
pub const AUTO_GRACE_MS: u64 = 10 * 60_000;
/// "Tonight": this hour, local time of the server's default zone.
pub const TONIGHT_HOUR: u32 = 2;

/// The next [`TONIGHT_HOUR`] o'clock after `now` (ms) in `zone`.
pub fn tonight_ms(now: u64, zone: &str) -> u64 {
    let tz = crate::tz::zone(zone);
    let day = crate::tz::date(now, tz);
    for d in [day, day.succ_opt().unwrap_or(day), day.succ_opt().and_then(|d| d.succ_opt()).unwrap_or(day)] {
        // that hour on the local clock (not hours after midnight: a night the clocks change has 23 or 25 hours, and
        // some zones move by half an hour); an hour the clocks skip is the first moment after it
        let Some(wall) = d.and_hms_opt(TONIGHT_HOUR, 0, 0) else { continue };
        let at = match chrono::TimeZone::from_local_datetime(&tz, &wall) {
            chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) => t.timestamp_millis(),
            chrono::LocalResult::None => {
                let mut later = wall;
                let mut found = None;
                for _ in 0..180 {
                    later += chrono::Duration::minutes(1);
                    if let Some(t) = chrono::TimeZone::from_local_datetime(&tz, &later).earliest() {
                        found = Some(t.timestamp_millis());
                        break;
                    }
                }
                let Some(t) = found else { continue };
                t
            }
        };
        let at = u64::try_from(at).unwrap_or(0);
        if at > now {
            return at;
        }
    }
    now.saturating_add(86_400_000)
}

/// The decoding and rules a history is made with: the decoder's version, the timeline's rules and a digest of the
/// DBC sets as parsed ([`sets_digest`]). A server that would decode stored logs otherwise has another.
pub fn derived_version() -> String {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        let dbc = sets_digest(&[dbc::Profile::Tesla3Y, dbc::Profile::TeslaSxLegacy].map(|p| (p.name(), p.dbc())));
        format!("decode-{}.rules-{}.dbc-{dbc}", records::DECODE_VERSION, timeline::RULES_VERSION)
    })
    .clone()
}

/// The digest of DBC sets (each with its name) in [`derived_version`]: of every message as parsed, without the signals
/// no stored history is made of ([`dbc::NOT_IN_HISTORY`]), so adding one of those makes no history again.
fn sets_digest(sets: &[(&str, &dbc::Dbc)]) -> String {
    let mut h = Sha256::new();
    for (name, d) in sets {
        h.update(name.as_bytes());
        let mut ids: Vec<&u32> = d.messages.keys().collect();
        ids.sort();
        for id in ids {
            let mut m = d.messages[id].clone();
            m.signals.retain(|s| !dbc::NOT_IN_HISTORY.contains(&(s.message_id, s.name.as_str())));
            h.update(format!("{m:?}").as_bytes());
        }
    }
    h.finalize()[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// The version a car's history was made with (none kept: made before versions were kept, or no log decoded yet).
pub fn car_version(db: &Db, car: CarId) -> Result<Option<String>> {
    Ok(records::meta(db, car)?.version)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Waiting for its turn (the first car not started yet).
    Queued,
    /// The car's raw inputs copied beside its history.
    Copying,
    /// Every stored CAN log decoded again.
    Decoding,
    /// The pack's day readings worked out.
    Days,
    /// The car switched to the new history.
    Switching,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FullStatus {
    Running,
    Done,
    Failed,
    Cancelled,
}

/// A step of a car's switch to its new history ([`FullRecord::switch_step`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchStep {
    /// Waiting for the car's lock (held by a job or the car's live work: [`FullRecord::switch_waiting_for`]).
    WaitingForLock,
    /// The rows an import put in the history in use, carried into the new one.
    CarryingImports,
    /// The drives and charges made again given the ids they have in the history in use.
    KeepingIds,
    /// The inputs' series (the APIs' and the imports') copied into the new history ([`FullRecord::switch_bytes`]).
    CopyingSeries,
    /// The car's folder swapped for the new one.
    Swapping,
    /// The car's records switched.
    Records,
    /// What follows a switch asked for (the logs that came meanwhile, the API data, the days ahead).
    AfterSwitch,
}

/// A switch stopped by a panic of its worker (or by an error once the car's folder was switched) is tried again this
/// many times, then the run fails.
pub const SWITCH_ATTEMPTS: u32 = 5;
/// The wait before the first try again of a switch (doubled each time, at most [`RETRY_MAX_MS`]).
pub const RETRY_BASE_MS: u64 = 30_000;
const RETRY_MAX_MS: u64 = 10 * 60_000;

/// A test's stop of the switch at a step ([`Engine::full_rebuild_switch_test`]).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchTest {
    /// The worker panics there, this many times.
    Panic(u32),
    /// It waits there until the test changes this.
    Hold,
    /// It stops there as a stop of the server would (once).
    Crash,
    /// It fails there with an error (once).
    Fail,
    /// At [`SwitchStep::Records`] only: it stops as a stop of the server would, half way through the records (the
    /// derived keys deleted, the new ones not written).
    CrashMidway,
    /// At [`SwitchStep::Records`] only: the worker panics half way through the records, this many times.
    PanicMidway(u32),
    /// At [`SwitchStep::Records`] only: it fails with an error (once) just after the records are switched, before
    /// the shadow goes.
    FailAfter,
}

/// Why a full rebuild runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// An admin asked for it.
    Owner,
    /// The server's decoding changed since the history was made.
    Version,
}

/// Why a full rebuild under way does not go on now: it waits (`until_ms`) or is paused (no end).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub kind: HoldKind,
    pub until_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldKind {
    /// A new version's, planned: it starts after a short grace unless an admin chooses otherwise.
    Grace,
    /// Put off until tonight.
    Tonight,
    /// Paused until an admin starts it again.
    Paused,
}

impl Hold {
    /// Whether it still holds at `now`.
    pub fn holds(&self, now: u64) -> bool {
        self.until_ms.is_none_or(|u| now < u)
    }
}

/// When a full rebuild under way goes on ([`Engine::full_rebuild_when`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Now,
    /// At this time (ms): tonight.
    Tonight(u64),
    Pause,
}

/// Something that went wrong, said so a person can read it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FullError {
    pub car: Option<CarId>,
    /// The log it is about, when one.
    pub log: Option<String>,
    pub message: String,
    pub at_ms: u64,
}

/// One car of a run ([`FullRecord::parts`], in the order of its `cars`): when and why it was taken in, and how it
/// ended. What a run shows an account that does not see every car is made of its cars' parts alone
/// ([`crate::full_view`]): a run of their cars alone, whatever other cars the run holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CarPart {
    pub car: CarId,
    /// When the ask that took it in came (the run's start for a car it held from the start).
    pub taken_ms: u64,
    /// Why it was taken in (its first ask's).
    pub reason: Reason,
    /// The asks that took it in, each once.
    #[serde(default)]
    pub causes: Vec<Cause>,
    /// How it ended (`None` while it is still to do).
    #[serde(default)]
    pub end: Option<PartEnd>,
    /// The audit log has its end.
    #[serde(default)]
    pub audited_end: bool,
    /// Made up for a run kept by the server before cars had parts ([`FullRecord::mend_parts`]): when and why the car
    /// was taken in are not known (the run's are put), so it is shown only to an account that sees every car of the
    /// run ([`crate::full_view`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mended: bool,
    /// What holds its turn: a new version's grace when its ask joined a run under way, as a run of it planned alone
    /// would wait (the run waits for it only when every car still to do waits: [`FullRecord::hold_now`]; else a car
    /// that waits nothing goes first, [`FullRecord::turn_at`]). Gone once an admin asks for the car or starts the run
    /// now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<Hold>,
    /// Put off until tonight or paused by an admin who sees every car while the car was still to do
    /// ([`FullRecord::when_at`]), as a run of it alone would wait: it comes before its grace. The car keeps its turn
    /// while it waits (the run waits with it): a car taken in after that waits none of it of its own, but waits for
    /// its turn behind it (queued). Gone once an admin asks for the car or starts the run now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<Hold>,
}

impl CarPart {
    /// A car taken in at `now` for an ask (`reason`, `causes`), still to do.
    pub fn asked(car: CarId, now: u64, reason: Reason, causes: Vec<Cause>) -> CarPart {
        CarPart {
            car,
            taken_ms: now,
            reason,
            causes,
            end: None,
            audited_end: false,
            mended: false,
            hold: None,
            wait: None,
        }
    }

    /// What holds its turn at `now`: put off or paused before its own grace.
    pub fn waits_at(&self, now: u64) -> Option<Hold> {
        self.wait.filter(|h| h.holds(now)).or(self.hold.filter(|h| h.holds(now)))
    }
}

/// How a car's part of a run ended, and its own counts then (as [`FullRecord`]'s, of that car alone).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartEnd {
    /// `Done` (switched, or a car removed meanwhile), `Failed` (the run failed on it), `Cancelled` (the run was
    /// cancelled or failed before it was done).
    pub status: FullStatus,
    pub at_ms: u64,
    pub logs_done: u64,
    pub logs_total: u64,
    pub logs_failed: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub days_done: u64,
    pub days_total: u64,
    /// The run's last progress when it ended (the car's own).
    pub last_progress_ms: u64,
}

impl PartEnd {
    /// A car still to do, cancelled at `now` before its turn: nothing of it done.
    fn cancelled_at(now: u64) -> PartEnd {
        PartEnd {
            status: FullStatus::Cancelled,
            at_ms: now,
            logs_done: 0,
            logs_total: 0,
            logs_failed: 0,
            bytes_done: 0,
            bytes_total: 0,
            days_done: 0,
            days_total: 0,
            last_progress_ms: now,
        }
    }
}

/// What a car's history looked like when its shadow was started, to tell what changed meanwhile.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Seed {
    /// The newest data of each API input then.
    api_last: Vec<Option<u64>>,
    /// The API data noted on the history in use then, not yet built into it: the new history is built with all
    /// the stored API data, so the switch carries only what is noted after this.
    #[serde(default)]
    api_dirty: Option<Vec<(u64, u64)>>,
    /// The copy was on the disk before this was kept, and its shadow only ever goes whole: not so of a run an older
    /// server seeded (or wrote the record of since).
    #[serde(default)]
    on_disk: bool,
    /// The copy is being worked on with its writes not waited for ([`vault::disk::hold_syncs`]), not settled yet: any
    /// of it may be lost, so it is gone on from only by the worker that writes it. Found so by another (the server
    /// killed, the power gone, the disk failed as it was settled), the car is made again from its copy. `on_disk` is
    /// then not set, so an older server does the same.
    #[serde(default)]
    unsynced: bool,
}

/// A full rebuild as it is kept (and answered).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FullRecord {
    pub id: u64,
    /// Every car, or the one asked for.
    pub all: bool,
    pub cars: Vec<CarId>,
    /// The car under way (an index into `cars`; `cars.len()` once all are done).
    pub index: usize,
    pub phase: Phase,
    pub status: FullStatus,
    pub reason: Reason,
    /// Who asked (an account's name), for the audit log.
    pub by: Option<String>,
    pub version: String,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    /// When the car under way, and its phase, started.
    pub car_started_ms: u64,
    pub phase_started_ms: u64,
    /// The logs and their bytes, done and in all (adding up over the cars, each counted as it starts); the days
    /// of the pack readings, the same.
    pub logs_done: u64,
    pub logs_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub days_done: u64,
    pub days_total: u64,
    /// Bytes copied beside the history for the car under way.
    pub bytes_copied: u64,
    /// The logs done since this run (or this restart) of the phase began: the rate is of those.
    #[serde(default)]
    pub base_logs: u64,
    #[serde(default)]
    pub base_bytes: u64,
    #[serde(default)]
    pub base_days: u64,
    /// The counts when the car under way began (the cars before it): what a restart counts the car's own logs on
    /// top of.
    #[serde(default)]
    pub car_base_logs: u64,
    #[serde(default)]
    pub car_base_bytes: u64,
    #[serde(default)]
    pub car_base_failed: u64,
    pub last_progress_ms: u64,
    /// The logs that could not be worked on, in all (`errors` keeps the first ones only).
    #[serde(default)]
    pub logs_failed: u64,
    pub errors: Vec<FullError>,
    /// Why it failed.
    pub error: Option<String>,
    /// An admin asked it to stop.
    pub cancel: bool,
    /// The audit log has its end.
    pub audited_end: bool,
    #[serde(default)]
    seed: Seed,
    /// Why it runs: every ask it took in.
    #[serde(default)]
    pub causes: Vec<Cause>,
    /// What held the whole run, as the server kept it before each car had its own ([`CarPart::hold`],
    /// [`CarPart::wait`]): put on the cars still to do when read ([`FullRecord::mend_parts`]), never kept again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<Hold>,
    /// Test only: fail at this phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fail_at: Option<Phase>,
    /// The car under way was switched with its keys or source order changed during the run: the whole rebuild owed
    /// for it (kept from just before its shadow goes until the next car, so a stop between them still owes it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    switch_redo: bool,
    /// The car under way's records are switched, on the disk: what its shadow held is not needed any more.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) switch_records_done: bool,
    /// The car under way may be half switched (its new folder in place, its records not), by an older server with a
    /// shadow not to be trusted or by a run before this one that failed: it is made again from its copy, and no cancel or pause stops that before it is
    /// switched (its history is not whole until then).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) switch_remake: bool,
    /// The copy of the car under way was lost with its writes not on the disk ([`Seed::unsynced`]): what is made now
    /// waits for the disk as it goes, so one power cut after another never starts the car over each time.
    #[serde(default)]
    sync_each: bool,
    /// The step of the switch under way (while switching), each noted as it starts.
    #[serde(default)]
    pub switch_step: Option<SwitchStep>,
    /// What the switch waits for while it waits for the car's lock (the job or the live work holding it).
    #[serde(default)]
    pub switch_waiting_for: Option<String>,
    /// Bytes of the inputs' series copied into the new history while switching.
    #[serde(default)]
    pub switch_bytes: u64,
    /// The switch's attempts that ended in an error or a panic of its worker (tried again until
    /// [`SWITCH_ATTEMPTS`]).
    #[serde(default)]
    pub switch_attempts: u32,
    /// When the switch is tried again after its last attempt stopped (a worker's panic, or an error once the car's
    /// folder was switched).
    #[serde(default)]
    pub retry_at_ms: Option<u64>,
    /// It failed with the car under way half switched (its new folder in place, its records not): the old history
    /// was not kept; starting it again finishes the switch.
    #[serde(default)]
    pub switch_unfinished: bool,
    /// Each car of `cars`, in the same order ([`CarPart`]).
    #[serde(default)]
    pub parts: Vec<CarPart>,
    /// The asks taken while it was being cancelled: they start the next run once it has ended (an ask is never
    /// refused for a run under way, which would tell whoever asked of it).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued: Vec<CarPart>,
    /// Who asked for the asks kept (`queued`; the first admin's): the next run's `by`, never this one's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_by: Option<String>,
    /// The asks kept were of every car: the next run's `all`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued_all: bool,
    /// The days counted when the car under way began (the cars before it).
    #[serde(default)]
    pub car_base_days: u64,
}

impl FullRecord {
    /// A new run of these asks (each car with its causes), started at `now`, held by `hold`, each car's own: a new
    /// version's grace ([`CarPart::hold`]) or what an admin of every car chose (paused, tonight: [`CarPart::wait`]),
    /// so an admin's ask for one car ends that car's alone.
    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        id: u64,
        asks: Vec<(CarId, Vec<Cause>)>,
        all: bool,
        reason: Reason,
        by: Option<String>,
        hold: Option<Hold>,
        version: String,
        now: u64,
    ) -> FullRecord {
        let mut causes = Vec::new();
        for (_, cs) in &asks {
            for c in cs {
                Cause::add(&mut causes, c.clone());
            }
        }
        let grace = hold.filter(|h| h.kind == HoldKind::Grace);
        let wait = hold.filter(|h| h.kind != HoldKind::Grace);
        let parts: Vec<CarPart> = asks
            .into_iter()
            .map(|(car, causes)| CarPart { hold: grace, wait, ..CarPart::asked(car, now, reason, causes) })
            .collect();
        FullRecord {
            id,
            all,
            cars: parts.iter().map(|p| p.car).collect(),
            index: 0,
            phase: Phase::Queued,
            status: FullStatus::Running,
            reason,
            by,
            version,
            started_ms: now,
            finished_ms: None,
            car_started_ms: now,
            phase_started_ms: now,
            logs_done: 0,
            logs_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            days_done: 0,
            days_total: 0,
            bytes_copied: 0,
            base_logs: 0,
            base_bytes: 0,
            base_days: 0,
            car_base_logs: 0,
            car_base_bytes: 0,
            car_base_failed: 0,
            last_progress_ms: now,
            logs_failed: 0,
            errors: Vec::new(),
            error: None,
            cancel: false,
            audited_end: false,
            seed: Seed::default(),
            causes,
            hold: None,
            fail_at: None,
            switch_redo: false,
            switch_records_done: false,
            switch_remake: false,
            sync_each: false,
            switch_step: None,
            switch_waiting_for: None,
            switch_bytes: 0,
            switch_attempts: 0,
            retry_at_ms: None,
            switch_unfinished: false,
            parts,
            queued: Vec::new(),
            queued_by: None,
            queued_all: false,
            car_base_days: 0,
        }
    }

    /// The next run, of the asks taken while this one was being cancelled (`None`: there were none). Each car keeps
    /// when and why it was taken in, and its own grace.
    pub fn from_queue(&self, id: u64, version: String, now: u64) -> Option<FullRecord> {
        if self.queued.is_empty() {
            return None;
        }
        let first = self.queued.iter().min_by_key(|p| p.taken_ms)?;
        let mut r = FullRecord::begin(
            id,
            Vec::new(),
            self.queued_all,
            first.reason,
            self.queued_by.clone(),
            None,
            version,
            now,
        );
        r.cars = self.queued.iter().map(|p| p.car).collect();
        r.parts = self.queued.clone();
        for p in &r.parts {
            for c in &p.causes {
                Cause::add(&mut r.causes, c.clone());
            }
        }
        r.turn_at(now);
        Some(r)
    }

    /// Takes an ask in while it runs (at `now`): each car not still to do is added (one this run did already is
    /// done again, as a run of its own would do it: a new version's ask names only cars out of date), and the
    /// causes noted on each car asked for. An admin's ask has each car asked for go on now (its grace, and a pause or
    /// a "tonight" an admin who sees every car put on it, end: never another car's). A new version's ask held
    /// (`hold`, its grace) holds the turns of the cars it adds, as a run of them planned alone would wait. A car
    /// added waits no pause or "tonight" of its own (those are of the cars still to do when chosen,
    /// [`FullRecord::when_at`]), but its turn comes after the cars before it: one of them put off or paused keeps its
    /// turn, and the car added waits for it (queued).
    pub fn take_in(
        &mut self,
        asks: Vec<(CarId, Vec<Cause>)>,
        all: bool,
        reason: Reason,
        by: Option<String>,
        hold: Option<Hold>,
        now: u64,
    ) {
        self.mend_parts();
        let left = self.index.min(self.cars.len());
        let asks_current = all || self.car().is_some_and(|c| asks.iter().any(|(a, _)| *a == c));
        for (car, causes) in asks {
            for c in &causes {
                Cause::add(&mut self.causes, c.clone());
            }
            let pending = (left..self.cars.len()).find(|i| self.cars[*i] == car);
            match pending {
                // an admin's ask for a car still to do in a run kept by the server before cars had parts (its part
                // made up with the run's start and causes, shown only to whoever sees every car of it): the car's part
                // is of this ask from now on, so the run that will make it is theirs to see (taken in now, or when
                // its turn began for the car under way), and its end is owed to the audit log on the car
                Some(i) if reason == Reason::Owner && self.parts[i].mended && self.cars.iter().any(|c| *c != car) => {
                    let begun = i == self.index && self.phase != Phase::Queued;
                    let p = &mut self.parts[i];
                    p.mended = false;
                    p.taken_ms = if begun { self.car_started_ms.min(now) } else { now };
                    p.reason = reason;
                    p.causes = Vec::new();
                    for c in causes {
                        Cause::add(&mut p.causes, c);
                    }
                    p.hold = None;
                    p.wait = None;
                    p.audited_end = false;
                }
                Some(i) => {
                    for c in causes {
                        Cause::add(&mut self.parts[i].causes, c);
                    }
                }
                None => {
                    self.cars.push(car);
                    let mut p = CarPart::asked(car, now, reason, causes);
                    p.hold = hold.filter(|h| reason == Reason::Version && h.kind == HoldKind::Grace);
                    self.parts.push(p);
                }
            }
            // an admin's ask: the car goes on now, every part of it still to do (a car made again after the others
            // too, as an update mid-switch adds it)
            if reason == Reason::Owner {
                for p in self.parts.iter_mut().skip(left).filter(|p| p.car == car && p.end.is_none()) {
                    p.hold = None;
                    p.wait = None;
                }
            }
        }
        self.all |= all;
        if reason == Reason::Owner {
            if self.by.is_none() {
                self.by = by;
            }
            // an admin's ask for the car under way: its switch waiting to be tried again is tried now (never on
            // another car's ask: its admins would see the wait end early)
            if asks_current {
                self.retry_at_ms = None;
            }
        }
        // (a car asked for that waits nothing goes before one whose turn waits)
        self.turn_at(now);
    }

    /// Keeps an ask that came while it is being cancelled (at `now`), for the next run: of every car (`all`), each
    /// car it adds held by a new version's grace (`hold`) as it would have started alone, until an admin asks for
    /// that car (another car's ask never ends it).
    pub fn queue(
        &mut self,
        asks: Vec<(CarId, Vec<Cause>)>,
        all: bool,
        reason: Reason,
        by: Option<String>,
        hold: Option<Hold>,
        now: u64,
    ) {
        self.queued_all |= all;
        for (car, causes) in asks {
            match self.queued.iter_mut().find(|p| p.car == car) {
                Some(p) => {
                    for c in causes {
                        Cause::add(&mut p.causes, c);
                    }
                    if reason == Reason::Owner {
                        p.hold = None;
                    }
                }
                None => {
                    let mut p = CarPart::asked(car, now, reason, causes);
                    p.hold = hold.filter(|h| reason == Reason::Version && h.kind == HoldKind::Grace);
                    self.queued.push(p);
                }
            }
        }
        // (whoever asked starts the next run: this one stays whoever's it was)
        if self.queued_by.is_none() && reason == Reason::Owner {
            self.queued_by = by;
        }
    }

    /// The parts of a record kept before cars had them: each car taken in at the run's start, for its reason and
    /// causes; the cars before the one under way done, the rest ended as the run did (once it ended).
    pub(crate) fn mend_parts(&mut self) {
        // (a run of one car, maybe made again in it: its counts are the car's own, its last part's)
        let one_car = !self.all && self.cars.iter().all(|c| self.cars.first() == Some(c));
        let last = self.cars.len().saturating_sub(1);
        if self.parts.is_empty() && self.running() && self.car_base_days == 0 {
            // the days the cars before the one under way counted (kept by the server before only as its step's
            // start): from its step's start before its switch, none known of it once switching (its own days then 0,
            // never the cars' before it)
            self.car_base_days = if self.phase == Phase::Switching { self.days_done } else { self.base_days };
        }
        while self.parts.len() < self.cars.len() {
            let i = self.parts.len();
            let status = if i < self.index {
                Some(FullStatus::Done)
            } else if self.running() {
                None
            } else if self.status == FullStatus::Done || (i == self.index && self.status == FullStatus::Failed) {
                Some(self.status)
            } else {
                Some(FullStatus::Cancelled)
            };
            let at_ms = if i < self.index { self.started_ms } else { self.finished_ms.unwrap_or(self.started_ms) };
            // (when and why each car was taken in is not known: the run's, shown only to whoever sees all its cars)
            self.parts.push(CarPart {
                mended: true,
                hold: None,
                wait: None,
                car: self.cars[i],
                taken_ms: self.started_ms,
                reason: self.reason,
                causes: self.causes.clone(),
                end: status.map(|status| {
                    let ended = PartEnd {
                        status,
                        at_ms,
                        logs_done: 0,
                        logs_total: 0,
                        logs_failed: 0,
                        bytes_done: 0,
                        bytes_total: 0,
                        days_done: 0,
                        days_total: 0,
                        last_progress_ms: at_ms,
                    };
                    if !one_car || i != last {
                        return ended;
                    }
                    PartEnd {
                        logs_done: self.logs_done,
                        logs_total: self.logs_total,
                        logs_failed: self.logs_failed,
                        bytes_done: self.bytes_done,
                        bytes_total: self.bytes_total,
                        days_done: self.days_done,
                        days_total: self.days_total,
                        last_progress_ms: self.last_progress_ms,
                        ..ended
                    }
                }),
                // (what the audit log has of it, as the server before wrote it, one entry once a run ended: for a run
                // of more cars, on no car, which tells its cars' ends too, those still to do included (when each was
                // taken in is not known: a car's own entry would time it from the whole run's start); for a run of
                // one car its car's, its last part's alone, owed until the audit log has the run's end)
                audited_end: !one_car || i != last || (status.is_some() && self.audited_end),
            });
        }
        self.parts.truncate(self.cars.len());
        // (a hold kept on the whole run by the server before, a new version's grace or a pause or "tonight" of an admin
        // who sees every car: each car still to do waits it as its own)
        if let Some(h) = self.hold.take()
            && self.running()
        {
            for p in self.parts.iter_mut().skip(self.index).filter(|p| p.end.is_none()) {
                match h.kind {
                    HoldKind::Grace => p.hold = p.hold.or(Some(h)),
                    HoldKind::Tonight | HoldKind::Paused => p.wait = Some(h),
                }
            }
        }
    }

    /// A run of more cars kept by the server before cars had parts, under way: each car still to do (its part made up
    /// with the whole run's start and causes, any car's: [`CarPart::mended`]) is from `now` on a run of its own, as an
    /// admin's ask for it makes it ([`FullRecord::take_in`]): taken in now (the car under way when its turn began),
    /// for what is known of the car alone (`of`: its reason and causes), its end owed on the car. So an account that
    /// sees only some of the run's cars is shown its car still to do as a run of theirs (its rebuild and repairs
    /// refused as for one), never a run hidden from them that still refuses them. Whether a part changed.
    pub fn own_mended_at(&mut self, now: u64, of: impl Fn(CarId) -> (Reason, Vec<Cause>)) -> bool {
        let many = self.cars.iter().any(|c| self.cars.first() != Some(c));
        if !self.running() || !many {
            return false;
        }
        let begun = (self.phase != Phase::Queued).then_some(self.index);
        let car_started = self.car_started_ms;
        let mut changed = false;
        for (i, p) in self.parts.iter_mut().enumerate().filter(|(_, p)| p.mended && p.end.is_none()) {
            let (reason, causes) = of(p.car);
            p.mended = false;
            p.taken_ms = if begun == Some(i) { car_started.min(now) } else { now };
            p.reason = reason;
            p.causes = causes;
            p.audited_end = false;
            changed = true;
        }
        changed
    }

    /// The car under way's own counts (on top of the cars before it), as its part would end `status` at `now`.
    fn part_end(&self, status: FullStatus, now: u64) -> PartEnd {
        PartEnd {
            status,
            at_ms: now,
            logs_done: self.logs_done.saturating_sub(self.car_base_logs),
            logs_total: self.logs_total.saturating_sub(self.car_base_logs),
            logs_failed: self.logs_failed.saturating_sub(self.car_base_failed),
            bytes_done: self.bytes_done.saturating_sub(self.car_base_bytes),
            bytes_total: self.bytes_total.saturating_sub(self.car_base_bytes),
            days_done: self.days_done.saturating_sub(self.car_base_days),
            days_total: self.days_total.saturating_sub(self.car_base_days),
            last_progress_ms: self.last_progress_ms,
        }
    }

    /// The car under way is done (switched, or removed meanwhile): its part ends, the record moves on to the next
    /// car (the counts go on adding up over the cars).
    pub fn next_car_at(&mut self, now: u64) {
        self.mend_parts();
        let end = self.part_end(FullStatus::Done, now);
        if let Some(p) = self.parts.get_mut(self.index)
            && p.end.is_none()
        {
            p.end = Some(end);
        }
        self.index += 1;
        self.phase = Phase::Queued;
        self.car_started_ms = now;
        self.phase_started_ms = now;
        self.bytes_copied = 0;
        self.car_base_logs = self.logs_done;
        self.car_base_bytes = self.bytes_done;
        self.car_base_failed = self.logs_failed;
        self.car_base_days = self.days_done;
        self.switch_redo = false;
        self.switch_records_done = false;
        self.switch_remake = false;
        self.sync_each = false;
        self.switch_step = None;
        self.switch_waiting_for = None;
        self.switch_bytes = 0;
        self.switch_attempts = 0;
        self.retry_at_ms = None;
        self.turn_at(now);
    }

    /// The car under way goes on to `phase` at `now`.
    pub fn phase_at(&mut self, phase: Phase, now: u64) {
        self.phase_started_ms = now;
        self.last_progress_ms = now;
        self.switch_waiting_for = None;
        self.base_logs = self.logs_done;
        self.base_bytes = self.bytes_done;
        // (a restart in the days works out all the car's days again: counted from where the car's began)
        if self.phase != phase || phase != Phase::Days {
            self.base_days = self.days_done;
        }
        self.phase = phase;
    }

    /// The run ends `status` at `now`: the car under way's part ends so too (cancelled for a run done), the cars
    /// still to do cancelled.
    pub fn end_at(&mut self, status: FullStatus, now: u64) {
        self.mend_parts();
        self.status = status;
        self.finished_ms = Some(now);
        let current = self.part_end(if status == FullStatus::Done { FullStatus::Cancelled } else { status }, now);
        let index = self.index;
        for (i, p) in self.parts.iter_mut().enumerate().skip(index) {
            if p.end.is_none() {
                p.end = Some(if i == index { current } else { PartEnd::cancelled_at(now) });
            }
        }
    }

    /// An admin who sees every car asks it to stop at `now`: the car under way stops at its worker's next step (a
    /// switch that touched the car is finished first), and each car after it, still to do, ends cancelled now, as a
    /// run of that car alone, waiting for its turn, would end at once. So when a car's run ends never tells what the
    /// car under way was doing (paused, decoding or switching).
    pub fn cancel_at(&mut self, now: u64) {
        self.mend_parts();
        self.cancel = true;
        for p in self.parts.iter_mut().skip(self.index + 1).filter(|p| p.end.is_none()) {
            p.end = Some(PartEnd::cancelled_at(now));
        }
    }

    /// Whether the audit log has its end and each car's.
    pub fn audited(&self) -> bool {
        !self.running() && self.audited_end && self.parts.iter().all(|p| p.audited_end)
    }
    /// Whether it is still under way.
    pub fn running(&self) -> bool {
        self.status == FullStatus::Running
    }

    /// Whether it waits or is paused at `now` ([`FullRecord::hold_now`]).
    pub fn held(&self, now: u64) -> bool {
        self.hold_now(now).is_some()
    }

    /// What holds it at `now`. The car whose turn it is (under way, or next) keeps its turn while it is put off or
    /// paused ([`CarPart::wait`]): the run waits with it, and the cars after it wait for their turn (queued). Else
    /// the car under way goes on (its grace is behind it once its turn began); one whose turn has not begun waits its
    /// own grace only while every car still to do waits too (put off or paused, or its own grace: the one that ends
    /// first), for a car that waits nothing goes first ([`FullRecord::turn_at`]): a car never waits behind another
    /// car's grace.
    pub fn hold_now(&self, now: u64) -> Option<Hold> {
        if !self.running() || self.switch_remake {
            return None;
        }
        let next = self.parts.get(self.index).filter(|p| p.end.is_none())?;
        if let Some(h) = next.wait.filter(|h| h.holds(now)) {
            return Some(h);
        }
        if self.phase != Phase::Queued {
            return None;
        }
        let left = self.parts.iter().skip(self.index).filter(|p| p.end.is_none());
        let holds: Option<Vec<Hold>> = left.map(|p| p.waits_at(now)).collect();
        holds?.into_iter().min_by_key(|h| h.until_ms.unwrap_or(u64::MAX))
    }

    /// The turn at `now`, before the next car begins: when that car waits its own grace alone (not put off or
    /// paused: such a car keeps its turn) and a car after it still to do waits nothing, that one goes first (the
    /// cars between keep their order). Whether the order changed.
    pub fn turn_at(&mut self, now: u64) -> bool {
        if !self.running() || self.phase != Phase::Queued || self.parts.len() != self.cars.len() || self.switch_remake {
            return false;
        }
        let Some(next) = self.parts.get(self.index) else { return false };
        if next.wait.is_some_and(|h| h.holds(now)) || !next.hold.is_some_and(|h| h.holds(now)) {
            return false;
        }
        let free = |p: &CarPart| p.end.is_none() && p.waits_at(now).is_none();
        let Some(j) = (self.index..self.parts.len()).find(|i| free(&self.parts[*i])) else { return false };
        self.parts[self.index..=j].rotate_right(1);
        self.cars[self.index..=j].rotate_right(1);
        true
    }

    /// What an admin who sees every car chose for the run under way: it goes on now (every car's wait and grace
    /// end, a switch waiting to be tried again is tried now), or each car still to do is put off until tonight or
    /// paused ([`CarPart::wait`]: the car whose turn it is keeps it, and a car taken in later waits none of it of its
    /// own but waits for its turn behind it).
    pub fn when_at(&mut self, when: When) {
        let wait = match when {
            When::Now => {
                self.retry_at_ms = None;
                for p in &mut self.parts {
                    p.hold = None;
                    p.wait = None;
                }
                None
            }
            When::Tonight(at) => Some(Hold { kind: HoldKind::Tonight, until_ms: Some(at) }),
            When::Pause => Some(Hold { kind: HoldKind::Paused, until_ms: None }),
        };
        self.hold = None;
        if let Some(h) = wait {
            for p in self.parts.iter_mut().skip(self.index).filter(|p| p.end.is_none()) {
                p.wait = Some(h);
            }
        }
    }

    /// Whether `car` is still to do at `now` and not paused itself: decided from the car's own part alone, never from
    /// another car's wait (a car behind a paused car it is not shown waits its turn as behind any other, and what
    /// it owes waits for the run as then: whether that car is paused, put off or under way never tells on it).
    pub(crate) fn makes_at(&self, car: CarId, now: u64) -> bool {
        let paused = |p: &CarPart| p.wait.is_some_and(|h| h.kind == HoldKind::Paused && h.holds(now));
        self.cars.iter().zip(&self.parts).skip(self.index).any(|(c, p)| *c == car && p.end.is_none() && !paused(p))
    }

    /// Whether this run, or the run kept to follow it, will make `car` at `now` ([`Engine::full_will_make`]).
    /// `touched`: whether the switch under way has touched the car under way. A car asked for while it was being
    /// cancelled, or kept for the next run waiting for a re-dating, is made by that next run: what it owes waits for
    /// it as for a run it was taken into (its admins read it queued the same), so whether another car's run is
    /// stopping, or another kept car's re-dating holds the next run back, never decides what is done of it.
    pub(crate) fn will_make_at(&self, car: CarId, now: u64, touched: impl FnOnce() -> bool) -> bool {
        if self.queued.iter().any(|p| p.car == car) {
            return true;
        }
        if !self.running() {
            return false;
        }
        // (a switch that touched the car is finished whatever is asked: the car is its until then)
        if self.car() == Some(car) && (self.phase == Phase::Switching || self.switch_remake) && touched() {
            return true;
        }
        !self.cancel && self.makes_at(car, now)
    }

    /// The car under way.
    pub fn car(&self) -> Option<CarId> {
        self.cars.get(self.index).copied()
    }

    /// Bytes a second of the logs decoded in this run of the phase, and the time left (ms) at that rate.
    pub fn rate(&self, now: u64) -> (Option<f64>, Option<u64>) {
        let r = self.rates(now);
        (r.bytes_per_s, r.eta_ms)
    }

    /// The speeds of this run of the phase (logs and their bytes while decoding, days in the days step) and the time
    /// the phase has left: by the logs left at the logs' speed while decoding (the same measure as the percent
    /// shown), by the days left in the days step.
    pub fn rates(&self, now: u64) -> Rates {
        // (one that waits or is paused does no work: no speed, and no time left that the clock would run down)
        if self.held(now) {
            return Rates::default();
        }
        let secs = now.saturating_sub(self.phase_started_ms) as f64 / 1000.0;
        let per_s = |done: u64| (secs >= 1.0 && done > 0).then(|| done as f64 / secs);
        let left_ms = |left: u64, rate: Option<f64>| rate.map(|r| ((left as f64 / r) * 1000.0) as u64);
        match self.phase {
            Phase::Decoding => {
                let logs = per_s(self.logs_done.saturating_sub(self.base_logs));
                Rates {
                    bytes_per_s: logs.and(per_s(self.bytes_done.saturating_sub(self.base_bytes))),
                    logs_per_s: logs,
                    days_per_s: None,
                    eta_ms: left_ms(self.logs_total.saturating_sub(self.logs_done), logs),
                }
            }
            Phase::Days => {
                let days = per_s(self.days_done.saturating_sub(self.base_days));
                Rates {
                    bytes_per_s: None,
                    logs_per_s: None,
                    days_per_s: days,
                    eta_ms: left_ms(self.days_total.saturating_sub(self.days_done), days),
                }
            }
            Phase::Queued | Phase::Copying | Phase::Switching => Rates::default(),
        }
    }

    /// No progress for [`STALL_MS`] while running. A car waiting for its turn (queued: the worker takes one car at a
    /// time) is not stalled; a worker gone says so of its own ([`Engine::full_worker_alive`]).
    pub fn stalled(&self, now: u64) -> bool {
        self.running()
            && self.phase != Phase::Queued
            && !self.held(now)
            && !self.retry_waits(now)
            && now.saturating_sub(self.last_progress_ms) > STALL_MS
    }

    /// Whether its switch waits to be tried again at `now` (its last attempt stopped: [`FullRecord::retry_at_ms`]).
    pub fn retry_waits(&self, now: u64) -> bool {
        self.running() && self.retry_at_ms.is_some_and(|t| now < t)
    }

    fn error(&mut self, car: Option<CarId>, log: Option<String>, message: String) {
        // (at most so many of each car: another car's errors never push a car's out)
        if self.errors.iter().filter(|e| e.car == car).count() < MAX_ERRORS {
            self.errors.push(FullError { car, log, message, at_ms: now_ms() });
        }
    }
}

/// How fast a full rebuild's phase goes ([`FullRecord::rates`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rates {
    pub bytes_per_s: Option<f64>,
    pub logs_per_s: Option<f64>,
    pub days_per_s: Option<f64>,
    pub eta_ms: Option<u64>,
}

/// Why an ask for one did not start or join one (one under way never refuses it: it is joined, or kept for the run
/// after one being cancelled).
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("no such car")]
    NoSuchCar,
    /// A re-dating of the car's stored data is under way ([`crate::rezone`]): it is done first.
    #[error("a re-dating of car {0}'s stored data is under way: the full rebuild can start once it is done")]
    Rezoning(CarId),
    #[error(transparent)]
    Engine(#[from] crate::Error),
}

/// What runs now, in memory.
#[derive(Default)]
pub(crate) struct Full {
    /// The car under way's log counting, while it decodes.
    job: Option<Arc<JobState>>,
    /// The engine over the shadow while the car under way decodes: its counters are the run's ([`Engine::work_stats`]).
    pub(crate) shadow: Option<Engine>,
    /// When the record was last written.
    noted_ms: u64,
    /// One worker at a time.
    worker: bool,
    /// The worker's own flag, cleared however its thread ends (a panic too): a worker noted with this cleared is
    /// gone and another is started.
    alive: Option<Arc<AtomicBool>>,
    /// The record could not be written as the run ended: no worker is started again before this (ms).
    put_failed_until: u64,
    /// When a switch's renames no run is on are tried again ([`Engine::full_owed_renames`]).
    renames_again_ms: u64,
    /// The copy's writes not waited for, while it is made ([`Seed::unsynced`]).
    held: Option<vault::disk::HeldSyncs>,
    /// When the switch's progress was last written.
    switch_noted_ms: u64,
}

/// The record moves on to the next car (the counts go on adding up over the cars).
fn next_car(r: &mut FullRecord) {
    r.next_car_at(now_ms());
}

/// The cars' last runs (each run that is the last of one of its cars, once): what an account that sees none of the
/// run under way's cars is shown of the full rebuild ([`Engine::full_rebuild_seen`]).
const LAST_KEY: &str = "full-last";
/// The runs that ended and were followed by another before the audit log had their ends.
const ENDED_KEY: &str = "full-ended";

impl FullRecord {
    /// Takes the removed `car` out at `now`: its places among the run's cars, its asks kept for later, and what went
    /// wrong with it. A run under way on it goes on with the car after it. The other cars keep theirs.
    fn forget_car(&mut self, car: CarId, now: u64) {
        self.mend_parts();
        while self.running() && self.car() == Some(car) {
            self.next_car_at(now);
        }
        if !self.running() && self.car() == Some(car) {
            // (it told of this car's switch)
            self.switch_unfinished = false;
        }
        let before = self.cars.iter().take(self.index).filter(|c| **c == car).count();
        self.index -= before;
        self.cars.retain(|c| *c != car);
        self.parts.retain(|p| p.car != car);
        self.queued.retain(|p| p.car != car);
        self.errors.retain(|e| e.car != Some(car));
    }

    /// Whether it says nothing of any car any more.
    fn of_no_car(&self) -> bool {
        self.cars.is_empty() && self.queued.is_empty()
    }
}

/// Takes the removed `car` out of the full rebuilds' records, with the copy a rebuild made of it. No engine runs, and
/// no switch of the car is under way ([`Db::forget_switch_of`]). Safe to do again.
pub(crate) fn forget_car(db: &Db, car: CarId, now: u64) -> Result<()> {
    if let Some((version, mut cars)) = records::get::<(String, Vec<CarId>)>(db, NS, AUTO_CARS_KEY)?
        && cars.contains(&car)
    {
        cars.retain(|c| *c != car);
        records::put(db, NS, AUTO_CARS_KEY, &(version, cars))?;
    }
    let names = |r: &FullRecord| {
        r.cars.contains(&car)
            || r.queued.iter().any(|p| p.car == car)
            || r.errors.iter().any(|e| e.car == Some(car))
            || r.parts.iter().any(|p| p.car == car)
    };
    let run = records::get::<FullRecord>(db, NS, KEY)?;
    // (the copy first: once the record no longer says it is this car's, nothing would take it away. The copy of
    // another car's run under way stays, and so does one a switch of another car still needs)
    let another = run.as_ref().is_some_and(|r| r.running() && r.car().is_some_and(|c| c != car));
    if !another && !db.adopt_pending()? {
        db.remove_shadow(SHADOW)?;
    }
    for key in [LAST_KEY, ENDED_KEY] {
        let Some(mut v) = records::get::<Vec<FullRecord>>(db, NS, key)? else { continue };
        if !v.iter().any(names) {
            continue;
        }
        for r in &mut v {
            r.forget_car(car, now);
        }
        v.retain(|r| !r.of_no_car());
        records::put(db, NS, key, &v)?;
    }
    let Some(mut r) = run.filter(names) else { return Ok(()) };
    r.forget_car(car, now);
    if !r.of_no_car() {
        return records::put(db, NS, KEY, &r);
    }
    // it was of this car alone: the newest run of the others is the last one now, under this one's number, so that
    // the next run's number is still higher than any kept
    let mut last = records::get::<Vec<FullRecord>>(db, NS, LAST_KEY)?.unwrap_or_default();
    let Some(newest) = last.iter_mut().max_by_key(|x| x.id) else {
        db.kv().delete(NS, KEY)?;
        return Ok(());
    };
    newest.id = newest.id.max(r.id);
    let mut shown = newest.clone();
    // (its ends are in the audit log, or still among the runs that wait for it)
    shown.audited_end = true;
    for p in &mut shown.parts {
        p.audited_end = true;
    }
    records::put(db, NS, LAST_KEY, &last)?;
    records::put(db, NS, KEY, &shown)
}

/// Where a car's run goes on from ([`Engine::full_car_at`]).
enum CarAt {
    /// Its copy, made now (a new car, or a shadow not to be trusted).
    Copy,
    /// Its shadow, as it is.
    Shadow(Db),
    /// Its switch is done: what follows it.
    Switched,
}

/// How far the switch under way got, as its folders and shadow tell ([`Engine::full_switch_state`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwitchState {
    /// Not started, or before the car's folder was swapped: the history in use is as it was.
    Untouched,
    /// The car's folder may be swapped and its records not switched yet.
    Unfinished,
    /// The shadow is gone: the switch is done, only what follows it is left.
    Switched,
}

/// Whether an ask taken into the run under way (`r`, as the ask left it, at `now`) starts its worker: not while the
/// run waits, nor while the switch of the car under way waits to be tried again, nor while the run backs off from a
/// record it could not write (until `put_failed_until`: a retry's wait or a failure that was not kept). Another car's
/// ask never ends a wait of the car under way early (its admins would see it end when a car they may not see was
/// asked for); the watch's tick after the wait, or Start now, goes on.
fn ask_goes(r: &FullRecord, now: u64, put_failed_until: u64) -> bool {
    !r.held(now) && !r.retry_waits(now) && now >= put_failed_until
}

/// What a worker's run of [`Engine::full_run`] came to.
enum Outcome {
    Ok,
    Err(crate::Error),
    /// Its thread panicked: the message and where.
    Panicked(String),
}

std::thread_local! {
    /// This thread is a full rebuild's worker: its panics' places are kept for its record.
    static IN_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Where this worker's last panic was (file:line:column).
    static PANIC_AT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Keeps the place of a worker's panic (the panic's own message comes with it), then does what the hook before did
/// (the server's log has it as any panic). Installed once.
fn panic_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if IN_WORKER.with(std::cell::Cell::get) {
                let at = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
                PANIC_AT.with(|p| *p.borrow_mut() = at);
            }
            before(info);
        }));
    });
}

/// A panic's message, and where it was when known.
fn panic_words(payload: &(dyn std::any::Any + Send)) -> String {
    let msg = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".into());
    match PANIC_AT.with(|p| p.borrow_mut().take()) {
        Some(at) => format!("the full rebuild's worker panicked at {at}: {msg}"),
        None => format!("the full rebuild's worker panicked: {msg}"),
    }
}

/// Ends a worker however its thread ends (a panic past every catch too): its flag cleared, and the run left with no
/// worker noted when it was this one, so the next look starts another.
struct WorkerGuard {
    e: Engine,
    alive: Arc<AtomicBool>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        {
            let mut f = lock(&self.e.inner.full);
            if f.alive.as_ref().is_some_and(|a| Arc::ptr_eq(a, &self.alive)) {
                f.worker = false;
                f.job = None;
                f.shadow = None;
                f.alive = None;
            }
        }
        self.e.inner.outstanding_sub();
    }
}

/// The keys of the engine's record of a car that are worked out from its logs (replaced by a full rebuild); the rest
/// of the car's keys are its raw inputs' and its owner's (kept).
fn derived_engine_key(car: CarId, key: &str) -> bool {
    let p = format!("car/{car}");
    let Some(rest) = key.strip_prefix(&p) else { return false };
    rest.is_empty()
        || [
            "/dirty",
            "/dirty_going",
            "/rebuild",
            "/cleared_rows",
            "/fw/history",
            "/api_dirty",
            "/api_dirty_going",
            "/health/tests",
        ]
        .contains(&rest)
        || rest.starts_with("/redo/")
        || rest.starts_with("/day/")
        || rest.starts_with("/fw/day/")
        || rest.starts_with("/fw/sum/")
}

/// The namespaces that only keep working values (each made again when missing).
const CACHES: [&str; 4] =
    [crate::query::dayparts::NS, crate::query::battery::PACK_NS, crate::query::pack_logs::NS, "charge-fill"];
/// The namespaces with a car's owner's data or its imports' (kept), besides the engine's own.
const KEPT: [&str; 4] = [crate::query::logbook::NS, "fleet", "update-version", crate::query::vehicle::NS];

fn car_prefix(car: CarId) -> String {
    format!("car/{car}/")
}

/// Whether a key of a kept namespace is a working value after all (the vehicle's build days).
fn cache_in_kept(ns: &str, car: CarId, key: &str) -> bool {
    ns == crate::query::vehicle::NS && key.starts_with(&format!("car/{car}/day/"))
}

fn copy_key(from: &Db, to: &Db, ns: &str, key: &str) -> Result<()> {
    if let Some(v) = from.kv().get(ns, key)? {
        to.kv().put(ns, key, &v)?;
    }
    Ok(())
}

/// A car's meta record with only what its API inputs and arrivals gave (the logs' part starts again).
fn inputs_meta(m: &CarMeta) -> CarMeta {
    CarMeta {
        api_days: m.api_days.clone(),
        api_last_ms: m.api_last_ms,
        api_received_ms: m.api_received_ms,
        teslafi_days: m.teslafi_days.clone(),
        teslafi_last_ms: m.teslafi_last_ms,
        teslafi_received_ms: m.teslafi_received_ms,
        tmlocal_days: m.tmlocal_days.clone(),
        tmlocal_last_ms: m.tmlocal_last_ms,
        tmlocal_received_ms: m.tmlocal_received_ms,
        last_arrived_ms: m.last_arrived_ms,
        ..CarMeta::default()
    }
}

/// Where a switch keeps the history in use's part of the car's records while it switches them
/// ([`Engine::full_switch_records`]).
fn carry_key(car: CarId) -> String {
    format!("car/{car}/full_carry")
}

/// Noted for a car a run left with its switch not finished ([`FullRecord::switch_unfinished`]), whatever runs end
/// after it: until a switch of the car is done. True until a run of it is planned by itself
/// ([`Engine::full_rebuild_auto_plan`]), once.
fn half_key(car: CarId) -> String {
    format!("car/{car}/full_half")
}

/// The inputs' part of two records of a car (one kept, one now), joined: every day of each, the newest times.
fn merged_inputs(a: &CarMeta, b: &CarMeta) -> CarMeta {
    let union =
        |x: &std::collections::BTreeSet<u32>, y: &std::collections::BTreeSet<u32>| x.union(y).copied().collect();
    let mut m = b.clone();
    m.api_days = union(&a.api_days, &b.api_days);
    m.api_last_ms = a.api_last_ms.max(b.api_last_ms);
    m.api_received_ms = a.api_received_ms.max(b.api_received_ms);
    m.teslafi_days = union(&a.teslafi_days, &b.teslafi_days);
    m.teslafi_last_ms = a.teslafi_last_ms.max(b.teslafi_last_ms);
    m.teslafi_received_ms = a.teslafi_received_ms.max(b.teslafi_received_ms);
    m.tmlocal_days = union(&a.tmlocal_days, &b.tmlocal_days);
    m.tmlocal_last_ms = a.tmlocal_last_ms.max(b.tmlocal_last_ms);
    m.tmlocal_received_ms = a.tmlocal_received_ms.max(b.tmlocal_received_ms);
    let now = now_ms();
    m.last_arrived_ms = a.arrived_ms(now).max(b.arrived_ms(now));
    m
}

/// Where the API data that came during a full rebuild begins: of each input whose newest data moved since the
/// seed (`seed`, as [`api_lasts`] gives it), its newest then, or the start of its first day for one that had none
/// then; the earliest. `None`: no input got data.
fn came_during(now: &CarMeta, seed: &[Option<u64>]) -> Option<u64> {
    model::Input::apis()
        .zip(api_lasts(now))
        .enumerate()
        .filter(|(i, (_, last))| seed.get(*i).copied().flatten() != *last)
        .filter_map(|(i, (input, _))| match seed.get(i).copied().flatten() {
            Some(t) => Some(t),
            None => now.api_days_of(input).and_then(|d| d.first()).map(|d| u64::from(*d) * records::DAY_MS),
        })
        .min()
}

fn api_lasts(m: &CarMeta) -> Vec<Option<u64>> {
    model::Input::apis().map(|i| m.api_times(i).0).collect()
}

impl Engine {
    /// A second engine over a shadow db (for a full rebuild): the same stored logs, options and runtime; never
    /// started (its work is run by the caller, one car).
    pub(crate) fn shadow_of(&self, db: Db) -> Result<Engine> {
        let e = Engine::new(db, self.inner.store.clone(), self.inner.opts.clone());
        // (its noted spans, the stored API data built into the new history, built as the history in use builds
        // them: a window of about a day or less whole, a longer one in slices of about a day
        // ([`crate::Options::noted_slice_ms`]), never in pieces of an hour, which only rebuilt more windows where
        // nothing waits for a car of the shadow but this run, nor whole, which held all of a long span's data at once)
        *lock(&e.inner.handle) = Some(self.handle()?);
        e.set_default_time_zone(&self.inner.default_zone());
        e.set_import_gap_fill(self.import_gap_fill());
        Ok(e)
    }

    fn full_get(&self) -> Result<Option<FullRecord>> {
        let mut r: Option<FullRecord> = records::get(&self.inner.db, NS, KEY)?;
        if let Some(r) = &mut r {
            r.mend_parts();
        }
        Ok(r)
    }

    /// A new record takes the place of `old`, which ended: kept until the audit log has its ends.
    fn full_replace(&self, old: Option<&FullRecord>, new: &FullRecord) -> Result<()> {
        // (what only that record said: its car is half switched)
        if let Some(car) = old.filter(|o| o.switch_unfinished).and_then(FullRecord::car) {
            self.full_note_half(car)?;
        }
        if let Some(old) = old.filter(|o| !o.audited()) {
            let mut ended = self.full_ended_unaudited()?;
            ended.retain(|x| x.id != old.id);
            ended.push(old.clone());
            records::put(&self.inner.db, NS, ENDED_KEY, &ended)?;
        }
        self.full_put(new)
    }

    fn full_ended_unaudited(&self) -> Result<Vec<FullRecord>> {
        Ok(records::get::<Vec<FullRecord>>(&self.inner.db, NS, ENDED_KEY)?.unwrap_or_default())
    }

    /// The runs whose ends (or a car's end) the audit log does not have yet: the one under way or the last, and
    /// those that ended before it.
    pub fn full_rebuild_to_audit(&self) -> Result<Vec<FullRecord>> {
        let mut out = self.full_ended_unaudited()?;
        if let Some(r) = self.full_rebuild_status()?
            && !r.audited()
        {
            out.push(r);
        }
        Ok(out)
    }

    /// The audit log has the end of car `part` (an index into `cars`) of run `id`.
    pub fn full_rebuild_part_audited(&self, id: u64, part: usize) -> Result<()> {
        self.full_mark_audited(id, |r| {
            if let Some(p) = r.parts.get_mut(part) {
                p.audited_end = true;
            }
        })
    }

    fn full_mark_audited(&self, id: u64, f: impl Fn(&mut FullRecord)) -> Result<()> {
        let _one = lock(&self.inner.full_start);
        if let Some(mut r) = self.full_get()?
            && r.id == id
        {
            f(&mut r);
            self.full_put(&r)?;
        }
        let mut ended = self.full_ended_unaudited()?;
        if ended.iter().any(|x| x.id == id) {
            for x in ended.iter_mut().filter(|x| x.id == id) {
                f(x);
            }
            ended.retain(|x| !x.audited());
            records::put(&self.inner.db, NS, ENDED_KEY, &ended)?;
        }
        Ok(())
    }

    /// The full rebuild as an account that sees only the cars `sees` lets through is shown it: a run of their cars
    /// alone ([`crate::full_view::seen_by`]), or their cars' last run when the one under way holds none of them
    /// (`None`: none of their cars was ever in one).
    pub fn full_rebuild_seen(&self, sees: &dyn Fn(CarId) -> bool) -> Result<Option<FullRecord>> {
        if let Some(r) = self.full_rebuild_status()?
            && let Some(v) = crate::full_view::seen_by(&r, sees)
        {
            return Ok(Some(v));
        }
        let last = self.full_last_runs()?.into_iter().filter(|r| r.cars.iter().any(|c| sees(*c))).max_by_key(|r| r.id);
        Ok(last.and_then(|r| crate::full_view::seen_by(&r, sees)))
    }

    fn full_last_runs(&self) -> Result<Vec<FullRecord>> {
        let mut v = records::get::<Vec<FullRecord>>(&self.inner.db, NS, LAST_KEY)?.unwrap_or_default();
        for r in &mut v {
            r.mend_parts();
        }
        Ok(v)
    }

    /// Keeps `r` (ended) as the last run of each of its cars; a run that is no car's last any more goes.
    fn full_keep_last(&self, r: &FullRecord) -> Result<()> {
        let mut v = self.full_last_runs()?;
        v.retain(|x| x.id != r.id);
        // (the asks it kept are the next run's, never this one's)
        v.push(FullRecord { queued: Vec::new(), queued_by: None, queued_all: false, ..r.clone() });
        let newest = |c: &CarId| v.iter().filter(|x| x.cars.contains(c)).map(|x| x.id).max();
        let keep: Vec<bool> = v.iter().map(|x| x.cars.iter().any(|c| newest(c) == Some(x.id))).collect();
        let mut keep = keep.into_iter();
        v.retain(|_| keep.next().unwrap_or(false));
        records::put(&self.inner.db, NS, LAST_KEY, &v)
    }

    /// The last rebuilds as an account that sees only the cars `sees` lets through is shown them, newest first: of
    /// their cars alone, each run of theirs as its own ([`crate::full_view::entries_seen`]), and the runs of theirs
    /// that ended in the full rebuild under way, as they would be once it ended.
    pub fn rebuild_history_seen(&self, sees: &dyn Fn(CarId) -> bool) -> Result<Vec<crate::history::Run>> {
        let kept = self.rebuild_history()?;
        let r = self.full_rebuild_status()?;
        Ok(crate::full_view::history_seen(r.as_ref(), &kept, sees))
    }

    /// Whether a full rebuild is under way for an account that sees only the cars `sees` lets through (one of
    /// their cars still to do in it, or asked for while it is being cancelled).
    pub fn full_rebuild_running_for(&self, sees: &dyn Fn(CarId) -> bool) -> bool {
        self.full_rebuild_seen(sees).ok().flatten().is_some_and(|r| r.running())
            || self.full_rebuild_hides_for(sees, None)
    }

    /// Whether the run under way (not being cancelled) will make again a car `sees` lets through (`car`, or any)
    /// whose part is not shown to them: one still to do in a run kept by the server before cars had parts
    /// ([`CarPart::mended`], shown only to whoever sees every car of it). Their car's own work waits for it as for a
    /// run of theirs, and their ask joins it ([`FullRecord::take_in`] makes the car's part theirs); nothing else of
    /// the run is told.
    pub fn full_rebuild_hides_for(&self, sees: &dyn Fn(CarId) -> bool, car: Option<CarId>) -> bool {
        let Ok(Some(r)) = self.full_get() else { return false };
        r.running()
            && !r.cancel
            && !r.parts.iter().all(|p| sees(p.car))
            && r.parts.iter().any(|p| p.mended && p.end.is_none() && sees(p.car) && car.is_none_or(|c| c == p.car))
    }

    /// Whether the car is left half switched by a run before this one (its new folder in place, its records not): told
    /// by what its switch kept for an attempt again, or by how that run ended.
    pub fn full_half_switched(&self, car: CarId) -> Result<bool> {
        let kv = self.inner.db.kv();
        Ok(kv.get(NS, &carry_key(car))?.is_some() || kv.get(NS, &half_key(car))?.is_some())
    }

    /// The car is left half switched: noted until a switch of it is done, and out of date until then
    /// ([`Engine::version_stale`]), so it is offered or planned whatever other run comes between.
    fn full_note_half(&self, car: CarId) -> Result<()> {
        lock(&self.inner.version_stale).insert(car);
        if self.inner.db.kv().get(NS, &half_key(car))?.is_none() {
            records::put(&self.inner.db, NS, &half_key(car), &true)?;
        }
        Ok(())
    }

    /// [`Engine::full_put`] of the run under way, no worker of it at work (or it is the worker that asks). On a disk
    /// with no room for it while a half switched car is made again ([`FullRecord::switch_remake`]), the copy goes
    /// first: it may be what filled the disk, the car is only ever made again from its own folder, and with the record
    /// not written nothing would ever go on.
    fn full_put_freeing(&self, r: &FullRecord) -> Result<()> {
        match self.full_put(r) {
            Err(crate::Error::Db(err)) if r.switch_remake && err.is_full() => {
                tracing::warn!("full rebuild: the disk is full, so its copy goes before its record is written: {err}");
                self.inner.db.remove_shadow(SHADOW)?;
                self.full_put(r)
            }
            res => res,
        }
    }

    fn full_put(&self, r: &FullRecord) -> Result<()> {
        if !r.running() && self.inner.full_end_put_fail.swap(false, Ordering::SeqCst) {
            return Err(crate::Error::Other("the full rebuild's end not written, for a test".into()));
        }
        records::put(&self.inner.db, NS, KEY, r)
    }

    /// Whether a full rebuild's worker runs now (one put off, paused or waiting for tonight has none).
    pub(crate) fn full_worker_running(&self) -> bool {
        let f = lock(&self.inner.full);
        f.worker && f.alive.as_ref().is_some_and(|a| a.load(Ordering::SeqCst))
    }

    /// Whether the run under way has a live worker on it (`None`: none runs, or it waits or is paused, which have
    /// none). `Some(false)` while it runs is a worker gone (its switch waiting to be tried again, or about to be
    /// started again by the next look).
    pub fn full_worker_alive(&self) -> Result<Option<bool>> {
        let Some(r) = self.full_get()? else { return Ok(None) };
        // (a run held has no worker owed, unless its switch touched the car: that one is finished whatever holds it)
        if !r.running() || (r.held(now_ms()) && !r.cancel && self.full_switch_state() == SwitchState::Untouched) {
            return Ok(None);
        }
        Ok(Some(self.full_worker_running()))
    }

    /// The full rebuild under way or the last one (with the progress of the car under way), if any.
    pub fn full_rebuild_status(&self) -> Result<Option<FullRecord>> {
        // (the record read while its car's job was there the whole time, or while there was none: a job gone or begun
        // meanwhile has another record, so both are read again)
        let (mut r, job) = loop {
            let job = lock(&self.inner.full).job.clone();
            let Some(r) = self.full_get()? else { return Ok(None) };
            let now = lock(&self.inner.full).job.clone();
            if job.as_ref().map(Arc::as_ptr) == now.as_ref().map(Arc::as_ptr) {
                break (r, job);
            }
        };
        if r.running()
            && let Some(j) = job
        {
            // (until the car's logs are counted the record's own counts stand: where the run was before a restart)
            if let Some(c) = j.full_counts() {
                r.logs_done = r.car_base_logs + c.logs_done;
                r.logs_total = r.car_base_logs + c.logs_total;
                r.bytes_done = r.car_base_bytes + c.bytes_done;
                r.bytes_total = r.car_base_bytes + c.bytes_total;
                r.base_logs = r.car_base_logs + c.logs_before;
                r.base_bytes = r.car_base_bytes + c.bytes_before;
                // (the car's days whose logs are all decoded, each worked out as the decoding passes its end: on top
                // of the cars before it; the days the step will go over are at least those)
                r.days_done = r.car_base_days + c.days;
                r.days_total = r.days_total.max(r.days_done);
            }
            r.last_progress_ms = r.last_progress_ms.max(j.last_step_ms.load(Ordering::SeqCst));
            r.logs_failed = r.car_base_failed + lock(&j.failed_logs).len() as u64;
            for (log, why) in lock(&j.log_errors).iter() {
                if !r.errors.iter().any(|e| e.log.as_deref() == Some(log.as_str())) {
                    r.error(r.car(), Some(log.clone()), format!("The log {log} {why}."));
                }
            }
        }
        Ok(Some(r))
    }

    /// Starts a full rebuild of `car` (`None`: every car) in the background. `by`: the admin who asked.
    pub fn full_rebuild(
        &self,
        car: Option<CarId>,
        reason: Reason,
        by: Option<String>,
    ) -> Result<FullRecord, StartError> {
        let cars = match car {
            Some(c) => {
                if self.inner.db.car(c).map_err(crate::Error::from)?.is_none() {
                    return Err(StartError::NoSuchCar);
                }
                vec![c]
            }
            None => crate::query::all_cars(self).map_err(|e| crate::Error::Other(e.to_string()))?,
        };
        self.full_rebuild_of(cars, car.is_none(), reason, by)
    }

    /// Starts a full rebuild of these cars (`all`: they are every car) in the background.
    pub fn full_rebuild_of(
        &self,
        cars: Vec<CarId>,
        all: bool,
        reason: Reason,
        by: Option<String>,
    ) -> Result<FullRecord, StartError> {
        let cause = match reason {
            Reason::Owner => Cause::owner(by.as_deref()),
            Reason::Version => Cause::new("server_update", "Server updated: the logs are decoded differently"),
        };
        let asks = cars.into_iter().map(|c| (c, vec![cause.clone()])).collect();
        self.full_rebuild_for(asks, all, reason, by, None)
    }

    /// [`Engine::full_rebuild_of`] with each car's causes, held (`hold`) until it may start. One under way takes
    /// the ask in (its cars added, its causes noted on each car, started now if it waited) and is returned: two
    /// never run one after the other for one ask each. One being cancelled keeps the ask for the run that follows
    /// it, started once it has ended ([`FullRecord::queue`]): an ask is never refused for a run under way.
    pub fn full_rebuild_for(
        &self,
        asks: Vec<(CarId, Vec<Cause>)>,
        all: bool,
        reason: Reason,
        by: Option<String>,
        hold: Option<Hold>,
    ) -> Result<FullRecord, StartError> {
        self.handle()?;
        let (r, go) = self.full_ask_at(asks, all, reason, by, hold, now_ms())?;
        if go {
            self.full_spawn();
        }
        Ok(r)
    }

    /// [`Engine::full_rebuild_for`] at `now`, but its worker: the record the ask leaves, and whether a worker is owed.
    fn full_ask_at(
        &self,
        asks: Vec<(CarId, Vec<Cause>)>,
        all: bool,
        reason: Reason,
        by: Option<String>,
        hold: Option<Hold>,
        now: u64,
    ) -> Result<(FullRecord, bool), StartError> {
        // a re-dating of a car's stored data is done first: the rebuild would start from it half moved
        if let Some((c, _)) = asks.iter().find(|(c, _)| self.rezone_pending(*c)) {
            return Err(StartError::Rezoning(*c));
        }
        // the ask writes the run's record: held as a write the stop waits for (before the start lock, as the worker)
        let Some(_writer) = self.full_record_writer("an ask for a full rebuild") else {
            return Err(StartError::Engine(crate::Error::Other(crate::STOPPED_HERE.into())));
        };
        let _one = lock(&self.inner.full_start);
        // (asks kept while the last run was being cancelled, never started: they are the run this ask joins)
        self.full_take_up_queue(now);
        let was = self.full_get()?;
        if let Some(mut r) = was.clone()
            && (r.running() || !r.queued.is_empty())
        {
            if r.cancel || !r.running() {
                // one stopping is not joined (the ask would end with it): it starts the next run once it has ended;
                // and asks kept that wait for a re-dating of a car's data are joined, to start with them
                r.queue(asks, all, reason, by, hold, now);
                self.full_put(&r)?;
                return Ok((self.full_rebuild_status()?.unwrap_or(r), false));
            }
            r.take_in(asks, all, reason, by, hold, now);
            self.full_put(&r)?;
            // (a switch waiting to be tried again is not tried now for an ask of another car: a worker started would
            // try it at once, ending the wait its admins read early; an ask for that car cleared it above. Nor while
            // the run backs off from a record that could not be written, a retry's wait or a failure not kept: only
            // the watch's tick after it, or Start now, goes on)
            let go = ask_goes(&r, now, lock(&self.inner.full).put_failed_until);
            return Ok((self.full_rebuild_status()?.unwrap_or(r), go));
        }
        let id = was.as_ref().map_or(1, |r| r.id + 1);
        let mut r = FullRecord::begin(id, asks, all, reason, by, hold, derived_version(), now);
        r.fail_at = *lock(&self.inner.full_fail_at);
        self.full_replace(was.as_ref(), &r)?;
        let go = !r.held(now) && !r.retry_waits(now);
        Ok((r, go))
    }

    /// An ask at `now` as [`Engine::full_rebuild_for`] takes it, with no worker started (tests: a run whose steps the
    /// test takes, on its own clock).
    #[doc(hidden)]
    pub fn full_rebuild_ask_for_tests(
        &self,
        asks: Vec<(CarId, Vec<Cause>)>,
        all: bool,
        reason: Reason,
        by: Option<String>,
        hold: Option<Hold>,
        now: u64,
    ) -> Result<FullRecord, StartError> {
        self.full_ask_at(asks, all, reason, by, hold, now).map(|(r, _)| r)
    }

    /// Changes the run's record as its worker would (tests: a step of the run, on the test's clock).
    #[doc(hidden)]
    pub fn full_rebuild_edit_for_tests(&self, f: impl FnOnce(&mut FullRecord)) -> Result<FullRecord> {
        self.full_edit(f)
    }

    /// Ends the run `status` at `now` as its worker does, the run of the asks it kept started after it (tests: on
    /// the test's clock, with no worker).
    #[doc(hidden)]
    pub fn full_rebuild_end_for_tests(&self, status: FullStatus, now: u64) -> Result<FullRecord> {
        self.full_end_at(status, now)
    }

    /// The run that ended (`ended`, written; the start lock held) is followed by the asks it took while it was
    /// being cancelled, if any: whether a run was started (its worker is the caller's to start, or to go on with).
    /// Not while a re-dating of a kept car's data is under way (begun after its ask, or cut off by a stop): the run
    /// would start from it half moved, so it waits for it as an ask does, started by a later look
    /// ([`Engine::full_take_up_queue`]).
    fn full_start_queued(&self, ended: &FullRecord, now: u64) -> bool {
        if let Some(p) = ended.queued.iter().find(|p| self.rezone_pending(p.car)) {
            tracing::info!(
                "full rebuild: the run asked for while the last was cancelled waits for car {}'s re-dating",
                p.car
            );
            return false;
        }
        let Some(mut next) = ended.from_queue(ended.id + 1, derived_version(), now) else { return false };
        next.fail_at = *lock(&self.inner.full_fail_at);
        match self.full_replace(Some(ended), &next) {
            Ok(()) => true,
            Err(err) => {
                tracing::error!("full rebuild: the run asked for while the last was cancelled was not started: {err}");
                false
            }
        }
    }

    /// The run kept ended with asks it took while it was being cancelled that started no run (the server stopped, or
    /// a write failed, between its end and the next run's start): that run starts now (the start lock held; its worker
    /// is the caller's to start). Whether one did.
    fn full_take_up_queue(&self, now: u64) -> bool {
        match self.full_get() {
            Ok(Some(r)) if !r.running() && !r.queued.is_empty() => self.full_start_queued(&r, now),
            _ => false,
        }
    }

    /// When the full rebuild under way goes on: now, at a time (tonight), or paused until asked again, each car still
    /// to do ([`FullRecord::when_at`]). A worker on it stops at its next step (its progress kept, as a restart keeps
    /// it). `None`: none runs.
    pub fn full_rebuild_when(&self, when: When) -> Result<Option<FullRecord>> {
        let r = {
            let _one = lock(&self.inner.full_start);
            let Some(mut r) = self.full_get()? else { return Ok(None) };
            if !r.running() {
                return Ok(None);
            }
            if when == When::Now {
                lock(&self.inner.full).put_failed_until = 0;
            }
            r.when_at(when);
            if self.full_worker_running() { self.full_put(&r) } else { self.full_put_freeing(&r) }?;
            r
        };
        let now = now_ms();
        if r.held(now) {
            if let Some(j) = lock(&self.inner.full).job.clone() {
                j.cancel_now();
            }
            // (paused: what its cars owe that was left to it is done in place meanwhile)
            if when == When::Pause {
                self.full_left_to_look_at(&r);
            }
        }
        if !r.held(now) {
            self.full_spawn();
        }
        self.full_rebuild_status()
    }

    /// Starts the worker of a full rebuild whose wait ended (called now and then: the web side's watch). Also logs
    /// the work that has run long ([`Engine::log_long_work`]).
    pub fn full_rebuild_tick(&self) {
        self.log_long_work();
        self.full_owed_renames();
        let now = now_ms();
        let due = {
            let _one = lock(&self.inner.full_start);
            // (asks kept while the last run was being cancelled that a stop or a failed write left unstarted)
            self.full_take_up_queue(now_ms());
            match self.full_get().ok().flatten() {
                // (one asked to stop goes to a worker whatever holds it: only a worker ends it; and a switch under
                // way is finished whatever holds it: a car is never left half switched)
                Some(mut r)
                    if r.running()
                        && (!r.held(now) || r.cancel || self.full_switch_state() != SwitchState::Untouched)
                        && !r.retry_waits(now)
                        && now >= lock(&self.inner.full).put_failed_until =>
                {
                    // (a "tonight" whose time came is gone)
                    if r.parts.iter().any(|p| p.wait.is_some_and(|h| !h.holds(now))) {
                        for p in r.parts.iter_mut().filter(|p| p.wait.is_some_and(|h| !h.holds(now))) {
                            p.wait = None;
                        }
                        if let Err(err) = self.full_put(&r) {
                            tracing::warn!("full rebuild: its record could not be written: {err}");
                        }
                    }
                    true
                }
                _ => false,
            }
        };
        if due && self.handle().is_ok() {
            self.full_spawn();
        }
    }

    /// A switch cut off between its renames whose run ended (or a run before this one's car): its car is neither read
    /// nor written until they are finished, so they are tried again now and then, whatever the run's record says. One
    /// whose car is under way is its worker's.
    fn full_owed_renames(&self) {
        let db = &self.inner.db;
        if !db.adopt_pending().unwrap_or(false) {
            return;
        }
        let Some(_writer) = self.writer() else { return };
        let _one = lock(&self.inner.full_start);
        let Ok(r) = self.full_get() else { return };
        let running = r.as_ref().is_some_and(FullRecord::running);
        if self.full_worker_running() || r.is_some_and(|r| r.running() && (r.phase != Phase::Queued || r.switch_remake))
        {
            return;
        }
        let now = now_ms();
        {
            let mut f = lock(&self.inner.full);
            if now < f.renames_again_ms {
                return;
            }
            f.renames_again_ms = now.saturating_add(self.inner.full_retry_base_ms.load(Ordering::SeqCst));
        }
        match db.finish_pending_adopt() {
            Ok(_) => {
                tracing::info!("full rebuild: a switch cut off between its renames was finished");
                if !running {
                    self.full_shadow_goes();
                }
            }
            Err(err) => tracing::warn!("full rebuild: a switch cut off between its renames still is: {err}"),
        }
    }

    /// The run ended: nothing goes on from its shadow (the next run of a car always copies it again), unless a
    /// switch's renames still need it.
    fn full_shadow_goes(&self) {
        let db = &self.inner.db;
        if !db.adopt_pending().unwrap_or(true)
            && let Err(err) = db.remove_shadow(SHADOW)
        {
            tracing::warn!("full rebuild: the last run's shadow could not be removed: {err}");
        }
    }

    /// The full rebuild a new server version calls for, planned once per version: the cars whose history was made
    /// with another decoding, with why ([`versions::causes_between`]), waiting `grace_ms` before it starts (an admin
    /// can start it now, put it off until tonight or pause it meanwhile). Nothing when automatic full rebuilds are
    /// off, no car is out of date, or it was planned for this version already (a plain restart, or after it ended,
    /// failed or was cancelled: a failed one is offered again, not retried). A run under way takes the cars in
    /// instead (see [`Engine::full_rebuild_for`]). Each car is planned on its own: a car whose stored data is being
    /// re-dated is planned at a later look, once that is done, and never holds back the plan of the others (whose
    /// admins would read when another car's re-dating ended from when theirs was planned). Returns the run it
    /// planned and the cars it planned now (`Err(Rezoning)`: none, every car left waits for its re-dating). A car a run
    /// left half switched is planned so too, once, whatever was planned for this version: it is not whole until then.
    pub fn full_rebuild_auto_plan(&self, grace_ms: u64) -> Result<Option<(FullRecord, Vec<CarId>)>, StartError> {
        let stale = self.version_stale();
        if stale.is_empty() || !self.full_rebuild_auto() {
            return Ok(None);
        }
        let db = &self.inner.db;
        let now_v = derived_version();
        let mut half = Vec::new();
        // (not one a run under way makes whole already)
        let run = self.full_get()?.filter(|r| r.running() && !r.cancel);
        let made = |c: CarId| run.as_ref().is_some_and(|r| r.parts.iter().any(|p| p.car == c && p.end.is_none()));
        for c in &stale {
            if records::get::<bool>(db, NS, &half_key(*c))? == Some(true) && !made(*c) {
                half.push(*c);
            }
        }
        let version_done = records::get::<String>(db, NS, AUTO_KEY)?.as_deref() == Some(now_v.as_str());
        if version_done && half.is_empty() {
            return Ok(None);
        }
        // (the cars planned for this version already, while another waited for its re-dating)
        let mut planned = match records::get::<(String, Vec<CarId>)>(db, NS, AUTO_CARS_KEY)? {
            _ if version_done => stale.clone(),
            Some((v, cars)) if v == now_v => cars,
            _ => Vec::new(),
        };
        planned.retain(|c| !half.contains(c));
        let (waiting, ready): (Vec<CarId>, Vec<CarId>) =
            stale.iter().copied().filter(|c| !planned.contains(c)).partition(|c| self.rezone_pending(*c));
        let mut run = None;
        if !ready.is_empty() {
            let every =
                crate::query::all_cars(self).map_err(|e| crate::Error::Other(e.to_string()))?.len() == ready.len();
            let hold = (grace_ms > 0).then(|| Hold { kind: HoldKind::Grace, until_ms: Some(now_ms() + grace_ms) });
            // (each car's own causes: a run of some of them alone says only theirs)
            let asks = ready.iter().map(|c| (*c, self.stale_causes(&[*c]))).collect();
            run = Some(self.full_rebuild_for(asks, every, Reason::Version, None, hold)?);
            planned.extend(&ready);
            for c in ready.iter().filter(|c| half.contains(c)) {
                records::put(db, NS, &half_key(*c), &false)?;
            }
        }
        if waiting.is_empty() {
            records::put(db, NS, AUTO_KEY, &now_v)?;
        } else if run.is_some() {
            records::put(db, NS, AUTO_CARS_KEY, &(now_v.clone(), planned))?;
        }
        match (run, waiting.first()) {
            (Some(r), _) => Ok(Some((r, ready))),
            (None, Some(c)) => Err(StartError::Rezoning(*c)),
            (None, None) => Ok(None),
        }
    }

    /// Why the history of these cars is out of date: each change between the version it was made with and this
    /// server's, once.
    pub fn stale_causes(&self, cars: &[CarId]) -> Vec<Cause> {
        let now_v = derived_version();
        let mut out = Vec::new();
        for &car in cars {
            let made = car_version(&self.inner.db, car).ok().flatten();
            if self.full_half_switched(car).unwrap_or(false) {
                Cause::add(&mut out, Cause::switch_unfinished());
                // (its record may be gone with the half of the switch that was done)
                if made.is_none() {
                    continue;
                }
            }
            for c in versions::causes_between(made.as_deref(), &now_v) {
                Cause::add(&mut out, c);
            }
        }
        out
    }

    /// Asks the full rebuild under way to stop: the cars not switched yet keep their history as it is (the shadow
    /// goes). Whether one was running.
    ///
    /// It writes the run's record: once the engine's stop ended its wait for the writers, a caller that holds none is
    /// refused ([`Engine::full_record_writer`]) and the run is left as it stands for the next start.
    pub fn cancel_full_rebuild(&self) -> Result<bool> {
        let _one = lock(&self.inner.full_start);
        let Some(mut r) = self.full_get()? else { return Ok(false) };
        if !r.running() {
            return Ok(false);
        }
        let Some(_writer) = self.full_record_writer("a cancel of the full rebuild") else {
            return Err(crate::Error::Other(crate::STOPPED_HERE.into()));
        };
        r.cancel_at(now_ms());
        let (job, worker) = {
            let f = lock(&self.inner.full);
            (f.job.clone(), f.worker)
        };
        let worker = worker && self.full_worker_running();
        // a switch with no worker that never touched the car is no switch to finish: it ends here as any other
        let finish = !worker && self.full_switch_state() != SwitchState::Untouched;
        if finish {
            // (a switch waiting to be tried again is tried now, to be finished before the run ends)
            r.retry_at_ms = None;
        }
        if !worker && !finish {
            // no worker on it (stopped, or the engine not started): it ends here; the history in use was never
            // touched (a switch under way is finished first, by a worker: below)
            r.end_at(FullStatus::Cancelled, now_ms());
            self.full_end_put(&r, true)?;
        } else if worker {
            self.full_put(&r)?;
        } else {
            self.full_put_freeing(&r)?;
        }
        // (only once the record says the run ended: one still switching with its shadow gone reads as a car switched.
        // What stays goes as the next run starts, or at the next start)
        if !r.running()
            && let Err(err) = self.inner.db.remove_shadow(SHADOW)
        {
            tracing::warn!("full rebuild: its shadow could not be removed: {err}");
        }
        let next = !r.running() && self.full_start_queued(&r, now_ms());
        if !r.running() {
            self.full_notes_go(&r);
            self.full_left_to_look_at(&r);
        }
        // (a car made again because it may be half switched is made whole first)
        if let Some(j) = job
            && !r.switch_remake
        {
            j.cancel_now();
        }
        if next {
            drop(_one);
            self.full_spawn();
            return Ok(true);
        }
        if finish {
            // a switch with no worker on it (gone, or waiting to be tried again): finished first, then the run ends
            // cancelled; never a car half switched
            drop(_one);
            self.full_spawn();
        }
        Ok(true)
    }

    /// A writer for a write of the run's record that an ask or a cancel makes (not its worker's, which holds its
    /// own): one as any write of the history takes, or, once the engine is stopping, one only while the caller (a
    /// request, a repair) or another the stop still waits for holds a writer ([`Engine::writer_while_held`]): the
    /// record written then is the run left for the next start, and the stop waits for the write. `None` once the
    /// stop's wait for the writers ended: nothing writes the data folder then (`what`: said in the log).
    fn full_record_writer(&self, what: &str) -> Option<crate::Writer> {
        let w = self.writer().or_else(|| self.writer_while_held());
        if w.is_none() {
            tracing::warn!("{what} after the engine's stop ended is refused: nothing writes the data folder then");
        }
        w
    }

    /// The audit log has a finished full rebuild's end.
    pub fn full_rebuild_audited(&self, id: u64) -> Result<()> {
        self.full_mark_audited(id, |r| {
            if !r.running() {
                r.audited_end = true;
            }
        })
    }

    /// Tells the engine that the server is stopping, before its runtime is shut down. The full rebuild's worker is a
    /// thread of its own and outlives the runtime, and once that is gone its questions about the stored logs get no
    /// answer: from this call on it does no further step and switches no car. Its run stays as it stands (running,
    /// its shadow kept) and the next start carries it on.
    pub fn stopping(&self) {
        self.inner.stopping.store(true, Ordering::SeqCst);
        // (the cars' lanes waiting their turn, or for their car's live work, let go at once)
        self.lanes_wake_all();
    }

    /// Whether the server is stopping ([`Engine::stopping`]): what runs by itself ends at its next step.
    pub fn is_stopping(&self) -> bool {
        self.inner.stopping.load(Ordering::SeqCst)
    }

    /// Makes the next full rebuild fail at `phase` (tests).
    #[doc(hidden)]
    pub fn full_rebuild_fail_at(&self, phase: Option<Phase>) {
        *lock(&self.inner.full_fail_at) = phase;
    }

    /// Makes the full rebuild's worker stop at `phase` as a stop of the server would (tests: a restart carries on).
    #[doc(hidden)]
    pub fn full_rebuild_crash_at(&self, phase: Option<Phase>) {
        *lock(&self.inner.full_crash_at) = phase;
    }

    /// Stops the full rebuild's switch at `step` as `test` says (tests: a panic, a hold, a crash or a failure there).
    #[doc(hidden)]
    pub fn full_rebuild_switch_test(&self, test: Option<(SwitchStep, SwitchTest)>) {
        *lock(&self.inner.full_switch_test) = test;
    }

    /// Whether a full rebuild under way will make `car` again: the car under way until its switch is wholly done
    /// (a retry's wait or a restart included), or one after it. Not one paused itself (what it owes is done in place
    /// meanwhile), nor one stopping. A car behind another car paused is still made by it ([`FullRecord::makes_at`]:
    /// the other car's wait never decides what is done of this one, which would tell its admins of that wait). A car
    /// kept for the run that follows one stopping (or waiting for a re-dating) is made by that run
    /// ([`FullRecord::will_make_at`]).
    pub(crate) fn full_will_make(&self, car: CarId) -> bool {
        let Ok(Some(r)) = self.full_get() else { return false };
        r.will_make_at(car, now_ms(), || self.full_switch_state() != SwitchState::Untouched)
    }

    /// Whether a whole rebuild of `car` asked for and not begun is left to a full rebuild, which decodes every log
    /// anyway, beside the history in use: one that will make the car ([`Engine::full_will_make`]), or the one this
    /// server's version calls for, not planned yet ([`Engine::full_plan_due`]). Not one whose switch of the car is
    /// done, though what follows it is not: what is owed then is not its to do.
    pub(crate) fn full_comes_first(&self, car: CarId) -> bool {
        let switched = self.full_get().ok().flatten().is_some_and(|r| {
            let again = r.cars.iter().skip(r.index + 1).any(|c| *c == car) || r.queued.iter().any(|p| p.car == car);
            r.running() && r.car() == Some(car) && r.switch_records_done && !again
        });
        !switched && self.full_will_make(car) || self.full_plan_due(car)
    }

    /// Whether the full rebuild this server's version calls for of `car` is still to be planned by the web side's
    /// watch ([`Engine::full_rebuild_auto_plan`]): a start's first look at the car may come before it.
    fn full_plan_due(&self, car: CarId) -> bool {
        if !self.version_held(car) || !self.full_rebuild_auto() {
            return false;
        }
        let db = &self.inner.db;
        // (a car left half switched is planned whatever was planned for this version)
        if records::get::<bool>(db, NS, &half_key(car)).ok().flatten() == Some(true) {
            return true;
        }
        let now_v = derived_version();
        if records::get::<String>(db, NS, AUTO_KEY).ok().flatten().as_deref() == Some(now_v.as_str()) {
            return false;
        }
        let planned = records::get::<(String, Vec<CarId>)>(db, NS, AUTO_CARS_KEY).ok().flatten();
        planned.is_none_or(|(v, cars)| v != now_v || !cars.contains(&car))
    }

    /// The run ended or paused with these cars not switched: each is looked at again, so what it owes that was left
    /// to the run (a noted rebuild of its positions or inputs) is done in place now.
    fn full_left_to_look_at(&self, r: &FullRecord) {
        for &c in r.cars.get(r.index.min(r.cars.len())..).unwrap_or_default() {
            // (not a car half switched: a run started again finishes it, never a redo in place on it)
            if (r.switch_unfinished && r.car() == Some(c)) || self.full_half_switched(c).unwrap_or(false) {
                if !r.running()
                    && let Err(err) = self.full_note_half(c)
                {
                    tracing::warn!("full rebuild: car {c} is half switched, and the note of it was not written: {err}");
                }
                continue;
            }
            self.send(Work::Reconcile { car: Some(c) });
        }
    }

    /// Whether a full rebuild under way is making `car` now (from its copy to its switch, not yet asking for what
    /// follows it; not held without having touched the car): work in place on the car's history that the switch
    /// replaces (a look at its logs, its noted windows) is left to it, the switch asking for a look once done. From
    /// the copy on, not only at the switch: a look begun at a start would otherwise keep the copy waiting for the car
    /// log after log, each decoded again with its window out to the newest API data.
    pub(crate) fn full_wants_car(&self, car: CarId) -> bool {
        let Ok(Some(r)) = self.full_get() else { return false };
        r.running()
            && r.car() == Some(car)
            && matches!(r.phase, Phase::Queued | Phase::Copying | Phase::Decoding | Phase::Days | Phase::Switching)
            && r.switch_step != Some(SwitchStep::AfterSwitch)
            && (!(r.held(now_ms()) || r.cancel) || self.full_switch_state() != SwitchState::Untouched)
    }

    /// Whether a full rebuild's copy or switch waits for the car's lock now ([`Engine::full_car_lock`]): not only that
    /// it is making the car ([`Engine::full_wants_car`]), which it is for hours while it decodes, the car in use all
    /// that while.
    pub(crate) fn full_waits_for_car(&self, car: CarId) -> bool {
        self.inner.full_waits_for.load(Ordering::SeqCst) == u64::from(car) + 1
    }

    /// Notes a rebuild of the car's positions as a GPS layout change does (tests).
    #[doc(hidden)]
    pub fn note_positions_redo_for_tests(&self, car: CarId) -> Result<()> {
        self.note_redo(car, records::Redo::Positions)
    }

    /// Whether a rebuild of the car's positions is noted (tests).
    #[doc(hidden)]
    pub fn positions_redo_noted(&self, car: CarId) -> Result<bool> {
        Ok(records::redo(&self.inner.db, car, records::Redo::Positions)?.is_some())
    }

    /// Whether a worker of the full rebuild runs now (tests).
    #[doc(hidden)]
    pub fn full_rebuild_worker(&self) -> bool {
        self.full_worker_running()
    }

    /// Holds the car's lock for `d` as a rebuild job's step does, after letting in the live work waiting for it
    /// (tests: a job that keeps the car busy).
    #[doc(hidden)]
    pub fn hold_car_lock_for_tests(&self, car: CarId, d: std::time::Duration) {
        self.let_live_in(car);
        let l = self.car_lock(car);
        let _held = lock(&l);
        let _by = self.held_by(car, "a test's hold");
        std::thread::sleep(d);
    }

    /// Holds the car's lock as [`Self::hold_car_lock_for_tests`] does while `f` runs (tests: a hold the test ends
    /// itself, `f` returning when it lets the car go, so it never runs out before the test is done with it however
    /// slow the machine).
    #[doc(hidden)]
    pub fn hold_car_lock_while_for_tests(&self, car: CarId, f: impl FnOnce()) {
        self.let_live_in(car);
        let l = self.car_lock(car);
        let _held = lock(&l);
        let _by = self.held_by(car, "a test's hold");
        f();
    }

    /// Whether the car's lock is held now (by any thread; tests).
    #[doc(hidden)]
    pub fn car_lock_held_for_tests(&self, car: CarId) -> bool {
        matches!(self.car_lock(car).try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }

    /// Calls `hook` from the full rebuild's switch just before it deletes the car's note of the API data stored since
    /// its seed (tests: whether the car is held then).
    #[doc(hidden)]
    pub fn full_rebuild_since_seed_end_hook(&self, hook: Option<ExitHook>) {
        *lock(&self.inner.full_since_seed_end_hook) = hook;
    }

    /// The wait before a stopped switch is tried again the first time (tests: short).
    #[doc(hidden)]
    pub fn full_rebuild_retry_base_ms(&self, ms: u64) {
        self.inner.full_retry_base_ms.store(ms, Ordering::SeqCst);
    }

    /// The next write of the full rebuild's record that says it ended fails, once (tests: an end not written).
    #[doc(hidden)]
    pub fn full_rebuild_fail_end_put(&self) {
        self.inner.full_end_put_fail.store(true, Ordering::SeqCst);
    }

    /// Whether the failure [`Engine::full_rebuild_fail_end_put`] asked for is still to come.
    #[doc(hidden)]
    pub fn full_rebuild_end_put_fail_pending(&self) -> bool {
        self.inner.full_end_put_fail.load(Ordering::SeqCst)
    }

    /// Holds the full rebuild's worker at the start of `phase` until this is called again with another phase or
    /// `None` (tests: a rebuild that runs for as long as a test needs).
    #[doc(hidden)]
    pub fn full_rebuild_hold_at(&self, phase: Option<Phase>) {
        *lock(&self.inner.full_hold_at) = phase;
    }

    /// Makes the full rebuild's worker stop as by a crash once it decoded `logs` logs of a car (tests: nothing is
    /// noted on the way out, as nothing is when the server is killed).
    #[doc(hidden)]
    pub fn full_rebuild_crash_after_logs(&self, logs: Option<u64>) {
        *lock(&self.inner.full_crash_logs) = logs;
    }

    /// How many windows this engine's full rebuilds rebuilt while they decoded (tests: whether a run of logs was
    /// one window or one each).
    #[doc(hidden)]
    pub fn full_rebuild_windows(&self) -> u64 {
        self.inner.full_windows.load(Ordering::SeqCst)
    }

    /// Calls `hook` when the full rebuild's worker has ended its run and is about to go (tests: an ask that comes
    /// in that instant).
    #[doc(hidden)]
    pub fn full_rebuild_exit_hook(&self, hook: Option<ExitHook>) {
        *lock(&self.inner.full_exit_hook) = hook;
    }

    /// Calls `hook` from the full rebuild's worker as soon as a car is copied beside its history, before anything
    /// else of the copy is done (tests: an input's data stored in that instant, the car not held).
    #[doc(hidden)]
    pub fn full_rebuild_seed_hook(&self, hook: Option<ExitHook>) {
        *lock(&self.inner.full_seed_hook) = hook;
    }

    /// Calls `hook` once from inside the copy of the series the switch makes while the car is in use, after its first
    /// file (tests: a log that comes during that copy).
    #[doc(hidden)]
    pub fn full_rebuild_prepare_hook(&self, hook: Option<ExitHook>) {
        *lock(&self.inner.full_prepare_hook) = hook;
    }

    /// Calls `hook` before each log a full rebuild's catch-up decodes the car not held ([`CatchUpHook`]; tests).
    #[doc(hidden)]
    pub fn full_rebuild_catch_up_hook(&self, hook: Option<CatchUpHook>) {
        *lock(&self.inner.full_catch_up_hook) = hook;
    }

    /// How many logs this engine's full rebuild switches decoded under their hold of the car (tests).
    #[doc(hidden)]
    pub fn full_rebuild_locked_logs(&self) -> u64 {
        self.inner.full_locked_logs.load(Ordering::SeqCst)
    }

    /// Carries on with a full rebuild a restart cut off (from [`Engine::start`], after [`Engine::check_versions`]),
    /// unless it waits. After an update that changed the decoding again, the same run takes the version on: the car
    /// under way starts again (one being switched is finished, then made again after the others), and the change is
    /// noted with its causes on its cars still to do. One run, never a second after it: the cars it switched already
    /// and the other cars now out of date join it as a new version's plan has them join
    /// ([`Engine::full_rebuild_auto_plan`]), as they would had it ended before the update.
    pub(crate) fn full_resume(&self) {
        let now_v = derived_version();
        let run = {
            let _one = lock(&self.inner.full_start);
            // (asks kept while the last run was being cancelled, left unstarted by the stop: their run goes on now)
            self.full_take_up_queue(now_ms());
            let Some(mut r) = self.full_get().ok().flatten() else { return };
            if !r.running() {
                // (a stop between a run's end and its shadow's, or one an older server kept)
                self.full_shadow_goes();
                return;
            }
            // a run of more cars kept by the server before cars had parts: each car still to do is from now on a run
            // of its own begun now, for what is known of the car alone (shown to its admins as theirs, its rebuild and
            // repairs refused as for it, never another car's run hidden behind a refusal)
            let stale = self.version_stale();
            let of = |c: CarId| {
                if stale.contains(&c) {
                    (Reason::Version, self.stale_causes(&[c]))
                } else {
                    (Reason::Owner, vec![Cause::owner(None)])
                }
            };
            if r.own_mended_at(now_ms(), of)
                && let Err(err) = self.full_put(&r)
            {
                tracing::error!("full rebuild: its record could not be written: {err}");
            }
            if r.version != now_v {
                // its own cars still to do (each with its own causes, noted on it: never taken in again); a car it
                // switched already is done, as it would be had the run ended before the update: it is planned as with
                // no run under way ([`Engine::full_rebuild_auto_plan`]: only while automatic full rebuilds are on,
                // joining it waiting its grace, its plan in the audit log), or offered, as every other car out of
                // date. So whether another car kept the run going over the update never decides what is done of it
                let pending =
                    |c: &CarId| r.cars.iter().zip(&r.parts).skip(r.index).any(|(x, p)| x == c && p.end.is_none());
                let stale: Vec<CarId> = self.version_stale().into_iter().filter(pending).collect();
                let now = now_ms();
                let grace = self.full_rebuild_grace_ms();
                let hold = (grace > 0).then(|| Hold { kind: HoldKind::Grace, until_ms: Some(now + grace) });
                let asks = stale.iter().map(|c| (*c, self.stale_causes(&[*c]))).collect();
                r.take_in(asks, false, Reason::Version, None, hold, now);
                r.version = now_v.clone();
                if r.phase == Phase::Switching && (r.seed.on_disk || self.full_switch_state() != SwitchState::Untouched)
                {
                    // its switch is finished as it was, and the car made again after the others (as it was taken
                    // in), waiting the new version's grace as a car added again does (but for a switch that touched
                    // nothing, of a copy an older server made: that car is made again now, [`Engine::full_car_at`])
                    if let Some(c) = r.car()
                        && let Some(p) = r.parts.get(r.index).cloned()
                    {
                        r.cars.push(c);
                        r.parts.push(CarPart { hold: hold.or(p.hold), ..p });
                    }
                } else {
                    // the car under way was being decoded by the old server: started again from its copy
                    r.phase = Phase::Queued;
                    if let Err(err) = self.inner.db.remove_shadow(SHADOW) {
                        tracing::warn!("full rebuild: its shadow could not be removed: {err}");
                    }
                }
                if let Err(err) = self.full_put(&r) {
                    tracing::error!("full rebuild: its record could not be written: {err}");
                }
            }
            !r.held(now_ms()) || r.cancel || self.full_switch_state() != SwitchState::Untouched
        };
        if run {
            self.full_spawn();
        }
    }

    /// Carries on the run kept as a start does ([`Engine::full_resume`]; tests: one an update cut off).
    #[doc(hidden)]
    pub fn full_resume_for_tests(&self) {
        self.full_resume();
    }

    /// The run `r` ended: noted in the rebuilds' history, then its record written. On a disk with no room for that
    /// its shadow goes first (it may be what filled the disk, and nothing else would ever take it away while its
    /// record can't be written), then both are written again. `untouched`: the run never touched the car under way,
    /// so nothing needs the shadow: should the second write fail too, the run goes on from its car's copy.
    fn full_end_put(&self, r: &FullRecord, untouched: bool) -> Result<()> {
        // (the rebuilds' history first, as in [`Engine::full_end`])
        self.full_ended(r);
        match self.full_put(r) {
            Err(crate::Error::Db(err)) if untouched && err.is_full() => {
                tracing::warn!("full rebuild: the disk is full, so its copy goes before its end is written: {err}");
                self.inner.db.remove_shadow(SHADOW)?;
                self.full_ended(r);
                self.full_put(r)
            }
            res => res,
        }
    }

    /// A full rebuild ended: kept in the rebuilds' history.
    fn full_ended(&self, r: &FullRecord) {
        // a re-dating refused while it ran carries on now
        self.rezone_resume();
        // (each car's last run: what an account that sees none of the next run's cars is shown)
        if let Err(err) = self.full_keep_last(r) {
            tracing::warn!("full rebuild: the cars' last run could not be kept: {err}");
        }
        self.note_rebuild(crate::history::Run {
            parts: r.parts.clone(),
            kind: "full".into(),
            cars: r.cars.clone(),
            all: r.all,
            causes: r.causes.clone(),
            state: match r.status {
                FullStatus::Failed => "failed",
                FullStatus::Cancelled => "cancelled",
                _ => "done",
            }
            .into(),
            started_ms: r.started_ms,
            finished_ms: r.finished_ms.unwrap_or_else(now_ms),
            logs: r.logs_done,
        });
    }

    /// A full rebuild's ended record is written: the API data stored is noted for no run any more (a car's next run
    /// notes it again from its own copy). Never before that record is written: a run whose end could not be written
    /// goes on, and its switch needs the note. (Not under the car's lock: a note an input writes back at once stays
    /// until the car's next run starts its own.)
    fn full_notes_go(&self, r: &FullRecord) {
        for car in &r.cars {
            if let Err(err) = records::end_api_since_seed(&self.inner.db, *car) {
                tracing::warn!("full rebuild: car {car}'s note of the API data stored during the run stays: {err}");
            }
        }
    }

    fn full_spawn(&self) {
        let alive = {
            let mut f = lock(&self.inner.full);
            if f.worker && f.alive.as_ref().is_some_and(|a| a.load(Ordering::SeqCst)) {
                return;
            }
            if f.worker {
                tracing::warn!("full rebuild: its worker is gone: another is started");
            }
            let a = Arc::new(AtomicBool::new(true));
            f.worker = true;
            f.alive = Some(a.clone());
            a
        };
        // it writes the data folder by itself (its shadow, the run's record, the switch): a stop waits for it as for
        // the engine's other such threads ([`Engine::stop_writers`]), and none starts once the engine is stopping
        let (Ok(rt), Some(writer)) = (self.handle(), self.writer()) else {
            let mut f = lock(&self.inner.full);
            f.worker = false;
            f.alive = None;
            return;
        };
        panic_hook();
        let e = self.clone();
        self.inner.outstanding_add();
        // (the writer given back last, once the run is left as it stands)
        Engine::background(&rt, "full-rebuild", writer, move || {
            // (however the thread ends, the run is left with no worker noted: see [`WorkerGuard`])
            let _guard = WorkerGuard { e: e.clone(), alive };
            IN_WORKER.with(|w| w.set(true));
            loop {
                let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| e.full_run())) {
                    Ok(Ok(())) => Outcome::Ok,
                    Ok(Err(err)) => Outcome::Err(err),
                    Err(payload) => Outcome::Panicked(panic_words(payload.as_ref())),
                };
                let hook = lock(&e.inner.full_exit_hook).take();
                if let Some(h) = hook {
                    h();
                }
                // what a stop in the switch comes to, worked out before the start lock (it opens the shadow): one
                // that may have touched the car's folder is never ended as if the old history were kept
                let switch = match &res {
                    Outcome::Err(err) if left_for_restart(err) => SwitchState::Untouched,
                    Outcome::Ok => SwitchState::Untouched,
                    _ => e.full_switch_state(),
                };
                // Under the lock an ask starts under: the failure noted and the shadow removed, then either this
                // worker goes (the next ask finds none and starts one) or it takes the run an ask began just now,
                // which found this worker still there and started none. Never a run with no worker, and never a
                // new run's shadow removed as the last one's.
                let _one = lock(&e.inner.full_start);
                // (the decoding that ended by a panic or an error: its counts are never laid over the run that follows)
                {
                    let mut f = lock(&e.inner.full);
                    f.job = None;
                    f.shadow = None;
                }
                let again = match res {
                    // (a stop of the server, or a test's crash: the run left as it stands)
                    Outcome::Err(err) if left_for_restart(&err) => false,
                    // a panic in the switch, or an error once the car's folder may be switched: tried again later
                    Outcome::Panicked(why) => {
                        tracing::error!("full rebuild: {why}");
                        if switch != SwitchState::Untouched
                            || e.full_get().ok().flatten().is_some_and(|r| r.running() && r.phase == Phase::Switching)
                        {
                            e.full_retry_later(&why, switch);
                            false
                        } else {
                            e.full_failed(&why, false);
                            e.full_next_queued()
                        }
                    }
                    Outcome::Err(err) if switch != SwitchState::Untouched => {
                        e.full_retry_later(&err.to_string(), switch);
                        false
                    }
                    Outcome::Err(err) => {
                        e.full_failed(&err.to_string(), false);
                        e.full_next_queued()
                    }
                    // (a cancel that came in as a pause left the worker: the run is ended cancelled, not left paused)
                    Outcome::Ok => e
                        .full_get()
                        .ok()
                        .flatten()
                        .is_some_and(|r| r.running() && (!r.held(now_ms()) || r.cancel) && !r.retry_waits(now_ms())),
                };
                if !again {
                    let mut f = lock(&e.inner.full);
                    f.worker = false;
                    f.alive = None;
                    break;
                }
            }
        });
    }

    /// Whether a run follows the one that just failed (the asks it took while it was being cancelled), to go on with.
    fn full_next_queued(&self) -> bool {
        // (not when its failure could not be written: the record still says running, tried again later)
        now_ms() >= lock(&self.inner.full).put_failed_until
            && self.full_get().ok().flatten().is_some_and(|r| r.running() && !r.held(now_ms()))
    }

    /// Whether the switch under way may have touched the car's folder: a switch's note is pending, the shadow is
    /// gone, or its car's folder was moved into place; or an older server's did, and the car is being made again for
    /// it ([`FullRecord::switch_remake`], in any phase). A stop then is never a failure that kept the old history.
    fn full_switch_state(&self) -> SwitchState {
        let Ok(Some(r)) = self.full_get() else { return SwitchState::Untouched };
        let Some(car) = r.car() else { return SwitchState::Untouched };
        if !r.running() || (r.phase != Phase::Switching && !r.switch_remake) {
            return SwitchState::Untouched;
        }
        if r.switch_records_done {
            return SwitchState::Switched;
        }
        if r.switch_remake {
            return SwitchState::Unfinished;
        }
        if self.inner.db.adopt_pending().unwrap_or(true) {
            return SwitchState::Unfinished;
        }
        // (a shadow an older server was removing, for a cancel, when it was stopped may lack the car's folder, or be
        // gone, with the car never swapped: the step tells, each noted before it starts. An attempt after one that
        // swapped it notes its wait for the car again, so that step does not tell: taken as swapped, the car is made
        // again whichever it was)
        let at = |steps: &[SwitchStep]| r.switch_step.is_some_and(|s| steps.contains(&s));
        // (from the folders alone: asked every few seconds while a switch is held, never opening the shadow)
        match self.inner.db.shadow_car_folder(SHADOW, car) {
            // (an older server's switch past its swap, the car's old folder put back since as its new one was never
            // synced: its records may be the new ones)
            Ok(Some(true)) if !r.seed.on_disk && at(&[SwitchStep::Records, SwitchStep::AfterSwitch]) => {
                SwitchState::Unfinished
            }
            Ok(Some(true)) => SwitchState::Untouched,
            Ok(Some(false))
                if r.seed.on_disk
                    || at(&[
                        SwitchStep::WaitingForLock,
                        SwitchStep::Swapping,
                        SwitchStep::Records,
                        SwitchStep::AfterSwitch,
                    ]) =>
            {
                SwitchState::Unfinished
            }
            Ok(None) if at(&[SwitchStep::Records, SwitchStep::AfterSwitch]) => SwitchState::Switched,
            Ok(_) => SwitchState::Untouched,
            // (can't be told: taken as touched, so it is tried again rather than said kept)
            Err(_) => SwitchState::Unfinished,
        }
    }

    /// The switch stopped (a panic of its worker, or an error once the car's folder may be switched; the start lock
    /// held): tried again after a wait that doubles each time, from the next look ([`Engine::full_rebuild_tick`]);
    /// failed after [`SWITCH_ATTEMPTS`].
    fn full_retry_later(&self, why: &str, state: SwitchState) {
        let Ok(Some(mut r)) = self.full_get() else {
            tracing::error!("full rebuild: its record could not be read after: {why}");
            return;
        };
        if !r.running() {
            return;
        }
        r.switch_attempts = r.switch_attempts.saturating_add(1);
        let car = r.car();
        // (a copy cut short is never gone on from: its room is given back now, not when the car is copied again)
        if r.switch_remake
            && r.phase == Phase::Copying
            && let Err(err) = self.inner.db.remove_shadow(SHADOW)
        {
            tracing::warn!("full rebuild: its copy could not be removed: {err}");
        }
        if r.switch_attempts >= SWITCH_ATTEMPTS && state == SwitchState::Switched {
            // the car is on its new history: only what follows its switch failed. The run goes on with the next
            // car (the car's logs are compared again at the next start, its pages work out the rest as read)
            r.error(car, None, format!("What follows the car's switch could not be asked for: {why}"));
            next_car(&mut r);
            if let Err(err) = self.full_put(&r) {
                tracing::error!("full rebuild: its record could not be written: {err}");
                lock(&self.inner.full).put_failed_until = now_ms().saturating_add(60_000);
            }
            return;
        }
        if r.switch_attempts >= SWITCH_ATTEMPTS {
            if let Err(err) = self.full_put_freeing(&r) {
                tracing::error!("full rebuild: its record could not be written: {err}");
            }
            self.full_failed(
                &format!("the switch stopped {} times, the last: {why}", r.switch_attempts),
                state == SwitchState::Unfinished,
            );
            return;
        }
        let base = self.inner.full_retry_base_ms.load(Ordering::SeqCst);
        let wait = base.saturating_mul(1 << (r.switch_attempts - 1).min(16)).min(RETRY_MAX_MS.max(base));
        r.retry_at_ms = Some(now_ms().saturating_add(wait));
        r.error(
            car,
            None,
            format!(
                "The switch stopped and is tried again (attempt {} of {SWITCH_ATTEMPTS}): {why}",
                r.switch_attempts + 1
            ),
        );
        if let Err(err) = self.full_put_freeing(&r) {
            tracing::error!("full rebuild: its record could not be written ({err}) after: {why}");
            lock(&self.inner.full).put_failed_until = now_ms().saturating_add(wait);
        }
        tracing::warn!("full rebuild: the switch is tried again in {} s: {why}", wait / 1000);
    }

    /// The run failed (the start lock held): its record says why, the shadow goes. `touched`: the car under way's
    /// switch may have changed its folder (it is not said that the old history was kept; the car's next run makes it
    /// again from a new copy).
    fn full_failed(&self, why: &str, touched: bool) {
        tracing::warn!("full rebuild: {why}");
        match self.full_get() {
            Ok(Some(mut r)) if r.running() => {
                let car = r.car();
                let why = if touched {
                    r.switch_unfinished = true;
                    format!(
                        "{why}. The car's switch to its new history may not be finished: start the full rebuild of \
                         the car again to finish it"
                    )
                } else {
                    why.to_string()
                };
                r.error(car, None, why.clone());
                r.error = Some(why);
                r.end_at(FullStatus::Failed, now_ms());
                r.retry_at_ms = None;
                if let Err(err) = self.full_end_put(&r, !touched || r.switch_remake) {
                    // (the record still says running: no worker until a while has passed, then it is tried again)
                    tracing::error!("full rebuild: its failure could not be written: {err}");
                    lock(&self.inner.full).put_failed_until = now_ms().saturating_add(60_000);
                    return;
                }
                self.full_notes_go(&r);
                self.full_left_to_look_at(&r);
            }
            Ok(_) => {}
            Err(err) => {
                tracing::error!("full rebuild: its record could not be read: {err}");
                lock(&self.inner.full).put_failed_until = now_ms().saturating_add(60_000);
                return;
            }
        }
        self.full_shadow_goes();
        // the asks taken while it was being cancelled: the next run (started by the worker that ends here)
        if let Ok(Some(r)) = self.full_get()
            && !r.running()
        {
            self.full_start_queued(&r, now_ms());
        }
    }

    /// The record moved on (a log done): written now and then, so a restart carries on near where it was.
    pub(crate) fn full_noted(&self) {
        let now = now_ms();
        {
            let mut f = lock(&self.inner.full);
            if now.saturating_sub(f.noted_ms) < NOTE_EVERY_MS {
                return;
            }
            f.noted_ms = now;
        }
        let _one = lock(&self.inner.full_start);
        if let Ok(Some(r)) = self.full_rebuild_status()
            && r.running()
        {
            let _ = self.full_put(&r);
        }
    }

    /// The car under way's logs are counted (from the decoding, as it starts or carries on after a restart):
    /// `skipped` of them, `skipped_bytes` long, were decoded by this rebuild before and need no work. They count as
    /// done, on top of the cars before this one, and the rate is of the logs decoded from here on.
    pub(crate) fn full_counted(&self, skipped: u64, skipped_bytes: u64) {
        let _one = lock(&self.inner.full_start);
        if let Ok(Some(mut r)) = self.full_get()
            && r.running()
        {
            r.base_logs = r.car_base_logs + skipped;
            r.base_bytes = r.car_base_bytes + skipped_bytes;
            let _ = self.full_put(&r);
        }
    }

    /// Changes the record (read, changed, written), under the start lock.
    fn full_edit(&self, f: impl FnOnce(&mut FullRecord)) -> Result<FullRecord> {
        let _one = lock(&self.inner.full_start);
        let mut r = self
            .full_rebuild_status()?
            .ok_or_else(|| crate::Error::Other("the full rebuild's record is gone".into()))?;
        f(&mut r);
        self.full_put(&r)?;
        Ok(r)
    }

    /// The run ends as `status`. Its entry in the rebuilds' history is written before its record says so: whoever
    /// finds the run ended and reads the history at once (the status answer does both) finds it there.
    fn full_end(&self, status: FullStatus) -> Result<FullRecord> {
        self.full_end_at(status, now_ms())
    }

    /// [`Engine::full_end`] at `now`.
    fn full_end_at(&self, status: FullStatus, now: u64) -> Result<FullRecord> {
        let _one = lock(&self.inner.full_start);
        let mut r = self
            .full_rebuild_status()?
            .ok_or_else(|| crate::Error::Other("the full rebuild's record is gone".into()))?;
        r.end_at(status, now);
        self.full_ended(&r);
        self.full_put(&r)?;
        self.full_notes_go(&r);
        if status != FullStatus::Done {
            self.full_left_to_look_at(&r);
        }
        // the asks taken while it was being cancelled: the next run, which this worker goes on with
        self.full_start_queued(&r, now);
        Ok(r)
    }

    fn full_phase(&self, phase: Phase) -> Result<FullRecord> {
        let r = self.full_edit(|r| r.phase_at(phase, now_ms()))?;
        while *lock(&self.inner.full_hold_at) == Some(phase) {
            self.full_not_stopping()?;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if r.fail_at == Some(phase) {
            return Err(crate::Error::Other(format!("stopped at {phase:?} for a test")));
        }
        {
            let mut c = lock(&self.inner.full_crash_at);
            if *c == Some(phase) {
                *c = None;
                return Err(crate::Error::Other(CRASHED.into()));
            }
        }
        Ok(r)
    }

    /// Whether the worker stops now: cancelled, ended, or held (its car put off or paused: its progress kept).
    fn full_cancelled(&self) -> bool {
        // (a car made again because it may be half switched is made whole first: [`FullRecord::switch_remake`])
        self.full_get()
            .ok()
            .flatten()
            .is_none_or(|r| !r.running() || (!r.switch_remake && (r.cancel || r.held(now_ms()))))
    }

    fn full_run(&self) -> Result<()> {
        loop {
            let Some(r) = self.full_get()? else { return Ok(()) };
            if !r.running() {
                return Ok(());
            }
            self.full_not_stopping()?;
            if r.switch_remake
                && let Some(car) = r.car()
                && self.inner.db.car(car)?.is_none()
            {
                // removed meanwhile: nothing to make whole
                self.inner.db.remove_shadow(SHADOW)?;
                self.full_next()?;
                continue;
            }
            // a switch under way is finished first, whatever was asked meanwhile (a cancel or a pause takes effect
            // once it is done), and a car an older server may have left half switched is made again first: a car is
            // never left half switched
            if (r.phase == Phase::Switching || r.switch_remake)
                && let Some(car) = r.car()
                && (!(r.cancel || r.held(now_ms())) || self.full_switch_state() != SwitchState::Untouched)
            {
                if self.full_car(car, &r)? {
                    self.full_next()?;
                }
                continue;
            }
            if r.cancel {
                if r.phase == Phase::Switching {
                    // (no longer switching before its shadow goes: a stop between them would read as a car switched
                    // to an older server)
                    match self.full_edit(|r| r.phase = Phase::Copying) {
                        // (no room to say so before the shadow goes: this server tells by the step)
                        Err(crate::Error::Db(err)) if err.is_full() => {
                            tracing::warn!("full rebuild: the disk is full, so its copy goes first: {err}");
                        }
                        r => drop(r?),
                    }
                }
                self.inner.db.remove_shadow(SHADOW)?;
                self.full_end(FullStatus::Cancelled)?;
                return Ok(());
            }
            if r.held(now_ms()) {
                // put off or paused: left as a stop of the server leaves it, carried on when the hold ends
                return Ok(());
            }
            // (the next car waits its own grace: one still to do that waits nothing goes first)
            if r.clone().turn_at(now_ms()) {
                self.full_edit(|r| {
                    r.turn_at(now_ms());
                })?;
                continue;
            }
            let Some(car) = r.car() else {
                self.full_end(FullStatus::Done)?;
                return Ok(());
            };
            if self.inner.db.car(car)?.is_none() {
                // removed meanwhile: nothing to rebuild
                self.inner.db.remove_shadow(SHADOW)?;
                self.full_next()?;
                continue;
            }
            // (a car switched goes on to the next even when a hold came meanwhile: done is done)
            if self.full_car(car, &r)? {
                self.full_next()?;
            }
        }
    }

    fn full_next(&self) -> Result<()> {
        // (the counts go on adding up over the cars)
        self.full_edit(next_car)?;
        Ok(())
    }

    /// One car ([`Engine::full_car_steps`]). Its copy is made with its writes not waited for where that is safe
    /// ([`Engine::full_hold`]): left part way (a pause, a stop of the server), it is put on the disk, so it is gone on
    /// from even after the machine was off.
    fn full_car(&self, car: CarId, r: &FullRecord) -> Result<bool> {
        let res = self.full_car_steps(car, r);
        let left = match &res {
            Ok(done) => !done && !self.full_get()?.is_none_or(|r| r.cancel),
            Err(_) => self.is_stopping(),
        };
        if left && let Err(err) = self.full_settle() {
            tracing::warn!("full rebuild: car {car}'s copy is made again when the run goes on: {err}");
        }
        // (given up, or stopped as by a crash: never gone on from)
        let held = lock(&self.inner.full).held.take();
        drop(held);
        res
    }

    /// From here on what is written to the copy of the car under way is not waited for, each write on its own, but put
    /// on the disk all at once before anything stands on it ([`Engine::full_settle`]): a copy can always be made again,
    /// and on a hard disk most of a full rebuild was that waiting. Whether it is so (to be noted before anything is
    /// written: [`Seed::unsynced`]); not where one sync would not cover it ([`vault::disk::whole_syncs`]), nor for a
    /// car whose copy was lost so before.
    fn full_hold(&self, r: &FullRecord) -> bool {
        let data = self.inner.db.data_dir();
        let late = !r.sync_each
            && match self.inner.opts.full_sync {
                crate::FullSync::Each => false,
                crate::FullSync::Late => true,
                crate::FullSync::Auto => vault::disk::whole_syncs(data),
            };
        // (the one before let go first: the folder is another's now)
        let before = lock(&self.inner.full).held.take();
        drop(before);
        if late {
            let held = vault::disk::hold_syncs(&data.join(SHADOW));
            lock(&self.inner.full).held = Some(held);
        }
        late
    }

    /// The copy under way on the disk, all of it, its writes waited for from here on, and noted so. After an error (or
    /// a kill meanwhile) its record still says it is not, so it is never gone on from.
    fn full_settle(&self) -> Result<()> {
        let Some(held) = lock(&self.inner.full).held.take() else { return Ok(()) };
        let began = std::time::Instant::now();
        held.settle()
            .map_err(|err| crate::Error::Other(format!("the new history could not be put on the disk: {err}")))?;
        tracing::info!("full rebuild: the new history put on the disk in {} ms", began.elapsed().as_millis());
        self.full_edit(|r| (r.seed.on_disk, r.seed.unsynced) = (true, false))?;
        Ok(())
    }

    /// One car, from where its record is (a restart carries on). Whether it was switched (else it stopped: a
    /// cancel or a hold).
    fn full_car_steps(&self, car: CarId, r: &FullRecord) -> Result<bool> {
        let db = &self.inner.db;
        // a switch whose renames were cut off in this process (a restart's open does it otherwise): its new folder
        // put in place before anything reads the car
        if db.finish_pending_adopt()? {
            tracing::info!("full rebuild: car {car}'s switch cut off between its renames was finished");
        }
        // (a car a run before this one left half switched is made whole whatever is asked from here on)
        let owed;
        let r = if !r.switch_remake
            && (r.phase != Phase::Switching || self.full_switch_state() == SwitchState::Untouched)
            && self.full_half_switched(car)?
        {
            tracing::info!("full rebuild: car {car} was left half switched by a run before: it is made again");
            owed = self.full_edit(|r| r.switch_remake = true)?;
            &owed
        } else {
            r
        };
        let shadow = match self.full_car_at(car, r)? {
            CarAt::Shadow(s) => s,
            // a stop after the switch and before the next car is a car done, not one to copy and decode again; what
            // follows a switch is asked again (a positions note is kept with the car and done by the car's reconcile)
            CarAt::Switched => {
                if !r.switch_records_done {
                    // (found out, not noted: noted before what is left of the shadow goes)
                    self.full_edit(|r| (r.switch_records_done, r.switch_remake) = (true, false))?;
                }
                db.remove_shadow(SHADOW)?;
                self.full_switch_step(SwitchStep::AfterSwitch)?;
                self.full_after_switch(car, r.switch_redo, false)?;
                return Ok(true);
            }
            CarAt::Copy => {
                match self.full_phase(Phase::Copying) {
                    // (no room to say so: what is left of a copy made before goes first, see `full_put_freeing`)
                    Err(crate::Error::Db(err))
                        if err.is_full() && self.full_get()?.is_some_and(|r| r.switch_remake) =>
                    {
                        tracing::warn!("full rebuild: the disk is full, so the copy made before goes first: {err}");
                        db.remove_shadow(SHADOW)?;
                        self.full_phase(Phase::Copying)?;
                    }
                    res => drop(res?),
                }
                // (a cancel or a pause while it waited for the car: stopped)
                let Some(db) = self.full_seed(car)? else { return Ok(false) };
                db
            }
        };
        let se = self.shadow_of(shadow)?;
        let r = self.full_get()?.unwrap_or_else(|| r.clone());
        if r.phase == Phase::Switching {
            return self.full_switch(car, &se);
        }
        if r.phase != Phase::Days {
            self.full_phase(Phase::Decoding)?;
            // the days the days step will go over, as the car's history has them now (counted again exactly when the
            // step starts): the page shows them from the start; each counted as the decoding passes its end (from the
            // car's start: a restart counts again those it decoded before, at once)
            let days = records::meta(db, car)?.days.len() as u64;
            self.full_edit(|r| {
                r.days_done = r.car_base_days;
                r.days_total = r.car_base_days + days;
            })?;
            let job = Arc::new(JobState::for_full(car, self, lock(&self.inner.full_crash_logs).take()));
            {
                let mut full = lock(&self.inner.full);
                full.job = Some(job.clone());
                full.shadow = Some(se.clone());
            }
            // a pause or cancel pressed while the car was copied (no job then to stop): the job is stopped before its
            // first log (the record is read after the job is set, as the pause reads the job after the record)
            if self.full_cancelled() {
                job.cancel_now();
            }
            let res = se.reconcile_car(car, Some(&job));
            lock(&self.inner.full).shadow = None;
            self.inner.full_windows.fetch_add(se.stats().windows_rebuilt, Ordering::SeqCst);
            if matches!(&res, Err(e) if left_for_restart(e)) {
                lock(&self.inner.full).job = None;
                return res.map(|()| false);
            }
            // the counts kept in the record before the job goes
            self.full_edit(|_| {})?;
            lock(&self.inner.full).job = None;
            res?;
            // a pause the job stopped for and a "Start now" right after it leave the record running and not held: the
            // job's own stop still says the logs were not all decoded, so the run carries on from where it is
            if job.cancelled() || self.full_cancelled() {
                return Ok(false);
            }
            self.full_runtime_there()?;
            self.full_lost_none(car, &job.failed())?;
        }
        self.full_not_stopping()?;
        self.full_phase(Phase::Days)?;
        // (days worked out whole before a pause or a stop in the catch-up below are not worked out again)
        if !records::get::<bool>(&se.inner.db, NS, DAYS_DONE_KEY)?.unwrap_or(false) {
            self.full_days(car, &se)?;
            if self.full_cancelled() {
                return Ok(false);
            }
            records::put(&se.inner.db, NS, DAYS_DONE_KEY, &true)?;
        }
        // the logs that arrived while the car was made again, into the new history now (the history in use had them
        // as they came); the last few under the switch's hold
        if !self.full_catch_up(car, &se)? {
            return Ok(false);
        }
        self.full_runtime_there()?;
        // (what the switch puts in the place of the history in use is on the disk first)
        self.full_settle()?;
        self.full_phase(Phase::Switching)?;
        self.full_switch(car, &se)
    }

    /// Where the car under way goes on from, as the run's record and its shadow tell. A shadow this server seeded is
    /// as it was left, or gone: it goes on from it. One an older server seeded may have been half removed when that
    /// was stopped, or half written when the power went, and looks the same: it is used only where it is known to be
    /// whole, else the car is made again from its copy (the history in use is right, or is made right by that).
    fn full_car_at(&self, car: CarId, r: &FullRecord) -> Result<CarAt> {
        let db = &self.inner.db;
        if r.phase == Phase::Switching {
            match self.full_switch_state() {
                SwitchState::Switched => return Ok(CarAt::Switched),
                SwitchState::Unfinished if !r.seed.on_disk => return self.full_old_switch(car, r),
                _ => {}
            }
        }
        if !matches!(r.phase, Phase::Decoding | Phase::Days | Phase::Switching) {
            // (never opened: a copy cut off may not open)
            return Ok(CarAt::Copy);
        }
        if r.seed.unsynced {
            tracing::info!(
                "full rebuild: car {car}'s copy was left with its last writes not on the disk: it is made again"
            );
            self.full_edit(|r| r.sync_each = true)?;
            return Ok(CarAt::Copy);
        }
        if !r.seed.on_disk {
            tracing::info!("full rebuild: car {car}'s copy was made by an older server: it is made again");
            return Ok(CarAt::Copy);
        }
        // (on the disk as it was left: gone on from without waiting for the disk again, noted before it is opened)
        if r.phase != Phase::Switching && self.full_hold(r) {
            self.full_edit(|r| (r.seed.on_disk, r.seed.unsynced) = (false, true))?;
        }
        Ok(match db.open_shadow(SHADOW) {
            Ok(Some(s)) if s.car(car)?.is_some() => CarAt::Shadow(s),
            Ok(_) => CarAt::Copy,
            // (a switch's is an error as any other there: tried again, or the run fails and the history in use stays)
            Err(err) if r.phase == Phase::Switching => return Err(err.into()),
            Err(err) => {
                tracing::warn!("full rebuild: car {car}'s copy does not open, so it is made again: {err}");
                CarAt::Copy
            }
        })
    }

    /// [`Engine::full_car_at`] for a switch an older server may have left after it swapped the car's folder. Its
    /// shadow was whole until the records were switched, and was then removed file by file; or it was removed so for a
    /// cancel, with nothing swapped. So it is never gone on from: the car's records are found switched, or the car is
    /// made again from its copy, whatever is asked meanwhile ([`FullRecord::switch_remake`], noted here).
    fn full_old_switch(&self, car: CarId, r: &FullRecord) -> Result<CarAt> {
        // (none swapped is undone: the car is made again from the history it has, its inputs as kept)
        let again = || {
            tracing::info!("full rebuild: car {car} may be half switched by an older server: it is made again");
            self.full_edit(|r| (r.switch_remake, r.switch_step) = (true, None))?;
            Ok(CarAt::Copy)
        };
        if r.switch_remake {
            return Ok(CarAt::Copy);
        }
        // (the folder is swapped for sure only once the records' step began)
        if !matches!(r.switch_step, Some(SwitchStep::Records | SwitchStep::AfterSwitch)) {
            return again();
        }
        let db = &self.inner.db;
        // (the car's old folder was put back as the db was opened, [`db::Db::open`]: not switched, whatever its records)
        if db.shadow_car_folder(SHADOW, car)? == Some(true) {
            return again();
        }
        let shadow = match db.open_shadow(SHADOW) {
            Ok(Some(s)) if s.car(car)?.is_some() => s,
            Ok(_) | Err(db::Error::Damaged { .. }) => return again(),
            Err(err) => return Err(err.into()),
        };
        // (kept until the last of the records is switched)
        if db.kv().get(NS, &carry_key(car))?.is_some() {
            return again();
        }
        // (the version with them: it is the last of the records switched, and may be all that differs)
        let m = records::meta(&shadow, car)?;
        if (m.days.is_empty() || m.version == records::meta(db, car)?.version)
            && self.full_records_there(car, &shadow)?
        {
            return Ok(CarAt::Switched);
        }
        again()
    }

    /// Whether the car's records are the ones `sdb` (what is left of its shadow) has: they were switched. The days',
    /// the firmware's and the pack's: what the switch copies and nothing of the car changes before its shadow goes.
    fn full_records_there(&self, car: CarId, sdb: &Db) -> Result<bool> {
        let db = &self.inner.db;
        let mut days = 0;
        for ns in [NS, crate::query::battery::PACK_NS, crate::query::pack_logs::NS] {
            for key in sdb.kv().keys(ns)? {
                let Some(rest) = key.strip_prefix(&car_prefix(car)) else { continue };
                if ns == NS && !rest.starts_with("day/") && !rest.starts_with("fw/") {
                    continue;
                }
                if db.kv().get(ns, &key)? != sdb.kv().get(ns, &key)? {
                    return Ok(false);
                }
                days += usize::from(ns == NS && rest.starts_with("day/"));
            }
        }
        Ok(days > 0)
    }

    /// The logs of the car's keys (those the db in use still gives the car) the judge holds (not waiting for their
    /// sidecar) that the shadow has no record of, or a record of that is not what working on it now gives
    /// ([`crate::pipeline::fresh`]: judged again since it was decoded): those that arrived or were judged again after
    /// the shadow's decoding read the judge's book, oldest first. Worked out from the judge
    /// and the shadow alone, so a restart or a pause finds the same. Only the logs judged since the shadow's
    /// [`CATCH_UP_SINCE_KEY`] are looked at (all of them in a shadow from before it was kept), so what this reads grows
    /// with what came since the last catch-up, never with the car's whole history: the switch runs it under its hold,
    /// with `wait` (each key waited for that long at most when the judge holds it: a key it holds longer is left out),
    /// so the car is never held for a key's long judging. Whether every key was read.
    fn full_pending(&self, car: CarId, se: &Engine, wait: Option<std::time::Duration>) -> Result<(Pending, bool)> {
        let sdb = &se.inner.db;
        let Some(c) = sdb.car(car)? else { return Ok((Vec::new(), true)) };
        let since = records::get::<u64>(sdb, NS, CATCH_UP_SINCE_KEY)?.unwrap_or(0);
        let mut found = Vec::new();
        // only the keys the car still has in the db in use: a key an admin gave another car (or took off) meanwhile
        // is still the shadow's copy's, but its new logs are that car's, never this one's new history's (the switch
        // finds the keys changed and makes the car again whole after it)
        let live = &self.inner.db;
        let mut keys = Vec::new();
        for key in &c.vehicle_keys {
            if live.car_for_key(key)? == Some(car) {
                keys.push(key);
            }
        }
        let mut all_read = true;
        for key in keys {
            let judged = match wait {
                None => self.inner.judge.judged_since_here(key, since),
                Some(w) => match self.inner.judge.judged_since_within_here(key, since, w) {
                    Some(v) => v,
                    None => {
                        tracing::info!(
                            "full rebuild: car {car}: a key of it is held by the judge; its switch lets the car go                              for it"
                        );
                        all_read = false;
                        continue;
                    }
                },
            };
            for (name, r) in judged {
                if r.status == ingest::judge::Status::Waiting {
                    continue;
                }
                let Some(start) = records::name_start_ms(&name) else { continue };
                found.push((start, key.clone(), name, r));
            }
        }
        // (oldest first over every key before the days are read: each day's record read once)
        found.sort_by(|a, b| (a.0, &a.1, &a.2).cmp(&(b.0, &b.1, &b.2)));
        let profile = c.profile().dbc_name();
        let mut out = Vec::new();
        let mut day: Option<(u32, Arc<records::DayRec>)> = None;
        for (start, key, name, r) in found {
            let d = records::day_of(start);
            if day.as_ref().is_none_or(|(x, _)| *x != d) {
                day = Some((d, records::day_shared(sdb, car, d)?));
            }
            // (a log the shadow has a record of that the judge judged again since, a key re-pinned or its sidecar
            // come late, is pending too: its record is not what working on it now gives, and the catch-up's work on
            // it, which finds that, makes it again; so is one the server had lost that is back)
            let made = day.as_ref().and_then(|(_, rec)| rec.logs.get(&name));
            if made.is_none_or(|e| !crate::pipeline::fresh(e, &r, profile) || self.log_to_redo(&name, e, &r)) {
                out.push((start, key, name));
            }
        }
        Ok((out, all_read))
    }

    /// Decodes the logs that arrived during the run into the shadow ([`Engine::full_pending`]), with the shadow's own
    /// engine (never the car's lock in use: the car's live work goes on in the history in use meanwhile), over and over
    /// until at most [`CATCH_UP_LAST`] are left, for the switch to take under its hold. A log that cannot be worked on
    /// is tried once per catch-up. `false`: stopped by a cancel or a pause (asked between logs: a pause keeps the car's
    /// turn and its phase, and the next run of it goes on from what the shadow has).
    fn full_catch_up(&self, car: CarId, se: &Engine) -> Result<bool> {
        let mut tried = std::collections::HashSet::new();
        loop {
            self.full_not_stopping()?;
            if self.full_cancelled() {
                return Ok(false);
            }
            // (the book read from here: what is judged after it is the next pass's)
            let read_at = now_ms();
            let todo: Vec<(u64, String, String)> =
                self.full_pending(car, se, None)?.0.into_iter().filter(|(_, _, n)| !tried.contains(n)).collect();
            if todo.len() <= CATCH_UP_LAST {
                // (the windows of logs a pass stopped by a pause or a cancel decoded, rebuilt now: the switch may find
                // nothing left to decode under its hold; nothing is done when none is noted)
                se.rebuild_dirty(car)?;
                return Ok(true);
            }
            tracing::info!("full rebuild: car {car}: {} logs that came meanwhile, into its new history", todo.len());
            for (_, key, name) in todo {
                if self.full_cancelled() {
                    // (what is decoded keeps its windows noted: rebuilt when the catch-up goes on)
                    return Ok(false);
                }
                self.full_not_stopping()?;
                let hook = lock(&self.inner.full_catch_up_hook).clone();
                if let Some(hook) = hook
                    && hook(tried.len() as u64)
                {
                    return Err(crate::Error::Other(CRASHED.into()));
                }
                self.full_catch_up_log(car, se, &key, &name);
                tried.insert(name);
            }
            // (a stop leaves the decoded logs' windows noted: rebuilt when the catch-up goes on)
            self.full_not_stopping()?;
            se.rebuild_dirty(car)?;
            // every log judged before the read went through: the next look (this loop's, the switch's under its
            // hold, a restart's) starts after it (a log that failed was the run's error to show, and is looked at
            // again in place after the switch)
            self.full_catch_up_since(se, read_at)?;
        }
    }

    /// Moves the shadow's [`CATCH_UP_SINCE_KEY`] on to a little before `read_at`, never back.
    fn full_catch_up_since(&self, se: &Engine, read_at: u64) -> Result<()> {
        let sdb = &se.inner.db;
        let since = read_at.saturating_sub(CATCH_UP_SLACK_MS);
        if records::get::<u64>(sdb, NS, CATCH_UP_SINCE_KEY)?.is_some_and(|t| t >= since) {
            return Ok(());
        }
        records::put(sdb, NS, CATCH_UP_SINCE_KEY, &since)
    }

    /// The logs that came since the last catch-up (`todo`, [`Engine::full_pending`] read under the hold, at most
    /// [`CATCH_UP_HELD_MAX`]) into the shadow (the car's lock in use held by the switch, so the history in use takes
    /// none meanwhile): the logs the judge held when the switch began are in the new history before it goes in, but
    /// for those past that many, which the look at the car's logs after the switch decodes. The shadow's windows still
    /// noted are rebuilt also when none came.
    fn full_catch_up_locked(&self, car: CarId, se: &Engine, todo: Vec<(u64, String, String)>) -> Result<()> {
        self.inner.full_locked_logs.fetch_add(todo.len() as u64, Ordering::SeqCst);
        for (_, key, name) in todo {
            self.full_catch_up_log(car, se, &key, &name);
        }
        se.rebuild_dirty(car)
    }

    /// One log into the shadow, its window left noted for the shadow's [`Engine::rebuild_dirty`]; a failure is the
    /// run's error to show (the log is looked at again after the switch, in place).
    fn full_catch_up_log(&self, car: CarId, se: &Engine, key: &str, name: &str) {
        let l = se.car_lock(car);
        let _held = lock(&l);
        let _by = se.held_by(car, "its full rebuild taking in a log that came meanwhile");
        if let Err(err) = se.log_locked(car, key, name, false, false) {
            tracing::warn!("full rebuild: car {car}: the log {name} that came meanwhile: {err}");
            let msg = err.to_string();
            if let Err(e) = self.full_edit(|r| r.error(Some(car), Some(name.to_string()), msg)) {
                tracing::warn!("full rebuild: its record could not be written: {e}");
            }
        }
    }

    /// Whether a full rebuild's logs (`job`, the first of them starting at `first`, `skipped` done before a restart)
    /// get their windows once per day of logs ([`crate::Options::full_by_day`], [`FULL_RUN_LOGS`]) and not per
    /// [`crate::Options::window_batch`] logs, or after every log beside an API input.
    ///
    /// Only where nothing worked out from logs is stored in the shadow at or after the first of them: a full
    /// rebuild's shadow starts empty of it, and one carried on after a restart has there only what the logs it
    /// decoded before gave, all of them older than these. Then a window's rows depend only on the data up to the
    /// newest log decoded and on the rows before it, and its bounds and the ids it carries come from the rows
    /// before it: so the windows a day of logs changes, rebuilt once after the day's last log, give what they give
    /// rebuilt after each of its logs (`crates/sentry-mate/src/window_batch.rs`, `a_full_rebuild_by_day_*`). Beside
    /// an API input too: in the shadow the car's newest data is its newest log's, so a window never reaches the
    /// API's samples ahead of the logs (the in-place rebuild of a car, whose newest data is the API's, does: there a
    /// window per log stays).
    ///
    /// The days one after the other, not at once: a day's window starts at the last settled point before it,
    /// which the day before's window found, and carries the ids of the rows it rebuilds there (a state, a drive or a
    /// charge that goes on across midnight).
    pub(crate) fn full_by_day(
        &self,
        car: CarId,
        job: Option<&JobState>,
        first: Option<u64>,
        skipped: u64,
    ) -> Result<bool> {
        let Some(t) = first else { return Ok(false) };
        if !self.inner.opts.full_by_day || !job.is_some_and(|j| j.full) {
            return Ok(false);
        }
        let db = &self.inner.db;
        if skipped > 0 {
            // (carried on: the logs decoded before are all older than these)
            let meta = records::meta(db, car)?;
            for d in meta.days.range(records::day_of(t)..) {
                let rec = records::day_shared(db, car, *d)?;
                if rec.logs.keys().any(|n| records::name_start_ms(n).is_some_and(|s| s >= t)) {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let q = db::Query { limit: 1, source: Some(Source::Live), ..db::Query::between(t, u64::MAX) };
        Ok(db.list::<db::StateRow>(car, &q)?.items.is_empty()
            && db.list::<model::Drive>(car, &q)?.items.is_empty()
            && db.list::<model::Charge>(car, &q)?.items.is_empty())
    }

    /// The worker goes no further once the server is stopping ([`Engine::stopping`]): the run is left as it stands.
    pub(crate) fn full_not_stopping(&self) -> Result<()> {
        if self.inner.stopping.load(Ordering::SeqCst) {
            return Err(crate::Error::Other(STOPPING.into()));
        }
        Ok(())
    }

    /// The same when the engine's runtime is gone and nobody said so (dropped under the worker): the questions about
    /// the stored logs get no answer from then on, and "no answer" reads as "no logs". Asked after the decoding and
    /// before a switch, so a history made of no answers is never taken for a finished one.
    fn full_runtime_there(&self) -> Result<()> {
        self.full_not_stopping()?;
        let rt = self.handle()?;
        if rt.block_on(rt.spawn_blocking(|| ())).is_err() {
            return Err(crate::Error::Other(STOPPING.into()));
        }
        Ok(())
    }

    /// Refuses to go on when the new history would be poorer than the one in use: a log that history was made from
    /// (it has it as decoded) could not be worked on now (its stored file can't be read any more). What it held is
    /// still in the history in use and can't be made again, so that history is kept. A log that could not be read
    /// before either is left out as it was.
    fn full_lost_none(&self, car: CarId, failed: &[String]) -> Result<()> {
        let db = &self.inner.db;
        let mut lost = Vec::new();
        for name in failed {
            if matches!(records::entry(db, car, name)?, Some(e) if matches!(e.outcome, records::Outcome::Decoded { .. }))
            {
                lost.push(name.as_str());
            }
        }
        let Some(first) = lost.first() else { return Ok(()) };
        let (n, s, they, them, files) = match lost.len() {
            1 => (1, "", "it", "it", "its stored file is"),
            n => (n, "s", "they", "them", "their stored files are"),
        };
        let more = if n > 1 { format!(", the first {first}") } else { format!(", {first}") };
        Err(crate::Error::Other(format!(
            "{n} stored log{s} that the history in use was made from could not be read again{more}: {files} damaged \
             or cut short (the server's log names the file). The history in use still has what {they} held and a \
             new one would be without {them}, so it was kept. Put the file back from a backup, then start the full \
             rebuild again"
        )))
    }

    /// The car's record as it is for its inputs now. (A switch of the car that stopped half way through its records,
    /// in a run before this one, kept the history in use's part of them: it is the car's still, with what came since,
    /// until a switch of the car is done.)
    fn full_inputs_now(&self, car: CarId) -> Result<CarMeta> {
        let db = &self.inner.db;
        Ok(match records::get::<(CarMeta, Vec<(u64, u64)>)>(db, NS, &carry_key(car))? {
            Some((m, _)) => merged_inputs(&m, &records::meta(db, car)?),
            None => records::meta(db, car)?,
        })
    }

    /// `err` as the worker's stop ([`STOPPING`]) when it is a step the engine's stop ended ([`Engine::stopped_here`]):
    /// the run is then left as it stands for the next start ([`left_for_restart`]), not ended as failed.
    fn full_left_if_stopping(&self, err: crate::Error) -> crate::Error {
        if self.is_stopping() && Self::stopped_here(&err) { crate::Error::Other(STOPPING.into()) } else { err }
    }

    /// Starts the car's shadow: its folder copied (without SMO's series), its kept keys copied in, then what was
    /// worked out from CAN logs cleared there.
    fn full_seed(&self, car: CarId) -> Result<Option<Db>> {
        let db = &self.inner.db;
        // (every log judged before this is in the judge's book when the shadow's decoding reads it)
        let began = now_ms();
        // a drives table that does not read is mended first (what it held that nothing else keeps, as far as it
        // reads, and what the imports' kept uploads give back): the shadow is copied from the mended one, and the
        // purposes are put back on their drives once the new history is in ([`Engine::finish_repair`])
        {
            let l = self.car_lock(car);
            let Some(_held) = self.full_car_lock(car, &l, None, true)? else { return Ok(None) };
            if matches!(db.count::<model::Drive>(car), Err(ref e) if crate::repair::is_drives_damage(car, e)) {
                // (one the engine's stop ends, as while it waits for the web side at the server's start: the run is
                // left as it stands for the next start, never ended as failed)
                self.repair_drives_locked(car).map_err(|e| self.full_left_if_stopping(e))?;
            }
            // the API data the inputs store from now on is noted for the switch, as it comes: what is absorbed into a
            // span noted before (a backfill, a batch sent again) would not show in what the history in use notes
            records::start_api_since_seed(db, car)?;
        }
        // What the history in use has noted of its API data, and its inputs' newest data: taken before the copy. What
        // an input stores while the car is copied (the car is not held for it) and after the copy's last pass is not
        // in the copy, and is built in at the switch only as noted after the seed (its span carried, its input's
        // newest moved). What is stored before the last pass is in the copy, and is built in again: never missed.
        let seed_dirty = records::api_dirty(db, car)?;
        let seed_last = api_lasts(&self.full_inputs_now(car)?);
        // the whole rebuilds asked for whose change the copy has: done with the switch
        self.asked_copied(car)?;
        let record = self.full_get()?.ok_or_else(|| crate::Error::Other("the full rebuild's record is gone".into()))?;
        let held = self.full_hold(&record);
        let (shadow, report) = db.shadow_report(SHADOW, car)?;
        // (tests: what comes in the instant after the copy's last pass)
        let hook = lock(&self.inner.full_seed_hook).clone();
        if let Some(hook) = hook {
            hook();
        }
        let bytes = report.bytes;
        tracing::info!(
            "full rebuild: car {car} copied beside its history ({} MB in {} passes), its data held for the last \
             {} ms ({} kB)",
            report.bytes >> 20,
            report.passes,
            report.locked_ms,
            report.locked_bytes >> 10
        );
        let real_meta = self.full_inputs_now(car)?;
        // the engine's keys of the car that are not worked out from its logs, and the places' extras
        for key in db.kv().keys(NS)? {
            let mine = key.starts_with(&car_prefix(car)) && !derived_engine_key(car, &key);
            if mine || key.starts_with("place/") {
                copy_key(db, &shadow, NS, &key)?;
            }
        }
        records::put_meta(&shadow, car, &inputs_meta(&real_meta))?;
        records::put(&shadow, NS, CATCH_UP_SINCE_KEY, &began.saturating_sub(CATCH_UP_SLACK_MS))?;
        for ns in KEPT {
            for key in db.kv().keys(ns)? {
                if key.starts_with(&car_prefix(car)) && !cache_in_kept(ns, car, &key) {
                    copy_key(db, &shadow, ns, &key)?;
                }
            }
        }
        let se = self.shadow_of(shadow.clone())?;
        {
            let l = se.car_lock(car);
            let _held = lock(&l);
            let _by = se.held_by(car, "its full rebuild clearing its copy's history");
            se.clear_window(car, 0, u64::MAX)?;
        }
        // (all of it on the disk before the record says the car is past its copying; noted, while its writes are held)
        shadow.sync_folders()?;
        self.full_edit(|r| {
            r.bytes_copied = bytes;
            let unsynced = held;
            r.seed =
                Seed { api_last: seed_last.clone(), api_dirty: Some(seed_dirty.clone()), on_disk: !unsynced, unsynced };
            (r.switch_step, r.switch_records_done) = (None, false);
            // (a car started again from its copy: its logs and its days are counted from the cars before it)
            r.logs_done = r.car_base_logs;
            r.logs_total = r.car_base_logs;
            r.bytes_done = r.car_base_bytes;
            r.bytes_total = r.car_base_bytes;
            r.logs_failed = r.car_base_failed;
            r.days_done = r.car_base_days;
        })?;
        Ok(Some(shadow))
    }

    /// The pack's readings of every record day, worked out in the shadow (kept with it, switched in with it).
    fn full_days(&self, car: CarId, se: &Engine) -> Result<()> {
        let Some(c) = se.inner.db.car(car)? else { return Ok(()) };
        let all: Vec<u32> = records::meta(&se.inner.db, car)?.days.into_iter().rev().collect();
        // the days worked out already (as the decoding passed their ends, or before a restart in this step) count as
        // done at once; only the rest are worked out here, the step's speed of those alone (a restart in this phase
        // counts the car's days again)
        let mut days = Vec::new();
        for d in &all {
            self.full_not_stopping()?;
            let current = crate::query::battery::day_pack_current(se, &c, *d);
            if !matches!(current, Ok(true)) {
                days.push(*d);
            }
        }
        let current = (all.len() - days.len()) as u64;
        let base = self.full_edit(|r| {
            r.days_done = r.car_base_days + current;
            r.days_total = r.car_base_days + all.len() as u64;
            r.base_days = r.days_done;
            r.last_progress_ms = now_ms();
        })?;
        let base = base.days_done;
        let mut last = now_ms();
        for (i, d) in days.iter().enumerate() {
            // (looked at before each day, and the day's decoding stops at the engine's stop: a stop waits for this
            // thread, so it ends within one log; a day stopped keeps nothing and is worked out again on the next run)
            self.full_not_stopping()?;
            let day = crate::query::decoding::with_cancel(self.inner.stopping.clone(), || {
                crate::query::battery::day_pack_all_read(se, &c, *d)
            });
            if let Err(err) = day {
                self.full_not_stopping()?;
                let day = chrono::DateTime::from_timestamp_millis(i64::from(*d) * 86_400_000)
                    .map_or_else(|| d.to_string(), |t| t.format("%Y-%m-%d").to_string());
                self.full_edit(|r| r.error(Some(car), None, format!("The pack's readings of {day} (UTC): {err}")))?;
            }
            let now = now_ms();
            if now.saturating_sub(last) >= NOTE_EVERY_MS || i + 1 == days.len() {
                last = now;
                if self.full_cancelled() {
                    return Ok(());
                }
                self.full_not_stopping()?;
                self.full_edit(|r| {
                    r.days_done = base + i as u64 + 1;
                    r.last_progress_ms = now;
                })?;
            }
        }
        Ok(())
    }

    /// The shadow `se`'s days of `car` in `range` (record days, as the shadow has them now) whose logs are all decoded
    /// (the decoding passed their ends): their pack readings worked out now, as the days step would (kept in the
    /// shadow, so the step finds them done). How many were worked out; a day that failed or was stopped is not
    /// counted and says nothing here: the days step works it out again and tells its error.
    ///
    /// `cancel` is the decoding job's cancel, which a pause or cancel of the rebuild sets: looked at before each day
    /// and within a day's decoding (as the server's stop is), so a pause or cancel is not held up by a catch-up of
    /// many days decoded before a restart; the days left are the Days step's, under its own pause and cancel.
    pub(crate) fn full_days_final(
        &self,
        se: &Engine,
        car: CarId,
        range: impl std::ops::RangeBounds<u32>,
        cancel: &Arc<AtomicBool>,
    ) -> u64 {
        let Ok(Some(c)) = se.inner.db.car(car) else { return 0 };
        let Ok(meta) = records::meta(&se.inner.db, car) else { return 0 };
        let mut n = 0;
        for d in meta.days.range(range) {
            if self.full_not_stopping().is_err() || cancel.load(Ordering::SeqCst) || self.full_cancelled() {
                break;
            }
            let day = crate::query::decoding::with_cancel_or(cancel.clone(), self.inner.stopping.clone(), || {
                crate::query::battery::day_pack_all_read(se, &c, *d)
            });
            if day.is_ok() {
                n += 1;
            }
        }
        n
    }

    /// The switch's step `step` starts: noted with the time (its progress), and a test's stop there done.
    fn full_switch_step(&self, step: SwitchStep) -> Result<()> {
        self.full_edit(|r| {
            r.switch_step = Some(step);
            r.last_progress_ms = now_ms();
            if step != SwitchStep::WaitingForLock {
                r.switch_waiting_for = None;
            }
        })?;
        lock(&self.inner.full).switch_noted_ms = now_ms();
        loop {
            let t = *lock(&self.inner.full_switch_test);
            match t {
                Some((at, SwitchTest::Hold)) if at == step => {
                    self.full_not_stopping()?;
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Some((at, SwitchTest::Panic(n))) if at == step && n > 0 => {
                    *lock(&self.inner.full_switch_test) = (n > 1).then_some((at, SwitchTest::Panic(n - 1)));
                    #[allow(clippy::panic)]
                    {
                        panic!("a test's panic at {step:?}");
                    }
                }
                Some((at, SwitchTest::Crash)) if at == step => {
                    *lock(&self.inner.full_switch_test) = None;
                    return Err(crate::Error::Other(CRASHED.into()));
                }
                Some((at, SwitchTest::Fail)) if at == step => {
                    *lock(&self.inner.full_switch_test) = None;
                    return Err(crate::Error::Other(format!("stopped at the switch's {step:?} for a test")));
                }
                _ => return Ok(()),
            }
        }
    }

    /// The bytes of the inputs' series copied so far into the new history: written at most every
    /// [`NOTE_EVERY_MS`] (the car's lock may be held: the record's own lock is taken after it, never before).
    fn full_switch_bytes(&self, bytes: u64) {
        let now = now_ms();
        {
            let mut f = lock(&self.inner.full);
            if now.saturating_sub(f.switch_noted_ms) < NOTE_EVERY_MS {
                return;
            }
            f.switch_noted_ms = now;
        }
        if let Err(err) = self.full_edit(|r| {
            r.switch_bytes = bytes;
            r.last_progress_ms = now;
        }) {
            tracing::warn!("full rebuild: the switch's progress could not be written: {err}");
        }
    }

    /// The car's lock taken for the copy (`step` none) or the switch: counted as live work waiting while it waits (a
    /// long job of the car steps aside between its steps: [`Engine::let_live_in`]), with what it waits for noted
    /// every [`NOTE_EVERY_MS`] ([`FullRecord::switch_waiting_for`]).
    fn full_car_lock<'a>(
        &self,
        car: CarId,
        l: &'a std::sync::Mutex<()>,
        step: Option<SwitchStep>,
        may_give_up: bool,
    ) -> Result<Option<std::sync::MutexGuard<'a, ()>>> {
        // (a wait of a moment is not noted: the first note after 200 ms, then every NOTE_EVERY_MS)
        let began = now_ms();
        let mut last = began.saturating_sub(NOTE_EVERY_MS).saturating_add(200);
        let mut noted = false;
        let mut logged = 0u64;
        let mut stop = None;
        // (noted while it waits, whatever way it ends: a piece of the car's noted windows its lane rebuilds is given up
        // for it at once, [`Engine::full_waits_for_car`])
        struct Waits<'a>(&'a std::sync::atomic::AtomicU64);
        impl Drop for Waits<'_> {
            fn drop(&mut self) {
                self.0.store(0, Ordering::SeqCst);
            }
        }
        self.inner.full_waits_for.store(u64::from(car) + 1, Ordering::SeqCst);
        let waits = Waits(&self.inner.full_waits_for);
        let held = self.lock_live_with(car, l, || {
            let now = now_ms();
            if now.saturating_sub(last) < NOTE_EVERY_MS {
                return true;
            }
            last = now;
            if let Err(err) = self.full_not_stopping() {
                stop = Some(err);
                return false;
            }
            // a cancel or a pause while it waits (the car not touched yet): it waits no longer
            if may_give_up && self.full_cancelled() {
                return false;
            }
            let who = self.car_lock_holder(car);
            // (the record every NOTE_EVERY_MS, the server's log once a minute)
            if now.saturating_sub(logged) >= 60_000 {
                logged = now;
                tracing::info!(
                    "full rebuild: still waiting for car {car} after {} s, the car busy with {who}",
                    now.saturating_sub(began) / 1000
                );
            }
            noted = true;
            if let Err(err) = self.full_edit(|r| {
                if step.is_some() {
                    r.switch_step = step;
                }
                r.switch_waiting_for = Some(who);
            }) {
                tracing::warn!("full rebuild: its wait for the car could not be written: {err}");
            }
            true
        });
        drop(waits);
        let g = match (held, stop) {
            (Some(g), _) => g,
            (None, Some(err)) => return Err(err),
            // (asked to stop while it waited)
            (None, None) => {
                if noted {
                    self.full_edit(|r| r.switch_waiting_for = None)?;
                }
                return Ok(None);
            }
        };
        if noted {
            // (the record's lock after the car's: the lock order kept)
            self.full_edit(|r| {
                r.switch_waiting_for = None;
                r.last_progress_ms = now_ms();
            })?;
        }
        Ok(Some(g))
    }

    /// Switches the car to its shadow's history, under the car's lock. Each step is noted as it starts
    /// ([`FullRecord::switch_step`]). Lock order: the car's lock, then the record's (`full_start`), never the other
    /// way round (nothing takes a car's lock under the record's).
    fn full_switch(&self, car: CarId, se: &Engine) -> Result<bool> {
        let db = &self.inner.db;
        let sdb = &se.inner.db;
        let seed = self.full_get()?.map(|r| r.seed).unwrap_or_default();
        // (a switch whose folder an attempt before swapped is finished whatever is asked meanwhile: its wait for the
        // car gives up only for a stop of the server)
        let untouched = sdb.car_folder_exists(car);
        // The inputs' series (the APIs' and the imports') copied into the new history while the car is in use, the
        // car not held: under the hold below only what changed since is copied again. (A stop here leaves the car as
        // it was: the copy is made again by the next attempt.)
        let mut prep = if untouched {
            // (tests: called once, from inside the copy)
            let hook = std::cell::Cell::new(lock(&self.inner.full_prepare_hook).clone());
            Some(db.adopt_prepare(car, sdb, &|p| {
                if let db::AdoptProgress::Copied(bytes) = p {
                    self.full_switch_bytes(bytes);
                    if let Some(hook) = hook.take() {
                        hook();
                    }
                }
            })?)
        } else {
            None
        };
        // the logs that came during the copy (or, a run carried on in its switch after a pause or a restart, since
        // it stopped), into the new history now, the car not held: under the hold only what came during the wait for
        // the car is left. (A cancel or a pause here leaves the car untouched, as one in the wait below does.)
        if untouched && !self.full_catch_up(car, se)? {
            return Ok(false);
        }
        // the series' copy brought up to date with what was stored meanwhile (an import writes a file a day, each
        // synced as it is copied), as late as can be, the car not held
        let up_to_date = |prep: &mut Option<db::AdoptPrep>| -> Result<()> {
            if let Some(p) = prep {
                self.full_not_stopping()?;
                db.adopt_again(car, sdb, p, &|p| {
                    if let db::AdoptProgress::Copied(bytes) = p {
                        self.full_switch_bytes(bytes);
                    }
                })?;
            }
            Ok(())
        };
        up_to_date(&mut prep)?;
        let (redo, positions) = {
            self.full_switch_step(SwitchStep::WaitingForLock)?;
            let l = self.car_lock(car);
            // the logs that came during the wait for the car, read once it is held: more than the last few (an import
            // stored many, or the wait was long), and the car is let go again and they are decoded into the new
            // history the car not held, as before the wait (a few times at most: of logs that keep coming faster than
            // that, at most CATCH_UP_HELD_MAX are taken under the hold, so the car is never held for a backlog). A
            // key the judge holds (a long judging of all its logs) is waited for HELD_JUDGE_WAIT at most under the
            // hold: past that the car is let go too, and the catch-up waits for the key the car not held; should it
            // still be held at the last round, its logs are left to the look after the switch
            let mut rounds = 0;
            let (_held, pending) = loop {
                let Some(g) = self.full_car_lock(car, &l, Some(SwitchStep::WaitingForLock), untouched)? else {
                    return Ok(false);
                };
                let (mut pending, all_read) = if sdb.car_folder_exists(car) {
                    self.full_pending(car, se, Some(HELD_JUDGE_WAIT))?
                } else {
                    (Vec::new(), true)
                };
                // (and the series' files an import stored meanwhile: more than a few to copy and sync under the hold,
                // and the car is let go for them too)
                let much = match &prep {
                    Some(p) => db.adopt_much_left(car, p)?,
                    None => false,
                };
                if (all_read && !much && pending.len() <= CATCH_UP_LAST) || rounds >= CATCH_UP_ROUNDS {
                    // (never more than CATCH_UP_HELD_MAX under the hold, the oldest: the newer ones, not in the new
                    // history yet, show as arriving and are decoded into it by the look at the car's logs its switch
                    // asks for, or by the whole-car rebuild that follows it)
                    if pending.len() > CATCH_UP_HELD_MAX {
                        tracing::info!(
                            "full rebuild: car {car}: {} logs came while its switch waited for it; {} under its hold, \
                             the rest right after it",
                            pending.len(),
                            CATCH_UP_HELD_MAX
                        );
                        pending.truncate(CATCH_UP_HELD_MAX);
                    }
                    break (g, pending);
                }
                drop(g);
                rounds += 1;
                tracing::info!(
                    "full rebuild: car {car}: {} logs{} came while its switch waited for it, into its new history first",
                    pending.len(),
                    if much { " and many files of its inputs" } else { "" }
                );
                if !self.full_catch_up(car, se)? {
                    return Ok(false);
                }
                up_to_date(&mut prep)?;
            };
            let _by = self.held_by(car, "its full rebuild's switch");
            // the positions' rebuild noted on the history in use, before the switch takes the note away with the rest
            // of the old history's
            let noted = records::redo(db, car, records::Redo::Positions)?;
            if sdb.car_folder_exists(car) {
                // the logs that came since the catch-up just before the wait for the car (what came during that
                // wait, looked for among the logs judged since that catch-up's read alone), into the new history:
                // the car held, the history in use takes none meanwhile, so every log the judge holds now is in the
                // new history before it goes in
                self.full_catch_up_locked(car, se, pending)?;
                // what came meanwhile and is not made again: imported rows (an import ran) and the updates the
                // live inputs named (the Tesla API, TeslaFi, local TeslaMate)
                self.full_switch_step(SwitchStep::CarryingImports)?;
                for src in [Source::Teslamate, Source::Teslafi] {
                    carry::<model::Drive>(db, sdb, car, src)?;
                    carry::<model::Charge>(db, sdb, car, src)?;
                    carry::<db::StateRow>(db, sdb, car, src)?;
                    carry::<db::UpdateRow>(db, sdb, car, src)?;
                }
                let api_updates: Vec<db::UpdateRow> =
                    crate::pipeline::all_rows::<db::UpdateRow>(db, car, 0, u64::MAX, Some(Source::Live))?
                        .into_iter()
                        .filter(|u| crate::query::software::input_update(&u.update))
                        .collect();
                sdb.upsert(car, &api_updates)?;
                // the drives and charges made again keep the ids they have in the history in use (as a window's
                // rebuild keeps them), so what points at them (costs typed or kept, purposes, notes) stays with them
                // (those a rebuild in place cleared and did not give back yet have the ids they had before it)
                self.full_switch_step(SwitchStep::KeepingIds)?;
                let cleared = records::cleared_rows(db, car)?.unwrap_or_default();
                keep_ids::<model::Drive>(db, sdb, car, (&cleared, cleared.drives.as_slice()), |d, id| d.id = id)?;
                keep_ids::<model::Charge>(db, sdb, car, (&cleared, cleared.charges.as_slice()), |c, id| {
                    c.id = id;
                    if let Ok(Some(k)) = records::cost(db, car, id, c.start_ms) {
                        c.cost = Some(k.amount);
                    }
                })?;
                self.full_switch_step(SwitchStep::CopyingSeries)?;
                // (the bytes are written from inside the copy, the car's lock held: the record's lock after it)
                let swap_err = std::cell::RefCell::new(None);
                let progress = |p: db::AdoptProgress| match p {
                    db::AdoptProgress::Copied(bytes) => self.full_switch_bytes(bytes),
                    db::AdoptProgress::Swapping(bytes) => {
                        if let Err(err) = self.full_edit(|r| {
                            r.switch_bytes = bytes;
                        }) {
                            tracing::warn!("full rebuild: the switch's progress could not be written: {err}");
                        }
                        if let Err(err) = self.full_switch_step(SwitchStep::Swapping) {
                            *swap_err.borrow_mut() = Some(err);
                        }
                    }
                };
                // (only what changed since the copy made before the hold: the car is held for seconds, not for the
                // whole copy)
                let prep = match prep.take() {
                    Some(p) => p,
                    None => db.adopt_prepare(car, sdb, &progress)?,
                };
                db.adopt_finish(car, sdb, prep, &progress)?;
                if let Some(err) = swap_err.into_inner() {
                    return Err(err);
                }
            } else {
                // switched by an attempt before this one, which stopped after the renames: the car's folder read
                // again as it is now (what that attempt did after them may not have been done)
                db.reload_car(car)?;
            }
            // the car's Now as the new history works it out from its logs, unless a newer one came meanwhile (an
            // input's): the one kept was worked out with the old decoding (a position of another layout). Also when
            // an attempt before this one swapped the folder (the shadow's record still has it)
            // ([`Engine::adopt_rebuilt_now`])
            self.adopt_rebuilt_now(car, sdb)?;
            self.full_switch_step(SwitchStep::Records)?;
            self.full_switch_records(car, sdb, &seed)?;
            // what is kept by the month a row starts in goes with a row whose start the new history has in another
            // month (after the swap, also when an attempt before this one made it: it can run again; the background
            // run the switch's end asks for does what could not be done here)
            let costs = crate::costs::mend_months(self, car).map(|_| ());
            let purposes = crate::query::logbook::mend_months(db, car).map(|_| ());
            if let Err(err) = costs.and(purposes) {
                tracing::warn!("full rebuild: car {car}: costs or purposes by the month could not be moved: {err}");
            }
            {
                let mut t = lock(&self.inner.full_switch_test);
                if *t == Some((SwitchStep::Records, SwitchTest::FailAfter)) {
                    *t = None;
                    return Err(crate::Error::Other("stopped just after the switch's records for a test".into()));
                }
            }
            // The positions are owed again when a GPS layout was set while the run went on (its logs were decoded
            // with the layout of its start: compared here, under the lock a layout's note is taken under), or when
            // a change of it was still noted (its own rebuild let go or still settling: the Now may keep a position
            // of the old layout). Noted at a later generation than any the history in use had, so a job that began
            // with an older one does not take this note away when it ends.
            // (a note on the history in use alone owes nothing: the new history's logs were all decoded with the
            // layout of now, and its Now is the new history's; redoing them in place would decode every log once
            // more, one at a time, under the car's lock)
            let positions = self.gps_layout(car)? != se.gps_layout(car)?;
            if positions {
                let shadow = records::redo(sdb, car, records::Redo::Positions)?;
                let next = noted.max(shadow).unwrap_or(0).saturating_add(1);
                records::set_redo(db, car, records::Redo::Positions, next)?;
            }
            self.finish_repair(car, None)?;
            // a change of the car's order or keys meanwhile was built into the old history only
            let (a, b) = (db.car(car)?, sdb.car(car)?);
            let redo = a.as_ref().map(|c| (&c.preferred_key, &c.vehicle_keys))
                != b.as_ref().map(|c| (&c.preferred_key, &c.vehicle_keys))
                || self.source_order(car) != se.source_order(car);
            // (a whole rebuild asked for before the copy was made is done with this history: never made again in place)
            if !redo {
                self.asked_switched(car)?;
            }
            (redo, positions)
        };
        // (a shadow an older server decoded, its switch finished after an update: the car is still out of date, made
        // again by its copy taken in after the others; a cancel before then leaves it so)
        if car_version(db, car)?.is_some_and(|v| v != derived_version()) {
            lock(&self.inner.version_stale).insert(car);
        } else {
            lock(&self.inner.version_stale).remove(&car);
        }
        // (the records are on the disk, removals too: noted, and only then the shadow goes)
        self.full_edit(|r| (r.switch_redo, r.switch_records_done, r.switch_remake) = (redo, true, false))?;
        db.remove_shadow(SHADOW)?;
        // (the note of the API data stored since the seed kept until here: an attempt again after the records were
        // switched carries what was stored after the seed from it, as the first did. One left by a stop here goes
        // as the run ends. Deleted under the car's lock: an input's store adds its span to the note by a read and a
        // write under that lock, and would write it back. The lock taken as the switch's first is, counted as live
        // work waiting and its wait noted: a long job of the car that took it as the block above let it go steps
        // aside between its steps instead of keeping the switch waiting to its end. A stop of the server meanwhile
        // leaves the note, which goes as the run ends)
        {
            let l = self.car_lock(car);
            match self.full_car_lock(car, &l, None, false) {
                Ok(Some(_held)) => {
                    let hook = lock(&self.inner.full_since_seed_end_hook).clone();
                    if let Some(hook) = hook {
                        hook();
                    }
                    if let Err(err) = records::end_api_since_seed(db, car) {
                        tracing::warn!(
                            "full rebuild: car {car}'s note of the API data stored during the run stays: {err}"
                        );
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!("full rebuild: car {car}'s note of the API data stored during the run stays: {err}");
                }
            }
        }
        self.full_switch_step(SwitchStep::AfterSwitch)?;
        self.emit(Event::Rows {
            car,
            kinds: vec!["drives", "charges", "updates", "visits", "states"],
            from_ms: 0,
            to_ms: u64::MAX,
        });
        self.place_costs_in(car, 0, u64::MAX);
        self.emit_now(car);
        self.full_after_switch(car, redo, positions)?;
        Ok(true)
    }

    /// What follows a car's switch: the logs that came during the rebuild (not recorded in the new history), the API
    /// data that came, the days' readings and long periods worked out again ahead.
    fn full_after_switch(&self, car: CarId, redo: bool, positions: bool) -> Result<()> {
        if redo {
            self.rebuild_because(
                crate::Scope::car(car),
                crate::jobs::What::WHOLE,
                Cause::new("full_rebuild", "The car's keys or source order changed while its full rebuild ran"),
                false,
            )?;
        } else {
            if positions {
                // (only the logs whose positions the layout gives, as a layout change does; the start's look at the
                // car below leaves them to this job)
                self.rebuild_because(crate::Scope::car(car), crate::jobs::What::POSITIONS, Cause::gps_layout(), false)?;
            }
            self.send(Work::Reconcile { car: Some(car) });
        }
        self.send(Work::ApiBuild { car });
        crate::query::pack_logs::start(self, car);
        self.warm(Some(car));
        Ok(())
    }

    /// The car's records switched to the shadow's (its lock held, its folder switched): the keys worked out from
    /// its logs replaced, its kept working values dropped, the rest left as they are.
    fn full_switch_records(&self, car: CarId, sdb: &Db, seed: &Seed) -> Result<()> {
        let db = &self.inner.db;
        // What the history in use gives the new one (its inputs' part of the record, the API data to build in), kept
        // before its keys are deleted below: an attempt cut off between them carries these, never the empty record
        // the deletion left.
        let carry_key = carry_key(car);
        // (what an attempt before this one kept, with what came since: an input's data that arrived between two
        // attempts is in the record now, the rest only in what was kept)
        let kept: Option<(CarMeta, Vec<(u64, u64)>)> = records::get(db, NS, &carry_key)?;
        let now_meta = records::meta(db, car)?;
        let real_meta = match &kept {
            Some((m, _)) => merged_inputs(m, &now_meta),
            None => now_meta,
        };
        let mut dirty = kept.map(|(_, d)| d).unwrap_or_default();
        // (of the API data the history in use has noted, only what was stored after the seed, as it was noted then:
        // the rest is in the new history, built from all the stored API data. A run seeded before that was noted
        // carries what was noted after the seed apart from the spans it had then, and one seeded before even that was
        // kept carries it all, as it always did)
        match (records::api_since_seed(db, car)?, &seed.api_dirty) {
            (Some(since), _) => dirty.extend(since),
            (None, Some(then)) => dirty.extend(records::api_dirty(db, car)?.into_iter().filter(|s| !then.contains(s))),
            (None, None) => dirty.extend(records::api_dirty(db, car)?),
        }
        dirty.extend(records::api_dirty(sdb, car)?);
        if let Some(from) = came_during(&real_meta, &seed.api_last) {
            // API data came during the rebuild: built in again from where the inputs that got some had their newest
            // then (a day before), never from an input that got none (one that stopped long ago would put this at
            // the start of the history, and the whole history would be built again in one go, the car held)
            dirty.push((from.saturating_sub(records::DAY_MS), u64::MAX));
        }
        let dirty = crate::pipeline::join_spans(dirty);
        records::put(db, NS, &carry_key, &(inputs_meta(&real_meta), dirty.clone()))?;
        for key in db.kv().keys(NS)? {
            if derived_engine_key(car, &key) {
                db.kv().delete(NS, &key)?;
            }
        }
        for ns in CACHES.iter().chain(&[crate::query::vehicle::NS]) {
            for key in db.kv().keys(ns)? {
                if key.starts_with(&car_prefix(car)) && (CACHES.contains(ns) || cache_in_kept(ns, car, &key)) {
                    db.kv().delete(ns, &key)?;
                }
            }
        }
        for key in sdb.kv().keys(NS)? {
            // (not copied: the car's meta, and the note of the API data with its windows built in slices, which the
            // switch works out apart)
            let api = [format!("car/{car}"), format!("car/{car}/api_dirty"), format!("car/{car}/api_dirty_going")];
            if derived_engine_key(car, &key) && !api.contains(&key) {
                copy_key(sdb, db, NS, &key)?;
            }
        }
        // (the logs' windows built in slices in the new history: each its own write here, never one a build of the
        // history in use wrote, so none of those keeps its plan of the window for the new history)
        records::restamp_noted_going(db, car, false, 0, u64::MAX)?;
        for ns in [crate::query::battery::PACK_NS, crate::query::pack_logs::NS] {
            for key in sdb.kv().keys(ns)? {
                if key.starts_with(&car_prefix(car)) {
                    copy_key(sdb, db, ns, &key)?;
                }
            }
        }
        let t = *lock(&self.inner.full_switch_test);
        match t {
            Some((SwitchStep::Records, SwitchTest::CrashMidway)) => {
                *lock(&self.inner.full_switch_test) = None;
                return Err(crate::Error::Other(CRASHED.into()));
            }
            Some((SwitchStep::Records, SwitchTest::PanicMidway(n))) if n > 0 => {
                *lock(&self.inner.full_switch_test) =
                    (n > 1).then_some((SwitchStep::Records, SwitchTest::PanicMidway(n - 1)));
                #[allow(clippy::panic)]
                {
                    panic!("a test's panic half way through the records");
                }
            }
            _ => {}
        }
        let mut meta = records::meta(sdb, car)?;
        let inputs = inputs_meta(&real_meta);
        meta.api_days = inputs.api_days;
        meta.api_last_ms = inputs.api_last_ms;
        meta.api_received_ms = inputs.api_received_ms;
        meta.teslafi_days = inputs.teslafi_days;
        meta.teslafi_last_ms = inputs.teslafi_last_ms;
        meta.teslafi_received_ms = inputs.teslafi_received_ms;
        meta.tmlocal_days = inputs.tmlocal_days;
        meta.tmlocal_last_ms = inputs.tmlocal_last_ms;
        meta.tmlocal_received_ms = inputs.tmlocal_received_ms;
        // (neither where it came while the server's clock was ahead: never carried into the new history)
        let now = now_ms();
        meta.last_arrived_ms = meta.arrived_ms(now).max(real_meta.arrived_ms(now));
        // (the decoding the shadow was made with, which named it at its first log: an older server's when an update
        // came mid-switch, so the car stays out of date until made again)
        if meta.version.is_none() {
            meta.version = Some(derived_version());
        }
        records::put_meta(db, car, &meta)?;
        // the inputs' data moved the car's first and newest data as it came (the shadow's are its logs' alone): from
        // the inputs' own stored spans, never the bounds the history in use had (a log stamped far off and taken out
        // since would stay in them)
        if let Some((a, b)) = self.api_span(car)? {
            meta.first_ms = Some(meta.first_ms.map_or(a, |f| f.min(a)));
            meta.newest_ms = Some(meta.newest_ms.map_or(b, |n| n.max(b)));
            records::put_meta(db, car, &meta)?;
        }
        records::put_api_dirty(db, car, &crate::pipeline::join_spans(dirty))?;
        records::put_rebuild_mark(db, car, None)?;
        // (what was deleted above too, on the disk before the note that this is under way goes, and before the shadow
        // does: an old day's record never comes back once nothing would take it away again)
        db.kv().sync_folders()?;
        db.kv().delete(NS, &half_key(car))?;
        db.kv().delete(NS, &carry_key)?;
        Ok(())
    }

    /// Compares every car's history's version with this server's (at the start): one made with another, or before
    /// versions were kept, is held (see [`Engine::version_stale`]); so is one a run left half switched, an older
    /// server's too (the car under way of a run that goes on is that run's).
    pub(crate) fn check_versions(&self) {
        let now = derived_version();
        let Ok(cars) = crate::query::all_cars(self) else { return };
        let last = self.full_get().ok().flatten();
        for &car in &cars {
            let of_last = last.as_ref().filter(|r| r.car() == Some(car));
            let half = match of_last {
                Some(r) if r.running() => false,
                Some(r) if r.switch_unfinished => true,
                _ => self.full_half_switched(car).unwrap_or(false),
            };
            if half && let Err(e) = self.full_note_half(car) {
                tracing::warn!("car {car} is half switched, and the note of it was not written: {e}");
            }
        }
        let mut stale = lock(&self.inner.version_stale);
        for car in cars {
            match records::meta(&self.inner.db, car) {
                Ok(m) if m.version.as_ref().is_some_and(|v| *v != now) => {
                    stale.insert(car);
                }
                // made before versions were kept: with decoded logs, by an older decoding (the same as this one or
                // not, it can't be told), so it is made again
                Ok(m) if m.version.is_none() && m.decoded > 0 => {
                    stale.insert(car);
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("car {car}: its history's version could not be read: {e}"),
            }
        }
    }

    /// Whether a new server version's full rebuild runs by itself (the server setting `full_rebuild.auto`; the web
    /// side starts it).
    pub fn full_rebuild_auto(&self) -> bool {
        self.inner.full_auto.load(Ordering::SeqCst)
    }

    pub fn set_full_rebuild_auto(&self, on: bool) {
        let was = self.inner.full_auto.swap(on, Ordering::SeqCst);
        // (none is planned by itself any more: the whole rebuilds left to it ([`Engine::full_plan_due`]) are asked for)
        if was && !on {
            for car in self.version_stale() {
                if records::rebuild_asked(&self.inner.db, car).is_ok_and(|a| !a.is_empty()) {
                    self.send(Work::Reconcile { car: Some(car) });
                }
            }
        }
    }

    /// How long a new version's full rebuild waits before it starts by itself ([`AUTO_GRACE_MS`] unless set).
    pub fn full_rebuild_grace_ms(&self) -> u64 {
        self.inner.full_grace_ms.load(Ordering::SeqCst)
    }

    pub fn set_full_rebuild_grace_ms(&self, ms: u64) {
        self.inner.full_grace_ms.store(ms, Ordering::SeqCst);
    }

    /// The cars whose history was made with another decoding than this server's, or left half switched by a run
    /// ([`Engine::full_half_switched`]): a full rebuild makes them again (until then their logs are not decoded again
    /// in place for that alone).
    pub fn version_stale(&self) -> Vec<CarId> {
        let mut v: Vec<CarId> = lock(&self.inner.version_stale).iter().copied().collect();
        v.sort_unstable();
        v
    }

    pub(crate) fn version_held(&self, car: CarId) -> bool {
        lock(&self.inner.version_stale).contains(&car)
    }

    /// Marks a car's history as made with another decoding (tests: as a newer server would find it).
    #[doc(hidden)]
    pub fn set_car_version(&self, car: CarId, version: &str) -> Result<()> {
        {
            let l = self.car_lock(car);
            let _held = lock(&l);
            let _by = self.held_by(car, "a test marking its history's decoding");
            let mut m = records::meta(&self.inner.db, car)?;
            m.version = Some(version.to_string());
            records::put_meta(&self.inner.db, car, &m)?;
        }
        if version == derived_version() {
            lock(&self.inner.version_stale).remove(&car);
        } else {
            lock(&self.inner.version_stale).insert(car);
        }
        Ok(())
    }
}

/// Gives the shadow's live rows of a kind the ids of the rows `real` has where they are the same row made again
/// ([`crate::pipeline::carry_ids`]: its own id if `real` has it, else the first one it overlaps that no other took).
/// A row's id comes from its start when it is first made and stays when a late log moves the start, so a history
/// built from scratch can name a row otherwise than the one in use. `noted`: the rows a rebuild in place of `real`
/// cleared and has not given their ids back ([`crate::Engine::give_ids_back`]): they count as they were, made again
/// since or not.
fn keep_ids<T: db::Item>(
    real: &Db,
    shadow: &Db,
    car: CarId,
    (cleared, noted): (&records::ClearedRows, &[records::RowSpan]),
    set_id: impl Fn(&mut T, u64),
) -> Result<()> {
    let mut old: Vec<(u64, u64, u64)> = crate::pipeline::all_rows::<T>(real, car, 0, u64::MAX, Some(Source::Live))?
        .iter()
        .map(|r| (r.id(), r.start_ms(), r.end_ms()))
        .collect();
    let again: std::collections::HashSet<u64> = cleared.made_again(noted, &old).into_iter().map(|(id, _)| id).collect();
    old.retain(|r| !again.contains(&r.0));
    let there: std::collections::HashSet<u64> = old.iter().map(|r| r.0).collect();
    old.extend(noted.iter().filter(|r| !there.contains(&r.0)));
    let mut rows = crate::pipeline::all_rows::<T>(shadow, car, 0, u64::MAX, Some(Source::Live))?;
    let ids: Vec<u64> = rows.iter().map(db::Item::id).collect();
    let spans: Vec<(u64, u64)> = rows.iter().map(|r| (r.start_ms(), r.end_ms())).collect();
    let kept = crate::pipeline::carry_ids(&old, &ids, &spans);
    if kept == ids {
        return Ok(());
    }
    for (r, id) in rows.iter_mut().zip(kept) {
        if r.id() != id {
            set_id(r, id);
        }
    }
    shadow.replace_window::<T>(car, 0, u64::MAX, &rows)?;
    Ok(())
}

/// Puts in the shadow the rows `real` has from an import site (an import that ran during the rebuild).
fn carry<T: db::Item>(real: &Db, shadow: &Db, car: CarId, src: Source) -> Result<()> {
    let rows = crate::pipeline::all_rows::<T>(real, car, 0, u64::MAX, Some(src))?;
    let had = crate::pipeline::all_rows::<T>(shadow, car, 0, u64::MAX, Some(src))?;
    if rows.len() == had.len() && rows.iter().zip(&had).all(|(a, b)| a.id() == b.id()) {
        shadow.upsert(car, &rows)?;
        return Ok(());
    }
    let gone: Vec<u64> = had.iter().map(db::Item::id).filter(|id| !rows.iter().any(|r| r.id() == *id)).collect();
    shadow.delete::<T>(car, &gone)?;
    shadow.upsert(car, &rows)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logs_part_of_a_cars_record_is_told_from_the_rest() {
        let c: CarId = 7;
        for k in [
            "car/7",
            "car/7/day/20000",
            "car/7/dirty",
            "car/7/rebuild",
            "car/7/cleared_rows",
            "car/7/fw/day/3",
            "car/7/fw/sum/3",
            "car/7/fw/history",
            "car/7/api_dirty",
            "car/7/dirty_going",
            "car/7/api_dirty_going",
            "car/7/redo/positions",
            "car/7/health/tests",
        ] {
            assert!(derived_engine_key(c, k), "{k}");
        }
        for k in [
            "car/7/costs/2026-01",
            "car/7/health/service",
            "car/7/fw/names",
            "car/7/api/20000",
            "car/7/api_meta",
            "car/7/now_at",
            "car/7/teslafi_off_can",
            "car/7/input_versions",
            "car/7/update_offers",
            "car/7/update_offers_imported",
            "car/7/overlaps",
            "car/70/day/1",
            "car/70",
            "keys/waiting",
            "car/7/cost-before-typed/9",
            "car/7/charger-types",
            "car/7/not-logged-costs",
            "car/7/rebuild_asked",
            "car/7/rebuild_asked_copied",
            "car/7/repair/drives",
        ] {
            assert!(!derived_engine_key(c, k), "{k}");
        }
    }

    /// Only the inputs that got data during the run say where it begins: one that stopped long ago does not put it
    /// at the start of the history (the whole history built again, the car held for many minutes).
    #[test]
    fn the_api_data_that_came_during_a_run_begins_where_the_inputs_that_got_some_stood() {
        let day = records::DAY_MS;
        let t = 20_000 * day;
        let mut m = CarMeta { api_last_ms: Some(t + 5_000), teslafi_last_ms: Some(100 * day), ..CarMeta::default() };
        m.tmlocal_days.insert(20_000);
        let seed = api_lasts(&CarMeta { api_last_ms: Some(t), teslafi_last_ms: Some(100 * day), ..CarMeta::default() });
        assert_eq!(came_during(&m, &seed), Some(t), "the old TeslaFi data does not count");
        // a local TeslaMate that began during the run: from its first day
        m.tmlocal_last_ms = Some(t + 9_000);
        assert_eq!(came_during(&m, &seed), Some(t), "{seed:?}");
        let mut later = m.clone();
        later.api_last_ms = Some(t);
        assert_eq!(came_during(&later, &seed), Some(20_000 * day));
        assert_eq!(
            came_during(
                &CarMeta { api_last_ms: Some(t), teslafi_last_ms: Some(100 * day), ..CarMeta::default() },
                &seed
            ),
            None
        );
    }

    /// A run asked to stop ends its cars after the one under way cancelled at once, as a run of each alone waiting for
    /// its turn would end; the car under way ends with the run (its switch finished first), and the run reaching a
    /// car cancelled so does not make it the run's car to a viewer of it alone.
    #[test]
    fn a_cancel_ends_the_cars_waiting_their_turn_at_once() {
        let asks = vec![(2, Vec::new()), (1, Vec::new()), (3, Vec::new())];
        let mut r = FullRecord::begin(1, asks, false, Reason::Owner, None, None, "v".into(), 10);
        r.phase_at(Phase::Switching, 20);
        r.cancel_at(30);
        assert!(r.cancel && r.running());
        assert_eq!(r.parts[0].end, None, "the car under way ends with the run");
        for p in &r.parts[1..] {
            assert_eq!(p.end.map(|e| (e.status, e.at_ms)), Some((FullStatus::Cancelled, 30)), "{p:#?}");
        }
        assert!(!r.makes_at(1, 31) && !r.will_make_at(1, 31, || false));
        // the switch is done (later), then the run ends
        r.next_car_at(90);
        let seen = crate::full_view::seen_by(&r, &|c| c == 1).expect("their run");
        assert_eq!((seen.status, seen.finished_ms, seen.car_started_ms), (FullStatus::Cancelled, Some(30), 10));
        r.end_at(FullStatus::Cancelled, 100);
        assert_eq!(r.parts[1].end.map(|e| e.at_ms), Some(30), "{r:#?}");
        let seen = crate::full_view::seen_by(&r, &|c| c == 1).expect("their run");
        assert_eq!((seen.status, seen.finished_ms, seen.car_started_ms), (FullStatus::Cancelled, Some(30), 10));
    }

    /// An ask kept while a run is being cancelled is credited to whoever asked: the run being cancelled stays its
    /// starter's (none for a new version's), and the run of the asks kept is the asker's.
    #[test]
    fn asks_kept_while_a_run_is_cancelled_are_the_askers_not_the_runs() {
        let ask = |c: CarId, who: &str| vec![(c, vec![Cause::owner(Some(who))])];
        let mut r = FullRecord::begin(1, vec![(1, Vec::new())], false, Reason::Version, None, None, "v".into(), 10);
        r.cancel = true;
        r.queue(ask(2, "b"), false, Reason::Owner, Some("b".into()), None, 20);
        assert_eq!(r.by, None, "the version's run was started by no one");
        assert_eq!(r.from_queue(2, "v".into(), 30).and_then(|n| n.by).as_deref(), Some("b"));

        let mut r = FullRecord::begin(1, ask(1, "a"), false, Reason::Owner, Some("a".into()), None, "v".into(), 10);
        r.cancel = true;
        r.queue(ask(2, "b"), false, Reason::Owner, Some("b".into()), None, 20);
        r.queue(ask(3, "c"), false, Reason::Owner, Some("c".into()), None, 25);
        assert_eq!(r.by.as_deref(), Some("a"));
        assert_eq!(r.from_queue(2, "v".into(), 30).and_then(|n| n.by).as_deref(), Some("b"), "the first asker's");
    }

    /// The run of asks kept while a run is being cancelled is of every car when one of them was, and each car waits as
    /// it would have alone (a new version's grace, its own), until an admin asks for that car: that car goes first,
    /// the others keep their grace; an admin's ask kept before a new version's leaves the version's cars their grace.
    #[test]
    fn asks_kept_while_a_run_is_cancelled_keep_their_scope_and_hold() {
        let grace = Hold { kind: HoldKind::Grace, until_ms: Some(1_000) };
        let mut r = FullRecord::begin(1, vec![(1, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
        r.cancel = true;
        r.queue(vec![(2, Vec::new()), (3, Vec::new())], true, Reason::Version, None, Some(grace), 20);
        let next = r.from_queue(2, "v".into(), 30).expect("a next run");
        assert!(next.all, "of every car");
        assert_eq!(next.hold_now(30), Some(grace), "it waits its grace: {next:#?}");
        r.queue(vec![(3, Vec::new())], false, Reason::Owner, Some("b".into()), None, 25);
        let next = r.from_queue(2, "v".into(), 30).expect("a next run");
        assert!(next.all && !next.held(30), "an admin's ask has their car start: {next:#?}");
        assert_eq!((next.cars.clone(), next.parts[1].hold), (vec![3, 2], Some(grace)), "car 2 keeps its grace");

        let mut r = FullRecord::begin(1, vec![(1, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
        r.cancel = true;
        r.queue(vec![(3, Vec::new())], false, Reason::Owner, Some("b".into()), None, 20);
        r.queue(vec![(2, Vec::new())], false, Reason::Version, None, Some(grace), 25);
        let next = r.from_queue(2, "v".into(), 30).expect("a next run");
        assert_eq!((next.cars.clone(), next.parts[1].hold), (vec![3, 2], Some(grace)), "{next:#?}");
    }

    /// A new version's plan of more cars: each waits its own grace, so an admin's ask for one ends that car's alone
    /// (it goes first), never the others'; a grace kept on the whole run by the server before is each car's.
    #[test]
    fn an_admins_ask_ends_the_grace_of_their_car_alone() {
        let grace = Hold { kind: HoldKind::Grace, until_ms: Some(1_000) };
        let asks = vec![(1, Vec::new()), (2, Vec::new())];
        let mut r = FullRecord::begin(1, asks, false, Reason::Version, None, Some(grace), "v".into(), 10);
        assert_eq!((r.hold, r.hold_now(20)), (None, Some(grace)), "{r:#?}");
        r.take_in(vec![(2, vec![Cause::owner(Some("b"))])], false, Reason::Owner, Some("b".into()), None, 20);
        assert!(!r.held(20), "their car goes at once: {r:#?}");
        assert_eq!((r.car(), r.parts[1].car, r.parts[1].hold), (Some(2), 1, Some(grace)), "car 1 keeps its grace");

        let mut old = FullRecord::begin(
            1,
            vec![(1, Vec::new()), (2, Vec::new())],
            false,
            Reason::Version,
            None,
            None,
            "v".into(),
            10,
        );
        old.hold = Some(grace);
        old.parts.clear();
        old.mend_parts();
        assert!(old.hold.is_none() && old.parts.iter().all(|p| p.hold == Some(grace)), "{old:#?}");
    }

    /// A run of one car kept by the server before cars had parts, ended done before the audit log had its end: its
    /// car's entry is still owed (with the run's counts, the car's own); one of more cars has its run's entry alone,
    /// as before.
    #[test]
    fn an_old_run_of_one_car_ended_unaudited_still_owes_its_cars_entry() {
        let old = |cars: Vec<CarId>| {
            let mut r = FullRecord::begin(
                1,
                cars.into_iter().map(|c| (c, Vec::new())).collect(),
                false,
                Reason::Owner,
                None,
                None,
                "v".into(),
                10,
            );
            (r.logs_done, r.logs_total, r.logs_failed) = (40, 40, 1);
            r.index = r.cars.len();
            // (as the old server's last move to the next car left them)
            (r.car_base_logs, r.car_base_failed) = (40, 1);
            (r.status, r.finished_ms, r.audited_end) = (FullStatus::Done, Some(500), false);
            r.parts.clear();
            r.mend_parts();
            r
        };
        let r = old(vec![5]);
        assert!(!r.parts[0].audited_end, "the car's end is owed");
        assert_eq!(r.parts[0].end.map(|e| (e.status, e.logs_done, e.logs_failed)), Some((FullStatus::Done, 40, 1)));
        // (a car made again in the same run is still a run of one car: one entry, on the car, with the run's counts)
        let r = old(vec![5, 5]);
        let owed: Vec<usize> = (0..2).filter(|i| !r.parts[*i].audited_end).collect();
        assert_eq!(owed, vec![1], "{r:#?}");
        assert_eq!(r.parts[1].end.map(|e| (e.status, e.logs_done, e.logs_failed)), Some((FullStatus::Done, 40, 1)));
        let r = old(vec![5, 6]);
        assert!(r.parts.iter().all(|p| p.audited_end) && !r.audited(), "the run's own entry is owed alone");
    }

    /// A run of more cars kept by the server before cars had parts, still under way: no car of it owes an entry of its
    /// own (each would be timed from the whole run's start, other cars' turns in it), the cars still to do included;
    /// the run's own entry, on no car, tells their ends once it ends, as before.
    #[test]
    fn an_old_run_of_more_cars_under_way_owes_its_run_entry_alone() {
        let mut r = FullRecord::begin(
            1,
            vec![(5, Vec::new()), (6, Vec::new()), (7, Vec::new())],
            false,
            Reason::Owner,
            None,
            None,
            "v".into(),
            10,
        );
        (r.index, r.phase) = (1, Phase::Decoding);
        r.parts.clear();
        r.mend_parts();
        assert!(r.parts.iter().all(|p| p.audited_end), "{r:#?}");
        r.next_car_at(100);
        r.end_at(FullStatus::Done, 200);
        assert!(r.parts.iter().all(|p| p.audited_end) && !r.audited(), "the run's own entry is owed alone: {r:#?}");
    }

    /// A run kept by the server before cars had parts, under way at its second car: that car's end counts its own
    /// days, not the first car's too.
    #[test]
    fn an_old_run_under_way_counts_the_days_of_its_car_under_way_alone() {
        let mut r = FullRecord::begin(
            1,
            vec![(5, Vec::new()), (6, Vec::new())],
            false,
            Reason::Owner,
            None,
            None,
            "v".into(),
            10,
        );
        // car 5 done with its 30 days, car 6 in its days step (4 of its 20 so far), as the old server kept it
        (r.index, r.phase, r.days_done, r.days_total, r.base_days) = (1, Phase::Days, 34, 50, 30);
        r.parts.clear();
        r.mend_parts();
        r.days_done = 50;
        r.next_car_at(100);
        assert_eq!(r.parts[1].end.map(|e| (e.days_done, e.days_total)), Some((20, 20)));
    }

    /// A car's days counted while its logs are decoded, the decoding carried on after a restart (its step's start
    /// past the car's own): its part ends with the car's own days, from where the car began, and the days step after
    /// it measures its speed by the days it works out itself.
    #[test]
    fn days_counted_while_decoding_are_the_cars_own_from_its_start() {
        let mut r = FullRecord::begin(
            1,
            vec![(5, Vec::new()), (6, Vec::new())],
            false,
            Reason::Owner,
            None,
            None,
            "v".into(),
            10,
        );
        r.phase_at(Phase::Decoding, 20);
        (r.days_done, r.days_total) = (30, 30);
        r.next_car_at(100);
        assert_eq!(r.car_base_days, 30);
        r.phase_at(Phase::Decoding, 110);
        // car 6: 8 of its 20 days counted while decoding, then a restart carries the decoding on
        (r.days_done, r.days_total) = (38, 50);
        r.phase_at(Phase::Decoding, 120);
        assert_eq!(r.base_days, 38, "the step's start");
        r.days_done = 44;
        let mut cancelled = r.clone();
        cancelled.end_at(FullStatus::Cancelled, 130);
        assert_eq!(cancelled.parts[1].end.map(|e| (e.days_done, e.days_total)), Some((14, 20)), "the car's own");
        // its days step: what it works out itself is its speed's
        r.phase_at(Phase::Days, 140);
        assert_eq!(r.base_days, 44);
        r.days_done = 50;
        r.next_car_at(200);
        assert_eq!(r.parts[1].end.map(|e| (e.days_done, e.days_total)), Some((20, 20)));
    }

    /// A new version's ask that joins a run under way holds the turn of each car it adds for its grace, as a run of
    /// them planned alone would wait: the run waits for it when that turn comes first; an admin's ask for the car
    /// starts it, as "now" does.
    #[test]
    fn a_new_versions_ask_joining_a_run_holds_its_cars_turn_for_its_grace() {
        let grace = Hold { kind: HoldKind::Grace, until_ms: Some(10_000) };
        let mut r = FullRecord::begin(1, vec![(2, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
        r.phase_at(Phase::Decoding, 20);
        r.take_in(vec![(1, Vec::new())], false, Reason::Version, None, Some(grace), 30);
        assert!(!r.held(40), "the car under way goes on");
        r.next_car_at(50);
        assert_eq!(r.hold_now(50), Some(grace), "its turn waits its grace");
        assert!(!r.held(10_000), "until it ends");
        let mut asked = r.clone();
        asked.take_in(vec![(1, Vec::new())], false, Reason::Owner, Some("b".into()), None, 60);
        assert!(!asked.held(60), "an admin's ask for the car starts it");
    }

    /// An admin's ask for another car while the next car's turn waits its own grace: the asked car goes at once (a
    /// car never waits behind another car's grace), and the waiting car keeps its grace; one asked before that turn
    /// came goes first when it comes.
    #[test]
    fn an_admins_ask_for_another_car_goes_before_a_car_waiting_its_grace() {
        let grace = Hold { kind: HoldKind::Grace, until_ms: Some(10_000) };
        let owner = || vec![Cause::owner(Some("b"))];
        let mut r = FullRecord::begin(1, vec![(2, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
        r.phase_at(Phase::Decoding, 20);
        r.take_in(vec![(1, Vec::new())], false, Reason::Version, None, Some(grace), 30);
        r.next_car_at(50);
        assert!(r.held(50), "{r:#?}");
        r.take_in(vec![(3, owner())], false, Reason::Owner, Some("b".into()), None, 60);
        assert!(!r.held(60), "the car asked for waits another car's grace: {r:#?}");
        assert_eq!(r.car(), Some(3));
        assert_eq!(r.parts[r.index + 1].hold, Some(grace), "the waiting car keeps its own grace");

        let mut r = FullRecord::begin(1, vec![(2, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
        r.phase_at(Phase::Decoding, 20);
        r.take_in(vec![(1, Vec::new())], false, Reason::Version, None, Some(grace), 30);
        r.take_in(vec![(3, owner())], false, Reason::Owner, Some("b".into()), None, 40);
        r.next_car_at(50);
        assert_eq!((r.car(), r.held(50)), (Some(3), false), "{r:#?}");
        r.next_car_at(60);
        assert_eq!((r.car(), r.hold_now(60)), (Some(1), Some(grace)), "then the car waiting its grace: {r:#?}");
    }

    /// A new version's plan paused or put off until tonight reads so at once (the pause comes before each car's
    /// grace), and an admin's ask for one car ends that car's wait alone: the car whose turn it is keeps it, so the
    /// car asked for waits for its turn behind it (queued), then goes; Start now ends every car's.
    #[test]
    fn a_planned_run_paused_or_put_off_reads_so_at_once_and_an_ask_ends_its_cars_alone() {
        let grace = Hold { kind: HoldKind::Grace, until_ms: Some(600_000) };
        let tonight = Hold { kind: HoldKind::Tonight, until_ms: Some(900_000) };
        let paused = Hold { kind: HoldKind::Paused, until_ms: None };
        for (when, hold) in [(When::Pause, paused), (When::Tonight(900_000), tonight)] {
            let asks = vec![(1, Vec::new()), (2, Vec::new())];
            let mut r = FullRecord::begin(1, asks, false, Reason::Version, None, Some(grace), "v".into(), 10);
            r.when_at(when);
            assert_eq!(r.hold_now(20), Some(hold), "not its grace: {r:#?}");
            r.take_in(vec![(2, vec![Cause::owner(Some("b"))])], false, Reason::Owner, Some("b".into()), None, 30);
            assert_eq!(r.parts[1].waits_at(30), None, "the car asked for waits nothing of its own: {r:#?}");
            assert!(!r.turn_at(30), "the car whose turn it is keeps it: {r:#?}");
            assert_eq!((r.hold_now(30), r.car()), (Some(hold), Some(1)), "{r:#?}");
            // to an admin of car 2 alone: their car waits for its turn, and nothing else
            let theirs = crate::full_view::seen_by(&r, &|c| c == 2).expect("their run");
            assert_eq!((theirs.hold_now(30), theirs.phase, theirs.cars.clone()), (None, Phase::Queued, vec![2]));
            r.when_at(When::Now);
            assert!(r.parts.iter().all(|p| p.waits_at(30).is_none()), "Start now ends every car's: {r:#?}");
        }
    }

    /// A pause or a "tonight" is of the cars still to do when it was chosen, and the car under way keeps its turn
    /// while it waits: a car taken in after it (any ask) waits none of it of its own but waits for its turn behind it
    /// (queued, what an admin of that car alone reads, never paused), and the car under way keeps its progress (no
    /// turn handed over, nothing made again: what that car's admins read never moves for another car's ask). Once
    /// the pause ends the car under way goes on, then the car taken in.
    #[test]
    fn a_car_taken_in_after_a_pause_waits_its_turn_behind_the_car_paused() {
        let grace = Hold { kind: HoldKind::Grace, until_ms: Some(600_000) };
        for when in [When::Pause, When::Tonight(900_000)] {
            let mut r = FullRecord::begin(1, vec![(2, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
            r.phase_at(Phase::Decoding, 20);
            (r.logs_done, r.logs_total) = (5, 9);
            r.when_at(when);
            assert!(r.held(30), "{r:#?}");
            let before = crate::full_view::seen_by(&r, &|c| c == 2).expect("car 2's run");
            r.take_in(vec![(1, vec![Cause::owner(Some("b"))])], false, Reason::Owner, Some("b".into()), None, 40);
            assert!(r.held(40), "the run waits with the car paused: {r:#?}");
            assert_eq!((r.car(), r.phase, r.logs_done, r.logs_total), (Some(2), Phase::Decoding, 5, 9), "{r:#?}");
            assert_eq!(r.parts[1].wait, None, "car 1 waits nothing of its own: {r:#?}");
            let after = crate::full_view::seen_by(&r, &|c| c == 2).expect("car 2's run");
            assert_eq!(after, before, "car 2's admins read nothing of car 1's ask");
            let theirs = crate::full_view::seen_by(&r, &|c| c == 1).expect("their run");
            assert_eq!((theirs.hold_now(40), theirs.phase), (None, Phase::Queued), "{theirs:#?}");
            // the pause ends: car 2 goes on where it was, then car 1
            r.when_at(When::Now);
            assert_eq!((r.held(50), r.car(), r.phase, r.logs_done), (false, Some(2), Phase::Decoding, 5), "{r:#?}");
            r.next_car_at(60);
            assert_eq!((r.held(60), r.car()), (false, Some(1)), "{r:#?}");

            // a new version's car taken in after the pause waits its grace, and its turn behind the car paused
            let mut r = FullRecord::begin(1, vec![(2, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
            r.when_at(when);
            r.take_in(vec![(1, Vec::new())], false, Reason::Version, None, Some(grace), 20);
            assert_eq!(r.parts[1].waits_at(20), Some(grace), "{r:#?}");
            assert!(r.held(600_000) && !r.turn_at(600_000) && r.car() == Some(2), "car 2 keeps its turn: {r:#?}");
            let theirs = crate::full_view::seen_by(&r, &|c| c == 1).expect("their run");
            assert_eq!(theirs.hold_now(20), Some(grace), "their own grace: {theirs:#?}");
            assert_eq!(theirs.hold_now(600_000), None, "then queued: {theirs:#?}");

            // a car paused with it reads paused, as a run of it alone paused
            let mut r = FullRecord::begin(
                1,
                vec![(2, Vec::new()), (1, Vec::new())],
                false,
                Reason::Owner,
                None,
                None,
                "v".into(),
                10,
            );
            r.phase_at(Phase::Decoding, 20);
            r.when_at(when);
            let theirs = crate::full_view::seen_by(&r, &|c| c == 1).expect("their run");
            assert_eq!(theirs.hold_now(30), r.parts[1].wait, "{theirs:#?}");
        }
    }

    /// An admin's ask for another car leaves the switch of the car under way waiting to be tried again as it was
    /// (its admins would see the wait end early); an ask for that car, or for every car, tries it now.
    #[test]
    fn another_cars_ask_leaves_the_switch_retry_of_the_car_under_way() {
        let owner = || vec![Cause::owner(Some("a"))];
        let mut r = FullRecord::begin(1, vec![(2, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
        r.phase_at(Phase::Switching, 20);
        (r.switch_attempts, r.retry_at_ms) = (2, Some(5_000));
        r.take_in(vec![(1, owner())], false, Reason::Owner, Some("a".into()), None, 30);
        assert_eq!((r.retry_at_ms, r.switch_attempts), (Some(5_000), 2), "{r:#?}");
        let mut all = r.clone();
        all.take_in(vec![(1, owner()), (2, owner())], true, Reason::Owner, Some("c".into()), None, 40);
        assert_eq!(all.retry_at_ms, None, "{all:#?}");
        r.take_in(vec![(2, owner())], false, Reason::Owner, Some("b".into()), None, 40);
        assert_eq!(r.retry_at_ms, None, "{r:#?}");
    }

    /// A car switched as an update came is made again after the others, waiting the new version's grace: an admin's
    /// ask for the car ends that grace too, not only the part under way's.
    #[test]
    fn an_admins_ask_ends_the_grace_of_their_car_made_again() {
        let grace = Hold { kind: HoldKind::Grace, until_ms: Some(600_000) };
        let mut r = FullRecord::begin(1, vec![(3, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
        r.phase_at(Phase::Switching, 20);
        let p = r.parts[0].clone();
        r.cars.push(3);
        r.parts.push(CarPart { hold: Some(grace), ..p });
        r.take_in(vec![(3, vec![Cause::owner(Some("a"))])], false, Reason::Owner, Some("a".into()), None, 30);
        assert!(r.parts.iter().all(|p| p.hold.is_none() && p.wait.is_none()), "{r:#?}");
        r.next_car_at(40);
        assert_eq!((r.car(), r.held(40)), (Some(3), false), "{r:#?}");
    }

    /// Whether the run still makes a car is the car's own part alone: one paused itself is not (what it owes is done
    /// in place meanwhile); one behind a car paused, put off or under way is, the same in each (its own wait ended by
    /// its admin's ask, or none of its own), so what is done of it never tells its admins which the other car is.
    #[test]
    fn whether_a_car_is_made_is_its_own_part_alone() {
        let asks = vec![(1, Vec::new()), (2, Vec::new())];
        let base = FullRecord::begin(1, asks, false, Reason::Owner, None, None, "v".into(), 10);
        assert!(base.makes_at(1, 20) && base.makes_at(2, 20) && !base.makes_at(3, 20));
        let mut seen = Vec::new();
        for when in [None, Some(When::Tonight(1_000_000)), Some(When::Pause)] {
            let mut r = base.clone();
            if let Some(w) = when {
                r.when_at(w);
            }
            r.take_in(vec![(2, vec![Cause::owner(Some("b"))])], false, Reason::Owner, Some("b".into()), None, 30);
            r.take_in(vec![(3, vec![Cause::owner(Some("c"))])], false, Reason::Owner, Some("c".into()), None, 30);
            assert_eq!((r.parts[1].wait, r.parts[2].wait), (None, None), "{r:#?}");
            assert_eq!(r.makes_at(1, 40), when != Some(When::Pause), "{when:?}: {r:#?}");
            seen.push((r.makes_at(2, 40), r.makes_at(3, 40)));
        }
        assert_eq!(seen, vec![(true, true); 3], "car 1's wait told on cars 2 and 3");
        // car 2 paused itself is not made; Start now makes every car again
        let mut r = base.clone();
        r.when_at(When::Pause);
        assert!(!r.makes_at(2, 40));
        r.when_at(When::Now);
        assert!(r.makes_at(1, 50) && r.makes_at(2, 50) && !r.makes_at(4, 50), "{r:#?}");
    }

    /// A car asked for while another car's run is being cancelled is kept for the next run, and read queued as one
    /// taken in behind another car is: what it owes waits for that run the same (made by it), whether the run before
    /// it is stopping, under way, or ended with the next held back for another kept car's re-dating.
    #[test]
    fn a_car_kept_for_the_next_run_is_made_by_it_as_a_car_taken_in() {
        let base = FullRecord::begin(1, vec![(2, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
        let ask = || vec![(1, vec![Cause::owner(Some("a"))])];
        let mut taken = base.clone();
        taken.take_in(ask(), false, Reason::Owner, Some("a".into()), None, 20);
        assert!(taken.will_make_at(1, 30, || false), "{taken:#?}");
        let mut kept = base.clone();
        kept.cancel = true;
        kept.queue(ask(), false, Reason::Owner, Some("a".into()), None, 20);
        assert!(kept.will_make_at(1, 30, || false), "kept while car 2's run stops: {kept:#?}");
        assert!(!kept.will_make_at(2, 30, || false), "car 2's own run stopping: {kept:#?}");
        // its switch that touched car 2 is finished first
        let mut switching = kept.clone();
        switching.phase_at(Phase::Switching, 25);
        assert!(switching.will_make_at(2, 30, || true) && !switching.will_make_at(2, 30, || false));
        // ended, the next run held back (another kept car's re-dating): still the next run's
        kept.end_at(FullStatus::Cancelled, 40);
        assert!(kept.will_make_at(1, 50, || false) && !kept.will_make_at(2, 50, || false), "{kept:#?}");
        // to an admin of car 1 alone, each reads as their car's run, queued
        for r in [&taken, &kept] {
            let theirs = crate::full_view::seen_by(r, &|c| c == 1).expect("their run");
            assert_eq!((theirs.running(), theirs.phase), (true, Phase::Queued), "{theirs:#?}");
        }
    }

    /// Another car's ask taken into the run under way starts no worker while the run backs off from a record it
    /// could not write (the retry's wait or the failure of the car under way not kept): the tick after it goes on.
    #[test]
    fn another_cars_ask_starts_no_worker_while_a_failed_write_backs_off() {
        let mut r = FullRecord::begin(1, vec![(2, Vec::new())], false, Reason::Owner, None, None, "v".into(), 10);
        r.phase_at(Phase::Switching, 20);
        r.take_in(vec![(1, vec![Cause::owner(Some("a"))])], false, Reason::Owner, Some("a".into()), None, 30);
        assert!(ask_goes(&r, 30, 0), "{r:#?}");
        assert!(!ask_goes(&r, 30, 5_000), "the backoff of a failed write: {r:#?}");
        assert!(ask_goes(&r, 5_000, 5_000), "after it");
        r.retry_at_ms = Some(6_000);
        assert!(!ask_goes(&r, 5_000, 0), "the switch's retry wait kept: {r:#?}");
    }

    /// A run paused or put off by the server before each car had its own wait: each car still to do waits it.
    #[test]
    fn a_wait_kept_on_the_whole_run_is_each_cars_still_to_do() {
        let paused = Hold { kind: HoldKind::Paused, until_ms: None };
        let mut old = FullRecord::begin(
            1,
            vec![(1, Vec::new()), (2, Vec::new())],
            false,
            Reason::Owner,
            None,
            None,
            "v".into(),
            10,
        );
        old.next_car_at(20);
        old.hold = Some(paused);
        old.parts.clear();
        old.mend_parts();
        assert_eq!((old.hold, old.parts[0].wait, old.parts[1].wait), (None, None, Some(paused)), "{old:#?}");
        assert_eq!(old.hold_now(30), Some(paused));
    }

    /// The status while a car is decoded: the record's own counts until the car's logs are counted (where the run was
    /// before a restart, never all done while logs are left), then the job's on top of the cars before it, right too
    /// where the record's note of them could not be written.
    #[test]
    fn the_status_is_the_records_until_the_cars_logs_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let store = ingest::Store::new(data.join("can"), v.clone());
        let db = db::Db::open(&data, v, db::Options::default()).unwrap();
        let e = Engine::new(db, store, crate::Options::default());

        // the second car of a run, after a first one of 20 logs and 4 days: killed with 7 of its 12 logs decoded
        let asks = vec![(1, Vec::new()), (2, Vec::new())];
        let mut r = FullRecord::begin(1, asks, false, Reason::Owner, None, None, "v".into(), 10);
        (r.logs_done, r.logs_total, r.bytes_done, r.bytes_total) = (20, 20, 200, 200);
        (r.days_done, r.days_total) = (4, 4);
        r.next_car_at(20);
        (r.logs_done, r.logs_total, r.bytes_done, r.bytes_total, r.days_total) = (27, 32, 270, 320, 8);
        r.phase_at(Phase::Decoding, 30);
        e.full_put(&r).unwrap();
        let counts = || {
            let r = e.full_rebuild_status().unwrap().unwrap();
            (r.logs_done, r.logs_total, r.bytes_done, r.bytes_total, r.days_done, r.days_total)
        };
        assert_eq!(counts(), (27, 32, 270, 320, 4, 8));

        let job = Arc::new(JobState::for_full(2, &e, None));
        lock(&e.inner.full).job = Some(job.clone());
        assert_eq!(counts(), (27, 32, 270, 320, 4, 8), "its logs not counted yet");
        job.add_total(6, 60);
        assert_eq!(counts(), (27, 32, 270, 320, 4, 8), "counted half way");
        job.counted(6, 60);
        assert_eq!(counts(), (26, 32, 260, 320, 4, 8), "the log under way at the kill is decoded again");
        // (as if the note of the logs decoded before had not been written)
        e.full_put(&r).unwrap();
        assert_eq!(counts(), (26, 32, 260, 320, 4, 8));
        let at = e.full_rebuild_status().unwrap().unwrap();
        assert_eq!((at.base_logs, at.base_bytes), (26, 260), "the speed is of the logs decoded from here on");
        job.step(&e, Some(2), 10);
        job.days_final.store(2, Ordering::SeqCst);
        assert_eq!(counts(), (27, 32, 270, 320, 6, 8));
        // what is noted of it, read with no job, is the same
        e.full_edit(|_| {}).unwrap();
        lock(&e.inner.full).job = None;
        assert_eq!(counts(), (27, 32, 270, 320, 6, 8));
    }

    #[test]
    fn the_version_names_the_decoding_and_is_steady() {
        let v = derived_version();
        assert!(v.starts_with(&format!("decode-{}.rules-{}.dbc-", records::DECODE_VERSION, timeline::RULES_VERSION)));
        assert_eq!(v, derived_version());
    }

    /// The signals no history is made of leave the digest as it was before they were in the sets, taken as it always
    /// was (every message as parsed): an update that adds one plans no full rebuild. Any other signal changes it.
    #[test]
    fn a_signal_no_history_is_made_of_leaves_the_version_as_it_was() {
        let profiles = [dbc::Profile::Tesla3Y, dbc::Profile::TeslaSxLegacy];
        let mut before: Vec<(&str, dbc::Dbc)> = profiles.iter().map(|p| (p.name(), p.dbc().clone())).collect();
        for (id, name) in dbc::NOT_IN_HISTORY {
            let mut had = false;
            for (_, d) in &mut before {
                let Some(m) = d.messages.get_mut(id) else { continue };
                let n = m.signals.len();
                m.signals.retain(|s| s.name != *name);
                if m.signals.len() < n {
                    assert!(m.mux.is_none(), "{name}: its message has a multiplexer");
                    had = true;
                }
            }
            assert!(had, "{name} is in no set");
        }
        let mut h = Sha256::new();
        for (name, d) in &before {
            h.update(name.as_bytes());
            let mut ids: Vec<&u32> = d.messages.keys().collect();
            ids.sort();
            for id in ids {
                h.update(format!("{:?}", d.messages[id]).as_bytes());
            }
        }
        let was: String = h.finalize()[..4].iter().map(|b| format!("{b:02x}")).collect();
        assert!(derived_version().ends_with(&format!(".dbc-{was}")), "{} is not of {was}", derived_version());
        // another signal of the same message is in the history: a change of it does change the version
        let mut other = profiles[0].dbc().clone();
        let m = other.messages.get_mut(&0x284).unwrap();
        m.signals.iter_mut().find(|s| s.name == "UIserviceMode284").unwrap().start = 4;
        assert_ne!(sets_digest(&[("x", &other)]), sets_digest(&[("x", profiles[0].dbc())]));
    }
}
