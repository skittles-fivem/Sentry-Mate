//! Logs a version before this one judged as if they came for the first time when they were only sent again (the server
//! had lost its file): found once per car key after the update, so [`crate::Judge::rejudge_old`] puts them right by
//! itself. Nothing is taken on trust: a log is found only when the key's own records show what it was, and it is then
//! judged again from its stored file.
//!
//! Two things show it:
//!
//! - the records written before it was sent again, with the same SHA-256: the one in the generation's records file and
//!   those in the journal since (a journal keeps every change until it is folded);
//! - for a log signed by a key trusted before the one trusted now: a verified log of that key that came while it was
//!   trusted names it as the log before it, by name, index and SHA-256. The key signed it before that one, so it is no
//!   log made later.
//!
//! One whose files are not here then, or can't be read, keeps what it was in its record ([`Record::before`]), as the
//! journal that showed it is folded away: it is judged again when it is sent again, or by the look for missing logs
//! ([`crate::missing`]) once its files read.
//!
//! The same records show a sidecar the car is no longer asked for: one a log had before it was sent again without it,
//! that the look for missing logs of a version before this took off its list.
//!
//! An unsigned log whose earlier records were folded away has nothing to show for it: it stays with those the owner can
//! choose to use. The time in a log's name is never a proof (whoever sends a log chooses it).

use crate::judge::{Before, Record, Status};
use crate::ledger::{Change, Head, Ledger};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::ops::ControlFlow;
use trust::{Link, same_fingerprint};

/// The repair below, as a key's head says it was done.
pub(crate) const REPAIRED: u32 = 1;

/// A log to judge again as what it was.
pub(crate) struct Lost {
    pub(crate) before: Box<Before>,
    /// It was judged with its sidecar.
    pub(crate) sidecar: bool,
}

/// A sidecar a log had before it was sent again, that it is without now.
pub(crate) struct LostSidecar {
    pub(crate) log: String,
    /// The SHA-256 of the log it belongs to.
    pub(crate) log_sha256: String,
    /// Its own, when it was kept.
    pub(crate) sha256: Option<String>,
    /// The log's verdict with it.
    pub(crate) verdict: Status,
}

/// What [`find`] found, by name.
#[derive(Default)]
pub(crate) struct Found {
    pub(crate) logs: BTreeMap<String, Lost>,
    /// Logs sent again that are without the sidecar they need for their verdict now (some still wait for it), with
    /// what they were put in their records.
    pub(crate) noted: Vec<(String, Record)>,
    pub(crate) sidecars: Vec<LostSidecar>,
}

/// What a log was by its records, the oldest first (the last one is what it is now).
fn was(records: &[Record]) -> Option<Box<Before>> {
    let mut was: Option<Box<Before>> = None;
    // a wait since the last verdict, and whether that one had the owner's word
    let (mut waited, mut had_word) = (false, false);
    for r in records {
        if r.status == Status::Waiting {
            waited = true;
            continue;
        }
        let mut now = Before::of(r);
        if let (Some(n), Some(w)) = (&mut now, &was)
            && n.sha256.eq_ignore_ascii_case(&w.sha256)
        {
            n.arrived_ms = n.arrived_ms.min(w.arrived_ms);
            if r.unsigned_only() {
                n.unsigned_used |= w.unsigned_used;
                // (gone from the last verdict with no wait between: the owner took their word back)
                n.override_use |= w.override_use && (waited || !had_word);
            }
        }
        was = now;
        (waited, had_word) = (false, r.override_use);
    }
    was
}

/// The sidecar a log had by its records (the oldest first), when it is judged, or waits, without one now.
fn lost_sidecar(name: &str, records: &[Record]) -> Option<LostSidecar> {
    let (last, earlier) = records.split_last()?;
    if last.had_sidecar() {
        return None;
    }
    let r = earlier.iter().rev().find(|r| r.had_sidecar())?;
    let sha = r.original().0?;
    // (a waiting log's record does not name its file)
    if last.status != Status::Waiting && last.original().0.is_none_or(|now| !now.eq_ignore_ascii_case(sha)) {
        return None;
    }
    Some(LostSidecar {
        log: name.to_string(),
        log_sha256: sha.to_string(),
        sha256: r.sidecar_sha256.clone(),
        verdict: r.status.clone(),
    })
}

/// When a key trusted before was no longer (`None`: it never was trusted before the one trusted now).
fn until(head: &Head, fingerprint: &str) -> Option<u64> {
    head.former.iter().find(|f| same_fingerprint(&f.fingerprint, fingerprint)).map(|f| f.until_ms)
}

/// Whether a log judged as `r` is to be judged again, when it was `b`.
fn wronged(head: &Head, r: &Record, b: &Before) -> bool {
    if r.by_another_key() {
        let key = r.link.as_ref().and_then(|l| until(head, &l.key_fingerprint));
        return key.is_some_and(|t| b.arrived_ms < t);
    }
    r.unsigned_only() && !r.override_use && (b.unsigned_used || b.override_use)
}

/// The logs of a key (held) that were judged as new when they were sent again, as far as its records show it.
pub(crate) fn find(ledger: &Ledger, head: &Head) -> io::Result<Found> {
    let mut found = Found::default();
    let mut runs: BTreeMap<String, Vec<Record>> = BTreeMap::new();
    for c in ledger.read_journal(head.generation)?.0 {
        if let Change::Log { name, record } = c {
            runs.entry(name).or_default().push(record);
        }
    }
    runs.retain(|_, run| {
        run.last().is_some_and(|r| !r.had_sidecar() || r.by_another_key() || (r.unsigned_only() && !r.override_use))
    });
    let mut folded = ledger.lookup_folded(head, &runs.keys().cloned().collect::<BTreeSet<String>>())?;
    for (name, mut run) in runs {
        if let Some(first) = folded.remove(&name) {
            run.insert(0, first);
        }
        let side = lost_sidecar(&name, &run);
        let asked = side.is_some();
        found.sidecars.extend(side);
        let (Some(before), Some(mut last)) = (was(&run), run.pop()) else { continue };
        if last.status == Status::Waiting {
            if last.before.is_none() {
                last.before = Some(before);
                found.noted.push((name, last));
            }
        } else if wronged(head, &last, &before) {
            found.logs.insert(name, Lost { before, sidecar: last.had_sidecar() });
        } else if asked && last.unsigned_only() && !last.override_use {
            // (its sidecar will be judged by when the log first came, not by when it was sent again)
            last.before = Some(before);
            found.noted.push((name, last));
        }
    }
    if !head.former.is_empty() {
        by_the_chain(ledger, head, &mut found.logs)?;
    }
    Ok(found)
}

/// Adds the logs of the keys trusted before that a good log of theirs names, and those that these name in turn.
fn by_the_chain(ledger: &Ledger, head: &Head, logs: &mut BTreeMap<String, Lost>) -> io::Result<()> {
    // the refused ones, then the good ones that name one of them, each with when it came (two reads: the good ones of
    // a long history are never all in memory)
    let mut good: Vec<(Link, u64)> = Vec::new();
    let mut refused: HashMap<String, (Link, bool)> = HashMap::new();
    ledger.for_each(head, |name, r| {
        let Some(link) = r.link.as_ref() else { return ControlFlow::Continue(()) };
        if r.by_another_key() && until(head, &link.key_fingerprint).is_some() {
            match logs.get(name) {
                Some(l) => good.push((link.clone(), l.before.arrived_ms)),
                None => {
                    refused.insert(name.to_string(), (link.clone(), r.had_sidecar()));
                }
            }
        }
        ControlFlow::Continue(())
    })?;
    if refused.is_empty() {
        return Ok(());
    }
    ledger.for_each(head, |_, r| {
        if let Some(link) = r.link.as_ref()
            && r.status == Status::Verified
            && refused.contains_key(&link.prev_name)
            && until(head, &link.key_fingerprint).is_some_and(|t| r.arrived_ms < t)
        {
            good.push((link.clone(), r.arrived_ms));
        }
        ControlFlow::Continue(())
    })?;
    while let Some((link, arrived_ms)) = good.pop() {
        let named = refused.get(&link.prev_name).is_some_and(|(p, _)| {
            p.index.checked_add(1) == Some(link.index)
                && p.sha256.eq_ignore_ascii_case(&link.prev_sha256)
                && same_fingerprint(&p.key_fingerprint, &link.key_fingerprint)
        });
        if !named {
            continue;
        }
        if let Some((p, sidecar)) = refused.remove(&link.prev_name) {
            let before = Before { sha256: p.sha256.clone(), arrived_ms, unsigned_used: false, override_use: false };
            logs.insert(link.prev_name, Lost { before: Box::new(before), sidecar });
            good.push((p, arrived_ms));
        }
    }
    Ok(())
}

/// The key to offer the owner once the logs in `now_good` are verified: `offered` while another log signed by it is
/// still refused, else the key of one that is, if any.
pub(crate) fn other_key(
    ledger: &Ledger,
    head: &Head,
    offered: &str,
    now_good: &HashSet<String>,
) -> io::Result<Option<String>> {
    let mut left: Option<String> = None;
    ledger.for_each(head, |name, r| {
        let Some(link) = r.link.as_ref().filter(|_| r.by_another_key() && !now_good.contains(name)) else {
            return ControlFlow::Continue(());
        };
        if same_fingerprint(&link.key_fingerprint, offered) {
            left = Some(offered.to_string());
            return ControlFlow::Break(());
        }
        left.get_or_insert_with(|| link.key_fingerprint.clone());
        ControlFlow::Continue(())
    })?;
    Ok(left)
}
