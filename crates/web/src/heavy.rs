//! Answers that decode stored CAN logs while they answer (`/signals`, `/signals/latest`, the battery pages, the
//! efficiency page): a few at a time for the whole server, a few at a time per account, and stopped once their request
//! is gone.
//!
//! At most [`RUNNING`] such queries run at once; more wait their turn (in order) for at most [`WAIT`], then get
//! `503 busy` with `Retry-After`. One account has at most [`PER_ACCOUNT`] of them running or waiting; one more is
//! `429 throttled`. A query's place is held until its blocking work really ends, not only until its request is
//! dropped, and a dropped request (the client went away, or the request timed out) sets the query's cancel flag
//! ([`engine::query::decoding::with_cancel`]), which the decoders look at between logs and every few thousand
//! lines.
//!
//! A download made from logs lasts as long as its client takes to read it, so only some of the turns are for downloads
//! ([`Heavy::download_turn`]): one is always left for the pages. One whose client takes nothing for [`STALLED`] is
//! given up ([`send_within`]).
//!
//! The lists over the cars (`/cars`, `/fleet/attention`, `/fleet/summary`) decode nothing and take no turn, but are
//! stopped the same way once their request is gone ([`cancellable`]): their loop over the cars looks at the flag
//! before each car. So are `/series`, which looks at it before each day it works out, and `/tracks`, before each drive.

use crate::{ApiError, ApiResult};
use accounts::AccountId;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::SendTimeoutError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Log-decoding queries running at once, at most, for the whole server.
pub const RUNNING: usize = 3;
/// Log-decoding queries of one account running or waiting, at most.
pub const PER_ACCOUNT: usize = 4;
/// How long a query waits for its turn before `503 busy`.
pub const WAIT: Duration = Duration::from_secs(20);
/// How long a download waits for its client to take the next piece before it is given up (a paused one, a dead link).
pub const STALLED: Duration = Duration::from_secs(300);

pub struct Heavy {
    size: usize,
    running: Arc<Semaphore>,
    /// The turns downloads may have: one fewer than there are (with one turn only, that one).
    downloads: Arc<Semaphore>,
    per: Arc<Mutex<HashMap<AccountId, usize>>>,
    wait: Duration,
}

impl Default for Heavy {
    fn default() -> Heavy {
        Heavy::new(RUNNING, WAIT)
    }
}

/// An account's place among the queries running or waiting, given back when dropped.
struct Place {
    per: Arc<Mutex<HashMap<AccountId, usize>>>,
    account: AccountId,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut per = self.per.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = per.get_mut(&self.account) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                per.remove(&self.account);
            }
        }
    }
}

/// A turn to run: held by the blocking work until it ends.
pub struct Turn {
    _permit: OwnedSemaphorePermit,
    _download: Option<OwnedSemaphorePermit>,
    _place: Place,
}

/// Sets the flag when dropped: the request's future went away (or finished: then nobody is looking).
struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Heavy {
    pub fn new(running: usize, wait: Duration) -> Heavy {
        let size = running.max(1);
        Heavy {
            size,
            running: Arc::new(Semaphore::new(size)),
            downloads: Arc::new(Semaphore::new((size - 1).max(1))),
            per: Arc::default(),
            wait,
        }
    }

    /// Waits for a turn for `account`: `429` when it has [`PER_ACCOUNT`] running or waiting, `503` after the wait.
    pub async fn turn(&self, account: AccountId) -> ApiResult<Turn> {
        self.take(account, false).await
    }

    /// [`Heavy::turn`] for a download, which holds it for as long as its client takes to read it: all the downloads
    /// together never have every turn.
    pub async fn download_turn(&self, account: AccountId) -> ApiResult<Turn> {
        self.take(account, true).await
    }

    async fn take(&self, account: AccountId, download: bool) -> ApiResult<Turn> {
        let place = {
            let mut per = self.per.lock().unwrap_or_else(|e| e.into_inner());
            let n = per.entry(account).or_default();
            if *n >= PER_ACCOUNT {
                return Err(ApiError::throttled(2));
            }
            *n += 1;
            Place { per: self.per.clone(), account }
        };
        // (a download waits for its own kind first, with no turn held meanwhile)
        let permits = async {
            let own = match download {
                true => Some(self.downloads.clone().acquire_owned().await?),
                false => None,
            };
            Ok::<_, tokio::sync::AcquireError>((own, self.running.clone().acquire_owned().await?))
        };
        match tokio::time::timeout(self.wait, permits).await {
            Ok(Ok((own, permit))) => Ok(Turn { _permit: permit, _download: own, _place: place }),
            _ => Err(ApiError::new(503, "busy", "The server is busy reading logs. Try again in a moment.")
                .header(http::header::RETRY_AFTER, "5")),
        }
    }

    /// Queries running now (for tests and the status page).
    pub fn running(&self) -> usize {
        self.size.saturating_sub(self.running.available_permits())
    }
}

/// How handing a piece of a download to its client went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sent {
    Yes,
    /// The client went away.
    Gone,
    /// The client is there but took nothing for as long as it may.
    Stalled,
}

/// Hands `piece` to a download's body from a blocking thread, waiting at most `within` for room for it.
pub(crate) fn send_within<T>(tx: &Sender<T>, piece: T, within: Duration) -> Sent {
    match tokio::runtime::Handle::current().block_on(tx.send_timeout(piece, within)) {
        Ok(()) => Sent::Yes,
        Err(SendTimeoutError::Closed(_)) => Sent::Gone,
        Err(SendTimeoutError::Timeout(_)) => Sent::Stalled,
    }
}

/// Runs `f` (a log-decoding engine query) off the async threads in `turn`, with a cancel flag that is set once this
/// future is dropped. `writer`: the history's ([`crate::AppState::history_writer`], taken once the turn is had, never
/// while waiting for it), held while `f` runs: a stop of the history waits for it (a query may keep what it worked
/// out), and once the history is stopping none starts (`503 stopping`), and one under way is cancelled as a dropped
/// request's is: the web side answers on while the history stops (a move), and its request would hold the stop back.
pub(crate) async fn blocking<R: Send + 'static>(
    writer: Option<engine::HeldWriter>,
    turn: Turn,
    f: impl FnOnce() -> ApiResult<R> + Send + 'static,
) -> ApiResult<R> {
    cancellable(writer, move || {
        let _turn = turn;
        f()
    })
    .await
}

/// Runs `f` (an engine query) off the async threads with a cancel flag that is set once this future is dropped, as
/// [`blocking`] does, but with no turn to wait for: for queries that decode no log yet go car by car over every car
/// an account sees (the lists of cars, `/fleet/attention`, `/fleet/summary`), whose loop stops at its next car once
/// the request is gone (a page that asked again as the person typed, or went away). `writer` as for [`blocking`].
pub(crate) async fn cancellable<R: Send + 'static>(
    writer: Option<engine::HeldWriter>,
    f: impl FnOnce() -> ApiResult<R> + Send + 'static,
) -> ApiResult<R> {
    let flag = Arc::new(AtomicBool::new(false));
    let _cancel = CancelOnDrop(flag.clone());
    tokio::task::spawn_blocking(move || {
        // (under a writer it stops once the history is stopping too: the stop waits for the writer, and the web side
        // still answers while it stops, so a request still there would hold it back)
        match &writer {
            Some(w) => w.with_cancel(flag, f),
            None => engine::query::decoding::with_cancel(flag, f),
        }
    })
    .await
    .map_err(|e| ApiError::server(format!("a task failed: {e}")))?
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;
    use engine::query::decoding::cancelled;
    use std::time::Instant;

    fn status(r: &ApiResult<Turn>) -> Option<u16> {
        r.as_ref().err().map(|e| e.status)
    }

    #[tokio::test]
    async fn one_account_waits_its_turn_and_cannot_queue_without_end() {
        let h = Heavy::new(1, Duration::from_millis(100));
        let first = h.turn(1).await.unwrap();
        assert_eq!(h.running(), 1);
        // the server's one turn is taken: another waits, then is told the server is busy
        let t = Instant::now();
        let busy = h.turn(2).await;
        assert_eq!(status(&busy), Some(503));
        assert!(t.elapsed() >= Duration::from_millis(100));
        drop(first);
        assert!(h.turn(2).await.is_ok(), "free again");

        // one account: at most PER_ACCOUNT running or waiting, the next one refused at once
        let h = Arc::new(Heavy::new(1, Duration::from_secs(30)));
        let held = h.turn(7).await.unwrap();
        let mut waiting = Vec::new();
        for _ in 1..PER_ACCOUNT {
            let h = h.clone();
            waiting.push(tokio::spawn(async move { h.turn(7).await.map(|_| ()) }));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let t = Instant::now();
        assert_eq!(status(&h.turn(7).await), Some(429));
        assert!(t.elapsed() < Duration::from_secs(1), "refused at once");
        // another account still queues
        let other = {
            let h = h.clone();
            tokio::spawn(async move { h.turn(8).await.map(|_| ()) })
        };
        drop(held);
        for w in waiting {
            assert!(w.await.unwrap().is_ok());
        }
        assert!(other.await.unwrap().is_ok());
        assert!(h.per.lock().unwrap().is_empty(), "every place given back");
    }

    /// However many downloads are open (and never end: paused ones), a page's query has a turn at once; a further
    /// download waits for one of them, then is told the server is busy.
    #[tokio::test]
    async fn downloads_never_take_every_turn() {
        let h = Heavy::new(RUNNING, Duration::from_millis(50));
        let mut open = Vec::new();
        for account in 1..RUNNING as u64 {
            open.push(h.download_turn(account).await.unwrap());
        }
        assert_eq!(status(&h.download_turn(50).await), Some(503), "a download took the last turn");
        let page = h.turn(60).await;
        assert!(page.is_ok(), "no turn left for a page");
        drop(page);
        open.pop();
        assert!(h.download_turn(50).await.is_ok(), "free again");
        drop(open);
        assert_eq!(h.running(), 0);
        assert!(h.per.lock().unwrap().is_empty(), "every place given back");
        // with one turn only, a download may still have it
        assert!(Heavy::new(1, Duration::from_millis(50)).download_turn(1).await.is_ok());
    }

    #[test]
    fn a_cancelled_query_is_not_logged_as_server_trouble() {
        let gone = || engine::query::QueryError::Engine(engine::Error::Store("the request was dropped".into()));
        assert_eq!(crate::resources::now::failed(gone()).status, 500);
        let flag = Arc::new(AtomicBool::new(true));
        let e = engine::query::decoding::with_cancel(flag, || crate::resources::now::failed(gone()));
        assert_eq!(e.status, 408);
    }

    #[tokio::test]
    async fn a_dropped_request_stops_its_work_and_holds_its_turn_until_the_work_ends() {
        let h = Heavy::new(1, Duration::from_millis(50));
        let turn = h.turn(1).await.unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let req = tokio::spawn(blocking(None, turn, move || {
            // a long decode: it looks at the flag as it goes
            let t = Instant::now();
            while !cancelled() && t.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(100));
            tx.send(cancelled()).unwrap();
            Ok(())
        }));
        tokio::time::sleep(Duration::from_millis(50)).await;
        // the client goes away (or the request times out): its future is dropped
        req.abort();
        let _ = req.await;
        // the work is still ending: its turn is not free yet
        assert_eq!(status(&h.turn(2).await), Some(503));
        let seen = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(5))).await.unwrap();
        assert_eq!(seen, Ok(true), "the work saw it was cancelled");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(h.turn(2).await.is_ok(), "free once the work ended");
    }

    /// A query with no turn (a list over the cars) whose request goes away sees its cancel flag set at once, with no
    /// turn held meanwhile: another such query runs whatever the server's log-decoding turns are doing.
    #[tokio::test]
    async fn a_dropped_list_request_stops_its_work_without_a_turn() {
        let h = Heavy::new(1, Duration::from_millis(50));
        // (every log-decoding turn taken: a list does not wait for one)
        let _all = h.turn(1).await.unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let (began_tx, began) = std::sync::mpsc::channel();
        let req = tokio::spawn(cancellable(None, move || {
            began_tx.send(()).unwrap();
            // a long loop over the cars: it looks at the flag before each car
            let t = Instant::now();
            while !cancelled() && t.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(5));
            }
            tx.send(cancelled()).unwrap();
            Ok(())
        }));
        let began = tokio::task::spawn_blocking(move || began.recv_timeout(Duration::from_secs(20))).await.unwrap();
        assert_eq!(began, Ok(()), "the list never ran while every turn was taken");
        // the client goes away: its future is dropped
        req.abort();
        let _ = req.await;
        let seen = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(20))).await.unwrap();
        assert_eq!(seen, Ok(true), "the list never saw its request go");
        // and one still wanted answers
        assert!(!cancellable(None, || Ok(cancelled())).await.unwrap());
    }

    /// A long decode under a writer of the history whose request is still there (the web side answers on while the
    /// history stops for a move) is cancelled once the history is stopping: the stop waits for its writer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_decode_under_a_writer_stops_once_the_history_is_stopping() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let store = ingest::Store::new(data.join("can"), v.clone());
        let e = engine::Engine::new(db::Db::open(&data, v, db::Options::default()).unwrap(), store, Default::default());
        let h = Heavy::new(1, Duration::from_millis(50));
        let turn = h.turn(1).await.unwrap();
        let writer = e.hold_writer();
        assert!(writer.is_some());
        let req = tokio::spawn(blocking(writer, turn, move || {
            // an all-time decode: it looks at the flag as it goes
            let t = Instant::now();
            while !cancelled() && t.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(cancelled())
        }));
        tokio::time::sleep(Duration::from_millis(50)).await;
        let t = Instant::now();
        e.stopping();
        let seen = tokio::time::timeout(Duration::from_secs(5), req).await;
        assert!(matches!(seen, Ok(Ok(Ok(true)))), "the decode went on while the history stopped: {seen:?}");
        assert!(t.elapsed() < Duration::from_secs(5));
        assert_eq!(e.writers_running(), 0, "its writer was not given back");
    }

    /// A decode under a writer stopped by the history stopping answers `503 stopping` with `Retry-After` to the client
    /// still waiting, not `408` as if its request went away; one whose request really went away stays `408`.
    #[test]
    fn a_decode_stopped_by_the_stop_answers_stopping_not_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let store = ingest::Store::new(data.join("can"), v.clone());
        let e = engine::Engine::new(db::Db::open(&data, v, db::Options::default()).unwrap(), store, Default::default());
        let gone = || engine::query::QueryError::Engine(engine::Error::Store("the request was dropped".into()));
        let writer = e.hold_writer().unwrap();

        // the request went away, the history runs on: 408
        let dropped = writer.with_cancel(Arc::new(AtomicBool::new(true)), || crate::resources::now::failed(gone()));
        assert_eq!(dropped.status, 408);

        // the request is still there, the history is stopping: 503 stopping, come back later
        e.stopping();
        let stopped = writer.with_cancel(Arc::new(AtomicBool::new(false)), || crate::resources::now::failed(gone()));
        assert_eq!(stopped.status, 503);
        assert_eq!(stopped.code, "stopping");
        assert!(stopped.headers.iter().any(|(k, _)| k == http::header::RETRY_AFTER), "no Retry-After");
        drop(writer);
    }
}
