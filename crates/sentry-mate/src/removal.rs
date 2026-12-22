//! Removing a car, as the server's start and its run see it ([`engine::removal`]): the serve loop finds the note a
//! request wrote and starts the server again ([`asked`]), and that start removes the car before anything of the server
//! is open ([`at_start`]). What it leaves to the running server is the web side's (`web::removal::spawn_finish`).

use crate::GATE_WAIT;
use engine::removal::{self, Fail, Note, Others, Stage};
use model::CarId;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use vault::Vault;

/// Said of a try whose own words could not be kept.
const UNSAID: &str = "it stopped before its end, and why could not be written down (the server's log says it)";

/// A request: the data folder, the car, and when it was made.
type Asked = (PathBuf, CarId, u64);

/// The requests a start of this process tried. One that failed waits for the next start of the process, or for being
/// asked for again: it never starts the server again and again.
fn tried() -> MutexGuard<'static, BTreeSet<Asked>> {
    static TRIED: Mutex<BTreeSet<Asked>> = Mutex::new(BTreeSet::new());
    TRIED.lock().unwrap_or_else(PoisonError::into_inner)
}

fn request(data: &Path, n: &Note) -> Asked {
    (data.to_path_buf(), n.car, n.asked_ms)
}

/// Whether a car is to be removed that no start of this process tried to remove (blocking).
fn is_asked(data: &Path, v: &Vault) -> bool {
    if moving::old::is_moved(data) {
        return false;
    }
    let all = match removal::pending(data, v) {
        Ok(all) => all,
        Err(e) => {
            tracing::warn!("the requests to remove a car could not be read: {e}");
            return false;
        }
    };
    let new = |n: &Note| !tried().contains(&request(data, n));
    let asked = || all.iter().filter(|n| n.stage == Stage::Asked);
    if asked().any(new) {
        return true;
    }
    // (tried, and why it failed is not in the note: the disk took no write then. The pages would wait for it for good)
    for n in asked().filter(|n| n.error.is_none()) {
        let n = Note { error: Some(UNSAID.into()), ..n.clone() };
        if let Err(e) = removal::write(data, v, &n) {
            tracing::debug!("removing car {}: that it failed could not be noted: {e}", n.car);
        }
    }
    false
}

/// [`is_asked`], off the async threads: the server starts again for it.
pub async fn asked(data: &Path, v: &Arc<Vault>) -> bool {
    if !removal::any(data) {
        return false;
    }
    let (d, v) = (data.to_path_buf(), v.clone());
    let asked = tokio::task::spawn_blocking(move || is_asked(&d, &v)).await.unwrap_or(false);
    if asked {
        tracing::info!("a car is to be removed: the server starts again for it");
    }
    asked
}

/// The exports kept in the data folder go (one a command is still reading goes with the running server's part).
fn exports(data: &Path) -> Result<(), Fail> {
    if data.join(moving::export::SNAPSHOTS).is_dir() {
        moving::export::remove_stale_kept(data, &[]);
        moving::export::remove_unused_snapshots(data);
    }
    Ok(())
}

/// Removes the cars asked for, at a start: the vault is open, and nothing else of the server is. Takes the start's
/// pass through the write gate and gives one back: nothing may write meanwhile, a command beside the server neither.
/// What fails is told and noted, and the server starts.
pub async fn at_start(
    data: &Path,
    v: &Arc<Vault>,
    gate: &gate::Gate,
    pass: Option<gate::Pass>,
) -> Result<Option<gate::Pass>, Box<dyn std::error::Error>> {
    // (no pass: the data moved away, and nothing is written)
    if pass.is_none() || !removal::any(data) {
        return Ok(pass);
    }
    drop(pass);
    let (d, v2, g, rt) = (data.to_path_buf(), v.clone(), gate.clone(), tokio::runtime::Handle::current());
    let done = tokio::task::spawn_blocking(move || remove(&d, &v2, &g, &rt)).await;
    let pass = ingest::api::enter_gate(gate, GATE_WAIT).await?;
    match done {
        Ok(Ok(())) => {}
        // (written with the pass: another copy of the data may be under way)
        Ok(Err(e)) => note_failed(data, v, &e.text),
        Err(e) => tracing::error!("removing a car: {e}"),
    }
    Ok(Some(pass))
}

/// The removal itself (blocking). An error: nothing was begun.
fn remove(data: &Path, v: &Arc<Vault>, gate: &gate::Gate, rt: &tokio::runtime::Handle) -> Result<(), Fail> {
    // (first: whatever comes of it, this process does not start again for it)
    let all = removal::pending(data, v)?;
    tried().extend(all.iter().filter(|n| n.stage == Stage::Asked).map(|n| request(data, n)));
    let pause = gate.pause(GATE_WAIT).map_err(|e| Fail::new(e.to_string()))?;
    let others = Others {
        exports: &exports,
        settings: &web::removal::settings_offline,
        files: &web::removal::files_offline,
        after: &|_| Ok(()),
    };
    for r in removal::run(data, v, rt, &others)? {
        if r.error.is_none() {
            tracing::info!("car {} is removed; its files are deleted once the server runs", r.car);
        }
    }
    drop(pause);
    Ok(())
}

/// Why nothing was begun, into the notes: the pages show it.
fn note_failed(data: &Path, v: &Vault, why: &str) {
    tracing::error!("a car asked to be removed is still here: {why}");
    for mut n in removal::pending(data, v).unwrap_or_default() {
        if n.stage == Stage::Asked {
            n.error = Some(why.to_string());
            if let Err(e) = removal::write(data, v, &n) {
                tracing::error!("removing car {}: why it failed could not be noted: {e}", n.car);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A try that failed on a disk that took no write either: the note says so once it can, and nothing starts again.
    #[test]
    fn a_try_that_could_not_say_why_it_failed_is_told_later() {
        let d = tempfile::tempdir().unwrap();
        let (data, keys) = (d.path().join("data"), d.path().join("keys"));
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let note = Note { car: 1, name: "Made up".into(), asked_ms: 1, ..Note::default() };
        removal::write(&data, &v, &note).unwrap();
        assert!(is_asked(&data, &v), "not tried yet");
        assert_eq!(removal::pending(&data, &v).unwrap()[0].error, None);
        tried().insert(request(&data, &note));
        assert!(!is_asked(&data, &v));
        assert_eq!(removal::pending(&data, &v).unwrap()[0].error.as_deref(), Some(UNSAID));
        // asked for again: a new request
        removal::write(&data, &v, &Note { asked_ms: 2, ..note }).unwrap();
        assert!(is_asked(&data, &v));
    }
}
