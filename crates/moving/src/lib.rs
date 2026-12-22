//! Moving a Sentry Mate data folder to another server.
//!
//! Everything in the data folder is carried exactly as stored: each file's sealing is bound to its path under the
//! data folder, so at the same path it opens on the new server with the same data key. Nothing is opened, decoded or
//! sealed again. The key file never leaves its folder: the new server writes its own.
//!
//! - [`tree`]: what is carried, in what order, and the three kinds of file (one rule for every part).
//! - [`export`]: the export file, made from a snapshot taken in a pause of the writes ([`gate`]), read again from any
//!   byte (a resumed download).
//! - [`plain`]: the export without encryption, secrets left out (a tar file, [`tar`]), and its restore
//!   ([`plain_import`]).
//! - [`import`]: an export file into a new server with the recovery key: checked before anything is used, carried on
//!   after a restart, and switched into place in steps that can each run again.
//!
//! The direct move between two running servers (`docs/plans/move-server.md`, section 2) builds on the same walk
//! and the same switch:
//!
//! - [`code`]: the move code the owner copies from the old server to the new one.
//! - [`proto`]: what the two servers say to each other on the upload port (`/api/move/v1/`).
//! - [`old`]: the old server's side: the code, the claim, the lists and fetches, the pause, the finish, the moved
//!   state.
//! - [`pull`]: the new server's side: the claim, the copy rounds, the finish and the switch.
//! - [`client`]: the new server's TLS 1.3 connection to the old one, pinned to its certificate.
//! - [`log`]: the move's log for the owner on each server, step by step, nothing secret in it.

pub mod client;
pub mod code;
mod error;
pub mod export;
mod format;
pub mod import;
pub mod log;
pub mod old;
pub mod plain;
pub mod plain_import;
pub mod proto;
pub mod pull;
pub mod tar;
pub mod tree;

pub use error::Error;
pub use export::{Header, Phase, Seen, Snapshot, Watch};
pub use format::{Entry, size};
pub use import::{ExportFile, Import, Options, Opts, Outcome, Pending, Progress, Resume, Staged, Switched};
pub use plain::PlainSnapshot;

/// The number of the formats the data folder's files are written in, said in an export's header and in a move's claim:
/// data written with a higher number than a server's own is refused there before anything is used up. Raise it with
/// every change that makes a build write files an older one can't read. Two builds of one version (a local build has no
/// build number) are told apart by this number; builds from before it was said (0.1.0) compare the version alone, which
/// is why the workspace's version was raised once, with the number 1. 0: a build that didn't say it.
///
/// 1: as the number was first said. 2: an old CAN log may be a trimmed one (`ingest`'s `trimmed.rs`).
pub const DATA_FORMAT: u32 = 2;

/// Where the notes of the cars being removed are (`engine::removal`).
const REMOVALS: &str = "removals";

/// Whether a car is being removed here: the note asking for it is there until nothing of the car is left. A copy of the
/// data made meanwhile would keep part of it for good, so no export and no move starts then. (A folder that can't be
/// looked into counts as one. On a server whose data moved away nothing is removed any more.)
pub fn removal_pending(data: &std::path::Path) -> bool {
    if old::is_moved(data) {
        return false;
    }
    match std::fs::read_dir(data.join(REMOVALS)) {
        Ok(mut d) => d.any(|e| e.map_or(true, |e| e.path().extension().is_some_and(|x| x == "sealed"))),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// What an export or a move asked for meanwhile is told.
const REMOVAL_WORDS: &str = "a car is being removed from this server: try again once it is gone (Settings, Cars)";

fn no_removal(data: &std::path::Path) -> Result<(), Error> {
    if removal_pending(data) { Err(Error::Move(REMOVAL_WORDS.into())) } else { Ok(()) }
}
