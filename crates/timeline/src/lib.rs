//! A car's history worked out from its decoded CAN signals: when it was online, asleep or out of sight, its drives,
//! its charges, where it went and its charge curves.
//!
//! Everything here is per car and pure: no global state, nothing shared between cars, no input but what is passed
//! in. Any number of cars are worked on at once (one thread each, or a pool), and a car's work is bounded by the
//! window asked for, never by its whole history or by how many other cars there are.
//!
//! 1. **Samples** ([`SampleBuilder`], or [`read_log`] for a stored log): one log's decoded values → a
//!    [`model::Sample`] once a second, each value from the best signal that has one (Sentry Six Manager's choices),
//!    converted by the DBC's own units. The VIN comes from 0x405 / 0x508 on the way ([`vin`]).
//! 2. **Log facts** ([`LogFacts`]): when a log's frames came and on which buses, why the bridge closed it, recording
//!    pauses and lost frames: what the states come from.
//! 3. **The timeline** ([`build`]): a window's samples and log facts → states, drives, charges, positions and charge
//!    points, and the idle cut points where nothing goes on across. [`rebuild_window`] says which window a newly
//!    arrived log changes: back and forward to the nearest sleep, long gap or cut point, so a car that never sleeps
//!    still gets small windows.
//!
//! 4. **Firmware fingerprints** ([`firmware`]): what the modules' info frames on the vehicle bus say about their
//!    code (CRCs, git hashes), tallied per log; the engine confirms them per awake span and finds the updates.
//!
//! 5. **Live inputs** ([`fuse_ordered`]): SMO's samples, the Tesla API's, TeslaFi's and the local TeslaMate's made one
//!    stream before the timeline is built, in the car's order (by default SMO first, [`fuse_all`]): the higher input
//!    winning where it has data, value by value, the lower ones filling the rest; the API's view of the car's state
//!    fills what SMO does not know ([`Input::api`]). Rows name the inputs that gave them.
//!
//! 6. **Import gap filling** ([`gapfill`]): where both live inputs have nothing for a value, the import shown for that
//!    time fills it (samples and a live row's null fields), each filled value named.
//!
//! 7. **The messages identified** ([`identified`]): the one list of what is read from a log's frames, which decoding
//!    goes by, and an old log trimmed to it ([`trim`]).
//!
//! 8. **What can't be right** ([`guard`]): the one gate every input's readings pass before they are shown, and what the
//!    history leaves out by the same rules ([`guard::settle`], [`streamed`]).
//!
//! Units are those of `model`: ms since 1970 UTC, km, km/h, kW, kWh, °C, bar; battery power positive out of the pack.

mod calc;
mod charges;
mod drives;
pub mod facts;
pub mod firmware;
pub mod fuse;
pub mod gapfill;
pub mod guard;
pub mod health_test;
pub mod identified;
pub mod lv_cells;
mod read;
pub mod sample;
mod signals;
mod states;
pub mod streamed;
pub mod thermal;
mod timeline;
pub mod trim;
mod units;
pub mod vin;
mod window;

pub use calc::{
    DriveEnds, FIX_PLACEHOLDER_DEG, Fix, FixRun, FixRuns, MAX_FIX_KMH, drop_bad_fixes, far_islands, fix_of, position,
    real_fix,
};
pub use drives::ODOMETER_OVER_GPS;
pub use facts::{Closed, FactsCollector, LogFacts, NotRecorded};
pub use firmware::{FirmwareCollector, LogFirmware};
pub use fuse::{
    ApiSpan, ApiState, CrossTally, FixPlan, FuseParams, Fused, GpsCross, fixes_apart, fuse, fuse_all, fuse_ordered,
    fuse_ordered_laid, fuse_ordered_planned, plan_fixes, stretch_margin_ms,
};
pub use identified::Identified;
pub use read::{LogRead, MAX_LOG_SAMPLES, read_log, read_log_with};
pub use sample::{MAX_LIVE_MESSAGES, SampleBuilder, SampleParams, live_message_ids};
pub use signals::{CHARGE_PIN_MIN_C, COOLANT_MIN_C, MIN_RECOMMENDED_BAR, NoReading};
pub use states::{MAX_CHARGE_CARRY_MS, MIN_ASLEEP_MS, charge_carry_ms, is_settled};
pub use timeline::{API_HOLD_MOST_MS, Input, Loss, Params, RULES_VERSION, Timeline, build, charge_id, drive_id};
pub use vin::{VinCollector, decode_vin};
pub use window::{Window, rebuild_window};
