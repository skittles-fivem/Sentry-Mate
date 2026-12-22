//! A sealed key/value store for the other parts of Sentry Mate (the address cache, the engine's records, kept
//! answers, a UI pack's notes...): `namespace` + `key` → bytes. A write replaces one small file. File names are a
//! keyed hash (HMAC-SHA256 with a random key kept sealed next to them), so neither namespaces nor keys show on disk:
//!
//! ```text
//! db/kv/names.key                        the hashing key (sealed)
//! db/kv/<hash of namespace>/<hash of namespace and key>.kv     a record written since the last compaction
//!       = "SMDB" | kind 8 | version | varint namespace length | namespace | varint key length | key
//!         | flag (0 a value, 1 deleted) | compressed value (see codec)
//!       (kind 4, written before values were compressed: ... | key | value. Still read.)
//! db/kv/<hash of namespace>/bundles      how the namespace's bundles are split
//!       = "SMDB" | kind 10 | version | varint namespace length | namespace | varint L
//! db/kv/<hash of namespace>/b<L>-<first L hex digits of the records' file names>.kvb     records packed together
//!       = "SMDB" | kind 9 | version | varint namespace length | namespace | varint unpacked length
//!         | compressed ( varint count | ( varint key length | key | varint value length | value )* )
//! ```
//!
//! # Compaction
//!
//! A record in a file of its own takes at least a block of the disk (4 KiB) and its own sealing, however small it
//! is, and its value is compressed alone. [`Kv::compact`] (run when the server is idle) packs a namespace's records
//! into bundles: all the values of a bundle are compressed together, at the cold level, and a bundle is one file.
//! A record's own file always wins over what a bundle holds for its key, so a write after compaction is again one
//! small file (a delete of a bundled key leaves a file that says so), taken into the bundle by the next pass.
//!
//! A namespace is split into 16^L bundles by the first L hex digits of its records' file names, L chosen so a bundle
//! unpacks to about [`BUNDLE_TARGET`] at most: a read opens one bundle (kept in memory, a bounded number of bytes),
//! never the whole namespace, however many keys there are. The split in use is written in `bundles`; bundles of
//! another split are leftovers and are removed.
//!
//! Nothing is removed before its copy is safe. A bundle is written to a temporary file and synced; that file is
//! read back from the disk, opened and compared record by record with what it must hold; only then is it renamed into
//! place, and only then are the records' own files removed. A crash at any point leaves every record readable: from
//! its own file, or from a bundle that holds the same bytes. Splitting further writes all the new bundles first,
//! then `bundles` (the switch), then removes the old ones.
//!
//! # Observers
//!
//! What keeps values of the store in memory (the engine's lists) is told of every write and delete of a key
//! ([`Kv::observe`], [`KvObserver`]), while the key's write lock is still held: it learns of the writes of one key in
//! the order the disk took them. A writer may give a note with its value ([`Kv::put_noted`]: what the value is, in the
//! writer's own words, made before the write), so the observer need not read or parse anything. A write that failed is
//! told as [`Wrote::Unsure`]: the key may read as before or as written. A compaction is not told of: it never changes
//! what a key reads as.

use crate::codec;
use crate::error::{Error, Result};
use crate::file::{Ctx, HEADER, Kind, MAGIC, Which, check_header, header, remove_if_exists, sync_dir, with_suffix};
use crate::plain::{Stamp, stamp};
use crate::segment::columns::{Reader, put_varint};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use zeroize::{Zeroize, Zeroizing};

/// The largest value kept (a store of small things; big files belong elsewhere).
pub const MAX_VALUE: usize = 16 << 20;
const STRIPES: usize = 64;
/// About how much a bundle unpacks to at most before its namespace is split further.
pub const BUNDLE_TARGET: u64 = 2 << 20;
/// A namespace is split by at most this many hex digits (16^6 bundles).
const MAX_SPLIT: u32 = 6;
/// Unpacked bundles kept in memory at most.
const CACHED_BUNDLES: u64 = 64 << 20;
/// Values of records' own files kept in memory at most, in all ([`Values`]), and the biggest one kept.
const CACHED_VALUES: usize = 32 << 20;
const CACHED_VALUE: usize = 4 << 20;
/// About what a value kept costs besides its bytes.
const VALUE_COST: usize = 256;
/// A file written longer ago than this has rested: a write of it from now on gives it another time of change (most
/// disks tell it to a few milliseconds), so its stamp stands for what it holds.
const RESTED_NS: i128 = 50_000_000;
/// [`RESTED_NS`] of a file whose time of change is a whole second: some disks keep no finer one (some two seconds).
const RESTED_COARSE_NS: i128 = 2_050_000_000;
const META: &str = "bundles";
const VALUE: u8 = 0;
const DELETED: u8 = 1;

/// What a namespace takes on disk ([`Kv::usage`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvUsage {
    pub namespace: String,
    /// Files: records of their own and bundles.
    pub files: u64,
    pub bytes: u64,
    pub disk_bytes: u64,
}

/// What [`Kv::compact`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KvCompacted {
    /// Records taken into bundles, and bundles written.
    pub records: u64,
    pub bundles: u64,
    /// Stopped before the end: the next pass carries on.
    pub stopped: bool,
    /// Damaged files met, each with its name and why: each is left as it is, and so are the records' own files that
    /// were to go into a damaged bundle.
    pub damaged: Vec<String>,
}

impl KvCompacted {
    /// Notes damage, once a file, for the pass to go past it. Any other error ends the pass.
    fn left(&mut self, e: Error) -> Result<()> {
        if !e.is_damage() {
            return Err(e);
        }
        let seen = match &e {
            Error::Damaged { file, .. } | Error::Version { file, .. } => {
                self.damaged.iter().any(|d| d.starts_with(&format!("{file} ")))
            }
            _ => false,
        };
        if !seen {
            self.damaged.push(e.to_string());
        }
        Ok(())
    }
}

/// A bundle unpacked: its records by key.
struct Bundle {
    blob: Zeroizing<Vec<u8>>,
    at: HashMap<String, (usize, usize)>,
}

impl Bundle {
    fn get(&self, key: &str) -> Option<&[u8]> {
        self.at.get(key).map(|&(a, n)| &self.blob[a..a + n])
    }
}

#[derive(Default)]
struct Bundles {
    files: HashMap<PathBuf, (Stamp, Arc<Bundle>, u64)>,
    bytes: u64,
    tick: u64,
}

/// A value kept: what its file was, the value, and when it was last used.
type ValueKept = (Stamp, Arc<Zeroizing<Vec<u8>>>, u64);

/// The values of records' own files read or written last, opened and unpacked: a log's work and a page's answers read
/// the same few records again and again (a car's meta record, its settings, a day of logs). By the hash that names
/// the record's file, each with what the file was: a file written since, by whoever, is read again. A value read is
/// kept only once its file has rested ([`rested`]); a value written here takes the place of the one before under the
/// key's write lock. The least recently used go first past [`CACHED_VALUES`].
#[derive(Default)]
struct Values {
    kept: HashMap<String, ValueKept>,
    /// The hashes by when each was last used.
    used: BTreeMap<u64, String>,
    bytes: usize,
    tick: u64,
}

impl Values {
    fn get(&mut self, hash: &str, st: Stamp) -> Option<Arc<Zeroizing<Vec<u8>>>> {
        let (was, v, used) = self.kept.get_mut(hash)?;
        if *was != st {
            return None;
        }
        self.tick += 1;
        if let Some(h) = self.used.remove(&*used) {
            self.used.insert(self.tick, h);
        }
        *used = self.tick;
        Some(v.clone())
    }

    fn put(&mut self, hash: &str, st: Stamp, value: &[u8]) {
        self.forget(hash);
        if value.len() > CACHED_VALUE {
            return;
        }
        self.tick += 1;
        self.bytes += value.len() + VALUE_COST;
        self.used.insert(self.tick, hash.to_string());
        self.kept.insert(hash.to_string(), (st, Arc::new(Zeroizing::new(value.to_vec())), self.tick));
        while self.bytes > CACHED_VALUES {
            let Some((_, oldest)) = self.used.pop_first() else { break };
            if let Some((_, v, _)) = self.kept.remove(&oldest) {
                self.bytes -= v.len() + VALUE_COST;
            }
        }
    }

    fn forget(&mut self, hash: &str) {
        if let Some((_, v, used)) = self.kept.remove(hash) {
            self.used.remove(&used);
            self.bytes -= v.len() + VALUE_COST;
        }
    }
}

/// Whether a file with this stamp has rested ([`RESTED_NS`], [`RESTED_COARSE_NS`]).
fn rested(st: Stamp) -> bool {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i128);
    let rest = if st.mtime_ns() % 1_000_000_000 == 0 { RESTED_COARSE_NS } else { RESTED_NS };
    now - st.mtime_ns() > rest
}

/// What a write of a key did, as told to the store's observers ([`Kv::observe`]).
pub enum Wrote<'a> {
    /// The value is on disk (synced and renamed into place); `Some`: the note its writer gave ([`Kv::put_noted`]).
    Put(Option<&'a (dyn std::any::Any + Send + Sync)>),
    /// The key is gone.
    Deleted,
    /// The write failed somewhere on the way: the key may read as it did before or as written.
    Unsure,
}

/// Told of every write and delete of a key of the store ([`Kv::observe`]), under the key's write lock: it must not
/// read or write the store, nor wait for anything that may (a lock of its own, held for a moment, at most).
pub trait KvObserver: Send + Sync {
    fn wrote(&self, ns: &str, key: &str, w: Wrote<'_>);
}

/// Called after each write of a key, before its observers are told, the key's write lock held (tests).
pub type AfterWrite = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Called in a listing of keys, between the look at which bundles there are and the first one opened (tests).
pub type WhileListing = Arc<dyn Fn(&Kv) + Send + Sync>;

/// Who is told of the store's writes ([`Kv::observe`]).
#[derive(Default)]
struct Watch {
    observers: Vec<std::sync::Weak<dyn KvObserver>>,
    after_write: Option<AfterWrite>,
    while_listing: Option<WhileListing>,
}

/// A record's own file, read.
enum Loose {
    Value(Vec<u8>),
    Deleted,
}

pub struct Kv {
    ctx: Arc<Ctx>,
    dir: PathBuf,
    names: OnceLock<Zeroizing<[u8; 32]>>,
    init: Mutex<()>,
    /// Writes of the same key one at a time (their temporary file is the same).
    stripes: Vec<Mutex<()>>,
    /// The callers' own locks of records ([`Kv::lock_record`]), striped as `stripes`.
    records: Vec<Mutex<()>>,
    /// Writers and listings of keys share it; a bundle taking records in holds it alone, so no record changes between
    /// being read and its own file being removed, and so does the switch to a further split.
    gate: RwLock<()>,
    /// One compaction at a time.
    compacting: Mutex<()>,
    bundles: Mutex<Bundles>,
    values: Mutex<Values>,
    /// The split of each namespace's folder as last read ([`Kv::split`]), with what its note's file was.
    splits: Mutex<HashMap<PathBuf, (Stamp, u32)>>,
    /// Reads of a key so far ([`Kv::reads`]).
    reads: std::sync::atomic::AtomicU64,
    /// Who is told of each write ([`Kv::observe`]), and whether anyone is (so writers make no notes for no one).
    watch: RwLock<Watch>,
    watched: std::sync::atomic::AtomicBool,
}

fn text(r: &mut Reader<'_>) -> Result<String> {
    let n = r.count(1)?;
    String::from_utf8(r.bytes(n)?.to_vec()).map_err(|_| Error::Corrupt("not text".into()))
}

fn put_text(b: &mut Vec<u8>, t: &str) {
    put_varint(b, t.len() as u64);
    b.extend_from_slice(t.as_bytes());
}

/// The namespace a kv file of any kind says it is of, from its first bytes.
fn peek_namespace(head: &[u8]) -> Option<String> {
    if head.len() < HEADER || &head[..4] != MAGIC {
        return None;
    }
    text(&mut Reader::new(&head[HEADER..])).ok()
}

/// The bundle's file name for a record's file name, at split `l`.
fn bundle_name(l: u32, hash: &str) -> String {
    format!("b{l}-{}.kvb", &hash[..l as usize])
}

/// `(l, prefix)` of a bundle's file name.
fn parse_bundle_name(name: &str) -> Option<(u32, &str)> {
    let (l, prefix) = name.strip_prefix('b')?.strip_suffix(".kvb")?.split_once('-')?;
    let l: u32 = l.parse().ok()?;
    (l <= MAX_SPLIT && prefix.len() == l as usize && prefix.bytes().all(|c| c.is_ascii_hexdigit()))
        .then_some((l, prefix))
}

/// The split that keeps a bundle of `total` unpacked bytes at about [`BUNDLE_TARGET`].
fn split_for(total: u64) -> u32 {
    let mut l = 0;
    while l < MAX_SPLIT && (total >> (4 * l)) > BUNDLE_TARGET {
        l += 1;
    }
    l
}

fn encode_bundle(ctx: &Ctx, ns: &str, records: &BTreeMap<String, Zeroizing<Vec<u8>>>) -> Result<Zeroizing<Vec<u8>>> {
    let mut plain = Zeroizing::new(Vec::new());
    put_varint(&mut plain, records.len() as u64);
    for (k, v) in records {
        put_text(&mut plain, k);
        put_varint(&mut plain, v.len() as u64);
        plain.extend_from_slice(v);
    }
    let mut b = Zeroizing::new(header(Kind::KvBundle));
    put_text(&mut b, ns);
    put_varint(&mut b, plain.len() as u64);
    b.extend_from_slice(&codec::compress(&plain, ctx.level(Which::Cold))?);
    Ok(b)
}

impl Kv {
    pub(crate) fn new(ctx: Arc<Ctx>, dir: PathBuf) -> Kv {
        Kv {
            ctx,
            dir,
            names: OnceLock::new(),
            init: Mutex::new(()),
            stripes: (0..STRIPES).map(|_| Mutex::new(())).collect(),
            records: (0..STRIPES).map(|_| Mutex::new(())).collect(),
            gate: RwLock::new(()),
            compacting: Mutex::new(()),
            bundles: Mutex::default(),
            values: Mutex::default(),
            splits: Mutex::default(),
            reads: std::sync::atomic::AtomicU64::new(0),
            watch: RwLock::default(),
            watched: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Tells `o` of every write and delete of a key from now on, while it lives ([`KvObserver`]). A store opened
    /// again (another `Db` of the same folder, a shadow) has observers of its own.
    pub fn observe(&self, o: std::sync::Weak<dyn KvObserver>) {
        let mut w = self.watch.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        w.observers.retain(|x| x.strong_count() > 0);
        w.observers.push(o);
        self.watched.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Whether anything observes this store's writes ([`Kv::observe`]): a writer makes a note only then.
    pub fn observed(&self) -> bool {
        self.watched.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Sets what is called after each write of a key, before its observers are told, the key's write lock held
    /// (tests: a writer stopped between its write and its note).
    #[doc(hidden)]
    pub fn after_write_for_tests(&self, hook: Option<AfterWrite>) {
        self.watch.write().unwrap_or_else(std::sync::PoisonError::into_inner).after_write = hook;
    }

    /// Sets what is called in a listing of keys once it knows which bundles there are, before it opens the first
    /// (tests: a compaction begun just then).
    #[doc(hidden)]
    pub fn while_listing_for_tests(&self, hook: Option<WhileListing>) {
        self.watch.write().unwrap_or_else(std::sync::PoisonError::into_inner).while_listing = hook;
    }

    /// Whether a compaction waits to move records, or moves them, now: a listing of keys begun now would wait (tests).
    #[doc(hidden)]
    pub fn records_move_for_tests(&self) -> bool {
        matches!(self.gate.try_read(), Err(std::sync::TryLockError::WouldBlock))
    }

    /// Whether a write of `key` holds the key's write lock now (tests).
    #[doc(hidden)]
    pub fn write_locked_for_tests(&self, ns: &str, key: &str) -> Result<bool> {
        let (_, _, stripe) = self.file(ns, key)?;
        Ok(matches!(self.stripes[stripe].try_lock(), Err(std::sync::TryLockError::WouldBlock)))
    }

    /// Tells the observers what a write of `key` did, its write lock held (they learn of one key's writes in the
    /// order the disk took them).
    fn tell(&self, ns: &str, key: &str, w: Wrote<'_>) {
        if !self.observed() {
            return;
        }
        // (taken out of the lock first: a hook that waits never holds up an observer being added)
        let (hook, observers): (Option<AfterWrite>, Vec<Arc<dyn KvObserver>>) = {
            let g = self.watch.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            (g.after_write.clone(), g.observers.iter().filter_map(std::sync::Weak::upgrade).collect())
        };
        if let Some(h) = hook {
            h(ns, key);
        }
        for o in observers {
            let w = match &w {
                Wrote::Put(n) => Wrote::Put(*n),
                Wrote::Deleted => Wrote::Deleted,
                Wrote::Unsure => Wrote::Unsure,
            };
            o.wrote(ns, key, w);
        }
    }

    /// How many reads of a key ([`Kv::get`]) this store has had since it was opened: a count for tests and figures
    /// of how many records a request reads.
    pub fn reads(&self) -> u64 {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether nothing was ever kept in this store. Looking makes nothing, unlike the first read by name, which makes
    /// the key the files are named with.
    pub fn unused(&self) -> bool {
        self.names.get().is_none() && !self.dir.join("names.key").exists()
    }

    fn name_key(&self) -> Result<&[u8; 32]> {
        if let Some(k) = self.names.get() {
            return Ok(k);
        }
        let _one = self.init.lock().map_err(|_| Error::invalid("kv lock"))?;
        if let Some(k) = self.names.get() {
            return Ok(k);
        }
        let file = self.dir.join("names.key");
        let label = self.ctx.label(&file);
        let key = match self.ctx.read(&file)? {
            Some(b) => {
                let body = check_header(&b, Kind::NameKey, &label)?;
                let mut k = Zeroizing::new([0u8; 32]);
                if body.len() != 32 {
                    return Err(Error::Damaged { file: label, why: "not a key".into() });
                }
                k.copy_from_slice(body);
                k
            }
            None => {
                let mut k = Zeroizing::new([0u8; 32]);
                getrandom::fill(&mut *k).map_err(|e| Error::invalid(format!("no random numbers: {e}")))?;
                let mut b = Zeroizing::new(header(Kind::NameKey));
                b.extend_from_slice(&*k);
                self.ctx.write_atomic(&file, &b)?;
                k
            }
        };
        Ok(self.names.get_or_init(|| key))
    }

    fn hash(&self, parts: &[&str]) -> Result<String> {
        let mut m =
            <Hmac<Sha256> as KeyInit>::new_from_slice(self.name_key()?).map_err(|_| Error::invalid("hmac key"))?;
        for p in parts {
            m.update(&(p.len() as u64).to_be_bytes());
            m.update(p.as_bytes());
        }
        Ok(hex::encode(&m.finalize().into_bytes()[..16]))
    }

    /// A record's own file, the hash that names it, and its stripe.
    fn file(&self, ns: &str, key: &str) -> Result<(PathBuf, String, usize)> {
        let d = self.hash(&["namespace", ns])?;
        let f = self.hash(&["key", ns, key])?;
        let stripe = usize::from_str_radix(&f[..2], 16).unwrap_or(0) % STRIPES;
        Ok((self.dir.join(d).join(format!("{f}.kv")), f, stripe))
    }

    /// A record's own file opened: its namespace, key and what it holds (either format).
    fn parse(&self, file: &Path, b: &[u8]) -> Result<(String, String, Loose)> {
        let label = self.ctx.label(file);
        let packed = b.get(4) == Some(&(Kind::KvPacked as u8));
        let body = check_header(b, if packed { Kind::KvPacked } else { Kind::Kv }, &label)?;
        let mut r = Reader::new(body);
        let ns = text(&mut r).map_err(|e| e.in_file(&label))?;
        let key = text(&mut r).map_err(|e| e.in_file(&label))?;
        if !packed {
            return Ok((ns, key, Loose::Value(r.rest().to_vec())));
        }
        let what = match r.u8().map_err(|e| e.in_file(&label))? {
            VALUE => Loose::Value(codec::decompress(r.rest()).map_err(|e| e.in_file(&label))?),
            DELETED if r.done() => Loose::Deleted,
            _ => return Err(Error::Damaged { file: label, why: "not a record".into() }),
        };
        Ok((ns, key, what))
    }

    /// A record's own file, if there is one, checked to be this key's.
    fn loose(&self, file: &Path, ns: &str, key: &str) -> Result<Option<Loose>> {
        let Some(b) = self.ctx.read(file)? else { return Ok(None) };
        let (n, k, what) = self.parse(file, &b)?;
        if n != ns || k != key {
            return Err(Error::Damaged { file: self.ctx.label(file), why: "holds another key".into() });
        }
        Ok(Some(what))
    }

    fn values(&self) -> std::sync::MutexGuard<'_, Values> {
        self.values.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// [`Kv::loose`], a value from memory while its file is the same ([`Values`]).
    fn own(&self, file: &Path, hash: &str, ns: &str, key: &str) -> Result<Option<Loose>> {
        let Some(st) = stamp(file)? else { return Ok(None) };
        let kept = self.values().get(hash, st);
        if let Some(v) = kept {
            return Ok(Some(Loose::Value(v.to_vec())));
        }
        let own = self.loose(file, ns, key)?;
        // kept only when the file read is the one looked at
        if let Some(Loose::Value(v)) = &own
            && rested(st)
            && stamp(file)? == Some(st)
        {
            self.values().put(hash, st, v);
        }
        Ok(own)
    }

    /// A number of what `key` is stored as now, told without reading its value: while it is the same the value is,
    /// so what was worked out from the value can be kept with it (taken before the value is read: a write meanwhile
    /// gives another number, for good). It may change without the value changing (a compaction). `None`: there is no
    /// such key, or its file was written too short a moment ago to be told from one written next.
    pub fn stamp(&self, ns: &str, key: &str) -> Result<Option<u64>> {
        use std::hash::{Hash, Hasher};
        let (file, hash, _) = self.file(ns, key)?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        if let Some(st) = stamp(&file)? {
            // (a file that says the key is gone has a number too: it reads as none while it is there)
            (0u8, st).hash(&mut h);
            return Ok(rested(st).then(|| h.finish()));
        }
        let dir = file.parent().unwrap_or(&self.dir);
        let Some(l) = self.split(dir)? else { return Ok(None) };
        let bundle = dir.join(bundle_name(l, &hash));
        let Some(st) = stamp(&bundle)?.filter(|&st| rested(st)) else { return Ok(None) };
        // (none for a key the bundle does not have: written and removed again, the bundle would be the same)
        if self.bundle(&bundle, ns)?.is_none_or(|b| b.get(key).is_none()) {
            return Ok(None);
        }
        (1u8, l, st).hash(&mut h);
        Ok(Some(h.finish()))
    }

    /// The split a namespace's bundles are in (from memory while its note's file is the same). `None`: it has no
    /// bundles.
    fn split(&self, dir: &Path) -> Result<Option<u32>> {
        let Some(st) = stamp(&dir.join(META))? else { return Ok(None) };
        let splits = || self.splits.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let kept = splits().get(dir).filter(|(was, _)| *was == st).map(|(_, l)| *l);
        if kept.is_some() {
            return Ok(kept);
        }
        let l = self.read_split(dir)?;
        if let Some(l) = l
            && rested(st)
            && stamp(&dir.join(META))? == Some(st)
        {
            splits().insert(dir.to_path_buf(), (st, l));
        }
        Ok(l)
    }

    /// [`Kv::split`] read from its file.
    fn read_split(&self, dir: &Path) -> Result<Option<u32>> {
        let file = dir.join(META);
        let Some(b) = self.ctx.read(&file)? else { return Ok(None) };
        let label = self.ctx.label(&file);
        let mut r = Reader::new(check_header(&b, Kind::KvBundles, &label)?);
        text(&mut r).map_err(|e| e.in_file(&label))?;
        let l = r.varint().map_err(|e| e.in_file(&label))?;
        if l > u64::from(MAX_SPLIT) || !r.done() {
            return Err(Error::Damaged { file: label, why: "not a split".into() });
        }
        Ok(Some(l as u32))
    }

    /// Opens and unpacks a bundle's file. `Ok(None)`: there is no such file.
    fn read_bundle(&self, file: &Path, label: &str, ns: &str) -> Result<Option<Bundle>> {
        let sealed = match std::fs::read(file) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let b = self.ctx.vault.open_sealed(label, &sealed).map_err(|e| Error::from(e).in_file(label))?;
        let damaged = |why: &str| Error::Damaged { file: label.to_string(), why: why.to_string() };
        let mut r = Reader::new(check_header(&b, Kind::KvBundle, label)?);
        if text(&mut r).map_err(|e| e.in_file(label))? != ns {
            return Err(damaged("holds another namespace"));
        }
        let len = r.varint().map_err(|e| e.in_file(label))?;
        let blob = Zeroizing::new(codec::decompress(r.rest()).map_err(|e| e.in_file(label))?);
        if blob.len() as u64 != len {
            return Err(damaged("a bundle of another length than it says"));
        }
        let mut at = HashMap::new();
        let mut r = Reader::new(&blob);
        let n = r.count(2).map_err(|e| e.in_file(label))?;
        for _ in 0..n {
            let key = text(&mut r).map_err(|e| e.in_file(label))?;
            let len = r.count(1).map_err(|e| e.in_file(label))?;
            let start = blob.len() - r.rest().len();
            r.bytes(len).map_err(|e| e.in_file(label))?;
            if at.insert(key, (start, len)).is_some() {
                return Err(damaged("a key twice"));
            }
        }
        if !r.done() {
            return Err(damaged("bytes after the last record"));
        }
        Ok(Some(Bundle { blob, at }))
    }

    /// A bundle, from memory while its file is the same. `Ok(None)`: there is no such file.
    fn bundle(&self, file: &Path, ns: &str) -> Result<Option<Arc<Bundle>>> {
        let Some(st) = stamp(file)? else { return Ok(None) };
        {
            let mut c = self.bundles.lock().map_err(|_| Error::invalid("kv lock"))?;
            c.tick += 1;
            let tick = c.tick;
            if let Some(e) = c.files.get_mut(file).filter(|e| e.0 == st) {
                e.2 = tick;
                return Ok(Some(e.1.clone()));
            }
        }
        let Some(b) = self.read_bundle(file, &self.ctx.label(file), ns)? else { return Ok(None) };
        let b = Arc::new(b);
        // kept only when the file read is the one looked at
        if stamp(file)? == Some(st) {
            let mut c = self.bundles.lock().map_err(|_| Error::invalid("kv lock"))?;
            c.tick += 1;
            let tick = c.tick;
            if let Some(old) = c.files.insert(file.to_path_buf(), (st, b.clone(), tick)) {
                c.bytes -= old.1.blob.len() as u64;
            }
            c.bytes += b.blob.len() as u64;
            while c.bytes > CACHED_BUNDLES && c.files.len() > 1 {
                let Some(oldest) = c.files.iter().min_by_key(|(_, e)| e.2).map(|(p, _)| p.clone()) else { break };
                if let Some(e) = c.files.remove(&oldest) {
                    c.bytes -= e.1.blob.len() as u64;
                }
            }
        }
        Ok(Some(b))
    }

    /// What the namespace's bundles hold for a key (the record has no file of its own).
    fn bundled(&self, dir: &Path, hash: &str, ns: &str, key: &str) -> Result<Option<Vec<u8>>> {
        // a split under way moves the bundle looked for: look again with the new split
        for _ in 0..3 {
            let Some(l) = self.split(dir)? else { return Ok(None) };
            match self.bundle(&dir.join(bundle_name(l, hash)), ns)? {
                Some(b) => return Ok(b.get(key).map(<[u8]>::to_vec)),
                None if self.split(dir)? == Some(l) => return Ok(None),
                None => {}
            }
        }
        Ok(None)
    }

    pub fn get(&self, ns: &str, key: &str) -> Result<Option<Vec<u8>>> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (file, hash, _) = self.file(ns, key)?;
        match self.own(&file, &hash, ns, key)? {
            Some(Loose::Value(v)) => Ok(Some(v)),
            Some(Loose::Deleted) => Ok(None),
            None => self.bundled(file.parent().unwrap_or(&self.dir), &hash, ns, key),
        }
    }

    fn record(ns: &str, key: &str) -> Zeroizing<Vec<u8>> {
        let mut b = Zeroizing::new(header(Kind::KvPacked));
        put_text(&mut b, ns);
        put_text(&mut b, key);
        b
    }

    pub fn put(&self, ns: &str, key: &str, value: &[u8]) -> Result<()> {
        self.put_waited(ns, key, value).map(drop)
    }

    /// [`Kv::put`], and how long it waited for the store's own locks (a compaction taking records into a bundle, a
    /// write of a key that shares its stripe), the rest of its time being the write.
    pub fn put_waited(&self, ns: &str, key: &str, value: &[u8]) -> Result<std::time::Duration> {
        self.put_with(ns, key, value, None)
    }

    /// [`Kv::put_waited`] with a note for the store's observers ([`Kv::observe`]): what the value is, in the writer's
    /// own words, made before the write (an observer neither reads nor parses the value).
    pub fn put_noted(
        &self,
        ns: &str,
        key: &str,
        value: &[u8],
        note: &(dyn std::any::Any + Send + Sync),
    ) -> Result<std::time::Duration> {
        self.put_with(ns, key, value, Some(note))
    }

    fn put_with(
        &self,
        ns: &str,
        key: &str,
        value: &[u8],
        note: Option<&(dyn std::any::Any + Send + Sync)>,
    ) -> Result<std::time::Duration> {
        if value.len() > MAX_VALUE {
            return Err(Error::invalid(format!("a value can be at most {MAX_VALUE} bytes")));
        }
        let (file, hash, stripe) = self.file(ns, key)?;
        let mut b = Kv::record(ns, key);
        b.push(VALUE);
        let mut packed = codec::compress(value, self.ctx.level(Which::Hot))?;
        b.extend_from_slice(&packed);
        packed.zeroize();
        let t = std::time::Instant::now();
        let _shared = self.gate.read().map_err(|_| Error::invalid("kv lock"))?;
        let _one = self.stripes[stripe].lock().map_err(|_| Error::invalid("kv lock"))?;
        let waited = t.elapsed();
        let r = self.ctx.write_atomic(&file, &b);
        // (what is read next is mostly what was just written; the key's write lock is held, so the value kept is the
        // last one written)
        match stamp(&file) {
            Ok(Some(st)) if r.is_ok() => self.values().put(&hash, st, value),
            _ => self.values().forget(&hash),
        }
        // (a failure may come after the rename: what the key reads as is not known)
        self.tell(ns, key, if r.is_ok() { Wrote::Put(note) } else { Wrote::Unsure });
        r?;
        Ok(waited)
    }

    /// A lock of the record `key` of `ns` for the caller's own use, held by one caller at a time: a look at what is
    /// stored and a write that must be one, or writes of the same record by two callers that must not cross. The store
    /// itself never takes it (its reads and writes go on while it is held). Records share [`STRIPES`] locks, each
    /// record's the stripe its writes take too: two records that share one share the other, so they wait for each
    /// other once, not twice. A store's locks are its own (another store's records never share them). A caller never
    /// holds two at once: two records may share one, and it is not taken twice by one thread.
    pub fn lock_record(&self, ns: &str, key: &str) -> Result<std::sync::MutexGuard<'_, ()>> {
        let (_, _, stripe) = self.file(ns, key)?;
        Ok(self.records[stripe].lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// Whether some caller holds the lock of the record ([`Kv::lock_record`]) now (tests only).
    #[doc(hidden)]
    pub fn record_locked(&self, ns: &str, key: &str) -> Result<bool> {
        let (_, _, stripe) = self.file(ns, key)?;
        Ok(matches!(self.records[stripe].try_lock(), Err(std::sync::TryLockError::WouldBlock)))
    }

    /// Writes a record the way it was written before values were compressed (for tests of old data).
    #[doc(hidden)]
    pub fn put_format1(&self, ns: &str, key: &str, value: &[u8]) -> Result<()> {
        let (file, hash, stripe) = self.file(ns, key)?;
        let mut b = Zeroizing::new(header(Kind::Kv));
        put_text(&mut b, ns);
        put_text(&mut b, key);
        b.extend_from_slice(value);
        let _shared = self.gate.read().map_err(|_| Error::invalid("kv lock"))?;
        let _one = self.stripes[stripe].lock().map_err(|_| Error::invalid("kv lock"))?;
        let r = self.ctx.write_atomic(&file, &b);
        self.values().forget(&hash);
        self.tell(ns, key, Wrote::Unsure);
        r
    }

    /// Whether there was such a key.
    pub fn delete(&self, ns: &str, key: &str) -> Result<bool> {
        self.delete_waited(ns, key).map(|(was, _)| was)
    }

    /// [`Kv::delete`], and how long it waited for the store's own locks (as [`Kv::put_waited`]).
    pub fn delete_waited(&self, ns: &str, key: &str) -> Result<(bool, std::time::Duration)> {
        let (file, hash, stripe) = self.file(ns, key)?;
        let t = std::time::Instant::now();
        let _shared = self.gate.read().map_err(|_| Error::invalid("kv lock"))?;
        let _one = self.stripes[stripe].lock().map_err(|_| Error::invalid("kv lock"))?;
        let waited = t.elapsed();
        let r = self.delete_locked(&file, &hash, ns, key);
        self.values().forget(&hash);
        self.tell(ns, key, if r.is_ok() { Wrote::Deleted } else { Wrote::Unsure });
        Ok((r?, waited))
    }

    /// [`Kv::delete_waited`] once the key's write lock is held.
    fn delete_locked(&self, file: &Path, hash: &str, ns: &str, key: &str) -> Result<bool> {
        let own = self.loose(file, ns, key)?;
        let bundled = self.bundled(file.parent().unwrap_or(&self.dir), hash, ns, key)?.is_some();
        if bundled {
            // the bundle still holds it: a file that says it is gone, until the next compaction
            if !matches!(own, Some(Loose::Deleted)) {
                let mut b = Kv::record(ns, key);
                b.push(DELETED);
                self.ctx.write_atomic(file, &b)?;
            }
        } else {
            remove_if_exists(file)?;
        }
        Ok(match own {
            Some(Loose::Value(_)) => true,
            Some(Loose::Deleted) => false,
            None => bundled,
        })
    }

    /// Every write and removal made so far on the disk: a record is as it is put, but a removed one's file may come
    /// back after a power cut until this.
    pub fn sync_folders(&self) -> Result<()> {
        if self.dir.exists() {
            vault::disk::sync_dirs(&self.dir)?;
        }
        Ok(())
    }

    /// The namespace's bundle files of the split in use.
    fn bundle_files(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let Some(l) = self.split(dir)? else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            if e.file_name().to_str().and_then(parse_bundle_name).is_some_and(|(bl, _)| bl == l) {
                out.push(e.path());
            }
        }
        out.sort();
        Ok(out)
    }

    /// Every key of a namespace (this reads each of its files: for listing now and then, not every request).
    pub fn keys(&self, ns: &str) -> Result<Vec<String>> {
        self.keys_but(ns, Err)
    }

    /// [`Kv::keys`] without those of a damaged file: one record that can't be read hides no other.
    pub fn keys_readable(&self, ns: &str) -> Result<Vec<String>> {
        self.keys_but(ns, |e| match e {
            Error::Damaged { .. } | Error::Corrupt(_) => Ok(()),
            e => Err(e),
        })
    }

    fn keys_but(&self, ns: &str, skip: impl Fn(Error) -> Result<()>) -> Result<Vec<String>> {
        let dir = self.dir.join(self.hash(&["namespace", ns])?);
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        // a compaction moves records from their own files into bundles, and from bundles into those of a further split:
        // not while this looks at them all
        let _shared = self.gate.read().map_err(|_| Error::invalid("kv lock"))?;
        let mut keys: BTreeMap<String, bool> = BTreeMap::new();
        let bundles = self.bundle_files(&dir)?;
        let hook = self.watch.read().unwrap_or_else(std::sync::PoisonError::into_inner).while_listing.clone();
        if let Some(h) = hook {
            h(self);
        }
        for f in bundles {
            match self.bundle(&f, ns) {
                Ok(Some(b)) => keys.extend(b.at.keys().map(|k| (k.clone(), true))),
                Ok(None) => {}
                Err(e) => skip(e)?,
            }
        }
        for e in rd {
            let path = e?.path();
            if path.extension().is_none_or(|x| x != "kv") {
                continue;
            }
            let read = self.ctx.read(&path).and_then(|b| b.map(|b| self.parse(&path, &b)).transpose());
            match read {
                Ok(Some((n, k, what))) if n == ns => {
                    keys.insert(k, matches!(what, Loose::Value(_)));
                }
                Ok(_) => {}
                Err(e) => skip(e)?,
            }
        }
        Ok(keys.into_iter().filter(|(_, there)| *there).map(|(k, _)| k).collect())
    }

    /// Every namespace with how many files it has and their bytes on disk as stored, and as allocated (512-byte
    /// blocks; the stored size where the system doesn't say). A namespace's name is read from the first of its files
    /// that opens; a folder none of whose files open is left out.
    pub fn usage(&self) -> Result<Vec<KvUsage>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for d in rd {
            let d = d?;
            if !d.file_type()?.is_dir() {
                continue;
            }
            let mut u = KvUsage { namespace: String::new(), files: 0, bytes: 0, disk_bytes: 0 };
            let mut named = false;
            for f in std::fs::read_dir(d.path())? {
                let f = f?;
                let path = f.path();
                let Ok(m) = f.metadata() else { continue };
                if !m.is_file() || path.extension().is_some_and(|x| x == "tmp") {
                    continue;
                }
                u.files += 1;
                u.bytes += m.len();
                u.disk_bytes += crate::file::allocated(&m);
                if !named
                    && let Ok(Some(head)) = self.ctx.read_head(&path, 1024)
                    && let Some(ns) = peek_namespace(&head)
                {
                    u.namespace = ns;
                    named = true;
                }
            }
            if named {
                out.push(u);
            }
        }
        out.sort_by(|a, b| a.namespace.cmp(&b.namespace));
        Ok(out)
    }

    /// Records in files of their own: what a compaction would take into bundles.
    pub fn pending(&self) -> Result<u64> {
        let mut n = 0;
        for dir in self.namespace_dirs()? {
            n += loose_files(&dir)?.len() as u64;
        }
        Ok(n)
    }

    /// How many namespaces have a file, also those none of whose files open ([`Kv::usage`] leaves these out: a
    /// difference says records are there that no key names).
    pub fn namespaces(&self) -> Result<usize> {
        let mut n = 0;
        for dir in self.namespace_dirs()? {
            for f in std::fs::read_dir(dir)? {
                if f?.path().extension().is_none_or(|x| x != "tmp") {
                    n += 1;
                    break;
                }
            }
        }
        Ok(n)
    }

    fn namespace_dirs(&self) -> Result<Vec<PathBuf>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for d in rd {
            let d = d?;
            if d.file_type()?.is_dir() {
                out.push(d.path());
            }
        }
        out.sort();
        Ok(out)
    }

    /// Packs every namespace's records into bundles (see the module docs). `stop` is asked between bundles.
    /// A damaged file is left as it is and told ([`KvCompacted::damaged`]); the pass goes on with the rest.
    pub fn compact(&self, stop: &dyn Fn() -> bool) -> Result<KvCompacted> {
        let _one = self.compacting.lock().map_err(|_| Error::invalid("kv lock"))?;
        let mut out = KvCompacted::default();
        for dir in self.namespace_dirs()? {
            if out.stopped {
                break;
            }
            if let Err(e) = self.compact_namespace(&dir, stop, &mut out) {
                out.left(e)?;
            }
        }
        Ok(out)
    }

    /// The namespace a folder holds, from the first of its files that says.
    fn namespace_of(&self, dir: &Path) -> Result<Option<String>> {
        for f in std::fs::read_dir(dir)? {
            let path = f?.path();
            if path.extension().is_some_and(|x| x == "tmp") {
                continue;
            }
            if let Ok(Some(head)) = self.ctx.read_head(&path, 1024)
                && let Some(ns) = peek_namespace(&head)
            {
                return Ok(Some(ns));
            }
        }
        Ok(None)
    }

    fn write_split(&self, dir: &Path, ns: &str, l: u32) -> Result<()> {
        let mut b = header(Kind::KvBundles);
        put_text(&mut b, ns);
        put_varint(&mut b, u64::from(l));
        self.ctx.write_atomic(&dir.join(META), &b)
    }

    /// Writes a bundle whole: to a temporary file, read back from the disk and compared record by record with
    /// `records`, then renamed into place. No records: the bundle is removed.
    fn write_bundle(&self, file: &Path, ns: &str, records: &BTreeMap<String, Zeroizing<Vec<u8>>>) -> Result<()> {
        if records.is_empty() {
            remove_if_exists(file)?;
            return Ok(());
        }
        let label = self.ctx.label(file);
        let sealed = self.ctx.vault.seal(&label, &encode_bundle(&self.ctx, ns, records)?)?;
        let tmp = with_suffix(file, ".tmp");
        {
            use std::io::Write;
            let mut f = crate::file::private_create(&tmp)?;
            f.write_all(&sealed)?;
            vault::disk::sync_written(&f, &tmp)?;
        }
        let back = self.read_bundle(&tmp, &label, ns)?;
        let same = back.is_some_and(|b| {
            b.at.len() == records.len() && records.iter().all(|(k, v)| b.get(k) == Some(v.as_slice()))
        });
        if !same {
            remove_if_exists(&tmp)?;
            return Err(Error::Damaged { file: label, why: "the bundle written doesn't read back the same".into() });
        }
        self.ctx.crash_point(crate::Crash::BeforeRename)?;
        vault::disk::rename(&tmp, file)?;
        if let Some(d) = file.parent() {
            sync_dir(d);
        }
        Ok(())
    }

    /// A bundle's records, to change (empty when there is no such bundle).
    fn bundle_records(&self, file: &Path, ns: &str) -> Result<BTreeMap<String, Zeroizing<Vec<u8>>>> {
        let Some(b) = self.read_bundle(file, &self.ctx.label(file), ns)? else { return Ok(BTreeMap::new()) };
        Ok(b.at.keys().filter_map(|k| b.get(k).map(|v| (k.clone(), Zeroizing::new(v.to_vec())))).collect())
    }

    /// Splits a namespace's bundles further, from `old` to `new` hex digits: the new bundles first (each from the
    /// one old bundle its records are in), then the note of the split, then the old ones go. One old bundle that is
    /// damaged: an error, and the split stays as it is.
    fn resplit(&self, dir: &Path, ns: &str, old: u32, new: u32) -> Result<()> {
        let olds: Vec<PathBuf> = self.bundle_files(dir)?;
        // (every one read before anything is written: a damaged one would leave new bundles behind for nothing, pass
        // after pass)
        for file in &olds {
            self.read_bundle(file, &self.ctx.label(file), ns)?;
        }
        for file in &olds {
            let records = self.bundle_records(file, ns)?;
            let mut parts: BTreeMap<String, BTreeMap<String, Zeroizing<Vec<u8>>>> = BTreeMap::new();
            for (k, v) in records {
                let hash = self.hash(&["key", ns, &k])?;
                parts.entry(bundle_name(new, &hash)).or_default().insert(k, v);
            }
            for (name, records) in &parts {
                self.write_bundle(&dir.join(name), ns, records)?;
            }
        }
        // the switch, and the old ones gone, with no listing of the keys under way: it would miss the old bundles it
        // had yet to open (a read of one key looks again instead)
        let _alone = self.gate.write().map_err(|_| Error::invalid("kv lock"))?;
        self.write_split(dir, ns, new)?;
        debug_assert!(old < new);
        for file in olds {
            remove_if_exists(&file)?;
        }
        sync_dir(dir);
        Ok(())
    }

    /// Packs a namespace's records. What is damaged stays as it is and is noted in `out`; the rest goes on.
    fn compact_namespace(&self, dir: &Path, stop: &dyn Fn() -> bool, out: &mut KvCompacted) -> Result<()> {
        let split = self.split(dir)?;
        // what a crash left: bundles of another split than the one in use, temporary bundles
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            let stray = match parse_bundle_name(name) {
                Some((l, _)) => split != Some(l),
                None => name.ends_with(".kvb.tmp"),
            };
            if stray {
                remove_if_exists(&e.path())?;
            }
        }
        let loose = loose_files(dir)?;
        if loose.is_empty() {
            return Ok(());
        }
        let Some(ns) = self.namespace_of(dir)? else { return Ok(()) };
        // how far to split: what the bundles unpack to (each says so in its first bytes) and the loose records
        let mut total: u64 = loose.iter().map(|(_, len)| *len).sum();
        for f in self.bundle_files(dir)? {
            let head = match self.ctx.read_head(&f, 1024) {
                Ok(head) => head,
                Err(e) => {
                    out.left(e)?;
                    continue;
                }
            };
            if let Some(head) = head {
                let mut r = Reader::new(head.get(HEADER..).unwrap_or_default());
                if text(&mut r).is_ok() {
                    total += r.varint().unwrap_or(0);
                }
            }
        }
        let mut want = split_for(total).max(split.unwrap_or(0));
        match split {
            Some(l) if l < want => {
                if let Err(e) = self.resplit(dir, &ns, l, want) {
                    out.left(e)?;
                    want = l;
                }
            }
            Some(_) => {}
            None => self.write_split(dir, &ns, want)?,
        }
        let mut groups: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        for (file, _) in loose {
            let Some(hash) = file.file_stem().and_then(|s| s.to_str()).filter(|h| h.len() == 32) else { continue };
            groups.entry(bundle_name(want, hash)).or_default().push(file);
        }
        for (name, files) in groups {
            if stop() {
                out.stopped = true;
                return Ok(());
            }
            if let Err(e) = self.take_in(dir, &ns, &dir.join(name), files, out) {
                out.left(e)?;
            }
        }
        Ok(())
    }

    /// Takes records' own files into their bundle. A damaged one stays as it is; a damaged bundle is an error, and
    /// every file stays.
    fn take_in(&self, dir: &Path, ns: &str, bundle: &Path, files: Vec<PathBuf>, out: &mut KvCompacted) -> Result<()> {
        // no record changes from here until its own file is gone
        let _alone = self.gate.write().map_err(|_| Error::invalid("kv lock"))?;
        let mut records = self.bundle_records(bundle, ns)?;
        let mut taken = Vec::new();
        for file in files {
            // one written or removed since the listing is read as it is now
            let read = self.ctx.read(&file).and_then(|b| b.map(|b| self.parse(&file, &b)).transpose());
            let (n, k, what) = match read {
                Ok(Some(record)) => record,
                Ok(None) => continue,
                Err(e) => {
                    out.left(e)?;
                    continue;
                }
            };
            if n != ns {
                out.left(Error::Damaged { file: self.ctx.label(&file), why: "holds another namespace".into() })?;
                continue;
            }
            match what {
                Loose::Value(v) => records.insert(k, Zeroizing::new(v)),
                Loose::Deleted => records.remove(&k),
            };
            taken.push(file);
        }
        if taken.is_empty() {
            return Ok(());
        }
        self.write_bundle(bundle, ns, &records)?;
        self.ctx.crash_point(crate::Crash::BeforeLooseRemoved)?;
        for file in &taken {
            remove_if_exists(file)?;
            if let Some(hash) = file.file_stem().and_then(|s| s.to_str()) {
                self.values().forget(hash);
            }
        }
        sync_dir(dir);
        out.records += taken.len() as u64;
        out.bundles += 1;
        Ok(())
    }
}

/// The records of a namespace's folder that are files of their own, with their size.
fn loose_files(dir: &Path) -> Result<Vec<(PathBuf, u64)>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let path = e.path();
        if path.extension().is_some_and(|x| x == "kv") {
            out.push((path, e.metadata()?.len()));
        }
    }
    out.sort();
    Ok(out)
}
