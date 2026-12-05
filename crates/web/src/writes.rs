//! The web side's own writes to the data folder that hold no writer of the history: the accounts and their sessions
//! (a sign-in, a sign-out, a session's last use), the audit log, the preferences, the UI packs, the Stream Deck link,
//! the live streams' switches, the export file's state, the recovery key file, the input hooks' audit entries.
//!
//! Each is counted while it runs ([`WebWrites::begin`], taken by [`crate::AppState::blocking_writes`] and
//! [`crate::AppState::blocking`]). A stop of the web side closes the count ([`WebWrites::close`]): a write that would
//! start after that is refused at once (`503 restarting`), never made to wait, and the program waits for the ones
//! under way ([`WebWrites::ended`]) before the data folder may change under them (a restart's next start opens the
//! same journals; an import's switch replaces the folder). The live Now, the event stream and the Stream Deck's reads
//! write nothing and are not counted.

use crate::{ApiError, ApiResult};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Default)]
struct Inner {
    running: AtomicUsize,
    closed: AtomicBool,
}

/// The web side's writes to the data folder under way, and whether new ones are still let start. Clones share them.
#[derive(Clone, Default)]
pub struct WebWrites(Arc<Inner>);

/// One write's place, given back when dropped (however the work ended: a panic too).
#[must_use = "the write is counted only while this is held"]
pub struct WebWrite(Arc<Inner>);

impl Drop for WebWrite {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

impl WebWrites {
    /// A place for a write about to start; `503 restarting` once [`WebWrites::close`] was called. Never waits.
    pub fn begin(&self) -> ApiResult<WebWrite> {
        // (counted first, then the close looked at: a close that comes after sees this one counted, and one that came
        // before is seen here)
        self.0.running.fetch_add(1, Ordering::SeqCst);
        let w = WebWrite(self.0.clone());
        if self.0.closed.load(Ordering::SeqCst) {
            drop(w);
            return Err(ApiError::restarting());
        }
        Ok(w)
    }

    /// No write starts from now on ([`WebWrites::begin`] refuses); those under way go on to their end.
    pub fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
    }

    /// Whether [`WebWrites::close`] was called.
    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::SeqCst)
    }

    /// The writes under way now.
    pub fn running(&self) -> usize {
        self.0.running.load(Ordering::SeqCst)
    }

    /// Waits at most `wait` for the writes under way to end (call it after [`WebWrites::close`]). How many still run.
    pub async fn ended(&self, wait: Duration) -> usize {
        let t0 = tokio::time::Instant::now();
        loop {
            let n = self.running();
            if n == 0 || t0.elapsed() >= wait {
                return n;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Runs `write` (an audit entry an input's hook writes in the server's name) counted among `writes`: on a blocking
/// thread when called on the runtime, else here. Not written once the web side stopped (said in the log): the stop
/// waits for the writes under way, and the next start's input tells of a trouble that lasts again.
pub(crate) fn hook_write(writes: &WebWrites, write: impl FnOnce() + Send + 'static) {
    let Ok(w) = writes.begin() else {
        tracing::info!("audit: an input's entry not written: the web side stopped");
        return;
    };
    let write = move || {
        let _w = w;
        write();
    };
    match tokio::runtime::Handle::try_current() {
        Ok(h) => {
            h.spawn_blocking(write);
        }
        Err(_) => write(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[tokio::test]
    async fn a_closed_count_refuses_new_writes_at_once_and_waits_for_those_under_way() {
        let w = WebWrites::default();
        let held = w.begin().unwrap();
        assert_eq!(w.running(), 1);
        w.close();
        let t = std::time::Instant::now();
        let refused = w.begin().err().unwrap();
        assert_eq!((refused.status, refused.code), (503, "restarting"));
        assert!(t.elapsed() < Duration::from_millis(100), "refused at once");
        assert_eq!(w.running(), 1, "a refused write is not counted");
        assert_eq!(w.ended(Duration::from_millis(100)).await, 1, "the write under way still runs");
        drop(held);
        assert_eq!(w.ended(Duration::from_secs(1)).await, 0);
    }

    /// The web side's writes ([`crate::AppState::blocking_writes`], [`crate::AppState::blocking`]) are counted while
    /// their blocking work runs and refused once it stopped; its reads ([`crate::AppState::blocking_reads`]: the live
    /// Now, the event stream, the Stream Deck) are not counted and still answer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_web_sides_writes_are_counted_while_they_run_and_refused_once_it_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let audit = Arc::new(accounts::Audit::open(data.join("audit"), v.clone(), accounts::system_clock()).unwrap());
        let options = accounts::Options { hashing: accounts::Hashing::FAST_FOR_TESTS, ..accounts::Options::default() };
        let acc = Arc::new(accounts::Accounts::open(data.join("accounts"), v.clone(), audit, options).unwrap());
        let app = crate::AppState::builder(acc, v, data.join("web")).build().unwrap();

        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let a = app.clone();
        let held = tokio::spawn(async move {
            a.blocking_writes(move |_| {
                let _ = rx.recv();
                Ok(())
            })
            .await
        });
        for _ in 0..200 {
            if app.web_writes.running() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(app.web_writes.running(), 1, "the write under way is not counted");
        assert_eq!(app.blocking_reads(|a| Ok(a.web_writes.running())).await.unwrap(), 1, "a read is counted");

        app.web_writes.close();
        let t = std::time::Instant::now();
        let refused = app.blocking_writes(|_| Ok(())).await.err().unwrap();
        assert_eq!((refused.status, refused.code), (503, "restarting"));
        let refused = app.blocking(|_| Ok(())).await.err().unwrap();
        assert_eq!((refused.status, refused.code), (503, "restarting"));
        assert!(t.elapsed() < Duration::from_millis(500), "a refused write waited");
        assert!(app.blocking_reads(|_| Ok(())).await.is_ok(), "a read no longer answers");
        assert_eq!(app.web_writes.ended(Duration::from_millis(100)).await, 1, "the write under way still runs");
        tx.send(()).unwrap();
        held.await.unwrap().unwrap();
        assert_eq!(app.web_writes.ended(Duration::from_secs(1)).await, 0);
    }
}
