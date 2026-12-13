//! Copies, renames and removals that a power cut can't undo halfway: every file copied is on the disk before this
//! says so, a new folder's entry and a rename are on the disk once their folder is synced ([`sync_dir`]), and no
//! error of a sync is dropped. For code that puts a copy in the place of the only original.
//!
//! [`watch`] is for tests: a restart of the same process can't show a write that was never synced, so a watch keeps
//! what was done under a folder, in order, can stop any step as a kill would, and can undo what a power cut then
//! would have lost ([`Watch::power_cut`]).

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// A step, as a [`Watch`] sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// A file's content copied (not on the disk yet).
    Copy(PathBuf),
    /// A file's content on the disk.
    Sync(PathBuf),
    MakeDir(PathBuf),
    /// A folder's entries on the disk.
    SyncDir(PathBuf),
    /// The whole file system's sync, for this folder: all that was done under it on the disk ([`HeldSyncs::settle`]).
    SyncAll(PathBuf),
    Rename(PathBuf, PathBuf),
    /// A file or an empty folder removed (while watched, a tree goes one by one).
    Remove(PathBuf),
}

impl Op {
    fn path(&self) -> &Path {
        match self {
            Op::Copy(p)
            | Op::Sync(p)
            | Op::MakeDir(p)
            | Op::SyncDir(p)
            | Op::SyncAll(p)
            | Op::Rename(_, p)
            | Op::Remove(p) => p,
        }
    }
}

type Stop = Box<dyn Fn(&Op) -> Option<io::Error> + Send + Sync>;

/// What was done under a folder since [`watch`] (tests).
pub struct Watch {
    dir: PathBuf,
    ops: Mutex<Vec<Op>>,
    stop: Mutex<Option<Stop>>,
}

/// The watches under way; counted apart, so that with none (always, but in tests) a step takes no lock.
static WATCHES: Mutex<Vec<Arc<Watch>>> = Mutex::new(Vec::new());
static WATCHED: AtomicUsize = AtomicUsize::new(0);

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Watches what is done under `dir` from now on, until [`Watch::end`] (tests).
#[doc(hidden)]
pub fn watch(dir: &Path) -> Arc<Watch> {
    let w = Arc::new(Watch { dir: dir.to_path_buf(), ops: Mutex::default(), stop: Mutex::new(None) });
    held(&WATCHES).push(w.clone());
    WATCHED.fetch_add(1, Ordering::SeqCst);
    w
}

impl Watch {
    /// Asks `stop` before each step from now on: an error it gives is the step's, which is not done.
    pub fn stop_at(&self, stop: impl Fn(&Op) -> Option<io::Error> + Send + Sync + 'static) {
        *held(&self.stop) = Some(Box::new(stop));
    }

    pub fn ops(&self) -> Vec<Op> {
        held(&self.ops).clone()
    }

    pub fn end(&self) {
        let mut w = held(&WATCHES);
        let n = w.len();
        w.retain(|w| !std::ptr::eq(&**w, self));
        WATCHED.fetch_sub(n - w.len(), Ordering::SeqCst);
    }

    /// What a power cut after the steps `ops` may lose: the files copied and never synced, and the new files and
    /// folders whose own folder was not synced since (both where they are now, after the renames).
    pub fn at_risk(ops: &[Op]) -> (BTreeSet<PathBuf>, BTreeSet<PathBuf>) {
        let (mut content, mut entry) = (BTreeSet::new(), BTreeSet::new());
        for op in ops {
            match op {
                Op::Copy(p) => {
                    content.insert(p.clone());
                    entry.insert(p.clone());
                }
                Op::MakeDir(p) => {
                    entry.insert(p.clone());
                }
                Op::Sync(p) => {
                    content.remove(p);
                }
                Op::SyncDir(d) => entry.retain(|p| p.parent() != Some(d)),
                Op::SyncAll(d) => {
                    content.retain(|p| !p.starts_with(d));
                    entry.retain(|p| !p.starts_with(d));
                }
                Op::Rename(a, b) => {
                    for s in [&mut content, &mut entry] {
                        s.retain(|p| !p.starts_with(b));
                        *s = s.iter().map(|p| renamed(p, a, b)).collect();
                    }
                }
                Op::Remove(p) => {
                    content.retain(|f| !f.starts_with(p));
                    entry.retain(|f| !f.starts_with(p));
                }
            }
        }
        (content, entry)
    }

    /// What a power cut now would leave (the worst case): every file copied and never synced emptied, every new file
    /// or folder whose folder was not synced gone. Returns how many. Ends the watch.
    pub fn power_cut(&self) -> usize {
        self.end();
        let (content, entry) = Watch::at_risk(&self.ops());
        for f in content.iter().filter(|f| f.exists()) {
            let _ = std::fs::write(f, b"");
        }
        for p in &entry {
            let _ = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
        }
        content.len() + entry.len()
    }
}

fn step<T>(op: Op, act: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    if WATCHED.load(Ordering::SeqCst) == 0 {
        return act();
    }
    let on: Vec<Arc<Watch>> = held(&WATCHES).iter().filter(|w| op.path().starts_with(&w.dir)).cloned().collect();
    for w in &on {
        if let Some(e) = held(&w.stop).as_ref().and_then(|s| s(&op)) {
            return Err(e);
        }
    }
    // (a sync of everything covers what was done before it began, not what is done while it runs)
    let began: Vec<usize> = on.iter().map(|w| held(&w.ops).len()).collect();
    let r = act()?;
    for (w, began) in on.iter().zip(began) {
        let mut ops = held(&w.ops);
        let at = if matches!(op, Op::SyncAll(_)) { began } else { ops.len() };
        ops.insert(at, op.clone());
    }
    Ok(r)
}

/// Whether an error of a folder's sync (or, `opening`, of opening the folder for it) says that this file system has no
/// such sync, or this user none of this folder, not that the disk failed to write.
#[cfg(unix)]
fn no_such_sync(e: &io::Error, opening: bool) -> bool {
    use io::ErrorKind as K;
    /// "Bad file descriptor", what some file systems answer for a folder (it has no kind of its own).
    const EBADF: i32 = 9;
    matches!(e.kind(), K::InvalidInput | K::Unsupported | K::IsADirectory)
        || e.raw_os_error() == Some(EBADF)
        || (opening && e.kind() == K::PermissionDenied)
}

/// The folder `dir`'s entries (what was made, renamed or removed in it) on the disk. A file system that has no such
/// sync (some network shares answer so) is left to its own ways; any other error is returned.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    if note_held(dir, |n| {
        n.dirs.insert(dir.to_path_buf());
    }) {
        return Ok(());
    }
    step(Op::SyncDir(dir.to_path_buf()), || {
        #[cfg(unix)]
        match std::fs::File::open(dir) {
            Err(e) if !no_such_sync(&e, true) => return Err(e),
            Err(_) => {}
            Ok(d) => match d.sync_all() {
                Err(e) if !no_such_sync(&e, false) => return Err(e),
                _ => {}
            },
        }
        Ok(())
    })
}

/// [`sync_dir`] of `dir` and every folder under it. The tree may be in use: what goes away meanwhile needs no sync.
pub fn sync_dirs(dir: &Path) -> io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = match e {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            e => e?,
        };
        // (an entry whose type can't be told is tried as a folder)
        let known = match e.file_type() {
            Ok(t) if !t.is_dir() => continue,
            t => t.is_ok(),
        };
        match sync_dirs(&e.path()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) if !known && e.kind() == io::ErrorKind::NotADirectory => {}
            r => r?,
        }
    }
    sync_dir(dir)
}

/// The content of the file `file` on the disk (whoever wrote it).
pub fn sync_file(file: &Path) -> io::Result<()> {
    step(Op::Sync(file.to_path_buf()), || std::fs::OpenOptions::new().write(true).open(file)?.sync_all())
}

/// `create_dir_all`, each folder it makes noted in its parent on the disk.
pub fn make_dirs(dir: &Path) -> io::Result<()> {
    make_dirs_as(dir, true)
}

/// [`make_dirs`] for an ordinary write: a folder's sync that fails is not this write's error (the folder is there and
/// the write goes on, as after a failed sync of the folder the file itself is in). Whoever deletes an original for
/// what is written so syncs the folders first ([`sync_dirs`]), and is told then.
pub fn make_dirs_for_write(dir: &Path) -> io::Result<()> {
    make_dirs_as(dir, false)
}

fn make_dirs_as(dir: &Path, strict: bool) -> io::Result<()> {
    if dir.as_os_str().is_empty() || dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        make_dirs_as(parent, strict)?;
    }
    step(Op::MakeDir(dir.to_path_buf()), || match std::fs::create_dir(dir) {
        Err(_) if dir.is_dir() => Ok(()),
        r => r,
    })?;
    match sync_dir(dir.parent().unwrap_or(dir)) {
        Err(e) if strict => Err(e),
        _ => Ok(()),
    }
}

/// Whether an error says the disk (or what this user may use of it) is full.
pub fn is_full(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded)
}

/// A file removed, nothing there being fine.
pub fn remove_file(file: &Path) -> io::Result<()> {
    match step(Op::Remove(file.to_path_buf()), || std::fs::remove_file(file)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Copies a file (its content and permissions, over what is at `to`) and returns once the content is on the disk. Its
/// name in a new place is there once the caller has synced the folder.
pub fn copy(from: &Path, to: &Path) -> io::Result<u64> {
    let (n, file) = step(Op::Copy(to.to_path_buf()), || {
        let mut src = std::fs::File::open(from)?;
        let perm = src.metadata()?.permissions();
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            o.mode(perm.mode());
        }
        let mut dst = o.open(to)?;
        dst.set_permissions(perm)?;
        Ok((io::copy(&mut src, &mut dst)?, dst))
    })?;
    // (through the handle that wrote it: an error of the writing back is told here)
    if !sync_is_held(to)? {
        step(Op::Sync(to.to_path_buf()), || file.sync_all())?;
    }
    Ok(n)
}

/// A folder whose files are written without waiting for the disk ([`hold_syncs`]): what is written under it is noted
/// instead, and put on the disk all at once ([`HeldSyncs::settle`]). Until then a power cut, or a disk that goes and
/// comes back, may lose or garble any of it, in any order, and nothing tells which. Only for a copy that can be made
/// again from what is kept elsewhere, and that is never used once this is gone unless it was settled.
///
/// Dropped without [`HeldSyncs::settle`], the folder's syncs are done as they come again, and what was written before
/// stays as it is, on the disk or not.
pub struct HeldSyncs {
    held: Arc<Held>,
    /// The folder's file system, opened before anything was written, where its one sync is enough ([`whole_syncs`]).
    #[cfg(target_os = "linux")]
    fs: Option<std::fs::File>,
}

struct Held {
    dir: PathBuf,
    noted: Mutex<Noted>,
}

#[derive(Default)]
struct Noted {
    /// Files written and not synced, where they are now.
    files: BTreeSet<PathBuf>,
    /// Folders changed and not synced.
    dirs: BTreeSet<PathBuf>,
    /// Syncs are done as they come again: nothing more is noted.
    over: bool,
}

static HELD: Mutex<Vec<Arc<Held>>> = Mutex::new(Vec::new());
static HOLDS: AtomicUsize = AtomicUsize::new(0);

/// Whether one sync of the file system `dir` is on puts everything written to it on the disk and tells of every
/// write that failed since: a file system of this machine's own, under Linux 5.8 or newer (an older one keeps a failed
/// write to the file alone, and forgets it with the file). Not so of a network share or a file system run by a
/// program, whose other end may say the data is written and then lose it.
pub fn whole_syncs(dir: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        // ext2 to ext4, XFS, Btrfs, F2FS, ZFS, bcachefs
        const OWN: [u32; 6] = [0xEF53, 0x5846_5342, 0x9123_683E, 0xF2F5_2010, 0x2FC1_2FC1, 0xCA45_1A4E];
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        // (the field's type is not the same on every processor: its low 32 bits are)
        #[allow(clippy::cast_sign_loss, clippy::unnecessary_cast, clippy::cast_possible_truncation)]
        let own = rustix::fs::statfs(dir).is_ok_and(|s| OWN.contains(&(s.f_type as u32)));
        own && tells_failed_writes(&kernel)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        false
    }
}

/// Whether a Linux of this release (`6.8.0-31-generic`) tells a failed write by its file system's sync.
#[cfg(any(target_os = "linux", test))]
fn tells_failed_writes(release: &str) -> bool {
    let mut n = release.split(|c: char| !c.is_ascii_digit()).map(str::parse::<u32>);
    matches!((n.next(), n.next()), (Some(Ok(a)), Some(Ok(b))) if (a, b) >= (5, 8))
}

/// Holds the syncs of everything written under `dir` from now on (nothing there before that is not on the disk).
pub fn hold_syncs(dir: &Path) -> HeldSyncs {
    #[cfg(target_os = "linux")]
    let fs = dir
        .ancestors()
        .find(|d| d.is_dir())
        .filter(|d| whole_syncs(d))
        .and_then(|d| std::fs::File::open(d).ok())
        // (a failed write of any program's from before, told to nobody yet, is told here: never taken for one of this
        // folder's once it is settled)
        .inspect(|f| {
            let _ = rustix::fs::syncfs(f);
        });
    let held = Arc::new(Held { dir: dir.to_path_buf(), noted: Mutex::default() });
    self::held(&HELD).push(held.clone());
    HOLDS.fetch_add(1, Ordering::SeqCst);
    HeldSyncs {
        held,
        #[cfg(target_os = "linux")]
        fs,
    }
}

impl Drop for HeldSyncs {
    fn drop(&mut self) {
        held(&self.held.noted).over = true;
        let mut h = held(&HELD);
        let n = h.len();
        h.retain(|h| !Arc::ptr_eq(h, &self.held));
        HOLDS.fetch_sub(n - h.len(), Ordering::SeqCst);
    }
}

impl HeldSyncs {
    /// Everything written under the folder on the disk: its syncs are done as they come from here on, and what was
    /// noted is synced now. After an error nothing under the folder is to be trusted (the system tells a failed write
    /// once, and a later sync would say all is well).
    pub fn settle(self) -> io::Result<()> {
        let (files, dirs) = {
            let mut n = held(&self.held.noted);
            n.over = true;
            // (kept noted: a file renamed meanwhile is synced by its rename, see `rename`)
            (n.files.clone(), n.dirs.clone())
        };
        // the whole file system at once, far quicker than a file at a time: what no program wrote lately is on the
        // disk already, the system writes it by itself within half a minute
        #[cfg(target_os = "linux")]
        if let Some(fs) = &self.fs {
            return step(Op::SyncAll(self.held.dir.clone()), || rustix::fs::syncfs(fs).map_err(io::Error::from));
        }
        for f in &files {
            match sync_file(f) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                r => r?,
            }
        }
        for d in &dirs {
            match sync_dir(d) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                r => r?,
            }
        }
        Ok(())
    }
}

/// The hold `path` is under, if any.
fn hold_of(path: &Path) -> Option<Arc<Held>> {
    if HOLDS.load(Ordering::SeqCst) == 0 {
        return None;
    }
    held(&HELD).iter().rev().find(|h| path.starts_with(&h.dir)).cloned()
}

/// Notes a sync not done, if `path`'s are held. Whether it is.
fn note_held(path: &Path, note: impl FnOnce(&mut Noted)) -> bool {
    let Some(h) = hold_of(path) else { return false };
    let mut n = held(&h.noted);
    if n.over {
        return false;
    }
    note(&mut n);
    true
}

/// A rename; on the disk once the folders of both names are synced.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    // (looked up first: a settling that begins meanwhile may not find the file under either name)
    let hold = hold_of(to);
    step(Op::Rename(from.to_path_buf(), to.to_path_buf()), || std::fs::rename(from, to))?;
    let Some(h) = hold else { return Ok(()) };
    let mut n = held(&h.noted);
    if !n.over {
        n.files.remove(to);
        let Noted { files, dirs, .. } = &mut *n;
        for s in [files, dirs] {
            let moved: Vec<PathBuf> = s.iter().filter(|p| p.starts_with(from)).cloned().collect();
            for p in moved {
                s.remove(&p);
                s.insert(renamed(&p, from, to));
            }
        }
        return Ok(());
    }
    let late = n.files.contains(from);
    drop(n);
    if late { sync_file(to) } else { Ok(()) }
}

/// Where `p`, at or under `from`, is once `from` is renamed `to`.
fn renamed(p: &Path, from: &Path, to: &Path) -> PathBuf {
    match p.strip_prefix(from) {
        Ok(r) if r.as_os_str().is_empty() => to.to_path_buf(),
        Ok(r) => to.join(r),
        Err(_) => p.to_path_buf(),
    }
}

/// Whether the sync of a file just written at `path` is left for later ([`hold_syncs`]), and noted.
pub fn sync_is_held(path: &Path) -> io::Result<bool> {
    let noted = note_held(path, |n| {
        n.files.insert(path.to_path_buf());
    });
    if noted {
        step(Op::Copy(path.to_path_buf()), || Ok(()))?;
    }
    Ok(noted)
}

/// A file just written (at `path`, through `file`) on the disk as this returns; only noted while its folder's syncs
/// are held ([`hold_syncs`]).
pub fn sync_written(file: &std::fs::File, path: &Path) -> io::Result<()> {
    if sync_is_held(path)? {
        return Ok(());
    }
    file.sync_all()
}

/// `remove_dir_all`, nothing there being fine.
pub fn remove_tree(dir: &Path) -> io::Result<()> {
    let r = if WATCHED.load(Ordering::SeqCst) == 0 { std::fs::remove_dir_all(dir) } else { remove_one_by_one(dir) };
    match r {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn remove_one_by_one(dir: &Path) -> io::Result<()> {
    let mut all: Vec<_> = std::fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    all.sort_by_key(std::fs::DirEntry::file_name);
    for e in all {
        if e.file_type()?.is_dir() {
            remove_one_by_one(&e.path())?;
        } else {
            step(Op::Remove(e.path()), || std::fs::remove_file(e.path()))?;
        }
    }
    step(Op::Remove(dir.to_path_buf()), || std::fs::remove_dir(dir))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::io::Write;

    /// What a file system without a folder sync answers is passed over, a disk that fails or is full never is.
    #[cfg(unix)]
    #[test]
    fn only_a_folder_sync_there_is_none_of_is_passed_over() {
        let e = io::Error::from_raw_os_error;
        // (EBADF, EISDIR, EINVAL)
        for code in [9, 21, 22] {
            assert!(no_such_sync(&e(code), true) && no_such_sync(&e(code), false), "{code}");
        }
        // (EACCES: a folder this user may write and not read)
        assert!(no_such_sync(&e(13), true) && !no_such_sync(&e(13), false));
        // (ENOENT, EIO, ENOSPC, EROFS)
        for code in [2, 5, 28, 30] {
            assert!(!no_such_sync(&e(code), true) && !no_such_sync(&e(code), false), "{code}");
        }
        assert!(is_full(&e(28)) && !is_full(&e(5)));
    }

    #[test]
    fn a_new_folders_failed_sync_is_the_error_of_a_copy_and_not_of_an_ordinary_write() {
        let t = tempfile::tempdir().unwrap();
        let w = watch(t.path());
        w.stop_at(|op| matches!(op, Op::SyncDir(_)).then(|| io::Error::other("failing")));
        assert!(make_dirs(&t.path().join("a")).is_err());
        make_dirs_for_write(&t.path().join("b/c")).unwrap();
        assert!(t.path().join("b/c").is_dir());
        w.end();
    }

    /// Folders that go while a tree in use is synced are passed over; the tree itself gone, or a failed sync, is not.
    #[cfg(unix)]
    #[test]
    fn folders_that_go_while_a_tree_is_synced_are_no_error() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("tree");
        for i in 0..20 {
            std::fs::create_dir_all(d.join(format!("{i}/in"))).unwrap();
        }
        let w = watch(&d);
        let top = d.clone();
        // (the first one synced takes every other away: the listing has them still)
        w.stop_at(move |op| {
            if matches!(op, Op::SyncDir(p) if *p != top) {
                for i in 0..20 {
                    let _ = std::fs::remove_dir_all(top.join(i.to_string()));
                }
            }
            None
        });
        sync_dirs(&d).unwrap();
        assert!(w.ops().contains(&Op::SyncDir(d.clone())));
        w.stop_at(|_| Some(io::Error::other("failing")));
        assert!(sync_dirs(&d).is_err());
        w.end();
        assert!(sync_dirs(&d.join("none")).is_err());
    }

    #[test]
    fn a_power_cut_loses_what_was_not_synced_and_nothing_else() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        std::fs::write(d.join("from"), b"kept").unwrap();
        let w = watch(d);
        make_dirs(&d.join("a/b")).unwrap();
        assert_eq!(copy(&d.join("from"), &d.join("a/b/one")).unwrap(), 4);
        sync_dir(&d.join("a/b")).unwrap();
        // (its folder not synced)
        copy(&d.join("from"), &d.join("a/b/two")).unwrap();
        // (its content not synced)
        w.stop_at(|op| matches!(op, Op::Sync(_)).then(|| io::Error::other("full")));
        assert!(copy(&d.join("from"), &d.join("a/b/three")).is_err(), "a failed sync is the copy's error");
        rename(&d.join("a"), &d.join("c")).unwrap();
        assert_eq!(w.power_cut(), 3);
        assert_eq!(std::fs::read(d.join("c/b/one")).unwrap(), b"kept");
        assert!(!d.join("c/b/two").exists() && !d.join("c/b/three").exists());
        // ended: nothing is kept or stopped any more
        sync_file(&d.join("from")).unwrap();
        remove_tree(&d.join("c")).unwrap();
        remove_tree(&d.join("c")).unwrap();
        assert!(!d.join("c").exists());
    }

    /// [`hold_syncs`] settled by the file system's one sync, or a file at a time, whatever the file system here.
    #[cfg(target_os = "linux")]
    fn hold_as(dir: &Path, whole: bool) -> HeldSyncs {
        let mut h = hold_syncs(dir);
        h.fs = whole.then(|| std::fs::File::open(dir.ancestors().find(|d| d.is_dir()).unwrap()).unwrap());
        h
    }
    #[cfg(not(target_os = "linux"))]
    fn hold_as(dir: &Path, _: bool) -> HeldSyncs {
        hold_syncs(dir)
    }

    #[test]
    fn a_held_folders_writes_are_on_the_disk_once_it_is_settled() {
        for whole in [false, true] {
            settled_or_not(whole);
        }
    }

    fn settled_or_not(whole: bool) {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("made");
        let write = |name: &str, to: Option<&str>| {
            let p = d.join(name);
            make_dirs_for_write(p.parent().unwrap()).unwrap();
            let f = std::fs::File::create(&p).unwrap();
            (&f).write_all(b"kept").unwrap();
            sync_written(&f, &p).unwrap();
            if let Some(to) = to {
                rename(&p, &d.join(to)).unwrap();
            }
            let _ = sync_dir(p.parent().unwrap());
        };
        for settled in [false, true] {
            let w = watch(t.path());
            let h = hold_as(&d, whole);
            write("a/one.tmp", Some("a/one"));
            write("a/two", None);
            rename(&d.join("a"), &d.join("b")).unwrap();
            assert!(sync_is_held(&d.join("b/two")).unwrap() && !sync_is_held(&t.path().join("else")).unwrap());
            if settled {
                h.settle().unwrap();
                assert!(!sync_is_held(&d.join("b/two")).unwrap());
                #[cfg(target_os = "linux")]
                assert_eq!(w.ops().contains(&Op::SyncAll(d.clone())), whole);
                assert_eq!(w.power_cut(), 0, "{:#?}", Watch::at_risk(&w.ops()));
                assert_eq!(std::fs::read(d.join("b/one")).unwrap(), b"kept");
                assert_eq!(std::fs::read(d.join("b/two")).unwrap(), b"kept");
            } else {
                drop(h);
                assert!(w.power_cut() > 0);
                assert!(!d.join("b/one").exists());
            }
        }
    }

    #[test]
    fn a_linux_from_before_5_8_is_not_asked_for_one_sync_of_all() {
        for (release, ok) in [("6.8.0-31-generic", true), ("5.8", true), ("5.10.102.1-microsoft", true), ("10.0", true)]
            .into_iter()
            .chain([("5.4.0-42", false), ("4.4.302+", false), ("", false), ("x", false), ("5", false)])
        {
            assert_eq!(tells_failed_writes(release), ok, "{release}");
        }
    }

    /// A failed sync is the settling's error.
    #[test]
    fn a_settling_tells_a_failed_sync() {
        for whole in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let w = watch(t.path());
            let h = hold_as(t.path(), whole);
            std::fs::write(t.path().join("one"), b"x").unwrap();
            assert!(sync_is_held(&t.path().join("one")).unwrap());
            w.stop_at(|op| matches!(op, Op::Sync(_) | Op::SyncAll(_)).then(|| io::Error::other("failing")));
            assert!(h.settle().is_err(), "{whole}");
            w.end();
        }
    }

    /// What is written while the file system's sync runs, or outside its folder, is not taken for being on the disk.
    #[test]
    fn a_whole_sync_covers_what_was_done_under_its_folder_before_it_began() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("made");
        std::fs::create_dir(&d).unwrap();
        let w = watch(t.path());
        let wrote = |p: &Path| step(Op::Copy(p.to_path_buf()), || std::fs::write(p, b"x")).unwrap();
        wrote(&d.join("before"));
        wrote(&t.path().join("outside"));
        step(Op::SyncAll(d.clone()), || {
            wrote(&d.join("meanwhile"));
            Ok(())
        })
        .unwrap();
        let lost = BTreeSet::from([d.join("meanwhile"), t.path().join("outside")]);
        assert_eq!(Watch::at_risk(&w.ops()), (lost.clone(), lost));
        w.end();
    }
}
