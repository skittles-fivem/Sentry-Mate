//! Day snapshots of the time series as read last, opened and unpacked, kept in memory: a page that reads the same days again (or several pages that read the same
//! days) skips opening and unpacking them. Each is kept with what its file was (inode, size and change time): a day
//! written again is a new file (written whole and renamed into place), so it is read again. A day inside a month's
//! pack is kept under `<pack>#<day>` with what the day is there ([`Stamp::packed`]). The plaintext is held as
//! the open cars' tables are (in this process's memory only, wiped when let go).
//!
//! How much: a quarter of the memory free for it, counting what the cache holds, at least 16 MiB, at most
//! [`crate::Options::max_cached_bytes`]. The memory free is the machine's available memory, or less when the
//! process's memory cgroup (v2 or v1: a container's `--memory`, a systemd unit's `MemoryMax`; the tightest of its
//! group and the parents) leaves less before its limit. Looked at again every few seconds while days are read, and once
//! a minute whatever is read ([`PlainCache::fit_now`]), so the cache gives memory back when the machine or the
//! container runs short. Without a way to tell (no `/proc`), 256 MiB. What is counted is what is held: a day kept has
//! memory of its exact size ([`exact`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

/// What a file was when it was read: a file written since is another file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Stamp {
    ino: u64,
    len: u64,
    mtime_ns: i128,
}

impl Stamp {
    /// When the file was last written, in nanoseconds since 1970.
    pub(crate) fn mtime_ns(&self) -> i128 {
        self.mtime_ns
    }

    /// The stamp of a day kept inside a month's pack ([`crate::segment::pack`]): what the day is there (its
    /// generation, its body's length and content hash), not what the pack file is, so it stays the same when the
    /// month is packed again around it. Never equal to a file's stamp.
    pub(crate) fn packed(generation: u64, len: u64, hash: u64) -> Stamp {
        Stamp { ino: hash, len, mtime_ns: -1 - i128::from(generation) }
    }

    /// The stamp of something read from two files, this one and `other` (`None`: it is not there): another one when
    /// either is another file, or when the other comes or goes.
    pub(crate) fn beside(self, other: Option<Stamp>) -> Stamp {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.ino, other).hash(&mut h);
        Stamp { ino: h.finish(), ..self }
    }
}

pub(crate) fn stamp(file: &Path) -> std::io::Result<Option<Stamp>> {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata(file) {
        Ok(m) => Ok(Some(Stamp {
            ino: m.ino(),
            len: m.len(),
            mtime_ns: i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// A snapshot's generation and its unpacked body.
pub(crate) type Plain = Arc<(u64, Zeroizing<Vec<u8>>)>;

/// A generation and its unpacked body, in memory of the body's exact size. Unpacking reserves four times the packed
/// size and then doubles, and a day kept would keep all of that; so the body is copied once into its own size and the
/// larger one is wiped (it is not made smaller in place: what moved would leave the old bytes behind).
pub(crate) fn exact(generation: u64, body: Vec<u8>) -> Plain {
    let body = Zeroizing::new(body);
    if body.capacity() == body.len() {
        return Arc::new((generation, body));
    }
    Arc::new((generation, Zeroizing::new(body.to_vec())))
}

struct Entry {
    stamp: Stamp,
    used: u64,
    plain: Plain,
}

#[derive(Default)]
struct Map {
    files: HashMap<PathBuf, Entry>,
    bytes: u64,
    tick: u64,
    /// What the cache may hold now, which bound set it, and when that was worked out.
    max: u64,
    from: LimitFrom,
    /// When the memory free was last looked at (set when a look starts, so one look runs at a time).
    looked: Option<std::time::Instant>,
}

impl Map {
    /// Lets the least recently used go down to the size allowed now, and gives them (they are wiped when dropped).
    fn fit(&mut self) -> Vec<Plain> {
        let mut gone = Vec::new();
        while self.bytes > self.max {
            let Some(oldest) = self.files.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| k.clone()) else { break };
            if let Some(e) = self.files.remove(&oldest) {
                self.bytes -= e.plain.1.len() as u64;
                gone.push(e.plain);
            }
        }
        gone
    }
}

pub(crate) struct PlainCache {
    /// The most it may hold, whatever memory there is.
    cap: u64,
    /// Where `/proc` and `/sys` are read from: `/`, or a made-up tree in tests.
    root: PathBuf,
    map: Mutex<Map>,
    /// The memory cgroups the process is in, found the first time the memory free is looked at.
    groups: std::sync::OnceLock<Groups>,
}

/// Which bound set what the cache may hold now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum LimitFrom {
    /// Neither the machine's memory nor a container's could be read: [`UNKNOWN_FREE`].
    #[default]
    Unknown,
    /// The machine's available memory.
    Host,
    /// The process's memory cgroup (a container's `--memory`, a systemd unit's `MemoryMax`) leaves less than the
    /// machine has available.
    Container,
    /// The cap ([`crate::Options::max_cached_bytes`]) is less than the memory free allows.
    Cap,
}

impl LimitFrom {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            LimitFrom::Unknown => "unknown",
            LimitFrom::Host => "host",
            LimitFrom::Container => "container",
            LimitFrom::Cap => "cap",
        }
    }
}

/// What the cache holds now (for health pages): read as it stands, nothing let go for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CacheStats {
    /// Bytes of the days kept (their unpacked bodies).
    pub bytes: u64,
    /// Days kept.
    pub entries: usize,
    /// What it may hold now (from the memory free, worked out at most [`LOOK_EVERY`] ago).
    pub limit: u64,
    /// Which bound set `limit`.
    pub limit_from: LimitFrom,
    /// The most it may hold, whatever memory there is ([`crate::Options::max_cached_bytes`]).
    pub cap: u64,
}

/// Bytes the cache may hold without a way to tell the memory free.
const UNKNOWN_FREE: u64 = 256 << 20;
/// The least it may hold when the memory free is known (unless the cap is less): a container near its limit still
/// keeps a few days rather than none.
const FLOOR: u64 = 16 << 20;
/// How often the memory free is looked at again.
const LOOK_EVERY: std::time::Duration = std::time::Duration::from_secs(3);
/// A cgroup limit this big or bigger is no limit (cgroup v1 tells "none" as about 2^63 rounded to a page).
const NO_LIMIT: u64 = 1 << 60;

/// The memory cgroups the process is in, its own first and then each parent up to the hierarchy's root: their
/// folders (those there; a container without its own cgroup namespace sees the host's path, missing inside it).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Groups {
    /// cgroup v2 (`memory.max`, `memory.current`).
    V2(Vec<PathBuf>),
    /// cgroup v1's memory controller (`memory.limit_in_bytes`, `memory.usage_in_bytes`).
    V1(Vec<PathBuf>),
    None,
}

impl Groups {
    /// From `/proc/self/cgroup` under `root`: v1's memory controller when it has one (a hybrid machine keeps memory
    /// there), else the v2 hierarchy.
    fn find(root: &Path) -> Groups {
        let Ok(text) = std::fs::read_to_string(root.join("proc/self/cgroup")) else { return Groups::None };
        let (mut v1, mut v2) = (None, None);
        for line in text.lines() {
            let mut parts = line.splitn(3, ':');
            let (Some(id), Some(controllers), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            if controllers.split(',').any(|c| c == "memory") {
                v1 = Some(path);
            } else if id == "0" && controllers.is_empty() {
                v2 = Some(path);
            }
        }
        let mount = root.join("sys/fs/cgroup");
        match (v1, v2) {
            (Some(p), _) => Groups::V1(chain(&mount.join("memory"), p)),
            (None, Some(p)) => Groups::V2(chain(&mount, p)),
            (None, None) => Groups::None,
        }
    }

    /// The least memory any of the groups leaves before its limit: the limit less what it uses, not counting the
    /// file pages it could drop (`inactive_file`). `None` when no group has a limit that can be read.
    fn headroom(&self) -> Option<u64> {
        let (dirs, limit, usage, inactive) = match self {
            Groups::V2(d) => (d, "memory.max", "memory.current", "inactive_file"),
            Groups::V1(d) => (d, "memory.limit_in_bytes", "memory.usage_in_bytes", "total_inactive_file"),
            Groups::None => return None,
        };
        dirs.iter()
            .filter_map(|d| {
                let limit = read_count(&d.join(limit)).filter(|&l| l < NO_LIMIT)?;
                let used = read_count(&d.join(usage))?;
                let dropped = stat(&d.join("memory.stat"), inactive).unwrap_or(0).min(used);
                Some(limit.saturating_sub(used - dropped))
            })
            .min()
    }
}

/// The folder of the group at `path` under the hierarchy mounted at `mount`, then each parent's up to `mount`. Only
/// the path's plain parts are followed: a process outside its cgroup namespace's root sees `/../x`, and `..` would
/// lead out of the mount.
fn chain(mount: &Path, path: &str) -> Vec<PathBuf> {
    let rel: PathBuf = Path::new(path).components().filter(|c| matches!(c, std::path::Component::Normal(_))).collect();
    let mut rel = rel.as_path();
    let mut out = Vec::new();
    loop {
        let dir = if rel.as_os_str().is_empty() { mount.to_path_buf() } else { mount.join(rel) };
        if dir.is_dir() {
            out.push(dir);
        }
        match rel.parent() {
            Some(p) => rel = p,
            None => return out,
        }
    }
}

/// A file holding one count (`max` and anything else not a count: none).
fn read_count(file: &Path) -> Option<u64> {
    std::fs::read_to_string(file).ok()?.trim().parse().ok()
}

/// A count from a `key value` file (`memory.stat`).
fn stat(file: &Path, key: &str) -> Option<u64> {
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.lines().find(|l| l.split_whitespace().next() == Some(key))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// Memory free for the process now, and which bound that is: the machine's available memory, or what its memory
/// cgroup leaves when that is less.
fn free_memory(root: &Path, groups: &Groups) -> Option<(u64, LimitFrom)> {
    let host = std::fs::read_to_string(root.join("proc/meminfo")).ok().and_then(|t| {
        let line = t.lines().find(|l| l.starts_with("MemAvailable:"))?;
        line.split_whitespace().nth(1)?.parse::<u64>().ok().map(|k| k.saturating_mul(1024))
    });
    match (host, groups.headroom()) {
        (Some(h), Some(c)) if c < h => Some((c, LimitFrom::Container)),
        (Some(h), _) => Some((h, LimitFrom::Host)),
        (None, Some(c)) => Some((c, LimitFrom::Container)),
        (None, None) => None,
    }
}

/// What the cache may hold given the memory free (`None`: can't be told) and what it holds now: a quarter of the
/// two, at least [`FLOOR`], at most `cap`.
fn budget(free: Option<(u64, LimitFrom)>, held: u64, cap: u64) -> (u64, LimitFrom) {
    let (want, from) = match free {
        Some((free, from)) => ((free.saturating_add(held) / 4).max(FLOOR), from),
        None => (UNKNOWN_FREE, LimitFrom::Unknown),
    };
    if cap < want { (cap, LimitFrom::Cap) } else { (want, from) }
}

impl PlainCache {
    pub(crate) fn new(cap: u64) -> PlainCache {
        PlainCache::with_root(cap, Path::new("/"))
    }

    /// A cache that reads `/proc` and `/sys` under `root`.
    pub(crate) fn with_root(cap: u64, root: &Path) -> PlainCache {
        PlainCache {
            cap,
            root: root.to_path_buf(),
            map: Mutex::new(Map::default()),
            groups: std::sync::OnceLock::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Map> {
        self.map.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The map, locked, with the size allowed worked out again if it was not in the last [`LOOK_EVERY`]; lets
    /// nothing go. The memory files (`memory.stat` makes the kernel flush its counters, which can take a while) are
    /// read without the lock held: the other callers meanwhile use the size worked out before. Only the very first
    /// look, with nothing worked out before, holds the lock while it reads.
    fn looked(&self) -> std::sync::MutexGuard<'_, Map> {
        let mut m = self.lock();
        let first = match m.looked {
            Some(t) if t.elapsed() < LOOK_EVERY => return m,
            Some(_) => false,
            None => true,
        };
        m.looked = Some(std::time::Instant::now());
        let kept = first.then_some(m);
        let free = free_memory(&self.root, self.groups.get_or_init(|| Groups::find(&self.root)));
        let mut m = kept.unwrap_or_else(|| self.lock());
        (m.max, m.from) = budget(free, m.bytes, self.cap);
        m
    }

    /// What it holds now, and may hold (worked out now if not in the last [`LOOK_EVERY`]; nothing let go for it).
    pub(crate) fn stats(&self) -> CacheStats {
        let m = self.looked();
        CacheStats { bytes: m.bytes, entries: m.files.len(), limit: m.max, limit_from: m.from, cap: self.cap }
    }

    /// Works the size allowed out again (if not in the last [`LOOK_EVERY`]) and lets go what is over it: for a server
    /// nobody reads from, whose cache would otherwise keep its size while the machine's other programs run short.
    pub(crate) fn fit_now(&self) {
        let mut m = self.looked();
        let gone = m.fit();
        // (wiping what goes can take a while: not with the lock held, a page's reads want it)
        drop(m);
        drop(gone);
    }

    pub(crate) fn get(&self, file: &Path, stamp: Stamp) -> Option<Plain> {
        let mut m = self.looked();
        m.fit();
        m.tick += 1;
        let tick = m.tick;
        let e = m.files.get_mut(file)?;
        if e.stamp != stamp {
            return None;
        }
        e.used = tick;
        Some(e.plain.clone())
    }

    /// Forgets every day kept of the files under `dir` (a car's folder swapped for another: nothing read from the
    /// old one is given again, even a file whose stamp the new one happens to share).
    pub(crate) fn forget_under(&self, dir: &Path) {
        let mut m = self.lock();
        let gone: Vec<PathBuf> = m.files.keys().filter(|p| p.starts_with(dir)).cloned().collect();
        for p in gone {
            if let Some(e) = m.files.remove(&p) {
                m.bytes -= e.plain.1.len() as u64;
            }
        }
    }

    /// The length and the capacity of every body kept.
    #[cfg(test)]
    pub(crate) fn sizes(&self) -> Vec<(usize, usize)> {
        self.lock().files.values().map(|e| (e.plain.1.len(), e.plain.1.capacity())).collect()
    }

    pub(crate) fn put(&self, file: &Path, stamp: Stamp, plain: Plain) {
        let size = plain.1.len() as u64;
        let mut m = self.looked();
        m.fit();
        if size > m.max / 4 {
            return;
        }
        m.tick += 1;
        let tick = m.tick;
        if let Some(old) = m.files.insert(file.to_path_buf(), Entry { stamp, used: tick, plain }) {
            m.bytes -= old.plain.1.len() as u64;
        }
        m.bytes += size;
        m.fit();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;

    fn plain(generation: u64, len: usize) -> Plain {
        Arc::new((generation, Zeroizing::new(vec![7u8; len])))
    }

    /// A made-up `/proc` and `/sys` under a temp dir: `files` are `(path under the root, contents)`.
    fn tree(files: &[(&str, String)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let f = root.path().join(path);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        }
        root
    }

    fn meminfo(available: u64) -> (&'static str, String) {
        (
            "proc/meminfo",
            format!("MemTotal:       67108864 kB\nMemFree:  1000 kB\nMemAvailable:   {} kB\n", available / 1024),
        )
    }

    fn free(root: &Path) -> Option<(u64, LimitFrom)> {
        free_memory(root, &Groups::find(root))
    }

    #[test]
    fn stats_tell_the_bytes_days_and_limit_kept() {
        let c = PlainCache::new(64 << 20);
        // the limit is worked out before the cache is first used
        let s = c.stats();
        assert_eq!((s.bytes, s.entries, s.cap), (0, 0, 64 << 20), "{s:?}");
        assert!(s.limit <= s.cap, "{s:?}");
        let dir = Path::new("/made/up/cars/7");
        c.put(&dir.join("2026-01-02.snap"), Stamp::packed(1, 1000, 11), plain(1, 1000));
        c.put(&dir.join("2026-01-03.snap"), Stamp::packed(1, 3000, 12), plain(1, 3000));
        c.put(&Path::new("/made/up/cars/8").join("2026-01-02.snap"), Stamp::packed(2, 500, 13), plain(2, 500));
        let s = c.stats();
        assert_eq!((s.bytes, s.entries, s.cap), (4500, 3, 64 << 20), "{s:?}");
        // the limit is worked out from the memory free, never above the cap, and holds what was kept
        assert!(s.limit <= s.cap && s.limit >= s.bytes, "{s:?}");
        // a day written again replaces what was kept of it
        c.put(&dir.join("2026-01-03.snap"), Stamp::packed(2, 2000, 14), plain(2, 2000));
        assert_eq!((c.stats().bytes, c.stats().entries), (3500, 3));
        c.forget_under(dir);
        assert_eq!((c.stats().bytes, c.stats().entries), (500, 1));
    }

    #[test]
    fn cgroup_v2_limit_tighter_than_host_bounds_the_cache() {
        let root = tree(&[
            meminfo(40 * GB),
            ("proc/self/cgroup", "0::/system.slice/sentry-mate.service\n".into()),
            ("sys/fs/cgroup/system.slice/sentry-mate.service/memory.max", format!("{}\n", 8 * GB)),
            ("sys/fs/cgroup/system.slice/sentry-mate.service/memory.current", format!("{}\n", 2 * GB)),
        ]);
        assert_eq!(free(root.path()), Some((6 * GB, LimitFrom::Container)));
        let c = PlainCache::with_root(64 * GB, root.path());
        let s = c.stats();
        assert_eq!((s.limit, s.limit_from), (6 * GB / 4, LimitFrom::Container), "{s:?}");
        // a host with less available than the container's room: the host bounds it
        let root = tree(&[
            meminfo(GB),
            ("proc/self/cgroup", "0::/a\n".into()),
            ("sys/fs/cgroup/a/memory.max", format!("{}\n", 8 * GB)),
            ("sys/fs/cgroup/a/memory.current", "0\n".into()),
        ]);
        assert_eq!(free(root.path()), Some((GB, LimitFrom::Host)));
    }

    #[test]
    fn cgroup_v2_parent_limit_tighter_than_leaf_bounds_the_cache() {
        let root = tree(&[
            meminfo(40 * GB),
            ("proc/self/cgroup", "0::/box/app\n".into()),
            ("sys/fs/cgroup/box/memory.max", format!("{}\n", 4 * GB)),
            ("sys/fs/cgroup/box/memory.current", format!("{}\n", 3 * GB)),
            ("sys/fs/cgroup/box/app/memory.max", format!("{}\n", 16 * GB)),
            ("sys/fs/cgroup/box/app/memory.current", format!("{}\n", 2 * GB)),
        ]);
        assert_eq!(free(root.path()), Some((GB, LimitFrom::Container)));
        // file pages the group could drop are not counted as used
        let root = tree(&[
            meminfo(40 * GB),
            ("proc/self/cgroup", "0::/box\n".into()),
            ("sys/fs/cgroup/box/memory.max", format!("{}\n", 4 * GB)),
            ("sys/fs/cgroup/box/memory.current", format!("{}\n", 3 * GB)),
            ("sys/fs/cgroup/box/memory.stat", format!("anon 1\nactive_file 5\ninactive_file {}\n", GB)),
        ]);
        assert_eq!(free(root.path()), Some((2 * GB, LimitFrom::Container)));
    }

    #[test]
    fn cgroup_v2_max_means_no_limit() {
        let root = tree(&[
            meminfo(40 * GB),
            ("proc/self/cgroup", "0::/user.slice\n".into()),
            ("sys/fs/cgroup/user.slice/memory.max", "max\n".into()),
            ("sys/fs/cgroup/user.slice/memory.current", format!("{}\n", 39 * GB)),
        ]);
        assert_eq!(free(root.path()), Some((40 * GB, LimitFrom::Host)));
        let s = PlainCache::with_root(64 * GB, root.path()).stats();
        assert_eq!((s.limit, s.limit_from), (10 * GB, LimitFrom::Host), "{s:?}");
        // and the cap bounds it when the memory free would allow more
        let s = PlainCache::with_root(4 * GB, root.path()).stats();
        assert_eq!((s.limit, s.limit_from), (4 * GB, LimitFrom::Cap), "{s:?}");
    }

    #[test]
    fn cgroup_v1_memory_limit_bounds_the_cache() {
        let root = tree(&[
            meminfo(40 * GB),
            ("proc/self/cgroup", "12:cpu,cpuacct:/docker/abc\n4:memory:/docker/abc\n0::/\n".into()),
            ("sys/fs/cgroup/memory/docker/abc/memory.limit_in_bytes", format!("{}\n", 2 * GB)),
            ("sys/fs/cgroup/memory/docker/abc/memory.usage_in_bytes", format!("{}\n", GB)),
            ("sys/fs/cgroup/memory/memory.limit_in_bytes", "9223372036854771712\n".into()),
            ("sys/fs/cgroup/memory/memory.usage_in_bytes", format!("{}\n", 30 * GB)),
        ]);
        assert_eq!(free(root.path()), Some((GB, LimitFrom::Container)));
        // a container's namespace showing the host's path: the hierarchy's root is read
        let root = tree(&[
            meminfo(40 * GB),
            ("proc/self/cgroup", "4:memory:/docker/abc\n".into()),
            ("sys/fs/cgroup/memory/memory.limit_in_bytes", format!("{}\n", 2 * GB)),
            ("sys/fs/cgroup/memory/memory.usage_in_bytes", format!("{}\n", GB)),
        ]);
        assert_eq!(free(root.path()), Some((GB, LimitFrom::Container)));
    }

    #[test]
    fn cgroup_path_outside_the_namespace_root_stays_under_the_mount() {
        // a process outside its cgroup namespace's root sees `/../x`: `..` is not followed out of the mount
        let root = tree(&[
            meminfo(40 * GB),
            ("proc/self/cgroup", "0::/../x\n".into()),
            ("sys/fs/x/memory.max", format!("{}\n", GB)),
            ("sys/fs/x/memory.current", format!("{}\n", GB / 2)),
            ("sys/fs/memory.max", format!("{}\n", GB)),
            ("sys/fs/memory.current", format!("{}\n", GB / 2)),
            ("sys/fs/cgroup/x/memory.max", format!("{}\n", 2 * GB)),
            ("sys/fs/cgroup/x/memory.current", format!("{}\n", GB)),
        ]);
        let mount = root.path().join("sys/fs/cgroup");
        assert_eq!(chain(&mount, "/../x"), vec![mount.join("x"), mount.clone()]);
        assert_eq!(chain(&mount, "/.."), vec![mount.clone()]);
        assert_eq!(free(root.path()), Some((GB, LimitFrom::Container)));
    }

    #[test]
    fn a_later_look_reads_the_memory_free_again() {
        let root = tree(&[
            meminfo(40 * GB),
            ("proc/self/cgroup", "0::/box\n".into()),
            ("sys/fs/cgroup/box/memory.max", format!("{}\n", 8 * GB)),
            ("sys/fs/cgroup/box/memory.current", format!("{}\n", 4 * GB)),
        ]);
        let c = PlainCache::with_root(64 * GB, root.path());
        assert_eq!(c.stats().limit, GB);
        std::fs::write(root.path().join("sys/fs/cgroup/box/memory.current"), format!("{}\n", 6 * GB)).unwrap();
        // not looked at again before LOOK_EVERY
        assert_eq!(c.stats().limit, GB);
        let Some(long_ago) = std::time::Instant::now().checked_sub(LOOK_EVERY * 2) else { return };
        c.lock().looked = Some(long_ago);
        let s = c.stats();
        assert_eq!((s.limit, s.limit_from), (GB / 2, LimitFrom::Container), "{s:?}");
    }

    #[test]
    fn a_cache_nobody_reads_from_shrinks_with_the_memory_free() {
        let root = tree(&[
            meminfo(40 * GB),
            ("proc/self/cgroup", "0::/box\n".into()),
            ("sys/fs/cgroup/box/memory.max", format!("{}\n", 8 * GB)),
            ("sys/fs/cgroup/box/memory.current", format!("{}\n", GB)),
        ]);
        let c = PlainCache::with_root(64 * GB, root.path());
        let day = |i: u64| PathBuf::from(format!("/made/up/cars/7/2026-01-0{i}.snap"));
        for i in 1..=5 {
            c.put(&day(i), Stamp::packed(1, 8 * MB, i), plain(1, 8 << 20));
        }
        c.fit_now();
        let s = c.stats();
        assert_eq!((s.bytes, s.entries), (40 * MB, 5), "there is room for all of them");
        // the first is read again, then another program takes the memory
        assert!(c.get(&day(1), Stamp::packed(1, 8 * MB, 1)).is_some());
        std::fs::write(root.path().join("sys/fs/cgroup/box/memory.current"), format!("{}\n", 8 * GB)).unwrap();
        let Some(long_ago) = std::time::Instant::now().checked_sub(LOOK_EVERY * 2) else { return };
        c.lock().looked = Some(long_ago);
        c.fit_now();
        // a quarter of the 40 MB is under the floor; the two used last stay
        let m = c.lock();
        let mut left: Vec<PathBuf> = m.files.keys().cloned().collect();
        left.sort();
        assert_eq!((m.bytes, m.max, left), (FLOOR, FLOOR, vec![day(1), day(5)]));
    }

    #[test]
    fn a_body_kept_has_memory_of_its_exact_size() {
        let mut body = Vec::with_capacity(4096);
        body.extend_from_slice(b"made up");
        for body in [body, b"made up".to_vec()] {
            let p = exact(3, body);
            assert_eq!((p.0, p.1.as_slice(), p.1.capacity()), (3, b"made up".as_slice(), 7));
        }
        assert_eq!(exact(1, Vec::with_capacity(64)).1.capacity(), 0);
    }

    #[test]
    fn unreadable_cgroup_files_fall_back_to_host() {
        // no cgroup file, a group without its files, garbage in them
        for files in [
            vec![meminfo(12 * GB)],
            vec![meminfo(12 * GB), ("proc/self/cgroup", "0::/gone\n".into())],
            vec![
                meminfo(12 * GB),
                ("proc/self/cgroup", "0::/a\n".into()),
                ("sys/fs/cgroup/a/memory.max", "lots\n".into()),
                ("sys/fs/cgroup/a/memory.current", format!("{}\n", GB)),
            ],
            vec![
                meminfo(12 * GB),
                ("proc/self/cgroup", "0::/a\n".into()),
                ("sys/fs/cgroup/a/memory.max", format!("{}\n", GB)),
            ],
        ] {
            let root = tree(&files);
            assert_eq!(free(root.path()), Some((12 * GB, LimitFrom::Host)), "{files:?}");
        }
        // nothing at all can be read: 256 MiB
        let root = tree(&[]);
        assert_eq!(free(root.path()), None);
        let s = PlainCache::with_root(4 * GB, root.path()).stats();
        assert_eq!((s.limit, s.limit_from), (UNKNOWN_FREE, LimitFrom::Unknown), "{s:?}");
    }

    #[test]
    fn cgroup_near_its_limit_leaves_a_small_budget_with_a_floor() {
        let root = tree(&[
            meminfo(40 * GB),
            ("proc/self/cgroup", "0::/box\n".into()),
            ("sys/fs/cgroup/box/memory.max", format!("{}\n", 8 * GB)),
            ("sys/fs/cgroup/box/memory.current", format!("{}\n", 8 * GB - 40 * MB)),
        ]);
        let s = PlainCache::with_root(4 * GB, root.path()).stats();
        assert_eq!((s.limit, s.limit_from), (FLOOR, LimitFrom::Container), "{s:?}");
        // over its limit (it happens for a moment): still the floor
        std::fs::write(root.path().join("sys/fs/cgroup/box/memory.current"), format!("{}\n", 9 * GB)).unwrap();
        assert_eq!(budget(free(root.path()), 0, 4 * GB), (FLOOR, LimitFrom::Container));
        // what the cache holds counts as free for it (it is part of the group's use)
        assert_eq!(budget(Some((40 * MB, LimitFrom::Container)), 400 * MB, 4 * GB), (110 * MB, LimitFrom::Container));
        // the floor never goes above the cap
        assert_eq!(budget(Some((0, LimitFrom::Container)), 0, MB), (MB, LimitFrom::Cap));
    }
}
