//! The server's history and web sides, wired together for `serve`: the engine (stored, checked logs into each car's
//! history, in the background) and the web server (the UI packs and `/api/v1`, on its own port).
//!
//! - **The engine** runs on a small tokio runtime of its own ([`EngineRun`]), so a restart of the server (an import
//!   switched to, a move undone or coming in) stops it for good before the data folder changes under it: the engine
//!   has no stop of its own. The judge the uploads use tells it of every checked log ([`engine::Engine::listener`]).
//! - **The web server** gets the engine as a service (`app.service::<engine::Engine>()`, and its `db::Db`), the
//!   cars it knows for the guard's car check, and the engine's live changes on its event stream ([`forward`]).
//! - **First start**: with no account yet, a one-time setup code is printed in the log and written to
//!   `SETUP-CODE.txt` in the keys folder; a new one is made when it runs out.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use vault::Vault;

/// A failure that can cross threads (the work runs off the async threads).
pub type Fail = Box<dyn std::error::Error + Send + Sync>;

/// Where the setup code is written (beside the recovery key file, in the keys folder).
pub const SETUP_FILE: &str = "SETUP-CODE.txt";
/// How long a stop waits for the engine's work under way (a log being decoded) before it lets it go.
pub const ENGINE_STOP: Duration = Duration::from_secs(5);
/// Work under way that a restart (the data folder about to change) waits for at most.
pub const ENGINE_STOP_RESTART: Duration = Duration::from_secs(60);

/// The engine and the runtime it runs on. Dropping it stops the runtime without waiting.
pub struct EngineRun {
    pub engine: engine::Engine,
    rt: Option<tokio::runtime::Runtime>,
    /// [`EngineRun::stop`] ran: its drop then waits for nothing more (a compaction pass still running was waited for
    /// within the stop's wait, and is the [`Lingering`] it answered).
    stopped: bool,
    /// (tests: the stop's thread for the runtime's end fails to start)
    #[cfg(test)]
    fail_stop_thread: bool,
}

/// Whose the data folder an engine is opened over is ([`EngineRun::open`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    /// This server's own: the engine's background work starts.
    Own,
    /// Moved away to another server (`moving::old::is_moved`): nothing writes there, so the engine is never started
    /// and nothing of its own builds a car's Now ([`engine::Engine::set_moved_away`]).
    MovedAway,
}

impl EngineRun {
    /// An engine over the db in `data` and the logs in `store`, knowing the upload tokens (`tokens`: their car names
    /// and the car each was made for tell a new car's logger from the only car's). Its background work starts unless
    /// `folder` moved away ([`Folder::MovedAway`]: nothing writes there).
    pub fn open(
        data: &Path,
        v: Arc<Vault>,
        store: ingest::Store,
        tokens: Option<Arc<ingest::Tokens>>,
        folder: Folder,
    ) -> Result<EngineRun, Fail> {
        let db = db::Db::open(data, v.clone(), db::Options::default())?;
        let mut opts = engine::Options::default();
        if let Some(tz) = std::env::var("TZ").ok().map(|s| s.trim().to_string()).filter(|s| engine::tz::is_zone(s)) {
            opts.default_time_zone = tz;
        }
        // (the cars' lanes going at once while the live path is busy: an owner's number, when a whole one above 0)
        if let Some(n) = lane_runs_of(std::env::var("SENTRY_MATE_LANE_RUNS").ok().as_deref()) {
            opts.lane_runs = n;
        }
        let workers = opts.workers;
        let engine = engine::Engine::new(db, store, opts);
        // the web side gives the way to read the imports' kept uploads once it is there, after the engine's work
        // started (a rebuild a restart cut off carries on): a repair before then waits for it, rather than take the
        // imports for none and write a damaged drives table without their rows
        engine.expect_import_replay();
        if let Some(t) = tokens {
            engine.set_tokens(t);
        }
        if folder == Folder::MovedAway {
            // (nothing of its own builds a car's Now either, nor brings a car's build up to date, which decodes days
            // and writes their records)
            engine.set_moved_away();
            return Ok(EngineRun {
                engine,
                rt: None,
                stopped: false,
                #[cfg(test)]
                fail_stop_thread: false,
            });
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            // (the engine's long work runs on threads of its own; these are for short reads and writes. Room to
            // spare, so a burst of them waits a little rather than for a thread held by one waiting on it: idle
            // threads end after a while)
            .max_blocking_threads(workers + 4 + 32)
            .thread_name("engine")
            .enable_all()
            .build()?;
        {
            let _in = rt.enter();
            engine.start()?;
            // the long periods' day parts, worked out in the background once the logs waiting are decoded
            engine.warm(None);
            // what is no longer written is packed when the server is idle (docs/plans/storage.md)
            engine.compact_automatically();
            // old CAN logs trimmed to the messages known, once an admin turned that on
            engine.trim_automatically();
            // `sentry-mate gps-layout` beside the server asks for its fit through the data folder
            rt.spawn(engine::gps_fit::watch_requests(engine.clone(), data.to_path_buf(), v));
        }
        Ok(EngineRun {
            engine,
            rt: Some(rt),
            stopped: false,
            #[cfg(test)]
            fail_stop_thread: false,
        })
    }

    /// Starts the stop's thread for the runtime's end.
    fn spawn_stop_thread(&self, f: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
        #[cfg(test)]
        if self.fail_stop_thread {
            return Err(std::io::Error::other("no thread (test)"));
        }
        std::thread::Builder::new().name("engine-stop".into()).spawn(f).map(drop)
    }

    /// A stop's first step, taken while the web port still answers and the engine's changes still reach its live
    /// stream ([`forward`]): the engine is told it is stopping ([`engine::Engine::stopping`]: the live fast path takes
    /// and merges no new data, no lane takes a new log, the rest ends at its next step), and this waits at most `wait`
    /// for its threads that write (a merge or a log under way, each of which sends the car's Now it stored) to end,
    /// then for the Now sends they asked for to be made ([`engine::Engine::live_sends_end`]). So a Now stored before
    /// the stop goes out before the streams close; what was not taken or merged stays stored for the next start. The
    /// stop itself ([`EngineRun::stop`]) follows, once the web port closed. Whether all of it ended in time.
    pub async fn quiet(&self, wait: Duration) -> bool {
        let until = tokio::time::Instant::now() + wait;
        // (a compaction pass is told to end at its next unit; it holds a writer, so it is waited for with the others,
        // within `wait` only: one waiting for the write gate the server's stop paused is the stop's to wait for)
        self.engine.compact_stop_soon();
        self.engine.stopping();
        // (the writers, then the sends: [`writers_end`] waits for both)
        writers_end(&self.engine, until).await
    }

    /// Stops the background work, waiting at most `wait` in all for a log being decoded (what is left is picked up on
    /// the next start: the engine compares every car's logs with what it recorded). `Some` when the engine's own
    /// threads that write the data folder, or its runtime's work under way, still ran after `wait`: the data folder
    /// must not change (an import switched to, a move, a restart) before [`Lingering::wait`] says they ended. The
    /// wait is in short steps, so a stop left part way (a stop signal meanwhile) holds nothing for longer than one.
    pub async fn stop(&mut self, wait: Duration) -> Option<Lingering> {
        let until = tokio::time::Instant::now() + wait;
        self.stopped = true;
        // a compaction pass is told to end at its next unit, and not waited for here: it may be waiting for the write
        // gate, which the server's own stop paused. Its thread holds one of the engine's writers, so it is waited for
        // below with the others, within `wait`, and one still running then is said to linger like them (it still
        // writes the data folder: nothing may switch that folder under it)
        self.engine.compact_stop_soon();
        // a full rebuild's worker outlives the runtime: told first, so it leaves its run for the next start rather
        // than go on with a runtime that no longer answers it; the threads that write the data folder by themselves
        // (the full rebuild's worker, the pack's day readings, the long periods worked out ahead, a compaction pass)
        // outlive it too: they end at their next step, waited for before the data folder may change
        self.engine.stopping();
        let mut ended = writers_end(&self.engine, until).await;
        // the runtime's own work under way ends on a thread of its own (a wait given up holds nothing): waited for as
        // a restart always did, up to its whole wait, before the data folder may change
        let rt = self.rt.take().map(|rt| {
            let (tx, rx) = tokio::sync::watch::channel(false);
            // (the runtime is handed over through a slot, not moved into the thread's work: with no thread, that work
            // is dropped here, and a runtime dropped in an async context panics)
            let slot = Arc::new(std::sync::Mutex::new(Some(rt)));
            let theirs = slot.clone();
            let spawned = self.spawn_stop_thread(move || {
                let rt = theirs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
                if let Some(rt) = rt {
                    rt.shutdown_timeout(ENGINE_STOP_RESTART);
                }
                // (said ended once the shutdown returned, all of its work ended or not: tokio does not say whether a
                // blocking task still ran after the wait, and one that did runs on, detached. The engine's work on it
                // that writes the data folder holds a writer (the GPS fit's requests answered, compaction, the
                // decoding), waited for above and by [`Lingering::wait`]: what is said here is only the runtime's end)
                tx.send_replace(true);
            });
            if let Err(e) = spawned {
                // (no thread for it: the runtime stops without waiting, as when it is dropped)
                tracing::warn!("the history's runtime stops without waiting for its work: {e}");
                let rt = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
                if let Some(rt) = rt {
                    rt.shutdown_background();
                }
                return None;
            }
            Some(rx)
        });
        let mut rt = rt.flatten();
        if let Some(rx) = rt.as_mut() {
            let left = until.saturating_duration_since(tokio::time::Instant::now()).max(RT_LOOK);
            // (a runtime thread that ended without saying so ended all the same)
            if tokio::time::timeout(left, rx.wait_for(|d| *d)).await.is_err() {
                ended = false;
            }
        }
        if ended {
            return None;
        }
        let n = self.engine.writers_running();
        if n > 0 {
            tracing::warn!("{n} of the engine's background threads still ran {wait:?} after it stopped");
        }
        Some(Lingering { engine: self.engine.clone(), rt })
    }
}

/// How long one step of a wait for the engine's writers blocks a thread (a wait given up holds that thread, and so the
/// end of the process's runtime, no longer than this).
const WAIT_STEP: Duration = Duration::from_secs(1);
/// The least time a stop looks for its runtime's end (ending at once when it has nothing under way).
const RT_LOOK: Duration = Duration::from_millis(100);

/// Waits until the engine's own threads that write the data folder ended, and then the cars' Now sends under way or
/// asked for ([`engine::Engine::live_sends_end`]: a car's sending thread still makes a send asked for once the engine is
/// stopping, and it reads the car's store, so nothing may switch the data folder under it either), or `until`, in
/// steps of [`WAIT_STEP`]: whether they ended.
async fn writers_end(e: &engine::Engine, until: tokio::time::Instant) -> bool {
    loop {
        let step = until.saturating_duration_since(tokio::time::Instant::now()).min(WAIT_STEP);
        let e = e.clone();
        let ended = move || {
            // (the step's one deadline for both waits: a wait given up holds its thread no longer than a step)
            let step_until = std::time::Instant::now() + step;
            e.stop_writers_quietly(step) == 0
                && e.live_sends_end(step_until.saturating_duration_since(std::time::Instant::now()))
        };
        match tokio::task::spawn_blocking(ended).await {
            Ok(true) => return true,
            Ok(false) => {}
            // (the wait itself failed: looked at again after a while)
            Err(_) => tokio::time::sleep(step).await,
        }
        if tokio::time::Instant::now() >= until {
            return false;
        }
    }
}

/// A stopped engine whose own threads that write the data folder (or whose runtime's work under way) still ran when
/// its stop gave up waiting for them.
pub struct Lingering {
    engine: engine::Engine,
    /// The runtime's end (`true` once it ended); `None`: no runtime to wait for.
    rt: Option<tokio::sync::watch::Receiver<bool>>,
}

impl Lingering {
    /// Waits until those threads ended (each ends at its next step), saying now and then that `what` waits for them:
    /// nothing may change the data folder while one of them may still write it. It waits in steps of [`WAIT_STEP`]:
    /// given up (a stop signal meanwhile), it holds no thread for longer than one.
    pub async fn wait(mut self, what: &str) {
        let mut said = tokio::time::Instant::now();
        loop {
            let writers = writers_end(&self.engine, tokio::time::Instant::now() + WAIT_STEP).await;
            let rt = match self.rt.as_mut() {
                Some(rx) => tokio::time::timeout(WAIT_STEP, rx.wait_for(|d| *d)).await.is_ok(),
                None => true,
            };
            if writers && rt {
                return;
            }
            if said.elapsed() >= ENGINE_STOP_RESTART {
                said = tokio::time::Instant::now();
                tracing::warn!(
                    "{what}: waiting for the history's background work to end before the data folder changes"
                );
            }
        }
    }
}

impl Drop for EngineRun {
    fn drop(&mut self) {
        if self.stopped {
            // (not joined here: a pass in a long unit would hold the drop, and with it the stop's caller, past the
            // stop's wait; its thread holds a writer, so the stop waited for it and answered `Lingering` if it still
            // ran, and whatever changes the data folder next waits for that)
            self.engine.compact_stop_soon();
        } else {
            self.engine.compact_stop();
        }
        self.engine.stopping();
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

/// The cars the engine knows, for the web guard's check of every car a request names.
struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: model::CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }

    /// Every car in the fleet, read under one lock (so none is missed while the fleet changes); `None` when it could
    /// not be read (the set is not known then).
    fn all(&self) -> Option<Vec<model::CarId>> {
        self.0.car_ids().ok()
    }
}

/// Makes a new certificate in the running server (`POST /api/v1/network/certificate`): both ports serve it at once,
/// and a move code made from now on gives the new server its SHA-256.
pub struct Renewer {
    pub live: Arc<ingest::server::LiveCert>,
    pub offer: Option<Arc<moving::old::Offer>>,
    /// Paused while the pair is swapped: an export's snapshot or a command never sees half of it.
    pub gate: gate::Gate,
}

impl web::resources::certificate::CertificateMaker for Renewer {
    fn own_certificate(&self) -> bool {
        self.live.own()
    }

    fn renew(&self, names: &[String]) -> Result<String, web::resources::certificate::Refused> {
        use web::resources::certificate::Refused;
        let _pause = self.gate.pause(Duration::from_secs(60)).map_err(|e| Refused::Failed(e.to_string()))?;
        let sha = self.live.renew(names).map_err(|e| match e {
            ingest::server::RenewError::OwnCertificate => Refused::OwnCertificate,
            ingest::server::RenewError::Io(e) => Refused::Failed(e.to_string()),
        })?;
        if let Some(o) = &self.offer {
            o.set_cert_sha256(&sha);
        }
        tracing::warn!(
            "a new certificate was made from the web pages for {}: its SHA-256 is {sha}; enter it in each CAN Bridge",
            names.join(", ")
        );
        Ok(sha)
    }
}

/// The web side's state: accounts and their audit log in the data folder, the web's own files in `web/`, the setup
/// code beside the key file, the ports the server listens on (for `/network`), the move's side of the upload port
/// (`offer`: whether its uploads are paused), the cars' SMO app logs and connection
/// readings (the uploads' own instances) and their Sentry USBs' logs, and the MQTT publisher's side (for
/// [`web::resources::mqtt::spawn`]). The server settings are applied at once (the preference defaults, the tile
/// origins).
#[allow(clippy::too_many_arguments)]
pub fn web_state(
    data: &Path,
    keys: &Path,
    v: Arc<Vault>,
    engine: &engine::Engine,
    hashing: accounts::Hashing,
    network: Option<web::resources::mqtt::Network>,
    claim: web::moving::ClaimKeep,
    offer: Option<Arc<moving::old::Offer>>,
    certificates: Option<Arc<dyn web::resources::certificate::CertificateMaker>>,
    logs: Option<(Arc<ingest::AppLogs>, Arc<ingest::Links>, Arc<ingest::pi_logs::PiLogs>)>,
) -> Result<web::AppState, Fail> {
    let audit = Arc::new(accounts::Audit::open(data.join("audit"), v.clone(), accounts::system_clock())?);
    audit.on_damage(|d| {
        tracing::error!("the audit log's file {} is damaged: {}; it is kept as it is", d.file, d.why);
    });
    let moved_away = offer.as_ref().is_some_and(|o| o.is_moved());
    let options = accounts::Options { hashing, moved_away, ..accounts::Options::default() };
    let acc = Arc::new(accounts::Accounts::open(data.join("accounts"), v.clone(), audit.clone(), options)?);
    for said in acc.mended() {
        tracing::warn!("{said}");
    }
    // the Tesla API input: builds nothing that talks to the network (the start starts its pollers, none without an
    // account)
    let events = web::Events::new();
    // (the web side's own writes to the data folder, the inputs' audit entries among them: a stop of the web side
    // waits for them before the data folder may change)
    let writes = web::WebWrites::default();
    let tesla = Arc::new(web::resources::tesla::service(
        data,
        v.clone(),
        engine,
        audit.clone(),
        events.clone(),
        writes.clone(),
    ));
    // the TeslaFi input: the same, nothing connects before an admin adds a TeslaFi token
    let teslafi = Arc::new(web::resources::teslafi::service(
        data,
        v.clone(),
        engine,
        audit.clone(),
        events.clone(),
        writes.clone(),
    ));
    // the local TeslaMate: the same, nothing connects before an admin adds its settings
    let teslamate_local = Arc::new(web::resources::teslamate_local::service(
        data,
        v.clone(),
        engine,
        audit,
        events.clone(),
        writes.clone(),
    ));
    // the Wall Connectors: the same, nothing is read before an admin adds one
    let wall_connector = Arc::new(web::resources::wall_connector::service(data, v.clone()));
    // the uploaded backups of finished imports are packed by compaction: the web side knows which, the engine when
    let imports = Arc::new(web::resources::imports::Imports::new());
    engine.compact_step(imports.kept_step(&data.join("web"), v.clone()));
    let app = web::AppState::builder(acc, v, data.join("web"))
        .events(events)
        .web_writes(writes.clone())
        .service(tesla)
        .service(teslafi)
        .service(teslamate_local)
        .service(wall_connector)
        .setup_code_file(keys.join(SETUP_FILE))
        .this_build(crate::this_build())
        .cars(Arc::new(EngineCars(engine.db().clone())))
        .service(Arc::new(engine.clone()))
        .service(Arc::new(engine.db().clone()))
        .service(Arc::new(web::resources::notices::Sources {
            recovery_file: Some(keys.join(moving::import::RECOVERY_FILE)),
            key_file: Some(keys.join(vault::KEY_FILE)),
            data_dir: Some(data.to_path_buf()),
            certificate: Some(ingest::server::tls_dir(data).join("cert.pem")),
        }))
        .service(Arc::new(web::resources::mqtt::Publisher::new()))
        .service(Arc::new(web::resources::mqtt_broker::BrokerService::new()))
        .service(Arc::new(web::control::service::ServerClock(heap::clock_synced)))
        .service(imports)
        .service(Arc::new(
            web::moving::MoveSite::new(data.to_path_buf(), keys.to_path_buf(), env!("CARGO_PKG_VERSION"))
                .keeping_claim(claim)
                .counting_writes(writes),
        ));
    let app = match network {
        Some(n) => app.service(Arc::new(n)),
        None => app,
    };
    let app = match certificates {
        Some(c) => app.service(Arc::new(web::resources::certificate::Certificates(c))),
        None => app,
    };
    let app = match logs {
        Some((app_logs, link, pi_logs)) => app.service(app_logs).service(link).service(pi_logs),
        None => app,
    };
    let app = match offer {
        Some(o) => app.service(o),
        None => app,
    }
    .build()?;
    web::resources::settings::init(&app, engine).map_err(|e| e.message)?;
    // the car's Live inputs list an API input only while its integration is set up for the car (not removed, paused
    // or unmatched): the engine reads that from these services from now on
    engine.set_inputs_set_up(web::resources::fleet::inputs_set_up(&app));
    // and nothing of an old CAN log is removed while one of these moves, exports or imports data
    engine.set_trim_blocker(web::moving::trim_blocker(&app));
    // an export file a stop left is taken up (or removed, when it expired meanwhile); nothing writes after a move away
    if !web::moving::data_moved(&app) {
        web::moving::recover(&app);
    }
    Ok(app)
}

/// The web server's upkeep, every minute: the accounts' "last seen" times written and what ended forgotten, the
/// connections overview's counters and problems, and a
/// new setup code once the last one ran out while no account exists. `announced`: the start made one just now (a
/// new one at once would make it stop working).
pub fn spawn_upkeep(app: web::AppState, announced: bool) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut announced_ms: Option<u64> = announced.then(|| app.now());
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        // (the first tick is at once: the start has just done what it does)
        tick.tick().await;
        loop {
            tick.tick().await;
            let now = app.now();
            let due = announced_ms.is_none_or(|at| now.saturating_sub(at) >= accounts::SETUP_CODE_MS);
            // (it writes the overview's and the Wall Connectors' records: a writer of the history held as it runs, so a
            // stop waits for it even once this task is aborted; none once the history is stopping)
            let Ok(writer) = app.history_writer() else { continue };
            let a = app.clone();
            let r = tokio::task::spawn_blocking(move || {
                let _writer = writer;
                upkeep_once(&a, due)
            })
            .await;
            if matches!(r, Ok(true)) {
                announced_ms = Some(now);
            }
        }
    })
}

/// One round of [`spawn_upkeep`]; `due`: a new setup code may be made. `true`: one was made. Nothing on a server whose
/// data moved away (it writes nothing: the accounts' "last seen" times included).
pub fn upkeep_once(a: &web::AppState, due: bool) -> bool {
    if web::moving::data_moved(a) {
        return false;
    }
    if let Err(e) = a.accounts.maintain() {
        tracing::warn!("accounts upkeep: {e}");
    }
    // the connections overview: its counters read, its problems looked at, saved when due
    web::resources::overview::upkeep(a);
    // the Wall Connector sessions that ended: the car each was found to charge is kept
    web::resources::wall_connector::remember_cars(a);
    if due && a.accounts.needs_setup() {
        return match a.announce_setup() {
            Ok(code) => code.is_some(),
            Err(e) => {
                tracing::warn!("setup code: {}", e.message);
                false
            }
        };
    }
    false
}

/// Looks for the CAN logs the server should have but no longer does (`ingest::missing`): a while after the start, in
/// the background, then once a day. Before the first look, the failed logs judged by an older version's rules are
/// judged again (once per car key). What it finds the cars are asked for in their next ping.
pub fn spawn_missing_scan(app: web::AppState, gate: gate::Gate) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(web::resources::system::MISSING_SCAN_DELAY).await;
        // logs that failed their check under an older version's rules, judged again once
        web::resources::system::rejudge_old_logs(&app, &gate).await;
        loop {
            web::resources::system::scan_missing_logs(&app, &gate).await;
            tokio::time::sleep(Duration::from_millis(ingest::missing::SCAN_EVERY_MS)).await;
        }
    })
}

/// The CAN Bridges' last contacts and log arrivals written now (blocking). While the server runs they are saved at
/// most every [`ingest::contacts::SAVE_EVERY_MS`]: without this a stop would lose up to that much of them, and the
/// connections page would show each car's bridge that far behind until its next upload.
fn save_contacts(app: &web::AppState) {
    let Ok(e) = app.service::<engine::Engine>() else { return };
    if let Some(c) = e.contacts()
        && let Err(err) = c.save()
    {
        tracing::warn!("CAN Bridge contacts: not saved: {err}");
    }
}

/// Writes what the accounts, the connections overview and the CAN Bridges' last contacts gathered (on a stop;
/// nothing on a server whose data moved away).
pub async fn flush(app: &web::AppState) {
    flush_then(app, false).await;
}

/// [`flush`] before the data folder is opened again in this process (a restart) or replaced (an import's switch),
/// once the web side's writes under way ended: then the accounts' sessions are retired, so that a clone of this
/// start's state that outlives the next start's opening (a stream's task that hasn't noticed yet) never writes their
/// journal again, neither a change nor its drop ([`accounts::Accounts::retire`]).
pub async fn retire(app: &web::AppState) {
    flush_then(app, true).await;
}

async fn flush_then(app: &web::AppState, retire: bool) {
    let a = app.clone();
    let _ = tokio::task::spawn_blocking(move || {
        if web::moving::data_moved(&a) {
            return if retire { a.accounts.retire(false) } else { Ok(()) };
        }
        let r = a.accounts.maintain();
        web::resources::overview::flush(&a);
        save_contacts(&a);
        if retire { r.and(a.accounts.retire(true)) } else { r }
    })
    .await;
}

/// The forwarding of the engine's changes to the web server's live stream ([`forward`]). Dropped unfinished (a start
/// that failed after it began), the forwarding ends: it holds the engine, which would never let it end by itself.
pub struct Forward {
    handle: tokio::task::JoinHandle<()>,
    /// Told: what the engine sent so far is passed on, and the forwarding ends.
    finish: Arc<tokio::sync::Notify>,
    events: web::Events,
    /// (tests: the reading of the stored Nows it started, [`Forward::take_seed`])
    #[cfg(test)]
    seed: Option<std::thread::JoinHandle<usize>>,
}

impl Forward {
    /// (tests) The reading of the stored Nows this forwarding started ([`engine::Engine::seed_latest_nows`]), to wait
    /// for its end; `None` once taken, or when it did not start.
    #[cfg(test)]
    pub(crate) fn take_seed(&mut self) -> Option<std::thread::JoinHandle<usize>> {
        self.seed.take()
    }

    /// Passes on what the engine sent so far (and, fallen behind on it, each car's newest Now again), then ends;
    /// waits at most `wait` for that, and for the open streams to take it ([`web::Events::read_by_all`]): a stop's
    /// last step before the web port closes, once the engine's work that sends a car's Now ended
    /// ([`EngineRun::quiet`]). Whether all of it was passed on and taken.
    pub async fn finish(mut self, wait: Duration) -> bool {
        let until = tokio::time::Instant::now() + wait;
        self.finish.notify_one();
        let ended = tokio::time::timeout_at(until, &mut self.handle).await.is_ok();
        if !ended {
            self.handle.abort();
        }
        let left = until.saturating_duration_since(tokio::time::Instant::now());
        ended && self.events.read_by_all(left).await
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        // (ended already once finished)
        self.handle.abort();
    }
}

/// Per car, the number of the Now last passed on ([`engine::Event::Now`]'s `seq`) and the Now as sent.
type Forwarded = std::collections::HashMap<model::CarId, (u64, serde_json::Value)>;

/// Passes the engine's changes on to the web server's live stream. A `now` goes as the whole object and what
/// changed since the last one of that car passed on. Fell behind (a burst of events), it passes on again the newest
/// Now of each car newer than the last one it passed on of it ([`engine::Engine::latest_nows`]), so no car's last Now
/// is lost (rows and fleet events missed are not sent again). Once it listens, each car's stored Now is read for the
/// streams that open ([`engine::Engine::seed_latest_nows`], in the background).
pub fn forward(engine: &engine::Engine, events: web::Events) -> Forward {
    let rx = engine.subscribe();
    let seed = engine
        .seed_latest_nows()
        .inspect_err(|e| tracing::warn!("the cars' stored Nows for the live stream: not read: {e}"))
        .ok();
    // (it ends by itself: not waited for)
    #[cfg(not(test))]
    drop(seed);
    let finish = Arc::new(tokio::sync::Notify::new());
    let handle = tokio::spawn(forward_from(engine.clone(), rx, events.clone(), finish.clone()));
    Forward {
        handle,
        finish,
        events,
        #[cfg(test)]
        seed,
    }
}

/// The forwarding itself ([`forward`]); told `finish`, it passes on what was sent so far and ends.
async fn forward_from(
    engine: engine::Engine,
    mut rx: tokio::sync::broadcast::Receiver<engine::Event>,
    events: web::Events,
    finish: Arc<tokio::sync::Notify>,
) {
    let mut last = Forwarded::new();
    let mut finishing = false;
    loop {
        let got = if finishing {
            // (finishing: what was sent so far, then the end)
            match rx.try_recv() {
                Ok(e) => Ok(e),
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n))
                }
                Err(_) => return,
            }
        } else {
            // (the finish looked at first: a stream of events that never pauses never keeps it off)
            tokio::select! {
                biased;
                () = finish.notified() => {
                    finishing = true;
                    continue;
                }
                r = rx.recv() => r,
            }
        };
        let e = match got {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                tracing::debug!("live stream: {n} engine event(s) missed");
                // (counted for `/system/health`'s `engine.forward`)
                events.note_missed(n);
                // (a few at a time: the pages' streams read them as they go, not all of them on the broadcast at once,
                // where more cars than it holds would make every stream fall behind and end)
                for (i, w) in caught_up(&engine, &mut last).into_iter().enumerate() {
                    if i > 0 && i % CAUGHT_UP_STEP == 0 {
                        streams_read_on(&events).await;
                    }
                    events.publish(w);
                }
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        if let Some(w) = translate(e, &mut last) {
            events.publish(w);
        }
    }
}

/// How many Nows sent again after the forwarding fell behind go on the pages' broadcast before it lets them read.
const CAUGHT_UP_STEP: usize = 32;
/// The Nows sent again wait while the pages' broadcast holds more than this unread ([`streams_read_on`]): half of
/// what a stream may fall behind before it ends.
const CAUGHT_UP_UNREAD: usize = web::events::LAG_LIMIT / 2;
/// How long the Nows sent again wait at most, each step, for the streams to read on (a page that reads nothing never
/// holds the forwarding: its stream falls behind and ends, as it would anyway).
const CAUGHT_UP_WAIT: Duration = Duration::from_millis(500);

/// Lets the streams read: waits while the pages' broadcast holds more than [`CAUGHT_UP_UNREAD`] unread, for
/// [`CAUGHT_UP_WAIT`] at most (a stop's finish cuts it short at its own deadline, [`Forward::finish`]).
async fn streams_read_on(events: &web::Events) {
    tokio::task::yield_now().await;
    let until = tokio::time::Instant::now() + CAUGHT_UP_WAIT;
    while events.unread() > CAUGHT_UP_UNREAD && tokio::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// After the forwarding fell behind: each car's newest Now newer than the one last passed on of it (none read anew:
/// those the engine keeps), as the whole object and what changed since that one (a stream that sent another goes
/// whole: `base`).
fn caught_up(engine: &engine::Engine, last: &mut Forwarded) -> Vec<web::Event> {
    let mut out = Vec::new();
    for (car, seq, now) in engine.latest_nows().0 {
        // (0: read from the store, never sent: the streams that open get it, those open have what they had)
        if seq == 0 || last.get(&car).is_some_and(|(s, _)| *s >= seq) {
            continue;
        }
        let Ok(whole) = serde_json::to_value(&*now) else { continue };
        let (delta, base) = match last.get(&car) {
            Some((s, before)) => (delta(before, &whole).unwrap_or_else(|| serde_json::json!({})), Some(*s)),
            None => (whole.clone(), None),
        };
        last.insert(car, (seq, whole.clone()));
        out.push(web::Event::Now { car, whole: Arc::new(whole), delta: Arc::new(delta), seq, base });
    }
    out
}

/// One engine event as the web server's (`None`: nothing for the pages).
fn translate(e: engine::Event, last: &mut Forwarded) -> Option<web::Event> {
    match e {
        engine::Event::Now { car, now, seq, .. } => {
            // (passed on already, or a newer one: sent again after the forwarding fell behind)
            if seq > 0 && last.get(&car).is_some_and(|(s, _)| *s >= seq) {
                return None;
            }
            let whole = serde_json::to_value(&*now).ok()?;
            let (delta, base) = match last.get(&car) {
                Some((s, before)) => (delta(before, &whole).unwrap_or_else(|| serde_json::json!({})), Some(*s)),
                None => (whole.clone(), None),
            };
            last.insert(car, (seq, whole.clone()));
            Some(web::Event::Now { car, whole: Arc::new(whole), delta: Arc::new(delta), seq, base })
        }
        engine::Event::Rows { car, kinds, from_ms, to_ms } => {
            Some(web::Event::Rows { car, kinds: kinds.into_iter().map(str::to_string).collect(), from_ms, to_ms })
        }
        engine::Event::Fleet { car, change, name } => {
            let change = match change {
                "added" => web::FleetChange::Added,
                "removed" => web::FleetChange::Removed,
                "renamed" => web::FleetChange::Renamed,
                "inputs" => web::FleetChange::Inputs,
                "sold" => web::FleetChange::Sold,
                "config" => web::FleetChange::Config,
                _ => web::FleetChange::ListChanged,
            };
            if change == web::FleetChange::Removed {
                last.remove(&car);
            }
            Some(web::Event::Fleet { car, change, name })
        }
        // (the contract has no job event: a rebuild's end comes as `rows`)
        engine::Event::Job { .. } => None,
    }
}

/// What changed from `before` to `after`, field by field (`None`: nothing). A `{ value, at_ms }` pair, an array and
/// anything not an object go whole; a field gone is `null`.
fn delta(before: &serde_json::Value, after: &serde_json::Value) -> Option<serde_json::Value> {
    use serde_json::Value;
    if before == after {
        return None;
    }
    let (Value::Object(b), Value::Object(a)) = (before, after) else { return Some(after.clone()) };
    if a.contains_key("at_ms") && a.contains_key("value") {
        return Some(after.clone());
    }
    let mut out = serde_json::Map::new();
    for (k, av) in a {
        match b.get(k) {
            Some(bv) => {
                if let Some(d) = delta(bv, av) {
                    out.insert(k.clone(), d);
                }
            }
            None => {
                out.insert(k.clone(), av.clone());
            }
        }
    }
    for k in b.keys() {
        if !a.contains_key(k) {
            out.insert(k.clone(), Value::Null);
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// `SENTRY_MATE_LANE_RUNS` ([`engine::Options::lane_runs`]): a whole number above 0, spaces around it dropped; else
/// none (the default stands; a word that is not one is logged).
fn lane_runs_of(v: Option<&str>) -> Option<usize> {
    let v = v?.trim();
    if v.is_empty() {
        return None;
    }
    match v.parse::<usize>() {
        Ok(n) if n > 0 => Some(n),
        _ => {
            tracing::warn!("SENTRY_MATE_LANE_RUNS {v:?} is not a whole number above 0: the default is used");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn the_lanes_going_at_once_are_read_from_a_whole_number_only() {
        assert_eq!(lane_runs_of(Some(" 12 ")), Some(12));
        assert_eq!(lane_runs_of(Some("0")), None);
        assert_eq!(lane_runs_of(Some("many")), None);
        assert_eq!(lane_runs_of(Some("")), None);
        assert_eq!(lane_runs_of(None), None);
    }

    #[test]
    fn a_delta_names_only_what_changed() {
        let a = json!({ "state": "online", "speed_kph": { "value": 10.0, "at_ms": 1 }, "flags": { "sentry": false, "trunk": true }, "gone": 1 });
        let b = json!({ "state": "online", "speed_kph": { "value": 12.0, "at_ms": 2 }, "flags": { "sentry": true, "trunk": true } });
        assert_eq!(
            delta(&a, &b).unwrap(),
            json!({ "speed_kph": { "value": 12.0, "at_ms": 2 }, "flags": { "sentry": true }, "gone": null })
        );
        assert_eq!(delta(&b, &b), None);
    }

    /// A forwarding that falls behind (the engine's events kept 4 deep, 5 Nows of each of 3 cars sent before it reads
    /// any, the last of the live values alone, then one sent again) loses no car's last Now: it sends each car's
    /// newest Now again, and a page's stream, applying the deltas as the pages do, ends on it.
    #[tokio::test]
    async fn a_forwarding_that_falls_behind_loses_no_cars_last_now() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let cars: Vec<model::CarId> = (0..3)
            .map(|i| {
                let car = model::Car {
                    id: 0,
                    name: format!("Car {i}"),
                    vehicle_keys: Vec::new(),
                    preferred_key: None,
                    vin: None,
                    profile_setting: None,
                    time_zone: "UTC".into(),
                    time_zone_typed: Some(true),
                    efficiency_wh_km: None,
                    created_ms: 0,
                    inputs: Default::default(),
                };
                db.create_car(car).unwrap().id
            })
            .collect();
        let store = ingest::Store::new(data.join("can"), v);
        let e = engine::Engine::new(db, store, engine::Options { event_capacity: 4, ..engine::Options::default() });
        let events = web::Events::new();
        let mut pages = events.subscribe();
        // (one before the forwarding listens; the last round of the live values alone, then the same sent again)
        let send = |car: model::CarId, at: u64, shown_only: bool, again: bool| {
            let mut view = engine::query::now::shown_view(&e, car).unwrap();
            view.at_ms = Some(at);
            e.emit_for_tests(engine::Event::Now { car, now: Arc::new(view), shown_only, again, seq: 0 });
        };
        let rx = {
            send(cars[0], 999, false, false);
            e.subscribe()
        };
        for round in 0..5u64 {
            for car in &cars {
                send(*car, 1_000 + round, round == 4, false);
            }
        }
        send(cars[1], 1_004, false, true);
        let latest: std::collections::HashMap<model::CarId, (u64, serde_json::Value)> =
            e.latest_nows().0.into_iter().map(|(c, s, n)| (c, (s, serde_json::to_value(&*n).unwrap()))).collect();
        assert_eq!(latest.len(), cars.len());
        let task = tokio::spawn(forward_from(e.clone(), rx, events.clone(), Default::default()));
        // each car's Nows as a page's stream applies them ([`web::Event::Now`]): the whole one first, and when the
        // delta is on top of another than the one it has; else the delta merged over it
        let mut shown: std::collections::HashMap<model::CarId, (u64, serde_json::Value)> = Default::default();
        // (until each car's newest kept, or the one sent again after it, is in)
        while cars.iter().any(|c| shown.get(c).is_none_or(|(s, _)| *s < latest[c].0)) {
            let ev = tokio::time::timeout(Duration::from_secs(60), pages.recv()).await.unwrap().unwrap();
            let web::Event::Now { car, whole, delta, seq, base } = &*ev else { continue };
            let sent = shown.get(car).map(|(s, _)| *s);
            if sent.is_some_and(|s| s >= *seq) {
                continue;
            }
            let first = match (sent, base) {
                (None, _) => true,
                (Some(s), Some(b)) => s != *b,
                (Some(_), None) => false,
            };
            let mut v = if first { (**whole).clone() } else { shown[car].1.clone() };
            if !first {
                merge(&mut v, delta);
            }
            shown.insert(*car, (*seq, v));
        }
        task.abort();
        for c in &cars {
            assert_eq!(no_nulls(&shown[c].1), no_nulls(&latest[c].1), "car {c}'s last Now");
            assert_eq!(shown[c].1["at_ms"], json!(1_004), "the live values alone, the newest");
        }
        let (times, missed) = events.missed();
        assert!(times >= 1 && missed >= 1, "it fell behind: {times} {missed}");
    }

    /// A forwarding told to finish (a stop's [`Forward::finish`]) after it fell behind, before it read anything, still
    /// passes on each car's newest Now it sends again, and then ends by itself.
    #[tokio::test]
    async fn a_forwarding_told_to_finish_after_falling_behind_passes_on_each_cars_newest_now_then_ends() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let cars: Vec<model::CarId> = (0..3)
            .map(|i| {
                let car = model::Car {
                    id: 0,
                    name: format!("Car {i}"),
                    vehicle_keys: Vec::new(),
                    preferred_key: None,
                    vin: None,
                    profile_setting: None,
                    time_zone: "UTC".into(),
                    time_zone_typed: Some(true),
                    efficiency_wh_km: None,
                    created_ms: 0,
                    inputs: Default::default(),
                };
                db.create_car(car).unwrap().id
            })
            .collect();
        let store = ingest::Store::new(data.join("can"), v);
        let e = engine::Engine::new(db, store, engine::Options { event_capacity: 4, ..engine::Options::default() });
        let events = web::Events::new();
        let mut pages = events.subscribe();
        let rx = e.subscribe();
        for round in 0..5u64 {
            for car in &cars {
                let mut view = engine::query::now::shown_view(&e, *car).unwrap();
                view.at_ms = Some(2_000 + round);
                e.emit_for_tests(engine::Event::Now {
                    car: *car,
                    now: Arc::new(view),
                    shown_only: false,
                    again: false,
                    seq: 0,
                });
            }
        }
        let finish = Arc::new(tokio::sync::Notify::new());
        // (told before it runs: the finish is the first thing it sees)
        finish.notify_one();
        tokio::time::timeout(Duration::from_secs(60), forward_from(e.clone(), rx, events.clone(), finish))
            .await
            .expect("the forwarding told to finish never ended");
        let mut newest: std::collections::HashMap<model::CarId, serde_json::Value> = Default::default();
        while let Ok(ev) = pages.try_recv() {
            if let web::Event::Now { car, whole, .. } = &*ev {
                newest.insert(*car, (**whole).clone());
            }
        }
        for c in &cars {
            assert_eq!(newest.get(c).map(|n| n["at_ms"].clone()), Some(json!(2_004)), "car {c}'s newest Now");
        }
        assert!(events.missed().0 >= 1, "it fell behind");
    }

    /// A delta merged as the pages merge it (a `{ value, at_ms }` pair whole; null: none).
    fn merge(to: &mut serde_json::Value, d: &serde_json::Value) {
        match (to, d) {
            (serde_json::Value::Object(t), serde_json::Value::Object(d))
                if !(d.contains_key("value") && d.contains_key("at_ms")) =>
            {
                for (k, v) in d {
                    match t.get_mut(k) {
                        Some(x) if !v.is_null() => merge(x, v),
                        _ => {
                            t.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
            (t, d) => *t = d.clone(),
        }
    }

    /// The object with its null fields left out (none and a field gone read the same on a page).
    fn no_nulls(v: &serde_json::Value) -> serde_json::Value {
        match v {
            serde_json::Value::Object(m) => {
                m.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), no_nulls(v))).collect()
            }
            v => v.clone(),
        }
    }

    /// An engine run over a new data folder, its background work started.
    fn engine_run(dir: &Path) -> EngineRun {
        let (data, keys) = (dir.join("data"), dir.join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let store = ingest::Store::new(data.join("can"), v.clone());
        EngineRun::open(&data, v, store, None, Folder::Own).unwrap()
    }

    /// Waits until the engine's own threads that write the data folder ended (the start's warm pass among them, which
    /// may wait a moment for the start's work before it ends), so a test counts only what it holds itself.
    async fn writers_idle(run: &EngineRun) {
        for _ in 0..600 {
            if run.engine.writers_running() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(run.engine.writers_running(), 0, "the engine's own writers still ran 30 s after its start");
    }

    /// A stop waits the caller's whole wait for the engine's own threads that write the data folder (a restart's,
    /// an import's and a move's 60 s, not a few seconds), and says so when one still runs after it, until it ended.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_waits_its_whole_wait_for_the_engines_writers_and_says_when_one_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        // one writing for 7 s, past the 5 s of a plain stop: a stop of 20 s waits for it
        let mut run = engine_run(&dir.path().join("a"));
        writers_idle(&run).await;
        let held = run.engine.hold_writer().unwrap();
        let t = std::time::Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(7));
            drop(held);
        });
        assert!(run.stop(Duration::from_secs(20)).await.is_none(), "the stop gave up on a writer within its wait");
        assert!(t.elapsed() >= Duration::from_secs(6));
        assert_eq!(run.engine.writers_running(), 0);
        // one writing past the stop's wait: told of, and waited for until it ended
        let mut run = engine_run(&dir.path().join("b"));
        writers_idle(&run).await;
        let held = run.engine.hold_writer().unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let _ = rx.recv_timeout(Duration::from_secs(60));
            drop(held);
        });
        let lingering = run.stop(Duration::from_millis(200)).await.expect("a writer still ran: not told of");
        assert_eq!(run.engine.writers_running(), 1);
        let _ = tx.send(());
        tokio::time::timeout(Duration::from_secs(30), lingering.wait("test")).await.unwrap();
        assert_eq!(run.engine.writers_running(), 0);
    }

    /// A stop writes the CAN Bridges' last contacts the server had not saved yet (while it runs they are saved at most
    /// once a minute): the file read back has a bridge's newest request and its newest log's arrival.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_saves_the_bridges_last_contacts_not_saved_yet() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let tokens = Arc::new(ingest::Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap());
        let store = ingest::Store::new(data.join("can"), v.clone());
        // (no background work of the engine's, as on a server whose data moved away: only the stop's save counts)
        let run = EngineRun::open(&data, v.clone(), store, Some(tokens.clone()), Folder::MovedAway).unwrap();
        let app = web_state(
            &data,
            &keys,
            v.clone(),
            &run.engine,
            accounts::Hashing::FAST_FOR_TESTS,
            None,
            web::moving::ClaimKeep::default(),
            None,
            None,
            None,
        )
        .unwrap();
        // a made-up bridge's upload and its log, recorded just now (the next save a minute away)
        let key = "k00000000000000c7";
        let at = ingest::store::now_ms();
        let c = tokens.contacts();
        c.seen_at("made-up-token", Some(key), ingest::Call::Upload, at);
        c.log_arrived_at(key, at + 5);
        flush(&app).await;
        let file = data.join("tokens").join(ingest::contacts::FILE);
        let back = ingest::Contacts::open(file, format!("tokens/{}", ingest::contacts::FILE), v.clone());
        assert_eq!(back.key(key).map(|c| (c.at_ms, c.call)), Some((at, ingest::Call::Upload)));
        assert_eq!(back.newest_log(key), Some(at + 5));
    }

    /// A compaction step whose one unit runs until `release` says so (or 30 s), saying when it began.
    struct LongUnit {
        dir: std::path::PathBuf,
        began: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl engine::compact::Step for LongUnit {
        fn name(&self) -> &'static str {
            "long"
        }

        fn dir(&self) -> std::path::PathBuf {
            self.dir.clone()
        }

        fn pending(&self) -> u64 {
            1
        }

        fn run(&self, next: &dyn Fn() -> bool, done: &dyn Fn()) -> engine::compact::StepDone {
            let _ = self.began.lock().unwrap().send(());
            let _ = self.release.lock().unwrap().recv_timeout(Duration::from_secs(30));
            done();
            let stopped = next();
            engine::compact::StepDone { units: 1, stopped, problems: Vec::new() }
        }
    }

    /// A compaction pass in a unit that outlasts the stop's wait: the stop, and the drop of the run that follows it,
    /// end within that wait (the drop never joins the pass), saying it lingers; [`Lingering::wait`] then waits for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_during_a_long_compaction_unit_ends_within_its_wait_and_says_it_lingers() {
        let dir = tempfile::tempdir().unwrap();
        let run = engine_run(dir.path());
        writers_idle(&run).await;
        let theirs = dir.path().join("data").join("long");
        std::fs::create_dir_all(&theirs).unwrap();
        let (began_tx, began) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        run.engine.compact_step(Arc::new(LongUnit {
            dir: theirs,
            began: std::sync::Mutex::new(began_tx),
            release: std::sync::Mutex::new(release_rx),
        }));
        run.engine.compact_start(false).unwrap();
        let began = tokio::task::spawn_blocking(move || began.recv_timeout(Duration::from_secs(60))).await.unwrap();
        assert!(began.is_ok(), "the compaction step never began");
        let engine = run.engine.clone();
        let wait = Duration::from_secs(1);
        let stop = tokio::spawn(async move {
            let mut run = run;
            let t = std::time::Instant::now();
            let lingering = run.stop(wait).await;
            drop(run);
            (lingering, t.elapsed())
        });
        let (lingering, took) = tokio::time::timeout(Duration::from_secs(60), stop).await.unwrap().unwrap();
        assert!(took < wait + Duration::from_secs(1), "the stop and its drop took {took:?}");
        let lingering = lingering.expect("the pass still ran: not told of");
        assert_eq!(engine.writers_running(), 1, "the pass ended before its unit did");
        let _ = release.send(());
        tokio::time::timeout(Duration::from_secs(30), lingering.wait("test")).await.unwrap();
        assert_eq!(engine.writers_running(), 0);
    }

    /// With no thread for the runtime's end, a stop still stops the runtime (without waiting for its work) rather than
    /// drop it inside the caller's async context, which panics.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_with_no_thread_for_the_runtimes_end_stops_it_without_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let mut run = engine_run(dir.path());
        writers_idle(&run).await;
        run.fail_stop_thread = true;
        let stop = tokio::spawn(async move {
            let lingering = run.stop(Duration::from_secs(2)).await;
            (run, lingering.is_none())
        });
        let (run, ended) =
            tokio::time::timeout(Duration::from_secs(30), stop).await.unwrap().expect("the stop panicked");
        assert!(ended, "nothing still ran, yet the stop said something did");
        assert!(run.rt.is_none());
    }

    #[test]
    fn a_brick_change_goes_as_the_bricks_fields_that_changed() {
        let pack = |at: u64, v: serde_json::Value, cool: serde_json::Value| json!({ "state": "parked", "bricks": { "at_ms": at, "count": 3, "v": v, "coolest_c": cool, "warmest_c": null } });
        let cool = |c: f64, at: u64| json!({ "value": c, "at_ms": at, "sensor": 3 });
        let a = pack(1, json!([3.9, 3.91, null]), cool(24.0, 1));
        // a brick moved: the time and the voltages go (the array whole), the temperature that did not move does not
        let b = pack(2, json!([3.9, 3.912, null]), cool(24.0, 1));
        assert_eq!(delta(&a, &b).unwrap(), json!({ "bricks": { "at_ms": 2, "v": [3.9, 3.912, null] } }));
        // a temperature moved: that pair goes whole
        let c = pack(3, json!([3.9, 3.912, null]), cool(24.5, 3));
        assert_eq!(
            delta(&b, &c).unwrap(),
            json!({ "bricks": { "at_ms": 3, "coolest_c": { "value": 24.5, "at_ms": 3, "sensor": 3 } } })
        );
        // nothing moved: nothing goes
        assert_eq!(delta(&c, &c), None);
        // the first bricks go whole; bricks gone are null
        let none = json!({ "state": "parked", "bricks": null });
        assert_eq!(delta(&none, &a).unwrap(), json!({ "bricks": a["bricks"] }));
        assert_eq!(delta(&a, &none).unwrap(), json!({ "bricks": null }));
    }

    #[test]
    fn engine_events_become_the_web_servers() {
        let mut last = std::collections::HashMap::new();
        let rows = engine::Event::Rows { car: 3, kinds: vec!["drives"], from_ms: 1, to_ms: 2 };
        assert!(
            matches!(translate(rows, &mut last), Some(web::Event::Rows { car: 3, ref kinds, .. }) if kinds == &["drives"])
        );
        let fleet = engine::Event::Fleet { car: 3, change: "renamed", name: Some("Blue".into()) };
        assert!(matches!(
            translate(fleet, &mut last),
            Some(web::Event::Fleet { car: 3, change: web::FleetChange::Renamed, .. })
        ));
        let typed = engine::Event::Fleet { car: 3, change: "config", name: None };
        assert!(matches!(
            translate(typed, &mut last),
            Some(web::Event::Fleet { car: 3, change: web::FleetChange::Config, .. })
        ));
        let job = engine::Event::Job { job: 1, car: None, status: engine::JobStatus::Done, done: 1, total: 1 };
        assert!(translate(job, &mut last).is_none());
    }
}
