//! The files the SMO app's own words are kept in, one folder a car key ([`crate::app_logs`], [`crate::link`]).
//!
//! Parts `<YYYY-MM-DD>.<nnnn>.log` (the day the server received their lines; the number goes on from part to part and
//! gives their order, so a server clock set back or ahead mixes nothing up), sealed ([`vault::Records`]), labelled
//! with their path under the data folder; a record holds whole lines (JSON, one a line). A part grows to about
//! [`Limits::part_bytes`], then the next begins. Nothing is rewritten: the oldest parts are deleted whole, once the car
//! has more than [`Limits::max_bytes`] or a part's day is more than [`Limits::keep_days`] days past.

use crate::app_logs::Limits;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use vault::Vault;

pub(crate) const DAY: u64 = 24 * 60 * 60_000;
/// Lines are packed into records up to this big (a sealed record holds 64 KiB; the longest line is well under it).
pub(crate) const RECORD: usize = 56 * 1024;

/// A part's file.
#[derive(Debug, Clone)]
pub(crate) struct Part {
    day: String,
    pub(crate) n: u32,
    path: PathBuf,
    pub(crate) bytes: u64,
}

/// `<YYYY-MM-DD>.<nnnn>.log`.
fn part_of(name: &str) -> Option<(String, u32)> {
    let (day, n) = name.strip_suffix(".log")?.split_once('.')?;
    let b = day.as_bytes();
    let ok = b.len() == 10
        && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() });
    (ok && n.len() >= 4 && n.bytes().all(|c| c.is_ascii_digit())).then(|| Some((day.to_string(), n.parse().ok()?)))?
}

/// The UTC day of `ms`.
pub(crate) fn day_of(ms: u64) -> String {
    // (civil from days: Howard Hinnant's algorithm, days from 1970 on)
    let z = ms / DAY + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn io_err(e: vault::Error) -> io::Error {
    match e {
        vault::Error::Io(e) => e,
        e => io::Error::other(e),
    }
}

/// Adds a line's JSON to the last of `records`, or a new one when that is full.
pub(crate) fn pack(records: &mut Vec<Vec<u8>>, json: Vec<u8>) {
    match records.last_mut() {
        Some(r) if r.len() + json.len() < RECORD => {
            r.push(b'\n');
            r.extend_from_slice(&json);
        }
        _ => records.push(json),
    }
}

/// The parts of every car key in `<data>/<name>` (made with the first line stored, not before). Whoever changes a
/// key's holds a lock of its own for that key.
pub(crate) struct Parts {
    name: &'static str,
    /// Whose they are, for the server's log: `an SMO app log`.
    what: &'static str,
    dir: PathBuf,
    vault: Arc<Vault>,
    limits: Limits,
}

impl Parts {
    pub(crate) fn new(data: &Path, name: &'static str, what: &'static str, v: Arc<Vault>, limits: Limits) -> Parts {
        Parts { name, what, dir: data.join(name), vault: v, limits }
    }

    pub(crate) fn folder(&self, key: &str) -> PathBuf {
        self.dir.join(key)
    }

    fn label(&self, key: &str, p: &Part) -> String {
        format!("{}/{key}/{}.{:04}.log", self.name, p.day, p.n)
    }

    /// Whether the disk has room for more.
    pub(crate) fn room(&self) -> bool {
        (self.limits.free_space)(&self.dir) >= self.limits.min_free
    }

    /// The car keys with a folder.
    pub(crate) fn keys(&self) -> io::Result<Vec<String>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            r => r?,
        };
        let names = rd.flatten().filter_map(|f| f.file_name().to_str().map(str::to_string));
        Ok(names.filter(|k| crate::ledger::valid_key(k)).collect())
    }

    /// The car key's parts, oldest first.
    pub(crate) fn list(&self, key: &str) -> io::Result<Vec<Part>> {
        if !crate::ledger::valid_key(key) {
            return Ok(Vec::new());
        }
        let rd = match std::fs::read_dir(self.folder(key)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            r => r?,
        };
        let mut out = Vec::new();
        for f in rd {
            let f = f?;
            let Some((day, n)) = f.file_name().to_str().and_then(part_of) else { continue };
            let bytes = match f.metadata() {
                // (deleted meanwhile)
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                m => m?.len(),
            };
            out.push(Part { day, n, path: f.path(), bytes });
        }
        out.sort_by(|a, b| (a.n, &a.day).cmp(&(b.n, &b.day)));
        Ok(out)
    }

    /// Calls `each` with a part's lines in order. Damaged records are left out (the rest is still shown), a part
    /// deleted meanwhile is empty.
    pub(crate) fn read(&self, key: &str, p: &Part, mut each: impl FnMut(&[u8])) -> io::Result<()> {
        let mut r = match self.vault.records_read(&p.path, &self.label(key, p)) {
            Ok(r) => r,
            Err(vault::Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(vault::Error::Io(e)) => return Err(e),
            Err(e) => {
                tracing::warn!("a file of {} can't be opened, its lines are left out: {e}", self.what);
                return Ok(());
            }
        };
        r.read_lenient(|record| {
            for l in record.unwrap_or_default().split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                each(l);
            }
            Ok(())
        })
    }

    /// The car's newest part and its folder on the disk for certain (a write a crash or a failed sync cut short may
    /// have left lines only the system's memory holds: they read back, and a power cut would still lose them).
    pub(crate) fn sync(&self, key: &str) -> io::Result<()> {
        if let Some(p) = self.list(key)?.last() {
            vault::disk::sync_file(&p.path)?;
            vault::disk::sync_dir(&self.folder(key))?;
        }
        Ok(())
    }

    /// Adds the records to the newest part, or a new one.
    pub(crate) fn append(&self, key: &str, records: &[Vec<u8>], now: u64) -> io::Result<()> {
        let dir = self.folder(key);
        vault::disk::make_dirs(&dir)?;
        let day = day_of(now);
        let (mut n, mut fresh) = match self.list(key)?.last() {
            Some(p) if p.day == day && p.bytes < self.limits.part_bytes => (p.n, false),
            Some(p) => (p.n + 1, true),
            None => (1, true),
        };
        loop {
            let name = format!("{day}.{n:04}.log");
            let p = Part { day: day.clone(), n, path: dir.join(&name), bytes: 0 };
            if fresh {
                new_file(&p.path)?;
            }
            let mut f = match self.vault.records(&p.path, &self.label(key, &p)) {
                Ok(f) => f,
                // a damaged part is left as it is, the lines go to the next
                Err(e) if !fresh && !matches!(e, vault::Error::Io(_)) => {
                    (n, fresh) = (n + 1, true);
                    continue;
                }
                Err(e) => return Err(io_err(e)),
            };
            let before = std::fs::metadata(&p.path)?.len();
            if let Err(e) = f.append_each(records) {
                // nothing of a write that failed stays: its lines are sent again, and then they must not look held
                drop(f);
                if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&p.path) {
                    let _ = f.set_len(before).and_then(|()| f.sync_all());
                }
                return Err(e);
            }
            if fresh {
                vault::disk::sync_dir(&dir)?;
            }
            return Ok(());
        }
    }

    /// Deletes the car key's oldest parts over the limits; whether any went. The caller holds the car's lock.
    pub(crate) fn prune(&self, key: &str, now: u64) -> io::Result<bool> {
        let mut parts = self.list(key)?;
        // (a part made while the server's clock was ahead is no newer than the parts after it, nor than today)
        let mut latest = day_of(now);
        for p in parts.iter_mut().rev() {
            if p.day > latest {
                p.day.clone_from(&latest);
            }
            latest.clone_from(&p.day);
        }
        let oldest = day_of(now.saturating_sub(self.limits.keep_days * DAY));
        let mut bytes: u64 = parts.iter().map(|p| p.bytes).sum();
        let mut gone = 0;
        for p in &parts {
            // (the part being written stays, whatever its size)
            let over = bytes > self.limits.max_bytes && gone + 1 < parts.len();
            if p.day >= oldest && !over {
                break;
            }
            vault::disk::remove_file(&p.path)?;
            bytes -= p.bytes;
            gone += 1;
        }
        if gone > 0 {
            vault::disk::sync_dir(&self.folder(key))?;
        }
        if gone > 0 && gone == parts.len() {
            // (an empty folder: nothing is left to keep it for)
            let _ = std::fs::remove_dir(self.folder(key));
        }
        Ok(gone > 0)
    }

    /// Deletes all of the car key's parts; whether there were any. The caller holds the car's lock.
    pub(crate) fn remove(&self, key: &str) -> io::Result<bool> {
        let parts = self.list(key)?;
        for p in &parts {
            vault::disk::remove_file(&p.path)?;
        }
        if !parts.is_empty() {
            vault::disk::sync_dir(&self.folder(key))?;
            let _ = std::fs::remove_dir(self.folder(key));
        }
        Ok(!parts.is_empty())
    }
}

/// An empty file only its owner can read (the sealed file's header is written as it is opened).
fn new_file(path: &Path) -> io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path).map(drop)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn days_and_part_names() {
        assert_eq!(day_of(0), "1970-01-01");
        assert_eq!(day_of(951_782_400_000), "2000-02-29");
        assert_eq!(day_of(1_798_761_599_999), "2026-12-31");
        assert_eq!(day_of(1_798_761_600_000), "2027-01-01");
        assert_eq!(part_of("2026-12-31.0002.log"), Some(("2026-12-31".into(), 2)));
        for no in ["2026-12-31.log", "2026-12-31.2.log", "2026_12_31.0002.log", "x.0001.log", "2026-12-31.0001.tmp"] {
            assert_eq!(part_of(no), None, "{no}");
        }
    }
}
