//! Sentry Mate's engine: the background pipeline that turns stored, checked CAN Bridge logs into each car's history,
//! and the read side the web API answers from.
//!
//! # The pipeline
//!
//! 1. **Told.** `ingest`'s [`ingest::Judge`] tells the engine of every log whose trust record it writes
//!    ([`Engine::listener`], given to [`ingest::Judge::on_judged`]), and the engine works on it in the background: a
//!    bounded number of worker threads ([`Options::workers`]), one log of a car at a time, so uploads never wait on it.
//! 2. **Its car.** The log's CAN key names the car ([`db::Db::car_for_key`]). A key no car claims goes to the car its
//!    token was made for, to the only car (unless its logs' frames name another VIN, or its token was made for
//!    another car's name: then it makes a car of its own), makes the first, or waits for an admin
//!    ([`Options::new_keys`], [`Engine::assign_key`]).
//! 3. **Decoded**, only if its check allows its data ([`ingest::judge::Record::usable`]): `logfmt` → `dbc` with the DBC
//!    set the car's VIN calls for (looked for in the log's own frames, then its sidecar, while the car has none) →
//!    one sample a second ([`timeline::read_log`]), written to the car's time series. A log whose check fails is never
//!    used: it is a hole (unknown, never asleep), and one that stops being usable (a key distrusted, judged again, even
//!    while the engine was down) has its data taken out. Where two keys of a car record at once, each second has one
//!    source: the car's preferred key, else the verified log, else the one with fewer drops. A log whose frames name
//!    another VIN than the car's (from frames) is left out.
//! 4. **The window it changes** ([`timeline::rebuild_window`]): back and forward to the nearest settled span or idle
//!    cut point, so a late or out-of-order log rebuilds only what it touches. The window's states, drives, charges and
//!    charge points are built ([`timeline::build`]) and replace the CAN rows of the window
//!    ([`db::Db::replace_window`]). Imported TeslaMate rows are never touched by it.
//! 5. **Places and costs**: a charge that ended is priced at its place's price then, and keeps that cost across
//!    rebuilds ([`costs`]). Places are matched live when read ([`placing`]), so a renamed or moved place shows at once.
//! 6. **Live**: the car's newest values (its Now), and an [`Event`] for every change, on a broadcast the web server
//!    turns into server-sent events ([`Engine::subscribe`]).
//!
//! **A second live input**, the Tesla API ([`tesla_in`]): its samples and its view of the car's state are kept apart
//! from SMO's and fused with them when a window is built, so a drive both saw is one row naming both inputs.
//!
//! **Restart-safe.** What was decoded is recorded per log ([`records`]), and a window written to is noted dirty until it
//! is rebuilt. On start ([`Engine::start`]) each car's logs are compared with what was recorded
//! ([`Engine::reconcile`]): logs told of while the engine was down (or cut off by a crash) are worked on, dirty windows
//! are rebuilt, and logs already recorded are not decoded again.
//!
//! **Rebuilds** ([`Engine::rebuild`]): a car, or every car, from its raw logs, cancellable, with progress ([`Job`]).
//!
//! # The read side
//!
//! [`query`]: plain Rust functions over the db (no HTTP), one module per resource of `docs/ui-api.md`, answering in
//! the contract's field names and units (metric, named in the field; ids as strings; times in ms UTC; local days in
//! the car's time zone), with its paging, filters and sorting.

mod ahead;
pub mod car_picture;
pub mod charger_types;
pub mod compact;
pub mod costs;
mod digest;
pub mod firmware;
pub mod foreign;
pub mod full;
pub mod full_view;
pub mod gps_fit;
pub mod gps_fit_runs;
mod guarding;
mod health;
pub mod history;
pub mod import_rezone;
pub mod importer;
pub mod invoice_prices;
pub mod invoices;
pub mod jobs;
mod lane;
pub mod live;
pub mod live_can;
mod live_gps;
pub mod live_shift;
pub mod live_tick;
mod pipeline;
mod rank;
pub use pipeline::NEW_CAR_NAME;
mod hot;
mod memo;
pub mod offers;
pub mod place_costs;
pub mod placing;
pub mod query;
pub mod records;
pub mod rehome;
pub mod removal;
pub mod repair;
pub mod rezone;
pub mod set_up;
mod speed;
mod stayed;
mod stream_out;
pub mod tesla_in;
pub mod tmlocal_catchup;
pub mod trim;
pub mod tz;
pub mod versions;
mod warm;

pub use tesla_in::{TeslaSink, TeslafiSink, TeslamateLocalSink};

pub use digest::DigestStats;
pub use guarding::LeftOut;
pub use jobs::{Job, JobStatus, Scope};
pub use records::DECODE_VERSION;
pub use set_up::InputsSetUp;
pub use speed::RebuildSpeed;

use db::Db;
use ingest::{Judge, Store};
use model::CarId;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::{broadcast, mpsc};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Db(#[from] db::Error),
    #[error("reading a stored log: {0}")]
    Store(String),
    #[error("{0} is damaged")]
    Damaged(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("the engine is not running (Engine::start was not called)")]
    NotStarted,
    #[error("{0}")]
    Other(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What a test has called with a car at a point of the engine's work.
pub type CarHook = Arc<dyn Fn(CarId) + Send + Sync>;

/// What to do with a CAN key no car claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NewKeys {
    /// Make a new car for it (named after its model and VIN prefix until someone names it), whatever cars there are.
    NewCar,
    /// Give it to the car when there is exactly one, make the first car when there is none, else wait for an admin
    /// (Settings → Cars: "New CAN Bridge seen: which car?"). A new Screenmate, or the app reinstalled, on the only
    /// car keeps its history in one car.
    #[default]
    OnlyCarElseWait,
    /// Always wait for an admin ([`Engine::assign_key`]).
    Wait,
}

/// Whether a full rebuild waits for the disk at each write to the copy of a car it makes beside the history in use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FullSync {
    /// All at once before the copy is switched to, where that is safe: on a file system of this machine's own
    /// ([`vault::disk::own_file_system`]). Everywhere else at each write.
    #[default]
    Auto,
    /// All at once, whatever the file system (tests).
    Late,
    /// At each write.
    Each,
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Logs worked on at once (each on its own car). Uploads never wait on them.
    pub workers: usize,
    pub params: timeline::Params,
    pub sample: timeline::SampleParams,
    pub new_keys: NewKeys,
    /// Events a slow reader may fall behind before it misses some.
    pub event_capacity: usize,
    /// The time zone of a car made here, at start (the server setting `default_time_zone` then follows it:
    /// [`Engine::set_default_time_zone`]).
    pub default_time_zone: String,
    /// A car's Tesla API data is built into its timeline at most this often (ms): a car polled every half minute, or
    /// streaming while driving, is not rebuilt for every reading.
    pub api_rebuild_ms: u64,
    /// How SMO's and the Tesla API's samples are made one ([`timeline::fuse`]).
    pub fuse: timeline::FuseParams,
    /// While a car's stored logs are worked through (at the start, after a rebuild was asked for), the windows of
    /// the timeline they change are rebuilt once per this many logs, joined where they meet, instead of after every
    /// log, where that gives the same timeline (nothing stored yet at or after the logs, no API input: a first
    /// start over a full store, a car rebuilt whole). `1`: always after every log, as a log that arrives alone gets.
    pub window_batch: usize,
    /// A full rebuild (over its shadow, empty of what logs give) rebuilds its windows once per day of logs (at
    /// most [`full::FULL_RUN_LOGS`] logs), beside API inputs too, instead of per [`Options::window_batch`] logs (a
    /// window per log beside an API input): the same history, ids included ([`full`], `full_by_day`). `false`:
    /// as before, for the comparison.
    pub full_by_day: bool,
    /// Whether a full rebuild waits for the disk at each write to the copy it makes ([`FullSync`]).
    pub full_sync: FullSync,
    /// Such a full rebuild holds the records each log changes (its day's record, the car's counts, the windows noted
    /// dirty, the day's firmware notes) in memory and writes them once per day, around the day's window, instead of
    /// reading and writing them whole for every log ([`records::Hold`]): the same records. `false`: as before, for
    /// the comparison.
    pub full_hold_records: bool,
    /// A GPS layout change's narrow rebuild ([`Engine::redo_positions`]) decodes its logs again one after the other
    /// and rebuilds the windows they change once per day of logs (UTC), not after each log: the same history, ids
    /// included (`crates/sentry-mate/src/window_batch.rs`). `false`: a window per log, as before, for the comparison.
    pub positions_by_day: bool,
    /// A rebuild a saved setting asks for waits this long (ms) before it starts, so a few saves in a row (or a
    /// setting saved again while one runs) are one rebuild ([`Engine::rebuild_because`]).
    pub rebuild_settle_ms: u64,
    /// Threads that read and decode a car's stored logs ahead while its logs are worked through one after the
    /// other (the logs found at the start, a car rebuilt whole, a full rebuild: [`ahead`]). `0`: each log is read
    /// in place. By default the machine's cores but one, 16 at most, none on one or two cores.
    pub read_ahead: usize,
    /// How far either side of a log a window's bounds are first looked for (ms): the state spans and idle cut points
    /// of that stretch are read, and four times as far each time no bound is found in it (the same bounds however
    /// far it starts: crates/sentry-mate/src/window_batch.rs). Two hours: a car in sentry mode has a cut point every
    /// five minutes, and the stretch read is then about 50 state spans, not two days' of them.
    pub window_look_ms: u64,
    /// A window of the noted data (a log's, an input's: `Engine::rebuild_noted`) longer than this (ms, and a guard)
    /// is built in slices that end only at settled points, the car's lock let go between them: the same history as
    /// built whole (crates/sentry-mate/src/window_batch.rs). `0`: whole, as before, for the comparison.
    pub noted_slice_ms: u64,
    /// A rebuild clears what it makes again a part of this much of the car's data at a time (ms), the car's lock let
    /// go between the parts (`Engine::clear_in_parts`): the same as cleared at once. `0`: at once, as before, for
    /// the comparison.
    pub clear_part_ms: u64,
    /// The newest values of a car are sent to the live stream at most this often (ms) while a rebuild of the car
    /// runs, and once more when it ends if one was held back ([`Engine::send_now`]). Live ingest outside a rebuild
    /// is never held back. `0`: after every window.
    pub rebuild_now_gap_ms: u64,
    /// The clock the throttle above reads (ms since the epoch); a test sets its own.
    pub clock: fn() -> u64,
    /// The live fast path ([`live`]): new data brings the car's Now up to date and onto the live stream as it
    /// arrives, without waiting for the car's history work. On by default.
    pub live_now: bool,
    /// A car whose Overview shows its live stream ([`Engine::set_live_now_cars`]) has its Now, the stream's values
    /// over it ([`query::now::shown_view`]), sent to the live stream as frames change them, at most this often (ms,
    /// [`live_tick`]: the frames between coalesced, the next Now carrying the newest). 250 ms, four a second: as
    /// often as a value on the page can be read as it changes (the Stream Deck's keys redraw at most twenty a
    /// second), and the Now is worked out once per car whoever watches, each page sent only what changed.
    pub live_now_every_ms: u64,
    /// A car's live values are over its Now while a frame arrived in the last this long (ms), on the Overview and on
    /// the Stream Deck alike: one window ([`LIVE_FRESH_MS`] by default), so the two never disagree on whether the car
    /// is live. After that the Now's own values are shown again (the stream has stopped). A feed turned off is let go
    /// at once ([`Engine::live_can_close`]), not after this.
    pub live_now_fresh_ms: u64,
    /// Runs of the cars' lanes of new logs going at once at most while the fast path merges or sends a car's Now
    /// ([`lane`]'s places; 2 at least): by default half the machine's cores, the rest left to the live merges and sends
    /// and the pages. While it has none under way, the lanes may take up to the machine's cores (this, when more).
    /// `SENTRY_MATE_LANE_RUNS` sets it for the server.
    pub lane_runs: usize,
    /// The lists over the cars (`/cars`, `/fleet/attention`, `/fleet/summary`) read the few records they read of each
    /// car from the lists' digest in memory, kept as the store has them ([`digest`]); off, they read the store each
    /// time. On by default.
    pub list_digest: bool,
}

impl Default for Options {
    fn default() -> Options {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        Options {
            workers: (cores / 2).clamp(1, 4),
            params: timeline::Params::default(),
            sample: timeline::SampleParams::default(),
            new_keys: NewKeys::default(),
            event_capacity: 1024,
            default_time_zone: "UTC".into(),
            api_rebuild_ms: 30_000,
            fuse: timeline::FuseParams::default(),
            window_batch: 64,
            full_by_day: true,
            full_sync: FullSync::Auto,
            full_hold_records: true,
            positions_by_day: true,
            rebuild_settle_ms: 3_000,
            read_ahead: ahead::Ahead::threads(),
            window_look_ms: 2 * 3_600_000,
            noted_slice_ms: records::DAY_MS,
            clear_part_ms: 7 * records::DAY_MS,
            rebuild_now_gap_ms: 1_000,
            clock: now_ms,
            live_now: true,
            live_now_every_ms: 250,
            live_now_fresh_ms: LIVE_FRESH_MS,
            lane_runs: (cores / 2).max(2),
            list_digest: true,
        }
    }
}

/// A change the web server passes on (as server-sent events, filtered by the account's cars).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// A car's newest values changed: its whole Now as the Overview shows it ([`query::now::shown_view`]; the web
    /// server sends only what changed). `shown_only`: only the live stream's values over it moved
    /// ([`live_tick`]), the stored Now is as it was (MQTT, which publishes the stored Now, skips it). `again`: the
    /// car's last Now sent again with nothing new, while long work holds the car's store (its reads of it gave what
    /// they gave before, or nothing: [`live`]); the stored Now is as it was too, and MQTT skips it as well (the Now
    /// sent once the store answers again is not `again`).
    Now {
        car: CarId,
        /// (shared: each reader of the broadcast, and the newest kept of the car, take the same one, never a copy)
        now: Arc<query::now::NowView>,
        #[serde(skip)]
        shown_only: bool,
        #[serde(skip)]
        again: bool,
        /// The Now's number: each Now sent gets the next ([`Engine::emit`] sets it; what it is made with is not
        /// read), so a reader can tell which of a car's Nows it last passed on ([`Engine::latest_nows`]).
        #[serde(skip)]
        seq: u64,
    },
    /// Rows of these kinds changed in `[from_ms, to_ms)` (a window rebuilt, an import, a rebuild).
    Rows { car: CarId, kinds: Vec<&'static str>, from_ms: u64, to_ms: u64 },
    /// A car was added, removed or renamed.
    Fleet { car: CarId, change: &'static str, name: Option<String> },
    /// A rebuild job moved on (on [`Engine::subscribe_jobs`] alone).
    Job { job: u64, car: Option<CarId>, status: JobStatus, done: u64, total: u64 },
}

impl Event {
    /// The car whose stored Now this event says changed: a Now that is not of the Overview's live values alone, nor
    /// the last one sent again while the car's store is held (what MQTT publishes again, and what may change the time
    /// the car's state word changes).
    pub fn stored_now_of(&self) -> Option<CarId> {
        match self {
            Event::Now { car, shown_only: false, again: false, .. } => Some(*car),
            _ => None,
        }
    }
}

/// The server's live window ([`Options::live_now_fresh_ms`], ms): a car's live stream counts as live, on the Overview
/// and on the Stream Deck alike, while its newest frame arrived in the last 15 s. The feed goes quiet for seconds at a
/// time while it still streams (the bridge opens its stream again every few minutes, mobile data stalls, a value is
/// sent only when it changes, the car wakes or falls asleep), and a shorter window had LIVE come and go. The
/// Overview's page keeps the same number (`LIVE_FRESH_MS` in `pages/live-now.js`, checked by the UI's tests).
pub const LIVE_FRESH_MS: u64 = 15_000;

/// The smallest [`Options::event_capacity`] (a smaller one is taken as this).
pub const EVENT_CAPACITY_MIN: usize = 4;

/// Per car, the newest Now sent ([`Engine::latest_nows`]), and the number the last Now sent was given.
#[derive(Default)]
struct LatestNows {
    seq: u64,
    cars: HashMap<CarId, (u64, Arc<query::now::NowView>)>,
    /// [`Engine::seed_latest_nows`] went through every car: each car there was then has its Now kept.
    seeded: bool,
    /// The cars removed (until one of the id is added again): a Now of one made before its removal and kept after it
    /// (a send or a read of the stored Nows under way) is not kept, so [`Engine::latest_nows`] needs no look at the
    /// fleet.
    removed: std::collections::HashSet<CarId>,
}

/// How the engine is doing (for `/system/health`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct EngineStats {
    pub logs_decoded: u64,
    pub logs_left_out: u64,
    pub windows_rebuilt: u64,
    pub queued: u64,
    pub failures: u64,
    pub decode_ms_total: u64,
    pub rebuild_ms_total: u64,
    /// Of the time the logs took (`decode_ms_total`): reading each log from the store and decoding it into samples,
    /// writing its samples, and working out the car's newest values from them (µs; measured, docs/plans/performance.md).
    pub read_us_total: u64,
    pub samples_us_total: u64,
    pub now_us_total: u64,
    /// Logs whose reading made ahead on another core was used ([`ahead`]).
    pub logs_read_ahead: u64,
    /// Of the windows' time (`rebuild_ms_total`, µs): finding the window, reading the inputs' samples, fusing them,
    /// building the timeline, writing its rows, the rest of the writing (the car's state now, the events), and of
    /// the first: the window's logs, the nearest logs either side; of the rows: the charges' costs, the rows
    /// replaced, the cut points; of the rest: the car's state now.
    pub window_parts_us: [u64; WINDOW_PARTS],
    /// Windows whose bounds were both found near their log ([`Options::window_look_ms`]).
    pub windows_bounded_near: u64,
    /// GPS fixes the timeline rebuilds left out since the server started (a placeholder, half a fix, or a jump
    /// faster than a car drives from the fixes around it): rebuilding a window counts its fixes again.
    pub gps_fixes_dropped: u64,
    pub last_error: Option<String>,
}

/// The parts of a window's time counted ([`EngineStats::window_parts_us`]).
pub const WINDOW_PARTS: usize = 12;

#[derive(Default)]
struct Counters {
    decoded: AtomicU64,
    left_out: AtomicU64,
    windows: AtomicU64,
    queued: AtomicU64,
    failures: AtomicU64,
    decode_ms: AtomicU64,
    rebuild_ms: AtomicU64,
    read_us: AtomicU64,
    samples_us: AtomicU64,
    now_us: AtomicU64,
    read_ahead: AtomicU64,
    gps_fixes_dropped: AtomicU64,
    window_parts: [AtomicU64; WINDOW_PARTS],
    bounded_near: AtomicU64,
}

pub(crate) enum Work {
    /// A log told by the judge (`bulk`: a CAN import's, behind the car's live logs): to its car's lane
    /// ([`crate::lane`]), or first to a worker that finds or makes its key's car.
    Log {
        key: String,
        name: String,
        bulk: bool,
    },
    Reconcile {
        car: Option<CarId>,
    },
    /// Tesla API or TeslaFi API data to store ([`tesla_in`]): all of the car's waiting in [`Inner::api_told`], in the
    /// order it came (`input`: the one it was sent for, to name the work). One queued per car at most.
    ApiData {
        input: model::Input,
        car: CarId,
    },
    /// An API input's values beside its samples ([`tesla_in`]): those of the input's waiting for the car in
    /// [`Inner::api_told`], oldest first. One queued per car and input at most.
    ApiMeta {
        input: model::Input,
        car: CarId,
    },
    /// A car's stored Tesla API data to build into its timeline.
    ApiBuild {
        car: CarId,
    },
    /// An input's values no CAN message carries (TeslaFi's polls, local TeslaMate's MQTT) ([`tesla_in`]): those of
    /// the input's waiting for the car in [`Inner::api_told`], oldest first. One queued per car and input at most.
    OffCan {
        input: model::Input,
        car: CarId,
    },
    /// The places' prices from Supercharger invoices worked out again ([`invoice_prices::run`]).
    InvoicePrices,
    /// Past charges without a cost given their place's price ([`place_costs::run`]).
    PlaceCosts,
    /// The stored records of Tesla's stream that are no reading of their car looked for ([`stream_out`]).
    StreamCheck,
    /// The kept TeslaFi uploads read again for the updates they told of ([`offers::fill_from_uploads`]).
    UpdatesLook,
}

/// A car's newest values as the live stream gets them while a rebuild of the car runs.
#[derive(Debug, Default)]
struct NowSent {
    /// Rebuilds of the car under way.
    rebuilding: u32,
    /// When the last one was sent during them.
    last_ms: Option<u64>,
    /// One was held back: the rebuild's end sends it.
    held: bool,
}

/// A rebuild of a car under way ([`Engine::rebuilding`]): ends with the newest values the throttle held back sent.
pub(crate) struct Rebuilding {
    e: Engine,
    car: CarId,
}

impl Drop for Rebuilding {
    fn drop(&mut self) {
        let held = {
            let mut m = lock(&self.e.inner.now_sent);
            let n = m.entry(self.car).or_default();
            n.rebuilding = n.rebuilding.saturating_sub(1);
            let held = n.rebuilding == 0 && std::mem::take(&mut n.held);
            if n.rebuilding == 0 {
                m.remove(&self.car);
            }
            held
        };
        if held {
            self.e.emit_now(self.car);
        }
    }
}

pub(crate) struct Inner {
    /// Work sent and not finished.
    outstanding: Arc<AtomicU64>,
    pub(crate) db: Db,
    pub(crate) store: Store,
    pub(crate) judge: Judge,
    pub(crate) opts: Options,
    events: broadcast::Sender<Event>,
    pub(crate) tx: mpsc::UnboundedSender<Work>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<Work>>>,
    car_locks: Mutex<HashMap<CarId, Arc<Mutex<()>>>>,
    /// Live work (a log, an input's data) waiting for a car's lock: a long job of the car lets it in between its steps
    /// ([`Engine::let_live_in`]).
    car_waiting: Mutex<HashMap<CarId, Arc<LiveWait>>>,
    /// Each car's lane of new logs ([`lane`]).
    lanes: lane::Lanes,
    /// Per car, the lock around a change to its Now ([`Engine::now_lock`]).
    now_locks: Mutex<HashMap<CarId, Arc<Mutex<()>>>>,
    /// The seconds of each car's stored Tesla API samples left out of every reading, as read or found
    /// ([`stream_out`]).
    pub(crate) stream_out: Mutex<HashMap<CarId, Arc<stream_out::Out>>>,
    /// Each car's gate in front of its Now ([`guarding`]).
    guards: Mutex<HashMap<CarId, Arc<Mutex<guarding::Guarded>>>>,
    /// The live fast path ([`live`]).
    pub(crate) live: live::Live,
    /// The live CAN view, memory only ([`live_can`]).
    pub(crate) live_can: live_can::LiveCan,
    /// The cars whose Overview shows their live stream, and the thread that sends it ([`live_tick`]).
    pub(crate) live_tick: live_tick::LiveTick,
    /// The logs told of and not yet taken, per CAN key, in the order the judge told them (each car's lane takes them
    /// in that order: [`lane`]).
    pub(crate) told: Arc<Mutex<HashMap<String, std::collections::VecDeque<String>>>>,
    /// The logs (and whether each is bulk) of a key whose car a shared worker is finding or making, behind the one
    /// it works on, in the order told: that worker hands them all to the car's lane in that order ([`Engine::run`],
    /// [`Engine::work_log`]).
    pub(crate) key_wait: Mutex<HashMap<String, Vec<(String, bool)>>>,
    /// Tests: the names of the logs handed to the cars' lanes, in order, while kept (`Some`).
    pub(crate) lane_order: Mutex<Option<Vec<String>>>,
    /// Tests: the lane panics on the log of this name.
    pub(crate) lane_panic_on: Mutex<Option<String>>,
    /// Tests: a look or a rebuild panics as it decodes the log of this name.
    pub(crate) decode_panic_on: Mutex<Option<String>>,
    /// Tests: a wait after each log a lane works on, the car held (a decoding that takes a while).
    pub(crate) lane_log_pause_ms: AtomicU64,
    /// Tests: how long a hold of a car's lane over its logs lasts at most in ms, in place of [`LOCK_BUDGET`] (`0`:
    /// [`LOCK_BUDGET`]).
    pub(crate) lane_hold_budget_ms: AtomicU64,
    /// Tests: what is called after each log a lane works on (after its pause), the car held, before the hold's windows
    /// are rebuilt.
    pub(crate) lane_log_hook: Mutex<Option<CarHook>>,
    /// Tests: how many more of a CAN import's bulk logs the lanes may take (`u64::MAX`: no limit).
    pub(crate) lane_bulk_permits: AtomicU64,
    /// Tests: what is called after each hold of a car's lane, its windows rebuilt.
    pub(crate) lane_hold_hook: Mutex<Option<CarHook>>,
    /// Tests: the next rebuild of a lane's hold's windows fails.
    pub(crate) lane_rebuild_fail: std::sync::atomic::AtomicBool,
    /// Tests: the look at every car ([`Work::Reconcile`] of no car) waits after its quick hand-off while this is set.
    pub(crate) look_pass_held: std::sync::atomic::AtomicBool,
    /// Tests: the start's look at the stored keys no car claims and its listing of the fleet ([`Work::Reconcile`] of no
    /// car) wait, after the quick hand-off of the cars' new logs, while this is set.
    pub(crate) keys_pass_held: std::sync::atomic::AtomicBool,
    /// Tests: the start's quick hand-off of the new logs a stop left waits after each car it handed some to while this
    /// is set ([`Engine::lane_hand_fresh`]), and says so in `hand_back_waiting` while it waits.
    pub(crate) hand_back_held: std::sync::atomic::AtomicBool,
    pub(crate) hand_back_waiting: std::sync::atomic::AtomicBool,
    /// The start's quick hand-off sent (and kept, [`Engine::latest_nows`]) each car's stored Now, or ended without
    /// ([`Engine::lane_hand_fresh`]): [`Engine::seed_latest_nows`] reads only the cars it left.
    pub(crate) fresh_sent: std::sync::atomic::AtomicBool,
    /// The start's sends of the cars' stored Nows under way now ([`Engine::send_nows_kept_at_start`]), and the most
    /// there ever were at once (tests: they run side by side, and no more than [`lane::start_now_threads`]).
    pub(crate) start_nows_running: std::sync::atomic::AtomicUsize,
    pub(crate) start_nows_peak: std::sync::atomic::AtomicUsize,
    /// Tests: a wait before each of the start's sends of a car's stored Now (a build that takes a while under load).
    pub(crate) start_now_pause_ms: AtomicU64,
    /// Tests: the start's sends of the cars' stored Nows wait, each with its car taken, while this is set.
    pub(crate) start_nows_held: std::sync::atomic::AtomicBool,
    /// The readings of the stored Nows running now ([`Engine::seed_latest_nows`]): while one runs, a stream that
    /// opens may wait a little for every car's Now ([`Engine::latest_nows_coming`]).
    pub(crate) seeding: std::sync::atomic::AtomicUsize,
    /// The engine of a server whose data moved away ([`Engine::set_moved_away`]): nothing of its own reads a car's Now
    /// nor brings a car's build up to date ([`Engine::build_fresh_soon`], which decodes and writes).
    moved_away: std::sync::atomic::AtomicBool,
    /// What the API inputs told of each car and the background has not taken yet ([`tesla_in::Told`]): their data,
    /// in the order it came, taken all at once by the car's one queued [`Work::ApiData`] once it holds the car's lock,
    /// so data sent twice for the same second (a stream's second so far, then the whole second) is stored in that
    /// order and the newer never goes under the older; and their newest values beside it. However fast an input
    /// sends under load, a car has at most one work item of each kind queued on the shared workers.
    pub(crate) api_told: Mutex<HashMap<CarId, tesla_in::Told>>,
    /// Per car and API input, where its stored samples end ([`tesla_in::ApiEnds`]): a live reading that goes on from
    /// there is stored without the whole day read back.
    pub(crate) api_ends: Mutex<tesla_in::ApiEnds>,
    /// Tests: a wait after each log a rebuild job (not a full rebuild's) works on (a decoding that takes a while).
    pub(crate) job_log_pause_ms: AtomicU64,
    /// The cars whose wheel setting's record is being looked back for (`query::vehicle`): one look-back per car at
    /// a time. Held around reading, changing and writing that record.
    pub(crate) wheel_look_back: Mutex<std::collections::HashSet<CarId>>,
    /// Tests: the wheel look-backs asked for are kept here, not started, while `Some`.
    #[allow(clippy::type_complexity)]
    pub(crate) wheel_look_back_held: Mutex<Option<Vec<Box<dyn FnOnce() + Send>>>>,
    /// Tests: the next wheel look-back panics, once.
    pub(crate) wheel_look_back_panic: std::sync::atomic::AtomicBool,
    /// Tests: a wait before each older day a wheel look-back looks at (a look-back that takes a while).
    pub(crate) wheel_look_back_day_pause_ms: AtomicU64,
    /// Making a car for a new key, one at a time.
    pub(crate) claim: Mutex<()>,
    /// A change to a car's record (read, changed, written back), one at a time: held only around that, never while
    /// taking another lock, so the pipeline (which holds a car's lock) and an admin's change can't undo each other.
    pub(crate) car_record: Mutex<()>,
    pub(crate) places: RwLock<Option<Arc<placing::Places>>>,
    pub(crate) jobs: Mutex<HashMap<u64, Arc<jobs::JobState>>>,
    pub(crate) next_job: AtomicU64,
    counters: Counters,
    last_error: Mutex<Option<String>>,
    handle: Mutex<Option<tokio::runtime::Handle>>,
    /// The upload tokens (their car names tell a new car's logger from the only car's), when given.
    tokens: std::sync::OnceLock<Arc<ingest::Tokens>>,
    /// Cars whose Tesla API data waits for a build, and when each was last built.
    pub(crate) api_pending: Mutex<std::collections::HashSet<CarId>>,
    /// Tests: a re-dating fails after this many more of its writes ([`Engine::rezone_fail_after`]; `u64::MAX`: never).
    pub(crate) rezone_fail: AtomicU64,
    /// Tests: a TeslaFi repair fails after this many more of its writes ([`Engine::teslafi_utc_fail_after`]).
    pub(crate) teslafi_utc_fail: AtomicU64,
    /// One pass of the TeslaFi repair at a time ([`Engine::teslafi_utc_repair`]).
    pub(crate) teslafi_utc_pass: Mutex<()>,
    /// A pass runs (or waits for its lock): set before the lock is taken ([`Engine::teslafi_utc_running`]).
    pub(crate) teslafi_utc_on: std::sync::atomic::AtomicBool,
    /// The cars whose rebuild after their TeslaFi repair was asked for by this process (asked once).
    pub(crate) teslafi_utc_asked: Mutex<std::collections::HashSet<CarId>>,
    /// Told when a re-dating is done without an ask waiting for it ([`Engine::on_rezone_done`]).
    pub(crate) rezone_hook: Mutex<Option<crate::rezone::RezoneHook>>,
    /// Per car, taken by a re-dating for all of its run, before the car's lock (which it lets go between its days):
    /// a second re-dating of the car waits for the first to end, never runs its job beside it.
    pub(crate) rezone_gates: Mutex<HashMap<CarId, Arc<Mutex<()>>>>,
    /// Tests: the re-datings waiting for their car's gate, and what is called while one lets its car go.
    pub(crate) rezone_waiting: AtomicU64,
    pub(crate) rezone_gap_hook: Mutex<Option<full::ExitHook>>,
    /// Tests: what is called in the middle of a re-dating's small records (the car's lock held).
    pub(crate) rezone_small_hook: Mutex<Option<full::ExitHook>>,
    /// Per car, held by whoever clears what a rebuild of the car makes again (its job, or a look at the car carrying
    /// on one a restart cut off) from before its mark says "not cleared" until it says cleared
    /// ([`Engine::clear_in_parts`] lets the car's lock go between its parts): no one else clears it meanwhile.
    pub(crate) clear_gates: Mutex<HashMap<CarId, Arc<Mutex<()>>>>,
    /// The cars a look was asked for while their clearing gate was another's: the look left the car to the gate's
    /// holder, which asks for it again as it lets the gate go unless it looks at the car afresh itself
    /// ([`Clearing`]). Taken with the gate tried and let go under it, so none is missed.
    pub(crate) clear_owed: Mutex<std::collections::HashSet<CarId>>,
    /// The cars whose last look at their stored logs, or last rebuild, failed: a rebuild an admin asks for then clears
    /// the car afresh, never going on with the one left there ([`jobs`]).
    pub(crate) look_failed: Mutex<std::collections::HashSet<CarId>>,
    /// Tests: called after each part of a clearing, the car's lock let go.
    pub(crate) clear_part_hook: Mutex<Option<CarHook>>,
    /// Tests: the next CAN key taken from a car stops as by a crash before its samples are taken out.
    pub(crate) drop_key_crash: std::sync::atomic::AtomicBool,
    /// Tests: the next CAN key's entries taken out of a car stop as by a crash once its day records are written.
    pub(crate) drop_key_crash_days: std::sync::atomic::AtomicBool,
    pub(crate) api_built: Mutex<HashMap<CarId, u64>>,
    /// The offline town list stops get their city, region and country from (set by the server; none until loaded).
    pub(crate) towns: RwLock<Option<Arc<places::geocode::OfflineGeocoder>>>,
    /// The time zone a car made from now on starts in.
    default_zone: RwLock<String>,
    /// Whether an import fills the values live history lacks (the server setting; a car's own setting wins).
    pub(crate) gap_fill: std::sync::atomic::AtomicBool,
    /// Per car, the position its zone was last looked up at and the zone found there ([`Inner::car_zone`]).
    zone_at: Mutex<HashMap<CarId, ZoneAt>>,
    /// Per car, the newest rebuilt stretch whose inputs' fixes disagreed ([`timeline::fuse::gps_cross_check`]).
    pub(crate) gps_cross: Mutex<HashMap<CarId, GpsDisagreement>>,
    /// Per car, how the newest values reach the live stream while a rebuild of it runs ([`Engine::send_now`]).
    now_sent: Mutex<HashMap<CarId, NowSent>>,
    /// Per car, when its Now is sent again because its state word changes then ([`Engine::emit`]).
    now_due: Mutex<HashMap<CarId, u64>>,
    /// Per car, the newest Now sent, and the numbers given the Nows as they go ([`Engine::latest_nows`]).
    latest_now: Mutex<LatestNows>,
    /// Which API inputs are set up for each car now, as the web side's integrations say ([`Engine::set_inputs_set_up`]).
    set_up: Mutex<set_up::SetUp>,
    /// The rebuild jobs' progress, a broadcast of its own ([`Engine::subscribe_jobs`]): a burst of it never
    /// crowds the cars' Nows out of [`Inner::events`].
    job_events: broadcast::Sender<Event>,
    /// Answers' parts kept while their data stays the same.
    pub(crate) memo: memo::Memo,
    /// The cars whose long periods wait to be worked out in the background ([`warm`]).
    pub(crate) warm: Mutex<warm::Warm>,
    /// Every day's part of a long period held before it is made, and how many are held (tests: a stop meanwhile).
    pub(crate) parts_hold: std::sync::atomic::AtomicBool,
    pub(crate) parts_held: std::sync::atomic::AtomicUsize,
    /// The day parts being made now, each once ([`query::dayparts`]).
    pub(crate) parts_making: query::dayparts::Making,
    /// The cars whose days' pack readings are being worked out ([`query::pack_logs`]).
    pub(crate) packs: query::pack_logs::Fills,
    /// The SMO samples of the days being worked on, by car ([`hot`]).
    pub(crate) hot: Mutex<hot::Hot>,
    /// The compaction pass under way ([`compact`]), whether it was asked to stop, and whether passes start by
    /// themselves.
    pub(crate) compaction: Mutex<compact::Running>,
    pub(crate) compact_stop: std::sync::atomic::AtomicBool,
    pub(crate) compact_steps: Mutex<Vec<Arc<dyn compact::Step>>>,
    pub(crate) compact_auto: std::sync::atomic::AtomicBool,
    /// Trimming old CAN logs ([`trim`]): the setting, and the pass under way.
    pub(crate) trim: Mutex<trim::Trim>,
    /// The full rebuild under way ([`full`]); its record's changes, one at a time; a test's failure point.
    pub(crate) full: Mutex<full::Full>,
    /// The counters as last read for [`Engine::rebuild_speed`].
    pub(crate) speeds: Mutex<speed::Speeds>,
    pub(crate) full_start: Mutex<()>,
    /// The server is stopping ([`Engine::stopping`]): the full rebuild leaves its run as it stands. (Shared: the
    /// decoding of a thread that ends at a stop looks at it too, through [`query::decoding::with_cancel`].)
    pub(crate) stopping: Arc<std::sync::atomic::AtomicBool>,
    /// The threads that write the data folder by themselves and end at a stop ([`Engine::writer`]).
    pub(crate) writers: Writers,
    pub(crate) full_fail_at: Mutex<Option<full::Phase>>,
    pub(crate) full_crash_at: Mutex<Option<full::Phase>>,
    pub(crate) full_hold_at: Mutex<Option<full::Phase>>,
    /// A test's stop of the full rebuild's switch at one of its steps.
    pub(crate) full_switch_test: Mutex<Option<(full::SwitchStep, full::SwitchTest)>>,
    /// The wait before a stopped switch is tried again the first time ([`full::RETRY_BASE_MS`] unless a test sets it).
    pub(crate) full_retry_base_ms: AtomicU64,
    /// A test's failure of the next write of a full rebuild's record that says it ended (once).
    pub(crate) full_end_put_fail: std::sync::atomic::AtomicBool,
    /// The work items running now ([`Engine::run`]): what each is, its car when it has one, and since when (a full
    /// rebuild waiting for a car names them; one running long is logged).
    pub(crate) working: Mutex<HashMap<u64, Working>>,
    /// What holds each car's lock now, where the holder says so ([`Engine::held_by`]): what, since when, its token.
    car_holder: Mutex<HashMap<CarId, (String, u64, u64)>>,
    /// Per car, the longest a holder that says so held its lock, and what it was (tests:
    /// [`Engine::longest_hold_for_tests`]).
    longest_holds: Mutex<HashMap<CarId, (u64, String)>>,
    /// Tests: per hold of a car by a holder that says so, the data its builds of windows held, what held it and that
    /// much data in ms ([`Engine::window_data_held_for_tests`]); `None`: not kept.
    window_data_held: Mutex<Option<Vec<(CarId, String, u64)>>>,
    /// Tests: the noted spans rebuilt ([`Engine::rebuild_noted`]), and a wait after each, the car held.
    pub(crate) noted_spans: AtomicU64,
    pub(crate) noted_pause_ms: AtomicU64,
    /// Tests: the budget of a turn of a car's lane over its noted windows in ms, in place of [`LOCK_BUDGET`] (`0`:
    /// [`LOCK_BUDGET`]), and the turns each car's lane took over them ([`Engine::rebuild_noted_by`]).
    pub(crate) lane_budget_ms: AtomicU64,
    pub(crate) lane_turns: Mutex<HashMap<CarId, u64>>,
    /// Tests: called after each noted piece is built ([`Engine::rebuild_noted`]), the car's lock let go.
    pub(crate) noted_piece_hook: Mutex<Option<CarHook>>,
    /// Tests: called before each stretch of a long window's planning is read ([`Engine::plan_window`]), the car's lock
    /// let go.
    pub(crate) plan_stretch_hook: Mutex<Option<CarHook>>,
    /// Tests: called before each car of a list's loop over the cars (`/cars`, `/fleet/attention`, `/fleet/summary`),
    /// once its cancel flag was looked at.
    pub(crate) fleet_car_hook: Mutex<Option<CarHook>>,
    /// The lists' digest of each car ([`digest`]): `None` while [`Options::list_digest`] is off.
    pub(crate) digest: Option<Arc<digest::Digest>>,
    /// Tests: the next noted piece built stops the build after it, as a crash would, the rest noted.
    pub(crate) noted_stop_once: std::sync::atomic::AtomicBool,
    /// Tests: the last few long windows whose GPS fixes were planned ([`Engine::plan_window`]): car, from, to.
    pub(crate) window_plans: Mutex<Vec<(CarId, u64, u64)>>,
    /// Tests: the most samples read for one fusing of a window or a stretch of one (taken by
    /// [`Engine::fuse_read_most_for_tests`]).
    pub(crate) fuse_read_most: AtomicU64,
    /// Tests: each noted window built whole, never in slices (the history the slices must give), as
    /// [`Options::noted_slice_ms`] `0` does.
    pub(crate) noted_whole: std::sync::atomic::AtomicBool,
    /// Tests: each piece of a noted window takes this long (ms) inside its build, the car held, unless given up.
    pub(crate) noted_piece_pause_ms: AtomicU64,
    /// Tests: every build of a window takes this long (ms) for each whole day of data it holds, the car held,
    /// whoever builds it: a window built whole as long as its data is ([`Engine::window_day_pause_for_tests`]).
    pub(crate) window_day_pause_ms: AtomicU64,
    /// Pieces of noted windows given up for a full rebuild of their car ([`Engine::rebuild_noted`]).
    pub(crate) noted_given_up: AtomicU64,
    /// Pieces of noted spans given up, unwritten, for live work waiting for their car ([`Engine::rebuild_noted`]).
    pub(crate) noted_live_given_up: AtomicU64,
    /// The car (its id + 1; 0: none) whose lock a full rebuild's copy or switch waits for now
    /// ([`Engine::full_waits_for_car`]): a piece of the windows the car's lane rebuilds is given up for it at once.
    pub(crate) full_waits_for: AtomicU64,
    /// Tests: the next span of samples written again for a CAN key taken from its car is the last before a failure
    /// ([`Engine::drop_key_samples`]: the rest left to the next start).
    pub(crate) drop_samples_fail: std::sync::atomic::AtomicBool,
    /// Tests: every carrying on of the CAN keys taken from a car fails while set ([`Engine::finish_dropped_keys`]).
    pub(crate) look_fail: std::sync::atomic::AtomicBool,
    pub(crate) rebuild_fail: std::sync::atomic::AtomicBool,
    /// Tests: a wait (ms) after each span of samples written again for a CAN key taken from its car, the car let go.
    pub(crate) drop_samples_pause_ms: AtomicU64,
    /// Tests: the next finding of a new key's car waits this long (ms), then fails.
    pub(crate) key_car_fail: Mutex<Option<u64>>,
    /// Tests, while kept: each piece of a noted window built (its start, where what it wrote ends, whether that is a
    /// slice's end, the rest of the window left to build) and what it built over (its start, and where it stopped
    /// reading).
    pub(crate) noted_windows: Mutex<Option<Vec<NotedWindow>>>,
    /// Tests: a wait after each log a full rebuild decodes.
    pub(crate) full_log_pause_ms: AtomicU64,
    /// Tests: a full rebuild's decoding waits after this many logs (0: nowhere) until it is changed.
    pub(crate) full_hold_after_logs: AtomicU64,
    /// Tests: a wait before each batch of rows a TeslaMate or TeslaFi import writes.
    pub(crate) import_batch_pause_ms: AtomicU64,
    next_working: AtomicU64,
    /// The windows the full rebuilds' decoding rebuilt beside the history (their own engine's count, added up).
    pub(crate) full_windows: AtomicU64,
    /// The firmware notes of a full rebuild's day of logs, held in memory and written once a day
    /// ([`records::Hold`], `Engine::fw_hold`): `None` while nothing is held.
    pub(crate) fw_held: Mutex<Option<std::collections::BTreeMap<(model::CarId, u32), firmware::DayLogs>>>,
    /// The cars' newest values (their Now) worked out while a full rebuild's day of logs is held, written once with
    /// the day's records (`Engine::now_hold`): `None` while nothing is held.
    pub(crate) now_held: Mutex<Option<std::collections::BTreeMap<model::CarId, model::Now>>>,
    /// The one car whose samples, Now and firmware notes are held while they are (`None`: every car's, as a full
    /// rebuild's shadow holds them): a GPS layout change's day of logs in place holds its car's only
    /// ([`Engine::hold_car`]).
    pub(crate) held_car: Mutex<Option<model::CarId>>,
    /// Taken by a GPS layout change's day of logs in place while it holds its car's ([`Engine::hold_car`]).
    pub(crate) day_holding: Mutex<()>,
    /// Tests: the full rebuild's worker stops as by a crash once it decoded this many logs of a car.
    pub(crate) full_crash_logs: Mutex<Option<u64>>,
    /// Tests: the next rebuild job of a car or a period stops as by a crash once it worked on this many logs.
    pub(crate) job_crash_logs: Mutex<Option<u64>>,
    /// Tests: called by the full rebuild's worker when its run ended, before it goes.
    pub(crate) full_exit_hook: Mutex<Option<full::ExitHook>>,
    /// Tests: called by the full rebuild's worker once a car is copied beside its history ([`Engine::full_seed`]).
    pub(crate) full_seed_hook: Mutex<Option<full::ExitHook>>,
    /// Tests: called by the full rebuild's switch from inside its copy of the series made while the car is in use.
    pub(crate) full_prepare_hook: Mutex<Option<full::ExitHook>>,
    /// Tests: called by a full rebuild's catch-up before each log it decodes the car not held ([`full::CatchUpHook`]).
    pub(crate) full_catch_up_hook: Mutex<Option<full::CatchUpHook>>,
    /// The logs the full rebuilds' switches decoded under their hold of the car (tests).
    pub(crate) full_locked_logs: AtomicU64,
    /// Tests: called by the full rebuild's switch just before it deletes the car's note of the API data stored since
    /// its seed.
    pub(crate) full_since_seed_end_hook: Mutex<Option<full::ExitHook>>,
    /// Tests: called by a rebuild job just before it clears the narrow rebuilds' notes it did.
    pub(crate) job_clear_hook: Mutex<Option<full::ExitHook>>,
    /// Tests: the rebuild jobs about to start meet here once.
    pub(crate) job_start_hook: Mutex<Option<Arc<std::sync::Barrier>>>,
    /// The cars a whole rebuild was noted on since this engine was made ([`Engine::asked_copied`]).
    pub(crate) asked_here: Mutex<std::collections::HashSet<CarId>>,
    /// The rebuild jobs running now, and the most at once (tests).
    pub(crate) rebuilds_running: AtomicU64,
    pub(crate) rebuilds_overlap: AtomicU64,
    pub(crate) full_auto: std::sync::atomic::AtomicBool,
    /// How long a new version's full rebuild waits before it starts ([`Engine::full_rebuild_auto_plan`]'s grace).
    pub(crate) full_grace_ms: AtomicU64,
    /// The cars whose history was made with another decoding ([`Engine::version_stale`]).
    pub(crate) version_stale: Mutex<std::collections::HashSet<CarId>>,
    /// The invoice sessions as kept ([`invoices`]), while none changes; one writer at a time; bumped by each write.
    pub(crate) invoice_all: Mutex<Option<Arc<std::collections::BTreeMap<String, invoices::Session>>>>,
    pub(crate) invoice_write: Mutex<()>,
    pub(crate) invoice_gen: AtomicU64,
    /// A run of the places' invoice prices is queued ([`invoice_prices::run`]); one runs at a time.
    pub(crate) invoice_prices_queued: std::sync::atomic::AtomicBool,
    pub(crate) invoice_prices_run: Mutex<()>,
    /// Whose sessions each place's invoice prices were worked out from, as the last run found them (empty until the
    /// first one): never stored.
    pub(crate) invoice_price_cars: Mutex<HashMap<model::PlaceId, invoice_prices::Behind>>,
    /// A run that prices past charges without a cost is queued ([`place_costs::run`]), and the charges it looks at.
    pub(crate) place_costs_queued: std::sync::atomic::AtomicBool,
    pub(crate) place_costs_wanted: Mutex<place_costs::Wanted>,
    /// The starts of each car's charges shown though only the import not shown has them, as last worked out
    /// ([`query::system`]): one that is new is priced.
    pub(crate) lone_charges: Mutex<HashMap<CarId, Vec<u64>>>,
    /// The cars' GPS layout fits ([`gps_fit`]), and the one that runs (one at a time).
    pub(crate) gps_fits: Mutex<gps_fit::Fits>,
    pub(crate) gps_fit_one: Mutex<()>,
    /// How often a fit waiting for a rebuild looks again ([`gps_fit`]).
    pub(crate) gps_fit_wait: Mutex<std::time::Duration>,
    /// The rebuilds' history ([`history`]): one writer at a time.
    pub(crate) history: Mutex<()>,
    /// Rebuild jobs not started yet, per car (`None`: every car), that later asks join ([`jobs`]).
    pub(crate) pending_jobs: Mutex<HashMap<Option<CarId>, Arc<jobs::JobState>>>,
    /// How the imports' kept uploads are read again, for repairing a damaged drives table ([`repair`]).
    pub(crate) replay: Mutex<Option<Arc<dyn repair::ImportReplay>>>,
    /// A web side that gives [`Inner::replay`] is to come (the server's start): until it is there, a repair waits for
    /// it rather than take the imports for none ([`Engine::expect_import_replay`]).
    pub(crate) replay_expected: std::sync::atomic::AtomicBool,
    /// [`Work::UpdatesLook`] found the web side not there yet: sent again as it comes. Changed with [`Inner::replay`]
    /// locked.
    pub(crate) updates_look_owed: std::sync::atomic::AtomicBool,
    /// The cars whose drives table is being repaired, and those whose repair has no audit entry yet.
    pub(crate) repairing: Mutex<std::collections::HashSet<CarId>>,
    pub(crate) repair_audit: Mutex<repair::AuditList>,
}

/// A stretch of a car's history where one input's GPS fixes disagreed with another's of the same moments by far
/// more than lag or noise (a decode mistake, a wrong car): `disagree` names the inputs out of step, `not_used`
/// those whose fixes were left out of positions there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct GpsDisagreement {
    #[serde(serialize_with = "input_words")]
    pub disagree: model::Inputs,
    #[serde(serialize_with = "input_words")]
    pub not_used: model::Inputs,
    pub from_ms: u64,
    pub to_ms: u64,
}

fn input_words<S: serde::Serializer>(i: &model::Inputs, s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(i.iter().map(model::Input::word))
}

fn gps_layout_key(car: CarId) -> String {
    format!("car/{car}/gps-layout")
}

fn gps_layout_set_key(car: CarId) -> String {
    format!("car/{car}/gps-layout-set")
}

impl Engine {
    /// The car's own layout of the Screenmate's GPS frame (0x04F on its internal bus), when one is set: its logs
    /// are decoded with it instead of the DBC's.
    pub fn gps_layout(&self, car: CarId) -> Result<Option<model::gps::GpsLayout>> {
        Ok(records::get::<Option<model::gps::GpsLayout>>(&self.inner.db, records::NS, &gps_layout_key(car))?.flatten())
    }

    /// Sets (or with `None` drops) the car's own layout of the Screenmate's GPS frame. When it changes, the car's
    /// positions are read again: only its stored logs whose positions came from that frame are decoded again with it
    /// (the others read the same whatever the layout), after a short settle so a few saves in a row are one rebuild
    /// ([`jobs`]). The job is returned.
    pub fn set_gps_layout(&self, car: CarId, layout: Option<model::gps::GpsLayout>) -> Result<Option<jobs::Job>> {
        self.set_gps_layout_by(car, layout, None, None)
    }

    /// [`Engine::set_gps_layout`], noting who set it (`by`, an account's name) and the fit run it came from (`fit`)
    /// in the car's list of layouts over time ([`Engine::gps_layout_changes`]).
    pub fn set_gps_layout_by(
        &self,
        car: CarId,
        layout: Option<model::gps::GpsLayout>,
        by: Option<String>,
        fit: Option<u64>,
    ) -> Result<Option<jobs::Job>> {
        if layout.is_some_and(|l| !l.lat.valid() || !l.lon.valid() || l.accuracy.is_some_and(|a| !a.valid())) {
            return Err(Error::Store("a GPS field does not fit in 8 bytes".into()));
        }
        let before = self.gps_layout(car)?;
        if before == layout {
            return Ok(None);
        }
        records::put(&self.inner.db, records::NS, &gps_layout_key(car), &layout)?;
        records::put(&self.inner.db, records::NS, &gps_layout_set_key(car), &now_ms())?;
        self.gps_layout_note(
            car,
            gps_fit_runs::LayoutChange {
                at_ms: now_ms(),
                by,
                layout: layout.map(|l| l.to_string()),
                before: before.map(|l| l.to_string()),
                fit,
            },
        )?;
        // noted first: a restart before the job did it does it then
        self.note_redo(car, records::Redo::Positions)?;
        Ok(Some(self.rebuild_because(Scope::car(car), jobs::What::POSITIONS, versions::Cause::gps_layout(), true)?))
    }

    /// When the car's GPS layout was last changed (set, or dropped back to the DBC's) through
    /// [`Engine::set_gps_layout`], in ms; `None` when it never was (or before this was kept).
    pub fn gps_layout_set_ms(&self, car: CarId) -> Result<Option<u64>> {
        records::get::<u64>(&self.inner.db, records::NS, &gps_layout_set_key(car))
    }

    /// The newest stretch of the car's history whose inputs' GPS fixes disagreed (since the server started).
    pub fn gps_disagreement(&self, car: CarId) -> Option<GpsDisagreement> {
        lock(&self.inner.gps_cross).get(&car).copied()
    }
}

/// Where a car's zone was last looked up (latitude, longitude) and the zone found there.
type ZoneAt = (f64, f64, Option<&'static str>);

/// A car's zone is looked up again once its position moved this far (degrees, about a kilometre).
const ZONE_MOVE_DEG: f64 = 0.01;

/// How much lower the engine's background work runs than the server's other threads ([`Engine::background`]): the
/// uploads' judging, the web pages. Compaction runs lower still (19).
pub const BACKGROUND_NICE: i32 = 10;

/// What work that writes the data folder by itself answers when it ended at a safe step because the engine is
/// stopping ([`Engine::stop_point`]).
pub(crate) const STOPPED_HERE: &str = "the server is stopping: what is left is done at its next start";

/// The engine's threads that write the data folder by themselves ([`Engine::writer`]): how many run.
#[derive(Default)]
pub(crate) struct Writers {
    running: Mutex<usize>,
    gone: std::sync::Condvar,
}

/// One such thread's place, given back when it ends (however it ends: a panic too).
pub(crate) struct Writer(Arc<Inner>);

impl Drop for Writer {
    fn drop(&mut self) {
        let w = &self.0.writers;
        let mut n = lock(&w.running);
        *n = n.saturating_sub(1);
        w.gone.notify_all();
    }
}

/// A place of work outside the engine that writes the db or the data folder (a web request's edit, a repair asked
/// for, an input's write), held until dropped ([`Engine::hold_writer`]).
pub struct HeldWriter {
    _writer: Writer,
}

impl HeldWriter {
    /// Runs `f` (a query that decodes stored logs, on this thread: [`query::decoding::with_cancel`]) so that it stops
    /// early once `flag` is set or once the engine is stopping: a stop waits for the writer, and a long decode under
    /// it (an all-time read) must not hold the stop back while its request is still there.
    pub fn with_cancel<R>(&self, flag: Arc<std::sync::atomic::AtomicBool>, f: impl FnOnce() -> R) -> R {
        query::decoding::with_cancel_or(flag, self._writer.0.stopping.clone(), f)
    }
}

/// A task that waits longer than this for one of the engine runtime's blocking threads is told of ([`pool_watch`]).
const POOL_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// How often [`pool_watch`] looks.
const POOL_WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(15);

/// Watches the engine runtime's blocking threads: now and then a task that does nothing is started on them, and when
/// it waited longer than [`POOL_WAIT`] for a thread (every one busy: reads of stored logs and the judge's records wait
/// with it), a warning says so, and again how long once it ran. Nothing long-lived may hold those threads.
async fn pool_watch() {
    loop {
        tokio::time::sleep(POOL_WATCH_EVERY).await;
        let asked = std::time::Instant::now();
        let mut probe = tokio::task::spawn_blocking(move || asked.elapsed());
        let waited = match tokio::time::timeout(POOL_WAIT, &mut probe).await {
            Ok(r) => r,
            Err(_) => {
                tracing::warn!(
                    "the engine's blocking threads are all busy: a task has waited over {} s for one",
                    POOL_WAIT.as_secs()
                );
                probe.await
            }
        };
        match waited {
            Ok(w) if w > POOL_WAIT => {
                tracing::warn!(
                    "the engine's blocking threads were all busy: a task waited {} ms for one",
                    w.as_millis()
                )
            }
            Ok(_) => {}
            // (the runtime is stopping)
            Err(_) => return,
        }
    }
}

/// How often [`cache_watch`] looks.
const CACHE_WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Has the db give back what its opened days hold over what the memory free now allows, once a minute: reads do it
/// too, but a server nobody reads from makes none. Ends with the engine.
async fn cache_watch(inner: std::sync::Weak<Inner>) {
    loop {
        tokio::time::sleep(CACHE_WATCH_EVERY).await;
        let inner = inner.clone();
        // (it reads the kernel's memory files, which can take a while)
        let there = tokio::task::spawn_blocking(move || {
            let Some(inner) = inner.upgrade() else { return false };
            inner.db.fit_cached_days();
            true
        });
        if !matches!(there.await, Ok(true)) {
            return;
        }
    }
}

impl Inner {
    pub(crate) fn default_zone(&self) -> String {
        self.default_zone.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The zone a car's days and clocks follow, and where it comes from: the owner's, else the zone of its newest
    /// position (its Now's, else its newest drive's end; looked up in the boundaries built in, never sent anywhere),
    /// else the server's default.
    pub(crate) fn car_zone(&self, c: &model::Car) -> (String, tz::ZoneSource) {
        if let Some(z) = c.typed_zone() {
            return tz::pick(Some(z), None, "");
        }
        let found = match self.position_of(c.id) {
            Some(at) => at.and_then(|(lat, lon)| {
                let mut cache = lock(&self.zone_at);
                match cache.get(&c.id) {
                    Some(&(a, b, z)) if (a - lat).abs() < ZONE_MOVE_DEG && (b - lon).abs() < ZONE_MOVE_DEG => z,
                    Some(_) | None => {
                        let z = tz::zone_at(lat, lon);
                        cache.insert(c.id, (lat, lon, z));
                        z
                    }
                }
            }),
            // (the car's store held past a page's short wait: the zone last found for the car stands in, else the
            // server's default)
            None => lock(&self.zone_at).get(&c.id).and_then(|&(_, _, z)| z),
        };
        tz::pick(None, found, &self.default_zone())
    }

    /// A car's newest known position (`Some(None)`: none known): its Now's, else its newest drive's end (or start), as
    /// the answers show them ([`query::possible`]: a place that is none is not one to go by).
    /// The drive is a read of the car's store: on a thread that makes a Now or a page that must not wait long
    /// ([`live::live_reads`]: the lists over the cars too), it waits no longer than a Now's read does, and `None` is
    /// the store held by other work past that ([`live::Live::read_unless_held`]). Elsewhere it waits as long as it
    /// takes.
    fn position_of(&self, car: CarId) -> Option<Option<(f64, f64)>> {
        let now = self.db.entry(car).ok().flatten().and_then(query::possible::now_of);
        if let Some(p) = now.and_then(|n| n.sample.lat.zip(n.sample.lon)) {
            return Some(Some(p));
        }
        let newest = || self.db.list::<model::Drive>(car, &db::Query::default().limit(1));
        let drive = self.live.read_unless_held(car, newest)?.ok().and_then(|page| page.items.into_iter().next());
        let drive = drive.map(query::possible::row);
        Some(drive.and_then(|d| d.end.or(d.start)).map(|p| (p.lat, p.lon)))
    }

    /// A car with `time_zone` the zone it follows ([`Inner::car_zone`]); `time_zone_typed` is written out, so
    /// storing the car back keeps what the owner set (and an automatic zone automatic).
    pub(crate) fn zoned(&self, mut c: model::Car) -> model::Car {
        let (zone, source) = self.car_zone(&c);
        c.time_zone_typed = Some(match source {
            tz::ZoneSource::Owner => true,
            tz::ZoneSource::Position | tz::ZoneSource::Default => false,
        });
        c.time_zone = zone;
        c
    }

    pub(crate) fn outstanding_add(&self) {
        self.outstanding.fetch_add(1, Ordering::SeqCst);
    }
    pub(crate) fn outstanding_sub(&self) {
        self.outstanding.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The engine. Cheap to clone; share it.
#[derive(Clone)]
pub struct Engine {
    pub(crate) inner: Arc<Inner>,
    /// The viewer's own time zone (an account's `time_zone`), when it sets the days a car's answers are grouped by
    /// ([`Engine::for_viewer`]); none: each car's own zone.
    view_zone: Option<Arc<str>>,
}

impl Engine {
    /// An engine over the db and the logs `store` keeps. It reads trust records with its own [`Judge`] over the same
    /// store (the judge's records are safe to share between judges and processes); give [`Engine::listener`] to the
    /// judge the uploads use, then call [`Engine::start`].
    pub fn new(db: Db, store: Store, opts: Options) -> Engine {
        // (told of every write of the engine's own store; a shadow's store has no observer)
        let digest = opts.list_digest.then(|| {
            let d = Arc::new(digest::Digest::default());
            let observer: Arc<dyn db::KvObserver> = d.clone();
            db.kv().observe(Arc::downgrade(&observer));
            d
        });
        let (events, _) = broadcast::channel(opts.event_capacity.max(EVENT_CAPACITY_MIN));
        let (job_events, _) = broadcast::channel(opts.event_capacity.max(EVENT_CAPACITY_MIN));
        let (tx, rx) = mpsc::unbounded_channel();
        // (the lanes take more places while the fast path has no merge or send under way)
        let live = live::Live::default();
        let lanes = lane::Lanes::with_runs(opts.lane_runs, live.active.clone(), live.burst.clone());
        Engine {
            inner: Arc::new(Inner {
                outstanding: Arc::new(AtomicU64::new(0)),
                judge: Judge::new(store.clone()),
                db,
                store,
                events,
                tx,
                rx: Mutex::new(Some(rx)),
                car_locks: Mutex::new(HashMap::new()),
                car_waiting: Mutex::new(HashMap::new()),
                lanes,
                now_locks: Mutex::new(HashMap::new()),
                live,
                live_can: live_can::LiveCan::default(),
                stream_out: Mutex::default(),
                guards: Mutex::default(),
                live_tick: live_tick::LiveTick::default(),
                told: Arc::default(),
                key_wait: Mutex::new(HashMap::new()),
                lane_order: Mutex::new(None),
                lane_panic_on: Mutex::new(None),
                decode_panic_on: Mutex::new(None),
                lane_log_pause_ms: AtomicU64::new(0),
                lane_hold_budget_ms: AtomicU64::new(0),
                lane_log_hook: Mutex::new(None),
                lane_bulk_permits: AtomicU64::new(u64::MAX),
                lane_hold_hook: Mutex::new(None),
                lane_rebuild_fail: std::sync::atomic::AtomicBool::new(false),
                look_pass_held: std::sync::atomic::AtomicBool::new(false),
                keys_pass_held: std::sync::atomic::AtomicBool::new(false),
                hand_back_held: std::sync::atomic::AtomicBool::new(false),
                hand_back_waiting: std::sync::atomic::AtomicBool::new(false),
                fresh_sent: std::sync::atomic::AtomicBool::new(false),
                start_nows_running: std::sync::atomic::AtomicUsize::new(0),
                start_nows_peak: std::sync::atomic::AtomicUsize::new(0),
                start_now_pause_ms: AtomicU64::new(0),
                start_nows_held: std::sync::atomic::AtomicBool::new(false),
                seeding: std::sync::atomic::AtomicUsize::new(0),
                moved_away: std::sync::atomic::AtomicBool::new(false),
                api_told: Mutex::new(HashMap::new()),
                api_ends: Mutex::new(tesla_in::ApiEnds::default()),
                job_log_pause_ms: AtomicU64::new(0),
                wheel_look_back: Mutex::new(std::collections::HashSet::new()),
                wheel_look_back_held: Mutex::new(None),
                wheel_look_back_panic: std::sync::atomic::AtomicBool::new(false),
                wheel_look_back_day_pause_ms: AtomicU64::new(0),
                claim: Mutex::new(()),
                car_record: Mutex::new(()),
                places: RwLock::new(None),
                jobs: Mutex::new(HashMap::new()),
                next_job: AtomicU64::new(1),
                counters: Counters::default(),
                last_error: Mutex::new(None),
                handle: Mutex::new(None),
                tokens: std::sync::OnceLock::new(),
                api_pending: Mutex::new(std::collections::HashSet::new()),
                rezone_fail: AtomicU64::new(u64::MAX),
                teslafi_utc_fail: AtomicU64::new(u64::MAX),
                teslafi_utc_pass: Mutex::new(()),
                teslafi_utc_on: std::sync::atomic::AtomicBool::new(false),
                teslafi_utc_asked: Mutex::new(std::collections::HashSet::new()),
                rezone_hook: Mutex::new(None),
                rezone_gates: Mutex::new(HashMap::new()),
                rezone_waiting: AtomicU64::new(0),
                rezone_gap_hook: Mutex::new(None),
                rezone_small_hook: Mutex::new(None),
                clear_gates: Mutex::new(HashMap::new()),
                clear_owed: Mutex::new(std::collections::HashSet::new()),
                look_failed: Mutex::new(std::collections::HashSet::new()),
                clear_part_hook: Mutex::new(None),
                drop_key_crash: std::sync::atomic::AtomicBool::new(false),
                drop_key_crash_days: std::sync::atomic::AtomicBool::new(false),
                api_built: Mutex::new(HashMap::new()),
                towns: RwLock::new(None),
                default_zone: RwLock::new(opts.default_time_zone.clone()),
                gap_fill: std::sync::atomic::AtomicBool::new(true),
                zone_at: Mutex::new(HashMap::new()),
                gps_cross: Mutex::new(HashMap::new()),
                now_sent: Mutex::new(HashMap::new()),
                now_due: Mutex::new(HashMap::new()),
                latest_now: Mutex::new(LatestNows::default()),
                set_up: Mutex::default(),
                job_events,
                memo: memo::Memo::default(),
                warm: Mutex::default(),
                parts_hold: std::sync::atomic::AtomicBool::new(false),
                parts_held: std::sync::atomic::AtomicUsize::new(0),
                parts_making: Default::default(),
                packs: Default::default(),
                hot: Mutex::new(hot::Hot::default()),
                compaction: Mutex::default(),
                compact_stop: std::sync::atomic::AtomicBool::new(false),
                compact_steps: Mutex::default(),
                compact_auto: std::sync::atomic::AtomicBool::new(false),
                trim: Mutex::default(),
                full: Mutex::default(),
                speeds: Mutex::default(),
                full_start: Mutex::new(()),
                stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                writers: Writers::default(),
                full_fail_at: Mutex::new(None),
                full_crash_at: Mutex::new(None),
                full_hold_at: Mutex::new(None),
                full_switch_test: Mutex::new(None),
                full_retry_base_ms: AtomicU64::new(full::RETRY_BASE_MS),
                full_end_put_fail: std::sync::atomic::AtomicBool::new(false),
                working: Mutex::new(HashMap::new()),
                car_holder: Mutex::new(HashMap::new()),
                longest_holds: Mutex::new(HashMap::new()),
                window_data_held: Mutex::new(None),
                noted_spans: AtomicU64::new(0),
                noted_pause_ms: AtomicU64::new(0),
                lane_budget_ms: AtomicU64::new(0),
                lane_turns: Mutex::new(HashMap::new()),
                noted_piece_hook: Mutex::new(None),
                plan_stretch_hook: Mutex::new(None),
                fleet_car_hook: Mutex::new(None),
                digest,
                noted_stop_once: std::sync::atomic::AtomicBool::new(false),
                window_plans: Mutex::new(Vec::new()),
                fuse_read_most: AtomicU64::new(0),
                noted_whole: std::sync::atomic::AtomicBool::new(false),
                noted_piece_pause_ms: AtomicU64::new(0),
                window_day_pause_ms: AtomicU64::new(0),
                noted_given_up: AtomicU64::new(0),
                noted_live_given_up: AtomicU64::new(0),
                full_waits_for: AtomicU64::new(0),
                drop_samples_fail: std::sync::atomic::AtomicBool::new(false),
                look_fail: std::sync::atomic::AtomicBool::new(false),
                rebuild_fail: std::sync::atomic::AtomicBool::new(false),
                drop_samples_pause_ms: AtomicU64::new(0),
                key_car_fail: Mutex::new(None),
                noted_windows: Mutex::new(None),
                full_log_pause_ms: AtomicU64::new(0),
                full_hold_after_logs: AtomicU64::new(0),
                import_batch_pause_ms: AtomicU64::new(0),
                next_working: AtomicU64::new(0),
                full_windows: AtomicU64::new(0),
                fw_held: Mutex::new(None),
                now_held: Mutex::new(None),
                held_car: Mutex::new(None),
                day_holding: Mutex::new(()),
                full_crash_logs: Mutex::new(None),
                job_crash_logs: Mutex::new(None),
                full_exit_hook: Mutex::new(None),
                full_seed_hook: Mutex::new(None),
                full_prepare_hook: Mutex::new(None),
                full_catch_up_hook: Mutex::new(None),
                full_locked_logs: AtomicU64::new(0),
                full_since_seed_end_hook: Mutex::new(None),
                job_clear_hook: Mutex::new(None),
                job_start_hook: Mutex::new(None),
                asked_here: Mutex::default(),
                rebuilds_running: AtomicU64::new(0),
                rebuilds_overlap: AtomicU64::new(0),
                full_auto: std::sync::atomic::AtomicBool::new(true),
                full_grace_ms: AtomicU64::new(full::AUTO_GRACE_MS),
                version_stale: Mutex::default(),
                invoice_all: Mutex::new(None),
                invoice_write: Mutex::new(()),
                invoice_gen: AtomicU64::new(0),
                invoice_prices_queued: std::sync::atomic::AtomicBool::new(false),
                invoice_prices_run: Mutex::new(()),
                invoice_price_cars: Mutex::default(),
                place_costs_queued: std::sync::atomic::AtomicBool::new(false),
                place_costs_wanted: Mutex::default(),
                lone_charges: Mutex::default(),
                gps_fits: Mutex::default(),
                gps_fit_one: Mutex::new(()),
                gps_fit_wait: Mutex::new(std::time::Duration::from_secs(1)),
                history: Mutex::new(()),
                pending_jobs: Mutex::new(HashMap::new()),
                replay: Mutex::new(None),
                replay_expected: std::sync::atomic::AtomicBool::new(false),
                updates_look_owed: std::sync::atomic::AtomicBool::new(false),
                repairing: Mutex::new(std::collections::HashSet::new()),
                repair_audit: Mutex::new(repair::AuditList::default()),
                opts,
            }),
            view_zone: None,
        }
    }

    /// This engine answering a viewer whose own time zone (`zone`, an IANA name; an account's `time_zone`) sets the
    /// days, weeks, months and hours of day a car's answers are grouped by: the statistics' periods, the logbook's,
    /// the drives', charges' and battery's per-day figures. `None` (Automatic), or a name that is no zone: each car's
    /// own zone. Money stays in the car's or place's zone (a tariff's day is where the charging was), and what the car
    /// keeps (its records, its days of data) never changes with who looks.
    pub fn for_viewer(&self, zone: Option<&str>) -> Engine {
        Engine { inner: self.inner.clone(), view_zone: zone.filter(|z| tz::is_zone(z)).map(Arc::from) }
    }

    /// The viewer's own zone this engine answers in ([`Engine::for_viewer`]), if any.
    pub fn viewer_zone(&self) -> Option<&str> {
        self.view_zone.as_deref()
    }

    /// The zone a car's answers are grouped into days by: the viewer's own ([`Engine::for_viewer`]), else the car's
    /// (`c` as [`query`] reads it, its `time_zone` the zone it follows).
    pub(crate) fn day_zone_name(&self, c: &model::Car) -> String {
        self.view_zone.as_deref().map_or_else(|| c.time_zone.clone(), str::to_string)
    }

    /// What a cursor over days carries of the zone they are in, so one made in another viewer's zone is refused: the
    /// viewer's own zone, else nothing (each car's own, as before).
    pub(crate) fn zone_sig(&self) -> &str {
        self.view_zone.as_deref().unwrap_or("")
    }

    /// [`Engine::day_zone_name`], parsed.
    pub(crate) fn day_zone(&self, c: &model::Car) -> chrono_tz::Tz {
        tz::zone(&self.day_zone_name(c))
    }

    pub fn db(&self) -> &Db {
        &self.inner.db
    }

    /// The time zone a car made from now on starts in (a new logger's, a Tesla account's or an imported car).
    pub fn default_time_zone(&self) -> String {
        self.inner.default_zone()
    }

    /// Gives the stops' cities, regions and countries their source: the offline town list (`None`: stops have no
    /// town until one is given). Nothing is looked up online.
    pub fn set_offline_towns(&self, towns: Option<Arc<places::geocode::OfflineGeocoder>>) {
        *self.inner.towns.write().unwrap_or_else(|e| e.into_inner()) = towns;
    }

    /// The offline town list in use, if one was given ([`Engine::set_offline_towns`]).
    pub fn offline_towns(&self) -> Option<Arc<places::geocode::OfflineGeocoder>> {
        self.inner.towns.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The zone a car's days and clocks follow (`America/Chicago`), and where it comes from: the owner's, else the
    /// zone its newest position is in, else the server's default.
    pub fn car_zone(&self, c: &model::Car) -> (String, tz::ZoneSource) {
        self.inner.car_zone(c)
    }

    /// Sets the server's default time zone (a car with no zone set and no position known follows it); `false`
    /// (and nothing changed) for a name that is not an IANA zone.
    pub fn set_default_time_zone(&self, zone: &str) -> bool {
        if !tz::is_zone(zone) {
            return false;
        }
        *self.inner.default_zone.write().unwrap_or_else(|e| e.into_inner()) = zone.to_string();
        true
    }

    /// Whether imports fill the values live history lacks, server-wide (on until the server setting turns it off;
    /// a car's own `import_gap_fill` setting wins over it).
    pub fn import_gap_fill(&self) -> bool {
        self.inner.gap_fill.load(Ordering::SeqCst)
    }

    /// The order a car's live inputs win in where two cover the same time: its `source_order` setting, else the
    /// default (SMO, the Tesla API, TeslaFi, local TeslaMate).
    pub fn source_order(&self, car: model::CarId) -> model::SourceOrder {
        query::fleet::source_order_of(self, car)
    }

    /// Turns import gap filling on or off server-wide (the server setting `import_gap_fill.enabled`).
    pub fn set_import_gap_fill(&self, on: bool) {
        self.inner.gap_fill.store(on, Ordering::SeqCst);
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    /// The engine's own judge (for reading trust records: logs and their check results).
    pub fn judge(&self) -> &Judge {
        &self.inner.judge
    }

    pub fn options(&self) -> &Options {
        &self.inner.opts
    }

    /// Gives the engine the upload tokens (before [`Engine::start`]): a new CAN key whose token was made for another
    /// car's name, or on another car's page, gets that car, or one of its own, instead of the only car. The first
    /// given stays.
    pub fn set_tokens(&self, tokens: Arc<ingest::Tokens>) {
        let _ = self.inner.tokens.set(tokens);
    }

    /// The upload tokens, when given ([`Engine::set_tokens`]).
    pub fn tokens(&self) -> Option<&Arc<ingest::Tokens>> {
        self.inner.tokens.get()
    }

    /// The last contact of each car key's CAN Bridge (its last request the upload server accepted), when tokens
    /// were given: the upload server's live values when they share its contacts ([`ingest::Tokens::with_contacts`]),
    /// else what it last saved. `None`: no tokens given (pages then go by when the newest log arrived).
    pub fn contacts(&self) -> Option<&Arc<ingest::Contacts>> {
        self.tokens().map(|t| t.contacts())
    }

    /// What to give [`ingest::Judge::on_judged`]: it notes the log and returns at once.
    pub fn listener(&self) -> ingest::OnJudged {
        self.listener_of(false)
    }

    /// [`Engine::listener`] for logs stored in bulk (a CAN import): worked on behind the car's live logs.
    pub fn bulk_listener(&self) -> ingest::OnJudged {
        self.listener_of(true)
    }

    fn listener_of(&self, bulk: bool) -> ingest::OnJudged {
        let (tx, outstanding, told) = (self.inner.tx.clone(), self.inner.outstanding.clone(), self.inner.told.clone());
        let weak = Arc::downgrade(&self.inner);
        Arc::new(move |j: &ingest::Judged| {
            // the car's Now from the log at once (the fast path), whatever the car's history work waits for
            if j.record.usable() {
                live::log_told(&weak, &j.key, &j.name, j.record.arrived_ms);
            }
            // (a send fails only once the engine is gone; the next start's reconcile finds the log)
            outstanding.fetch_add(1, Ordering::SeqCst);
            // noted in the order told, before the work goes out (see `told`)
            let mut t = lock(&told);
            t.entry(j.key.clone()).or_default().push_back(j.name.clone());
            if tx.send(Work::Log { key: j.key.clone(), name: j.name.clone(), bulk }).is_err() {
                outstanding.fetch_sub(1, Ordering::SeqCst);
                if let Some(q) = t.get_mut(&j.key) {
                    q.pop_back();
                }
            }
        })
    }

    /// Every change from now on. A receiver that falls [`Options::event_capacity`] behind misses events (it is told
    /// so by `RecvError::Lagged`); the page then loads what it shows again.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    /// Marks this the engine of a server whose data moved away, before its forwarding or any page is there (it is
    /// never started, [`Engine::start`]): it writes nothing to the data folder, so nothing of its own builds a car's
    /// Now ([`Engine::seed_latest_nows`] reads none, [`Engine::send_now`] makes none) and nothing brings a car's build
    /// up to date ([`Engine::build_fresh_soon`] does nothing, a decoded day's readings are not kept).
    pub fn set_moved_away(&self) {
        self.inner.moved_away.store(true, Ordering::SeqCst);
    }

    /// [`Engine::set_moved_away`] was called.
    pub fn is_moved_away(&self) -> bool {
        self.inner.moved_away.load(Ordering::SeqCst)
    }

    /// The rebuild jobs' progress ([`Event::Job`]) from now on: a broadcast of its own, apart from
    /// [`Engine::subscribe`]'s.
    pub fn subscribe_jobs(&self) -> broadcast::Receiver<Event> {
        self.inner.job_events.subscribe()
    }

    /// Each car's newest Now sent, with its number ([`Event::Now`]'s `seq`; 0: one read from the car's store by
    /// [`Engine::seed_latest_nows`], none sent since): what a page that opens its live stream is sent at once, and what
    /// a reader that fell behind sends again. A stored Now ([`Event::stored_now_of`]), or one of the live values over
    /// it (`shown_only`: the same stored Now, the newer live values sent over it); never one sent `again` (the one
    /// before it, the same). Each was sent already: nothing here is new to the pages. Of the cars there are now (a
    /// car removed is let go as its removal is sent, and none of it is kept after), by id; and whether every car there
    /// was when the stored Nows were read has one ([`Engine::seed_latest_nows`] went through them all). Reads no
    /// store and takes no lock of the fleet: a stream's task calls it as it opens.
    pub fn latest_nows(&self) -> (Vec<(CarId, u64, Arc<query::now::NowView>)>, bool) {
        let l = lock(&self.inner.latest_now);
        let mut out: Vec<_> = l.cars.iter().map(|(c, (seq, n))| (*c, *seq, n.clone())).collect();
        out.sort_by_key(|(c, _, _)| *c);
        (out, l.seeded)
    }

    /// Whether a reading of the stored Nows runs now ([`Engine::seed_latest_nows`]): [`Engine::latest_nows`] may yet
    /// become complete (a stream that opens while it runs may wait a little for every car's Now). Look at it before
    /// [`Engine::latest_nows`]: once it says none runs, what that says of being complete is final.
    pub fn latest_nows_coming(&self) -> bool {
        self.inner.seeding.load(Ordering::SeqCst) > 0
    }

    /// Tests: a wait of `ms` before each of the start's sends of a car's stored Now (a build that takes a while).
    #[doc(hidden)]
    pub fn set_start_now_pause_for_tests(&self, ms: u64) {
        self.inner.start_now_pause_ms.store(ms, Ordering::Relaxed);
    }

    /// Tests: while `held`, each of the start's sends of a car's stored Now, once it took its car, waits before it
    /// builds it (a gate, not a time: a test sees every thread under way, then lets them go).
    #[doc(hidden)]
    pub fn hold_start_nows_for_tests(&self, held: bool) {
        self.inner.start_nows_held.store(held, Ordering::SeqCst);
    }

    /// Tests: the start's sends of the cars' stored Nows under way now (each with a car taken).
    #[doc(hidden)]
    pub fn start_nows_running_for_tests(&self) -> usize {
        self.inner.start_nows_running.load(Ordering::SeqCst)
    }

    /// Tests: the most of the start's sends of the cars' stored Nows that ran at once, and the most there may be.
    #[doc(hidden)]
    pub fn start_nows_peak_for_tests(&self) -> (usize, usize) {
        (self.inner.start_nows_peak.load(Ordering::SeqCst), lane::start_now_threads())
    }

    /// Fills in [`Engine::latest_nows`] for each car none was sent of yet: its stored Now as the Overview shows it,
    /// read from its store (blocking; a car at a time, each read waiting no longer than the live reads do). A Now sent
    /// meanwhile is never replaced. Call it once a reader of [`Engine::subscribe`] is there (a Now is made only for
    /// one, [`Engine::send_now`]). On a thread of its own that holds the engine only while it reads a car, as a
    /// writer ([`Engine::hold_writer`]: a read may load a car's table again, and that writes the car list, so a stop
    /// waits for the car read under way before the data folder may change), and ends once the engine is stopping or
    /// gone; how many cars it filled in.
    ///
    /// On a started engine it first waits (a minute at most) for the start's quick hand-off to send each car's stored
    /// Now ([`Engine::lane_hand_fresh`], which keeps them as sent, its state word's next change timed): it reads only
    /// the cars that left, never a car twice at the start. A car it fills in has the change of its state word timed as
    /// a sent Now's ([`Engine::emit`]): a car that goes to sleep later is sent asleep, its kept Now with it. A car whose
    /// read failed leaves the reading not complete (the next start reads it again).
    ///
    /// On the engine of a server whose data moved away ([`Engine::set_moved_away`]) it reads no car and is not
    /// complete: that server reads none of its cars by itself, and writes nothing to its data folder.
    pub fn seed_latest_nows(&self) -> std::io::Result<std::thread::JoinHandle<usize>> {
        /// How long the reading of the stored Nows waits for the start's quick hand-off at most.
        const SEED_WAITS_FOR_START: std::time::Duration = std::time::Duration::from_secs(60);
        let weak = Arc::downgrade(&self.inner);
        let moved = self.is_moved_away();
        let cars = if moved { Vec::new() } else { self.inner.db.car_ids().unwrap_or_default() };
        /// Counts the reading in [`Inner::seeding`] while it runs (let go after it said whether it is complete).
        struct Seeding(std::sync::Weak<Inner>);
        impl Drop for Seeding {
            fn drop(&mut self) {
                if let Some(inner) = self.0.upgrade() {
                    inner.seeding.fetch_sub(1, Ordering::SeqCst);
                }
            }
        }
        // (none on a moved-away engine: it reads no car, and no stream waits for it)
        let seeding = (!moved).then(|| {
            self.inner.seeding.fetch_add(1, Ordering::SeqCst);
            Seeding(weak.clone())
        });
        std::thread::Builder::new().name("latest-nows".into()).spawn(move || {
            // (dropped last, once the reading said whether it is complete)
            let _seeding = seeding;
            let mut n = 0;
            let mut all = !moved;
            let began = std::time::Instant::now();
            loop {
                let Some(inner) = weak.upgrade() else { return 0 };
                let e = Engine { inner, view_zone: None };
                if e.inner.fresh_sent.load(Ordering::SeqCst)
                    || lock(&e.inner.handle).is_none()
                    || e.is_stopping()
                    || began.elapsed() >= SEED_WAITS_FOR_START
                {
                    break;
                }
                drop(e);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            for car in cars {
                let Some(inner) = weak.upgrade() else {
                    all = false;
                    break;
                };
                let e = Engine { inner, view_zone: None };
                // (refused once the engine is stopping)
                let Some(held) = e.hold_writer() else {
                    all = false;
                    break;
                };
                if lock(&e.inner.latest_now).cars.contains_key(&car) {
                    continue;
                }
                let Ok(view) = query::now::shown_view_live(&e, car) else {
                    all = false;
                    continue;
                };
                // (a Now sent meanwhile is newer: it stays; a car removed meanwhile is not kept; one made before a
                // change of the integrations told since is made and sent again, [`Engine::set_up_resend`])
                let (kept, behind) = {
                    let mut l = lock(&e.inner.latest_now);
                    let removed = l.removed.contains(&car);
                    let behind = e.set_up_behind(view.set_up_epoch);
                    match l.cars.entry(car) {
                        std::collections::hash_map::Entry::Vacant(v) if !removed => {
                            v.insert((0, Arc::new(view)));
                            (true, behind)
                        }
                        _ => (false, false),
                    }
                };
                if behind {
                    e.set_up_resend(car);
                }
                if kept {
                    n += 1;
                    // (its state word's next change sends it again, as for a Now sent: still a writer, as its read
                    // of the car's spans may load the car's table)
                    e.now_again_when_it_changes(car);
                }
                drop(held);
            }
            if all && let Some(inner) = weak.upgrade() {
                lock(&inner.latest_now).seeded = true;
            }
            n
        })
    }

    /// Sends `e` as the engine sends its own (tests: a burst of events).
    #[doc(hidden)]
    pub fn emit_for_tests(&self, e: Event) {
        self.emit(e);
    }

    /// How many receivers of [`Engine::subscribe`] there are now (tests: a request waiting for new values has one).
    pub fn listeners(&self) -> usize {
        self.inner.events.receiver_count()
    }

    /// Marks `car` as being rebuilt until the answer is dropped.
    pub(crate) fn rebuilding(&self, car: CarId) -> Rebuilding {
        lock(&self.inner.now_sent).entry(car).or_default().rebuilding += 1;
        Rebuilding { e: self.clone(), car }
    }

    /// Sends the car's newest values to the live stream (worked out only while someone listens: they read the car's
    /// last 30 days of drives, imported ones included). While a rebuild of the car runs, at most once per
    /// [`Options::rebuild_now_gap_ms`]: a window finishing sooner holds it back, and the rebuild's end sends it, so
    /// the last state always arrives. Outside a rebuild every call sends.
    pub(crate) fn send_now(&self, car: CarId) {
        if self.inner.events.receiver_count() == 0 {
            return;
        }
        self.send_now_kept(car);
    }

    /// [`Engine::send_now`], made even while no one listens: kept as the car's newest Now ([`Engine::latest_nows`])
    /// for the streams that open later, its state word's next change timed as a sent one's. The start's quick hand-off
    /// sends so (the server's forwarding listens only once the web side is up), and the change of a state word timed.
    pub(crate) fn send_now_kept(&self, car: CarId) {
        // (a server whose data moved away writes nothing: no Now built, [`Engine::set_moved_away`])
        if self.is_moved_away() {
            return;
        }
        {
            let mut m = lock(&self.inner.now_sent);
            if let Some(n) = m.get_mut(&car).filter(|n| n.rebuilding > 0) {
                let now = (self.inner.opts.clock)();
                let gap = self.inner.opts.rebuild_now_gap_ms;
                if n.last_ms.is_some_and(|t| now.saturating_sub(t) < gap) {
                    n.held = true;
                    return;
                }
                n.last_ms = Some(now);
                n.held = false;
            }
        }
        self.emit_now(car);
    }

    /// The car's Now as the Overview shows it ([`query::now::shown_view`]) to the live stream: the one way a Now is
    /// sent, so a Now sent for new stored data never takes the live values back off the page.
    ///
    /// Its reads of the car's store wait no longer than the fast path's ([`live::live_reads`]): background work that
    /// sends it (an input's values kept, a rebuild's end, on one of the few background threads) never waits out long
    /// work that holds the store, nor sends a Now it made before such a wait after the newer ones the car's sending
    /// thread sent meanwhile. Where a read did not wait (what it gave before was used, or nothing), the car's sending
    /// thread sends it again ([`Engine::live_send_again_ask`]: as the same Now again, no send asked for, so MQTT
    /// does not publish it twice), and again until the store answers.
    pub(crate) fn emit_now(&self, car: CarId) {
        if live::in_live_reads() {
            // (made by a maker of a Now already: its reads wait as that one's do, and it sends again itself)
            self.emit_now_with(car, || false);
            return;
        }
        // (all its reads of the car's store within one deadline, as the car's sending thread's, the send counted
        // whole as the car's live work under way; when its state word changes next read after it)
        // (and counted as a send under way, so lanes keep to their places for while live work runs)
        let deadline = std::time::Instant::now() + live::SEND_DEADLINE;
        let waiting = self.inner.live.waiting_on_car(car);
        let active = self.inner.live.active_piece();
        let (((), kept), tails) =
            live::tails_after(|| live::live_reads_until(deadline, || self.emit_now_with(car, || false)));
        self.state_timers(tails, kept);
        drop(active);
        // (the send done: the burst may be ending, as on the fast path's own sends)
        self.inner.live.note_pieces_now();
        drop(waiting);
        if kept {
            self.live_send_again_ask(car);
        }
    }

    /// [`Engine::emit_now`], `again()` saying once the Now is made whether it is the last one sent again with nothing
    /// new ([`Event::Now`]'s `again`).
    pub(crate) fn emit_now_with(&self, car: CarId, again: impl FnOnce() -> bool) {
        if let Ok(now) = query::now::shown_view(self, car) {
            let again = again();
            self.emit(Event::Now { car, now: Arc::new(now), shown_only: false, again, seq: 0 });
        }
    }

    pub(crate) fn emit(&self, e: Event) {
        // charges rebuilt where invoiced sessions are: their matches, and so the places' invoice prices, may move
        if let Event::Rows { car, kinds, from_ms, to_ms } = &e
            && kinds.contains(&"charges")
        {
            self.invoice_rows_changed(*car, *from_ms, *to_ms);
        }
        // (a Now of the live values alone changes nothing stored: no new time its state word changes at)
        let now_of = e.stored_now_of();
        // (the Overview's live tick reads the stored Now again for its next Now of the live values)
        if let Some(car) = now_of {
            self.live_tick_forget(car);
        }
        match e {
            // (the jobs' progress on a broadcast of its own: a burst of it never makes a reader miss a Now)
            Event::Job { .. } => {
                let _ = self.inner.job_events.send(e);
            }
            Event::Now { car, now, shown_only, again, .. } => {
                // numbered, kept and sent under one lock: the numbers go out in order, and the newest Now kept is the
                // newest sent (one sent `again` is the one before it: that one stays, with its number)
                let mut l = lock(&self.inner.latest_now);
                l.seq += 1;
                let seq = l.seq;
                if !again && !l.removed.contains(&car) {
                    l.cars.insert(car, (seq, now.clone()));
                }
                // (made with the integrations' word from before a change told since, and sent after that change's
                // resend: its Live inputs may list an input removed, or miss one added; made and sent again)
                let behind = !l.removed.contains(&car) && self.set_up_behind(now.set_up_epoch);
                let _ = self.inner.events.send(Event::Now { car, now, shown_only, again, seq });
                drop(l);
                if behind {
                    self.set_up_resend(car);
                }
            }
            Event::Fleet { car, change: "removed", .. } => {
                let mut l = lock(&self.inner.latest_now);
                l.cars.remove(&car);
                l.removed.insert(car);
                drop(l);
                let _ = self.inner.events.send(e);
            }
            Event::Fleet { car, change: "added", .. } => {
                lock(&self.inner.latest_now).removed.remove(&car);
                let _ = self.inner.events.send(e);
            }
            e => {
                let _ = self.inner.events.send(e);
            }
        }
        // (after the Now is sent; within a send of the fast path once it is done, [`live::tails_after`]: its read of
        // the car's spans never in the send's deadline, time or waits)
        if let Some(car) = now_of
            && !live::defer_tail(car)
        {
            live::without_deadline(|| self.now_again_when_it_changes(car));
        }
    }

    /// The car's state word changes later with no new data ([`query::now::state_changes_at`]: a quiet minute
    /// becomes a sleep, a last sign of charging runs out), or a mark of age turns: its Now is sent
    /// once more then, as a sleeping car sends nothing that would. One timer per car and time.
    fn now_again_when_it_changes(&self, car: CarId) {
        let Ok(handle) = self.handle() else { return };
        let Some(due) = query::now::state_changes(self, car) else { return };
        if lock(&self.inner.now_due).insert(car, due) == Some(due) {
            return;
        }
        let e = self.clone();
        handle.spawn(async move {
            // (a little past it: the word changes at `due`, not before)
            let wait = due.saturating_sub(now_ms()).saturating_add(50);
            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
            {
                let mut m = lock(&e.inner.now_due);
                if m.get(&car) != Some(&due) {
                    // a newer timer took its place
                    return;
                }
                m.remove(&car);
            }
            // (made even with no one listening: the Now kept for the streams that open is the car's as it is now)
            e.send_now_kept(car);
        });
    }

    /// Starts the background work on the current tokio runtime: carries on with what a restart left (pending logs,
    /// dirty windows, rebuilds under way), then compares every car's logs with what was recorded, then works on logs
    /// as they are told. Calling it again does nothing.
    pub fn start(&self) -> Result<()> {
        // the runtime first: taking the receiver and then failing would leave every later start a no-op
        let handle = tokio::runtime::Handle::try_current().map_err(|_| Error::NotStarted)?;
        let Some(rx) = lock(&self.inner.rx).take() else { return Ok(()) };
        // the lists' records of every car read into memory, before the lanes start
        digest::seed_soon(self);
        *lock(&self.inner.handle) = Some(handle.clone());
        let engine = self.clone();
        handle.spawn(async move { engine.run(rx).await });
        // the cars whose history was made with another decoding: held for a full rebuild, not redone in place
        self.check_versions();
        // the made-up whole VINs earlier local TeslaMate catch-ups marked cars with
        if let Err(e) = self.drop_made_up_vin_tags() {
            tracing::warn!("removing made-up VIN marks: {e}");
        }
        self.send(Work::Reconcile { car: None });
        // the bad records an older server stored of Tesla's stream, once per car
        self.send(Work::StreamCheck);
        // the updates the TeslaFi files imported before told of, once per car
        self.send(Work::UpdatesLook);
        // the places' prices from invoices, as the sessions and charges kept now give them
        self.invoice_prices_soon();
        // and past charges without a cost, imported ones too, their place's price
        self.place_costs_soon();
        // a full rebuild a restart cut off carries on
        self.full_resume();
        // and a re-dating of stored data, and what follows one done
        self.rezone_resume();
        self.rezone_tell_owed();
        // the days' pack readings, worked out once idle (and again now and then)
        handle.spawn(query::pack_logs::passes(self.clone()));
        // the runtime's blocking threads, watched: a task that waits long for one is told of
        handle.spawn(pool_watch());
        // the memory the db's opened days may take, looked at though nobody reads
        handle.spawn(cache_watch(Arc::downgrade(&self.inner)));
        Ok(())
    }

    pub(crate) fn send(&self, w: Work) {
        self.inner.outstanding.fetch_add(1, Ordering::SeqCst);
        if self.inner.tx.send(w).is_err() {
            self.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Runs `f` on a thread of its own below the server's other threads (nice [`BACKGROUND_NICE`]): the decoding,
    /// rebuilds and full rebuilds still take every core nothing else wants, but checking an upload or answering a
    /// page goes first. On the blocking threads of `rt` should a thread not start.
    ///
    /// The thread may write the db or the data folder: it holds `writer` ([`Engine::writer`], taken before, `None`
    /// once the engine is stopping, so none starts then) for its whole life, given back once `f` returned (or
    /// panicked), and a stop waits for it ([`Engine::stop_writers`]). `f` ends at its next safe step once the engine
    /// is stopping ([`Engine::is_stopping`]), leaving what it did not do marked for the next start.
    pub(crate) fn background(
        rt: &tokio::runtime::Handle,
        name: &str,
        writer: Writer,
        f: impl FnOnce() + Send + 'static,
    ) {
        Engine::background_thread(rt, name, move || {
            // (given back last, once all of `f` is dropped)
            let _writer = writer;
            f();
        });
    }

    /// [`Engine::background`] for a thread that never writes the db or the data folder by itself (a wait, after which
    /// it sends work that takes its own [`Writer`]): not counted, and a stop does not wait for it.
    pub(crate) fn background_no_writes(rt: &tokio::runtime::Handle, name: &str, f: impl FnOnce() + Send + 'static) {
        Engine::background_thread(rt, name, f);
    }

    fn background_thread(rt: &tokio::runtime::Handle, name: &str, f: impl FnOnce() + Send + 'static) {
        let job = Arc::new(Mutex::new(Some(f)));
        let mine = job.clone();
        let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
            #[cfg(unix)]
            let _ = rustix::process::nice(BACKGROUND_NICE);
            if let Some(f) = lock(&mine).take() {
                f();
            }
        });
        if spawned.is_err()
            && let Some(f) = lock(&job).take()
        {
            drop(rt.spawn_blocking(f));
        }
    }

    /// A place for a thread of the engine's own that writes the data folder by itself (the pack's day readings worked
    /// out ahead, the long periods'): `None` once the engine is stopping, so none starts then. The thread holds it
    /// while it runs and ends at its next step once the engine is stopping; [`Engine::stop_writers`] waits for it.
    pub(crate) fn writer(&self) -> Option<Writer> {
        let mut n = lock(&self.inner.writers.running);
        // (looked at under the lock a stop waits on: a thread counted before the stop looked is waited for, one after
        // it sees the engine stopping)
        if self.is_stopping() {
            return None;
        }
        *n += 1;
        Some(Writer(self.inner.clone()))
    }

    /// A writer for a short write that work holding one asks for once the engine is stopping (the mark of a whole
    /// rebuild that can no longer start): `Some` only while a writer is still held (the caller's own, or another the
    /// stop still waits for), and the stop then waits for this one too. Once the stop's wait for the writers ended
    /// (none held), `None`: a caller that holds none writes nothing after the stop ([`Engine::stop_writers`]).
    pub(crate) fn writer_while_held(&self) -> Option<Writer> {
        let mut n = lock(&self.inner.writers.running);
        // (looked at under the lock the stop waits on: while one is counted the stop has not ended its wait)
        if *n == 0 {
            return None;
        }
        *n += 1;
        Some(Writer(self.inner.clone()))
    }

    /// A safe step of work that writes the data folder by itself: an error ([`STOPPED_HERE`]) once the engine is
    /// stopping, so the work ends there, what it did not do left marked for the next start.
    pub(crate) fn stop_point(&self) -> Result<()> {
        if self.is_stopping() {
            return Err(Error::Other(STOPPED_HERE.into()));
        }
        Ok(())
    }

    /// Whether `err` is work ended at a safe step because the engine is stopping ([`Engine::stop_point`]): not a
    /// failure, the rest is done at the next start.
    pub(crate) fn stopped_here(err: &Error) -> bool {
        matches!(err, Error::Other(s) if s == STOPPED_HERE || s == pipeline::STOPPING_LOGS)
    }

    /// Tells the engine it is stopping ([`Engine::stopping`]) and waits up to `wait` for the threads of its own that
    /// write the data folder by themselves to end (each at its next step: a day's reading, a car's long periods):
    /// whether they all ended. The runtime's shutdown neither waits for them nor stops them, and the data folder may
    /// change once the engine has stopped (an import switched to, a move, a restart in the same process).
    pub fn stop_writers(&self, wait: std::time::Duration) -> bool {
        let n = self.stop_writers_quietly(wait);
        if n > 0 {
            tracing::warn!("{n} of the engine's background threads still ran {wait:?} after it stopped");
            return false;
        }
        true
    }

    /// [`Engine::stop_writers`] saying nothing in the log (a caller waiting in short steps says it once): how many of
    /// those threads still ran after `wait`.
    pub fn stop_writers_quietly(&self, wait: std::time::Duration) -> usize {
        self.stopping();
        let n = lock(&self.inner.writers.running);
        let (n, _) = self
            .inner
            .writers
            .gone
            .wait_timeout_while(n, wait, |n| *n > 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *n
    }

    /// A place of work outside the engine that writes the db or the data folder (a web request, a repair, an input's
    /// write), held until dropped: a stop waits for it ([`Engine::stop_writers`]), before the data folder may change.
    /// `None` once the engine is stopping: the work is refused then, not run. Hold it only for the work itself, never
    /// while waiting for something the stop holds; the work ends soon (a request), or at its next step once the engine
    /// is stopping ([`Engine::is_stopping`]).
    pub fn hold_writer(&self) -> Option<HeldWriter> {
        self.writer().map(|w| HeldWriter { _writer: w })
    }

    /// How many of the engine's own threads that write the data folder by themselves run now (tests).
    #[doc(hidden)]
    pub fn writers_running(&self) -> usize {
        *lock(&self.inner.writers.running)
    }

    /// Whether the runtime's blocking threads answer a task within [`POOL_WAIT`] now (tests: that work held them
    /// meanwhile).
    #[doc(hidden)]
    pub fn pool_answers(&self) -> bool {
        let Ok(rt) = self.handle() else { return false };
        let (tx, rx) = std::sync::mpsc::channel();
        drop(rt.spawn_blocking(move || {
            let _ = tx.send(());
        }));
        rx.recv_timeout(POOL_WAIT).is_ok()
    }

    pub(crate) fn handle(&self) -> Result<tokio::runtime::Handle> {
        lock(&self.inner.handle).clone().ok_or(Error::NotStarted)
    }

    /// Queues a comparison of a car's (or every car's) logs with what was recorded: logs not worked on, or worked on
    /// with older rules or another DBC set, are worked on again.
    pub fn reconcile(&self, car: Option<CarId>) {
        self.send(Work::Reconcile { car });
    }

    /// Takes the work sent, in order. A log of a car the fleet knows goes straight to its car's lane ([`lane`]),
    /// holding no worker's place; the rest waits for one of the shared workers ([`Options::workers`]) on a queue of
    /// its own, so a log never waits behind work that waits for a worker. The logs of a key no car claims yet go to
    /// one worker, the first of them: the rest wait behind it ([`Inner::key_wait`]), and it hands them all to the
    /// car's lane in the order told once it found or made the car, so they are never worked on out of order.
    async fn run(self, mut rx: mpsc::UnboundedReceiver<Work>) {
        let (wtx, wrx) = mpsc::unbounded_channel::<Work>();
        tokio::spawn(self.clone().run_workers(wrx));
        while let Some(w) = rx.recv().await {
            let w = match w {
                Work::Log { key, name, bulk } => {
                    // (a key whose car a worker is finding: behind the logs told before it; only this loop adds a
                    // key here, and the worker takes it off once it handed them all on)
                    if let Some(q) = lock(&self.inner.key_wait).get_mut(&key) {
                        q.push((name, bulk));
                        continue;
                    }
                    match self.inner.db.car_for_key(&key) {
                        Ok(Some(car)) => {
                            self.lane_push(car, key, name, bulk);
                            continue;
                        }
                        // (a key no car claims yet: a worker finds or makes its car, then hands it to the car's lane)
                        _ => {
                            lock(&self.inner.key_wait).insert(key.clone(), Vec::new());
                            Work::Log { key, name, bulk }
                        }
                    }
                }
                w => w,
            };
            if wtx.send(w).is_err() {
                break;
            }
        }
    }

    /// The work that takes a shared worker, in the order it came.
    async fn run_workers(self, mut rx: mpsc::UnboundedReceiver<Work>) {
        let permits = Arc::new(tokio::sync::Semaphore::new(self.inner.opts.workers.max(1)));
        while let Some(w) = rx.recv().await {
            let Ok(permit) = permits.clone().acquire_owned().await else { break };
            // (the work may write the data folder by itself: none starts once the engine is stopping, and a stop waits
            // for one under way, [`Engine::stop_writers`]; what is let go so is the next start's, whose look at every
            // car and key does it again)
            let Some(writer) = self.writer() else {
                self.let_go(&w);
                continue;
            };
            let e = self.clone();
            self.inner.counters.queued.fetch_add(1, Ordering::Relaxed);
            let rt = tokio::runtime::Handle::current();
            Engine::background(&rt, "engine-work", writer, move || {
                let _working = WorkingGuard::new(&e, &w);
                // (a log handed to its car's lane is counted done by the lane)
                let mut handed = false;
                // (the engine stopping stops a decoding of a stored log under way)
                let r = query::decoding::with_cancel(e.inner.stopping.clone(), || match w {
                    Work::Log { key, name, bulk } => e.work_log(&key, &name, bulk).map(|h| handed = h),
                    Work::Reconcile { car } => e.work_reconcile(car),
                    Work::ApiData { car, .. } => e.work_api_data(car),
                    Work::ApiMeta { input, car } => e.work_api_meta(input, car),
                    Work::ApiBuild { car } => e.work_api_build(car),
                    Work::OffCan { input, car } => e.work_off_can(input, car),
                    Work::InvoicePrices => invoice_prices::run(&e),
                    Work::PlaceCosts => place_costs::run(&e).map(|_| ()),
                    Work::StreamCheck => e.work_stream_check(),
                    Work::UpdatesLook => offers::fill_from_uploads(&e),
                });
                if let Err(err) = r {
                    e.failed(&err);
                }
                e.inner.counters.queued.fetch_sub(1, Ordering::Relaxed);
                if !handed {
                    e.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
                }
                drop(permit);
            });
        }
    }

    /// Work sent and not started because the engine is stopping, let go (counted done). A log of a key no car claimed
    /// lets go the key's logs that waited behind it too ([`Inner::key_wait`]): all are in the store and the judge's
    /// book, and the next start's look at every key and car ([`Work::Reconcile`]) works on them.
    fn let_go(&self, w: &Work) {
        let mut n = 1;
        if let Work::Log { key, .. } = w
            && let Some(rest) = lock(&self.inner.key_wait).remove(key)
        {
            n += rest.len() as u64;
        }
        self.inner.outstanding.fetch_sub(n, Ordering::SeqCst);
    }

    pub(crate) fn failed(&self, err: &Error) {
        // (work ended at a safe step by the stop is no failure: the next start does the rest)
        if Engine::stopped_here(err) {
            tracing::debug!("background work: {err}");
            return;
        }
        self.inner.counters.failures.fetch_add(1, Ordering::Relaxed);
        tracing::warn!("background decoding: {err}");
        *lock(&self.inner.last_error) = Some(err.to_string());
    }

    /// The lock that keeps one car's work one at a time.
    pub(crate) fn car_lock(&self, car: CarId) -> Arc<Mutex<()>> {
        lock(&self.inner.car_locks).entry(car).or_default().clone()
    }

    /// The car's lock taken for live work: counted while it waits, so that a long job of the car, which takes the
    /// lock again right after it lets it go (the lock is not fair), lets it in between its steps
    /// ([`Engine::let_live_in`]) instead of keeping it waiting to the job's end.
    pub(crate) fn lock_live<'a>(&self, car: CarId, l: &'a Mutex<()>) -> std::sync::MutexGuard<'a, ()> {
        let w = lock(&self.inner.car_waiting).entry(car).or_default().clone();
        w.lock(l)
    }

    /// [`Engine::lock_live`] naming what holds the car once it has it ([`Engine::held_by`]), until the hold goes.
    pub(crate) fn lock_live_named<'a>(&self, car: CarId, l: &'a Mutex<()>, what: &str) -> NamedHold<'a> {
        let guard = self.lock_live(car, l);
        NamedHold { _by: self.held_by(car, what), _guard: guard }
    }

    /// [`Engine::lock_live`] taken by trying it, `waiting` called every few milliseconds while it waits (`false`
    /// from it gives up: `None`).
    pub(crate) fn lock_live_with<'a>(
        &self,
        car: CarId,
        l: &'a Mutex<()>,
        waiting: impl FnMut() -> bool,
    ) -> Option<std::sync::MutexGuard<'a, ()>> {
        let w = lock(&self.inner.car_waiting).entry(car).or_default().clone();
        w.try_lock(l, waiting)
    }

    /// Between two steps of a long job of the car (its lock let go): waits until the live work that waited for the
    /// lock then has had it, so it goes first (not for work that comes meanwhile: a backlog of logs would keep the
    /// job waiting). [`LET_IN_SAFETY`] is a safety limit only: live work that has not had the lock by then is logged
    /// and the job goes on.
    pub(crate) fn let_live_in(&self, car: CarId) {
        let Some(w) = lock(&self.inner.car_waiting).get(&car).cloned() else { return };
        if !w.let_in(LET_IN_SAFETY) {
            tracing::warn!(
                "car {car}: the live work waiting for the car did not have it within {} s; the long work goes on",
                LET_IN_SAFETY.as_secs()
            );
        }
    }

    /// Whether other work waits for the car's lock as live work does ([`Engine::lock_live`]: an input's new data, a
    /// full rebuild's copy or switch): the car's lane, which takes the lock again and again while it has logs, lets it
    /// go then and lets them in first ([`Engine::let_live_in`]).
    pub(crate) fn live_waiting(&self, car: CarId) -> bool {
        lock(&self.inner.car_waiting).get(&car).is_some_and(|w| w.waiting.load(Ordering::SeqCst) > 0)
    }

    /// The car's lock taken by long work that steps aside for live work ([`CarHold::should_yield`]), naming what
    /// holds it ([`Engine::held_by`]).
    pub(crate) fn car_hold<'a>(&self, car: CarId, l: &'a Mutex<()>, what: &str) -> CarHold<'a> {
        let wait = lock(&self.inner.car_waiting).entry(car).or_default().clone();
        let held = lock(l);
        CarHold { by: self.held_by(car, what), _held: held, wait, since: std::time::Instant::now() }
    }

    /// [`Engine::car_hold`] taken as live work takes the lock ([`Engine::lock_live`]): a long job of the car lets it in
    /// between its steps.
    pub(crate) fn car_hold_live<'a>(&self, car: CarId, l: &'a Mutex<()>, what: &str) -> CarHold<'a> {
        let wait = lock(&self.inner.car_waiting).entry(car).or_default().clone();
        let held = wait.lock(l);
        CarHold { by: self.held_by(car, what), _held: held, wait, since: std::time::Instant::now() }
    }

    /// Work sent and not finished (logs and comparisons).
    pub fn queued(&self) -> u64 {
        self.inner.outstanding.load(Ordering::SeqCst)
    }

    pub fn stats(&self) -> EngineStats {
        let c = &self.inner.counters;
        EngineStats {
            logs_decoded: c.decoded.load(Ordering::Relaxed),
            logs_left_out: c.left_out.load(Ordering::Relaxed),
            windows_rebuilt: c.windows.load(Ordering::Relaxed),
            queued: c.queued.load(Ordering::Relaxed),
            failures: c.failures.load(Ordering::Relaxed),
            decode_ms_total: c.decode_ms.load(Ordering::Relaxed),
            rebuild_ms_total: c.rebuild_ms.load(Ordering::Relaxed),
            read_us_total: c.read_us.load(Ordering::Relaxed),
            samples_us_total: c.samples_us.load(Ordering::Relaxed),
            now_us_total: c.now_us.load(Ordering::Relaxed),
            logs_read_ahead: c.read_ahead.load(Ordering::Relaxed),
            window_parts_us: std::array::from_fn(|i| c.window_parts[i].load(Ordering::Relaxed)),
            windows_bounded_near: c.bounded_near.load(Ordering::Relaxed),
            gps_fixes_dropped: c.gps_fixes_dropped.load(Ordering::Relaxed),
            last_error: lock(&self.inner.last_error).clone(),
        }
    }

    /// [`Self::stats`] with the counters of the full rebuild's decoding under way added (it runs on an engine of its
    /// own, over the shadow): what the logs being worked on took, stage by stage (the rebuild speed).
    pub fn work_stats(&self) -> EngineStats {
        let mut s = self.stats();
        let shadow = lock(&self.inner.full).shadow.clone();
        if let Some(se) = shadow {
            let t = se.stats();
            s.logs_decoded += t.logs_decoded;
            s.logs_left_out += t.logs_left_out;
            s.windows_rebuilt += t.windows_rebuilt;
            s.decode_ms_total += t.decode_ms_total;
            s.rebuild_ms_total += t.rebuild_ms_total;
            s.read_us_total += t.read_us_total;
            s.samples_us_total += t.samples_us_total;
            s.now_us_total += t.now_us_total;
            s.logs_read_ahead += t.logs_read_ahead;
            s.windows_bounded_near += t.windows_bounded_near;
            for (a, b) in s.window_parts_us.iter_mut().zip(t.window_parts_us) {
                *a += b;
            }
        }
        s
    }

    /// Waits until no work is queued or under way (tests, and a command that wants the history up to date).
    pub async fn idle(&self) {
        while self.inner.outstanding.load(Ordering::SeqCst) > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Live work waiting for a car's lock ([`Engine::lock_live`]): how many wait, and how many have had it.
#[derive(Default)]
pub(crate) struct LiveWait {
    waiting: AtomicUsize,
    taken: AtomicU64,
    /// Of those taken, the ones that found the lock held, and how long they waited in all (µs); the steps of long
    /// work that waited for live work to have it ([`LiveWait::let_in`]), and how long in all (µs)
    /// ([`Engine::car_lock_waits_for_tests`]).
    waited: AtomicU64,
    wait_us: AtomicU64,
    let_ins: AtomicU64,
    let_in_us: AtomicU64,
}

/// µs since `t`.
fn us_since(t: std::time::Instant) -> u64 {
    u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX)
}

impl LiveWait {
    fn lock<'a>(&self, l: &'a Mutex<()>) -> std::sync::MutexGuard<'a, ()> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let held = match l.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let began = std::time::Instant::now();
                let g = lock(l);
                self.waited.fetch_add(1, Ordering::Relaxed);
                self.wait_us.fetch_add(us_since(began), Ordering::Relaxed);
                g
            }
        };
        self.taken.fetch_add(1, Ordering::SeqCst);
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        held
    }

    /// [`LiveWait::lock`] by trying it every 2 ms, `waiting` called between tries (`false` gives up).
    fn try_lock<'a>(
        &self,
        l: &'a Mutex<()>,
        mut waiting: impl FnMut() -> bool,
    ) -> Option<std::sync::MutexGuard<'a, ()>> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let began = std::time::Instant::now();
        let mut tries = 0u32;
        let held = loop {
            match l.try_lock() {
                Ok(g) => break Some(g),
                Err(std::sync::TryLockError::Poisoned(p)) => break Some(p.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => {
                    tries += 1;
                    if !waiting() {
                        break None;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        };
        if tries > 0 {
            self.waited.fetch_add(1, Ordering::Relaxed);
            self.wait_us.fetch_add(us_since(began), Ordering::Relaxed);
        }
        // (one that gave up counts as had it: a job waiting for it to have the lock goes on)
        self.taken.fetch_add(1, Ordering::SeqCst);
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        held
    }

    /// Waits until those waiting now have had the lock (at most `cap`); whether they all had it.
    fn let_in(&self, cap: std::time::Duration) -> bool {
        let target = self.taken.load(Ordering::SeqCst) + self.waiting.load(Ordering::SeqCst) as u64;
        let began = std::time::Instant::now();
        let until = began + cap;
        if self.taken.load(Ordering::SeqCst) < target {
            self.let_ins.fetch_add(1, Ordering::Relaxed);
        }
        while self.taken.load(Ordering::SeqCst) < target {
            if std::time::Instant::now() >= until {
                self.let_in_us.fetch_add(us_since(began), Ordering::Relaxed);
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.let_in_us.fetch_add(us_since(began), Ordering::Relaxed);
        true
    }
}

/// How a car's lock was waited for ([`Engine::car_lock_waits_for_tests`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CarLockWaits {
    /// Takings of the lock as live work (an input's data, a lane's turn, a full rebuild's copy or switch).
    pub taken: u64,
    /// Of those, the ones that found it held, and how long they waited in all (ms).
    pub waited: u64,
    pub wait_ms: u64,
    /// Steps of long work that waited for the live work waiting then to have the lock, and how long in all (ms).
    pub let_ins: u64,
    pub let_in_ms: u64,
}

/// How long long work holds a car's lock at most while live work could want it ([`CarHold::should_yield`]): new
/// data never waits much longer than this for a car, whatever rebuild runs.
pub(crate) const LOCK_BUDGET: std::time::Duration = std::time::Duration::from_millis(250);

/// The most a step of long work waits for the live work that was waiting when it let the car go
/// ([`Engine::let_live_in`]): a safety limit, never reached in normal work (reaching it is logged).
pub(crate) const LET_IN_SAFETY: std::time::Duration = std::time::Duration::from_secs(30);

/// A car's lock held by long work ([`Engine::car_hold`]): it says when to step aside so the live work waiting for the
/// car goes first, and names what holds the car while it lives.
pub(crate) struct CarHold<'a> {
    _held: std::sync::MutexGuard<'a, ()>,
    by: HeldBy,
    wait: Arc<LiveWait>,
    since: std::time::Instant,
}

impl CarHold<'_> {
    /// Says what holds the car now (the holder's next piece of work), in place of what it said.
    pub(crate) fn name(&self, what: &str) {
        let mut h = lock(&self.by.e.inner.car_holder);
        if let Some(x) = h.get_mut(&self.by.car).filter(|x| x.2 == self.by.token) {
            x.0 = what.to_string();
        }
    }

    /// Whether the holder lets go now (then [`Engine::let_live_in`], then takes the lock again): live work waits for
    /// the car, or the hold has lasted [`LOCK_BUDGET`].
    pub(crate) fn should_yield(&self) -> bool {
        self.wait.waiting.load(Ordering::SeqCst) > 0 || self.since.elapsed() >= LOCK_BUDGET
    }
}

/// A work item running now ([`Inner::working`]).
#[derive(Debug, Clone)]
pub(crate) struct Working {
    pub(crate) what: String,
    pub(crate) car: Option<CarId>,
    pub(crate) since_ms: u64,
    /// When it was last logged as running long.
    pub(crate) logged_ms: u64,
}

/// A work item noted as running for as long as this lives (its thread's end, a panic too, takes it out).
pub(crate) struct WorkingGuard {
    e: Engine,
    id: u64,
}

impl WorkingGuard {
    /// Work of its own (not a [`Work`] item, such as a car's lane of new logs), noted as `what`.
    pub(crate) fn named(e: &Engine, what: String, car: Option<CarId>) -> Self {
        let id = e.inner.next_working.fetch_add(1, Ordering::SeqCst);
        let now = now_ms();
        lock(&e.inner.working).insert(id, Working { what, car, since_ms: now, logged_ms: now });
        WorkingGuard { e: e.clone(), id }
    }

    fn new(e: &Engine, w: &Work) -> Self {
        let (what, car) = match w {
            Work::Log { name, .. } => (format!("the log {name}"), None),
            Work::Reconcile { car } => ("the comparison of the stored logs with the records".to_string(), *car),
            Work::ApiData { input, car, .. } => (format!("{input:?}'s new data"), Some(*car)),
            Work::ApiMeta { input, car, .. } => (format!("{input:?}'s values"), Some(*car)),
            Work::ApiBuild { car } => ("the stored API data built into the timeline".to_string(), Some(*car)),
            Work::OffCan { input, car, .. } => (format!("{input:?}'s readings"), Some(*car)),
            Work::InvoicePrices => ("the places' prices from invoices".to_string(), None),
            Work::PlaceCosts => ("the costs of past charges at their places' prices".to_string(), None),
            Work::StreamCheck => ("the stored records of Tesla's stream checked".to_string(), None),
            Work::UpdatesLook => ("the updates the imports' files told of".to_string(), None),
        };
        let id = e.inner.next_working.fetch_add(1, Ordering::SeqCst);
        let now = now_ms();
        lock(&e.inner.working).insert(id, Working { what, car, since_ms: now, logged_ms: now });
        WorkingGuard { e: e.clone(), id }
    }
}

impl Drop for WorkingGuard {
    fn drop(&mut self) {
        lock(&self.e.inner.working).remove(&self.id);
    }
}

/// A time things have run, in words to the second: "3 min 12 s", "45 s".
pub(crate) fn long_for(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 { format!("{s} s") } else { format!("{} min {} s", s / 60, s % 60) }
}

/// A car's clearing gate held ([`Engine::hold_clear_gate`], [`Engine::try_clear_gate`]). A look at the car asked for
/// meanwhile left the car to its holder ([`Inner::clear_owed`]): as the gate goes, that look is asked for again,
/// unless the holder said it looks at the car afresh once the gate is let go ([`Clearing::then_look`]), reading the
/// car then, so it does what the look left to it would have. A holder that ends otherwise (an error, a panic, the
/// car switched by a full rebuild) never loses the look.
pub(crate) struct Clearing<'g> {
    e: Engine,
    car: CarId,
    held: Option<std::sync::MutexGuard<'g, ()>>,
    looks: bool,
}

impl Clearing<'_> {
    /// Lets the gate go, its holder about to look at the car afresh: a look owed is that one. Returns whether a look
    /// was owed: the holder asks for it again ([`Engine::reconcile`]) should its own look fail.
    #[must_use]
    pub(crate) fn then_look(mut self) -> bool {
        self.looks = true;
        self.let_go()
    }

    /// Lets the gate go; whether a look was owed (no longer: the caller asks for it, or looks itself).
    fn let_go(&mut self) -> bool {
        let mut owed = lock(&self.e.inner.clear_owed);
        drop(self.held.take());
        owed.remove(&self.car)
    }
}

impl Drop for Clearing<'_> {
    fn drop(&mut self) {
        // (let go already by `then_look`: nothing owed since, the gate free)
        if self.held.is_none() {
            return;
        }
        if self.let_go() && !self.looks {
            self.e.reconcile(Some(self.car));
        }
    }
}

std::thread_local! {
    /// The data (ms from a window's start to its end or the car's newest data) of every window built on this thread
    /// so far ([`Engine::build_window`]): what one hold of a car built is told from it ([`HeldBy`]; tests).
    pub(crate) static WINDOW_DATA_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Says what holds a car's lock while it lives ([`Engine::held_by`]).
pub(crate) struct HeldBy {
    e: Engine,
    car: CarId,
    token: u64,
    /// This thread's [`WINDOW_DATA_MS`] when the hold began.
    data_from: u64,
}

impl Drop for HeldBy {
    fn drop(&mut self) {
        let gone = {
            let mut h = lock(&self.e.inner.car_holder);
            if h.get(&self.car).is_some_and(|x| x.2 == self.token) { h.remove(&self.car) } else { None }
        };
        // (the longest hold kept for tests: [`Engine::longest_hold_for_tests`]; and the data its builds of windows
        // held: [`Engine::window_data_held_for_tests`])
        if let Some((what, since_ms, _)) = gone {
            let data = WINDOW_DATA_MS.with(std::cell::Cell::get).saturating_sub(self.data_from);
            if data > 0
                && let Some(v) = lock(&self.e.inner.window_data_held).as_mut()
            {
                v.push((self.car, what.clone(), data));
            }
            let held = now_ms().saturating_sub(since_ms);
            let mut l = lock(&self.e.inner.longest_holds);
            if l.get(&self.car).is_none_or(|(ms, _)| *ms < held) {
                l.insert(self.car, (held, what));
            }
        }
    }
}

/// A car's lock held for live work and named ([`Engine::lock_live_named`]). The name goes before the lock does
/// (fields drop in the order they are declared): `held_by` never names a holder that let the car go, and the hold's
/// length is always counted as this holder's, never lost to the next holder's name.
pub(crate) struct NamedHold<'a> {
    _by: HeldBy,
    _guard: std::sync::MutexGuard<'a, ()>,
}

impl Engine {
    /// Notes that `what` holds `car`'s lock (taken just before) until the returned guard goes: a full rebuild waiting
    /// for the car names it.
    pub(crate) fn held_by(&self, car: CarId, what: &str) -> HeldBy {
        let token = self.inner.next_working.fetch_add(1, Ordering::SeqCst);
        lock(&self.inner.car_holder).insert(car, (what.to_string(), now_ms(), token));
        HeldBy { e: self.clone(), car, token, data_from: WINDOW_DATA_MS.with(std::cell::Cell::get) }
    }

    /// Keeps, for each hold of a car by a holder that says so ([`Engine::held_by`]) from now on, how much data the
    /// windows it built held (`true`), or stops (tests: a hold that builds a long window whole, measured by the data it
    /// builds, not by the time it takes on a loaded machine).
    #[doc(hidden)]
    pub fn window_data_keep_for_tests(&self, keep: bool) {
        *lock(&self.inner.window_data_held) = keep.then(Vec::new);
    }

    /// The holds of `car` that built windows since the last call (kept from [`Engine::window_data_keep_for_tests`]):
    /// what held the car, and the data the windows it built under that one hold held, ms (from each window's start
    /// to its end or the car's newest data, summed) (tests).
    #[doc(hidden)]
    pub fn window_data_held_for_tests(&self, car: CarId) -> Vec<(String, u64)> {
        let mut g = lock(&self.inner.window_data_held);
        let Some(v) = g.as_mut() else { return Vec::new() };
        let out = v.iter().filter(|x| x.0 == car).map(|x| (x.1.clone(), x.2)).collect();
        v.retain(|x| x.0 != car);
        out
    }

    /// Makes each noted span rebuilt take `ms` longer, the car held (tests: a long build of stored API data).
    #[doc(hidden)]
    pub fn noted_spans_pause_for_tests(&self, ms: u64) {
        self.inner.noted_pause_ms.store(ms, Ordering::SeqCst);
    }

    /// Makes a turn of a car's lane over its noted windows last up to `ms` rather than [`LOCK_BUDGET`] (`0`: back to
    /// [`LOCK_BUDGET`]) (tests: a turn's work counted whatever the load of the machine).
    #[doc(hidden)]
    pub fn lane_budget_for_tests(&self, ms: u64) {
        self.inner.lane_budget_ms.store(ms, Ordering::SeqCst);
    }

    /// The turns `car`'s lane took over its noted windows since the last call (tests).
    #[doc(hidden)]
    pub fn lane_turns_for_tests(&self, car: CarId) -> u64 {
        lock(&self.inner.lane_turns).remove(&car).unwrap_or(0)
    }

    /// How `car`'s lock was waited for as live work, since the engine started (tests: what long work's holds cost).
    #[doc(hidden)]
    pub fn car_lock_waits_for_tests(&self, car: CarId) -> CarLockWaits {
        let Some(w) = lock(&self.inner.car_waiting).get(&car).cloned() else { return CarLockWaits::default() };
        CarLockWaits {
            taken: w.taken.load(Ordering::SeqCst),
            waited: w.waited.load(Ordering::Relaxed),
            wait_ms: w.wait_us.load(Ordering::Relaxed) / 1000,
            let_ins: w.let_ins.load(Ordering::Relaxed),
            let_in_ms: w.let_in_us.load(Ordering::Relaxed) / 1000,
        }
    }

    /// The longest `car`'s lock was held by a holder that names itself ([`Engine::held_by`]) since the last call, and
    /// by what (tests: a hold that keeps live work waiting).
    #[doc(hidden)]
    pub fn longest_hold_for_tests(&self, car: CarId) -> Option<(u64, String)> {
        lock(&self.inner.longest_holds).remove(&car)
    }

    /// Builds each noted window whole instead of in slices, as [`Options::noted_slice_ms`] `0` does, on an engine
    /// running (tests: the history the slices must give).
    #[doc(hidden)]
    pub fn noted_spans_whole_for_tests(&self, whole: bool) {
        self.inner.noted_whole.store(whole, Ordering::SeqCst);
    }

    /// Makes every build of a window take `ms` for each whole day of data it holds, the car held, whoever builds it (a
    /// log's lane building its window whole, a slice of a noted window, a job) (tests: a window built whole holds
    /// the car as long as its days of data take, a slice of it about a day's).
    #[doc(hidden)]
    pub fn window_day_pause_for_tests(&self, ms: u64) {
        self.inner.window_day_pause_ms.store(ms, Ordering::SeqCst);
    }

    /// Makes each piece of a noted span take `ms` inside its rebuild, the car held, given up as a real one is once a
    /// full rebuild of the car wants it (tests: a piece whose window reaches back over a long history).
    #[doc(hidden)]
    pub fn noted_piece_pause_for_tests(&self, ms: u64) {
        self.inner.noted_piece_pause_ms.store(ms, Ordering::SeqCst);
    }

    /// The pieces of noted spans given up so far for a full rebuild of their car (tests).
    #[doc(hidden)]
    pub fn noted_given_up_for_tests(&self) -> u64 {
        self.inner.noted_given_up.load(Ordering::SeqCst)
    }

    /// The pieces of noted spans given up so far for live work waiting for their car (tests).
    #[doc(hidden)]
    pub fn noted_live_given_up_for_tests(&self) -> u64 {
        self.inner.noted_live_given_up.load(Ordering::SeqCst)
    }

    /// Makes the next writing again of the samples of a CAN key taken from its car fail after its first span, the
    /// rest left to the next start (tests: a crash part way).
    #[doc(hidden)]
    pub fn drop_samples_fail_for_tests(&self) {
        self.inner.drop_samples_fail.store(true, Ordering::SeqCst);
    }

    /// Makes every carrying on of the CAN keys taken from a car fail while `on`, as a damaged record would (tests).
    #[doc(hidden)]
    pub fn look_fail_for_tests(&self, on: bool) {
        self.inner.look_fail.store(on, Ordering::SeqCst);
    }

    /// Makes every rebuilding of the windows noted as logs' ([`Engine::rebuild_dirty`]) fail while `on`, as a damaged
    /// record would (tests).
    #[doc(hidden)]
    pub fn rebuild_fail_for_tests(&self, on: bool) {
        self.inner.rebuild_fail.store(on, Ordering::SeqCst);
    }

    /// The look at the car tried again after a failure ([`Engine::reconcile_later`]): whether one waits now, and how
    /// long the next one asked for would wait; `None`: none asked for since the last that went through (tests).
    #[doc(hidden)]
    pub fn look_retry_for_tests(&self, car: CarId) -> Option<(bool, std::time::Duration)> {
        self.inner.lanes.look_retry_of(car)
    }

    /// Makes the writing again of the samples of a CAN key taken from its car wait `ms` after each span, the car let
    /// go (tests: a key with a long history).
    #[doc(hidden)]
    pub fn drop_samples_pause_for_tests(&self, ms: u64) {
        self.inner.drop_samples_pause_ms.store(ms, Ordering::SeqCst);
    }

    /// Holds the car's lock as a long job does while `go_on()` says so, a step of `step` at a time: the lock let go
    /// between steps and taken again at once, after letting in the live work waiting for it (tests: a job that keeps
    /// the car busy, as a lock that is not fair lets it, until the test ends it, never running out before the test is
    /// done with it however slow the machine).
    #[doc(hidden)]
    pub fn hold_car_steps_while_for_tests(&self, car: CarId, step: std::time::Duration, go_on: impl Fn() -> bool) {
        let l = self.car_lock(car);
        while go_on() {
            self.let_live_in(car);
            let _hold = self.car_hold(car, &l, "a test's long job");
            std::thread::sleep(step);
        }
    }

    /// Makes the car's lane wait `ms` after each log it works on, the car held (tests: a decoding that takes a while).
    #[doc(hidden)]
    pub fn lane_log_pause_for_tests(&self, ms: u64) {
        self.inner.lane_log_pause_ms.store(ms, Ordering::SeqCst);
    }

    /// Makes a hold of a car's lane over its logs last up to `ms` rather than [`LOCK_BUDGET`] (`0`: back to
    /// [`LOCK_BUDGET`]) (tests: the logs of a run worked on in one hold, whatever the load of the machine).
    #[doc(hidden)]
    pub fn lane_hold_budget_for_tests(&self, ms: u64) {
        self.inner.lane_hold_budget_ms.store(ms, Ordering::SeqCst);
    }

    /// Lets the cars' lanes take only `permits` more of a CAN import's bulk logs (`None`: every one that waits), a
    /// lane with none left waiting for more with the car let go (tests: an import whose length the test sets, so
    /// what goes before its end is told by the order of the work, not by how fast the machine is).
    #[doc(hidden)]
    pub fn lane_bulk_permits_for_tests(&self, permits: Option<u64>) {
        self.inner.lane_bulk_permits.store(permits.unwrap_or(u64::MAX), Ordering::SeqCst);
    }

    /// Holds every day's part of a long period, and every drive's track of `/tracks`, before it is made, or lets them
    /// go on (tests: a request dropped meanwhile).
    #[doc(hidden)]
    pub fn hold_day_parts_for_tests(&self, held: bool) {
        query::dayparts::hold(self, held);
    }

    /// [`Engine::hold_day_parts_for_tests`]: how many are held now.
    #[doc(hidden)]
    pub fn day_parts_held_for_tests(&self) -> usize {
        query::dayparts::held_now(self)
    }

    /// How many days' parts of long periods were made since the engine began (tests: one kept is not made again).
    #[doc(hidden)]
    pub fn day_parts_made_for_tests(&self) -> u64 {
        query::dayparts::made(self)
    }

    /// Holds the look at every car (the start's, [`Engine::reconcile`] of no car) after its quick hand-off of the
    /// cars' new logs, until called with `false` (tests: what shows before that look comes to a car).
    #[doc(hidden)]
    pub fn look_pass_hold_for_tests(&self, held: bool) {
        self.inner.look_pass_held.store(held, Ordering::SeqCst);
    }

    /// Holds the start's look at the stored keys no car claims, and its listing of the fleet ([`Engine::reconcile`] of
    /// no car), after its quick hand-off of the cars' new logs, until called with `false` (tests: that hand-off comes
    /// before them).
    #[doc(hidden)]
    pub fn keys_pass_hold_for_tests(&self, held: bool) {
        self.inner.keys_pass_held.store(held, Ordering::SeqCst);
    }

    /// Holds the start's quick hand-off of the new logs a stop left after each car it handed some to (their lane
    /// under way), until called with `false` (tests: a hand-off that takes a while under load).
    #[doc(hidden)]
    pub fn hold_hand_back_for_tests(&self, held: bool) {
        self.inner.hand_back_held.store(held, Ordering::SeqCst);
    }

    /// Whether the start's quick hand-off waits now, held by [`Engine::hold_hand_back_for_tests`] (tests).
    #[doc(hidden)]
    pub fn hand_back_waiting_for_tests(&self) -> bool {
        self.inner.hand_back_waiting.load(Ordering::SeqCst)
    }

    /// Makes each rebuild job (not a full rebuild's) wait `ms` after each log it works on (tests: a decoding that takes
    /// a while).
    #[doc(hidden)]
    pub fn rebuild_log_pause_for_tests(&self, ms: u64) {
        self.inner.job_log_pause_ms.store(ms, Ordering::SeqCst);
    }

    /// Makes the decoding of the log named `name` panic in every look at the stored logs and every rebuild, read ahead
    /// or in place (tests).
    #[doc(hidden)]
    pub fn decode_panic_on_for_tests(&self, name: Option<String>) {
        *lock(&self.inner.decode_panic_on) = name;
    }

    /// Keeps the wheel setting's look-backs asked for from starting (`hold`), or starts those kept and lets the next
    /// start (tests: a look-back still under way when a page asks).
    #[doc(hidden)]
    pub fn wheel_look_back_hold_for_tests(&self, hold: bool) {
        let kept = {
            let mut held = lock(&self.inner.wheel_look_back_held);
            if hold {
                held.get_or_insert_with(Vec::new);
                return;
            }
            held.take().unwrap_or_default()
        };
        for job in kept {
            query::vehicle::start_look_back(self, job);
        }
    }

    /// Makes the next wheel setting's look-back panic as it begins, once (tests).
    #[doc(hidden)]
    pub fn wheel_look_back_panic_for_tests(&self) {
        self.inner.wheel_look_back_panic.store(true, Ordering::SeqCst);
    }

    /// Makes the wheel setting's look-backs wait `ms` before each older day they look at (tests: a look-back that
    /// takes a while).
    #[doc(hidden)]
    pub fn wheel_look_back_day_pause_for_tests(&self, ms: u64) {
        self.inner.wheel_look_back_day_pause_ms.store(ms, Ordering::SeqCst);
    }

    /// Has the car's lane rebuild the windows noted left to rebuild, as a look at its logs during a full rebuild
    /// does (tests).
    #[doc(hidden)]
    pub fn lane_dirty_for_tests(&self, car: CarId) {
        self.lane_dirty_soon(car);
    }

    /// Makes the next finding of a new key's car wait `ms`, then fail, as a db read that fails for a moment would
    /// (tests).
    #[doc(hidden)]
    pub fn key_car_fail_for_tests(&self, ms: Option<u64>) {
        *lock(&self.inner.key_car_fail) = ms;
    }

    /// Makes a full rebuild's decoding wait `ms` after each log, a wait under way cut short when set to `0` (tests: a
    /// decoding that takes a while, or one held until the test lets it go).
    #[doc(hidden)]
    pub fn full_rebuild_log_pause_for_tests(&self, ms: u64) {
        self.inner.full_log_pause_ms.store(ms, Ordering::SeqCst);
    }

    /// Holds a full rebuild's decoding after its `logs`-th log since it (re)started until this is called again
    /// (`None`: nowhere): a test looks and acts there, whatever the machine's speed.
    #[doc(hidden)]
    pub fn full_rebuild_hold_after_logs(&self, logs: Option<u64>) {
        self.inner.full_hold_after_logs.store(logs.unwrap_or(0), Ordering::SeqCst);
    }

    /// Makes a TeslaMate or TeslaFi import wait `ms` before each batch of rows it writes (tests: an import that takes
    /// a while). A stopped import ends during the wait.
    #[doc(hidden)]
    pub fn import_batch_pause_for_tests(&self, ms: u64) {
        self.inner.import_batch_pause_ms.store(ms, Ordering::SeqCst);
    }

    /// The most samples read for one fusing of a window, or of a stretch of one, since the last call (tests).
    #[doc(hidden)]
    pub fn fuse_read_most_for_tests(&self) -> u64 {
        self.inner.fuse_read_most.swap(0, Ordering::SeqCst)
    }

    /// Sets what is called after each noted piece is built, the car's lock let go (tests).
    #[doc(hidden)]
    pub fn noted_piece_hook_for_tests(&self, hook: Option<CarHook>) {
        *lock(&self.inner.noted_piece_hook) = hook;
    }

    /// Sets what is called before each stretch of a long window's planning is read, the car's lock let go (tests: a
    /// write that lands while the window is planned, or a planning that takes long).
    #[doc(hidden)]
    pub fn plan_stretch_hook_for_tests(&self, hook: Option<CarHook>) {
        *lock(&self.inner.plan_stretch_hook) = hook;
    }

    /// Sets what is called before each car of a list's loop over the cars, once the list's cancel flag was looked at
    /// (tests: a list that takes long, a request dropped meanwhile).
    #[doc(hidden)]
    pub fn fleet_car_hook_for_tests(&self, hook: Option<CarHook>) {
        *lock(&self.inner.fleet_car_hook) = hook;
    }

    /// The lists' digest ([`digest`]), while it is on.
    pub(crate) fn list_digest(&self) -> Option<&digest::Digest> {
        #[cfg(test)]
        if digest_tests::BYPASS.get() {
            return None;
        }
        self.inner.digest.as_deref()
    }

    /// The lists' digest's counts ([`DigestStats`]); `None` while it is off ([`Options::list_digest`]).
    pub fn list_digest_stats(&self) -> Option<DigestStats> {
        self.inner.digest.as_ref().map(|d| d.stats())
    }

    /// Reads every car's list records into the lists' digest on its thread, as [`Engine::start`] does (tests).
    #[doc(hidden)]
    pub fn list_digest_seed_for_tests(&self) {
        digest::seed_soon(self);
    }

    /// Waits up to a minute until the cars were read into the lists' digest; whether they were (tests).
    #[doc(hidden)]
    pub fn list_digest_wait_seeded_for_tests(&self) -> bool {
        self.inner.digest.as_ref().is_some_and(|d| d.wait_seeded(std::time::Duration::from_secs(60)))
    }

    /// Sets what is called on every lookup of a car in the lists' digest (tests: which cars a list looks up).
    #[doc(hidden)]
    pub fn list_digest_lookup_hook_for_tests(&self, hook: Option<CarHook>) {
        if let Some(d) = &self.inner.digest {
            d.set_hook(digest::HookOf::Lookup, hook);
        }
    }

    /// Sets what is called after the lists' digest read a value from the store and before it keeps it (tests: a
    /// write that lands in between).
    #[doc(hidden)]
    pub fn list_digest_install_hook_for_tests(&self, hook: Option<CarHook>) {
        if let Some(d) = &self.inner.digest {
            d.set_hook(digest::HookOf::Install, hook);
        }
    }

    /// Sets what is called before each car is read into the lists' digest at start (tests: a start not done yet).
    #[doc(hidden)]
    pub fn list_digest_seed_hook_for_tests(&self, hook: Option<CarHook>) {
        if let Some(d) = &self.inner.digest {
            d.set_hook(digest::HookOf::Seed, hook);
        }
    }

    /// Whether the lists' digest holds of the car what the store does: `Err` says what differs (tests).
    #[doc(hidden)]
    pub fn list_digest_agrees_for_tests(&self, car: CarId) -> std::result::Result<(), String> {
        query::fleet::digest_agrees(self, car)
    }

    /// What the lists' digest knows of the car now (`owner`, `meta`, `day:{d}`, `placard`) (tests).
    #[doc(hidden)]
    pub fn list_digest_known_for_tests(&self, car: CarId) -> Vec<String> {
        let Some(d) = &self.inner.digest else { return Vec::new() };
        let s = d.snapshot(car);
        let mut out = Vec::new();
        if s.owner.is_some() {
            out.push("owner".to_string());
        }
        if s.meta.is_some() {
            out.push("meta".to_string());
        }
        out.extend(s.judged.iter().map(|(day, _)| format!("day:{day}")));
        if s.placard.is_some() {
            out.push("placard".to_string());
        }
        out
    }

    /// Forgets everything the lists' digest holds (tests; what a change of the store in place would call).
    #[doc(hidden)]
    pub fn list_digest_forget_for_tests(&self) {
        if let Some(d) = &self.inner.digest {
            d.forget_all();
        }
    }

    /// Makes the next noted piece built stop its build after it, as a crash would, the rest noted (tests).
    #[doc(hidden)]
    pub fn noted_stop_once_for_tests(&self) {
        self.inner.noted_stop_once.store(true, Ordering::SeqCst);
    }

    /// The long windows of `car` whose GPS fixes were planned since the last call, `(from, to)` (tests).
    #[doc(hidden)]
    pub fn window_plans_for_tests(&self, car: CarId) -> Vec<(u64, u64)> {
        let mut v = lock(&self.inner.window_plans);
        let out = v.iter().filter(|p| p.0 == car).map(|p| (p.1, p.2)).collect();
        v.retain(|p| p.0 != car);
        out
    }

    /// Keeps each piece of a noted span rebuilt from now on, with the window it rebuilt (`true`), or stops (tests).
    #[doc(hidden)]
    pub fn noted_windows_keep_for_tests(&self, keep: bool) {
        *lock(&self.inner.noted_windows) = keep.then(Vec::new);
    }

    /// The pieces of noted windows built since [`Engine::noted_windows_keep_for_tests`]: each piece's start, where what
    /// it wrote ends and whether that is a slice's end, and what it built over (tests).
    #[doc(hidden)]
    pub fn noted_windows_for_tests(&self) -> Vec<NotedWindow> {
        lock(&self.inner.noted_windows).clone().unwrap_or_default()
    }

    /// The noted spans rebuilt so far (tests).
    #[doc(hidden)]
    pub fn noted_spans_for_tests(&self) -> u64 {
        self.inner.noted_spans.load(Ordering::SeqCst)
    }

    /// Asks for the car's stored API data to be built into its timeline, as an input's arrival does (tests).
    #[doc(hidden)]
    pub fn api_build_for_tests(&self, car: CarId) {
        self.send(Work::ApiBuild { car });
    }

    /// Sets what is called after each part of a clearing of what a rebuild makes again, the car's lock let go (tests).
    #[doc(hidden)]
    pub fn clear_part_hook_for_tests(&self, hook: Option<CarHook>) {
        *lock(&self.inner.clear_part_hook) = hook;
    }

    /// A look at `car`'s stored logs, as a queued comparison runs it, here and now (tests).
    #[doc(hidden)]
    pub fn reconcile_car_for_tests(&self, car: CarId) -> Result<()> {
        self.reconcile_car(car, None)
    }

    /// One log told of, worked on here and now as its car's lane does, not handed to the lane (tests).
    #[doc(hidden)]
    pub fn work_log_for_tests(&self, key: &str, name: &str) -> Result<()> {
        let Some(car) = self.car_of_key(key)? else { return Ok(()) };
        let l = self.car_lock(car);
        let _held = self.lock_live_named(car, &l, "a log worked on by a test");
        self.take_told(key, name);
        let read = self.inner.live.take_reading(name);
        let r = self.log_read(car, key, name, false, true, read);
        drop(_held);
        // (as the lane does after a run: the car's build readings brought up to date soon)
        if r.is_ok() {
            self.build_fresh_soon(car);
        }
        r
    }

    /// The gate of `car`'s clearing ([`Inner::clear_gates`]).
    pub(crate) fn clear_gate(&self, car: CarId) -> Arc<Mutex<()>> {
        lock(&self.inner.clear_gates).entry(car).or_default().clone()
    }

    /// `car`'s clearing gate (`gate`, [`Engine::clear_gate`]) taken, waiting for it.
    pub(crate) fn hold_clear_gate<'g>(&self, car: CarId, gate: &'g Mutex<()>) -> Clearing<'g> {
        Clearing { e: self.clone(), car, held: Some(lock(gate)), looks: false }
    }

    /// `car`'s clearing gate taken if it is free; else `None`, and the look the caller would have made is owed: the
    /// gate's holder asks for it as it lets the gate go ([`Clearing`]).
    pub(crate) fn try_clear_gate<'g>(&self, car: CarId, gate: &'g Mutex<()>) -> Option<Clearing<'g>> {
        let mut owed = lock(&self.inner.clear_owed);
        let held = match gate.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                owed.insert(car);
                return None;
            }
        };
        Some(Clearing { e: self.clone(), car, held: Some(held), looks: false })
    }

    /// What holds `car`'s lock now, where the holder said so (tests).
    #[doc(hidden)]
    pub fn car_holder_for_tests(&self, car: CarId) -> Option<String> {
        self.car_holder(car).map(|h| h.0)
    }

    /// What holds `car`'s lock now and since when, where the holder said so.
    pub(crate) fn car_holder(&self, car: CarId) -> Option<(String, u64)> {
        lock(&self.inner.car_holder).get(&car).map(|(w, at, _)| (w.clone(), *at))
    }
}

/// A piece of a noted window built (its start, where what it wrote ends, whether that is a slice's end) and what it
/// built over (tests: [`Engine::noted_windows_for_tests`]).
pub type NotedWindow = ((u64, u64, bool), (u64, u64));

/// A work item or a rebuild job running this long is logged (and again every [`LONG_WORK_MS`]).
pub(crate) const LONG_WORK_MS: u64 = 3 * 60_000;

/// Who holds the cars' locks and what runs now ([`Engine::holds`]): for `/system/health`, so a page or a soak run
/// sees what keeps a car's live values from moving.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Holds {
    /// Each car whose lock a holder named holds now: what, since when, and whether live work waits for it.
    pub cars: Vec<CarHeld>,
    /// The work items running now (of one car or of none), longest first.
    pub working: Vec<WorkingNow>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CarHeld {
    pub car: CarId,
    pub what: String,
    pub since_ms: u64,
    pub live_waiting: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WorkingNow {
    pub what: String,
    pub car: Option<CarId>,
    pub since_ms: u64,
}

impl Engine {
    /// What holds each car's lock now (where its holder named itself) and the work items running.
    pub fn holds(&self) -> Holds {
        let mut cars: Vec<CarHeld> = lock(&self.inner.car_holder)
            .iter()
            .map(|(c, (what, since, _))| CarHeld { car: *c, what: what.clone(), since_ms: *since, live_waiting: false })
            .collect();
        for h in &mut cars {
            h.live_waiting = self.live_waiting(h.car);
        }
        cars.sort_by_key(|h| (h.since_ms, h.car));
        let mut working: Vec<WorkingNow> = lock(&self.inner.working)
            .values()
            .map(|w| WorkingNow { what: w.what.clone(), car: w.car, since_ms: w.since_ms })
            .collect();
        working.sort_by_key(|w| w.since_ms);
        Holds { cars, working }
    }

    /// The work items of `car` (or of no one car) running now, longest first: what each is and since when.
    pub(crate) fn work_of(&self, car: CarId) -> Vec<Working> {
        let mut v: Vec<Working> =
            lock(&self.inner.working).values().filter(|w| w.car.is_none_or(|c| c == car)).cloned().collect();
        v.sort_by_key(|w| w.since_ms);
        v
    }

    /// Logs (INFO) each work item and rebuild job that has run longer than [`LONG_WORK_MS`]: which, which car, how
    /// far, every [`LONG_WORK_MS`] while it runs (called now and then: the full rebuild's look).
    pub fn log_long_work(&self) {
        let now = now_ms();
        for w in lock(&self.inner.working).values_mut() {
            if now.saturating_sub(w.since_ms) >= LONG_WORK_MS && now.saturating_sub(w.logged_ms) >= LONG_WORK_MS {
                w.logged_ms = now;
                let car = w.car.map_or_else(|| "every car".to_string(), |c| format!("car {c}"));
                tracing::info!(
                    "engine: long work still running: {} ({car}) running for {}",
                    w.what,
                    long_for(now.saturating_sub(w.since_ms))
                );
            }
        }
        self.log_long_jobs(now);
    }
}

/// The engine's clock (ms since 1970): the times it keeps on its records (a full rebuild's asks and waits) are read
/// on it.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod digest_tests {
    thread_local! {
        /// The lists on this thread read the store as with the digest off ([`super::Engine::list_digest`]).
        pub(crate) static BYPASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
}

#[cfg(test)]
mod live_wait_tests {
    use super::*;

    /// A steady stream of live work on the lock (always one waiting): the job waits for those waiting when it let
    /// go, not for the stream to end (nor the whole cap).
    #[test]
    fn a_steady_stream_of_live_work_does_not_hold_the_job_for_the_whole_wait() {
        let (w, l) = (Arc::new(LiveWait::default()), Arc::new(Mutex::new(())));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let streams: Vec<_> = (0..2)
            .map(|_| {
                let (w, l, stop) = (w.clone(), l.clone(), stop.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::SeqCst) {
                        let _held = w.lock(&l);
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                })
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let t = std::time::Instant::now();
        for _ in 0..5 {
            w.let_in(std::time::Duration::from_secs(2));
        }
        let took = t.elapsed();
        stop.store(true, Ordering::SeqCst);
        for s in streams {
            s.join().ok();
        }
        assert!(took < std::time::Duration::from_secs(2), "5 steps waited {took:?} for a stream that never ends");
    }

    /// Live work waiting when the job lets go has the lock before the job goes on.
    #[test]
    fn the_work_waiting_when_the_job_lets_go_has_the_lock_first() {
        let (w, l) = (Arc::new(LiveWait::default()), Arc::new(Mutex::new(())));
        let job = lock(&l);
        let got = Arc::new(AtomicU64::new(0));
        let waiter = {
            let (w, l, got) = (w.clone(), l.clone(), got.clone());
            std::thread::spawn(move || {
                let _held = w.lock(&l);
                got.store(1, Ordering::SeqCst);
            })
        };
        while w.waiting.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        drop(job);
        assert!(w.let_in(std::time::Duration::from_secs(5)));
        // (it has the lock: the job would wait for it now)
        assert_eq!(w.taken.load(Ordering::SeqCst), 1);
        let _job = lock(&l);
        assert_eq!(got.load(Ordering::SeqCst), 1);
        waiter.join().ok();
    }
}

#[cfg(test)]
mod now_again_tests {
    use super::*;

    /// A made-up car's engine, with a runtime for its timers and no work of its own.
    fn engine() -> (Engine, CarId, tokio::runtime::Runtime, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let car = db
            .create_car(model::Car {
                id: 0,
                name: "Quiet".into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 0,
                inputs: Default::default(),
            })
            .unwrap()
            .id;
        let store = ingest::Store::new(data.join("can"), v);
        let engine = Engine::new(db, store, Options::default());
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        *lock(&engine.inner.handle) = Some(rt.handle().clone());
        (engine, car, rt, dir)
    }

    /// The Now a car sent as its buses went quiet `ago_ms` ago (asleep, standing in P).
    fn quiet_now(car: CarId, ago_ms: u64) -> model::Now {
        let at_ms = now_ms() - ago_ms;
        let sample = model::Sample { t_ms: at_ms, gear: Some(model::Gear::P), ..model::Sample::default() };
        model::Now { car, at_ms, state: Some(model::State::Asleep), sample, ..model::Now::default() }
    }

    /// The states of the first `n` Now events on `rx`, waited for `ms` at most (fewer: not by then).
    fn first_states(rx: &mut broadcast::Receiver<Event>, n: usize, ms: u64) -> Vec<&'static str> {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let mut out = Vec::new();
        while out.len() < n && std::time::Instant::now() < until {
            match rx.try_recv() {
                Ok(Event::Now { now, .. }) => out.push(now.state),
                Ok(_) => {}
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
        out
    }

    /// The states of the Now events on `rx` within `ms`.
    fn states_within(rx: &mut broadcast::Receiver<Event>, ms: u64) -> Vec<&'static str> {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let mut out = Vec::new();
        while std::time::Instant::now() < until {
            match rx.try_recv() {
                Ok(Event::Now { now, .. }) => out.push(now.state),
                Ok(_) => {}
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
        out
    }

    /// A car whose buses went quiet reads parked for the first minutes, and sends nothing more while it sleeps: its
    /// Now goes out once more when the quiet becomes a sleep, so the pages do not say parked all night.
    #[test]
    fn a_quiet_car_is_sent_once_more_when_it_falls_asleep() {
        let (e, car, _rt, _dir) = engine();
        let mut rx = e.subscribe();
        // 3 s short of the minimum (the first Now sent well before it, however busy the machine), then sent again once
        // the quiet is a sleep, whenever the runtime's timer gets to it
        e.inner.db.set_now(quiet_now(car, timeline::MIN_ASLEEP_MS - 3_000)).unwrap();
        e.emit_now(car);
        assert_eq!(first_states(&mut rx, 2, 20_000), vec!["parked", "asleep"]);
        // once asleep there is nothing more to send
        assert_eq!(states_within(&mut rx, 300), Vec::<&str>::new());
        assert!(lock(&e.inner.now_due).is_empty());
    }

    /// SMO says P (the car quiet), then TeslaFi 30 km/h three minutes on (the P overruled), then an SMO log from a
    /// minute before the P comes late with D, then TeslaFi says 0 km/h: the car is parked, not driving by that old D.
    #[test]
    fn an_old_log_with_drive_does_not_take_the_place_of_a_park_a_speed_overruled() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        let s = |t_ms: u64, gear: Option<model::Gear>, speed: f64| model::Sample {
            t_ms,
            gear,
            speed_kmh: Some(speed),
            ..model::Sample::default()
        };
        e.note_now_from(car, &[s(t0, Some(model::Gear::P), 0.0)], model::Input::Smo).unwrap();
        e.note_now_from(car, &[s(t0 + 180_000, None, 30.0)], model::Input::TeslafiApi).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(n.driving && n.sample.gear.is_none(), "{n:?}");
        e.note_now_from(car, &[s(t0 - 60_000, Some(model::Gear::D), 20.0)], model::Input::Smo).unwrap();
        e.note_now_from(car, &[s(t0 + 240_000, None, 0.0)], model::Input::TeslafiApi).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(!n.driving, "{n:?}");
        assert_ne!(n.sample.gear, Some(model::Gear::D), "{n:?}");
        assert_eq!(query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap().state, "parked");
    }

    /// The same for a charge: the Tesla API says charging, TeslaFi 30 km/h three minutes on (the charge overruled),
    /// then TeslaFi says 0 km/h, then the Tesla API's reading from a minute before the charge comes late: not charging.
    #[test]
    fn an_old_charge_does_not_take_the_place_of_one_a_speed_overruled() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        let charging = |t_ms: u64| model::Sample { t_ms, charging: Some(true), ..model::Sample::default() };
        let speed = |t_ms: u64, v: f64| model::Sample { t_ms, speed_kmh: Some(v), ..model::Sample::default() };
        e.note_now_from(car, &[charging(t0)], model::Input::TeslaApi).unwrap();
        e.note_now_from(car, &[speed(t0 + 180_000, 30.0)], model::Input::TeslafiApi).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(n.driving && n.sample.charging.is_none(), "{n:?}");
        e.note_now_from(car, &[speed(t0 + 240_000, 0.0)], model::Input::TeslafiApi).unwrap();
        e.note_now_from(car, &[charging(t0 - 60_000)], model::Input::TeslaApi).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(!n.driving && n.sample.charging.is_none(), "{n:?}");
        assert_eq!(query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap().state, "parked");
    }

    /// A log the car's lane merges has the car's sending thread send the Now at once only when it is newer than all
    /// SMO's logs put in the Now: an older log (a backlog's) or one of the same second (the fast path merged it first)
    /// that still fills a value in leaves its Now to its window's send, which a rebuild of the car holds to one a
    /// second. An API input's newer values (TeslaMate local stamping its own now) don't hold a newer log back.
    #[test]
    fn the_lanes_send_at_once_is_only_for_a_log_newer_than_the_now() {
        let (e, car, _rt, _dir) = engine();
        let _rx = e.subscribe();
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        let still = |t_ms: u64| model::Sample { t_ms, speed_kmh: Some(0.0), ..model::Sample::default() };
        let sent = || e.live_stats().sent_by_log;
        // (an API's value in the Now first: an older SMO log is then merged value by value, not passed over whole)
        let api = model::Sample { t_ms: t0 - 120_000, outside_temp_c: Some(12.0), ..model::Sample::default() };
        e.note_now_from(car, &[api], model::Input::TeslaApi).unwrap();
        e.note_now_from_log(car, &[still(t0)]).unwrap();
        assert_eq!(sent(), 1, "a log newer than the Now");
        // a backlog's log from a minute before, with a value the Now has none of: merged, not sent at once
        let older = model::Sample { t_ms: t0 - 60_000, soc: Some(70.0), ..model::Sample::default() };
        e.note_now_from_log(car, &[older]).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert_eq!((n.at_ms, n.sample.soc), (t0, Some(70.0)), "{n:?}");
        assert_eq!(sent(), 1, "an older log's Now waits for its window's send");
        // the same second again with a value it lacked: merged, not sent at once either
        let same = model::Sample { t_ms: t0, odometer_km: Some(12_345.0), ..model::Sample::default() };
        e.note_now_from_log(car, &[same]).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert_eq!(n.sample.odometer_km, Some(12_345.0), "{n:?}");
        assert_eq!(sent(), 1, "a log of the Now's own second waits for its window's send");
        // the next log: at once
        e.note_now_from_log(car, &[still(t0 + 60_000)]).unwrap();
        assert_eq!(sent(), 2, "a newer log's Now goes at once");
        // an API's value newer than the next log (the Now's second past it): the log, SMO's newest, still goes at once
        let api = model::Sample { t_ms: t0 + 100_000, outside_temp_c: Some(13.0), ..model::Sample::default() };
        e.note_now_from(car, &[api], model::Input::TeslaApi).unwrap();
        e.note_now_from_log(car, &[still(t0 + 90_000)]).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert_eq!(n.at_ms, t0 + 100_000, "{n:?}");
        assert_eq!(sent(), 3, "a log newer than SMO's in the Now goes at once, an API's newer value or not");
        // and the same log again (the fast path merged it first): not sent twice
        let same = model::Sample { t_ms: t0 + 90_000, odometer_km: Some(12_346.0), ..model::Sample::default() };
        e.note_now_from_log(car, &[same]).unwrap();
        assert_eq!(sent(), 3, "a log of SMO's newest second waits for its window's send");
    }

    /// SMO says P, TeslaFi says P a minute before its 30 km/h: the P holds the car still whichever of TeslaFi's two
    /// comes first (the late P is from inside the two minutes a P holds against a speed, so it takes).
    #[test]
    fn a_late_park_from_inside_the_hold_reads_parked_like_in_order() {
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        let s = |t_ms: u64, gear: Option<model::Gear>, speed: Option<f64>| model::Sample {
            t_ms,
            gear,
            speed_kmh: speed,
            ..model::Sample::default()
        };
        let p0 = s(t0, Some(model::Gear::P), Some(0.0));
        let p = s(t0 + 120_000, Some(model::Gear::P), None);
        let v = s(t0 + 180_000, None, Some(30.0));
        let mut seen = Vec::new();
        for late in [false, true] {
            let (e, car, _rt, _dir) = engine();
            e.note_now_from(car, std::slice::from_ref(&p0), model::Input::Smo).unwrap();
            let order = if late { [&v, &p] } else { [&p, &v] };
            for x in order {
                e.note_now_from(car, std::slice::from_ref(x), model::Input::TeslafiApi).unwrap();
            }
            let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
            assert!(!n.driving && !n.drives(), "late {late}: {n:?}");
            seen.push((
                n.sample.gear,
                query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap().state.to_string(),
            ));
        }
        assert_eq!(seen[0], seen[1]);
        assert_eq!(seen[1], (Some(model::Gear::P), "parked".to_string()));
    }

    /// SMO says D at 40 km/h; a Tesla API poll twenty seconds on with no gear or speed (taken as P) loses to SMO's
    /// gear for a minute: the car is driving on every reader, so the drive under way stays, and from when it began.
    #[test]
    fn a_drive_under_way_and_its_start_survive_a_lagging_api_poll() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 120_000;
        let d = |t_ms: u64| model::Sample {
            t_ms,
            gear: Some(model::Gear::D),
            speed_kmh: Some(40.0),
            odometer_km: Some(1000.0 + (t_ms - t0) as f64 / 90_000.0),
            ..model::Sample::default()
        };
        e.note_now_from(car, &[d(t0), d(t0 + 10_000), d(t0 + 30_000)], model::Input::Smo).unwrap();
        let poll = model::Sample {
            t_ms: t0 + 50_000,
            gear: Some(model::Gear::P),
            lat: Some(10.5),
            lon: Some(20.5),
            odometer_km: Some(1000.3),
            ..model::Sample::default()
        };
        e.note_now_from(car, &[poll], model::Input::TeslaApi).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(n.driving && n.drives(), "{n:?}");
        let a = e.inner.live.activity(car, n.at_ms);
        assert!(a.as_ref().is_some_and(|a| a.doing == live::Doing::Driving && a.start_ms == t0), "{a:?}");
        e.note_now_from(car, &[d(t0 + 60_000), d(t0 + 70_000)], model::Input::Smo).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        let a = e.inner.live.activity(car, n.at_ms);
        assert!(a.as_ref().is_some_and(|a| a.doing == live::Doing::Driving && a.start_ms == t0), "{a:?}");
    }

    /// The same for a charge: SMO says P and charging; a Tesla API poll twenty seconds on still says D (its gear
    /// lags, and loses to SMO's for a minute) and charging: the car is charging, and the charge under way stays.
    #[test]
    fn a_charge_under_way_and_its_start_survive_a_lagging_api_poll() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 120_000;
        let c = |t_ms: u64| model::Sample {
            t_ms,
            gear: Some(model::Gear::P),
            speed_kmh: Some(0.0),
            charging: Some(true),
            ..model::Sample::default()
        };
        e.note_now_from(car, &[c(t0), c(t0 + 10_000), c(t0 + 30_000)], model::Input::Smo).unwrap();
        let poll = model::Sample {
            t_ms: t0 + 50_000,
            gear: Some(model::Gear::D),
            charging: Some(true),
            ..model::Sample::default()
        };
        e.note_now_from(car, &[poll], model::Input::TeslaApi).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(!n.driving && n.sample.charging == Some(true), "{n:?}");
        let a = e.inner.live.activity(car, n.at_ms);
        assert!(a.as_ref().is_some_and(|a| a.doing == live::Doing::Charging && a.start_ms == t0), "{a:?}");
        e.note_now_from(car, &[c(t0 + 60_000), c(t0 + 70_000)], model::Input::Smo).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        let a = e.inner.live.activity(car, n.at_ms);
        assert!(a.as_ref().is_some_and(|a| a.doing == live::Doing::Charging && a.start_ms == t0), "{a:?}");
    }

    /// The same for a car that showed charging as its buses went quiet: it is sent again when that sign runs out.
    #[test]
    fn a_car_that_charged_into_a_quiet_is_sent_again_when_the_charge_sign_runs_out() {
        let (e, car, _rt, _dir) = engine();
        let mut rx = e.subscribe();
        let mut n = quiet_now(car, 0);
        n.sample.charging = Some(true);
        n.sample.extra.time_to_full_min = Some(0.0);
        // a time to full of 0: the sign holds for the slack alone
        let carry = timeline::charge_carry_ms(&n.sample);
        // (3 s short of it: the first Now sent well before, however busy the machine)
        n.at_ms -= carry - 3_000;
        n.sample.t_ms = n.at_ms;
        e.inner.db.set_now(n).unwrap();
        e.emit_now(car);
        assert_eq!(first_states(&mut rx, 2, 20_000), vec!["charging", "asleep"]);
        assert_eq!(states_within(&mut rx, 300), Vec::<&str>::new());
    }

    /// A Live charge row from `start` to `end`, as the history keeps one that ended.
    fn ended_charge(car: CarId, start: u64, end: u64) -> model::Charge {
        model::Charge {
            id: timeline::charge_id(car, start),
            car,
            start_ms: start,
            end_ms: end,
            position: None,
            place: None,
            address: None,
            kind: Some(model::ChargeKind::Ac),
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: Some(7.0),
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: Some(40.0),
            end_soc: Some(50.0),
            start_range_km: None,
            end_range_km: None,
            power_max_kw: Some(7.0),
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: model::Source::Live,
            inputs: model::Inputs::SMO,
            rules_version: 0,
        }
    }

    /// The car's MQTT topics (after the car's prefix) and payloads for its stored Now.
    fn mqtt_topics(now: &model::Now) -> std::collections::BTreeMap<String, String> {
        let layout = mqtt::render::Layout::new(&mqtt::Settings::default()).unwrap();
        let pre = layout.topics.field(now.car, "");
        mqtt::render::now_messages(&layout, now, None)
            .into_iter()
            .filter_map(|m| Some((m.topic.strip_prefix(&pre)?.to_string(), m.payload)))
            .collect()
    }

    /// Whether the charges list shows a charge going on, or the charges' context has one.
    fn a_charge_shows_going_on(e: &Engine, car: CarId) -> bool {
        let page =
            query::charges::car_charges(e, car, &query::charges::ChargesQuery::default(), &query::Paging::first(10))
                .unwrap();
        let c = e.inner.db.car(car).unwrap().unwrap();
        page.items.iter().any(|r| r.flags.in_progress) || query::charges::ctx(e, &c).unwrap().live.is_some()
    }

    /// SMO says D at 40 km/h (its gear wins over an API's for a minute, with its log's time); TeslaMate twenty
    /// seconds on says P and charging (its every value stamped with its own now): a car in D cannot charge, so the
    /// car is driving on every reader and charging on none (not MQTT, not the charges list, not the Now page).
    #[test]
    fn a_car_in_drive_is_charging_on_no_reader_though_a_newer_api_sample_says_charging() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 120_000;
        e.inner.db.upsert(car, &[ended_charge(car, t0 - 40 * 60_000, t0 - 60_000)]).unwrap();
        let d = |t_ms: u64| model::Sample {
            t_ms,
            gear: Some(model::Gear::D),
            speed_kmh: Some(40.0),
            ..model::Sample::default()
        };
        e.note_now_from(car, &[d(t0 - 20_000), d(t0)], model::Input::Smo).unwrap();
        let tm = model::Sample {
            t_ms: t0 + 20_000,
            gear: Some(model::Gear::P),
            charging: Some(true),
            charge_power_kw: Some(7.0),
            ..model::Sample::default()
        };
        e.note_now_from(car, &[tm], model::Input::TeslamateLocal).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(n.driving && n.drives(), "{n:?}");
        assert_ne!(n.sample.charging, Some(true), "{n:?}");
        let topics = mqtt_topics(&n);
        assert_ne!(topics.get("charging").map(String::as_str), Some("true"), "{topics:?}");
        assert!(!a_charge_shows_going_on(&e, car));
        let v = query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
        assert_eq!(v.state, "driving");
        assert!(v.charge.charge_id.is_none(), "{:?}", v.charge);
    }

    /// The other way: SMO says P (its gear wins for a minute), an API twenty seconds on says P and charging: the car
    /// is charging, not driving, on every reader.
    #[test]
    fn a_car_in_park_is_charging_not_driving_when_a_newer_api_sample_says_charging() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 120_000;
        let p = |t_ms: u64| model::Sample {
            t_ms,
            gear: Some(model::Gear::P),
            speed_kmh: Some(0.0),
            ..model::Sample::default()
        };
        e.note_now_from(car, &[p(t0 - 20_000), p(t0)], model::Input::Smo).unwrap();
        let api = model::Sample {
            t_ms: t0 + 20_000,
            gear: Some(model::Gear::P),
            charging: Some(true),
            charge_power_kw: Some(7.0),
            ..model::Sample::default()
        };
        e.note_now_from(car, &[api], model::Input::TeslaApi).unwrap();
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(!n.driving && !n.drives(), "{n:?}");
        assert_eq!(n.sample.charging, Some(true), "{n:?}");
        let topics = mqtt_topics(&n);
        assert_eq!(topics.get("charging").map(String::as_str), Some("true"), "{topics:?}");
        assert_eq!(query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap().state, "charging");
        let a = e.inner.live.activity(car, n.at_ms);
        assert!(a.as_ref().is_some_and(|a| a.doing == live::Doing::Charging), "{a:?}");
    }

    /// SMO's last log: D at 40 km/h, at `t0`.
    fn smo_drive(e: &Engine, car: CarId, t0: u64) {
        let d =
            model::Sample { t_ms: t0, gear: Some(model::Gear::D), speed_kmh: Some(40.0), ..model::Sample::default() };
        e.note_now_from(car, &[d], model::Input::Smo).unwrap();
    }

    /// An API input's samples into the Now as the live path takes them (normalized first).
    fn api_now(e: &Engine, car: CarId, input: model::Input, samples: Vec<model::Sample>) {
        let samples = tesla_in::normalized(input, samples);
        e.note_now_from(car, &samples, input).unwrap();
    }

    /// The car charges, not drives, on every reader: the stored Now, MQTT, the Now page and what the Stream Deck's
    /// stats read (the Now page's state, charge power and energy still to add).
    fn charges_on_every_reader(e: &Engine, car: CarId) {
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(!n.driving && !n.drives(), "{n:?}");
        assert_eq!(n.sample.charging, Some(true), "{n:?}");
        let topics = mqtt_topics(&n);
        assert_eq!(topics.get("charging").map(String::as_str), Some("true"), "{topics:?}");
        assert_ne!(topics.get("state").map(String::as_str), Some("driving"), "{topics:?}");
        let v = query::now::now_view(e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
        assert_eq!(v.state, "charging");
        assert!(v.charge.power_kw.is_some(), "{:?}", v.charge);
        let a = e.inner.live.activity(car, n.at_ms);
        assert!(a.as_ref().is_some_and(|a| a.doing == live::Doing::Charging), "{a:?}");
    }

    /// The car's gear and speed on the Now page, the speed's time, and MQTT's gear and speed.
    type Moves = (Option<&'static str>, Option<(f64, u64)>, Option<model::Gear>, Option<f64>);
    fn moves(e: &Engine, car: CarId) -> Moves {
        let v = query::now::now_view(e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
        let s = query::now::published_now(e, car).unwrap().unwrap().sample;
        (v.gear.map(|g| g.value), v.speed_kph.map(|s| (s.value, s.at_ms)), s.gear, s.speed_kmh)
    }

    /// A car only TeslaFi reads: in D at 48 km/h, then parked, its answer without a speed (and without a gear, or with
    /// P). The parked car's speed is 0, at the time it was read parked, not the drive's last.
    #[test]
    fn a_car_an_api_reads_parked_does_not_keep_its_last_driving_speed() {
        let at_rest = |t_ms: u64| model::Sample {
            t_ms,
            lat: Some(10.5),
            lon: Some(-20.5),
            odometer_km: Some(12_345.0),
            ..model::Sample::default()
        };
        for gear in [None, Some(model::Gear::P)] {
            let (e, car, _rt, _dir) = engine();
            let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
            let d = model::Sample { gear: Some(model::Gear::D), speed_kmh: Some(48.0), ..at_rest(t0) };
            api_now(&e, car, model::Input::TeslafiApi, vec![d]);
            assert_eq!(moves(&e, car), (Some("D"), Some((48.0, t0)), Some(model::Gear::D), Some(48.0)));
            let t = t0 + 60_000;
            api_now(&e, car, model::Input::TeslafiApi, vec![model::Sample { gear, ..at_rest(t) }]);
            assert_eq!(moves(&e, car), (Some("P"), Some((0.0, t)), Some(model::Gear::P), Some(0.0)), "{gear:?}");
            let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
            assert_eq!(n.sample.speed_kmh, Some(0.0), "stored so: {n:?}");
        }
    }

    /// A Now stored before that rule, of a car asleep since: its speed reads 0 with no new sample.
    #[test]
    fn a_stored_now_in_park_with_an_older_speed_reads_0() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        let t = t0 + 60_000;
        let sample =
            model::Sample { t_ms: t, gear: Some(model::Gear::P), speed_kmh: Some(48.0), ..model::Sample::default() };
        let state = Some(model::State::Online);
        e.inner.db.set_now(model::Now { car, at_ms: t, state, sample, ..model::Now::default() }).unwrap();
        let times = [("gear", t), ("speed_kmh", t0)].map(|(f, t)| (f.to_string(), t));
        records::put_now_at(&e.inner.db, car, &times.into_iter().collect()).unwrap();
        let from = ["gear", "speed_kmh"].map(|f| (f.to_string(), model::Input::TeslafiApi));
        records::put_now_from(&e.inner.db, car, &from.into_iter().collect()).unwrap();
        assert_eq!(moves(&e, car), (Some("P"), Some((0.0, t)), Some(model::Gear::P), Some(0.0)));
    }

    /// SMO's D and speed under a minute old win over an API's parked answer: they stay.
    #[test]
    fn an_apis_parked_answer_leaves_smos_speed_of_the_last_minute() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        smo_drive(&e, car, t0);
        let parked = model::Sample { t_ms: t0 + 30_000, odometer_km: Some(12_345.0), ..model::Sample::default() };
        api_now(&e, car, model::Input::TeslaApi, vec![parked]);
        assert_eq!(moves(&e, car), (Some("D"), Some((40.0, t0)), Some(model::Gear::D), Some(40.0)));
    }

    /// SMO's last log said D at 40 km/h; the car parks and charges. TeslaFi half a minute on says P and charging (its
    /// P loses to SMO's gear for that minute), then a minute on a blank shift with 1 mph and charging: a Tesla can't
    /// leave P while charging, so the car is charging on every reader, not driving by SMO's old D.
    #[test]
    fn a_charging_api_sample_with_no_gear_parks_a_car_smo_last_saw_in_drive() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        smo_drive(&e, car, t0);
        let p = model::Sample {
            t_ms: t0 + 30_000,
            gear: Some(model::Gear::P),
            charging: Some(true),
            charge_power_kw: Some(7.0),
            ..model::Sample::default()
        };
        api_now(&e, car, model::Input::TeslafiApi, vec![p]);
        let blank = model::Sample {
            t_ms: t0 + 90_000,
            speed_kmh: Some(1.6),
            charging: Some(true),
            charge_power_kw: Some(7.0),
            extra: model::SampleExtra { energy_to_charge_kwh: Some(12.0), ..model::SampleExtra::default() },
            ..model::Sample::default()
        };
        api_now(&e, car, model::Input::TeslafiApi, vec![blank.clone()]);
        charges_on_every_reader(&e, car);
        assert_eq!(tesla_in::normalized(model::Input::TeslafiApi, vec![blank])[0].gear, Some(model::Gear::P));
        let v = query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
        assert!(v.charge.to_full_kwh.is_some(), "{:?}", v.charge);
    }

    /// The same through local TeslaMate's mapping: its shift_state empty, its last speed carried, its state charging.
    #[test]
    fn a_charging_teslamate_sample_with_an_empty_shift_parks_a_car_smo_last_saw_in_drive() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        smo_drive(&e, car, t0);
        let t = t0 + 90_000;
        let mut c = tmlocal::map::Car::default();
        c.apply("state", "charging", t);
        c.apply("shift_state", "", t);
        c.apply("speed", "2", t);
        c.apply("charger_power", "7", t);
        let s = c.take(t + 500, 1_000).unwrap();
        assert_eq!((s.gear, s.speed_kmh, s.charging), (None, Some(2.0), Some(true)));
        api_now(&e, car, model::Input::TeslamateLocal, vec![s]);
        charges_on_every_reader(&e, car);
    }

    /// A car really driving still drives: SMO says D, then an API sample with no gear, 50 km/h and no charge said,
    /// and again past the two minutes a gear holds against a speed (it is moving).
    #[test]
    fn a_car_driving_with_an_api_sample_of_no_gear_and_no_charge_still_drives() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        smo_drive(&e, car, t0);
        let v = |t_ms: u64| model::Sample { t_ms, speed_kmh: Some(50.0), lat: Some(10.5), ..model::Sample::default() };
        for t in [t0 + 90_000, t0 + 300_000] {
            api_now(&e, car, model::Input::TeslaApi, vec![v(t)]);
            let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
            assert!(n.driving && n.drives(), "{n:?}");
            assert_eq!(n.sample.gear, Some(model::Gear::D), "{n:?}");
            assert_eq!(query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap().state, "driving");
        }
    }

    /// SMO's last log said D and SMO went quiet; the API inputs send no gear and no charge, only 0 km/h: the D holds
    /// the car driving the two minutes a gear holds against a speed (a stop at a light), then no longer, and a late
    /// SMO log from before then with D does not bring it back.
    #[test]
    fn a_drive_smo_said_last_runs_out_when_the_apis_say_0_km_h_past_the_hold() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        smo_drive(&e, car, t0);
        let still = |t_ms: u64| model::Sample { t_ms, speed_kmh: Some(0.0), ..model::Sample::default() };
        api_now(&e, car, model::Input::TeslafiApi, vec![still(t0 + 90_000)]);
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(n.driving && n.drives(), "within the hold: {n:?}");
        api_now(&e, car, model::Input::TeslafiApi, vec![still(t0 + 200_000)]);
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(!n.driving && !n.drives(), "{n:?}");
        assert_eq!(n.sample.gear, Some(model::Gear::P), "{n:?}");
        assert_ne!(query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap().state, "driving");
        smo_drive(&e, car, t0 + 10_000);
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(!n.driving && !n.drives(), "a late D: {n:?}");
    }

    /// The stored Now as every reader takes it: driving or not on the stored Now, MQTT and the Now page.
    fn drives_everywhere(e: &Engine, car: CarId) -> (bool, bool, String, String) {
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        let topics = mqtt_topics(&n);
        let state = topics.get("state").cloned().unwrap_or_default();
        (
            n.driving,
            n.drives(),
            state,
            query::now::now_view(e, car, crate::query::vehicle::BuildRead::Kept).unwrap().state.to_string(),
        )
    }

    /// Local TeslaMate's sample made between two messages: its new speed of 40 km/h beside the charge its old state
    /// said, and no gear. The car moves, so it is not taken as in P (a Tesla charging is in P only standing still),
    /// and the next sample, 40 km/h and no charge, drives at once, not held still for two minutes by that P.
    #[test]
    fn a_charging_api_sample_clearly_moving_is_not_taken_as_in_park() {
        let (e, car, _rt, _dir) = engine();
        let t = now_ms() / 1000 * 1000 - 10 * 60_000;
        let s = |t_ms: u64, charging: bool| model::Sample {
            t_ms,
            speed_kmh: Some(40.0),
            charging: Some(charging),
            ..model::Sample::default()
        };
        assert_eq!(tesla_in::normalized(model::Input::TeslamateLocal, vec![s(t, true)])[0].gear, None);
        api_now(&e, car, model::Input::TeslamateLocal, vec![s(t, true)]);
        api_now(&e, car, model::Input::TeslamateLocal, vec![s(t + 15_000, false)]);
        assert_eq!(drives_everywhere(&e, car), (true, true, "driving".into(), "driving".into()));
        let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert_ne!(n.sample.gear, Some(model::Gear::P), "{n:?}");
    }

    /// The same through local TeslaMate's mapping: the car charged long ago (its state charging), the speed comes
    /// before the new state, then the state says driving.
    #[test]
    fn a_teslamate_speed_come_before_its_new_state_does_not_park_a_car_driving_off() {
        let (e, car, _rt, _dir) = engine();
        let t = now_ms() / 1000 * 1000 - 10 * 60_000;
        let mut c = tmlocal::map::Car::default();
        c.apply("state", "charging", t - 600_000);
        c.apply("charger_power", "7", t - 600_000);
        c.apply("odometer", "12345.6", t - 600_000);
        let s = c.take(t - 600_000 + 500, 1_000).unwrap();
        api_now(&e, car, model::Input::TeslamateLocal, vec![s]);
        c.apply("speed", "40", t);
        let s = c.take(t + 500, 1_000).unwrap();
        assert_eq!((s.gear, s.speed_kmh, s.charging), (None, Some(40.0), Some(true)));
        api_now(&e, car, model::Input::TeslamateLocal, vec![s]);
        c.apply("state", "driving", t + 15_000);
        let s = c.take(t + 15_500, 1_000).unwrap();
        assert_eq!((s.gear, s.speed_kmh, s.charging), (None, Some(40.0), Some(false)));
        api_now(&e, car, model::Input::TeslamateLocal, vec![s]);
        assert_eq!(drives_everywhere(&e, car), (true, true, "driving".into(), "driving".into()));
    }

    /// SMO's last log said D; the car parks, not charging (its charge done, or unplugged). TeslaFi sends a blank shift
    /// with its whole mph (1.6 km/h) and no charge: past the two minutes the D holds, the car is in P and parked on
    /// every reader, not driving by that mph, and a late SMO D from before does not bring it back; TeslaFi's 30 km/h
    /// then drives at once.
    #[test]
    fn a_drive_that_ran_out_leaves_a_car_in_park_not_driving_by_a_whole_mph() {
        let (e, car, _rt, _dir) = engine();
        // (the last reading is 820 s on: none dated ahead of the clock, which the Now would take as of this second)
        let t0 = now_ms() / 1000 * 1000 - 14 * 60_000;
        smo_drive(&e, car, t0);
        let fi = |t_ms: u64, v: f64| model::Sample {
            t_ms,
            speed_kmh: Some(v),
            charging: Some(false),
            ..model::Sample::default()
        };
        api_now(&e, car, model::Input::TeslafiApi, vec![fi(t0 + 90_000, 1.6)]);
        assert!(drives_everywhere(&e, car).0, "within the hold");
        for t in [t0 + 200_000, t0 + 400_000] {
            api_now(&e, car, model::Input::TeslafiApi, vec![fi(t, 1.6)]);
            let d = drives_everywhere(&e, car);
            assert_eq!((d.0, d.1, d.3.as_str()), (false, false, "parked"), "at {}: {d:?}", t - t0);
            assert_ne!(d.2, "driving", "{d:?}");
            let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
            assert_eq!(n.sample.gear, Some(model::Gear::P), "{n:?}");
            let v = query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
            assert_eq!(v.gear.map(|g| g.value), Some("P"));
            assert!(!v.driving);
        }
        smo_drive(&e, car, t0 + 10_000);
        assert!(!drives_everywhere(&e, car).0, "a late D");
        api_now(&e, car, model::Input::TeslafiApi, vec![fi(t0 + 460_000, 30.0)]);
        assert_eq!(drives_everywhere(&e, car), (true, true, "driving".into(), "driving".into()));
        // the P that 30 km/h overruled went from the stored Now; the car stops again and TeslaFi sends its blank shift
        // with a whole mph: past the two minutes the car is in P again, not driving by that mph for good
        for t in [t0 + 600_000, t0 + 800_000] {
            api_now(&e, car, model::Input::TeslafiApi, vec![fi(t, 1.6)]);
            let d = drives_everywhere(&e, car);
            assert_eq!((d.0, d.1, d.3.as_str()), (false, false, "parked"), "at {}: {d:?}", t - t0);
            assert_ne!(d.2, "driving", "{d:?}");
            let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
            assert_eq!(n.sample.gear, Some(model::Gear::P), "{n:?}");
            let p = query::now::provisional_of(&e, car, crate::live::Doing::Driving).unwrap();
            assert!(p.is_none(), "no drive under way: {p:?}");
        }
        // and a real drive after that P drops it at once
        api_now(&e, car, model::Input::TeslafiApi, vec![fi(t0 + 820_000, 30.0)]);
        assert_eq!(drives_everywhere(&e, car), (true, true, "driving".into(), "driving".into()));
    }

    /// A car TeslaFi alone reads (a blank shift, no charge) clearly moving minute after minute drives the whole way:
    /// a gear that was never known never runs out into P.
    #[test]
    fn a_car_driving_on_teslafi_alone_with_no_gear_keeps_driving() {
        let (e, car, _rt, _dir) = engine();
        let t0 = now_ms() / 1000 * 1000 - 10 * 60_000;
        for i in 0..8u64 {
            let s = model::Sample {
                t_ms: t0 + i * 60_000,
                speed_kmh: Some(if i % 2 == 0 { 40.0 } else { 6.0 }),
                charging: Some(false),
                ..model::Sample::default()
            };
            api_now(&e, car, model::Input::TeslafiApi, vec![s]);
            assert_eq!(drives_everywhere(&e, car), (true, true, "driving".into(), "driving".into()), "minute {i}");
            let n = e.inner.db.entry(car).unwrap().unwrap().summary.now.unwrap();
            assert_ne!(n.sample.gear, Some(model::Gear::P), "{n:?}");
        }
    }

    /// The Stream Deck's view with the live CAN frames on it: P, 1.6 km/h and an 11.6 kW charge is charging with its
    /// energy still to add kept; P with a km/h or two and no charge is parked, not driving.
    #[test]
    fn the_stream_decks_live_frames_in_park_with_a_km_h_or_two_are_charging_or_parked() {
        let (e, car, _rt, _dir) = engine();
        let now = now_ms();
        let t0 = now / 1000 * 1000 - 60_000;
        let p = model::Sample {
            t_ms: t0,
            gear: Some(model::Gear::P),
            charging: Some(true),
            charge_power_kw: Some(11.6),
            soc: Some(60.0),
            extra: model::SampleExtra { energy_to_charge_kwh: Some(20.0), ..model::SampleExtra::default() },
            ..model::Sample::default()
        };
        api_now(&e, car, model::Input::TeslafiApi, vec![p]);
        let mut v = query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
        assert_eq!(v.state, "charging");
        assert!(v.charge.to_full_kwh.is_some(), "{:?}", v.charge);
        let h = query::now::charge_history(&e, car, &v, now).unwrap();
        let live = |t_ms: u64, gear: Option<model::Gear>, speed: f64, charging: bool| live_can::LiveCanNow {
            sample: model::Sample {
                t_ms,
                gear,
                speed_kmh: Some(speed),
                charging: Some(charging),
                charge_power_kw: charging.then_some(11.6),
                ..model::Sample::default()
            },
            arrived_ms: now,
            age_ms: 0,
            frames: 10,
            seen: 0,
            gear_held: Some(model::Gear::P),
            charging_held: Some(charging),
            time_to_full_since_ms: None,
            doing_since_ms: None,
            doing_odometer_km: None,
            lv: Default::default(),
        };
        query::now::with_live(&mut v, &live(t0 + 20_000, Some(model::Gear::P), 1.6, true), Some(&h), now);
        assert_eq!((v.state, v.driving), ("charging", false));
        assert!(v.charge.to_full_kwh.is_some(), "{:?}", v.charge);
        // the charge stops; the car stays in P with a km/h or two, its gear in the newest frame or only held
        for (i, (gear, speed)) in
            [(Some(model::Gear::P), 1.6), (Some(model::Gear::P), 2.0), (None, 1.0)].into_iter().enumerate()
        {
            query::now::with_live(&mut v, &live(t0 + 30_000 + i as u64 * 1000, gear, speed, false), Some(&h), now);
            assert_eq!((v.state, v.driving), ("parked", false), "{gear:?} {speed}");
        }
    }

    /// The Overview's live feed (the live stream's values over the Now, as `/now` and each pushed Now carry them) takes
    /// the same rule: live frames in P at 1.6 km/h with an 11.6 kW charge are charging, with the charge's power and
    /// energy still to add; P at a km/h or two with no charge is parked, not driving.
    #[test]
    fn the_overviews_live_frames_in_park_with_a_km_h_or_two_are_charging_or_parked() {
        let (e, car, _rt, _dir) = engine();
        let now = now_ms();
        let t0 = now / 1000 * 1000 - 60_000;
        let p = model::Sample {
            t_ms: t0,
            gear: Some(model::Gear::P),
            charging: Some(true),
            charge_power_kw: Some(11.6),
            soc: Some(60.0),
            extra: model::SampleExtra { energy_to_charge_kwh: Some(20.0), ..model::SampleExtra::default() },
            ..model::Sample::default()
        };
        api_now(&e, car, model::Input::TeslafiApi, vec![p]);
        let stored = query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
        assert_eq!(stored.state, "charging");
        let h = query::now::charge_history(&e, car, &stored, now).unwrap();
        let o = &e.inner.opts;
        let live = |t_ms: u64, gear: Option<model::Gear>, speed: f64, charging: bool| live_can::LiveCanNow {
            sample: model::Sample {
                t_ms,
                gear,
                speed_kmh: Some(speed),
                charging: Some(charging),
                charge_power_kw: charging.then_some(11.6),
                extra: model::SampleExtra {
                    energy_to_charge_kwh: charging.then_some(19.5),
                    ..model::SampleExtra::default()
                },
                ..model::Sample::default()
            },
            arrived_ms: now,
            age_ms: 0,
            frames: 10,
            seen: 0,
            gear_held: Some(model::Gear::P),
            charging_held: Some(charging),
            time_to_full_since_ms: None,
            lv: Default::default(),
            doing_since_ms: Some(t_ms),
            doing_odometer_km: None,
        };
        let shown = |view: &live_can::LiveCanNow, h: Option<&query::now::ChargeHistory>| {
            let mut n = stored.clone();
            query::now::shown_over(&mut n, view, h, now, o.live_now_fresh_ms, o.live_now_every_ms);
            n
        };
        let n = shown(&live(t0 + 20_000, Some(model::Gear::P), 1.6, true), Some(&h));
        assert_eq!((n.state, n.driving, n.live.as_ref().map(|l| l.state)), ("charging", false, Some("live")));
        assert_eq!(n.charge.power_kw.map(|p| (p.value, p.origin)), Some((11.6, model::Origin::SmoLive)));
        assert!(n.charge.to_full_kwh.is_some(), "{:?}", n.charge);
        // the charge stops; the car stays in P with a km/h or two, its gear in the newest frame or only held
        for (gear, speed) in [(Some(model::Gear::P), 1.6), (Some(model::Gear::P), 2.0), (None, 1.0)] {
            let n = shown(&live(t0 + 30_000, gear, speed, false), None);
            assert_eq!((n.state, n.driving), ("parked", false), "{gear:?} {speed}");
            assert!(n.charge.to_full_kwh.is_none(), "{:?}", n.charge);
        }
    }

    /// A named hold of a car for live work lets the car go only once its name is gone: while its name is being taken
    /// off (the holders' list busy), the car is still held.
    #[test]
    fn a_named_hold_lets_the_car_go_only_after_its_name() {
        let (e, car, _rt, _dir) = engine();
        let l = e.car_lock(car);
        let (have, has) = std::sync::mpsc::channel::<()>();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let a = {
            let (e, l) = (e.clone(), l.clone());
            std::thread::spawn(move || {
                let hold = e.lock_live_named(car, &l, "a test's hold");
                have.send(()).unwrap();
                let _ = wait.recv();
                drop(hold);
            })
        };
        has.recv().unwrap();
        assert_eq!(lock(&e.inner.car_holder).get(&car).map(|h| h.0.clone()).as_deref(), Some("a test's hold"));
        {
            // the holders' list busy: the hold's name cannot go yet, nor (so) the car
            let _list = lock(&e.inner.car_holder);
            drop(go);
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(
                matches!(l.try_lock(), Err(std::sync::TryLockError::WouldBlock)),
                "the car was let go while its holder's name stayed"
            );
        }
        a.join().unwrap();
        assert!(!lock(&e.inner.car_holder).contains_key(&car));
        let _free = lock(&l);
    }
}

#[cfg(test)]
mod latest_now_tests {
    use super::*;

    /// An engine of made-up cars, events kept `capacity` deep, no work of its own.
    fn engine(cars: usize, capacity: usize) -> (Engine, Vec<CarId>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let ids = (0..cars)
            .map(|i| {
                db.create_car(model::Car {
                    id: 0,
                    name: format!("Car {i}"),
                    vehicle_keys: Vec::new(),
                    preferred_key: None,
                    vin: None,
                    profile_setting: None,
                    time_zone: "UTC".into(),
                    time_zone_typed: Some(true),
                    efficiency_wh_km: None,
                    created_ms: 0,
                    inputs: Default::default(),
                })
                .unwrap()
                .id
            })
            .collect();
        let store = ingest::Store::new(data.join("can"), v);
        (Engine::new(db, store, Options { event_capacity: capacity, ..Options::default() }), ids, dir)
    }

    fn now(e: &Engine, car: CarId, shown_only: bool) -> Event {
        let view = query::now::shown_view(e, car).unwrap();
        Event::Now { car, now: Arc::new(view), shown_only, again: false, seq: 0 }
    }

    fn kept(e: &Engine) -> (Vec<(CarId, u64)>, bool) {
        let (l, seeded) = e.latest_nows();
        (l.into_iter().map(|(c, s, _)| (c, s)).collect(), seeded)
    }

    /// Each Now sent is numbered in order; the newest of each car is kept (a stored one, or one of the live values
    /// over it, the same object as sent; one sent again is not: the one before it stays); a car removed is let go;
    /// the stored Nows read at the start fill in only the cars none was sent of, and say so once all are read.
    #[test]
    fn the_newest_now_of_each_car_is_kept() {
        let (e, cars, _dir) = engine(3, 64);
        let mut rx = e.subscribe();
        e.emit(now(&e, cars[0], false));
        e.emit(now(&e, cars[0], true));
        e.emit(now(&e, cars[1], false));
        let view = query::now::shown_view(&e, cars[1]).unwrap();
        e.emit(Event::Now { car: cars[1], now: Arc::new(view), shown_only: false, again: true, seq: 0 });
        let sent: Vec<(u64, Arc<query::now::NowView>)> = std::iter::from_fn(|| match rx.try_recv() {
            Ok(Event::Now { seq, now, .. }) => Some((seq, now)),
            _ => None,
        })
        .collect();
        assert_eq!(sent.iter().map(|(s, _)| *s).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!(kept(&e), (vec![(cars[0], 2), (cars[1], 3)], false), "the newest, not the one sent again");
        let (l, _) = e.latest_nows();
        assert!(Arc::ptr_eq(&l[0].2, &sent[1].1), "the Now sent itself, no copy");
        assert_eq!(e.seed_latest_nows().unwrap().join().unwrap(), 1, "the one car none was sent of");
        assert_eq!(kept(&e), (vec![(cars[0], 2), (cars[1], 3), (cars[2], 0)], true));
        e.emit(Event::Fleet { car: cars[1], change: "removed", name: None });
        assert!(e.latest_nows().0.iter().all(|(c, _, _)| *c != cars[1]), "a car removed is let go");
        // a Now of it made before its removal and sent after, or the stored Nows read again: not kept
        e.emit(now(&e, cars[1], false));
        assert_eq!(e.seed_latest_nows().unwrap().join().unwrap(), 0, "the car removed is not read back in");
        assert!(e.latest_nows().0.iter().all(|(c, _, _)| *c != cars[1]), "nor kept from a late send");
        // one of the id added again is kept as any car
        e.emit(Event::Fleet { car: cars[1], change: "added", name: None });
        e.emit(now(&e, cars[1], false));
        assert!(e.latest_nows().0.iter().any(|(c, _, _)| *c == cars[1]), "a car added again is kept");
    }

    /// The start's quick hand-off makes and keeps each car's stored Now though no one listens yet (the server's
    /// forwarding listens once its web side is up): the streams that open later are sent it, numbered as sent.
    #[test]
    fn the_starts_own_nows_are_kept_with_no_one_listening() {
        let (e, cars, _dir) = engine(2, 64);
        assert_eq!(e.listeners(), 0);
        e.send_now(cars[0]);
        assert!(e.latest_nows().0.is_empty(), "a plain send with no one listening makes nothing");
        e.lane_hand_fresh(&cars);
        let (mut got, seeded) = kept(&e);
        assert_eq!(got.iter().map(|(c, _)| *c).collect::<Vec<_>>(), cars, "each car's, sent and kept");
        assert!(!seeded);
        // (a few at once: in either order)
        got.sort_by_key(|(_, s)| *s);
        assert_eq!(got.iter().map(|(_, s)| *s).collect::<Vec<_>>(), [1, 2], "numbered as sent");
    }

    /// After a restart, the start's sends of the cars' stored Nows run side by side, a few at a time: 24 cars whose
    /// Nows each take a while to build all have theirs kept in far less time than one after another would take,
    /// never more at once than the bound, and the reading of the stored Nows after them is then complete with none
    /// left to read (a stream that opens is sent every car's).
    #[test]
    fn the_starts_nows_are_built_side_by_side_a_few_at_a_time() {
        const CARS: usize = 24;
        const PAUSE_MS: u64 = 100;
        let (e, cars, _dir) = engine(CARS, 64);
        e.set_start_now_pause_for_tests(PAUSE_MS);
        let began = std::time::Instant::now();
        e.lane_hand_fresh(&cars);
        let took = began.elapsed();
        let (peak, bound) = e.start_nows_peak_for_tests();
        assert!((2..=8).contains(&bound), "the bound: {bound}");
        assert!(peak >= 2, "side by side: {peak} at most at once");
        assert!(peak <= bound, "never more than {bound} at once: {peak}");
        let serial = std::time::Duration::from_millis(PAUSE_MS * CARS as u64);
        assert!(took < serial, "{took:?}, not less than one after another ({serial:?})");
        let (got, _) = kept(&e);
        assert_eq!(got.iter().map(|(c, _)| *c).collect::<Vec<_>>(), cars, "every car's kept");
        let mut seqs: Vec<u64> = got.iter().map(|(_, s)| *s).collect();
        seqs.sort_unstable();
        assert_eq!(seqs, (1..=CARS as u64).collect::<Vec<_>>(), "each sent once, numbered as sent");
        // (as at a start: the reading of the stored Nows goes on with the cars the hand-off left, none here)
        e.inner.fresh_sent.store(true, Ordering::SeqCst);
        assert_eq!(e.seed_latest_nows().unwrap().join().unwrap(), 0, "none left to read");
        assert!(e.latest_nows().1, "complete");
        assert!(!e.latest_nows_coming(), "the reading ended");
    }

    /// The engine stopping: the start's sends take no next car (each thread ends after the car it has).
    #[test]
    fn the_starts_nows_end_once_the_engine_is_stopping() {
        const CARS: usize = 24;
        let (e, cars, _dir) = engine(CARS, 64);
        let threads = e.start_nows_peak_for_tests().1;
        assert!(threads < CARS, "more cars than threads: {threads}");
        // (each thread takes a car and waits at the gate; the stop comes once all have one)
        e.hold_start_nows_for_tests(true);
        let e2 = e.clone();
        let cars2 = cars.clone();
        let hand = std::thread::spawn(move || e2.lane_hand_fresh(&cars2));
        let start = std::time::Instant::now();
        while e.start_nows_running_for_tests() < threads {
            assert!(start.elapsed() < std::time::Duration::from_secs(60), "the threads never all took a car");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        e.inner.stopping.store(true, Ordering::SeqCst);
        e.hold_start_nows_for_tests(false);
        hand.join().unwrap();
        let (got, _) = kept(&e);
        assert_eq!(got.len(), threads, "the cars under way at the stop alone, none taken after it");
        assert_eq!(e.start_nows_running_for_tests(), 0, "all ended");
    }

    /// The engine of a server whose data moved away builds no car's Now of its own (it reads the car's store):
    /// the reading of the stored Nows reads none and is not complete, and a send, even the start's kept one, makes
    /// none.
    #[test]
    fn a_moved_away_engine_builds_no_now_of_its_own() {
        let (e, cars, _dir) = engine(2, 64);
        e.set_moved_away();
        let _rx = e.subscribe();
        assert_eq!(e.seed_latest_nows().unwrap().join().unwrap(), 0, "no car read");
        e.send_now(cars[0]);
        e.lane_hand_fresh(&cars);
        assert_eq!(kept(&e), (vec![], false), "none made, and the reading not complete");
    }

    /// The reading of the stored Nows is a writer while it reads a car (a read may write the car list): a stop
    /// waits for the car under way, and the next car is not read once the engine is stopping.
    #[test]
    fn a_stop_waits_for_the_stored_now_read_under_way_and_ends_the_reading() {
        let (e, _cars, _dir) = engine(2, 64);
        // (the reading waits on the kept Nows, a writer held, until the stop has looked)
        let held = lock(&e.inner.latest_now);
        let seeding = e.seed_latest_nows().unwrap();
        let start = std::time::Instant::now();
        while e.writers_running() == 0 {
            assert!(start.elapsed() < std::time::Duration::from_secs(60), "the reading never held a writer");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(e.stop_writers_quietly(std::time::Duration::from_millis(20)), 1, "the stop waits for it");
        drop(held);
        assert_eq!(seeding.join().unwrap(), 1, "the car under way only");
        assert_eq!(e.writers_running(), 0);
        let (l, seeded) = e.latest_nows();
        assert_eq!((l.len(), seeded), (1, false), "not every car read");
    }

    /// A burst of the jobs' progress, far more than the events kept, never makes a reader of the Nows miss one: the
    /// jobs go on a broadcast of their own.
    #[test]
    fn a_burst_of_job_progress_never_crowds_a_now_out() {
        let (e, cars, _dir) = engine(1, 4);
        let mut rx = e.subscribe();
        let mut jobs = e.subscribe_jobs();
        e.emit(now(&e, cars[0], false));
        for done in 0..100 {
            e.emit(Event::Job { job: 1, car: None, status: JobStatus::Running, done, total: 100 });
        }
        assert!(matches!(rx.try_recv(), Ok(Event::Now { seq: 1, .. })), "the Now, not lagged");
        assert!(matches!(rx.try_recv(), Err(broadcast::error::TryRecvError::Empty)), "no job on it");
        assert!(matches!(jobs.try_recv(), Err(broadcast::error::TryRecvError::Lagged(_))), "the jobs' own");
    }
}
