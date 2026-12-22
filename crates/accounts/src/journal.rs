//! A sealed, append-only journal of small JSON lines, on top of [`vault::Records`].
//!
//! Things that change often (sessions seen, accounts added) are written as one line each at the end of a journal
//! instead of rewriting a whole file every time; the state is the journal replayed. When the journal holds many more
//! lines than the state needs, it is written again from the state (compaction: a new file, synced, renamed into
//! place), so it stays small and each change costs one short append (amortized), whatever the number of accounts or
//! sessions.
//!
//! Lines are separated by `\n` (JSON keeps newlines inside strings escaped). An append bigger than one sealed record
//! (64 KiB) is split over several; if a crash keeps only the first of them, the cut line is skipped when read, and
//! the next append starts on a new line so it can't be glued onto it.

use crate::error::{Result, corrupt};
use std::path::{Path, PathBuf};
use vault::records::Condition;
use vault::{Records, RecordsReader, Vault};

pub(crate) struct Journal {
    records: Records,
    path: PathBuf,
    label: String,
    lines: u64,
    /// The last line wasn't finished (a cut append): start the next append with a newline.
    torn: bool,
    /// An append failed and the file couldn't be read again since: nothing more is added until it can.
    stale: bool,
    /// Tests: make the next append fail the way a full disk does.
    #[cfg(test)]
    pub(crate) fail_next_append: bool,
}

fn sync_dir(path: &Path) {
    if let Some(d) = path.parent()
        && let Ok(d) = std::fs::File::open(d)
    {
        let _ = d.sync_all();
    }
}

/// Puts lines together again from the records they are in.
#[derive(Default)]
struct Lines {
    /// The start of a line whose end has not come yet.
    open: Vec<u8>,
    whole: u64,
}

impl Lines {
    fn push(&mut self, piece: &[u8], line: &mut impl FnMut(&[u8])) {
        self.open.extend_from_slice(piece);
        let mut start = 0;
        while let Some(i) = self.open[start..].iter().position(|&b| b == b'\n') {
            let l = &self.open[start..start + i];
            if !l.is_empty() {
                line(l);
            }
            self.whole += 1;
            start += i + 1;
        }
        self.open.drain(..start);
    }
}

/// Reads every whole line; returns how many there were and whether the last one was cut short.
fn scan(records: &mut RecordsReader, line: &mut impl FnMut(&[u8])) -> Result<(u64, bool)> {
    let mut lines = Lines::default();
    records
        .read_all(|piece| {
            lines.push(piece, line);
            Ok(())
        })
        .map_err(vault::unwrap_io)?;
    Ok((lines.whole, !lines.open.is_empty()))
}

/// Reads the whole lines of the records that open, going on after one that does not. Whether all of them opened.
fn scan_good(records: &mut RecordsReader, line: &mut impl FnMut(&[u8])) -> Result<bool> {
    let (mut lines, mut all) = (Lines::default(), true);
    let read = records.read_lenient(|piece| {
        match piece {
            Some(p) => lines.push(p, line),
            None => {
                // (a line the lost record was part of is lost too)
                lines.open.clear();
                all = false;
            }
        }
        Ok(())
    });
    match read.map_err(vault::unwrap_io) {
        Ok(()) => Ok(all),
        Err(vault::Error::Damaged) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Hands each whole line that reads of the journal at `path` to `line`, oldest first, without opening it to add to it:
/// the file is never made, cut or changed (a missing one has no lines), so this can't harm an append under way. What
/// does not read is passed over: whether everything did.
pub(crate) fn read_lines(vault: &Vault, path: &Path, label: &str, mut line: impl FnMut(&[u8])) -> Result<bool> {
    let mut records = match vault.records_read(path, label) {
        Ok(r) => r,
        Err(e) if e.is_not_found() => return Ok(true),
        Err(vault::Error::NotSealed) => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    scan_good(&mut records, &mut line)
}

/// In what state the journal at `path` is, before [`Journal::open`] opens it to add to it (which cuts off what follows
/// the last record it can reach): its whole lines up to the first damage go to `line`. Nothing is changed. A missing
/// file is [`Condition::Empty`]. Also whether what reads ends in a cut line: what was added after it then starts with a
/// newline, or is the rest of that line.
pub(crate) fn examine(
    vault: &Vault,
    path: &Path,
    label: &str,
    mut line: impl FnMut(&[u8]),
) -> Result<(Condition, bool)> {
    let mut lines = Lines::default();
    let found = match vault.examine_records(path, label, |piece| lines.push(piece, &mut line)) {
        Err(e) if e.is_not_found() => Condition::Empty,
        r => r?,
    };
    Ok((found, !lines.open.is_empty()))
}

/// Between a damaged file's name and when it was kept aside (ms), in the name of what is kept of it.
pub(crate) const DAMAGED: &str = ".damaged-";

/// Where a file is kept aside: `<name><word><ms>` beside it ([`DAMAGED`] for a damaged one), a name nothing has yet
/// (nothing kept is replaced).
fn aside(path: &Path, word: &str, now: u64) -> Result<PathBuf> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    (now..now.saturating_add(1000))
        .map(|ms| path.with_file_name(format!("{name}{word}{ms}")))
        .find(|p| !p.exists())
        .ok_or_else(|| corrupt(format!("{} has no free name to be kept aside under", path.display())))
}

/// Moves a file aside, `word` in its new name. Where it is kept.
pub(crate) fn move_aside(path: &Path, word: &str, now: u64) -> Result<PathBuf> {
    let to = aside(path, word, now)?;
    std::fs::rename(path, &to)?;
    sync_dir(path);
    Ok(to)
}

/// Moves a damaged journal aside. Where it is kept.
pub(crate) fn set_aside(path: &Path, now: u64) -> Result<PathBuf> {
    move_aside(path, DAMAGED, now)
}

/// Keeps a copy of a damaged journal aside, then cuts the journal to its first `end` bytes. Where the copy is kept.
pub(crate) fn cut_tail(path: &Path, end: u64, now: u64) -> Result<PathBuf> {
    let to = aside(path, DAMAGED, now)?;
    let copied = std::fs::copy(path, &to)
        .and_then(|_| std::fs::OpenOptions::new().write(true).open(&to))
        .and_then(|f| f.sync_all());
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&to);
        return Err(e.into());
    }
    sync_dir(path);
    let file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.set_len(end)?;
    file.sync_all()?;
    Ok(to)
}

impl Journal {
    /// Opens (or starts) the journal at `path` and hands each whole line to `line`, oldest first.
    pub(crate) fn open(vault: &Vault, path: &Path, label: &str, mut line: impl FnMut(&[u8])) -> Result<Journal> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        // an interrupted compaction leaves its new file behind; the old journal is still whole
        match std::fs::remove_file(path.with_extension("new")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let mut records = vault.records(path, label)?;
        let (lines, torn) = scan(records.as_reader(), &mut line)?;
        Ok(Journal {
            records,
            path: path.to_path_buf(),
            label: label.to_string(),
            lines,
            torn,
            stale: false,
            #[cfg(test)]
            fail_next_append: false,
        })
    }

    /// Hands each whole line that reads to `line` again, oldest first (through this handle, so it never races its
    /// appends). Whether everything read.
    pub(crate) fn read(&mut self, mut line: impl FnMut(&[u8])) -> Result<bool> {
        scan_good(self.records.as_reader(), &mut line)
    }

    /// Lines written so far (since the last compaction).
    pub(crate) fn lines(&self) -> u64 {
        self.lines
    }

    fn body<T: serde::Serialize>(items: &[T], torn: bool) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(items.len() * 96 + 1);
        if torn {
            out.push(b'\n');
        }
        for it in items {
            serde_json::to_writer(&mut out, it).map_err(corrupt)?;
            out.push(b'\n');
        }
        Ok(out)
    }

    /// Adds lines at the end, synced to disk before it returns.
    ///
    /// When writing fails (a full disk, say), the file is opened again before anything more is added, so the lines
    /// counted are those really on disk (a cut record is dropped) and the next append carries on after them.
    /// (`vault::Records` counts nothing a failed write was given, and cuts off what it left before writing again.)
    pub(crate) fn append<T: serde::Serialize>(&mut self, vault: &Vault, items: &[T]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        if self.stale {
            self.reopen(vault)?;
        }
        let body = Self::body(items, self.torn)?;
        if let Err(e) = self.write(&body) {
            self.stale = true;
            // if this fails too, the next append tries again first
            let _ = self.reopen(vault);
            return Err(e.into());
        }
        self.torn = false;
        self.lines += items.len() as u64;
        Ok(())
    }

    fn write(&mut self, body: &[u8]) -> std::io::Result<()> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_append) {
            // a write the disk lost: the records counted by `vault::Records`, the disk without them
            let len = std::fs::metadata(&self.path)?.len();
            self.records.append(body)?;
            std::fs::OpenOptions::new().write(true).open(&self.path)?.set_len(len)?;
            return Err(std::io::Error::other("no space left on device (test)"));
        }
        self.records.append(body)
    }

    /// Opens the file again and counts what is really in it (after a failed append).
    fn reopen(&mut self, vault: &Vault) -> Result<()> {
        let mut records = vault.records(&self.path, &self.label)?;
        let (lines, torn) = scan(records.as_reader(), &mut |_| {})?;
        (self.records, self.lines, self.torn, self.stale) = (records, lines, torn, false);
        Ok(())
    }

    /// Replaces the whole journal with these lines (the state as it is now): written to a new file, synced, then
    /// renamed over the old one, so a crash leaves one or the other whole.
    pub(crate) fn rewrite<T: serde::Serialize>(&mut self, vault: &Vault, items: &[T]) -> Result<()> {
        let tmp = self.path.with_extension("new");
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let mut records = vault.records(&tmp, &self.label)?;
        records.append(&Self::body(items, false)?)?;
        std::fs::rename(&tmp, &self.path)?;
        sync_dir(&self.path);
        self.records = records;
        self.lines = items.len() as u64;
        self.torn = false;
        self.stale = false;
        Ok(())
    }

    /// Whether the journal is worth compacting: many more lines than the `live` ones the state needs.
    pub(crate) fn wants_compaction(&self, live: usize) -> bool {
        self.lines > 1024 + 4 * live as u64
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;
    use std::io::Write;

    pub(crate) fn vault() -> (tempfile::TempDir, std::path::PathBuf, Vault) {
        let t = tempfile::tempdir().unwrap();
        let (data, keys) = (t.path().join("data"), t.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        (t, data, v)
    }

    fn read(v: &Vault, path: &Path, label: &str) -> (Vec<String>, Journal) {
        let mut lines = Vec::new();
        let j = Journal::open(v, path, label, |l| lines.push(String::from_utf8(l.to_vec()).unwrap())).unwrap();
        (lines, j)
    }

    #[test]
    fn lines_come_back_in_order_across_records_and_reopening() {
        let (_t, data, v) = vault();
        let path = data.join("x.journal");
        let (lines, mut j) = read(&v, &path, "x");
        assert!(lines.is_empty());
        j.append(&v, &[1, 2, 3]).unwrap();
        // one append bigger than a sealed record (64 KiB)
        let big: Vec<String> = (0..2000).map(|i| format!("{i:0>60}")).collect();
        j.append(&v, &big).unwrap();
        j.append(&v, &["last"]).unwrap();
        drop(j);
        let (lines, j) = read(&v, &path, "x");
        assert_eq!(lines.len(), 3 + 2000 + 1);
        assert_eq!(&lines[..3], ["1", "2", "3"]);
        assert_eq!(lines[3 + 1999], format!("\"{:0>60}\"", 1999));
        assert_eq!(lines[2003], "\"last\"");
        assert_eq!(j.lines(), 2004);
        // under another label it doesn't open
        assert!(Journal::open(&v, &path, "y", |_| {}).is_err());
    }

    #[test]
    fn a_line_cut_by_a_crash_is_skipped_and_not_glued_to_the_next() {
        let (_t, data, v) = vault();
        let path = data.join("x.journal");
        let mut j = Journal::open(&v, &path, "x", |_| {}).unwrap();
        j.append(&v, &["a"]).unwrap();
        // what a crash in the middle of a multi-record append leaves: a line with no end
        j.records.append(b"{\"half").unwrap();
        drop(j);
        let (lines, mut j) = read(&v, &path, "x");
        assert_eq!(lines, ["\"a\""]);
        assert!(j.torn);
        j.append(&v, &["b"]).unwrap();
        drop(j);
        let (lines, _) = read(&v, &path, "x");
        assert_eq!(lines, ["\"a\"", "{\"half", "\"b\""], "the cut line stands alone (and won't parse)");
    }

    #[test]
    fn reading_without_opening_to_add_never_makes_cuts_or_changes_the_file() {
        let (_t, data, v) = vault();
        let path = data.join("x.journal");
        let mut lines = Vec::new();
        assert!(read_lines(&v, &path, "x", |l| lines.push(l.to_vec())).unwrap());
        assert!(lines.is_empty() && !path.exists(), "a missing journal has no lines and isn't made");
        let mut j = Journal::open(&v, &path, "x", |_| {}).unwrap();
        j.append(&v, &["a", "b"]).unwrap();
        drop(j);
        // a crash while a record was being written
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&[0, 0, 0, 90, 1, 2, 3]).unwrap();
        drop(f);
        let before = std::fs::read(&path).unwrap();
        assert!(read_lines(&v, &path, "x", |l| lines.push(l.to_vec())).unwrap());
        assert_eq!(lines, [b"\"a\"".to_vec(), b"\"b\"".to_vec()]);
        assert_eq!(std::fs::read(&path).unwrap(), before, "not cut, not changed");
        assert!(!read_lines(&v, &path, "y", |_| {}).unwrap(), "under another label nothing opens");
    }

    #[test]
    fn a_failed_append_does_not_break_the_journal() {
        let (_t, data, v) = vault();
        let path = data.join("x.journal");
        let mut j = Journal::open(&v, &path, "x", |_| {}).unwrap();
        j.append(&v, &["a"]).unwrap();
        // a full disk: the append fails, then space is freed and work carries on
        j.fail_next_append = true;
        assert!(j.append(&v, &["lost"]).is_err());
        j.append(&v, &["b", "c"]).unwrap();
        assert_eq!(j.lines(), 3);
        let mut now = Vec::new();
        assert!(j.read(|l| now.push(String::from_utf8(l.to_vec()).unwrap())).unwrap());
        assert_eq!(now, ["\"a\"", "\"b\"", "\"c\""]);
        drop(j);
        // and after a restart everything written since still opens
        let (lines, _) = read(&v, &path, "x");
        assert_eq!(lines, ["\"a\"", "\"b\"", "\"c\""]);
    }

    #[test]
    fn compaction_replaces_the_journal_whole() {
        let (_t, data, v) = vault();
        let path = data.join("x.journal");
        let mut j = Journal::open(&v, &path, "x", |_| {}).unwrap();
        for i in 0..3000 {
            j.append(&v, &[i]).unwrap();
        }
        assert!(j.wants_compaction(10));
        assert!(!j.wants_compaction(1000));
        j.rewrite(&v, &["state"]).unwrap();
        j.append(&v, &["after"]).unwrap();
        assert_eq!(j.lines(), 2);
        drop(j);
        let (lines, _) = read(&v, &path, "x");
        assert_eq!(lines, ["\"state\"", "\"after\""]);
        // an interrupted compaction's file is dropped, the journal kept
        std::fs::File::create(path.with_extension("new")).unwrap().write_all(b"junk").unwrap();
        let (lines, _) = read(&v, &path, "x");
        assert_eq!(lines.len(), 2);
        assert!(!path.with_extension("new").exists());
    }
}
