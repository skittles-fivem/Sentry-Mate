//! Queries that decode stored logs while they answer (`/signals`, `/signals/latest`, the pack readings of the battery
//! pages): how far one answer may go, and how the caller stops one whose request is gone.
//!
//! The web side runs such a query inside [`with_cancel`] with a flag it sets when the request is dropped (the client
//! went away, or the request timed out); the decoders look at it between logs and every few thousand lines, and end
//! the query with [`QueryError::Engine`] once it is set. One answer decodes at most [`MAX_DECODED_BYTES`] of log
//! lines, shared out evenly over the logs it reads, so a period of large logs is a thinner read, never an unbounded
//! one.

use super::QueryError;
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Log lines (bytes, as candump text) one answer decodes at most.
pub const MAX_DECODED_BYTES: u64 = 2 << 30;
/// Lines between two looks at the cancel flag.
const LOOK_EVERY: u32 = 4096;

/// What cancels the query running on a thread: its own flag, and (a web request's query that holds a writer of the
/// history) the engine stopping as well.
#[derive(Clone)]
pub(crate) struct Cancel {
    flag: Arc<AtomicBool>,
    also: Option<Arc<AtomicBool>>,
}

impl Cancel {
    fn is_set(&self) -> bool {
        self.flag.load(Ordering::Relaxed) || self.also.as_ref().is_some_and(|a| a.load(Ordering::Relaxed))
    }
}

thread_local! {
    static CANCEL: RefCell<Option<Cancel>> = const { RefCell::new(None) };
}

/// Runs `f` (a query, on this thread) so that it stops early once `flag` is set.
pub fn with_cancel<R>(flag: Arc<AtomicBool>, f: impl FnOnce() -> R) -> R {
    under(Cancel { flag, also: None }, f)
}

/// [`with_cancel`], stopping early once either `flag` or `also` is set.
pub(crate) fn with_cancel_or<R>(flag: Arc<AtomicBool>, also: Arc<AtomicBool>, f: impl FnOnce() -> R) -> R {
    under(Cancel { flag, also: Some(also) }, f)
}

fn under<R>(cancel: Cancel, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Cancel>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = self.0.take();
            CANCEL.with(|c| *c.borrow_mut() = old);
        }
    }
    let _restore = Restore(CANCEL.with(|c| c.borrow_mut().replace(cancel)));
    f()
}

/// Whether the query running on this thread was cancelled.
pub fn cancelled() -> bool {
    CANCEL.with(|c| c.borrow().as_ref().is_some_and(Cancel::is_set))
}

/// Whether the query running on this thread was cancelled because the engine is stopping ([`with_cancel_or`]'s
/// `also`), not only because its request went away: its client may still be waiting, and is told to come back.
pub fn cancelled_by_stop() -> bool {
    CANCEL.with(|c| c.borrow().as_ref().and_then(|k| k.also.as_ref()).is_some_and(|a| a.load(Ordering::Relaxed)))
}

/// The error a cancelled query ends with (nobody reads it: its request is gone).
pub(crate) fn stopped() -> QueryError {
    QueryError::Engine(crate::Error::Store("the request was dropped".into()))
}

/// [`stopped`] once the query running on this thread was cancelled: a step of its work (a day, a charge) that writes
/// what it made looks at it before it starts and before it writes, so a cancelled one ends within one step.
pub(crate) fn go_on() -> Result<(), QueryError> {
    if cancelled() { Err(stopped()) } else { Ok(()) }
}

/// The cancel flag of the query running on this thread, to hand to the threads it starts ([`carried`]).
pub(crate) fn flag() -> Option<Cancel> {
    CANCEL.with(|c| c.borrow().clone())
}

/// Runs `f` (part of a query, on a thread it started) under the query's cancel flag `flag` ([`flag`]).
pub(crate) fn carried<R>(flag: Option<Cancel>, f: impl FnOnce() -> R) -> R {
    match flag {
        Some(cancel) => under(cancel, f),
        None => f(),
    }
}

/// Reads `xz` line by line into `on_line`, within `budget` bytes of lines, and `Err` once the query is cancelled.
/// The bytes of lines read (a log that cannot be read to its end gives what came before the trouble).
pub(crate) fn read(xz: &[u8], budget: u64, mut on_line: impl FnMut(&[u8])) -> Result<u64, QueryError> {
    read_while(xz, budget, |l| {
        on_line(l);
        true
    })
}

/// [`read`], unpacking no further once `on_line` returns false (whoever reads the lines is gone).
pub(crate) fn read_while(xz: &[u8], budget: u64, mut on_line: impl FnMut(&[u8]) -> bool) -> Result<u64, QueryError> {
    let mut used = 0u64;
    read_to_end(xz, |l| {
        used += l.len() as u64 + 1;
        used <= budget && on_line(l)
    })?;
    Ok(used.min(budget))
}

/// How the read of a log ended ([`read_to_end`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ended {
    /// Every line of it was read.
    Whole,
    /// `on_line` wanted no more.
    Stopped,
    /// Lines are missing after what was read (or all of them): why.
    Short(String),
}

/// Reads `xz` line by line into `on_line` until it returns false, and says how that ended; `Err` once the query is
/// cancelled.
pub(crate) fn read_to_end(xz: &[u8], mut on_line: impl FnMut(&[u8]) -> bool) -> Result<Ended, QueryError> {
    if cancelled() {
        return Err(stopped());
    }
    let (mut n, mut gone, mut enough) = (0u32, false, false);
    let read = logfmt::read_log_while(xz, logfmt::Limits::default(), |l| {
        n = n.wrapping_add(1);
        if n % LOOK_EVERY == 0 && cancelled() {
            gone = true;
            return false;
        }
        enough = !on_line(l);
        !enough
    });
    if gone || cancelled() {
        return Err(stopped());
    }
    Ok(match read {
        _ if enough => Ended::Stopped,
        Ok(s) if s.truncated => Ended::Short("it is longer than one read of a log goes".into()),
        Ok(_) => Ended::Whole,
        Err(e) => Ended::Short(e.to_string()),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_flag_is_seen_only_inside_and_restored_after() {
        assert!(!cancelled());
        let flag = Arc::new(AtomicBool::new(false));
        with_cancel(flag.clone(), || {
            assert!(!cancelled());
            flag.store(true, Ordering::Relaxed);
            assert!(cancelled());
            assert!(read(b"", 10, |_| {}).is_err(), "a cancelled query reads nothing");
        });
        assert!(!cancelled());
    }

    #[test]
    fn a_log_is_read_within_its_budget() {
        let mut text = Vec::new();
        for i in 0..1000 {
            text.extend_from_slice(format!("(1.{i:06}) can0 123#00\n").as_bytes());
        }
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut std::io::BufReader::new(&text[..]), &mut xz).unwrap();
        let mut seen = 0u64;
        let used = read(&xz, 2500, |l| seen += l.len() as u64 + 1).unwrap();
        assert!(used <= 2500 && seen <= 2500 && seen > 2000, "{used} {seen}");
        let mut lines = 0;
        assert_eq!(read(&xz, u64::MAX, |_| lines += 1).unwrap(), text.len() as u64);
        assert_eq!(lines, 1000);
        // a reader that is gone stops the unpacking
        let mut lines = 0;
        read_while(&xz, u64::MAX, |_| {
            lines += 1;
            lines < 10
        })
        .unwrap();
        assert_eq!(lines, 10);
        // how a read ended is said: whole, as far as the reader wanted, or short of its end
        assert_eq!(read_to_end(&xz, |_| true).unwrap(), Ended::Whole);
        assert_eq!(read_to_end(&xz, |_| false).unwrap(), Ended::Stopped);
        assert!(matches!(read_to_end(&xz[..xz.len() / 2], |_| true).unwrap(), Ended::Short(_)));
    }

    #[test]
    fn a_cancelled_read_stops_within_a_few_thousand_lines() {
        let mut text = Vec::new();
        for i in 0..20_000 {
            text.extend_from_slice(format!("(1.{i:06}) can0 123#00\n").as_bytes());
        }
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut std::io::BufReader::new(&text[..]), &mut xz).unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        let mut lines = 0u32;
        let r = with_cancel(flag.clone(), || {
            read(&xz, u64::MAX, |_| {
                lines += 1;
                if lines == 10 {
                    flag.store(true, Ordering::Relaxed);
                }
            })
        });
        assert!(r.is_err());
        assert!(lines < LOOK_EVERY + 10, "{lines}");
    }
}
