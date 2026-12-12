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
    Rename(PathBuf, PathBuf),
    /// A file or an empty folder removed (while watched, a tree goes one by one).
    Remove(PathBuf),
}

impl Op {
    fn path(&self) -> &Path {
        match self {
            Op::Copy(p) | Op::Sync(p) | Op::MakeDir(p) | Op::SyncDir(p) | Op::Rename(_, p) | Op::Remove(p) => p,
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
                Op::Rename(a, b) => {
                    for s in [&mut content, &mut entry] {
                        s.retain(|p| !p.starts_with(b));
                        let moved = |p: &PathBuf| match p.strip_prefix(a) {
                            Ok(r) if r.as_os_str().is_empty() => b.clone(),
                            Ok(r) => b.join(r),
                            Err(_) => p.clone(),
                        };
                        *s = s.iter().map(moved).collect();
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
    let r = act()?;
    for w in &on {
        held(&w.ops).push(op.clone());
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
    step(Op::Sync(to.to_path_buf()), || file.sync_all())?;
    Ok(n)
}

/// A rename; on the disk once the folders of both names are synced.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    step(Op::Rename(from.to_path_buf(), to.to_path_buf()), || std::fs::rename(from, to))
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
}
