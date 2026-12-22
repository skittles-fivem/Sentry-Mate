//! The export file: the whole data folder in one file, the files exactly as stored, opened on a new server with the
//! recovery key.
//!
//! ```text
//! export = "SMEX" 0x01 | u32 header length (big endian, at most 64 KiB) | header (JSON) | body
//! header = { format, app, data_format, id, made_ms, key_id, recovery, files, bytes, size }
//! body   = the plaintext below in sealed chunks (vault::chunks): 64 KiB each, the last one shorter and flagged;
//!          keys from the data key and the export id, label "sentry-mate export v1 " + hex SHA-256 of everything
//!          before the body
//! plain  = "SMXB" | u16 format | varint count | count x entry       the manifest
//!          | count x ( entry | the file's bytes )                    every file, its entry again just before it
//!          | "SMXE" | varint count
//! entry  = varint path length | path | kind (u8: 1 sealed, 2 records, 3 plain) | u64 length | u64 time (µs)
//! ```
//!
//! - **It opens with the recovery key**: the header carries the recovery part of `vault.json` (the data key wrapped
//!   by the recovery key, through Argon2id). Never the key file, never the data key: the file alone is useless.
//! - **All of it is authenticated**: every chunk is sealed with its number and whether it is the last, under a label
//!   that binds the header, so a changed, cut, reordered or swapped chunk, or an edited header, doesn't open. File
//!   names and sizes are inside the sealing.
//! - **The manifest comes first**, so an import checks every path and the space needed before it writes a file; each
//!   entry comes again just before its bytes, so the importer holds one entry at a time, never the whole list.
//! - **`size` is the whole file's length**, so a file cut short is found before anything is read.
//!
//! # Written while the server runs: a snapshot
//!
//! [`Snapshot::make`] pauses the writes ([`gate`]) for as long as it takes to look at every carried file once: sealed
//! whole files are hard-linked into `.export/<id>/files/` (instant, no space: the server never changes them in
//! place, it replaces them, and a link keeps the version it points to); growing files whose records are whole are
//! linked too (only bytes after that length ever change); plain files, and growing files with a tail that isn't a
//! whole record, are copied as stored. Then the writes go on and the export is read from the snapshot.
//!
//! The database and the accounts write without the gate, so their files may be replaced while the snapshot is taken.
//! Each file is therefore taken as one version of it: what is linked is looked at through the link, never by what the
//! name held before. And a journal (`db/.../x.log`) is taken before its snapshot file (`x.snap`), which is looked for
//! at its place in the walk also when the folder's list had none: a journal folded meanwhile is then in the snapshot
//! file that took its place, whatever moment that happened.
//!
//! # How far it got: a [`Watch`]
//!
//! [`Snapshot::make_watched`] reports as it goes, for a page that polls: it first counts what it will carry (outside
//! the pause, so the writes go on), then waits for the writes under way, then links and copies the files under the
//! pause, each step with its files and bytes done of those counted. [`Snapshot::sha256`] reads the whole export once
//! more, the same way, for its SHA-256. Both stop at the next file or MiB once the watch is cancelled.
//!
//! The snapshot can't change, so the export's bytes are the same every time: [`Snapshot::reader`] starts at any
//! byte (a resumed download), making the chunk that holds it again. The chunks' nonces are made from their own
//! bytes (see `vault::chunks`), so even a file that did change under a snapshot is never sealed twice with one nonce.

use crate::Error;
use crate::format::{Entry, put_varint, varint_len};
use crate::tree::{self, Kind, Purpose, Skips, walk_cmp};
use rustix::fs::{FlockOperation, flock};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vault::{Vault, chunks};

pub const MAGIC: &[u8; 5] = b"SMEX\x01";
pub const FORMAT: u32 = 1;
pub const MAX_HEADER: usize = 64 * 1024;
/// Where snapshots are kept, at the top of the data folder (never carried).
pub const SNAPSHOTS: &str = ".export";
pub(crate) const PLAIN_MAGIC: &[u8; 4] = b"SMXB";
pub(crate) const PLAIN_FORMAT: u16 = 1;
pub(crate) const END_MAGIC: &[u8; 4] = b"SMXE";
pub(crate) const CHUNK: usize = chunks::MAX;
pub(crate) const SEALED_CHUNK: u64 = (chunks::MAX + chunks::OVERHEAD) as u64;
pub(crate) const FILES: &str = "files";
pub(crate) const ENTRIES: &str = "entries.sealed";
const PLAN: &str = "plan.sealed";
pub(crate) const LOCK: &str = "lock";

/// An export's header (in the clear, bound to the body).
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Header {
    pub format: u32,
    /// The Sentry Mate version that made it.
    pub app: String,
    /// The [`crate::DATA_FORMAT`] of the files in it (0: a build from before it was said, and then not written
    /// either, so the header of a snapshot kept from one rebuilds to the byte).
    #[serde(default, skip_serializing_if = "unsaid")]
    pub data_format: u32,
    /// The export id (32 hex digits): the body's keys come from it.
    pub id: String,
    pub made_ms: u64,
    /// The data key's id.
    pub key_id: String,
    /// The data key wrapped by the recovery key.
    pub recovery: vault::RecoverySlot,
    pub files: u64,
    /// The files' bytes, as stored.
    pub bytes: u64,
    /// The whole export file's length.
    pub size: u64,
}

fn unsaid(data_format: &u32) -> bool {
    *data_format == 0
}

impl Header {
    /// The file's first bytes: the magic, the header's length and the header.
    pub(crate) fn prefix(&self) -> Result<Vec<u8>, Error> {
        let json = serde_json::to_vec(self).map_err(|e| Error::Malformed(e.to_string()))?;
        let len = u32::try_from(json.len()).ok().filter(|&l| l as usize <= MAX_HEADER);
        let len = len.ok_or_else(|| Error::Malformed("a header too long".into()))?;
        let mut p = MAGIC.to_vec();
        p.extend_from_slice(&len.to_be_bytes());
        p.extend_from_slice(&json);
        Ok(p)
    }
}

/// The label of an export's chunks: binds the header (and so the export id, the size and the recovery part).
pub(crate) fn body_label(prefix: &[u8]) -> String {
    format!("sentry-mate export v1 {}", hex::encode(Sha256::digest(prefix)))
}

/// The plaintext's length for `files` files with `manifest` bytes of entries and `bytes` bytes of files.
pub(crate) fn plain_len(files: u64, manifest: u64, bytes: u64) -> u64 {
    4 + 2 + varint_len(files) + 2 * manifest + bytes + 4 + varint_len(files)
}

/// What a snapshot's plan file holds.
#[derive(serde::Serialize, serde::Deserialize)]
struct Plan {
    header: Header,
    manifest: u64,
    /// What the walk skipped, named (a snapshot opened again after a restart tells it again).
    #[serde(default)]
    skipped: Vec<(String, String)>,
    #[serde(default)]
    skip_count: u64,
    /// The SHA-256 of the file's prefix (hex): what a snapshot opened again must rebuild to the byte.
    #[serde(default)]
    prefix_sha256: String,
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The time now, ms since 1970 UTC (the web side hands over its own clock).
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// A step of making an export ([`Watch`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Counting the files to carry and their bytes (the writes go on).
    Counting,
    /// Waiting for the writes under way, before the pause.
    Waiting,
    /// Linking and copying the files into the snapshot (the writes wait).
    Collecting,
    /// A plain export only: reading every file of the snapshot once, opened, for what goes into the file and its
    /// checksums (the writes go on).
    Decrypting,
    /// Reading the whole export once for its SHA-256.
    Checking,
    /// Nothing runs any more.
    Done,
}

impl Phase {
    const ALL: [Phase; 6] =
        [Phase::Counting, Phase::Waiting, Phase::Collecting, Phase::Decrypting, Phase::Checking, Phase::Done];

    /// Its name in the API.
    pub fn name(self) -> &'static str {
        match self {
            Phase::Counting => "counting",
            Phase::Waiting => "waiting",
            Phase::Collecting => "collecting",
            Phase::Decrypting => "decrypting",
            Phase::Checking => "checking",
            Phase::Done => "done",
        }
    }
}

/// A speed is worked out over at least this long.
const RATE_MS: u64 = 2_000;

/// How far an export has got: written by the thread that makes it, read by whoever looks (atomics; one small lock
/// for the speed).
pub struct Watch {
    clock: Clock,
    phase: AtomicU8,
    files_done: AtomicU64,
    files_total: AtomicU64,
    bytes_done: AtomicU64,
    bytes_total: AtomicU64,
    started_ms: u64,
    phase_ms: AtomicU64,
    progress_ms: AtomicU64,
    /// The speed's window: when it began, the bytes done then, and the speed of the window before.
    rate: Mutex<(u64, u64, Option<u64>)>,
    cancel: AtomicBool,
}

/// What a look at a [`Watch`] saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub phase: Phase,
    pub files_done: u64,
    /// 0 while counting (not known yet).
    pub files_total: u64,
    pub bytes_done: u64,
    /// 0 while counting (not known yet); never less than `bytes_done`.
    pub bytes_total: u64,
    pub started_ms: u64,
    /// When this phase began.
    pub phase_ms: u64,
    /// When the last byte or file was done (or the phase began).
    pub progress_ms: u64,
    /// Over the last few seconds; `None` until a few seconds went by in this phase.
    pub bytes_per_s: Option<u64>,
    pub cancelled: bool,
}

impl Watch {
    pub fn new(clock: Clock) -> Watch {
        let now = clock();
        Watch {
            clock,
            phase: AtomicU8::new(0),
            files_done: AtomicU64::new(0),
            files_total: AtomicU64::new(0),
            bytes_done: AtomicU64::new(0),
            bytes_total: AtomicU64::new(0),
            started_ms: now,
            phase_ms: AtomicU64::new(now),
            progress_ms: AtomicU64::new(now),
            rate: Mutex::new((now, 0, None)),
            cancel: AtomicBool::new(false),
        }
    }

    /// One on the system clock.
    pub fn system() -> Watch {
        Watch::new(Arc::new(now_ms))
    }

    /// Asks the work to stop: it ends with [`Error::Cancelled`] at its next file or MiB.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub(crate) fn check(&self) -> Result<(), Error> {
        if self.cancelled() { Err(Error::Cancelled) } else { Ok(()) }
    }

    pub fn phase(&self) -> Phase {
        Phase::ALL.get(usize::from(self.phase.load(Ordering::SeqCst))).copied().unwrap_or(Phase::Done)
    }

    /// The next phase, with what it will do (0: not known); its counts start again.
    pub fn begin(&self, phase: Phase, files_total: u64, bytes_total: u64) {
        let now = (self.clock)();
        let mut r = self.rate.lock().unwrap_or_else(|e| e.into_inner());
        self.files_done.store(0, Ordering::SeqCst);
        self.bytes_done.store(0, Ordering::SeqCst);
        self.files_total.store(files_total, Ordering::SeqCst);
        self.bytes_total.store(bytes_total, Ordering::SeqCst);
        self.phase_ms.store(now, Ordering::SeqCst);
        self.progress_ms.store(now, Ordering::SeqCst);
        self.phase.store(Phase::ALL.iter().position(|p| *p == phase).unwrap_or(5) as u8, Ordering::SeqCst);
        *r = (now, 0, None);
    }

    /// `files` and `bytes` more done.
    pub fn step(&self, files: u64, bytes: u64) {
        self.files_done.fetch_add(files, Ordering::SeqCst);
        self.bytes_done.fetch_add(bytes, Ordering::SeqCst);
        if files > 0 || bytes > 0 {
            self.progress_ms.store((self.clock)(), Ordering::SeqCst);
        }
    }

    /// A look now.
    pub fn seen(&self) -> Seen {
        let now = (self.clock)();
        let bytes_done = self.bytes_done.load(Ordering::SeqCst);
        let per_s = {
            let mut r = self.rate.lock().unwrap_or_else(|e| e.into_inner());
            let dt = now.saturating_sub(r.0);
            if dt >= RATE_MS {
                r.2 = Some(bytes_done.saturating_sub(r.1).saturating_mul(1000) / dt);
                r.0 = now;
                r.1 = bytes_done;
            }
            r.2
        };
        let bytes_total = self.bytes_total.load(Ordering::SeqCst);
        let files_done = self.files_done.load(Ordering::SeqCst);
        let files_total = self.files_total.load(Ordering::SeqCst);
        Seen {
            phase: self.phase(),
            files_done,
            files_total: if files_total == 0 { 0 } else { files_total.max(files_done) },
            bytes_done,
            bytes_total: if bytes_total == 0 && files_total == 0 { 0 } else { bytes_total.max(bytes_done) },
            started_ms: self.started_ms,
            phase_ms: self.phase_ms.load(Ordering::SeqCst),
            progress_ms: self.progress_ms.load(Ordering::SeqCst),
            bytes_per_s: per_s,
            cancelled: self.cancelled(),
        }
    }
}

/// Copies `src` to `dst` a MiB at a time, telling `watch` and stopping when it is cancelled.
pub(crate) fn copy_watched(src: &mut impl Read, dst: &mut impl Write, watch: &Watch) -> Result<u64, Error> {
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    loop {
        watch.check()?;
        let got = read_up_to(src, &mut buf)?;
        if got == 0 {
            return Ok(n);
        }
        dst.write_all(&buf[..got])?;
        n += got as u64;
        watch.step(0, got as u64);
    }
}

/// The day of a time, "2026-11-17" (UTC).
pub fn day_of(ms: u64) -> String {
    // days to a civil date (Howard Hinnant's algorithm)
    let z = (ms / 86_400_000) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

pub(crate) fn create_private(path: &Path) -> io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

/// Reads up to `buf.len()` bytes (fewer only at the end of the file).
pub(crate) fn read_up_to(r: &mut (impl Read + ?Sized), buf: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

pub(crate) fn lock_snapshot(dir: &Path) -> io::Result<Option<File>> {
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(LOCK))?;
    match flock(&f, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(f)),
        Err(e) if e == rustix::io::Errno::WOULDBLOCK || e == rustix::io::Errno::AGAIN => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The marker file in a snapshot's folder that says it is kept across a restart (plain, nothing secret in it: the
/// start's upkeep runs before the vault is open and could not read the web side's sealed state file).
pub(crate) const KEEP: &str = "keep";

/// The web side's state file of the export kept across a restart (and its temporary files): not a snapshot, left
/// alone.
fn is_slot_file(name: &str) -> bool {
    name == "slot.sealed" || (name.starts_with("slot.") && name.ends_with(".tmp"))
}

/// Removes snapshots no one uses (a crash's, or one a finished download left). Returns how many.
pub fn remove_unused_snapshots(data: &Path) -> usize {
    let mut n = 0;
    for e in std::fs::read_dir(data.join(SNAPSHOTS)).into_iter().flatten().flatten() {
        let dir = e.path();
        if !dir.is_dir() {
            if !e.file_name().to_str().is_some_and(is_slot_file) {
                let _ = std::fs::remove_file(&dir);
            }
            continue;
        }
        // a kept one goes only when the web side lets it go ([`remove_stale_kept`])
        if dir.join(KEEP).exists() {
            continue;
        }
        // held while it is in use; one with no lock file was cut short while it was made
        if let Ok(Some(_held)) = lock_snapshot(&dir)
            && std::fs::remove_dir_all(&dir).is_ok()
        {
            n += 1;
        }
    }
    n
}

/// Removes the kept snapshots (those with a keep marker) that are not in `named`: what the web side's state file does
/// not name any more, or an export that expired. Returns how many.
pub fn remove_stale_kept(data: &Path, named: &[&str]) -> usize {
    let mut n = 0;
    for e in std::fs::read_dir(data.join(SNAPSHOTS)).into_iter().flatten().flatten() {
        let dir = e.path();
        let name = e.file_name();
        if !dir.is_dir() || !dir.join(KEEP).exists() || named.iter().any(|k| name.to_str() == Some(k)) {
            continue;
        }
        // not kept any more, whoever still holds it: it goes when the last holder lets go
        let _ = std::fs::remove_file(dir.join(KEEP));
        if let Ok(Some(_held)) = lock_snapshot(&dir)
            && std::fs::remove_dir_all(&dir).is_ok()
        {
            n += 1;
        }
    }
    n
}

/// A snapshot of the data folder for one export (removed when dropped).
pub struct Snapshot {
    dir: PathBuf,
    id: [u8; 16],
    header: Header,
    prefix: Vec<u8>,
    skips: Skips,
    /// Kept when dropped (a ready export file that outlives a restart); removed by default.
    keep: AtomicBool,
    _lock: File,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if !self.keep.load(Ordering::SeqCst) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

impl Snapshot {
    /// Takes the snapshot: pauses the writes (waiting at most `wait` for those under way), looks at every carried file
    /// once, then lets the writes go on. `app` is this Sentry Mate's version.
    pub fn make(data: &Path, vault: &Vault, gate: &gate::Gate, app: &str, wait: Duration) -> Result<Snapshot, Error> {
        Snapshot::make_watched(data, vault, gate, app, wait, &Watch::system())
    }

    /// [`Snapshot::make`], telling `watch` how far it got (counting, waiting, collecting) and stopping with
    /// [`Error::Cancelled`] when it is cancelled.
    pub fn make_watched(
        data: &Path,
        vault: &Vault,
        gate: &gate::Gate,
        app: &str,
        wait: Duration,
        watch: &Watch,
    ) -> Result<Snapshot, Error> {
        crate::no_removal(data)?;
        watch.begin(Phase::Counting, 0, 0);
        let (files, bytes) = count(data, watch)?;
        remove_unused_snapshots(data);
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|e| Error::Io(io::Error::other(e.to_string())))?;
        let hid = hex::encode(id);
        let dir = data.join(SNAPSHOTS).join(&hid);
        std::fs::create_dir_all(dir.join(FILES))?;
        let Some(lock) = lock_snapshot(&dir)? else {
            return Err(Error::Io(io::Error::other("a new snapshot's lock is held")));
        };
        let made = take(data, &dir, &hid, vault, gate, app, wait, watch, (files, bytes));
        match made {
            Ok((header, prefix, skips)) => {
                Ok(Snapshot { dir, id, header, prefix, skips, keep: AtomicBool::new(false), _lock: lock })
            }
            Err(e) => {
                drop(lock);
                let _ = std::fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }

    /// Whether the folder stays when this is dropped (default: no, it is removed). A kept folder is opened again by
    /// [`Snapshot::reopen`] after a restart.
    /// Keeping writes the marker file the start's upkeep respects (an error when it can't be written: then it is not
    /// kept); not keeping removes it.
    pub fn keep_on_drop(&self, keep: bool) -> io::Result<()> {
        if keep {
            std::fs::write(self.dir.join(KEEP), b"")?;
        } else if let Err(e) = std::fs::remove_file(self.dir.join(KEEP))
            && e.kind() != io::ErrorKind::NotFound
        {
            self.keep.store(false, Ordering::SeqCst);
            return Err(e);
        }
        self.keep.store(keep, Ordering::SeqCst);
        Ok(())
    }

    /// Opens a kept snapshot again (after a restart): takes its lock (an error while another holds it), reads its
    /// plan and rebuilds the file's prefix, which must be the one made. The snapshot is removed when dropped, unless
    /// [`Snapshot::keep_on_drop`] says to keep it.
    pub fn reopen(data: &Path, vault: &Vault, hid: &str) -> Result<Snapshot, Error> {
        let bad = |m: &str| Error::Malformed(m.to_string());
        let mut id = [0u8; 16];
        if hid.len() != 32 || hex::decode_to_slice(hid, &mut id).is_err() {
            return Err(bad("not a snapshot's name"));
        }
        let dir = data.join(SNAPSHOTS).join(hid);
        if !dir.join(PLAN).is_file() {
            return Err(bad("a snapshot that was not finished"));
        }
        let Some(lock) = lock_snapshot(&dir)? else {
            return Err(bad("the snapshot is in use"));
        };
        let plan = vault
            .read_file(&dir.join(PLAN), &format!("{SNAPSHOTS}/{hid}/{PLAN}"))?
            .ok_or_else(|| bad("a snapshot that was not finished"))?;
        let plan: Plan = serde_json::from_slice(&plan).map_err(|e| Error::Malformed(e.to_string()))?;
        if plan.header.id != hid || plan.prefix_sha256.is_empty() {
            return Err(bad("a snapshot of an older make"));
        }
        let prefix = plan.header.prefix()?;
        if hex::encode(Sha256::digest(&prefix)) != plan.prefix_sha256 {
            return Err(bad("a snapshot whose header does not rebuild"));
        }
        let mut skips = Skips::default();
        for (path, why) in plan.skipped {
            skips.add(path, tree::why_of(&why));
        }
        skips.count = skips.count.max(plan.skip_count);
        Ok(Snapshot { dir, id, header: plan.header, prefix, skips, keep: AtomicBool::new(false), _lock: lock })
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The export file's length.
    pub fn size(&self) -> u64 {
        self.header.size
    }

    /// What the walk skipped (named in the log and the UI).
    pub fn skips(&self) -> &Skips {
        &self.skips
    }

    /// The file's name: `sentry-mate-2026-11-17.smexport`.
    pub fn file_name(&self) -> String {
        format!("sentry-mate-{}.smexport", day_of(self.header.made_ms))
    }

    /// The export file from byte `from` on (a resumed download starts where it was cut).
    pub fn reader<'a>(&'a self, vault: &'a Vault, from: u64) -> Result<ExportReader<'a>, Error> {
        let label = body_label(&self.prefix);
        let chunks = vault.chunks(&label, &self.id);
        let (count, last) = chunks::chunks_of(self.header.size - self.prefix.len() as u64)
            .ok_or_else(|| Error::Malformed("the export's size doesn't add up".into()))?;
        let from = from.min(self.header.size);
        let (prefix_pos, chunk, skip) = if from < self.prefix.len() as u64 {
            (from as usize, 0, 0)
        } else {
            let off = from - self.prefix.len() as u64;
            (self.prefix.len(), off / SEALED_CHUNK, (off % SEALED_CHUNK) as usize)
        };
        let plain = Plain::new(self, vault, chunk.min(count) * CHUNK as u64)?;
        Ok(ExportReader {
            prefix: &self.prefix,
            prefix_pos,
            plain,
            chunks,
            next: chunk,
            count,
            last,
            buf: vec![0u8; CHUNK],
            out: Vec::with_capacity(SEALED_CHUNK as usize),
            out_pos: 0,
            skip,
        })
    }

    /// The export file's SHA-256 (hex), reading it once from the start, telling `watch` (phase checking) and stopping
    /// with [`Error::Cancelled`] when it is cancelled. Checks its length too.
    pub fn sha256(&self, vault: &Vault, watch: &Watch) -> Result<String, Error> {
        watch.begin(Phase::Checking, 0, self.header.size);
        let mut r = self.reader(vault, 0)?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut n = 0u64;
        loop {
            watch.check()?;
            let got = read_up_to(&mut r, &mut buf).map_err(unwrap_changed)?;
            if got == 0 {
                break;
            }
            h.update(&buf[..got]);
            n += got as u64;
            watch.step(0, got as u64);
        }
        if n != self.header.size {
            return Err(Error::Changed("the export came out at another length".into()));
        }
        Ok(hex::encode(h.finalize()))
    }

    /// Writes the whole export to `out`; returns its length.
    pub fn write_to(&self, vault: &Vault, out: &mut impl Write) -> Result<u64, Error> {
        let mut r = self.reader(vault, 0)?;
        let n = io::copy(&mut r, out).map_err(unwrap_changed)?;
        out.flush()?;
        if n != self.header.size {
            return Err(Error::Changed("the export came out at another length".into()));
        }
        Ok(n)
    }
}

fn unwrap_changed(e: io::Error) -> Error {
    if e.kind() == io::ErrorKind::UnexpectedEof { Error::Changed(e.to_string()) } else { Error::Io(e) }
}

type Made = (Header, Vec<u8>, Skips);

/// The files the export will carry and their bytes, looked at once outside the pause (only for the progress: the
/// snapshot looks again under the pause).
pub(crate) fn count(data: &Path, watch: &Watch) -> Result<(u64, u64), Error> {
    let (mut files, mut bytes) = (0u64, 0u64);
    let mut skips = Skips::default();
    tree::walk(data, Purpose::Export, &mut skips, |f| -> Result<ControlFlow<()>, Error> {
        watch.check()?;
        files += 1;
        bytes += f.len;
        watch.step(1, f.len);
        Ok(ControlFlow::Continue(()))
    })?;
    Ok((files, bytes))
}

/// What [`collect`] took into a snapshot's folder.
pub(crate) struct Collected {
    pub files: u64,
    pub bytes: u64,
    /// Bytes of the encoded entries.
    pub manifest: u64,
    pub skips: Skips,
    pub made_ms: u64,
}

/// Takes files into a snapshot's folder one at a time, in walk order ([`collect`]).
struct Taker<'a, W: Write> {
    files_dir: PathBuf,
    copy_records: bool,
    watch: &'a Watch,
    /// Where the entries go.
    entries: W,
    last_dir: Option<PathBuf>,
    enc: Vec<u8>,
    files: u64,
    bytes: u64,
    manifest: u64,
    unreadable: Skips,
}

impl<W: Write> Taker<'_, W> {
    /// Takes the file `full` (`path` under the data folder) and writes its entry. Gone meanwhile: passed over. One this
    /// server may not open (made by root, say) is skipped and named, like a folder it can't read.
    fn take(&mut self, path: &str, full: &Path) -> Result<(), Error> {
        #[cfg(test)]
        tests::meanwhile(tests::When::Opened, full);
        let src = match tree::open_file(full) {
            Ok(x) => x,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                self.unreadable.add(path.to_string(), tree::UNREADABLE);
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let dst = self.files_dir.join(path);
        if let Some(parent) = dst.parent()
            && self.last_dir.as_deref() != Some(parent)
        {
            std::fs::create_dir_all(parent)?;
            self.last_dir = Some(parent.to_path_buf());
        }
        let (kind, len, mtime_us) = self.link_or_copy(src, full, &dst)?;
        self.watch.step(1, 0);
        let e = Entry { path: path.to_string(), kind, len, mtime_us };
        self.enc.clear();
        e.encode(&mut self.enc);
        self.entries.write_all(&self.enc)?;
        self.files += 1;
        self.bytes += len;
        self.manifest += self.enc.len() as u64;
        Ok(())
    }

    /// Links `full` (open as `src`) to `dst`, or copies it: what was taken, its length and its time.
    fn link_or_copy(&self, mut src: File, full: &Path, dst: &Path) -> Result<(Kind, u64, u64), Error> {
        let mut kind = kind_of(&mut src)?;
        if self.links(kind) {
            #[cfg(test)]
            tests::meanwhile(tests::When::Linked, full);
            match std::fs::hard_link(full, dst) {
                Ok(()) => {
                    // the name may hold another version than the one opened: from here on it is the linked one
                    src = tree::open_file(dst)?;
                    kind = kind_of(&mut src)?;
                    let md = src.metadata()?;
                    let whole = kind != Kind::Records || vault::records::whole_end(&src)? == Some(md.len());
                    if self.links(kind) && whole {
                        self.watch.step(0, md.len());
                        return Ok((kind, md.len(), tree::mtime_us(&md)));
                    }
                    std::fs::remove_file(dst)?;
                }
                // removed since it was opened: what was opened is still whole
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::NoHardLinks(e)),
            }
        }
        let mtime_us = tree::mtime_us(&src.metadata()?);
        src.seek(SeekFrom::Start(0))?;
        let mut out = create_private(dst)?;
        Ok((kind, copy_watched(&mut src, &mut out, self.watch)?, mtime_us))
    }

    /// Whether a file of this kind is linked (a growing one only while its records are whole).
    fn links(&self, kind: Kind) -> bool {
        match kind {
            Kind::Sealed => true,
            Kind::Records => !self.copy_records,
            Kind::Plain => false,
        }
    }

    /// Takes the snapshot files in `snaps` whose place in the walk comes before `next` (`None`: all of them), and
    /// forgets `next` itself: the walk takes it.
    fn take_snaps(&mut self, data: &Path, snaps: &mut Vec<String>, next: Option<&str>) -> Result<(), Error> {
        if snaps.is_empty() {
            return Ok(());
        }
        snaps.sort_by(|a, b| walk_cmp(a, b));
        snaps.retain(|s| Some(s.as_str()) != next);
        let due = next.map_or(snaps.len(), |n| snaps.partition_point(|s| walk_cmp(s, n).is_lt()));
        for path in snaps.drain(..due) {
            let full = data.join(&path);
            if std::fs::symlink_metadata(&full).is_ok_and(|m| m.is_file()) {
                self.take(&path, &full)?;
            }
        }
        Ok(())
    }
}

/// The kind of an open file, by its first bytes.
fn kind_of(f: &mut File) -> io::Result<Kind> {
    let mut head = [0u8; vault::records::HEADER];
    let n = read_up_to(f, &mut head)?;
    Ok(Kind::of(&head[..n]))
}

/// The snapshot file a database journal is folded into: `db/x.snap` of `db/x.log`.
fn snap_of(path: &str) -> Option<String> {
    path.strip_suffix(".log").filter(|p| p.starts_with("db/")).map(|p| format!("{p}.snap"))
}

/// Takes the snapshot into `dir`: pauses the writes, runs `under_pause` (what must be read at that moment too), looks
/// at every carried file once (linked or copied into `dir/files`, its entry into the sealed `dir/entries.sealed`),
/// then lets the writes go on. `copy_records`: growing files are copied, never linked (a plain export reads them
/// whole later, and a linked one may grow meanwhile).
#[allow(clippy::too_many_arguments)]
pub(crate) fn collect(
    data: &Path,
    dir: &Path,
    hid: &str,
    vault: &Vault,
    gate: &gate::Gate,
    wait: Duration,
    watch: &Watch,
    (count_files, count_bytes): (u64, u64),
    copy_records: bool,
    under_pause: &mut dyn FnMut() -> Result<(), Error>,
) -> Result<Collected, Error> {
    let entries_label = format!("{SNAPSHOTS}/{hid}/{ENTRIES}");
    let out = create_private(&dir.join(ENTRIES))?;
    let mut taker = Taker {
        files_dir: dir.join(FILES),
        copy_records,
        watch,
        entries: vault.seal_writer(&entries_label, BufWriter::with_capacity(1 << 16, out))?,
        last_dir: None,
        enc: Vec::with_capacity(256),
        files: 0,
        bytes: 0,
        manifest: 0,
        unreadable: Skips::default(),
    };
    let mut skips = Skips::default();
    watch.begin(Phase::Waiting, 0, 0);
    let pause = gate.pause(wait)?;
    watch.begin(Phase::Collecting, count_files, count_bytes);
    under_pause()?;
    let made_ms = now_ms();
    // the snapshot files of the journals met so far, until the walk is past their place
    let mut snaps: Vec<String> = Vec::new();
    tree::walk(data, Purpose::Export, &mut skips, |f| -> Result<ControlFlow<()>, Error> {
        watch.check()?;
        taker.take_snaps(data, &mut snaps, Some(f.path))?;
        taker.take(f.path, f.full)?;
        snaps.extend(snap_of(f.path));
        Ok(ControlFlow::Continue(()))
    })?;
    taker.take_snaps(data, &mut snaps, None)?;
    drop(pause);
    let Taker { entries, files, bytes, manifest, unreadable, .. } = taker;
    skips.merge(unreadable);
    let out = entries.finish()?.into_inner().map_err(|e| e.into_error())?;
    out.sync_all()?;
    Ok(Collected { files, bytes, manifest, skips, made_ms })
}

/// The entries of a snapshot's folder, one at a time ([`collect`]'s `entries.sealed`).
pub(crate) fn open_entries(vault: &Vault, dir: &Path, hid: &str) -> io::Result<vault::OpenReader<BufReader<File>>> {
    let path = dir.join(ENTRIES);
    let f = File::open(&path)?;
    let len = f.metadata()?.len();
    let label = format!("{SNAPSHOTS}/{hid}/{ENTRIES}");
    vault.open_reader(&label, BufReader::with_capacity(1 << 16, f), len).map_err(io::Error::other)
}

#[allow(clippy::too_many_arguments)]
fn take(
    data: &Path,
    dir: &Path,
    hid: &str,
    vault: &Vault,
    gate: &gate::Gate,
    app: &str,
    wait: Duration,
    watch: &Watch,
    counts: (u64, u64),
) -> Result<Made, Error> {
    // read under the pause too: what an export opens with is the recovery key of that moment
    let mut recovery = None;
    let c = collect(data, dir, hid, vault, gate, wait, watch, counts, false, &mut || {
        recovery = Some(Vault::recovery_part(data)?);
        Ok(())
    })?;
    let Collected { files, bytes, manifest, skips, made_ms } = c;
    let recovery = recovery.ok_or_else(|| Error::Malformed("no recovery part".into()))?;
    let mut header = Header {
        format: FORMAT,
        app: app.to_string(),
        data_format: crate::DATA_FORMAT,
        id: hid.to_string(),
        made_ms,
        key_id: recovery.key_id,
        recovery: recovery.slot,
        files,
        bytes,
        size: 0,
    };
    let plain = plain_len(files, manifest, bytes);
    let body = chunks::sealed_len(plain);
    // the header holds the size, which holds the header's length: a few rounds settle it
    for _ in 0..8 {
        let size = header.prefix()?.len() as u64 + body;
        if size == header.size {
            break;
        }
        header.size = size;
    }
    let prefix = header.prefix()?;
    if prefix.len() as u64 + body != header.size {
        return Err(Error::Malformed("the export's size doesn't settle".into()));
    }
    let plan = serde_json::to_vec(&Plan {
        header: header.clone(),
        manifest,
        skipped: skips.named.iter().map(|k| (k.path.clone(), k.why.to_string())).collect(),
        skip_count: skips.count,
        prefix_sha256: hex::encode(Sha256::digest(&prefix)),
    })
    .map_err(|e| Error::Malformed(e.to_string()))?;
    vault.write_file(&dir.join(PLAN), &format!("{SNAPSHOTS}/{hid}/{PLAN}"), &plan)?;
    watch.begin(Phase::Done, files, bytes);
    Ok((header, prefix, skips))
}

/// A piece of the plaintext: bytes made here, or a file of the snapshot.
enum Piece {
    Bytes(Vec<u8>),
    File(String, u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Start,
    Manifest,
    Files,
    End,
    Done,
}

enum Cur {
    None,
    Bytes(Vec<u8>, usize),
    File(File, u64),
}

/// The plaintext, from a given byte on.
struct Plain<'a> {
    snap: &'a Snapshot,
    vault: &'a Vault,
    stage: Stage,
    entries: Option<vault::OpenReader<BufReader<File>>>,
    /// A file whose entry was just given: its bytes come next.
    file_next: Option<(String, u64)>,
    cur: Cur,
    /// Bytes still to pass over before the first one given.
    skip: u64,
}

impl<'a> Plain<'a> {
    fn new(snap: &'a Snapshot, vault: &'a Vault, from: u64) -> Result<Plain<'a>, Error> {
        Ok(Plain { snap, vault, stage: Stage::Start, entries: None, file_next: None, cur: Cur::None, skip: from })
    }

    fn open_entries(&self) -> io::Result<vault::OpenReader<BufReader<File>>> {
        open_entries(self.vault, &self.snap.dir, &self.snap.header.id)
    }

    fn next_entry(&mut self) -> io::Result<Option<Entry>> {
        match self.entries.as_mut() {
            Some(r) => Entry::read_from(r),
            None => Ok(None),
        }
    }

    fn next_piece(&mut self) -> io::Result<Option<Piece>> {
        let files = self.snap.header.files;
        loop {
            match self.stage {
                Stage::Start => {
                    let mut b = PLAIN_MAGIC.to_vec();
                    b.extend_from_slice(&PLAIN_FORMAT.to_be_bytes());
                    put_varint(&mut b, files);
                    self.entries = Some(self.open_entries()?);
                    self.stage = Stage::Manifest;
                    return Ok(Some(Piece::Bytes(b)));
                }
                Stage::Manifest => match self.next_entry()? {
                    Some(e) => {
                        let mut b = Vec::with_capacity(64);
                        e.encode(&mut b);
                        return Ok(Some(Piece::Bytes(b)));
                    }
                    None => {
                        self.entries = Some(self.open_entries()?);
                        self.stage = Stage::Files;
                    }
                },
                Stage::Files => {
                    if let Some((path, len)) = self.file_next.take() {
                        return Ok(Some(Piece::File(path, len)));
                    }
                    match self.next_entry()? {
                        Some(e) => {
                            let mut b = Vec::with_capacity(64);
                            e.encode(&mut b);
                            self.file_next = Some((e.path, e.len));
                            return Ok(Some(Piece::Bytes(b)));
                        }
                        None => {
                            self.entries = None;
                            self.stage = Stage::End;
                        }
                    }
                }
                Stage::End => {
                    let mut b = END_MAGIC.to_vec();
                    put_varint(&mut b, files);
                    self.stage = Stage::Done;
                    return Ok(Some(Piece::Bytes(b)));
                }
                Stage::Done => return Ok(None),
            }
        }
    }
}

impl Read for Plain<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            match &mut self.cur {
                Cur::Bytes(b, pos) if *pos < b.len() => {
                    let n = (b.len() - *pos).min(out.len());
                    out[..n].copy_from_slice(&b[*pos..*pos + n]);
                    *pos += n;
                    return Ok(n);
                }
                Cur::File(f, left) if *left > 0 => {
                    let want = (*left).min(out.len() as u64) as usize;
                    let n = f.read(&mut out[..want])?;
                    if n == 0 {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "a file of the snapshot got shorter"));
                    }
                    *left -= n as u64;
                    return Ok(n);
                }
                _ => {}
            }
            self.cur = Cur::None;
            let Some(piece) = self.next_piece()? else { return Ok(0) };
            match piece {
                Piece::Bytes(b) => {
                    if self.skip >= b.len() as u64 {
                        self.skip -= b.len() as u64;
                        continue;
                    }
                    let pos = self.skip as usize;
                    self.skip = 0;
                    self.cur = Cur::Bytes(b, pos);
                }
                Piece::File(path, len) => {
                    if self.skip >= len {
                        self.skip -= len;
                        continue;
                    }
                    let mut f = File::open(self.snap.dir.join(FILES).join(&path))?;
                    f.seek(SeekFrom::Start(self.skip))?;
                    self.cur = Cur::File(f, len - self.skip);
                    self.skip = 0;
                }
            }
        }
    }
}

/// The export file's bytes from a given byte on ([`Snapshot::reader`]).
pub struct ExportReader<'a> {
    prefix: &'a [u8],
    prefix_pos: usize,
    plain: Plain<'a>,
    chunks: vault::Chunks,
    next: u64,
    count: u64,
    /// The last chunk's plaintext bytes.
    last: usize,
    buf: Vec<u8>,
    out: Vec<u8>,
    out_pos: usize,
    /// Bytes of the next sealed chunk to pass over (a start in the middle of a chunk).
    skip: usize,
}

impl Read for ExportReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.prefix_pos < self.prefix.len() {
            let n = (self.prefix.len() - self.prefix_pos).min(out.len());
            out[..n].copy_from_slice(&self.prefix[self.prefix_pos..self.prefix_pos + n]);
            self.prefix_pos += n;
            return Ok(n);
        }
        loop {
            if self.out_pos < self.out.len() {
                let n = (self.out.len() - self.out_pos).min(out.len());
                out[..n].copy_from_slice(&self.out[self.out_pos..self.out_pos + n]);
                self.out_pos += n;
                return Ok(n);
            }
            if self.next >= self.count {
                return Ok(0);
            }
            let last = self.next + 1 == self.count;
            let want = if last { self.last } else { CHUNK };
            self.plain.read_exact(&mut self.buf[..want])?;
            self.out = self.chunks.seal(self.next, last, &self.buf[..want]).map_err(io::Error::other)?;
            self.out_pos = self.skip.min(self.out.len());
            self.skip = 0;
            self.next += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A moment of [`Taker::take`]: just before the file is opened, or just before it is linked.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum When {
        Opened,
        Linked,
    }

    type Hook = (When, PathBuf, Box<dyn FnOnce() + Send>);
    /// What the rest of the server does at that moment of a file (once).
    static HOOKS: Mutex<Vec<Hook>> = Mutex::new(Vec::new());

    pub(super) fn meanwhile(when: When, full: &Path) {
        let mut hooks = HOOKS.lock().unwrap();
        let found = hooks.iter().position(|h| h.0 == when && h.1 == full);
        let hook = found.map(|i| hooks.swap_remove(i));
        drop(hooks);
        if let Some((_, _, run)) = hook {
            run();
        }
    }

    struct Server {
        dir: tempfile::TempDir,
        data: PathBuf,
        vault: Arc<Vault>,
        recovery: String,
    }

    fn server() -> Server {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, rk) = Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        Server { data, vault: Arc::new(v), recovery: rk.as_str().to_string(), dir }
    }

    impl Server {
        fn at(&self, when: When, path: &str, run: impl FnOnce(&Path, &Vault) + Send + 'static) {
            let (data, v) = (self.data.clone(), self.vault.clone());
            HOOKS.lock().unwrap().push((when, self.data.join(path), Box::new(move || run(&data, &v))));
        }

        fn export(&self) -> Snapshot {
            Snapshot::make(&self.data, &self.vault, &gate::Gate::memory(), "0.4.1", Duration::from_secs(5)).unwrap()
        }

        /// The export taken now, restored on a new server: its data folder and its vault.
        fn restored(&self) -> (PathBuf, Vault) {
            let file = self.dir.path().join("x.smexport");
            self.export().write_to(&self.vault, &mut File::create(&file).unwrap()).unwrap();
            let (data, keys) = (self.dir.path().join("new-data"), self.dir.path().join("new-keys"));
            std::fs::create_dir_all(&data).unwrap();
            std::fs::create_dir_all(&keys).unwrap();
            let mut opts = crate::Options::new("0.4.1");
            opts.min_free = 0;
            let ex = crate::import::open_file(&file, "0.4.1").unwrap();
            let mut imp = crate::import::begin(&data, &keys, &ex, &self.recovery, &opts).unwrap();
            assert_eq!(imp.run(|_| ControlFlow::Continue(())).unwrap(), crate::Outcome::Ready);
            drop(imp);
            crate::import::switch(&data, &keys).unwrap();
            let v = Vault::open(&data, &keys).unwrap();
            (data, v)
        }
    }

    fn add(data: &Path, v: &Vault, path: &str, record: &[u8]) {
        let full = data.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        v.records(&full, path).unwrap().append(record).unwrap();
    }

    /// The database writes while the snapshot is taken (it takes no gate): a day that has only its journal is folded
    /// after its folder was listed and before the journal is opened. The day is in the export all the same, also when
    /// a new journal was begun by then.
    #[test]
    fn a_day_folded_while_its_folder_is_looked_at_is_in_the_export() {
        const DIR: &str = "db/cars/1/seg/samples.can";
        for begun_again in [false, true] {
            let s = server();
            let (log, snap) = (format!("{DIR}/2026-12-18.log"), format!("{DIR}/2026-12-18.snap"));
            let (pack, next) = (format!("{DIR}/2026-11.pack"), format!("{DIR}/2026-12-19.log"));
            add(&s.data, &s.vault, &log, b"a point");
            add(&s.data, &s.vault, &next, b"a point of the next day");
            s.vault.write_file(&s.data.join(&pack), &pack, b"a month").unwrap();
            let (l, f) = (log.clone(), snap.clone());
            s.at(When::Opened, &log, move |data, v| {
                v.write_file(&data.join(&f), &f, b"the day, folded").unwrap();
                std::fs::remove_file(data.join(&l)).unwrap();
                if begun_again {
                    add(data, v, &l, b"a point after the fold");
                }
            });
            let (data, v) = s.restored();
            let day = v.read_file(&data.join(&snap), &snap).unwrap();
            assert_eq!(day.unwrap().as_slice(), b"the day, folded", "begun again: {begun_again}");
            assert_eq!(data.join(&log).exists(), begun_again);
            assert!(data.join(&pack).exists() && data.join(&next).exists());
        }
    }

    /// A sealed file replaced (or removed) between the look at it and its link: the export holds one whole version.
    #[test]
    fn a_file_replaced_just_before_it_is_linked_is_whole_in_the_export() {
        const PATH: &str = "accounts/policy.sealed";
        const LABEL: &str = "accounts/policy";
        let before = vec![1u8; 100_000];
        for after in [Some(vec![2u8; 200_000]), Some(vec![3u8; 10]), None] {
            let s = server();
            s.vault.write_file(&s.data.join(PATH), LABEL, &before).unwrap();
            let want = after.clone().unwrap_or_else(|| before.clone());
            s.at(When::Linked, PATH, move |data, v| match after {
                Some(b) => v.write_file(&data.join(PATH), LABEL, &b).unwrap(),
                None => std::fs::remove_file(data.join(PATH)).unwrap(),
            });
            let (data, v) = s.restored();
            let got = v.read_file(&data.join(PATH), LABEL).unwrap().unwrap();
            assert!(*got == want, "{} bytes of {}", got.len(), want.len());
        }
    }

    /// The data's format is in the header; a header of a build from before it was said stays as it was made (a
    /// snapshot kept across the update must rebuild it to the byte).
    #[test]
    fn the_header_says_the_datas_format_and_an_older_one_stays_the_same() {
        let mut h = server().export().header().clone();
        assert_eq!(h.data_format, crate::DATA_FORMAT);
        h.data_format = 0;
        let old = serde_json::to_string(&h).unwrap();
        assert!(!old.contains("data_format"), "{old}");
        let again: Header = serde_json::from_str(&old).unwrap();
        assert_eq!(again.data_format, 0);
        assert_eq!(serde_json::to_string(&again).unwrap(), old);
    }
}
