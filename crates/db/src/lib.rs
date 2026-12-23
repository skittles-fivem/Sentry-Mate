//! Sentry Mate's storage for everything derived from the CAN Bridge's logs (the logs themselves are kept by
//! `ingest`): drives, charges, state spans, updates, 1 Hz samples and charge curves per car; the car list with a
//! summary of each car; places; settings; a key/value store for the other parts; backups.
//!
//! # Any number of cars
//!
//! There is no limit on cars, and thousands must run on a modest server, so:
//!
//! - **A folder per car** (`db/cars/<id>/`), opened when used and kept in a bounded cache of recently used cars
//!   (at most 256 MiB of open tables, and 1024 cars: room for a whole fleet, so the bytes are the limit that counts;
//!   fewer cars when the process's limit of open files is low, as each open table keeps its journal open):
//!   nothing loads all cars, and a request about one car reads only that car's files, only the ones it needs. A
//!   table read again checks the car's summary against the fleet as the disk holds it, writing (and waiting for a
//!   write of) the fleet only when they differ; `/system/health` counts the cars opened and tables read in the last
//!   minute (a cache too small for the fleet shows there as cars opened again and again).
//! - **A lock per car**: different cars are read and written at the same time; one car's writes are one at a time.
//! - **Nothing is rewritten whole as it grows**: every table is a sealed snapshot plus an append-only journal of
//!   changes, folded into a new snapshot once the journal is about as big as the state, so a write costs a small
//!   constant factor of its own size however long the history. A day of a series is also folded once its journal
//!   has 256 entries, so a read of the day replays that many at most: a few points written to a big day then also
//!   cost a 256th of writing the day again.
//! - **The fleet without opening cars**: the car list and a small summary per car (name, CAN keys, latest Now, last
//!   activity, counts and totals of distance, energy and charge added) are kept up to date as rows change, in one
//!   global table, so listing, searching (name or key, any part) and paging (newest activity first, by cursor)
//!   through thousands of cars touches no car's folder. This summary is the one thing held for every car: about
//!   560 bytes each as stored.
//!
//! Measured with 2,000 synthetic cars (`tests/scale.rs`, release build): reopening the db 8 ms, the whole fleet
//! paged 50 at a time 0.8 ms, a search 0.12 ms, one car's states and samples 0.08 ms, never more than 64 cars open,
//! and listing the fleet opened no car.
//!
//! # Layout (all under the data folder, every file sealed)
//!
//! ```text
//! db/fleet.snap, db/fleet.log                  cars and their summaries
//! db/places.*, db/settings.*                   shared small tables
//! db/kv/                                       the key/value store (names hashed, see kv)
//! db/cars/<id>/drives.* charges.* states.* updates.*   a car's tables (snapshot + journal)
//! db/cars/<id>/seg/<series>.<can|tesla-api|teslamate>/<YYYY-MM-DD>.*     its time series per UTC day (see segment)
//! db/cars/<id>/seg/<series>.<can|tesla-api|teslamate>/<YYYY-MM>.pack     a finished month's days in one file
//! db/cars/<id>/meta                            how far its days are settled
//! ```
//!
//! # Security
//!
//! Everything is sealed with the vault before it touches the disk, temporary files and journals included (labels
//! are the file's path under the data folder, so a file moved elsewhere doesn't open). Nothing is ever written in
//! the clear. Every file carries the format version; a file of another version, or one damaged, is reported with
//! its name, never read as empty. So is a file that is gone where it can be told: a table whose files are missing
//! while the car's summary counts rows in it, a fleet missing while cars' folders are there. Values JSON can't hold
//! (NaN, infinities) are refused when written, not lost when read back. Writes are crash-safe: whole files go to a
//! sealed temporary file (owner-only, like every db file), are synced and renamed; journals drop only a
//! half-written last entry.
//!
//! # Compression
//!
//! Segment days are columns (each field its own column: times as delta-of-delta varints, floats as exact scaled
//! integers where the values allow it, else XOR with the previous value; see [`segment`]), then compressed, then
//! sealed. Measured on realistic synthetic days (1 Hz, values quantized the way the car's DBC factors make them,
//! parked noise taken from a real parked minute), release build, one core:
//!
//! | day | points | columns | brotli q4 | q6 | q9 | **q10** | q11 | deflate 9 | lz4 | xz (lzma-rs) |
//! |---|---|---|---|---|---|---|---|---|---|---|
//! | driving (3 drives, an AC charge) | 19,800 | 614 KB | 85 KB | 82 KB | 81 KB | **73 KB** | 72 KB | 91 KB | 133 KB | 614 KB |
//! | parked, mostly asleep | 3,600 | 94 KB | 4.7 KB | 4.8 KB | 4.7 KB | **4.1 KB** | 4.1 KB | 5.1 KB | 8.5 KB | 94 KB |
//! | parked, awake 24 h | 86,400 | 2.2 MB | 91 KB | 96 KB | 95 KB | **84 KB** | 83 KB | 104 KB | 179 KB | 2.2 MB |
//! | its charge curve | 10,800 | 76 KB | 11.7 KB | 11.7 KB | 11.6 KB | **10.8 KB** | 10.5 KB | 12.3 KB | 22 KB | 76 KB |
//!
//! Encoding, MB of columns a second: brotli q4 63-218, q6 28-87, q9 6-24, q10 2-6, q11 0.3-3; deflate 9 15-70; lz4
//! 950-4,000. Decoding: brotli 160-730, deflate 580-2,300, lz4 1,700-3,900. lzma-rs's encoder stores without
//! compressing. A window of 22 or 24 bits makes no difference (a day fits in 4 MiB). The driving day as JSON is
//! 14 MB (419 KB with brotli 9): the columns matter most; before the two encodings that are exact only where the
//! data allows (a factor found in the data, power worked out from V × I), the same day was 190 KB at q11.
//!
//! Picked: **brotli**, the smallest by a clear margin and fast enough to read. Journal entries (a window written
//! every minute) at q4; snapshots folded while writing at q6; finished days packed by [`Db::settle`] at q10 (10%
//! smaller than q9; a quarter to half a second per day; q11 gains 1% more at 2-4 times the time). A whole driving
//! day reads (unpack and decode, every field) in about 7 ms; the largest possible day (86,400 points, awake all
//! day) in about 25 ms, some 19 ms of it the system handing over the 43 MB its points take in memory; the 4 fields
//! a chart shows of that day read in about 8 ms ([`Db::read_fields`]).
//!
//! Finished months are then packed into one file a series ([`Db::compact_series`], see [`segment`]): the days'
//! compressed bytes as they are, so nothing is unpacked or compressed again and every value reads as before. What
//! it saves is what files cost: each takes whole blocks on disk and carries the vault's overhead, and many days are
//! tiny. Measured on a made-up year of history of one car (8 series, 4.9 million points, every day settled): 1,843
//! files of 11.6 MB taking 16.9 MB on disk become 187 files taking 12.1 MB; the pass took 0.2 s in 34 steps, none
//! holding the car's lock longer than 18 ms; reading every point takes the same 3 s before and after.
//!
//! Finished days are then made as small as they go (2026-11-23, docs/plans/storage.md, "The stored series"): the
//! small columns ([`segment::encode_small`]: scales for values converted from miles and °F, a scaled column that
//! keeps its few odd values beside it, floats with any digits as integer deltas of their bits; brotli 11), and a
//! month's days packed together in runs of about 2 MiB of columns, each run one stream. Every day written again is
//! read back from the disk and compared with its points bit for bit before it replaces anything. Measured on a
//! made-up history of one car (9 series, 5.1 million points): 11.7 MB of series become 1.8 MB; a first pass takes
//! about 2 minutes of one core in steps that hold the car's lock for up to 3 s; reading every point takes 3.5 s
//! (4.0 s before).

mod backup;
mod cars;
mod codec;
mod error;
mod file;
mod fleet;
mod global;
mod group;
mod journal;
mod kv;
mod logged;
mod met;
mod plain;
mod readonly;
mod rows;
mod salvage;
pub mod segment;
mod shadow;
mod table;

pub use backup::{BackupReport, RestoreReport};
pub use codec::Level;
pub use error::{Error, Result};
pub use file::{FORMAT_VERSION, allocated};
pub use fleet::{FleetCursor, FleetEntry, FleetPage, FleetQuery, Summary};
pub use kv::{AfterWrite, BUNDLE_TARGET, Kv, KvCompacted, KvObserver, KvUsage, MAX_VALUE, WhileListing, Wrote};
pub use readonly::{DayRead, Reader, TRIES as READ_TRIES};
pub use rows::{Cursor, Item, MAX_PAGE, Order, Page, Query, StateRow, Table, Tally, Totals, UpdateRow};
pub use salvage::{JournalPart, Salvage, SnapshotPart};
pub use segment::{DAY_MS, DayInfo, END_MS, Fields, Point, Skipped, keeping_days, soc_basis_of};
pub use shadow::{AdoptPrep, AdoptProgress, SETTLED_COPY_FILES, ShadowReport};

use cars::{CarData, OpenCars};
use file::{Ctx, Which};
use fleet::{Fleet, FleetOp};
use global::{PlaceOp, Places, SettingOp, Settings};
use group::GroupLog;
use journal::Files;
use logged::LoggedFile;
use model::{Car, CarId, ChargePoint, Now, Place, PlaceId, Sample, Source, Stream};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use table::{Batch, TimeTable};
use vault::Vault;

/// What [`Db::fleet_sync_hook`] runs (tests only).
#[doc(hidden)]
pub type FleetSyncHook = group::SyncHook;

thread_local! {
    /// [`waiting_at_most`]: until when a use of a car on this thread waits for another use of the car to end.
    static WAIT_UNTIL: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    /// Whether a use of a car on this thread was refused ([`Error::Busy`]) since [`waiting_at_most`] began.
    static GAVE_UP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`waiting_at_most_by`]: past this a use of a car on this thread waits for no other use of the car.
    static HARD_UNTIL: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    /// The time uses of a car on this thread waited for the car's store, and held it, since the thread began (µs):
    /// what [`store_time`] tells apart.
    static STORE_WAITED_US: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static STORE_HELD_US: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How long the uses of cars' stores made by a piece of work waited for the stores and held them ([`store_time`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreTime {
    pub waited_us: u64,
    pub held_us: u64,
}

/// Runs `f`, and how long the uses of cars' stores it made on this thread waited for them (another use holding the
/// car) and held them, in all. A refused use ([`waiting_at_most`]) counts its wait. Nested, the outer one counts the
/// inner one's too.
pub fn store_time<R>(f: impl FnOnce() -> R) -> (R, StoreTime) {
    let (w0, h0) = (STORE_WAITED_US.get(), STORE_HELD_US.get());
    let r = f();
    let t = StoreTime {
        waited_us: STORE_WAITED_US.get().saturating_sub(w0),
        held_us: STORE_HELD_US.get().saturating_sub(h0),
    };
    (r, t)
}

fn us_of(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

/// A use of a car that holds it this long is logged, with what it was (a long hold keeps every other use waiting).
const LONG_HOLD: std::time::Duration = std::time::Duration::from_secs(1);

/// What a step of compaction says it is when it holds a car long ([`Db::compact_series_for`]).
const COMPACTION_HOLD: &str = "a step of storage compaction";

/// Holds of a car by a step of compaction ([`COMPACTION_HOLD`]) that began and that ended, counted once
/// [`Db::compaction_holds_for_tests`] was first asked (tests only: what a use is, is not looked at otherwise).
#[derive(Default)]
struct HoldCount {
    on: AtomicBool,
    began: AtomicU64,
    ended: AtomicU64,
}

#[cfg(test)]
thread_local! {
    /// [`LONG_HOLD`] on this thread (tests: every use logged).
    static LONG_HOLD_HERE: std::cell::Cell<Option<std::time::Duration>> = const { std::cell::Cell::new(None) };
}

fn long_hold() -> std::time::Duration {
    #[cfg(test)]
    if let Some(d) = LONG_HOLD_HERE.get() {
        return d;
    }
    LONG_HOLD
}

/// Runs `f`, every use of a car's store it makes on this thread waiting until `wait` has passed at most for another
/// use of that car to end: past it the use is refused ([`Error::Busy`]), not waited for. Returns what `f` returned and
/// whether any use was refused (then `f`'s result says less than a read with no limit would have, whatever it is).
/// For readers that must answer at once whatever long work holds the car (the car's Now on the live stream), and
/// have something else to answer with.
pub fn waiting_at_most<R>(wait: std::time::Duration, f: impl FnOnce() -> R) -> (R, bool) {
    // (within a [`waiting_at_most_by`], its deadline stands)
    waiting_at_most_by(wait, HARD_UNTIL.get(), f)
}

/// [`waiting_at_most`], every wait for a car's store also ending by `deadline`: once it has passed, a further use of
/// a car's store `f` makes takes it only when it is free at once, and is refused ([`Error::Busy`]) when another use
/// holds it. A free store is never refused: a read made of several uses (the days of a series, one hold of the car
/// each) goes on to its end while nothing else holds the car. A use under way when it passes runs to its end too.
pub fn waiting_at_most_by<R>(
    wait: std::time::Duration,
    deadline: Option<std::time::Instant>,
    f: impl FnOnce() -> R,
) -> (R, bool) {
    struct Back(Option<std::time::Instant>, bool, Option<std::time::Instant>);
    impl Drop for Back {
        fn drop(&mut self) {
            WAIT_UNTIL.set(self.0);
            GAVE_UP.set(self.1);
            HARD_UNTIL.set(self.2);
        }
    }
    let _back = Back(
        WAIT_UNTIL.replace(Some(std::time::Instant::now() + wait)),
        GAVE_UP.replace(false),
        HARD_UNTIL.replace(deadline),
    );
    let r = f();
    (r, GAVE_UP.get())
}

/// Compresses bytes as the db does (for measurements).
#[doc(hidden)]
pub fn compress(data: &[u8], level: Level) -> Result<Vec<u8>> {
    codec::compress(data, level)
}

#[doc(hidden)]
pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    codec::decompress(data)
}

/// Where a simulated crash stops the work (for tests: see [`Db::crash_at`]).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Crash {
    /// A whole file's sealed temporary copy is written and synced, not yet renamed into place.
    BeforeRename,
    /// A new snapshot is in place; the journal it replaces is not yet removed.
    BeforeJournalRemoved,
    /// A car's table is written; its summary in the fleet is not yet.
    BeforeSummary,
    /// A pack (a month of days, a bundle of key/value records) is in place; the loose files it took in are not yet
    /// removed.
    BeforeLooseRemoved,
    /// A switch to a shadow's car ([`Db::adopt_car`]): the old folder is moved out, the new one not yet in.
    BetweenSwapRenames,
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Cars kept open at most (a car in use is never dropped, so a few more can be open for a moment). By default
    /// room for a whole fleet (1024): [`Options::max_open_bytes`] is the limit that counts. A count below the fleet
    /// had every car's lane, send and tick open a car another had just dropped (with 256 cars and 64 open: about
    /// 1850 car openings and 3700 tables read again a minute, each a check of the car's summary). Fewer when the
    /// process may not open enough files for that many cars' journals ([`open_cars_for`]; the server raises its soft
    /// limit to the hard one at start).
    pub max_open_cars: usize,
    /// Bytes of open tables at most, across the open cars (a car's tables are about 120 KB).
    pub max_open_bytes: u64,
    /// Bytes of day snapshots kept opened and unpacked at most (days read again soon, by the same page or the next):
    /// a quarter of the memory free for them, up to this (`db/src/plain.rs`); 0 keeps none.
    pub max_cached_bytes: u64,
    /// A journal is folded into its snapshot once it has at least this many bytes (and about as many as the
    /// snapshot), a series day's also once it has 256 entries, whatever their bytes.
    pub fold_min_bytes: u64,
    /// Compression: journal entries, snapshots folded while writing, finished days.
    pub hot: Level,
    pub warm: Level,
    pub cold: Level,
    /// Finished days are kept in their smallest form by [`Db::settle`] and [`Db::compact_series`]: the columns of
    /// [`segment::encode_small`], compressed at `small`. `false`: as servers before 2026-11-23 wrote them (the
    /// quick columns at `cold`), for tests of folders they left.
    pub small_columns: bool,
    pub small: Level,
    /// The days of a finished month are packed together, in runs of about this many bytes of columns compressed as
    /// one ([`segment`], "pack"): a day is then read by unpacking its run. 0: each day by itself (and with
    /// `small_columns` off).
    pub group_bytes: usize,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            max_open_cars: 1024,
            max_open_bytes: 256 << 20,
            max_cached_bytes: 4 << 30,
            fold_min_bytes: 64 << 10,
            hot: Level::HOT,
            warm: Level::WARM,
            cold: Level::COLD,
            small_columns: true,
            small: Level::SMALL,
            group_bytes: 2 << 20,
        }
    }
}

/// How the db is doing (for health pages and tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub cars: usize,
    /// About how much memory the fleet (every car's record and summary) takes: its size as stored, uncompressed.
    pub fleet_bytes: u64,
    pub open_cars: usize,
    pub open_bytes: u64,
    /// Cars opened since the db was opened.
    pub cars_opened: u64,
    /// Tables read from disk since the db was opened.
    pub tables_read: u64,
    /// Cars opened, and tables read from disk, in the last minute (a car dropped and opened again soon after, again
    /// and again, shows here: too few cars or bytes allowed open for the fleet).
    pub cars_opened_last_min: u64,
    pub tables_read_last_min: u64,
    /// Tables read whose check of the car's summary agreed with the fleet as the disk holds it, so it wrote nothing
    /// and waited for no write of the fleet ([`Db::table`]).
    pub table_checks_unwritten: u64,
    /// Cars kept open at most: [`Options::max_open_cars`], fewer when the process's limit of open files
    /// ([`open_cars_for`]) leaves too few for that many cars' journals.
    pub max_open_cars: usize,
    /// The days of the time series kept in memory as read last (the cache of unpacked day snapshots): their bytes,
    /// how many, what the cache may hold now (a share of the memory free, at most the cap), which bound set that
    /// (`"host"`: the machine's available memory, `"container"`: the process's memory cgroup leaves less, `"cap"`,
    /// `"unknown"`: the memory free can't be read) and its cap ([`Options::max_cached_bytes`]).
    pub cache_bytes: u64,
    pub cache_entries: usize,
    pub cache_limit_bytes: u64,
    pub cache_limit_from: &'static str,
    pub cache_cap_bytes: u64,
    /// Changes of the fleet (cars' records and summaries) since the db was opened, and the writes of its journal
    /// that carried them (one sync each: the changes waiting while one is written go together in the next), and the
    /// most changes one write carried.
    pub fleet_commits: u64,
    pub fleet_syncs: u64,
    pub fleet_max_batch: u64,
}

/// Rows removed by [`Db::delete_window`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Deleted {
    pub drives: usize,
    pub charges: usize,
    pub states: usize,
    pub updates: usize,
}

/// What [`Db::settle`] packed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settled {
    pub tables: usize,
    pub days: usize,
    /// [`Db::settle_for`] stopped at its time with work left: call again.
    pub more: bool,
}

/// What a step of [`Db::compact_series`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeriesCompacted {
    /// Days whose journal was folded in, or whose snapshot was packed again at the cold level.
    pub days_folded: usize,
    /// Days taken into (or dropped from) their month's pack.
    pub days_packed: usize,
    /// Days of a month's pack written again in the small form, or together with their neighbours.
    pub days_recoded: usize,
    /// There is more to do: call again.
    pub more: bool,
}

/// What a car's data is at, in this process: each number moves on (to a value never used before) when that part
/// changes. In memory only, starting again at a restart: for caches kept in memory, keyed by what they were made
/// from ([`Db::version`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Version {
    /// The car's live rows and points (SMO, the APIs, local TeslaMate) and its record.
    pub live: u64,
    /// Its imported rows and points (TeslaMate's, TeslaFi's) and its record.
    pub imported: u64,
    /// The places and the server's settings (every car's answers name places).
    pub shared: u64,
    /// The car's charges and charge points, of any source, and its record: unlike [`Version::live`] it stays the
    /// same while the car only streams samples or writes its drives and states.
    pub charges: u64,
    /// The car's rows of drives and charges, of any source, and its record: neither samples and charge points nor
    /// states move it.
    pub rows: u64,
}

/// The counters behind [`Version`].
#[derive(Default)]
struct Versions {
    next: AtomicU64,
    /// Each car's live, imported, charges and rows numbers.
    cars: Mutex<HashMap<CarId, (u64, u64, u64, u64)>>,
    shared: AtomicU64,
}

impl Versions {
    /// A write that may touch any of the car's data (its charges too).
    fn bump(&self, car: CarId, live: bool, imported: bool) {
        self.bump_of(car, live, imported, true, true);
    }

    /// A write of rows of `table`.
    fn bump_rows(&self, car: CarId, live: bool, imported: bool, table: Table) {
        let charges = table == Table::Charges;
        self.bump_of(car, live, imported, charges, charges || table == Table::Drives);
    }

    /// A write of the car's live or imported data that touches its charges or charge points only when `charges`, and
    /// its rows of drives or charges only when `rows`.
    fn bump_of(&self, car: CarId, live: bool, imported: bool, charges: bool, rows: bool) {
        let n = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let mut m = self.cars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = m.entry(car).or_default();
        if live {
            e.0 = n;
        }
        if imported {
            e.1 = n;
        }
        if charges {
            e.2 = n;
        }
        if rows {
            e.3 = n;
        }
    }

    fn bump_shared(&self) {
        let n = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.shared.store(n, Ordering::Relaxed);
    }

    fn of(&self, car: CarId) -> Version {
        let m = self.cars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (live, imported, charges, rows) = m.get(&car).copied().unwrap_or_default();
        Version { live, imported, shared: self.shared.load(Ordering::Relaxed), charges, rows }
    }
}

struct Inner {
    versions: Versions,
    ctx: Arc<Ctx>,
    dir: PathBuf,
    /// Written with group commit, read without waiting for a write (see [`group`]).
    fleet: GroupLog<Fleet>,
    places: Mutex<Option<LoggedFile<Places>>>,
    settings: Mutex<Option<LoggedFile<Settings>>>,
    kv: Kv,
    cars: OpenCars,
    tables_read: AtomicU64,
    tables_read_min: cars::PerMinute,
    table_checks_unwritten: AtomicU64,
    /// The cars' files found damaged since the db was opened ([`Db::damaged`]).
    damaged: Mutex<BTreeMap<String, DamagedFile>>,
    /// The damage reads met ([`Db::damage_met`], [`Db::damage_key`]).
    met: met::Met,
    /// The cars whose summary's last activity from their points' writes is held ([`Db::hold_bumps`]): how many
    /// hold it, and the newest activity held.
    bumps_held: Mutex<HashMap<CarId, (u32, Option<u64>)>>,
    /// The cars' holds by compaction (tests only, [`Db::compaction_holds_for_tests`]).
    compaction_holds: HoldCount,
    /// Tests: the next uses of a car made within a deadline ([`waiting_at_most_by`]) hold the store this much longer
    /// ([`Db::slow_deadline_uses_for_tests`]): the car, how long, how many uses yet.
    slow_uses: Mutex<Option<(CarId, std::time::Duration, u32)>>,
    /// Whether `slow_uses` has uses left (tests): a use takes its lock only then.
    slow_armed: AtomicBool,
}

/// A car's last activity from its points' writes held in memory ([`Db::hold_bumps`]), written by
/// [`BumpHold::write`] or as it is dropped.
pub struct BumpHold {
    db: Db,
    car: CarId,
}

impl BumpHold {
    /// Writes the activity held to the car's summary (one commit of the fleet for all the writes since the last), and
    /// holds on.
    pub fn write(&self) -> Result<()> {
        let at = match lock(&self.db.inner.bumps_held)?.get_mut(&self.car) {
            Some(h) => h.1.take(),
            None => None,
        };
        match at {
            Some(at) => self.db.bump(self.car, &Tally::default(), Some(at)),
            None => Ok(()),
        }
    }
}

impl Drop for BumpHold {
    fn drop(&mut self) {
        let at = {
            let mut m = self.db.inner.bumps_held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match m.get_mut(&self.car) {
                Some(h) if h.0 > 1 => {
                    h.0 -= 1;
                    None
                }
                Some(_) => m.remove(&self.car).and_then(|h| h.1),
                None => None,
            }
        };
        // (what was not written yet: written now, an error left for the next write of the car to make good, as a
        // crash between a write and its summary would)
        if let Some(at) = at {
            let _ = self.db.bump(self.car, &Tally::default(), Some(at));
        }
    }
}

/// A file of a car that was found damaged when something read it ([`Db::damaged`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamagedFile {
    pub car: CarId,
    /// Its path under the data folder (`db/cars/7/drives.snap`).
    pub file: String,
    pub why: String,
    /// When it was first found so (ms since 1970).
    pub since_ms: u64,
    /// Whether everything in it is made again from the stored CAN logs (a series of decoded samples or charge
    /// points: a rebuild of the car replaces it), as opposed to a table or an import's or an API's series, which
    /// also hold what no log gives.
    pub from_logs: bool,
}

/// The db. Cheap to clone; share it between threads.
#[derive(Clone)]
pub struct Db {
    inner: Arc<Inner>,
}

/// A file (its path under the data folder) of a car's series that is made from the stored CAN logs
/// (`seg/<series>.can`): its series folder, its name and the time it covers.
fn can_series_file(car: CarId, file: &str) -> Option<(&str, &str, (u64, u64))> {
    let rest = file.strip_prefix("db/cars/")?.strip_prefix(&car.to_string())?.strip_prefix("/seg/")?;
    let (series, name) = rest.split_once('/')?;
    let can = series.rsplit_once('.').is_some_and(|(_, stream)| stream == Stream::Smo.dir_name());
    segment::file_span(name).filter(|_| can).map(|span| (series, name, span))
}

fn lock<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    m.lock().map_err(|_| Error::invalid("a lock was left by a crashed thread; restart Sentry Mate"))
}

/// The last row with each id (a batch naming an id twice keeps the last).
fn dedup<T: Item>(rows: &[T]) -> Vec<T> {
    let mut last: HashMap<u64, usize> = HashMap::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        last.insert(r.id(), i);
    }
    rows.iter().enumerate().filter(|(i, r)| last.get(&r.id()) == Some(i)).map(|(_, r)| r.clone()).collect()
}

fn check_rows<T: Item>(car: CarId, rows: &[T]) -> Result<()> {
    if let Some(r) = rows.iter().find(|r| r.car() != car) {
        return Err(Error::invalid(format!("row {} of {} is for car {}, not {car}", r.id(), T::TABLE.name(), r.car())));
    }
    if let Some(r) = rows.iter().find(|r| !storable(*r)) {
        return Err(Error::invalid(format!(
            "row {} of {} has a value that can't be kept (a number that isn't finite)",
            r.id(),
            T::TABLE.name()
        )));
    }
    Ok(())
}

/// Whether a value comes back from its stored form as it is. JSON has no NaN or infinity: serde writes them as
/// `null`, which reads back as `None` (a value silently lost) or, for a plain `f64` such as a position's
/// latitude, doesn't read at all, and the whole file would then be reported damaged.
fn storable<T: serde::Serialize + serde::de::DeserializeOwned + PartialEq>(v: &T) -> bool {
    serde_json::to_vec(v).ok().and_then(|b| serde_json::from_slice::<T>(&b).ok()).is_some_and(|back| back == *v)
}

fn check_storable<T: serde::Serialize + serde::de::DeserializeOwned + PartialEq>(v: &T, what: &str) -> Result<()> {
    match storable(v) {
        true => Ok(()),
        false => Err(Error::invalid(format!("{what} has a value that can't be kept (a number that isn't finite)"))),
    }
}

/// Cars kept open at most, given the process's soft limit of open files (`None`: no limit): an open car's tables hold
/// a file each for their journals (up to 4), and the live streams, uploads and the rest need files too, so at most an
/// eighth of the limit (never fewer than 16) and never more than `wanted`. A server under a service's default limit
/// of 1024 that could not raise it keeps 128 cars open, not 1024 cars' 4096 journals.
pub fn open_cars_for(wanted: usize, files_limit: Option<u64>) -> usize {
    match files_limit {
        Some(l) => wanted.min(usize::try_from(l / 8).unwrap_or(usize::MAX).max(16)),
        None => wanted,
    }
}

impl Db {
    /// Opens (or starts) the db in `<data>/db`.
    pub fn open(data: &Path, vault: Arc<Vault>, opts: Options) -> Result<Db> {
        let dir = data.join("db");
        std::fs::create_dir_all(dir.join("cars"))?;
        let cars = OpenCars::new(open_cars_for(opts.max_open_cars, vault::open_files_limit()), opts.max_open_bytes);
        let ctx = Arc::new(Ctx::new(vault, data.to_path_buf(), opts));
        // a switch to a shadow's car a crash cut off (before the trash goes: the old folder waits there)
        let placed = shadow::finish_adopt(&ctx, &dir)?;
        // cars (and a shadow) removed before a crash finished deleting them, once what was renamed out of the way is
        // so on the disk too
        let trash = dir.join("trash");
        if trash.exists() {
            match placed.and_then(|()| vault::disk::sync_dir(data)) {
                Ok(()) => vault::disk::remove_tree(&trash)?,
                // (never a server that does not start for it: what is there may be the only copy on the disk, so it
                // stays until an open that can tell)
                Err(e) => tracing::warn!(
                    "what waits in the db's trash stays, the disk refused to write what it waits for: {e}"
                ),
            }
        }
        let files = Files::named(&dir, "fleet");
        if !files.snap.exists() && !files.log.exists() && std::fs::read_dir(dir.join("cars"))?.next().is_some() {
            // opened as empty, the next car made would get the first car's id, and its folder
            return Err(Error::Damaged {
                file: ctx.label(&files.snap),
                why: "is missing, but there are cars' folders: put it back (or restore a backup)".into(),
            });
        }
        let fleet = LoggedFile::<Fleet>::load(&ctx, files)?;
        let kv = Kv::new(ctx.clone(), dir.join("kv"));
        Ok(Db {
            inner: Arc::new(Inner {
                versions: Versions::default(),
                ctx,
                dir,
                fleet: GroupLog::new(fleet),
                places: Mutex::new(None),
                settings: Mutex::new(None),
                kv,
                cars,
                tables_read: AtomicU64::new(0),
                tables_read_min: cars::PerMinute::new(),
                table_checks_unwritten: AtomicU64::new(0),
                damaged: Mutex::new(BTreeMap::new()),
                met: met::Met::default(),
                bumps_held: Mutex::new(HashMap::new()),
                compaction_holds: HoldCount::default(),
                slow_uses: Mutex::new(None),
                slow_armed: AtomicBool::new(false),
            }),
        })
    }

    /// What a car's data is at now (see [`Version`]).
    pub fn version(&self, car: CarId) -> Version {
        self.inner.versions.of(car)
    }

    /// Makes the next matching step fail as a crash would (tests only).
    #[doc(hidden)]
    pub fn crash_at(&self, at: Option<Crash>) {
        self.inner.ctx.set_crash(at);
    }

    /// Makes every file a switch to a shadow ([`Db::adopt_car`]) or a new shadow ([`Db::shadow`]) copies wait this
    /// long first, as a slow disk would (tests only).
    #[doc(hidden)]
    pub fn pause_copies(&self, per_file: std::time::Duration) {
        self.inner.ctx.set_copy_pause(u64::try_from(per_file.as_millis()).unwrap_or(u64::MAX));
    }

    /// Makes every sealed file written whole (a record of the key/value store and the like) wait this long once it is
    /// synced, before it takes its place, as a slow disk would (tests only; zero: no wait).
    #[doc(hidden)]
    pub fn pause_writes(&self, per_file: std::time::Duration) {
        self.inner.ctx.set_write_pause(u64::try_from(per_file.as_millis()).unwrap_or(u64::MAX));
    }

    /// Runs `hook` before each write of the fleet's journal, outside every lock, as part of the write (an error
    /// fails it); `None` removes it (tests only: to park, slow or fail the fleet's syncs).
    #[doc(hidden)]
    pub fn fleet_sync_hook(&self, hook: Option<FleetSyncHook>) {
        self.inner.fleet.set_hook(hook);
    }

    /// Lets go of the days kept opened that are over what the memory free now allows ([`Options::max_cached_bytes`]).
    /// A read of a day does it too; this is for while nothing is read.
    pub fn fit_cached_days(&self) {
        self.inner.ctx.plain.fit_now();
    }

    pub fn stats(&self) -> Stats {
        // (each last minute's count read before its total: never more than it)
        let tables_read_last_min = self.inner.tables_read_min.last_minute();
        let (open_cars, open_bytes, cars_opened, cars_opened_last_min) = self.inner.cars.stats();
        let cars = self.inner.fleet.read().map_or(0, |f| f.len());
        let fleet = self.inner.fleet.stats();
        let cache = self.inner.ctx.plain.stats();
        Stats {
            cars,
            fleet_bytes: fleet.weight,
            fleet_commits: fleet.commits,
            fleet_syncs: fleet.syncs,
            fleet_max_batch: fleet.max_batch,
            open_cars,
            open_bytes,
            cars_opened,
            tables_read: self.inner.tables_read.load(Ordering::Relaxed),
            cars_opened_last_min,
            tables_read_last_min,
            table_checks_unwritten: self.inner.table_checks_unwritten.load(Ordering::Relaxed),
            max_open_cars: self.inner.cars.max_cars(),
            cache_bytes: cache.bytes,
            cache_entries: cache.entries,
            cache_limit_bytes: cache.limit,
            cache_limit_from: cache.limit_from.as_str(),
            cache_cap_bytes: cache.cap,
        }
    }

    fn car_dir(&self, car: CarId) -> PathBuf {
        self.inner.dir.join("cars").join(car.to_string())
    }

    // ---- cars and the fleet ----

    fn check_keys(f: &Fleet, car: &Car) -> Result<()> {
        for k in &car.vehicle_keys {
            if let Some(other) = f.car_for_key(k).filter(|&o| o != car.id) {
                return Err(Error::KeyTaken { key: k.clone(), car: other });
            }
        }
        Ok(())
    }

    /// Adds a car; its id is given here (never reused). Returns the car as kept.
    pub fn create_car(&self, mut car: Car) -> Result<Car> {
        check_storable(&car, "the car")?;
        self.inner.fleet.write(&self.inner.ctx, 0, |f| {
            car.id = f.next_id;
            Db::check_keys(f, &car)?;
            // a new car's folder can't be there already: if it is, the fleet lost cars and the new one would get
            // another car's history
            let dir = self.car_dir(car.id);
            if dir.exists() {
                return Err(Error::Damaged {
                    file: self.inner.ctx.label(&dir),
                    why: "is there already for a new car (the fleet's files lost cars?)".into(),
                });
            }
            let e = FleetEntry { car: car.clone(), summary: Summary::default() };
            Ok((Some(FleetOp::Put(Box::new(e))), car))
        })
    }

    /// Changes a car's record (name, keys, settings); its summary stays.
    pub fn update_car(&self, car: Car) -> Result<()> {
        check_storable(&car, "the car")?;
        let id = car.id;
        self.inner.fleet.write(&self.inner.ctx, u64::from(id), |f| {
            let summary = f.get(car.id).ok_or(Error::NoSuchCar(car.id))?.summary.clone();
            Db::check_keys(f, &car)?;
            Ok((Some(FleetOp::Put(Box::new(FleetEntry { car, summary }))), ()))
        })?;
        self.inner.versions.bump(id, true, true);
        Ok(())
    }

    /// A keyed hash of `text` for `purpose` (hex), with a key made from the vault's (the same after a restart or a
    /// move): to tell values apart without keeping them, such as two cars' whole VINs.
    pub fn keyed_tag(&self, purpose: &[u8], text: &str) -> String {
        use hmac::{Hmac, KeyInit, Mac};
        let key = self.inner.ctx.vault.derive_key(purpose);
        let Ok(mut m) = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(&*key) else { return String::new() };
        m.update(text.as_bytes());
        m.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect()
    }

    // (reads of the fleet see what is on disk, and never wait for a write of it: see [`group`])

    pub fn car(&self, id: CarId) -> Result<Option<Car>> {
        Ok(self.inner.fleet.read()?.get(id).map(|e| e.car.clone()))
    }

    /// The id of every car, by id, read at one moment (a car whose activity changes meanwhile is not missed, as it
    /// can be by paging [`Db::fleet`]).
    pub fn car_ids(&self) -> Result<Vec<CarId>> {
        Ok(self.inner.fleet.read()?.ids())
    }

    /// A car and its summary.
    pub fn entry(&self, id: CarId) -> Result<Option<FleetEntry>> {
        Ok(self.inner.fleet.read()?.get(id).cloned())
    }

    /// The car a CAN Bridge key belongs to.
    pub fn car_for_key(&self, key: &str) -> Result<Option<CarId>> {
        Ok(self.inner.fleet.read()?.car_for_key(key))
    }

    /// Cars, most recently active first, searched and paged (see [`FleetQuery`]). Opens no car.
    pub fn fleet(&self, q: &FleetQuery) -> Result<FleetPage> {
        Ok(self.inner.fleet.read()?.query(q))
    }

    /// Removes a car and everything kept for it. Its files go first and its place in the fleet last, so a removal cut
    /// off anywhere is done again whole by the next call: a note of its switch to a shadow (dropped on the disk, or
    /// nothing else is done: it would put a folder back), its folder and what switches and earlier tries left of it
    /// in the trash, then the car itself. What is left of a car the fleet no longer has is removed too (`false` then).
    pub fn remove_car(&self, id: CarId) -> Result<bool> {
        let slot = self.inner.cars.get(id);
        let mut data = slot.lock();
        shadow::forget_switch(&self.inner.ctx, &self.inner.dir, id)?;
        data.unload();
        slot.set_weight(0);
        let dir = self.car_dir(id);
        let trash = self.inner.dir.join("trash");
        if dir.exists() {
            let mut rnd = [0u8; 8];
            getrandom::fill(&mut rnd).map_err(|e| Error::invalid(e.to_string()))?;
            vault::disk::make_dirs(&trash)?;
            vault::disk::rename(&dir, &trash.join(format!("{id}-{}", hex::encode(rnd))))?;
            vault::disk::sync_dir(&trash)?;
            vault::disk::sync_dir(&self.inner.dir.join("cars"))?;
        }
        self.inner.ctx.plain.forget_under(&dir);
        self.forget_car_damage(id);
        let there = self.inner.fleet.write(&self.inner.ctx, u64::from(id), |f| match f.contains(id) {
            true => Ok((Some(FleetOp::Remove(id)), true)),
            false => Ok((None, false)),
        })?;
        data.removed = true;
        // (the dash ends the id: car 1's never takes car 10's)
        let of_it = format!("{id}-");
        match std::fs::read_dir(&trash) {
            Ok(rd) => {
                for e in rd {
                    let e = e?;
                    if e.file_name().to_str().is_some_and(|n| n.starts_with(&of_it)) {
                        vault::disk::remove_tree(&e.path())?;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        drop(data);
        self.inner.cars.forget(id);
        if there {
            self.inner.versions.bump(id, true, true);
        }
        Ok(there)
    }

    /// Drops the note of a car's switch to a shadow that was cut off, if it is this car's: nothing puts either folder
    /// in the car's place any more. For a car about to be removed, before the shadow goes ([`Db::remove_car`] does it
    /// too). An error: the note may still be there.
    pub fn forget_switch_of(&self, car: CarId) -> Result<()> {
        let slot = self.inner.cars.get(car);
        let _data = slot.lock();
        shadow::forget_switch(&self.inner.ctx, &self.inner.dir, car)
    }

    /// Writes the fleet and the settings as new snapshots and drops their journals, however short these are: what was
    /// removed from either (a car's name and keys) is then in no file of theirs.
    pub fn fold_shared(&self) -> Result<()> {
        self.inner.fleet.fold(&self.inner.ctx)?;
        self.settings_mut(|ctx, s| s.fold(ctx, <Settings as crate::logged::Logged>::FOLD))
    }

    /// Keeps a car's newest values (older ones than those kept are ignored, but for one kept ahead of the server's
    /// clock, as an older server could store it): whether that changed the car's summary.
    /// The very Now kept already changes nothing and writes nothing to the fleet's journal (a commit every car's writes
    /// share); it returns once what was kept is as safe as a write would have left it.
    pub fn set_now(&self, now: Now) -> Result<bool> {
        check_storable(&now, "the car's Now")?;
        // (a Now dated ahead of the server's clock gives way to one that is not: its values were never of that time)
        let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let ahead = |t: u64| u128::from(t) > wall + 60_000;
        self.inner.fleet.write(&self.inner.ctx, u64::from(now.car), |f| {
            let old = f.get(now.car).ok_or(Error::NoSuchCar(now.car))?;
            if old.summary.now.as_ref().is_some_and(|n| n.at_ms > now.at_ms && (ahead(now.at_ms) || !ahead(n.at_ms))) {
                return Ok((None, false));
            }
            let activity = old.summary.last_activity_ms.filter(|&t| !ahead(t) || ahead(now.at_ms)).max(Some(now.at_ms));
            if old.summary.now.as_ref() == Some(&now) && old.summary.last_activity_ms == activity {
                return Ok((None, false));
            }
            let mut e = old.clone();
            e.summary.last_activity_ms = activity;
            e.summary.now = Some(now);
            Ok((Some(FleetOp::Put(Box::new(e))), true))
        })
    }

    /// Adds `delta` to a car's summary and moves its last activity forward to `activity`.
    fn bump(&self, car: CarId, delta: &Tally, activity: Option<u64>) -> Result<()> {
        self.inner.ctx.crash_point(Crash::BeforeSummary)?;
        self.inner.fleet.write(&self.inner.ctx, u64::from(car), |f| {
            let Some(old) = f.get(car) else { return Err(Error::NoSuchCar(car)) };
            let newer = activity.is_some_and(|a| old.summary.last_activity_ms.is_none_or(|l| a > l));
            if delta.is_zero() && !newer {
                return Ok((None, ()));
            }
            let mut e = old.clone();
            e.summary.tally.add(delta, 1);
            if newer {
                e.summary.last_activity_ms = activity;
            }
            Ok((Some(FleetOp::Put(Box::new(e))), ()))
        })
    }

    /// Holds the car's last activity from its points' writes ([`Db::write_points`]) in memory until the hold's
    /// [`BumpHold::write`] or its end, so a run of writes commits the fleet once rather than once each (the fleet's
    /// journal is shared by every car). Anything else of the summary is written as before.
    pub fn hold_bumps(&self, car: CarId) -> BumpHold {
        let mut m = self.inner.bumps_held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        m.entry(car).or_insert((0, None)).0 += 1;
        BumpHold { db: self.clone(), car }
    }

    /// The car's last activity moved forward to a point written at `at_ms`, or held ([`Db::hold_bumps`]).
    fn bump_points(&self, car: CarId, at_ms: u64) -> Result<()> {
        if let Some(h) = lock(&self.inner.bumps_held)?.get_mut(&car) {
            h.1 = h.1.max(Some(at_ms));
            return Ok(());
        }
        self.bump(car, &Tally::default(), Some(at_ms))
    }

    /// Runs `f` on a car under its lock. A failed write forgets the car's memory, so the next use reads the disk.
    /// Whether the car is there is looked up in the fleet once per opening of the car (not on every use): a car
    /// removed is marked so in its slot ([`CarData::removed`]).
    fn with_car<R>(&self, car: CarId, f: impl FnOnce(&Db, &mut CarData, &Path) -> Result<R>) -> Result<R> {
        self.with_car_as(car, || "a use".to_string(), f)
    }

    /// [`Db::with_car`] saying what the use is (`what`), should it hold the car longer than [`LONG_HOLD`]. Within
    /// [`waiting_at_most`], a car another use holds past its limit is refused ([`Error::Busy`]), before `f` runs.
    fn with_car_as<R>(
        &self,
        car: CarId,
        what: impl Fn() -> String,
        f: impl FnOnce(&Db, &mut CarData, &Path) -> Result<R>,
    ) -> Result<R> {
        let slot = self.inner.cars.get(car);
        let asked = std::time::Instant::now();
        // (within [`waiting_at_most_by`], the wait ends by its deadline too: past it, the store is taken only when free
        // at once)
        let until = match (WAIT_UNTIL.get(), HARD_UNTIL.get()) {
            (Some(w), Some(h)) => Some(w.min(h)),
            (w, _) => w,
        };
        let mut data = match until {
            None => slot.lock(),
            Some(until) => match slot.lock_until(until) {
                Some(d) => d,
                None => {
                    STORE_WAITED_US.set(STORE_WAITED_US.get().saturating_add(us_of(asked.elapsed())));
                    GAVE_UP.set(true);
                    return Err(Error::Busy(car));
                }
            },
        };
        let began = std::time::Instant::now();
        STORE_WAITED_US.set(STORE_WAITED_US.get().saturating_add(us_of(began - asked)));
        // (tests: a use within a deadline held longer, [`Db::slow_deadline_uses_for_tests`])
        if HARD_UNTIL.get().is_some() && self.inner.slow_armed.load(Ordering::Relaxed) {
            let slow = {
                let mut s = self.inner.slow_uses.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                match s.as_mut() {
                    Some((c, d, n)) if *c == car && *n > 0 => {
                        *n -= 1;
                        if *n == 0 {
                            // (the last: no further use takes the lock)
                            self.inner.slow_armed.store(false, Ordering::SeqCst);
                        }
                        Some(*d)
                    }
                    _ => None,
                }
            };
            if let Some(d) = slow {
                std::thread::sleep(d);
            }
        }
        if data.removed {
            return Err(Error::NoSuchCar(car));
        }
        if !data.known {
            if !self.inner.fleet.read()?.contains(car) {
                return Err(Error::NoSuchCar(car));
            }
            data.known = true;
        }
        self.inner.ctx.check_there(car)?;
        let dir = self.car_dir(car);
        // (tests: a hold by compaction counted, [`Db::compaction_holds_for_tests`])
        let holds = &self.inner.compaction_holds;
        let counted = holds.on.load(Ordering::Relaxed) && what().starts_with(COMPACTION_HOLD);
        if counted {
            holds.began.fetch_add(1, Ordering::SeqCst);
        }
        let r = f(self, &mut data, &dir);
        if let Err(e) = &r {
            data.unload();
            self.note_damage(car, e);
        }
        slot.set_weight(data.weight());
        drop(data);
        if counted {
            holds.ended.fetch_add(1, Ordering::SeqCst);
        }
        drop(slot);
        let held = began.elapsed();
        STORE_HELD_US.set(STORE_HELD_US.get().saturating_add(us_of(held)));
        if held >= long_hold() {
            // (which thread: a car's lane, a send of its Now, a page, a step of a rebuild)
            let thread = std::thread::current();
            tracing::warn!(
                "car {car}: {} held its store for {} ms (thread {})",
                what(),
                held.as_millis(),
                thread.name().unwrap_or("unnamed")
            );
        }
        self.inner.cars.trim();
        r
    }

    /// Whether a use of the car's store waits for it now, or holds it: long work that takes it again and again
    /// (compaction) lets them in between its turns, as the store's lock is not fair, and lets a use that holds it go
    /// on to its next (a sample stored makes a few, one after the other).
    pub fn car_store_wanted(&self, car: CarId) -> bool {
        self.inner.cars.wanted(car)
    }

    /// How many holds of a car by a step of compaction began, and how many ended, counted from the first call on
    /// (tests: a round of other uses of the car went on across as many holds as began by its end less those that
    /// had ended at its start).
    #[doc(hidden)]
    pub fn compaction_holds_for_tests(&self) -> (u64, u64) {
        let holds = &self.inner.compaction_holds;
        holds.on.store(true, Ordering::SeqCst);
        (holds.began.load(Ordering::SeqCst), holds.ended.load(Ordering::SeqCst))
    }

    /// [`Db::with_car_store_held_for_tests`], `waiting` run once the use counts as waiting for the store (as every use
    /// does, [`Db::car_store_wanted`]), before it has it (tests: the holds by compaction under way then, and begun
    /// since, [`Db::compaction_holds_for_tests`]).
    #[doc(hidden)]
    pub fn with_car_store_waited_for_tests<R>(&self, car: CarId, waiting: impl FnOnce(), f: impl FnOnce() -> R) -> R {
        let slot = self.inner.cars.get(car);
        let _data = slot.lock_noting(waiting);
        f()
    }

    /// Tests: the next `uses` uses of `car`'s store made within a deadline ([`waiting_at_most_by`]: a send of the car's
    /// Now) each hold it `slow` longer once they have it, as a read of a big day would.
    #[doc(hidden)]
    pub fn slow_deadline_uses_for_tests(&self, car: CarId, slow: std::time::Duration, uses: u32) {
        *self.inner.slow_uses.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((car, slow, uses));
        self.inner.slow_armed.store(uses > 0, Ordering::SeqCst);
    }

    /// Holds the car's store (as a use of it does) while `f` runs (tests: a long write or read of the car).
    #[doc(hidden)]
    pub fn with_car_store_held_for_tests<R>(&self, car: CarId, f: impl FnOnce() -> R) -> R {
        let slot = self.inner.cars.get(car);
        let _data = slot.lock();
        f()
    }

    /// Whether a use of the car's store waits for it now, not counting one that holds it (tests: a hold let go only
    /// once a read waits for it, [`Db::with_car_store_held_for_tests`]).
    #[doc(hidden)]
    pub fn car_store_waiting_for_tests(&self, car: CarId) -> bool {
        self.inner.cars.waiting(car)
    }

    /// A table of a car, read the first time; its summary is checked against it then (and mended if a crash came
    /// between a write and its summary).
    ///
    /// The check looks at the fleet as the disk holds it first ([`GroupLog::read`]: no lock of its writers, no wait
    /// for a write): where the summary agrees, as nearly always, nothing is written and nothing waited for. Only a
    /// summary that differs goes through [`GroupLog::write`], which decides again from the pending state (and waits
    /// for the car's newest change taken in, should that one already make it agree). A decision from the durable
    /// state stands on no change still waiting for its write, so a skip never says a change of the car's still in
    /// flight is written: that change's caller alone hears how its write went. (Every change of a car's tally is
    /// written under the car's lock, which this holds: the durable tally is the newest one but for a write that
    /// failed, which leaves the pending state back at the durable one.)
    fn table<'a, T: Item>(
        &self,
        data: &'a mut CarData,
        car: CarId,
        dir: &Path,
    ) -> Result<&'a mut LoggedFile<TimeTable<T>>> {
        let was = data.loaded(T::TABLE);
        let (t, _) = data.table::<T>(&self.inner.ctx, dir)?;
        if !was {
            self.inner.tables_read.fetch_add(1, Ordering::Relaxed);
            self.inner.tables_read_min.add();
            let mut part = Tally::default();
            let mut last = None;
            for r in t.state.all() {
                r.tally(&mut part, 1);
                last = last.max(Some(r.end_ms()));
            }
            // no file at all, though the summary counts rows: the files were lost, not emptied (emptying a table
            // leaves its files). Reported, never mended to zero: that would hide the loss for good. (A car whose
            // whole folder is gone, as after a backup that caught it being removed, is left to be mended.)
            let lost = t.state.len() == 0 && !t.files.snap.exists() && !t.files.log.exists() && dir.exists();
            let snap = t.files.snap.clone();
            // whether the summary `e` needs mending to agree with the table (an error: the table's files lost)
            let differs = |e: &FleetEntry| -> Result<bool> {
                let have = e.summary.tally.part(T::TABLE);
                let counted = have.rows(T::TABLE);
                if lost && counted > 0 {
                    return Err(Error::Damaged {
                        file: self.inner.ctx.label(&snap),
                        why: format!("is missing, but the car's summary counts {counted} rows in it"),
                    });
                }
                let late = last.is_some_and(|l| e.summary.last_activity_ms.is_none_or(|a| l > a));
                Ok(have != part || late)
            };
            {
                let f = self.inner.fleet.read()?;
                if let Some(e) = f.get(car)
                    && !differs(e)?
                {
                    self.inner.table_checks_unwritten.fetch_add(1, Ordering::Relaxed);
                    return Ok(t);
                }
            }
            self.inner.fleet.write(&self.inner.ctx, u64::from(car), |f| {
                let Some(e) = f.get(car) else { return Ok((None, ())) };
                if !differs(e)? {
                    return Ok((None, ()));
                }
                let have = e.summary.tally.part(T::TABLE);
                let mut e = e.clone();
                e.summary.tally.add(&have, -1);
                e.summary.tally.add(&part, 1);
                e.summary.last_activity_ms = e.summary.last_activity_ms.max(last);
                Ok((Some(FleetOp::Put(Box::new(e))), ()))
            })?;
        }
        Ok(t)
    }

    // ---- a car's tables ----

    /// Adds or replaces rows (by id), all or none.
    pub fn upsert<T: Item>(&self, car: CarId, rows: &[T]) -> Result<()> {
        check_rows(car, rows)?;
        let rows = dedup(rows);
        if rows.is_empty() {
            return Ok(());
        }
        let imported = rows.iter().any(|r| r.source().is_imported());
        let live = rows.iter().any(|r| !r.source().is_imported());
        let r = self.with_car(car, |db, data, dir| {
            let t = db.table::<T>(data, car, dir)?;
            let mut delta = Tally::default();
            let mut last = None;
            for r in &rows {
                if let Some(old) = t.state.get(r.id()) {
                    old.tally(&mut delta, -1);
                }
                r.tally(&mut delta, 1);
                last = last.max(Some(r.end_ms()));
            }
            t.commit(&db.inner.ctx, Batch { del: Vec::new(), put: rows })?;
            let w = t.weight();
            data.set_weight(T::TABLE, w);
            db.bump(car, &delta, last)
        });
        self.inner.versions.bump_rows(car, live, imported, T::TABLE);
        r
    }

    /// Changes the rows of `ids` that there are: `change` is given each as it is stored at the moment of the write
    /// and answers the row to put in its place, or `None` to leave it. Nothing else writes the car's rows in between:
    /// a row removed meanwhile stays removed, one written again meanwhile is seen so. All or none. Returns the rows as
    /// changed.
    pub fn change<T: Item>(&self, car: CarId, ids: &[u64], mut change: impl FnMut(&T) -> Option<T>) -> Result<Vec<T>> {
        let r = self.with_car(car, |db, data, dir| {
            let t = db.table::<T>(data, car, dir)?;
            let mut delta = Tally::default();
            let mut last = None;
            let mut put: Vec<T> = Vec::new();
            let mut seen = HashSet::with_capacity(ids.len());
            for id in ids {
                if !seen.insert(*id) {
                    continue;
                }
                let Some(old) = t.state.get(*id) else { continue };
                let Some(new) = change(old) else { continue };
                if new.id() != *id {
                    return Err(Error::invalid(format!("row {id} of {} changed its id", T::TABLE.name())));
                }
                old.tally(&mut delta, -1);
                new.tally(&mut delta, 1);
                last = last.max(Some(new.end_ms()));
                put.push(new);
            }
            if put.is_empty() {
                return Ok(put);
            }
            check_rows(car, &put)?;
            t.commit(&db.inner.ctx, Batch { del: Vec::new(), put: put.clone() })?;
            let w = t.weight();
            data.set_weight(T::TABLE, w);
            db.bump(car, &delta, last)?;
            Ok(put)
        });
        if !matches!(&r, Ok(rows) if rows.is_empty()) {
            self.inner.versions.bump_rows(car, true, true, T::TABLE);
        }
        r
    }

    /// Replaces the CAN rows that start in `[from_ms, to_ms)` with `rows` (which must start there too), all or
    /// none: a rebuilt window. Rows from TeslaMate stay. Returns how many rows were removed.
    pub fn replace_window<T: Item>(&self, car: CarId, from_ms: u64, to_ms: u64, rows: &[T]) -> Result<usize> {
        self.replace_window_of(car, Source::Live, from_ms, to_ms, rows)
    }

    /// [`Db::replace_window`] for the rows of `source`.
    fn replace_window_of<T: Item>(
        &self,
        car: CarId,
        source: Source,
        from_ms: u64,
        to_ms: u64,
        rows: &[T],
    ) -> Result<usize> {
        if from_ms > to_ms {
            return Err(Error::invalid("a window ends before it starts"));
        }
        check_rows(car, rows)?;
        if let Some(r) = rows.iter().find(|r| r.start_ms() < from_ms || r.start_ms() >= to_ms) {
            return Err(Error::invalid(format!("row {} starts outside the window", r.id())));
        }
        let rows = dedup(rows);
        let new_ids: HashSet<u64> = rows.iter().map(Item::id).collect();
        let imported = source.is_imported() || rows.iter().any(|r| r.source().is_imported());
        let live = !source.is_imported() || rows.iter().any(|r| !r.source().is_imported());
        let what = || format!("a replacement of its {} of {from_ms}..{to_ms}", T::TABLE.name());
        let r = self.with_car_as(car, what, |db, data, dir| {
            let t = db.table::<T>(data, car, dir)?;
            let del = t.state.starting_in(from_ms, to_ms, source);
            let del_ids: HashSet<u64> = del.iter().copied().collect();
            let mut delta = Tally::default();
            let mut gone = 0;
            for id in &del {
                if let Some(old) = t.state.get(*id) {
                    old.tally(&mut delta, -1);
                    gone += usize::from(!new_ids.contains(id));
                }
            }
            let mut last = None;
            for r in &rows {
                if !del_ids.contains(&r.id())
                    && let Some(old) = t.state.get(r.id())
                {
                    old.tally(&mut delta, -1);
                }
                r.tally(&mut delta, 1);
                last = last.max(Some(r.end_ms()));
            }
            if del.is_empty() && rows.is_empty() {
                return Ok(0);
            }
            t.commit(&db.inner.ctx, Batch { del, put: rows })?;
            let w = t.weight();
            data.set_weight(T::TABLE, w);
            db.bump(car, &delta, last)?;
            Ok(gone)
        });
        self.inner.versions.bump_rows(car, live, imported, T::TABLE);
        r
    }

    /// Removes rows by id. Returns how many there were.
    pub fn delete<T: Item>(&self, car: CarId, ids: &[u64]) -> Result<usize> {
        let r = self.with_car(car, |db, data, dir| {
            let t = db.table::<T>(data, car, dir)?;
            let mut delta = Tally::default();
            let mut del = Vec::new();
            let mut seen = HashSet::with_capacity(ids.len());
            for id in ids {
                if let Some(old) = t.state.get(*id)
                    && seen.insert(*id)
                {
                    old.tally(&mut delta, -1);
                    del.push(*id);
                }
            }
            if del.is_empty() {
                return Ok(0);
            }
            let n = del.len();
            t.commit(&db.inner.ctx, Batch { del, put: Vec::new() })?;
            let w = t.weight();
            data.set_weight(T::TABLE, w);
            db.bump(car, &delta, None)?;
            Ok(n)
        });
        self.inner.versions.bump_rows(car, true, true, T::TABLE);
        r
    }

    pub fn get<T: Item>(&self, car: CarId, id: u64) -> Result<Option<T>> {
        self.with_car(car, |db, data, dir| Ok(db.table::<T>(data, car, dir)?.state.get(id).cloned()))
    }

    /// Rows overlapping a time range, a page at a time.
    pub fn list<T: Item>(&self, car: CarId, q: &Query) -> Result<Page<T>> {
        let what = || format!("a list of its {}", T::TABLE.name());
        self.with_car_as(car, what, |db, data, dir| Ok(db.table::<T>(data, car, dir)?.state.query(q)))
    }

    /// How many rows a table of a car has.
    pub fn count<T: Item>(&self, car: CarId) -> Result<usize> {
        self.with_car(car, |db, data, dir| Ok(db.table::<T>(data, car, dir)?.state.len()))
    }

    /// Removes everything worked out from CAN logs for `[from_ms, to_ms)` (to rebuild that window): rows of every
    /// table that start in it and the CAN samples and charge points in it. What came from TeslaMate stays.
    pub fn delete_window(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<Deleted> {
        if from_ms > to_ms {
            return Err(Error::invalid("a window ends before it starts"));
        }
        let deleted = Deleted {
            drives: self.replace_window::<model::Drive>(car, from_ms, to_ms, &[])?,
            charges: self.replace_window::<model::Charge>(car, from_ms, to_ms, &[])?,
            states: self.replace_window::<StateRow>(car, from_ms, to_ms, &[])?,
            updates: self.replace_window::<UpdateRow>(car, from_ms, to_ms, &[])?,
        };
        self.write_points::<Sample>(car, Source::Live, from_ms, to_ms, &[])?;
        self.write_points::<ChargePoint>(car, Source::Live, from_ms, to_ms, &[])?;
        Ok(deleted)
    }

    /// Keeps a damaged file of a car that a read or a write met, for [`Db::damaged`].
    fn note_damage(&self, car: CarId, err: &Error) {
        self.inner.met.note(car, err, true, &self.inner.ctx.data);
        self.keep_damaged(car, err);
    }

    /// Notes the month's packs a listing of days went past ([`Db::days_past_damage`]).
    fn note_packs_left_out(&self, car: CarId, damage: &[Error]) {
        for e in damage {
            self.inner.met.note(car, e, false, &self.inner.ctx.data);
            self.keep_damaged(car, e);
        }
    }

    fn keep_damaged(&self, car: CarId, err: &Error) {
        let Error::Damaged { file, why } = err else { return };
        if !file.starts_with(&format!("db/cars/{car}/")) {
            return;
        }
        let Ok(mut d) = self.inner.damaged.lock() else { return };
        if d.len() >= 200 && !d.contains_key(file) {
            return;
        }
        let since_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |t| u64::try_from(t.as_millis()).unwrap_or(u64::MAX));
        let from_logs = can_series_file(car, file).is_some();
        d.entry(file.clone()).or_insert_with(|| DamagedFile {
            car,
            file: file.clone(),
            why: why.clone(),
            since_ms,
            from_logs,
        });
    }

    /// How many reads of the car's files met damage since the db was opened: another number after a piece of work than
    /// before it, and what the work made may lack what is in a damaged file, so it is not kept as if whole. A month's
    /// pack left out of a list of days ([`Db::days_past_damage`], [`Db::day_stamps_past_damage`]) does not count: its
    /// days are in the list again once it reads, and what is kept is kept by the days listed.
    pub fn damage_met(&self, car: CarId) -> u64 {
        self.inner.met.times(car)
    }

    /// 0 while no damage to the car's files was met; else a key of what the files found damaged are now, for what is
    /// kept in memory. It changes when another one is found and when one of them is written, put back (also by hand,
    /// over the damaged one) or removed, and every few minutes while one is as it was found.
    pub fn damage_key(&self, car: CarId) -> u64 {
        self.inner.met.key(car, &self.inner.ctx.data)
    }

    /// Forgets that these files of a car were found damaged (they were put aside or written again).
    fn forget_damage(&self, files: &[&Path]) {
        let Ok(mut d) = self.inner.damaged.lock() else { return };
        for f in files {
            d.remove(&self.inner.ctx.label(f));
        }
    }

    /// Forgets every file of a car found damaged (another folder took its folder's place).
    fn forget_car_damage(&self, car: CarId) {
        let Ok(mut d) = self.inner.damaged.lock() else { return };
        d.retain(|_, f| f.car != car);
    }

    /// Takes a car's summary to count `part` as what `table` holds now (and its last activity to include `last`).
    fn mend_summary(&self, car: CarId, table: Table, part: &Tally, last: Option<u64>) -> Result<()> {
        self.inner.fleet.write(&self.inner.ctx, u64::from(car), |f| {
            let Some(e) = f.get(car) else { return Ok((None, ())) };
            let have = e.summary.tally.part(table);
            let late = last.is_some_and(|l| e.summary.last_activity_ms.is_none_or(|a| l > a));
            if have == *part && !late {
                return Ok((None, ()));
            }
            let mut e = e.clone();
            e.summary.tally.add(&have, -1);
            e.summary.tally.add(part, 1);
            e.summary.last_activity_ms = e.summary.last_activity_ms.max(last);
            Ok((Some(FleetOp::Put(Box::new(e))), ()))
        })
    }

    /// The cars' files that something found damaged since the db was opened and that are still there (one set
    /// aside or replaced since is no longer listed; one put back while the server ran is, until the next start),
    /// by path. Nothing damaged is ever read as empty, so what needs such a file fails each time: this is what to
    /// tell the owner, once.
    pub fn damaged(&self) -> Vec<DamagedFile> {
        let Ok(mut d) = self.inner.damaged.lock() else { return Vec::new() };
        let data = &self.inner.ctx.data;
        d.retain(|file, _| data.join(file).exists());
        d.values().cloned().collect()
    }

    /// A rebuild met `err`: when it is damage to a file of a series that is made from the stored CAN logs (a day's
    /// snapshot or journal, or a month's pack, of `seg/<series>.can`), sets the file aside (`<name>.damaged` beside
    /// it, in place of an earlier one) and returns the time it covered: everything it held is made again by decoding
    /// the logs of that time, which the caller then does. `None`: not such damage, nothing touched (a table, an
    /// import's or an API's series are not made again from logs, and a file of another format is not damage).
    pub fn set_aside_damaged_can_series(&self, car: CarId, err: &Error) -> Result<Option<(u64, u64)>> {
        let Error::Damaged { file, .. } = err else { return Ok(None) };
        let Some((series, name, span)) = can_series_file(car, file) else { return Ok(None) };
        self.with_car(car, |db, _, dir| {
            let folder = dir.join("seg").join(series);
            let (f, aside) = (folder.join(name), folder.join(format!("{name}.damaged")));
            let there = f.exists();
            if there {
                file::remove_if_exists(&aside)?;
                vault::disk::rename(&f, &aside)?;
                file::sync_dir(&folder);
            }
            // (now, not at the next look at the list: the day is soon written again under the same name)
            db.forget_damage(&[f.as_path()]);
            Ok(there.then_some(span))
        })
    }

    /// Removes everything an import from `source` (an import site, never [`Source::Live`]) stored for `[from_ms,
    /// to_ms)`: rows of every table that start in it and that site's samples and charge points in it (a stretch read
    /// again).
    pub fn delete_imported_window(&self, car: CarId, source: Source, from_ms: u64, to_ms: u64) -> Result<Deleted> {
        if from_ms > to_ms {
            return Err(Error::invalid("a window ends before it starts"));
        }
        if source.site().is_none() {
            return Err(Error::invalid("only an import's rows are removed this way"));
        }
        let deleted = Deleted {
            drives: self.replace_window_of::<model::Drive>(car, source, from_ms, to_ms, &[])?,
            charges: self.replace_window_of::<model::Charge>(car, source, from_ms, to_ms, &[])?,
            states: self.replace_window_of::<StateRow>(car, source, from_ms, to_ms, &[])?,
            updates: self.replace_window_of::<UpdateRow>(car, source, from_ms, to_ms, &[])?,
        };
        self.write_points::<Sample>(car, source, from_ms, to_ms, &[])?;
        self.write_points::<ChargePoint>(car, source, from_ms, to_ms, &[])?;
        Ok(deleted)
    }

    // ---- a car's time series ----

    /// Replaces every point of a series in `[from_ms, to_ms)` with `points` (in time order, one per time, all in
    /// the window). An empty `points` deletes the window.
    pub fn write_points<P: Point>(
        &self,
        car: CarId,
        stream: impl Into<Stream>,
        from_ms: u64,
        to_ms: u64,
        points: &[P],
    ) -> Result<()> {
        let stream = stream.into();
        let what = || format!("a write of {} points of {from_ms}..{to_ms}", points.len());
        let r = self.with_car_as(car, what, |db, data, dir| {
            let first = segment::write(&db.inner.ctx, dir, stream, from_ms, to_ms, points)?;
            if let Some(day) = first {
                let m = data.meta(&db.inner.ctx, dir)?;
                if day * DAY_MS < m.settled_before_ms.max(m.small_before_ms) {
                    m.settled_before_ms = m.settled_before_ms.min(day * DAY_MS);
                    m.small_before_ms = m.small_before_ms.min(day * DAY_MS);
                    data.save_meta(&db.inner.ctx, dir)?;
                }
            }
            match points.last() {
                Some(p) => db.bump_points(car, p.t_ms()),
                None => Ok(()),
            }
        });
        self.inner.versions.bump_of(
            car,
            !stream.is_imported(),
            stream.is_imported(),
            P::SERIES == <ChargePoint as Point>::SERIES,
            false,
        );
        r
    }

    /// The points of a series in `[from_ms, to_ms)`, in time order.
    pub fn read_points<P: Point>(
        &self,
        car: CarId,
        stream: impl Into<Stream>,
        from_ms: u64,
        to_ms: u64,
    ) -> Result<Vec<P>> {
        let stream = stream.into();
        // days of a snapshot alone are unpacked without the car's lock, days with a journal under it; all are
        // decoded after it, so several answers read one car at once. Which days there are is looked up under it: a
        // month being packed has its days as files or in the pack, and a listing in between could miss both
        let ctx = &self.inner.ctx;
        let what = || format!("a look at the days of points of {from_ms}..{to_ms}");
        let (dir, days) = self.with_car_as(car, what, |_, _, dir| {
            Ok((dir.to_path_buf(), segment::days_in::<P>(ctx, dir, stream, from_ms, to_ms)?))
        })?;
        let days = segment::plains::<P>(ctx, &dir, stream, &days, &mut |day| {
            let what = || format!("a read of the points of day {day}");
            self.with_car_as(car, what, |_, _, dir| segment::journaled_plain::<P>(ctx, dir, stream, day))
        })
        .inspect_err(|e| self.note_damage(car, e))?;
        segment::points_of(days, from_ms, to_ms).inspect_err(|e| self.note_damage(car, e))
    }

    /// [`Db::read_points`] for an answer that damage must cost no more than what is in it: the days that do not read
    /// are noted ([`Db::damaged`], [`Db::damage_met`]) and left out.
    pub fn read_points_past_damage<P: Point>(
        &self,
        car: CarId,
        stream: impl Into<Stream>,
        from_ms: u64,
        to_ms: u64,
    ) -> Result<Vec<P>> {
        let stream = stream.into();
        self.past_damage::<P, Vec<P>>(
            car,
            stream,
            (from_ms, to_ms),
            |a, b| self.read_points(car, stream, a, b),
            Vec::new(),
            |out, mut day| out.append(&mut day),
        )
    }

    /// `[from_ms, to_ms)` as `read` gives it at once, or where that meets damage, each of its days by itself put
    /// together by `add`, those that do not read left out.
    fn past_damage<P: Point, T>(
        &self,
        car: CarId,
        stream: Stream,
        (from_ms, to_ms): (u64, u64),
        read: impl Fn(u64, u64) -> Result<T>,
        mut out: T,
        add: impl Fn(&mut T, T),
    ) -> Result<T> {
        match read(from_ms, to_ms) {
            Err(e) if e.is_damage() => {}
            whole => return whole,
        }
        // (within one day there is nothing beside the damage)
        if from_ms / DAY_MS == to_ms.saturating_sub(1) / DAY_MS {
            return Ok(out);
        }
        for d in self.days_past_damage::<P>(car, stream)? {
            let (from, to) = (from_ms.max(d.start_ms), to_ms.min(d.start_ms + DAY_MS));
            if from >= to {
                continue;
            }
            match read(from, to) {
                Ok(day) => add(&mut out, day),
                Err(e) if e.is_damage() => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Some fields of a series in `[from_ms, to_ms)`, as columns (what a chart draws; faster than whole points).
    pub fn read_fields<P: Point>(
        &self,
        car: CarId,
        stream: impl Into<Stream>,
        from_ms: u64,
        to_ms: u64,
        fields: &[&str],
    ) -> Result<Fields> {
        let stream = stream.into();
        // as [`Db::read_points`]: a day with a journal under the car's lock, the others without it
        let ctx = &self.inner.ctx;
        let (dir, days) = self.with_car(car, |_, _, dir| {
            Ok((dir.to_path_buf(), segment::days_in::<P>(ctx, dir, stream, from_ms, to_ms)?))
        })?;
        let days = segment::plains::<P>(ctx, &dir, stream, &days, &mut |day| {
            self.with_car(car, |_, _, dir| segment::journaled_plain::<P>(ctx, dir, stream, day))
        })
        .inspect_err(|e| self.note_damage(car, e))?;
        segment::fields_of::<P>(days, from_ms, to_ms, fields).inspect_err(|e| self.note_damage(car, e))
    }

    /// [`Db::read_fields`] past damage, as [`Db::read_points_past_damage`].
    pub fn read_fields_past_damage<P: Point>(
        &self,
        car: CarId,
        stream: impl Into<Stream>,
        from_ms: u64,
        to_ms: u64,
        fields: &[&str],
    ) -> Result<Fields> {
        let stream = stream.into();
        self.past_damage::<P, Fields>(
            car,
            stream,
            (from_ms, to_ms),
            |a, b| self.read_fields::<P>(car, stream, a, b, fields),
            Fields::new(fields),
            |out, day| out.extend_range(day, from_ms, to_ms),
        )
    }

    /// Per day of a series (its UTC start), a key of what its files are now: it changes whenever the day is written
    /// (what was worked out from a day can be kept with it).
    pub fn day_stamps<P: Point>(&self, car: CarId, stream: impl Into<Stream>) -> Result<Vec<(u64, u64)>> {
        let stream = stream.into();
        self.with_car(car, |db, _, dir| segment::day_stamps::<P>(&db.inner.ctx, dir, stream))
    }

    /// [`Db::day_stamps`] without the days only a damaged month's pack has, as [`Db::days_past_damage`]: a day left out
    /// has another key once its pack reads again (it has one then).
    pub fn day_stamps_past_damage<P: Point>(&self, car: CarId, stream: impl Into<Stream>) -> Result<Vec<(u64, u64)>> {
        let stream = stream.into();
        let (stamps, damage) =
            self.with_car(car, |db, _, dir| segment::day_stamps_past_damage::<P>(&db.inner.ctx, dir, stream))?;
        self.note_packs_left_out(car, &damage);
        Ok(stamps)
    }

    /// The days a series has.
    pub fn days<P: Point>(&self, car: CarId, stream: impl Into<Stream>) -> Result<Vec<DayInfo>> {
        let stream = stream.into();
        self.with_car(car, |db, _, dir| segment::days::<P>(&db.inner.ctx, dir, stream))
    }

    /// [`Db::days`] for an answer that damage must cost no more than what is in it: a month's pack that does not read
    /// is noted ([`Db::damaged`]), and the days only it has are left out.
    pub fn days_past_damage<P: Point>(&self, car: CarId, stream: impl Into<Stream>) -> Result<Vec<DayInfo>> {
        let stream = stream.into();
        let (days, damage) =
            self.with_car(car, |db, _, dir| segment::days_past_damage::<P>(&db.inner.ctx, dir, stream))?;
        self.note_packs_left_out(car, &damage);
        Ok(days)
    }

    /// One key of what the files of a series' days in `[from_ms, to_ms)` are now: it changes whenever a point in
    /// those days is written or removed (what was read from them can be kept with it).
    pub fn days_stamp<P: Point>(&self, car: CarId, stream: impl Into<Stream>, from_ms: u64, to_ms: u64) -> Result<u64> {
        let stream = stream.into();
        self.with_car(car, |db, _, dir| segment::days_stamp::<P>(&db.inner.ctx, dir, stream, from_ms, to_ms))
    }

    /// Bytes a car's time series take on disk.
    pub fn segment_bytes(&self, car: CarId) -> Result<u64> {
        self.with_car(car, |_, _, dir| segment::bytes(dir))
    }

    /// Housekeeping for a car (run when idle): packs its finished days (before `before_ms`) at the cold level and
    /// folds its tables' journals. Every day before `before_ms` with a journal is folded, however old (a late
    /// upload, an import into old days). The days stay files of their own: [`Db::compact_series`] also packs the
    /// months.
    pub fn settle(&self, car: CarId, before_ms: u64) -> Result<Settled> {
        self.settle_for(car, before_ms, None)
    }

    /// [`Db::settle`] that ends its step once it has held the car for `turn`, after the day or table it is on, if it
    /// has done something; then with `more`.
    pub fn settle_for(&self, car: CarId, before_ms: u64, turn: Option<std::time::Duration>) -> Result<Settled> {
        let mut skipped = Skipped::default();
        let out = self.settle_past(car, before_ms, turn, &mut skipped)?;
        skipped.first().map_or(Ok(out), Err)
    }

    /// [`Db::settle_for`] that goes past a damaged day or table, which stays as it is and is noted in `skipped` (kept
    /// by the caller for the whole pass over the car).
    pub fn settle_past(
        &self,
        car: CarId,
        before_ms: u64,
        turn: Option<std::time::Duration>,
        skipped: &mut Skipped,
    ) -> Result<Settled> {
        let what = || format!("{COMPACTION_HOLD} (its days and tables settled)");
        let had = skipped.errors().len();
        self.with_car_as(car, what, |db, data, dir| {
            // (the time counted from when the step has the car)
            let deadline = turn.map(|t| std::time::Instant::now() + t);
            let late = || deadline.is_some_and(|d| std::time::Instant::now() >= d);
            let turn = segment::Turn { max_days: usize::MAX, packing: false, deadline };
            let days = db.compact_days(data, dir, before_ms, turn, skipped);
            db.note_skipped(car, skipped, had);
            let (days, _) = days?;
            let mut out = Settled { days: days.days_folded, tables: 0, more: days.more };
            if out.more {
                return Ok(out);
            }
            // each table folded is one piece of work
            for table in 0..4 {
                if skipped.has_table(table) {
                    continue;
                }
                if out.days + out.tables > 0 && late() {
                    out.more = true;
                    break;
                }
                let folded = match table {
                    0 => db.fold_table::<model::Drive>(data, car, dir),
                    1 => db.fold_table::<model::Charge>(data, car, dir),
                    2 => db.fold_table::<StateRow>(data, car, dir),
                    _ => db.fold_table::<UpdateRow>(data, car, dir),
                };
                match folded {
                    Ok(n) => out.tables += n,
                    Err(e) if e.is_damage() => {
                        // (as after any use that failed: the next one reads the disk)
                        data.unload();
                        db.note_damage(car, &e);
                        skipped.skip_table(table, e);
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(out)
        })
    }

    /// Keeps the damage a step of compaction went past, after the first `had` met before it, for [`Db::damaged`]: under
    /// the car's lock, so a file set aside meanwhile is not listed again after it was forgotten.
    fn note_skipped(&self, car: CarId, skipped: &Skipped, had: usize) {
        for e in &skipped.errors()[had..] {
            self.note_damage(car, e);
        }
    }

    /// A pass over a car's time series, under its lock (see [`segment::compact`]); notes how far its days are
    /// known to be settled, which later passes need not look at again.
    fn compact_days(
        &self,
        data: &mut CarData,
        dir: &Path,
        before_ms: u64,
        turn: segment::Turn,
        skipped: &mut Skipped,
    ) -> Result<(SeriesCompacted, Option<segment::GroupOf>)> {
        let ctx = &self.inner.ctx;
        let before = before_ms / DAY_MS * DAY_MS;
        // (a folder that got the small form later: its days are looked at once more)
        let small = ctx.opts.small_columns;
        let meta = data.meta(ctx, dir)?;
        let known = if small { meta.small_before_ms } else { meta.settled_before_ms };
        let mut c = segment::compact(ctx, dir, known, before, turn, skipped)?;
        if c.known_cold_before != known {
            let meta = data.meta(ctx, dir)?;
            meta.settled_before_ms = meta.settled_before_ms.max(c.known_cold_before);
            if small {
                meta.small_before_ms = c.known_cold_before;
            }
            data.save_meta(ctx, dir)?;
        }
        let group = c.group.take();
        Ok((
            SeriesCompacted { days_folded: c.folded, days_packed: c.packed, days_recoded: c.recoded, more: c.more },
            group,
        ))
    }

    /// A step of compacting a car's time series, losslessly (run it again, with pauses, while it says `more`): at
    /// most about `max_days` days of work under one hold of the car's lock, oldest first. First the days that ended
    /// before `before_ms` are settled as [`Db::settle`] does (journals folded in, snapshots at the cold level); then
    /// each month that ended before `before_ms` is packed into one file, its days' snapshots as they are (see
    /// [`segment`]; a month is packed whole, so a step may go a month past `max_days`). Days of a month not over
    /// stay files of their own. A crash at any point leaves every day readable; the next step carries on.
    pub fn compact_series(&self, car: CarId, before_ms: u64, max_days: usize) -> Result<SeriesCompacted> {
        self.compact_series_for(car, before_ms, max_days, None)
    }

    /// [`Db::compact_series`] that also ends its step once it has held the car for `turn`, after the day (or month's
    /// pack, or month's days written again) it is on: the car's other uses wait for one step, and a step that has
    /// done something stops there with `more`. A month packed whole is one piece of work, and may go past it. A
    /// month's days packed together are compressed with the car let go (seconds of work): only taking them from
    /// the pack and writing the pack again hold it.
    pub fn compact_series_for(
        &self,
        car: CarId,
        before_ms: u64,
        max_days: usize,
        turn: Option<std::time::Duration>,
    ) -> Result<SeriesCompacted> {
        let mut skipped = Skipped::default();
        let out = self.compact_series_past(car, before_ms, max_days, turn, &mut skipped)?;
        skipped.first().map_or(Ok(out), Err)
    }

    /// [`Db::compact_series_for`] that goes past a damaged file: the day or the month's pack it is of stays as it is
    /// and is noted in `skipped` (kept by the caller for the whole pass over the car), the rest of the car is packed.
    pub fn compact_series_past(
        &self,
        car: CarId,
        before_ms: u64,
        max_days: usize,
        turn: Option<std::time::Duration>,
        skipped: &mut Skipped,
    ) -> Result<SeriesCompacted> {
        let what = || format!("{COMPACTION_HOLD} (at most {max_days} days of its series)");
        let had = skipped.errors().len();
        let (mut out, group) = self.with_car_as(car, what, |db, data, dir| {
            // (the time counted from when the step has the car)
            let deadline = turn.map(|t| std::time::Instant::now() + t);
            let turn = segment::Turn { max_days, packing: true, deadline };
            let step = db.compact_days(data, dir, before_ms, turn, skipped);
            db.note_skipped(car, skipped, had);
            step
        })?;
        if let Some((series, month, mut group)) = group {
            // the car's other uses go on meanwhile; a pack written meanwhile is taken again by the next step
            let what = || format!("{COMPACTION_HOLD} (a month's days packed together written)");
            let written = match group.compress(&self.inner.ctx) {
                Ok(()) => self.with_car_as(car, what, |db, _, _| group.write(&db.inner.ctx)),
                Err(e) => Err(e),
            };
            out.days_recoded += skipped.month(series, month, written)?.unwrap_or(0);
        }
        Ok(out)
    }

    /// How many days [`Db::compact_series`] would still fold or pack for a car (0: nothing to do). Cheap: listings
    /// of its series' folders only. A snapshot not yet known to be at the cold level counts, though the pass may
    /// find it is.
    pub fn series_pending(&self, car: CarId, before_ms: u64) -> Result<usize> {
        let what = || format!("{COMPACTION_HOLD} (the days it has to do counted)");
        self.with_car_as(car, what, |db, data, dir| {
            let ctx = &db.inner.ctx;
            let meta = data.meta(ctx, dir)?;
            let known = if ctx.opts.small_columns { meta.small_before_ms } else { meta.settled_before_ms };
            segment::pending(ctx, dir, known, before_ms / DAY_MS * DAY_MS)
        })
    }

    fn fold_table<T: Item>(&self, data: &mut CarData, car: CarId, dir: &Path) -> Result<usize> {
        let has = dir.join(format!("{}.log", T::TABLE.name())).exists();
        if !has {
            return Ok(0);
        }
        let t = self.table::<T>(data, car, dir)?;
        t.fold(&self.inner.ctx, Which::Warm)?;
        let w = t.weight();
        data.set_weight(T::TABLE, w);
        Ok(1)
    }

    // ---- places, settings, key/value ----

    fn places_mut<R>(&self, f: impl FnOnce(&Ctx, &mut LoggedFile<Places>) -> Result<R>) -> Result<R> {
        let mut p = lock(&self.inner.places)?;
        if p.is_none() {
            *p = Some(LoggedFile::load(&self.inner.ctx, Files::named(&self.inner.dir, "places"))?);
        }
        let lf = p.as_mut().ok_or_else(|| Error::invalid("places"))?;
        let r = f(&self.inner.ctx, lf);
        if r.is_err() {
            *p = None;
        }
        r
    }

    pub fn places(&self) -> Result<Vec<Place>> {
        self.places_mut(|_, p| Ok(p.state.places.values().cloned().collect()))
    }

    pub fn place(&self, id: PlaceId) -> Result<Option<Place>> {
        self.places_mut(|_, p| Ok(p.state.places.get(&id).cloned()))
    }

    fn check_place(p: &Place) -> Result<()> {
        if !(model::MIN_RADIUS_M..=model::MAX_RADIUS_M).contains(&p.radius_m) {
            return Err(Error::invalid(format!(
                "a place's radius is {} to {} m",
                model::MIN_RADIUS_M,
                model::MAX_RADIUS_M
            )));
        }
        if !(-90.0..=90.0).contains(&p.lat) || !(-180.0..=180.0).contains(&p.lon) {
            return Err(Error::invalid("a place's position is out of range"));
        }
        check_storable(p, "the place")
    }

    /// Adds a place; its id is given here. Returns the place as kept.
    pub fn add_place(&self, mut place: Place) -> Result<Place> {
        Db::check_place(&place)?;
        let r = self.places_mut(|ctx, p| {
            place.id = p.state.next_id;
            p.commit(ctx, PlaceOp::Put(place.clone()))?;
            Ok(place)
        });
        self.inner.versions.bump_shared();
        r
    }

    pub fn update_place(&self, place: Place) -> Result<()> {
        Db::check_place(&place)?;
        let r = self.places_mut(|ctx, p| {
            if !p.state.places.contains_key(&place.id) {
                return Err(Error::invalid(format!("no place {}", place.id)));
            }
            p.commit(ctx, PlaceOp::Put(place))
        });
        self.inner.versions.bump_shared();
        r
    }

    pub fn remove_place(&self, id: PlaceId) -> Result<bool> {
        let r = self.places_mut(|ctx, p| {
            if !p.state.places.contains_key(&id) {
                return Ok(false);
            }
            p.commit(ctx, PlaceOp::Remove(id))?;
            Ok(true)
        });
        self.inner.versions.bump_shared();
        r
    }

    fn settings_mut<R>(&self, f: impl FnOnce(&Ctx, &mut LoggedFile<Settings>) -> Result<R>) -> Result<R> {
        let mut s = lock(&self.inner.settings)?;
        if s.is_none() {
            *s = Some(LoggedFile::load(&self.inner.ctx, Files::named(&self.inner.dir, "settings"))?);
        }
        let lf = s.as_mut().ok_or_else(|| Error::invalid("settings"))?;
        let r = f(&self.inner.ctx, lf);
        if r.is_err() {
            *s = None;
        }
        r
    }

    pub fn setting(&self, key: &str) -> Result<Option<serde_json::Value>> {
        self.settings_mut(|_, s| Ok(s.state.values.get(key).cloned()))
    }

    pub fn settings(&self) -> Result<BTreeMap<String, serde_json::Value>> {
        self.settings_mut(|_, s| Ok(s.state.values.clone()))
    }

    pub fn set_setting(&self, key: &str, value: serde_json::Value) -> Result<()> {
        let r = self.settings_mut(|ctx, s| s.commit(ctx, SettingOp::Set(key.to_string(), value)));
        self.inner.versions.bump_shared();
        r
    }

    pub fn remove_setting(&self, key: &str) -> Result<bool> {
        let r = self.settings_mut(|ctx, s| {
            if !s.state.values.contains_key(key) {
                return Ok(false);
            }
            s.commit(ctx, SettingOp::Remove(key.to_string()))?;
            Ok(true)
        });
        self.inner.versions.bump_shared();
        r
    }

    /// The key/value store for other parts.
    pub fn kv(&self) -> &Kv {
        &self.inner.kv
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::time::Duration;

    /// The messages of the events logged on this thread ([`tracing::subscriber::with_default`]).
    struct Caught(Arc<Mutex<Vec<String>>>);

    impl tracing::Subscriber for Caught {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Message(String);
            impl tracing::field::Visit for Message {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut m = Message(String::new());
            event.record(&mut m);
            self.0.lock().unwrap().push(m.0);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// A long hold of a car by compaction says so in the log, where a plain use says only that it was a use.
    #[test]
    fn compaction_holding_a_car_long_says_it_is_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let db = Db::open(&data, Arc::new(v), Options::default()).unwrap();
        let car = db
            .create_car(Car {
                id: 0,
                name: "Made-up Car".into(),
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
        // a finished day with a journal
        let day0 = 20_000 * DAY_MS;
        let pts: Vec<Sample> =
            (0..60u64).map(|i| Sample { t_ms: day0 + i * 1000, soc: Some(50.0), ..Sample::default() }).collect();
        db.write_points(car, Source::Live, day0, day0 + 60_000, &pts).unwrap();
        let caught = Arc::new(Mutex::new(Vec::new()));
        // every use counts as long here
        LONG_HOLD_HERE.set(Some(Duration::ZERO));
        tracing::subscriber::with_default(Caught(caught.clone()), || {
            let before = day0 + 2 * DAY_MS;
            db.series_pending(car, before).unwrap();
            db.compact_series_for(car, before, 16, Some(Duration::ZERO)).unwrap();
            db.settle(car, before).unwrap();
            db.days::<Sample>(car, Source::Live).unwrap();
        });
        LONG_HOLD_HERE.set(None);
        let said = caught.lock().unwrap().clone();
        let held: Vec<&String> = said.iter().filter(|m| m.contains("held its store")).collect();
        assert_eq!(held.len(), 4, "{said:?}");
        for m in &held[..3] {
            assert!(m.starts_with(&format!("car {car}: a step of storage compaction (")), "{m}");
        }
        assert!(held[3].starts_with(&format!("car {car}: a use held its store")), "{}", held[3]);
        // each names the thread that held the store
        let me = std::thread::current().name().unwrap_or("unnamed").to_string();
        for m in &held {
            assert!(m.ends_with(&format!("(thread {me})")), "{m}");
        }
    }
}
