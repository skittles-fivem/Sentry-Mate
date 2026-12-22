//! A car's history built beside the one in use, then switched to at once (a full rebuild: everything worked out from
//! the stored logs made again, while the pages keep reading the old history).
//!
//! - **The shadow** ([`Db::shadow`]) is a db of its own in a folder of the data folder (`<data>/<name>/db/...`, a
//!   name starting with a dot, so a move or an export never carries it), sealed with the same vault. Its files'
//!   labels are their paths under *its* data folder, the same as the files they stand in for, so a car's folder built
//!   there opens unchanged once it is moved into place. It starts from a copy of the fleet, the places, the settings
//!   and the car's folder without its SMO series (`seg/*.can`: those are made again); its key/value store starts
//!   empty (the engine copies in what it keeps).
//! - **The switch** ([`Db::adopt_car`]): the newest copy of the series the shadow does not make (the APIs' and the
//!   imports') is put in it, then the car's folder is swapped for the shadow's with two renames under the car's lock,
//!   and the car's summary takes the shadow's counts. The copy is made while the car is in use, and only what
//!   changed since is copied again under its lock (`Mirror`), so the car is read and written meanwhile: an import of
//!   years, gigabytes to copy, holds it for as long as it takes to look at its files' sizes and times. A new
//!   shadow's copy of the car's folder is made the same way. A sealed note (`db/adopt`) is written once the copy is
//!   complete, under the lock, just before the first rename, and removed after the second, so a crash between them
//!   is finished on the next open ([`finish_adopt`]): either the old folder or the new one is in place, never
//!   neither nor half of one. An error between them is undone at once (`Swap`), and a note that outlives its switch
//!   never replaces a folder in use: the car may have been written since. A note an older server left is of a copy
//!   it never synced: the car's old folder is kept or put back (`settle`), or the new one where that server deleted
//!   the old one, and the engine makes the car again.
//! - **A power cut** ([`vault::disk`]): what is copied is on the disk, folders and all, before anything stands on it:
//!   each file as it is copied, unless its folder's syncs are held ([`disk::hold_syncs`]: then before its switch, by
//!   who holds them) (so the passes the car is in use for sync their own, the one under its lock only what
//!   it copies), a new shadow's before [`Db::shadow`] returns, everything before the note. A sync that fails stops
//!   the switch before its note, the history in use as it was. The old folder is deleted only once the new one is in
//!   place on the disk.
//! - **Its removal** ([`Db::remove_shadow`]): renamed into the db's trash first, which every open empties, so a shadow
//!   is there whole or not at all. A disk too full for that (the shadow may be what filled it) has its fleet's files
//!   deleted first, then the rest, in place: a shadow without them is none ([`shadow_there`]).

use crate::error::{Error, Result};
use crate::file::{Ctx, Kind, check_header, header, remove_if_exists};
use crate::fleet::FleetOp;
use crate::plain::Stamp;
use crate::{Crash, Db, Options, Tally, lock};
use model::{CarId, Stream};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use vault::disk;

/// Unlocked passes over the car's folder after the first, at most, before the one under its lock.
const MORE_PASSES: usize = 3;
/// What a pass may copy and still be the last unlocked one: the pass under the lock copies about as much again.
const SETTLED_COPY_BYTES: u64 = 8 << 20;
/// And how many files: each is synced on its own, so under the lock it is their number that counts, not their size
/// (a hard disk syncs some tens a second).
pub const SETTLED_COPY_FILES: usize = 32;

/// How a shadow's copy of a car went ([`Db::shadow_report`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShadowReport {
    /// Bytes copied in all.
    pub bytes: u64,
    /// Passes over the car's folder while it was in use.
    pub passes: usize,
    /// How long the last pass held the car's lock (ms), and what it copied.
    pub locked_ms: u64,
    pub locked_bytes: u64,
}

/// A switch's copy made while the car was in use ([`Db::adopt_prepare`]), finished by [`Db::adopt_finish`].
pub struct AdoptPrep {
    mirror: Mirror,
    from_rel: String,
}

/// How far a switch is ([`Db::adopt_car_with`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdoptProgress {
    /// Bytes of the inputs' series copied into the shadow so far.
    Copied(u64),
    /// The copy is done (its bytes) and the folders are swapped now.
    Swapping(u64),
}

/// The note a switch keeps while its two renames are under way.
const NOTE: &str = "adopt";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Note {
    car: CarId,
    /// The shadow's folder, under the data folder.
    from: String,
    /// What the shadow holds was on the disk before this was written: not so of a note an older server wrote (which
    /// reads this one as its own, leaving this out).
    #[serde(default)]
    synced: bool,
}

/// The files of the fleet, the places and the settings (each a snapshot and a journal).
const SHARED: [&str; 3] = ["fleet", "places", "settings"];

fn shadow_name_ok(name: &str) -> bool {
    name.len() > 1
        && name.starts_with('.')
        && name[1..].bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

/// A file written this recently may be written again within the same tick of the file system's clock, its size
/// unchanged: it is copied again under the car's lock.
const SETTLED_NS: i128 = 2_000_000_000;

fn now_ns() -> i128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i128::try_from(d.as_nanos()).unwrap_or(i128::MAX))
}

fn not_found(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
}

/// A copy that could not be put on the disk, said so (nothing was switched).
fn not_on_disk(e: Error) -> Error {
    match e {
        Error::Io(e) => Error::Io(std::io::Error::new(
            e.kind(),
            format!("the car's new history could not be written to the disk, so the car keeps the one it has: {e}"),
        )),
        e => e,
    }
}

/// The copy of a car's folder (or of some of it) into a shadow, made in two passes so the car's lock is held only
/// for the second: the first copies every file while the car is in use and notes what each was when copied (its
/// inode, size and modification time: a journal grows in place, every other file is replaced whole by a rename);
/// the second, under the lock, copies again only the files that are new or changed since and removes the copies of
/// files that are gone ([`Mirror::prune`]).
#[derive(Default)]
struct Mirror {
    /// A source file, its copy and its stamp when copied (`None`: it changed while it was copied, or was written
    /// just before, so the next pass copies it again).
    files: HashMap<PathBuf, (PathBuf, Option<Stamp>)>,
    /// A source folder and its copy.
    dirs: HashMap<PathBuf, PathBuf>,
    /// The sources found by the last pass.
    seen: HashSet<PathBuf>,
    bytes: u64,
    /// The files copied in all.
    copies: usize,
}

impl Mirror {
    /// Copies `from` into `to` (not following links, leaving out the folders `skip` names and what a crash left of a
    /// write, `*.tmp`): a file not copied before, or changed since. `settled`: the car's lock is held, so nothing
    /// writes the folder; otherwise a file or folder that goes while it is read is passed over.
    #[allow(clippy::too_many_arguments)]
    fn pass(
        &mut self,
        ctx: &Ctx,
        from: &Path,
        to: &Path,
        skip: &dyn Fn(&Path) -> bool,
        settled: bool,
        copied: &dyn Fn(u64),
    ) -> Result<()> {
        let entries = match std::fs::read_dir(from) {
            Ok(r) => r,
            Err(e) if !settled && not_found(&e) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        disk::make_dirs(to)?;
        self.dirs.insert(from.to_path_buf(), to.to_path_buf());
        self.seen.insert(from.to_path_buf());
        let mut wrote = false;
        for e in entries {
            let e = match e {
                Ok(e) => e,
                Err(e) if !settled && not_found(&e) => continue,
                Err(e) => return Err(e.into()),
            };
            let ty = match e.file_type() {
                Err(e) if !settled && not_found(&e) => continue,
                r => r?,
            };
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if ty.is_dir() {
                if !skip(&src) {
                    self.pass(ctx, &src, &dst, skip, settled, copied)?;
                }
                continue;
            }
            if !ty.is_file() || e.file_name().to_string_lossy().ends_with(".tmp") {
                continue;
            }
            let Some(before) = crate::plain::stamp(&src)? else { continue };
            self.seen.insert(src.clone());
            if self.files.get(&src).is_some_and(|(_, s)| *s == Some(before)) {
                continue;
            }
            ctx.copy_pause();
            let n = match disk::copy(&src, &dst) {
                Ok(n) => n,
                Err(e) if !settled && not_found(&e) => {
                    self.seen.remove(&src);
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            self.bytes += n;
            self.copies += 1;
            copied(self.bytes);
            wrote = true;
            let kept =
                settled || (crate::plain::stamp(&src)? == Some(before) && now_ns() - before.mtime_ns() > SETTLED_NS);
            self.files.insert(src, (dst, kept.then_some(before)));
        }
        if wrote {
            disk::sync_dir(to)?;
        }
        Ok(())
    }

    /// Whether what was copied since `before` (the bytes and the files copied then) is little enough for the next
    /// pass to be the one under the car's lock.
    fn settled_since(&self, before: (u64, usize)) -> bool {
        self.bytes - before.0 <= SETTLED_COPY_BYTES && self.copies - before.1 <= SETTLED_COPY_FILES
    }

    fn so_far(&self) -> (u64, usize) {
        (self.bytes, self.copies)
    }

    /// Whether more than a little of `from` (a folder of the car's) is new or changed since the last pass, from its
    /// files' stamps alone: `left` is what may still be found (bytes, files), taken from as it is.
    fn more_than(&self, from: &Path, left: &mut (u64, usize)) -> Result<bool> {
        let entries = match std::fs::read_dir(from) {
            Ok(r) => r,
            Err(e) if not_found(&e) => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        for e in entries {
            let e = e?;
            let (ty, src) = (e.file_type()?, e.path());
            if ty.is_dir() {
                if self.more_than(&src, left)? {
                    return Ok(true);
                }
                continue;
            }
            if !ty.is_file() || e.file_name().to_string_lossy().ends_with(".tmp") {
                continue;
            }
            let Some(now) = crate::plain::stamp(&src)? else { continue };
            if self.files.get(&src).is_some_and(|(_, s)| *s == Some(now)) {
                continue;
            }
            let len = e.metadata()?.len();
            if left.1 == 0 || left.0 < len {
                return Ok(true);
            }
            *left = (left.0 - len, left.1 - 1);
        }
        Ok(false)
    }

    /// Starts a pass: what it finds is all there is.
    fn begin(&mut self) {
        self.seen.clear();
    }

    /// Removes the copies of the files and folders the last pass did not find (the car's lock held).
    fn prune(&mut self) -> Result<()> {
        let mut touched = HashSet::new();
        let gone: Vec<PathBuf> = self.files.keys().filter(|f| !self.seen.contains(*f)).cloned().collect();
        for src in gone {
            if let Some((dst, _)) = self.files.remove(&src) {
                remove_if_exists(&dst)?;
                touched.extend(dst.parent().map(Path::to_path_buf));
            }
        }
        let gone: Vec<PathBuf> = self.dirs.keys().filter(|d| !self.seen.contains(*d)).cloned().collect();
        for src in gone {
            if let Some(dst) = self.dirs.remove(&src) {
                match std::fs::remove_dir_all(&dst) {
                    Err(e) if !not_found(&e) => return Err(e.into()),
                    _ => {}
                }
                touched.extend(dst.parent().map(Path::to_path_buf));
            }
        }
        for d in touched.iter().filter(|d| d.exists()) {
            disk::sync_dir(d)?;
        }
        Ok(())
    }

    /// The series the shadow does not make (`seg/*` but SMO's) and the files put aside, from the car's folder
    /// `real` into the shadow's `new`, then (`settled`) what is no longer there removed.
    fn streams(&mut self, ctx: &Ctx, real: &Path, new: &Path, settled: bool, copied: &dyn Fn(u64)) -> Result<()> {
        self.begin();
        for (part, p) in stream_folders(real)? {
            let to = new.join(part).join(p.file_name().unwrap_or_default());
            self.pass(ctx, &p, &to, &|_| false, settled, copied)?;
        }
        if settled { self.prune() } else { Ok(()) }
    }
}

/// The folders of a car's folder `real` a switch takes along (each with the part it is in): the series the shadow does
/// not make and the files put aside.
fn stream_folders(real: &Path) -> Result<Vec<(&'static str, PathBuf)>> {
    let mut out = Vec::new();
    for part in ["seg", "aside"] {
        let entries = match std::fs::read_dir(real.join(part)) {
            Ok(r) => r,
            Err(e) if not_found(&e) => continue,
            Err(e) => return Err(e.into()),
        };
        for e in entries {
            let p = e?.path();
            if p.is_dir() && !(part == "seg" && smo_series(&p)) {
                out.push((part, p));
            }
        }
    }
    Ok(out)
}

/// Whether there is a shadow at `dir` to open: one whose fleet's files are gone is being removed
/// ([`Db::remove_shadow`]: they go first, on a disk too full for a rename).
fn shadow_there(dir: &Path) -> bool {
    ["fleet.snap", "fleet.log"].iter().any(|f| dir.join("db").join(f).exists())
}

/// Whether a series folder (`seg/<series>.<stream>`) holds SMO's points.
fn smo_series(dir: &Path) -> bool {
    dir.parent().and_then(Path::file_name).is_some_and(|p| p == "seg")
        && dir.extension().is_some_and(|x| x == Stream::Smo.dir_name())
}

fn note_file(db_dir: &Path) -> PathBuf {
    db_dir.join(NOTE)
}

fn read_note(ctx: &Ctx, db_dir: &Path) -> Result<Option<Note>> {
    let file = note_file(db_dir);
    let label = ctx.label(&file);
    let Some(b) = ctx.read(&file)? else { return Ok(None) };
    let body = check_header(&b, Kind::Meta, &label)?;
    serde_json::from_slice(body).map(Some).map_err(|e| Error::Damaged { file: label, why: e.to_string() })
}

/// Finishes or undoes a switch a crash cut off (from [`Db::open`], before anything reads a car): the car's folder is
/// put in its place ([`settle`]), then the note goes. The inner error: not all of that is on the disk, so what waits
/// in the trash must stay there, and the note too, for the next open (or [`Db::finish_pending_adopt`]): never an error
/// of the open itself, whatever the disk refuses (a full one the renames). A car whose folder could not be put in its
/// place is neither read nor written until it is ([`Ctx::check_there`]).
pub(crate) fn finish_adopt(ctx: &Ctx, db_dir: &Path) -> Result<std::io::Result<()>> {
    let Some(n) = read_note(ctx, db_dir)? else {
        ctx.set_away(None);
        return Ok(Ok(()));
    };
    let settled = settle(ctx, db_dir, &n);
    ctx.set_away(settled.is_err().then_some(n.car));
    if let Err(e) = &settled {
        tracing::warn!("car {}'s folder could not be put back in its place after a switch was cut off: {e}", n.car);
    }
    // (the caller empties the trash after this: the folder is in its place on the disk first, also when the rename was
    // done before, its sync maybe not)
    let done = settled.and_then(|()| keep_late(ctx, db_dir, n.car)).and_then(|()| disk::sync_dir(&db_dir.join("cars")));
    Ok(done.and_then(|()| drop_note(db_dir)))
}

/// Puts the one right folder of the car of the note `n` in its place. An error: which one is there is not settled.
///
/// - With the folder in use still in its place, the switch did nothing yet: it stays, whatever the shadow has. (The
///   note may have outlived its switch, when it could not be removed, and the car been written since: the shadow may
///   be older, or a later one, half made.)
/// - With it moved out, the new one is put in, or, that failing, the old one back.
/// - A note with no [`Note::synced`] says nothing of the new folder: its server never synced the copies, so a power cut
///   may have emptied any file of it. The old folder is the one known to be good: it is kept, or put back, also over
///   the new one (moved back to the shadow, so the run reads as one that never touched the car).
/// - A folder with no file from before the note was made after the old one was moved out (the second rename failed and
///   the server wrote on). An older server's next try deleted the old folder and put that one in the trash instead:
///   then the new folder has the car's only whole history, and is kept, or put in place.
///
/// What was stored after the note in a folder that does not stay waits at [`late`], to be kept with the car.
fn settle(ctx: &Ctx, db_dir: &Path, n: &Note) -> std::io::Result<()> {
    let shadow_cars = ctx.data.join(&n.from).join("db").join("cars");
    let (new, real) = (shadow_cars.join(n.car.to_string()), db_dir.join("cars").join(n.car.to_string()));
    let old = replaced(db_dir, n.car);
    let noted = std::fs::metadata(note_file(db_dir))?.modified()?;
    let from_before = |dir: &Path| any_file(dir, &|m| Ok(m.modified()? < noted));
    let old_whole = old.exists() && from_before(&old)?;
    let new_in = || {
        disk::rename(&new, &real)?;
        if old.exists() && !old_whole { to_late(db_dir, n.car, &old) } else { Ok(()) }
    };
    if !real.exists() {
        if !new.exists() {
            return if old.exists() { disk::rename(&old, &real) } else { Ok(()) };
        }
        if !old_whole {
            return new_in();
        }
        // (the old one written since the note: the switch was undone, and that did not get to the disk)
        if !n.synced || any_file(&old, &|m| Ok(m.modified()? > noted))? {
            return disk::rename(&old, &real);
        }
        return new_in().or_else(|_| disk::rename(&old, &real));
    }
    if n.synced || !shadow_cars.is_dir() {
        // (the shadow gone with the note there: the note came back, of a switch done long before)
        return Ok(());
    }
    if !new.exists() {
        if !old_whole {
            return if old.exists() { to_late(db_dir, n.car, &old) } else { Ok(()) };
        }
        newer_to_late(&real, &late(db_dir, n.car), noted)?;
        disk::rename(&real, &new)?;
        return disk::rename(&old, &real);
    }
    // (the one in the trash, if any, is of a switch before, its removal undone by the power cut)
    if from_before(&real)? {
        return Ok(());
    }
    to_late(db_dir, n.car, &real)?;
    if old_whole { disk::rename(&old, &real) } else { new_in() }
}

/// Where what a car stored after its switch was cut off waits for the car's folder to be back in its place.
fn late(db_dir: &Path, car: CarId) -> PathBuf {
    db_dir.join("trash").join(format!("{car}-late"))
}

/// Puts `from` at [`late`], in a folder of its own there when something waits there already.
fn to_late(db_dir: &Path, car: CarId, from: &Path) -> std::io::Result<()> {
    let late = late(db_dir, car);
    let to = if late.exists() {
        (1..).map(|i| late.join(format!("more-{i}"))).find(|p| !p.exists()).unwrap_or_default()
    } else {
        late
    };
    disk::make_dirs(&db_dir.join("trash"))?;
    disk::rename(from, &to)
}

/// Moves the files under `dir` written after `noted` to the same places under `to` (not SMO's series: those are made
/// again from the logs). Cut off, the rest is moved the next time.
fn newer_to_late(dir: &Path, to: &Path, noted: std::time::SystemTime) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let (m, from, to) = (e.metadata()?, e.path(), to.join(e.file_name()));
        if m.is_dir() && !smo_series(&from) {
            newer_to_late(&from, &to, noted)?;
        } else if m.is_file() && m.modified()? > noted {
            to.parent().map_or(Ok(()), disk::make_dirs)?;
            disk::rename(&from, &to)?;
        }
    }
    Ok(())
}

/// What waits at [`late`] kept with the car's files put aside, not merged: its files open only under their own names.
fn keep_late(ctx: &Ctx, db_dir: &Path, car: CarId) -> std::io::Result<()> {
    let late = late(db_dir, car);
    if !late.exists() {
        return Ok(());
    }
    let noted = std::fs::metadata(note_file(db_dir))?.modified()?;
    let ms = noted.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let aside = db_dir.join("cars").join(car.to_string()).join("aside");
    let to = aside.join(format!("{ms}-after-a-switch"));
    disk::make_dirs(&aside)?;
    disk::sync_dirs(&late)?;
    disk::rename(&late, &to)?;
    tracing::warn!("what car {car} stored after its switch was cut off is kept in {}", ctx.label(&to));
    disk::sync_dir(&aside)
}

/// Whether `is` any file under `dir`.
fn any_file(dir: &Path, is: &dyn Fn(&std::fs::Metadata) -> std::io::Result<bool>) -> std::io::Result<bool> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let m = e.metadata()?;
        if (m.is_dir() && any_file(&e.path(), is)?) || (m.is_file() && is(&m)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The note removed, and that on the disk.
fn drop_note(db_dir: &Path) -> std::io::Result<()> {
    disk::remove_file(&note_file(db_dir))?;
    disk::sync_dir(db_dir)
}

/// The car is being removed: no switch of it is owed any more. An error: the note may still be there, and the next open
/// would put a folder of the car back.
pub(crate) fn forget_switch(ctx: &Ctx, db_dir: &Path, car: CarId) -> Result<()> {
    if read_note(ctx, db_dir)?.is_some_and(|n| n.car == car) {
        drop_note(db_dir)?;
        ctx.set_away(None);
    }
    Ok(())
}

/// A switch from before its note until its new folder is in place, the car's lock held: dropped before that (an error,
/// or a panic), it puts back what was moved and takes the note away, so the car goes on with the history it has and
/// nothing is left that would swap it later. Where the disk refuses that too, the note stays with the folder in use in
/// its place ([`settle`] keeps it), or with neither there, and then the car waits ([`Ctx::check_there`]).
struct Swap<'a> {
    ctx: &'a Ctx,
    db_dir: &'a Path,
    car: CarId,
    real: &'a Path,
    new: &'a Path,
    old: &'a Path,
    /// Nothing to put back: the new folder is in place, or a test's crash leaves all as it is.
    left: bool,
}

impl Drop for Swap<'_> {
    fn drop(&mut self) {
        if self.left {
            return;
        }
        if !self.real.exists()
            && self.old.exists()
            && let Err(e) = disk::rename(self.old, self.real)
        {
            tracing::error!("car {}'s folder could not be put back after its switch failed: {e}", self.car);
            self.ctx.set_away(Some(self.car));
            return;
        }
        let undone = || {
            disk::sync_dir(&self.db_dir.join("cars"))?;
            drop_note(self.db_dir)
        };
        if let Err(e) = undone() {
            tracing::warn!("car {}'s switch failed and its note could not be taken away: {e}", self.car);
        }
    }
}

/// Where a switch puts the car's old folder until the new one is in place.
fn replaced(db_dir: &Path, car: CarId) -> PathBuf {
    db_dir.join("trash").join(format!("{car}-replaced"))
}

impl Db {
    /// The data folder this db is in.
    pub fn data_dir(&self) -> &Path {
        &self.inner.ctx.data
    }

    fn shadow_dir(&self, name: &str) -> Result<PathBuf> {
        if !shadow_name_ok(name) {
            return Err(Error::invalid("a shadow's folder is named with a dot first, then letters, digits, - or _"));
        }
        Ok(self.data_dir().join(name))
    }

    /// Options for a shadow: this db's, with smaller caches (it is one car's, for a while).
    fn shadow_options(&self) -> Options {
        let o = &self.inner.ctx.opts;
        Options {
            max_open_cars: 2,
            max_open_bytes: o.max_open_bytes.min(64 << 20),
            max_cached_bytes: o.max_cached_bytes.min(64 << 20),
            ..o.clone()
        }
    }

    /// Starts a shadow of `car` in `<data>/<name>` (anything there before is removed): the fleet, the places, the
    /// settings and the car's folder without its SMO series, copied as they are now. Returns it and the bytes copied.
    pub fn shadow(&self, name: &str, car: CarId) -> Result<(Db, u64)> {
        self.shadow_report(name, car).map(|(db, r)| (db, r.bytes))
    }

    /// [`Db::shadow`], with how the copy went ([`ShadowReport`]). The car's folder is copied while it is in use, again
    /// while what changed meanwhile is more than a little (a few passes at most), and only then, under the car's
    /// lock, what changed since the last pass: the car's data waits for the copy only that long.
    pub fn shadow_report(&self, name: &str, car: CarId) -> Result<(Db, ShadowReport)> {
        let dir = self.shadow_dir(name)?;
        if read_note(&self.inner.ctx, &self.inner.dir)?.is_some() {
            return Err(Error::invalid("a switch is under way"));
        }
        self.discard_shadow(name, &dir)?;
        if self.car(car)?.is_none() {
            return Err(Error::NoSuchCar(car));
        }
        // (the note of a switch before is gone on the disk too before there is a copy, half made, that it would put
        // in the car's place if it came back: an older server does that whatever is there)
        disk::sync_dir(&self.inner.dir).map_err(|e| not_on_disk(e.into()))?;
        let report = self.copy_to_shadow(&dir, car).map_err(not_on_disk)?;
        let db = Db::open(&dir, self.inner.ctx.vault.clone(), self.shadow_options())?;
        Ok((db, report))
    }

    /// The copy of [`Db::shadow_report`], all of it on the disk as this returns.
    fn copy_to_shadow(&self, dir: &Path, car: CarId) -> Result<ShadowReport> {
        let to = dir.join("db");
        disk::make_dirs(&to.join("cars"))?;
        let mut bytes = 0;
        // each shared table under its own lock, so no journal is copied half-written
        let copy = |part: &str| -> Result<u64> {
            let mut n = 0;
            for suffix in ["snap", "log"] {
                let f = self.inner.dir.join(format!("{part}.{suffix}"));
                if f.exists() {
                    n += disk::copy(&f, &to.join(format!("{part}.{suffix}")))?;
                }
            }
            Ok(n)
        };
        // (the fleet with nothing being written or waiting to be)
        bytes += self.inner.fleet.quiet(&self.inner.ctx, |_| copy(SHARED[0]))?;
        {
            let _p = lock(&self.inner.places)?;
            bytes += copy(SHARED[1])?;
        }
        {
            let _s = lock(&self.inner.settings)?;
            bytes += copy(SHARED[2])?;
        }
        // the car's folder copied while it is in use, then what changed meanwhile under its lock
        let (src, dst) = (self.car_dir(car), to.join("cars").join(car.to_string()));
        let mut m = Mirror::default();
        let mut passes = 1;
        m.pass(&self.inner.ctx, &src, &dst, &smo_series, false, &|_| {})?;
        // (again while what changed meanwhile is more than a little: the pass under the lock takes only the rest)
        for _ in 0..MORE_PASSES {
            let before = m.so_far();
            m.begin();
            m.pass(&self.inner.ctx, &src, &dst, &smo_series, false, &|_| {})?;
            passes += 1;
            if m.settled_since(before) {
                break;
            }
        }
        let before = m.bytes;
        let locked = std::time::Instant::now();
        {
            let slot = self.inner.cars.get(car);
            let _data = slot.lock();
            m.begin();
            if src.exists() {
                m.pass(&self.inner.ctx, &src, &dst, &smo_series, true, &|_| {})?;
            }
            m.prune()?;
        }
        let locked_ms = u64::try_from(locked.elapsed().as_millis()).unwrap_or(u64::MAX);
        bytes += m.bytes;
        disk::sync_dir(&to)?;
        Ok(ShadowReport { bytes, passes, locked_ms, locked_bytes: m.bytes - before })
    }

    /// This db's folders on the disk (its files are as they are written, but an error of a folder's sync is not told
    /// then): for a shadow, before anything stands on what it holds.
    pub fn sync_folders(&self) -> Result<()> {
        disk::sync_dirs(&self.inner.dir).map_err(|e| not_on_disk(e.into()))
    }

    /// The shadow in `<data>/<name>`, when there is one (a full rebuild carried on after a restart).
    pub fn open_shadow(&self, name: &str) -> Result<Option<Db>> {
        let dir = self.shadow_dir(name)?;
        if !shadow_there(&dir) {
            return Ok(None);
        }
        Db::open(&dir, self.inner.ctx.vault.clone(), self.shadow_options()).map(Some)
    }

    /// Whether the shadow in `<data>/<name>` still has `car`'s folder (`None`: no shadow there), from the folders
    /// alone, without opening it.
    pub fn shadow_car_folder(&self, name: &str, car: CarId) -> Result<Option<bool>> {
        let dir = self.shadow_dir(name)?;
        if !shadow_there(&dir) {
            return Ok(None);
        }
        Ok(Some(dir.join("db").join("cars").join(car.to_string()).exists()))
    }

    /// Takes whatever is at a shadow's place away: renamed into the trash, that on the disk, then deleted. Cut off
    /// anywhere, it is there whole or not at all (what is left in the trash goes here the next time, or at the next
    /// open, an older server's too). On a disk with no room for the trash's folder or the rename it is deleted in
    /// place, its fleet's files first: without them it is none, so cut off there it is not there either.
    fn discard_shadow(&self, name: &str, dir: &Path) -> Result<()> {
        let trash = self.inner.dir.join("trash");
        let gone = trash.join(format!("shadow{name}"));
        if gone.exists() {
            // (its rename may not be on the disk yet)
            disk::sync_dir(self.data_dir())?;
            disk::remove_tree(&gone)?;
        }
        if dir.exists() {
            let moved = disk::make_dirs(&trash).and_then(|()| disk::rename(dir, &gone));
            match moved {
                Ok(()) => {
                    disk::sync_dir(&trash)?;
                    disk::sync_dir(self.data_dir())?;
                }
                Err(e) if disk::is_full(&e) => {
                    tracing::warn!("the disk is full: the copy {name} is deleted in place ({e})");
                    let db = dir.join("db");
                    for f in ["fleet.snap", "fleet.log"] {
                        disk::remove_file(&db.join(f))?;
                    }
                    if let Err(e) = disk::sync_dir(&db) {
                        // (room has to be made first: without it nothing can be written any more)
                        tracing::warn!("the copy {name}'s folder could not be synced as it goes: {e}");
                    }
                    disk::remove_tree(dir)?;
                }
                Err(e) => return Err(e.into()),
            }
            disk::remove_tree(&gone)?;
        }
        Ok(())
    }

    /// Removes the shadow in `<data>/<name>` (none there is fine), never leaving a part of it there
    /// ([`Db::discard_shadow`]). A switch under way keeps it until it is done.
    pub fn remove_shadow(&self, name: &str) -> Result<()> {
        let dir = self.shadow_dir(name)?;
        if read_note(&self.inner.ctx, &self.inner.dir)?.is_some_and(|n| n.from == name) {
            return Err(Error::invalid("a switch from this shadow is under way"));
        }
        self.discard_shadow(name, &dir)
    }

    /// Bytes a shadow's folder takes on disk (0 when there is none).
    pub fn shadow_bytes(&self, name: &str) -> u64 {
        fn walk(p: &Path) -> u64 {
            std::fs::read_dir(p).into_iter().flatten().flatten().fold(0, |n, e| match e.file_type() {
                Ok(t) if t.is_dir() => n + walk(&e.path()),
                Ok(t) if t.is_file() => n + e.metadata().map_or(0, |m| m.len()),
                _ => n,
            })
        }
        self.shadow_dir(name).map_or(0, |d| walk(&d))
    }

    /// Switches `car` to the history built in `shadow` (a [`Db::shadow`] of it): the newest copy of the series the
    /// shadow does not make (every stream but SMO's) is put in the shadow, the car's folder is swapped for the
    /// shadow's (crash-safe: see the module docs), and the car's summary takes the shadow's counts (its record, its
    /// Now and its last activity stay this db's). The shadow no longer has the car after.
    pub fn adopt_car(&self, car: CarId, shadow: &Db) -> Result<()> {
        self.adopt_car_with(car, shadow, &|_| {})
    }

    /// [`Db::adopt_car`], telling `progress` the bytes copied as they go and when the swap starts (the copy's last
    /// pass done, the car's lock held: `progress` must not wait for the car).
    pub fn adopt_car_with(&self, car: CarId, shadow: &Db, progress: &dyn Fn(AdoptProgress)) -> Result<()> {
        let prep = self.adopt_prepare(car, shadow, progress)?;
        self.adopt_finish(car, shadow, prep, progress)
    }

    /// The first part of [`Db::adopt_car_with`], made while the car is in use (no lock of the car's held by the
    /// caller, nor taken here but the shadow's own): the newest copy of the series the shadow does not make (every
    /// stream but SMO's) and the files put aside, put in the shadow. The shadow may be written meanwhile and after
    /// (its own SMO series, its tables): [`Db::adopt_finish`] copies again only what changed in the car's folder
    /// since, under the car's lock, then swaps the folders.
    pub fn adopt_prepare(&self, car: CarId, shadow: &Db, progress: &dyn Fn(AdoptProgress)) -> Result<AdoptPrep> {
        let from_rel = shadow
            .data_dir()
            .strip_prefix(self.data_dir())
            .map_err(|_| Error::invalid("a shadow is a folder of the data folder"))?
            .to_string_lossy()
            .into_owned();
        if !shadow_name_ok(&from_rel) {
            return Err(Error::invalid("a shadow is a folder of the data folder named with a dot first"));
        }
        let ctx = &self.inner.ctx;
        let (real, new) = (self.car_dir(car), shadow.car_dir(car));
        // the streams the shadow keeps as copied: their newest files (written while it was built), copied while the
        // car is in use, then, under its lock, only what changed since (a car's pages keep answering meanwhile)
        {
            // (the shadow's cached data of the car dropped first: its copies of those streams go)
            let shadow_slot = shadow.inner.cars.get(car);
            let mut sdata = shadow_slot.lock();
            sdata.unload();
            let new_seg = new.join("seg");
            disk::make_dirs(&new_seg)?;
            for e in std::fs::read_dir(&new_seg)? {
                let p = e?.path();
                if p.is_dir() && !smo_series(&p) {
                    disk::remove_tree(&p)?;
                }
            }
        }
        // (the files put aside, a repair after the shadow was copied: never lost with the folder that is swapped out)
        let mut m = Mirror::default();
        let copied = |b: u64| progress(AdoptProgress::Copied(b));
        m.streams(ctx, &real, &new, false, &copied).map_err(not_on_disk)?;
        Ok(AdoptPrep { mirror: m, from_rel })
    }

    /// The copy of [`Db::adopt_prepare`] brought up to date, the car still in use: what changed in its folder since,
    /// copied again until a pass finds no more than a little (a few passes at most). Asked as late as can be before
    /// the car's lock is taken for [`Db::adopt_finish`], which then has little to copy under it.
    pub fn adopt_again(
        &self,
        car: CarId,
        shadow: &Db,
        prep: &mut AdoptPrep,
        progress: &dyn Fn(AdoptProgress),
    ) -> Result<()> {
        let (real, new) = (self.car_dir(car), shadow.car_dir(car));
        let copied = |b: u64| progress(AdoptProgress::Copied(b));
        for _ in 0..=MORE_PASSES {
            let before = prep.mirror.so_far();
            prep.mirror.streams(&self.inner.ctx, &real, &new, false, &copied).map_err(not_on_disk)?;
            if prep.mirror.settled_since(before) {
                break;
            }
            // (files written a moment ago are copied, but not yet known to stay as they are ([`SETTLED_NS`]): with no
            // wait here a fast disk gets through every pass within that moment, and copies them all under the lock)
            std::thread::sleep(std::time::Duration::from_nanos(u64::try_from(SETTLED_NS).unwrap_or(0)));
        }
        Ok(())
    }

    /// Whether [`Db::adopt_finish`] would have more than a little to copy now (more than [`SETTLED_COPY_FILES`]
    /// files, or 8 MB), from the files' stamps alone: the car's lock is better let go and [`Db::adopt_again`] asked.
    pub fn adopt_much_left(&self, car: CarId, prep: &AdoptPrep) -> Result<bool> {
        let mut left = (SETTLED_COPY_BYTES, SETTLED_COPY_FILES);
        for (_, p) in stream_folders(&self.car_dir(car))? {
            if prep.mirror.more_than(&p, &mut left)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The rest of [`Db::adopt_car_with`] after [`Db::adopt_prepare`] (the caller holds the car's lock, so nothing
    /// writes its folder or the shadow meanwhile): what changed in the car's streams since the copy, copied again,
    /// then the folders swapped (crash-safe), and the car's summary takes the shadow's counts.
    pub fn adopt_finish(
        &self,
        car: CarId,
        shadow: &Db,
        prep: AdoptPrep,
        progress: &dyn Fn(AdoptProgress),
    ) -> Result<()> {
        let AdoptPrep { mirror: mut m, from_rel } = prep;
        // every table read in the shadow, so its summary counts what is there
        for t in [crate::Table::Drives, crate::Table::Charges, crate::Table::States, crate::Table::Updates] {
            shadow.count_table(car, t)?;
        }
        let tally: Tally = shadow.entry(car)?.ok_or(Error::NoSuchCar(car))?.summary.tally;
        let shadow_slot = shadow.inner.cars.get(car);
        let mut sdata = shadow_slot.lock();
        sdata.unload();
        let ctx = &self.inner.ctx;
        let (real, new) = (self.car_dir(car), shadow.car_dir(car));
        let copied = |b: u64| progress(AdoptProgress::Copied(b));
        let old = replaced(&self.inner.dir, car);
        if read_note(ctx, &self.inner.dir)?.is_some() {
            return Err(Error::invalid("a switch before this one is not finished"));
        }
        // (all the renames need is there before the note, the one out of the car's place too: an old folder a switch
        // before this one left there is gone for good)
        let trash = self.inner.dir.join("trash");
        disk::make_dirs(&trash)
            .and_then(|()| disk::remove_tree(&old))
            .and_then(|()| disk::sync_dir(&trash))
            .map_err(|e| not_on_disk(e.into()))?;
        let slot = self.inner.cars.get(car);
        let mut data = slot.lock();
        if data.removed || !self.inner.fleet.read()?.contains(car) {
            return Err(Error::NoSuchCar(car));
        }
        // (nothing reads a table of the car until its lock is let go: the uses waiting for it read the new folder)
        data.unload();
        slot.set_weight(0);
        m.streams(ctx, &real, &new, true, &copied).map_err(not_on_disk)?;
        // (every file is synced already, the folders too but for an error nobody was told: told here)
        shadow.sync_folders()?;
        progress(AdoptProgress::Swapping(m.bytes));
        let mut b = header(Kind::Meta);
        b.extend_from_slice(
            &serde_json::to_vec(&Note { car, from: from_rel, synced: true })
                .map_err(|e| Error::Corrupt(e.to_string()))?,
        );
        // (the note only now, the shadow complete and on the disk: a crash before it leaves the car's folder as it
        // was; and the renames only once the note is on the disk for sure. An error from here on is undone as it is
        // returned: [`Swap`])
        let note = note_file(&self.inner.dir);
        let mut swap = Swap { ctx, db_dir: &self.inner.dir, car, real: &real, new: &new, old: &old, left: false };
        ctx.write_atomic(&note, &b).and_then(|()| Ok(disk::sync_dir(&self.inner.dir)?)).map_err(not_on_disk)?;
        if swap.real.exists() {
            disk::rename(swap.real, swap.old).map_err(|e| not_on_disk(e.into()))?;
        }
        if let Err(e) = ctx.crash_point(Crash::BetweenSwapRenames) {
            swap.left = true;
            ctx.set_away(Some(car));
            return Err(e);
        }
        disk::rename(swap.new, swap.real).map_err(|e| not_on_disk(e.into()))?;
        swap.left = true;
        drop(swap);
        // (what was found damaged was the folder before: a file of the new one is listed again once it is read)
        self.forget_car_damage(car);
        ctx.plain.forget_under(&real);
        disk::sync_dir(&self.inner.dir.join("cars"))?;
        drop_note(&self.inner.dir)?;
        self.inner.fleet.write(ctx, u64::from(car), |f| {
            let Some(e) = f.get(car) else { return Ok((None, ())) };
            let mut e = e.clone();
            e.summary.tally = tally;
            Ok((Some(FleetOp::Put(Box::new(e))), ()))
        })?;
        sdata.removed = true;
        drop(sdata);
        // (the car keeps its slot, and so its one lock: the uses waiting for it and those to come take the same)
        drop(data);
        shadow.inner.cars.forget(car);
        self.inner.versions.bump(car, true, true);
        disk::remove_tree(&old)?;
        Ok(())
    }

    /// Whether a switch's note is there (its renames cut off: [`Db::finish_pending_adopt`] finishes it).
    pub fn adopt_pending(&self) -> Result<bool> {
        Ok(read_note(&self.inner.ctx, &self.inner.dir)?.is_some())
    }

    /// Finishes or undoes a switch whose renames were cut off while this db stayed open (an open does it otherwise,
    /// [`finish_adopt`]): the car's folder in its place, its cached data dropped and its counts read again. Whether
    /// there was one: [`Db::shadow_car_folder`] then tells which of the two it was.
    pub fn finish_pending_adopt(&self) -> Result<bool> {
        let Some(n) = read_note(&self.inner.ctx, &self.inner.dir)? else { return Ok(false) };
        let done = {
            let slot = self.inner.cars.get(n.car);
            let mut data = slot.lock();
            data.unload();
            slot.set_weight(0);
            finish_adopt(&self.inner.ctx, &self.inner.dir)?
        };
        // (also when the note stays: the folder may be another)
        if self.inner.ctx.check_there(n.car).is_ok() {
            self.reload_car(n.car)?;
        }
        done?;
        Ok(true)
    }

    /// Reads a car's folder again as it is on disk (a switch moved it in place, and what was done after the renames
    /// may not have been): its cached data dropped, its version moved on and its summary's counts read again.
    pub fn reload_car(&self, car: CarId) -> Result<()> {
        {
            let slot = self.inner.cars.get(car);
            let mut data = slot.lock();
            data.unload();
            // (the car keeps its slot: a use waiting for it goes on under the same lock as those after it)
            slot.set_weight(0);
            self.inner.ctx.plain.forget_under(&self.car_dir(car));
            self.forget_car_damage(car);
        }
        self.inner.versions.bump(car, true, true);
        if self.car(car)?.is_some() && self.car_folder_exists(car) {
            for t in [crate::Table::Drives, crate::Table::Charges, crate::Table::States, crate::Table::Updates] {
                self.count_table(car, t)?;
            }
        }
        Ok(())
    }

    /// Whether the car's folder is there (a switch moves a shadow's away).
    pub fn car_folder_exists(&self, car: CarId) -> bool {
        self.car_dir(car).exists()
    }

    /// Reads a table of a car (mending its summary's counts from it), for [`Db::adopt_car`].
    fn count_table(&self, car: CarId, t: crate::Table) -> Result<()> {
        match t {
            crate::Table::Drives => self.count::<model::Drive>(car).map(drop),
            crate::Table::Charges => self.count::<model::Charge>(car).map(drop),
            crate::Table::States => self.count::<crate::StateRow>(car).map(drop),
            crate::Table::Updates => self.count::<crate::UpdateRow>(car).map(drop),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_names_start_with_a_dot() {
        assert!(shadow_name_ok(".full-rebuild"));
        assert!(!shadow_name_ok("full-rebuild"));
        assert!(!shadow_name_ok("."));
        assert!(!shadow_name_ok("./x"));
        assert!(!shadow_name_ok(".a/b"));
    }

    #[test]
    fn only_smo_series_are_left_out() {
        assert!(smo_series(Path::new("/d/db/cars/1/seg/samples.can")));
        assert!(smo_series(Path::new("/d/db/cars/1/seg/charge.can")));
        assert!(!smo_series(Path::new("/d/db/cars/1/seg/samples.tesla-api")));
        assert!(!smo_series(Path::new("/d/db/cars/1/seg/samples.teslamate")));
        assert!(!smo_series(Path::new("/d/db/cars/1/can")));
    }
}
