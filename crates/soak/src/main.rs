//! `soak`: the real Sentry Mate server run for a long time under made-up cars and every heavy action at once, to
//! find whatever makes a car's Overview stop updating.
//!
//! It starts the real `sentry-mate serve` on a fresh data folder and localhost ports, sets it up as an owner does
//! (the first admin from the setup code, the cars brought in from a made-up TeslaMate backup, each car's CAN Bridge
//! given an upload token from its own page, a local TeslaMate added with its cars matched), and gives it real data
//! before the run:
//!
//! - each car's bridge sends days of CAN logs at once (`--history-days`; `--history-cars` of them, the others and
//!   the full-rate cars a few hours), as one back from days away does: the same car and key as its live logs, its
//!   chain unbroken, each bridge from its own address and several logs at once; then it goes on with its logs as they
//!   come while the server digests the history (the run starts once it has: `settle` in the report);
//! - the second car gets years of TeslaMate history before its first CAN log (`--api-history-days`): API data only;
//! - a made-up MQTT broker on 127.0.0.1 publishes TeslaMate values for the cars all along (see `mqtt`), so their
//!   stored API data grows while full rebuilds run, as the owner's did.
//!
//! Then for the whole run:
//!
//! - each car's made-up CAN Bridge uploads a log every minute over the upload port as its minute ends (drives,
//!   charges, parking: the `synth` car's day, kept awake so it always has a log; some cars at the car's own rates,
//!   frames 10 ms to 1 s apart), from several loopback addresses as a fleet comes from many; some cars also stream
//!   live frames (`/api/can/live`: load only, it feeds the Stream Deck, not the Overview); the third car's CAN
//!   logger stops part way while its API data goes on;
//! - the chaos fires every heavy action through the HTTP API at random, overlapping (see `chaos`): imports of data
//!   ending now, and inside a full rebuild under way a pause, a resume, "tonight", a cancel or a restart; and the
//!   server is restarted now and then (SIGTERM or SIGKILL);
//! - the watcher reads the live stream (`/api/v1/events`) as the Overview page does: a log is shown once its car's
//!   Now has a value read from the car (SMO) at its newest sample. A log not shown within the threshold of its due
//!   time (when the bridge sends it), whether the server is slow to take it or to show it, is a STALL: `/system/health`
//!   (what holds each car, the live stats), the car's REST Now and health, the full rebuild, the chaos running and
//!   the server's log are written to a report of its own at once;
//! - with `--return-after-mins N`, one more car comes back from days away N minutes into the run: its bridge sends
//!   its `--history-days` of logs all at once while every other car is measured, and the report says how long the
//!   server took to digest them (`returning_car`; see `returning`);
//! - headless Chromium (unless `--no-browser`) has the Overview of a few cars open and the page's drawing is measured
//!   too (see `browser`);
//! - the lists probe times the list of cars (`/api/v1/cars?limit=50`) and the attention list every 10 s from an
//!   address of its own, from the history's settle on (see `lists`): each minute's p50, p99 and max in `summary.log`;
//! - the page-load probe (unless `--no-browser`) signs in on the sign-in page of a fresh browser every minute, from an
//!   address of its own and from the history's settle on (reported apart), and times the cold load of the All cars
//!   page, a click on from there to a car's Overview, and the cold load of a car's Overview and its Drives page until
//!   each is drawn, each cold load in a fresh context with the session's cookie only (see `pageload`): each minute's
//!   p50, p99 and max in `summary.log`.
//!
//! A summary is printed every minute; `report.json` is written at the end. The exit code is 1 when a stall counts
//! (one a restart does not excuse: see `state::Stall::excused`), 3 when a check failed (a car with fewer than
//! `--coverage-pct` of its logs taken or a gap of more than 2 minutes and the threshold, a heavy action that never
//! ended well, the connections page behind a car's uploads (outside a kill's grace when that kill began after the
//! upload; a graceful restart saves the contacts as it stops and excuses nothing: see `state::overview_behind`), no
//! full rebuild working for `--min-full-rebuild-mins` (default a third of the run, at most 10), a restart longer than
//! `--restart-max-secs` or a SIGTERM that needed the kill, an exception in a watched page, a run that began before the
//! server digested the history (a note instead when `--settle-mins` is under its default and the digest time), a read
//! of the lists probe over 2 s, unanswered or failed outside a restart's window or a host freeze, a cold page load
//! over `--max-page-load-ms`, failed or timed out outside one, no page load or no page draw measured at all), 2 when
//! the run itself failed (its setup: `report.json` then holds `setup_failed`, the reason; only a `--out` that is not
//! empty gets no report, as it is another run's), 0 otherwise. Run it through `run-soak.sh` (beside `Cargo.toml`) to
//! keep its output in a file and still exit with its code. The same `--seed` makes the same cars, logs and chaos
//! choices (the timing is the machine's), so a stall can be played again.
//!
//! Everything is made up: the cars, VINs, keys, positions (open sea) and accounts.

mod browser;
mod chaos;
mod cpu;
mod feed;
mod http;
mod lists;
mod live;
mod mqtt;
mod pageload;
mod relay;
mod returning;
mod server;
mod setup;
mod state;
mod util;
mod watch;

use clap::Parser;
use serde_json::{Value, json};
use state::{S, with};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, watch as tw};
use util::{Res, Rng, now_ms, quantile, utc};

#[derive(Parser, Debug, Clone)]
#[command(
    name = "soak",
    about = "Runs the real server under made-up cars and chaos, and reports any car whose Overview stops updating"
)]
struct Opts {
    /// The `sentry-mate` binary (default: beside this one).
    #[arg(long)]
    bin: Option<PathBuf>,
    /// Made-up cars uploading logs (each measured).
    #[arg(long, default_value_t = 16)]
    cars: u32,
    /// Of them, how many also stream live frames (default: a quarter, at most 8): load beside the logs (the live view
    /// feeds the Stream Deck, not the Overview, so it is not measured).
    #[arg(long)]
    live_cars: Option<u32>,
    /// Of them, how many send frames at the car's own rates (10 ms to 1 s apart) rather than at most once a second
    /// (default: one in 8, at least one; the last cars).
    #[arg(long)]
    full_rate_cars: Option<u32>,
    #[arg(long, default_value_t = 120)]
    minutes: u64,
    /// A car's log not on its Overview this long after it was due is a stall.
    #[arg(long, default_value_t = 5.0)]
    threshold_secs: f64,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Where the data, logs and reports go (made fresh; default `soak-<seed>-<time>` here).
    #[arg(long)]
    out: Option<PathBuf>,
    /// Days of CAN logs each car's bridge sends before the run (a log a minute, ending at the run's start).
    #[arg(long, default_value_t = 7.0)]
    history_days: f64,
    /// Of the cars, how many send `--history-days` (the first ones; default: all): one back from days away. The
    /// others send `--other-history-hours`. The server decodes a history at its own pace (the report's
    /// `settle.decoded_per_s`) and the run starts once it has, so this sizes the setup.
    #[arg(long)]
    history_cars: Option<u32>,
    /// One more car comes back from days away this many minutes into the measured run: its bridge holds back
    /// `--history-days` of logs and sends them all at once while every other car is measured. The report says how
    /// long the server took to digest them (`returning_car`); its own logs are measured once they are sent. Without
    /// this no car comes back in the run.
    #[arg(long)]
    return_after_mins: Option<u64>,
    /// Hours of CAN logs the cars past `--history-cars` send before the run.
    #[arg(long, default_value_t = 2.0)]
    other_history_hours: f64,
    /// Hours of CAN logs the full-rate cars send before the run (their logs are large).
    #[arg(long, default_value_t = 2.0)]
    full_rate_history_hours: f64,
    /// Days of TeslaMate history the second car gets before its first CAN log (API data only; 0: none).
    #[arg(long, default_value_t = 730)]
    api_history_days: u32,
    /// The third car's CAN logger stops this long into the run while its API data goes on (default: a third of the
    /// run; 0: never).
    #[arg(long)]
    logger_stops_after_mins: Option<u64>,
    /// After the history, wait at most this long for the server to have nothing queued before the run starts. The
    /// history still queued then fails the run, unless this is under the default and under the time the server's
    /// pace says the history takes (a short leg's settle): then it is a note, and the early minutes say they are
    /// measured with the backlog.
    #[arg(long, default_value_t = SETTLE_MINS)]
    settle_mins: u64,
    /// TeslaMate cars on the made-up broker, matched to the first cars (default: every car, at most 32, the most
    /// the local TeslaMate input takes).
    #[arg(long)]
    teslamate_cars: Option<u32>,
    #[arg(long)]
    no_teslamate: bool,
    /// The mean time between two chaos actions.
    #[arg(long, default_value_t = 8.0)]
    chaos_every_secs: f64,
    #[arg(long)]
    no_chaos: bool,
    /// The mean time between two server restarts.
    #[arg(long, default_value_t = 15.0)]
    restart_every_mins: f64,
    #[arg(long)]
    no_restarts: bool,
    /// A stall that ended within this long after the server listened again from a restart it overlapped is excused.
    #[arg(long, default_value_t = 90)]
    restart_grace_secs: u64,
    /// A restart longer than this from its start until the server listens again (or a graceful stop that needed the
    /// kill, the run's last stop included) fails the run (exit 3) and excuses no stall it overlapped.
    #[arg(long, default_value_t = 90)]
    restart_max_secs: u64,
    /// The run fails (exit 3) unless a full rebuild was working (running, not paused or put off) at least this long
    /// (default: a third of `--minutes`, at most 10).
    #[arg(long)]
    min_full_rebuild_mins: Option<f64>,
    /// The run fails (exit 3) when a car's logs taken are fewer than this share of its minutes.
    #[arg(long, default_value_t = 90.0)]
    coverage_pct: f64,
    /// Days of made-up TeslaMate history an import brings into a car (ending now).
    #[arg(long, default_value_t = 730)]
    import_days: u32,
    /// Months of made-up TeslaFi data an import brings into a car (ending now).
    #[arg(long, default_value_t = 24)]
    teslafi_months: u32,
    /// Hours of logs in a made-up CAN export (ending now).
    #[arg(long, default_value_t = 6)]
    can_export_hours: u64,
    /// Days of history in the TeslaMate backup that makes the cars.
    #[arg(long, default_value_t = 2)]
    setup_import_days: u32,
    /// Spare CAN Bridges (keys no car has; the chaos assigns, moves and takes them away).
    #[arg(long, default_value_t = 3)]
    spare_keys: u32,
    /// The web requests a second at most (the server allows 1200 a minute per address).
    #[arg(long, default_value_t = 8.0)]
    web_rate: f64,
    /// Watch the Overview of some cars in headless Chromium too: the default now (node and Playwright needed; the run
    /// checks for them before it starts). Kept for older command lines.
    #[arg(long, conflicts_with = "no_browser")]
    browser: bool,
    /// No headless Chromium: neither the browser watcher (`page_ms`) nor the cold page-load probe (`page_load`).
    #[arg(long)]
    no_browser: bool,
    /// Cars whose Overview the browser has open (the first ones, at any number of cars).
    #[arg(long, default_value_t = 4)]
    browser_cars: u32,
    /// A page load (or sign-in) of the page-load probe in the measured run slower than this fails the run (exit 3), as
    /// does one that failed or timed out (60 s), outside a restart's window or a host freeze (the settle's are
    /// reported apart and fail nothing).
    #[arg(long, default_value_t = 5000)]
    max_page_load_ms: u64,
    /// The server's RUST_LOG.
    #[arg(long, default_value = "info")]
    server_log: String,
    #[arg(long, default_value_t = 0)]
    upload_port: u16,
    #[arg(long, default_value_t = 0)]
    web_port: u16,
}

impl Opts {
    /// Headless Chromium runs (the browser watcher and the page-load probe): unless `--no-browser`.
    fn browsing(&self) -> bool {
        !self.no_browser
    }

    /// The least full-rebuild work the run needs: `--min-full-rebuild-mins`, else a third of the run, at most 10
    /// minutes (a 15-minute leg has the restarts and the chaos cut its rebuilds short).
    fn min_full_rebuild(&self) -> f64 {
        self.min_full_rebuild_mins.unwrap_or_else(|| (self.minutes as f64 / 3.0).min(10.0))
    }
}

/// `--settle-mins`' default: a settle this long (or longer) that left the history queued fails the run.
const SETTLE_MINS: u64 = 30;

fn main() -> ExitCode {
    let o = Opts::parse();
    let out = o.out.clone().unwrap_or_else(|| PathBuf::from(format!("soak-{}-{}", o.seed, now_ms() / 1000)));
    // (another run's folder: said, and nothing written into it)
    if out.exists() && std::fs::read_dir(&out).map(|mut d| d.next().is_some()).unwrap_or(true) {
        eprintln!("soak: {} is not empty: give a fresh --out", out.display());
        return ExitCode::from(2);
    }
    // (the bridges, the watcher and the chaos are many tasks: the threads grow with the cars)
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    let threads = (o.cars as usize / 4).clamp(4, cpus.max(4));
    let r = match tokio::runtime::Builder::new_multi_thread().worker_threads(threads).enable_all().build() {
        Ok(rt) => rt.block_on(run(o, out.clone())),
        Err(e) => Err(e.to_string()),
    };
    ExitCode::from(finish(&out, r))
}

/// The exit code of a run that gave `r`: its own when it ran to its report, else 2 with `report.json` in `out`
/// holding `setup_failed` (the reason), so a run that failed is never one without a report.
fn finish(out: &std::path::Path, r: Res<u8>) -> u8 {
    match r {
        Ok(code) => code,
        Err(e) => {
            eprintln!("soak: {e}");
            match setup_failed_report(out, &e) {
                Ok(file) => eprintln!("soak: report: {}", file.display()),
                Err(why) => eprintln!("soak: no report written: {why}"),
            }
            2
        }
    }
}

/// `report.json` of a run that failed before its report: `{ setup_failed: <reason>, exit_code: 2 }`. A report
/// already written is kept.
fn setup_failed_report(out: &std::path::Path, reason: &str) -> Res<PathBuf> {
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let file = out.join("report.json");
    let report = json!({
        "setup_failed": reason,
        "summary": { "exit_code": 2, "setup_failed": reason },
        "out": out.display().to_string(),
    });
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .map_err(|e| format!("{}: {e}", file.display()))?;
    std::io::Write::write_all(&mut f, &serde_json::to_vec_pretty(&report).unwrap_or_default())
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(file)
}

fn free_port() -> Res<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    l.local_addr().map(|a| a.port()).map_err(|e| e.to_string())
}

fn say(s: &str) {
    println!("[{}] {s}", utc(now_ms()));
}

fn minute_floor(ms: u64) -> u64 {
    ms - ms % 60_000
}

async fn run(o: Opts, out: PathBuf) -> Res<u8> {
    let bin = match &o.bin {
        Some(b) => b.clone(),
        None => std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("sentry-mate"),
    };
    if !bin.exists() {
        return Err(format!("no server binary at {} (build it: cargo build -p sentry-mate; or --bin)", bin.display()));
    }
    if let Some(m) = o.return_after_mins
        && (m == 0 || m >= o.minutes)
    {
        return Err(format!("--return-after-mins {m} must be at least 1 and under --minutes {}", o.minutes));
    }
    let made = out.join("made-up");
    let stall_dir = out.join("stalls");
    for d in [&out, &made, &stall_dir] {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    // (without node and Playwright the browser would measure nothing: said now, not as an empty `page_ms` after hours)
    if o.browsing() {
        browser::check(&out).await.map_err(|e| format!("{e} (or run with --no-browser)"))?;
    }
    state::STALL_MS.store((o.threshold_secs * 1000.0) as u64, Ordering::Relaxed);
    let (up_port, web_port) = (
        if o.upload_port == 0 { free_port()? } else { o.upload_port },
        if o.web_port == 0 { free_port()? } else { o.web_port },
    );
    let mut rng = Rng::new(o.seed);
    say(&format!(
        "out {} | server {} | ports {up_port} (uploads) {web_port} (web) | seed {}",
        out.display(),
        bin.display(),
        o.seed
    ));

    // (the server's process name, for the CPU meter: the soak's other children are its browsers)
    let server_comm = bin.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut srv = server::Server::new(bin, &out.join("server"), up_port, web_port, &o.server_log);
    let first_start_ms = now_ms();
    srv.start()?;
    let took = srv.wait_ready(Duration::from_secs(300)).await?;
    say(&format!("server listening after {:.1} s", took.as_secs_f64()));
    let server_log = srv.log.clone();
    let server = Arc::new(AsyncMutex::new(srv));
    let keys_dir = server.lock().await.keys.clone();

    let (tls, pin) = http::client()?;
    // a made-up admin of this throwaway server
    let (name, password) = ("soak-admin", "made-up soak password harbour lantern 4471");
    let web = Arc::new(http::Web::new(tls.clone(), web_port, name, password, o.web_rate));
    let (stop_tx, stop) = tw::channel(false);
    let mut stop_setup = stop.clone();
    setup::first_admin(&web, &keys_dir).await?;
    say("first admin set up with the setup code");
    // the stall captures' own client: unpaced, from its own address (its own request budget), its own session; each
    // capture slot's reads use that session from an address of the slot's own (127.0.0.10 on: the server allows 32
    // connections per address)
    let capture_web =
        Arc::new(http::Web::new(tls.clone(), web_port, name, password, 1000.0).with_source([127, 0, 0, 2].into()));
    capture_web.sign_in().await?;

    let s: S = state::shared();
    with(&s, |sh| {
        sh.server_started_ms = first_start_ms;
        sh.rules = state::Rules {
            grace_ms: o.restart_grace_secs * 1000,
            threshold_ms: (o.threshold_secs * 1000.0) as u64,
            restart_max_ms: o.restart_max_secs * 1000,
        }
    });
    // (an address for each car, the spare bridges' and the car that comes back in the run)
    let pool = feed::Pool::new(&tls, up_port, o.cars as usize + 2);

    // the cars, from a made-up TeslaMate backup (each a new car), then each car's own upload token (and the car that
    // comes back from days away in the run, one more)
    let t0 = now_ms();
    let extra = u32::from(o.return_after_mins.is_some());
    let mut cars = setup::make_cars(&web, &made, o.seed, o.cars + extra, o.setup_import_days, &mut stop_setup).await?;
    let returning_car = if extra == 1 { cars.get(o.cars as usize).cloned() } else { None };
    cars.truncate(o.cars as usize);
    say(&format!(
        "{} cars made by importing a made-up TeslaMate backup in {:.1} s: {}",
        cars.len(),
        (now_ms() - t0) as f64 / 1000.0,
        cars.join(" ")
    ));
    let mut tasks = tokio::task::JoinSet::new();

    // the made-up local TeslaMate: its broker, its values, its cars matched to ours
    let n_tm = if o.no_teslamate { 0 } else { o.teslamate_cars.unwrap_or(32).min(32).min(cars.len() as u32) };
    if n_tm > 0 {
        let broker = mqtt::Broker::start(s.clone()).await?;
        tasks.spawn(mqtt::feed(broker.clone(), n_tm, s.clone(), rng.fork(3), stop.clone()));
        let added = mqtt::add(&web, broker.port, &cars[..n_tm as usize], &mut stop_setup).await?;
        say(&format!(
            "local TeslaMate added (a made-up broker on 127.0.0.1:{}), {n_tm} of its cars matched to ours ({} of at \
             most {} tries; {})",
            broker.port,
            added.put_tries,
            mqtt::PUT_TRIES,
            if added.settled {
                "its listing held still with every car named first"
            } else {
                "its listing still moving after 120 s"
            }
        ));
        with(&s, |sh| *sh.mqtt.entry("match_put_tries".into()).or_default() += u64::from(added.put_tries));
    }

    // the bridges: each car's scenario from its history's start, its history sent now
    let n = cars.len();
    let n_full = o.full_rate_cars.unwrap_or((o.cars / 8).max(1)).min(n as u32) as usize;
    let n_live = o.live_cars.unwrap_or((o.cars / 4).min(8)).min(n as u32) as usize;
    let history_until = now_ms();
    let run_days = (o.minutes * 60_000 + 4 * 3_600_000).div_ceil(86_400_000) as u32;
    let mut bridges = Vec::new();
    let mut own_keys = Vec::new();
    let mut api_car_history_start = None;
    for (i, car) in cars.iter().enumerate() {
        let token = setup::car_token(&web, car).await?;
        let full = i >= n - n_full;
        let long = !full && (i as u32) < o.history_cars.unwrap_or(o.cars);
        let back_ms = if full {
            o.full_rate_history_hours * 3_600_000.0
        } else if long {
            o.history_days * 86_400_000.0
        } else {
            o.other_history_hours * 3_600_000.0
        } as u64;
        let start = minute_floor(history_until.saturating_sub(back_ms.max(60_000)));
        let days = (back_ms.div_ceil(86_400_000) as u32) + run_days + 1;
        let sc = feed::scenario(o.seed, i as u32 + 1, start, days, full);
        let key = sc.vehicle_key();
        own_keys.push(key.clone());
        let mut role = Vec::new();
        if full {
            role.push("full rate");
        }
        if long && o.history_cars.is_some() {
            role.push("back from days away");
        }
        if i == 1 && o.api_history_days > 0 {
            role.push("years of API data before its CAN");
            api_car_history_start = Some(start);
        }
        let stops_after = o.logger_stops_after_mins.unwrap_or(o.minutes / 3);
        let stops_after_ms = (i == 2 && stops_after > 0).then_some(stops_after * 60_000);
        if stops_after_ms.is_some() {
            role.push("CAN logger stops");
        }
        with(&s, |sh| {
            sh.cars.insert(
                car.clone(),
                state::CarTrack { id: car.clone(), key, live: i < n_live, role, ..Default::default() },
            )
        });
        let logs = tokio::task::spawn_blocking(move || sc.logs()).await.map_err(|e| e.to_string())?;
        bridges.push(feed::Bridge {
            car: car.clone(),
            token,
            logs: Some(logs),
            first: None,
            up: pool.for_car(i),
            stops_after_ms,
        });
    }
    // the car that comes back from days away in the run: its bridge's scenario starts `--history-days` back, nothing
    // of it sent until then
    let returning = match (returning_car, o.return_after_mins) {
        (Some(car), Some(after)) => {
            let token = setup::car_token(&web, &car).await?;
            let start = minute_floor(history_until.saturating_sub((o.history_days * 86_400_000.0) as u64));
            let days = o.history_days.ceil() as u32 + run_days + 1;
            let sc = feed::scenario(o.seed, n as u32 + 1, start, days, false);
            let key = sc.vehicle_key();
            let logs = tokio::task::spawn_blocking(move || sc.logs()).await.map_err(|e| e.to_string())?;
            say(&format!(
                "{car} comes back from days away {after} min into the run: {} days of logs held back",
                o.history_days
            ));
            let bridge = feed::Bridge {
                car,
                token,
                logs: Some(logs),
                first: None,
                up: pool.for_car(n + 1),
                stops_after_ms: None,
            };
            Some(returning::Returning {
                bridge,
                key,
                after: Duration::from_secs(after * 60),
                cars: o.cars,
                digest_limit: Duration::from_secs(o.settle_mins * 60),
            })
        }
        (None, Some(_)) => return Err("the backup made no car for the one that comes back from days away".into()),
        _ => None,
    };
    let tokens: Vec<String> = bridges.iter().map(|b| b.token.clone()).collect();
    say(&format!(
        "upload tokens made on each car's page; {n_live} cars also stream live, {n_full} at the car's own rates"
    ));

    // the second car's years of API data before its first CAN log (beside the histories)
    let api_import = api_car_history_start.map(|end| {
        let (web, made, car, seed, days, stop) =
            (web.clone(), made.clone(), cars[1].clone(), o.seed, o.api_history_days, stop.clone());
        tokio::spawn(async move {
            let mut stop = stop;
            let t0 = now_ms();
            let p = setup::teslamate_dump_ending(&made, seed.wrapping_add(7_000), 1, days, end).await?;
            setup::import_into(&web, &[("made-up-teslamate-years.sql".into(), p.clone())], &car, json!({}), &mut stop)
                .await?;
            let _ = std::fs::remove_file(p);
            Ok::<_, String>(now_ms() - t0)
        })
    });
    let t0 = now_ms();
    let mut sending = tokio::task::JoinSet::new();
    for mut b in bridges {
        let (s2, mut stop2) = (s.clone(), stop.clone());
        sending.spawn(async move {
            let r = feed::history(&mut b, history_until, &s2, &mut stop2).await;
            (b, r)
        });
    }
    // (a car whose history is sent goes on at once with its logs as they come: no backlog waits for the run, and none
    // is measured until the run begins)
    let live_from = Arc::new(std::sync::atomic::AtomicU64::new(feed::NOT_YET));
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    tick.tick().await;
    while !sending.is_empty() {
        tokio::select! {
            r = sending.join_next() => {
                let Some(r) = r else { break };
                let (b, sent) = r.map_err(|e| e.to_string())?;
                sent.map_err(|e| format!("{}: its history: {e}", b.car))?;
                tasks.spawn(feed::run(b, s.clone(), stop.clone(), live_from.clone()));
            }
            _ = tick.tick() => {
                let n = with(&s, |sh| sh.history_posted);
                say(&format!("history: {n} logs sent ({:.0} a second)", n as f64 * 1000.0 / (now_ms() - t0).max(1) as f64));
            }
        }
    }
    let sent = with(&s, |sh| sh.history_posted);
    say(&format!("history: {sent} logs sent in {:.0} s", (now_ms() - t0) as f64 / 1000.0));
    if let Some(h) = api_import {
        let took = h.await.map_err(|e| e.to_string())??;
        say(&format!(
            "{}: {} days of TeslaMate history before its first CAN log imported in {:.0} s",
            cars[1],
            o.api_history_days,
            took as f64 / 1000.0
        ));
    }
    // the lists probe: the list of cars and the attention list timed every 10 s from an address of its own (its own
    // session, unpaced), from the history's settle on (a backlog of logs once left them unanswered for a minute)
    let lists_web = Arc::new(http::Web::new(tls.clone(), web_port, name, password, 1000.0).with_source(lists::SOURCE));
    tasks.spawn(lists::run(lists_web, s.clone(), out.join("summary.log"), stop.clone()));
    // the page-load probe: a fresh browser signs in and opens the All cars page, a car's Overview and its Drives page
    // every minute from an address of its own, from the history's settle on (the owner found pages slow to open)
    if o.browsing() {
        let probe = pageload::Probe {
            name: name.into(),
            password: password.into(),
            server_port: web_port,
            cars: cars.clone(),
            dir: out.clone(),
            summary: out.join("summary.log"),
            max_ms: o.max_page_load_ms,
            live_from: live_from.clone(),
        };
        tasks.spawn(pageload::run(probe, s.clone(), stop.clone()));
    }
    let settle = settle(&capture_web, &s, Duration::from_secs(o.settle_mins * 60), o.cars, "the history").await;
    let settle_check = settle_check(&settle, o.settle_mins);
    match &settle_check {
        SettleCheck::Settled => {}
        SettleCheck::Backlog(note) => {
            say(&format!("{note}: starting all the same"));
            with(&s, |sh| sh.note(note.clone()));
        }
        SettleCheck::Failed(_) => say("starting all the same, and the run fails its checks"),
    }
    // (a short settle's backlog: each minute says how much of the history is still queued, until none is)
    let mut backlog = matches!(settle_check, SettleCheck::Backlog(_));
    let (mut backlog_cleared_minute, mut backlog_minutes) = (None, Vec::new());

    let live_from_ms = now_ms();
    live_from.store(live_from_ms, std::sync::atomic::Ordering::Relaxed);
    if let Some(r) = returning {
        // (its own clock: it counts from when the car's backlog is sent)
        tasks.spawn(returning::run(r, capture_web.clone(), s.clone(), stop.clone()));
    }
    tasks.spawn(watch::events(web.clone(), s.clone(), stop.clone()));
    tasks.spawn(watch::overview(web.clone(), s.clone(), stop.clone()));
    tasks.spawn(watch::full_rebuild(web.clone(), s.clone(), stop.clone()));
    let cap =
        Arc::new(watch::Capture { web: capture_web.clone(), s: s.clone(), log: server_log, dir: stall_dir.clone() });
    tasks.spawn(watch::stalls(cap, stop.clone()));
    if o.browsing() {
        let watched: Vec<String> = cars.iter().take(o.browser_cars as usize).cloned().collect();
        tasks.spawn(browser::run(web.clone(), web_port, watched, out.clone(), s.clone(), stop.clone()));
    }
    for (car, token) in cars.iter().zip(&tokens).take(n_live) {
        let r = web
            .send(
                "PATCH",
                &format!("/api/v1/integrations/live-links/{car}"),
                json!({ "stream": true, "confirm_password": web.password() }),
            )
            .await?;
        if !r.ok() {
            say(&format!("{car}: live stream not turned on: {} {}", r.status, r.short()));
        } else {
            tasks.spawn(live::run(token.clone(), tls.clone(), up_port, s.clone(), stop.clone()));
        }
    }

    // spare bridges: tokens for a new car, a few hours of yesterday's logs; their keys wait for a car
    let mut spares = tokio::task::JoinSet::new();
    for k in 0..o.spare_keys {
        let token = setup::new_car_token(&web).await?;
        let st = now_ms().saturating_sub(86_400_000);
        spares.spawn(feed::spare_key(
            o.seed,
            10_000 + k,
            minute_floor(st),
            2,
            token,
            pool.for_car(n),
            s.clone(),
            stop.clone(),
        ));
    }
    let mut spare_keys = Vec::new();
    while let Some(r) = spares.join_next().await {
        spare_keys.push(r.map_err(|e| e.to_string())??);
    }
    spare_keys.sort();
    if !spare_keys.is_empty() {
        let keys = setup::can_keys(&web).await.unwrap_or_default();
        let waiting = keys.iter().filter(|(k, c)| spare_keys.contains(k) && c.is_none()).count();
        say(&format!("{} spare bridge keys uploaded ({waiting} waiting for a car)", spare_keys.len()));
    }

    let restart_now = Arc::new(tokio::sync::Notify::new());
    if !o.no_chaos {
        let c = Arc::new(chaos::Chaos {
            web: web.clone(),
            s: s.clone(),
            cars: cars.clone(),
            own_keys,
            spare_keys,
            dir: made.clone(),
            seed: o.seed,
            import_days: o.import_days,
            teslafi_months: o.teslafi_months,
            can_hours: o.can_export_hours,
            mean: Duration::from_secs_f64(o.chaos_every_secs.max(0.2)),
            uploaders: (0..n).map(|i| pool.for_car(i)).collect(),
            import_busy: AsyncMutex::new(()),
            can_exports: std::sync::atomic::AtomicU32::new(0),
            import_seq: std::sync::atomic::AtomicU64::new(0),
            restart_now: (!o.no_restarts).then(|| restart_now.clone()),
            follow_limit: Duration::from_secs(o.minutes * 60 + 600),
        });
        tasks.spawn(chaos::run(c, rng.fork(1), stop.clone()));
    }
    if !o.no_restarts {
        tasks.spawn(chaos::restarts(
            server.clone(),
            s.clone(),
            Some(Duration::from_secs_f64(o.restart_every_mins.max(0.5) * 60.0)),
            restart_now.clone(),
            rng.fork(2),
            stop.clone(),
        ));
    }
    with(&s, |sh| sh.last_up_ms = now_ms());
    // the soak's own CPU and its browsers', beside each minute's latency (the bench shares the machine)
    let meter = Arc::new(std::sync::Mutex::new(cpu::Meter::new(std::process::id(), &server_comm)));
    tasks.spawn(cpu::run(meter.clone(), stop.clone()));
    say(&format!("running for {} min, stall threshold {:.1} s", o.minutes, o.threshold_secs));

    // the minutes: a summary each, until the duration is over (or Ctrl-C)
    // (each minute from the run's start, not from when the last one's line was done: a slow backlog read or a busy
    // bench does not stretch the minutes)
    let t0 = tokio::time::Instant::now();
    let end = t0 + Duration::from_secs(o.minutes * 60);
    let mut minute = 0u64;
    let mut summary = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out.join("summary.log"))
        .map_err(|e| e.to_string())?;
    let interrupted = loop {
        let next = minute_due(t0, minute, end);
        tokio::select! {
            _ = tokio::time::sleep_until(next) => {}
            _ = tokio::signal::ctrl_c() => break true,
        }
        minute += 1;
        let backlog_words = if backlog {
            let queued = queued_now(&capture_web).await;
            if queued.is_some_and(|q| q <= u64::from(o.cars / 16)) {
                backlog = false;
                backlog_cleared_minute = Some(minute);
            }
            backlog_minutes.push(json!({ "minute": minute, "queued": queued }));
            Some(backlog_words(queued))
        } else {
            None
        };
        let used = util::lk(&meter).take();
        let line = minute_line(&s, &web, minute, used, backlog_words.as_deref());
        say(&line);
        let _ = std::io::Write::write_all(&mut summary, format!("{} {line}\n", utc(now_ms())).as_bytes());
        // the server gone for good (a restart that did not come back) ends the run
        let gone = {
            let busy = with(&s, |sh| sh.down_since.is_some());
            if busy { None } else { server.lock().await.exited() }
        };
        if let Some(why) = gone {
            say(&format!("the server is not running ({why}): ending the run"));
            break false;
        }
        if tokio::time::Instant::now() >= end {
            break false;
        }
    };
    if interrupted {
        say("interrupted: stopping");
    }
    let end_ms = now_ms();
    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(120), async { while tasks.join_next().await.is_some() {} }).await;
    tasks.abort_all();
    // (a restart still under way was cut short with its task: it is recorded, as a failure of its own)
    with(&s, |sh| sh.abandon_restart(now_ms()));
    let (stop_took, stop_needed_kill) = server.lock().await.stop(false).await;
    say(&format!(
        "server stopped in {:.1} s{}",
        stop_took.as_secs_f64(),
        if stop_needed_kill { " (SIGTERM did not stop it: killed)" } else { "" }
    ));

    let run = Run {
        live_from_ms,
        end_ms,
        chaos: !o.no_chaos,
        final_stop_ms: stop_took.as_millis() as u64,
        final_stop_needed_kill: stop_needed_kill,
        settle: Settle { backlog_cleared_minute, backlog_minutes, ..settle },
    };
    let (report, code) = final_report(&s, &web, &o, &out, pin.fingerprint(), &cars, &run);
    let file = out.join("report.json");
    std::fs::write(&file, serde_json::to_vec_pretty(&report).unwrap_or_default()).map_err(|e| e.to_string())?;
    say(&format!("report: {}", file.display()));
    println!("{}", serde_json::to_string_pretty(&report["summary"]).unwrap_or_default());
    println!("{}", serde_json::to_string_pretty(&report["checks"]).unwrap_or_default());
    Ok(code)
}

/// How the history settled before the run.
#[derive(Debug, Clone, Default)]
struct Settle {
    settled: bool,
    took_ms: u64,
    /// The engine's queue at the last look.
    queued: Value,
    /// Logs the engine decoded while waiting, and how many a second.
    decoded: u64,
    decoded_per_s: f64,
    /// The server process its last `/system/health` came from ([`state::Shared::server_label`]).
    server: Value,
    /// A short settle's backlog ([`SettleCheck::Backlog`]): the measured minute whose look found the history digested,
    /// and each minute's look (`{ minute, queued }`, `queued` null when not read).
    backlog_cleared_minute: Option<u64>,
    backlog_minutes: Vec<Value>,
}

/// When measured minute `done + 1` ends: `done + 1` minutes after the run's start `t0`, at most at its `end`.
fn minute_due(t0: tokio::time::Instant, done: u64, end: tokio::time::Instant) -> tokio::time::Instant {
    (t0 + Duration::from_secs(60 * (done + 1))).min(end)
}

/// About how long the server takes to digest the history in all (ms): the time the settle waited and what was still
/// queued then at the pace it decoded meanwhile. None when it decoded nothing (not known).
fn expected_digest_ms(st: &Settle) -> Option<u64> {
    if st.settled {
        return Some(st.took_ms);
    }
    (st.decoded_per_s > 0.0)
        .then(|| st.took_ms + (queued_total(&st.queued) as f64 * 1000.0 / st.decoded_per_s).round() as u64)
}

/// How the settle before the run is judged.
#[derive(Debug, Clone, PartialEq)]
enum SettleCheck {
    Settled,
    /// The history still queued after a settle shorter than the default: a note, not a failure. The run's early
    /// minutes are measured with the backlog. (A settle that did not settle waited its whole limit, so the digest time
    /// the server's pace gives, [`expected_digest_ms`], is always over it: the note says it, it decides nothing.)
    Backlog(String),
    /// The history still queued after a settle of the default or longer: a failure of the run.
    Failed(String),
}

fn settle_check(st: &Settle, settle_mins: u64) -> SettleCheck {
    if st.settled {
        return SettleCheck::Settled;
    }
    let expected = expected_digest_ms(st);
    let queued = queued_total(&st.queued);
    if settle_mins < SETTLE_MINS {
        let pace = match expected {
            Some(e) => format!("about {:.0} s to digest it all at its pace", e as f64 / 1000.0),
            None => "nothing decoded yet: its digest time is not known".to_string(),
        };
        return SettleCheck::Backlog(format!(
            "history still queued after {:.0} s ({queued} queued, {:.1} logs decoded a second, {pace}): --settle-mins \
             {settle_mins} is under the expected digest time, so the early minutes are measured with a backlog (their \
             lines say `history backlog`)",
            st.took_ms as f64 / 1000.0,
            st.decoded_per_s
        ));
    }
    SettleCheck::Failed(format!(
        "the run began before the server digested the history: {queued} still queued after {:.0} s ({:.1} logs \
         decoded a second); its stalls may be the history's",
        st.took_ms as f64 / 1000.0,
        st.decoded_per_s
    ))
}

/// The engine's queue in all now (`/system/health`), None when not read.
async fn queued_now(web: &http::Web) -> Option<u64> {
    match tokio::time::timeout(Duration::from_secs(10), web.get("/api/v1/system/health")).await {
        Ok(Ok(r)) if r.ok() => Some(queued_total(&r.json()["engine"]["queued"])),
        _ => None,
    }
}

/// A measured minute's words of the history's backlog still queued (a short settle's).
fn backlog_words(queued: Option<u64>) -> String {
    match queued {
        Some(q) => format!("history backlog {q} queued"),
        None => "history backlog (queue not read)".to_string(),
    }
}

/// The engine's queue in all (`engine.queued`, a number or one per kind).
fn queued_total(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::Object(m) => m.values().filter_map(Value::as_u64).sum(),
        _ => 0,
    }
}

/// Waits (at most `limit`) for the server to have nothing queued twice in a row: the history digested. The cars
/// send their logs as they come meanwhile, so a queue of a log per 16 cars is taken as nothing (their newest logs).
/// `what` is what was sent (it says so in the log). Each look's line names the server process it read (its uptime and
/// the restarts before it).
async fn settle(web: &http::Web, s: &S, limit: Duration, cars: u32, what: &str) -> Settle {
    let t0 = tokio::time::Instant::now();
    let idle_at = u64::from(cars / 16);
    let mut quiet = 0;
    let mut out = Settle::default();
    let mut first_decoded = None;
    let mut said = tokio::time::Instant::now();
    loop {
        if let Ok(r) = web.get("/api/v1/system/health").await
            && r.ok()
        {
            let j = r.json();
            out.queued = j["engine"]["queued"].clone();
            let (server, server_words) = with(s, |sh| (sh.server_label(now_ms(), &j), sh.server_words(now_ms())));
            out.server = server;
            let decoded = j["engine"]["logs_decoded"].as_u64().unwrap_or(0);
            let first = *first_decoded.get_or_insert(decoded);
            out.decoded = decoded.saturating_sub(first);
            out.decoded_per_s = out.decoded as f64 / t0.elapsed().as_secs_f64().max(1.0);
            quiet = if queued_total(&out.queued) <= idle_at { quiet + 1 } else { 0 };
            if said.elapsed() >= Duration::from_secs(60) {
                said = tokio::time::Instant::now();
                // (what the engine works on: its holds of the cars)
                let now = now_ms();
                let holds: Vec<String> = j["engine"]["holds"]["cars"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(4)
                    .map(|h| {
                        format!(
                            "{} {} {} s",
                            h["car"].as_str().unwrap_or("?"),
                            h["what"].as_str().unwrap_or("?"),
                            now.saturating_sub(h["since_ms"].as_u64().unwrap_or(now)) / 1000
                        )
                    })
                    .collect();
                say(&format!(
                    "settling ({server_words}): {} queued, {} logs decoded ({:.1} a second), {} windows rebuilt; holding: {}",
                    queued_total(&out.queued),
                    out.decoded,
                    out.decoded_per_s,
                    j["engine"]["windows_rebuilt"],
                    if holds.is_empty() { "nothing".to_string() } else { holds.join(", ") }
                ));
            }
            if quiet >= 2 {
                out.settled = true;
                break;
            }
        }
        if t0.elapsed() >= limit {
            break;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    out.took_ms = t0.elapsed().as_millis() as u64;
    if out.settled {
        say(&format!(
            "the server digested {what} in {:.0} s more ({} logs, {:.1} a second)",
            out.took_ms as f64 / 1000.0,
            out.decoded,
            out.decoded_per_s
        ));
    } else {
        say(&format!(
            "the server still had {} queued after {} s ({} logs decoded meanwhile, {:.1} a second)",
            queued_total(&out.queued),
            limit.as_secs(),
            out.decoded,
            out.decoded_per_s,
        ));
    }
    out
}

/// A measured minute's line: its latency and the run's state, the CPU the soak and its browsers used in it (`used`,
/// kept for `report.json`'s `cpu_minutes` beside the minute's latency), and a short settle's backlog (`backlog`).
fn minute_line(s: &S, web: &http::Web, minute: u64, used: cpu::Minute, backlog: Option<&str>) -> String {
    with(s, |sh| {
        let mut m = std::mem::take(&mut sh.lat_minute);
        let (p50, p99) = (quantile(&mut m, 0.5), quantile(&mut m, 0.99));
        sh.cpu_minutes.push(json!({ "minute": minute, "soak_cpu_pct": used.soak_pct,
                                    "browsers_cpu_pct": used.browsers_pct, "browser_processes": used.browsers,
                                    "shown": m.len(), "shown_p50_ms": p50, "shown_p99_ms": p99 }));
        let cpu = format!(
            "cpu soak {:.1} % browsers {:.1} % ({} processes)",
            used.soak_pct, used.browsers_pct, used.browsers
        );
        let backlog = backlog.map(|b| format!(", {b}")).unwrap_or_default();
        let posted = std::mem::take(&mut sh.posted_minute);
        let open = sh.stalls.iter().filter(|x| x.ended_ms.is_none()).count();
        let counted = sh.stalls.iter().filter(|x| x.counted(&sh.restarts, &sh.freezes, &sh.rules)).count();
        let waiting: usize = sh.cars.values().map(|t| t.marks.len()).sum();
        let ok: u64 = sh.actions.values().map(|a| a.ok).sum();
        let failed: u64 = sh.actions.values().map(|a| a.failed).sum();
        let mut up = sh.upload_lat_all.clone();
        // (the stream's delivery alone: from the server's send of each `now` to its arrival)
        let delivery = sh.delivery_minute_done(minute);
        format!(
            "min {minute}: taken {posted} (total {}), shown {} p50 {p50} ms p99 {p99} ms max {} ms, {cpu}{backlog}, {delivery}, upload p99 {} ms, waiting {waiting}, stalls {} ({counted} counted, {open} open, {} late captures), full rebuild {} (working {:.1} min), chaos running {} ok {ok} failed {failed}, restarts {}, stream drops {}, mqtt {}, throttled {}",
            sh.posted,
            m.len(),
            m.iter().max().copied().unwrap_or(0),
            quantile(&mut up, 0.99),
            sh.stalls.len(),
            sh.capture_stats.late,
            sh.full_words(),
            sh.full.working_ms as f64 / 60_000.0,
            sh.running.len(),
            sh.restarts.len(),
            sh.sse.drops,
            sh.mqtt.get("published").copied().unwrap_or(0),
            web.throttled.load(Ordering::Relaxed),
        )
    })
}

/// The measured run's bounds.
struct Run {
    live_from_ms: u64,
    end_ms: u64,
    chaos: bool,
    /// The run's last stop of the server: how long, and whether SIGTERM needed the kill.
    final_stop_ms: u64,
    final_stop_needed_kill: bool,
    settle: Settle,
}

/// The heavy action kinds that must each end well at least once (a full rebuild or an import still running at the end
/// counts).
const HEAVY: &[(&str, &[&str])] = &[
    ("full_rebuild", &["full_rebuild_all", "full_rebuild_car"]),
    ("period_rebuild", &["period_rebuild"]),
    ("import_teslamate", &["import_teslamate"]),
    ("import_teslafi", &["import_teslafi"]),
    ("import_can", &["import_can"]),
];

/// The [`HEAVY`] kinds that never ended well (nor were still running at the end): one failure line each.
fn never_ended_well(actions: &std::collections::BTreeMap<String, state::ActionStats>) -> Vec<String> {
    HEAVY
        .iter()
        .filter(|(_, names)| {
            let ok: u64 = names.iter().filter_map(|n| actions.get(*n)).map(|a| a.ok).sum();
            let at_end = names
                .iter()
                .filter_map(|n| actions.get(*n))
                .any(|a| a.outcomes.keys().any(|k| k.starts_with("stopped:still running")));
            ok == 0 && !at_end
        })
        .map(|(kind, _)| format!("{kind}: never ended well"))
        .collect()
}

fn final_report(
    s: &S,
    web: &http::Web,
    o: &Opts,
    out: &std::path::Path,
    fp: Option<String>,
    cars: &[String],
    run: &Run,
) -> (Value, u8) {
    let threshold = (o.threshold_secs * 1000.0) as u64;
    with(s, |sh| {
        let rules = sh.rules;
        let mut all = sh.lat_all.clone();
        let mut up_all = sh.upload_lat_all.clone();
        let mut page_all = sh.page_lat_all.clone();
        let mut delivery_all = sh.delivery_all.clone();
        // (upload latency apart from the restarts' down windows, where the bridge's retry every second waits for the
        // server to listen again; over each restart from when it was back)
        let mut split = state::upload_split(&sh.uploads, &sh.restarts);
        let lat_json = |v: &mut Vec<u32>| json!({ "n": v.len(), "p50": quantile(v, 0.5), "p99": quantile(v, 0.99), "max": v.iter().max() });
        let up_outside = lat_json(&mut split.outside);
        let restarts_json: Vec<Value> = sh
            .restarts
            .iter()
            .zip(split.after_back.iter_mut())
            .map(|(r, after)| {
                let mut j = r.json(rules.restart_max_ms);
                j["uploads_after_back_ms"] = lat_json(after);
                j
            })
            .collect();
        let stalls: Vec<Value> = sh.stalls.iter().map(|x| x.json(&sh.restarts, &sh.freezes, &rules)).collect();
        let counted = sh.stalls.iter().filter(|x| x.counted(&sh.restarts, &sh.freezes, &rules)).count();
        let mut failures: Vec<String> = Vec::new();
        // a gap is excused as a stall is: it was not a gap yet when a restart began, and ended within the grace after
        // the server listened again
        let excused_gap = |from: u64, to: u64| {
            state::excused_span(&sh.restarts, &rules, from, 120_000 + threshold, to).is_some()
                || state::freeze_span(&sh.freezes, &rules, from, 120_000 + threshold, to).is_some()
        };
        for (i, r) in sh.restarts.iter().enumerate() {
            if r.bad(rules.restart_max_ms) {
                failures.push(format!(
                    "restart {} ({} at {}): {}",
                    i + 1,
                    r.kind,
                    utc(r.at_ms),
                    if r.failed {
                        "the server did not come back".to_string()
                    } else if r.needed_kill {
                        format!(
                            "SIGTERM did not stop the server in 120 s (killed); back after {:.0} s",
                            r.down_ms as f64 / 1000.0
                        )
                    } else {
                        format!(
                            "{:.0} s until it listened again, over {} s",
                            r.down_ms as f64 / 1000.0,
                            o.restart_max_secs
                        )
                    }
                ));
            }
        }
        // a stall a restart excuses whose log waited for the car's next one: the start did not show what the stop left
        failures.extend(sh.excused_too_late());
        // (a short leg's settle that left the history queued is a note: its early minutes say they carry the backlog)
        let settle_check = settle_check(&run.settle, o.settle_mins);
        if let SettleCheck::Failed(f) = &settle_check {
            failures.push(f.clone());
        }
        if let Some(f) = returning::failure(&sh.returning, o.return_after_mins.is_some()) {
            failures.push(f);
        }
        if run.final_stop_needed_kill {
            failures.push(format!(
                "the run's last stop: SIGTERM did not stop the server in 120 s (killed after {:.0} s)",
                run.final_stop_ms as f64 / 1000.0
            ));
        }
        let per_car: Vec<Value> = sh
            .cars
            .values()
            .map(|t| {
                let (mut l, mut u, mut p) = (t.lat.clone(), t.upload_lat.clone(), t.page_lat.clone());
                let until = t.logger_stopped_ms.unwrap_or(run.end_ms);
                let from = t.measured_from_ms.max(run.live_from_ms);
                let expected = until.saturating_sub(from) / 60_000;
                let share = if expected == 0 { 100.0 } else { t.posted as f64 * 100.0 / expected as f64 };
                // the longest time without a log taken, the run's start and end (or the logger's stop) included
                let mut gaps = vec![(t.max_gap_end_ms.saturating_sub(t.max_gap_ms), t.max_gap_end_ms)];
                if t.last_ack_ms > 0 {
                    gaps.push((t.last_ack_ms, until));
                } else {
                    gaps.push((from, until));
                }
                let (gap_from, gap_to) = gaps.into_iter().max_by_key(|(a, b)| b.saturating_sub(*a)).unwrap_or((0, 0));
                let gap = gap_to.saturating_sub(gap_from);
                let gap_excused = excused_gap(gap_from, gap_to);
                if share < o.coverage_pct {
                    failures.push(format!(
                        "{}: {} of {expected} logs taken ({share:.0} %, under {} %)",
                        t.id, t.posted, o.coverage_pct
                    ));
                }
                if t.page_exceptions > 0 {
                    failures.push(format!(
                        "{}: {} exceptions in its Overview page (the first: {})",
                        t.id,
                        t.page_exceptions,
                        t.page_errors.first().map_or("", String::as_str)
                    ));
                }
                if gap > 120_000 + threshold && !gap_excused {
                    failures.push(format!(
                        "{}: no log taken for {:.0} s ({} to {})",
                        t.id,
                        gap as f64 / 1000.0,
                        utc(gap_from),
                        utc(gap_to)
                    ));
                }
                json!({
                    "car": t.id, "key": t.key, "role": t.role, "live": t.live, "due": t.due, "expected": expected,
                    "taken": t.posted, "taken_pct": (share * 10.0).round() / 10.0, "shown": t.shown, "waiting": t.marks.len(),
                    "marks_dropped": t.marks_dropped, "p50_ms": quantile(&mut l, 0.5), "p99_ms": quantile(&mut l, 0.99),
                    "max_ms": l.iter().max(), "upload_p50_ms": quantile(&mut u, 0.5), "upload_p99_ms": quantile(&mut u, 0.99),
                    "upload_max_ms": u.iter().max(), "longest_gap_ms": gap, "longest_gap_excused": gap_excused,
                    "logger_stopped_ms": t.logger_stopped_ms,
                    "stalls": sh.stalls.iter().filter(|x| x.car == t.id).count(),
                    "sse_at_ms": t.sse_at_ms, "smo_at_ms": t.smo_at_ms, "overview_last_ok_ms": t.overview_last_ok_ms,
                    "page": t.page.then(|| json!({ "draws": t.page_draws, "drawn_smo_at_ms": t.page_at_ms,
                        "p50_ms": quantile(&mut p, 0.5), "p99_ms": quantile(&mut p, 0.99), "max_ms": p.iter().max(),
                        "waiting": t.page_marks.len(), "exceptions": t.page_exceptions, "errors": t.page_errors,
                        "watch_errors": t.watch_errors, "unread_lines": t.watch_unread })),
                })
            })
            .collect();
        let actions: Value = sh
            .actions
            .iter()
            .map(|(k, a)| {
                (
                    k.clone(),
                    json!({ "started": a.started, "ok": a.ok, "refused": a.refused, "failed": a.failed,
                                    "max_ms": a.max_ms, "outcomes": a.outcomes }),
                )
            })
            .collect::<serde_json::Map<String, Value>>()
            .into();
        if run.chaos {
            failures.extend(never_ended_well(&sh.actions));
        }
        // an import refused as another held the server's one import slot: one left behind (the chaos runs one at a
        // time), whatever else ended well
        failures.extend(sh.leaked_imports());
        // a list of the cars or the attention list slow (over 2 s), unanswered or failed outside a restart's window
        let (lists, lists_failed) = lists::report(&sh.lists, &sh.restarts, &sh.freezes, &rules);
        failures.extend(lists_failed);
        // a cold page load of the measured run slow (over --max-page-load-ms), failed or timed out outside a restart's
        // window, or none made in it (the settle's are reported apart)
        let (mut page_load, page_load_failed) = pageload::report(
            &sh.page_loads,
            &sh.restarts,
            &sh.freezes,
            &rules,
            o.max_page_load_ms,
            o.browsing(),
            o.browsing() && o.minutes >= 5,
        );
        failures.extend(page_load_failed);
        page_load["after_drawn"] = json!({ "n": sh.page_load_after_n, "first": sh.page_load_after });
        page_load["sign_out_failed"] = json!(sh.page_load_sign_out_failed);
        if o.browsing() && o.browser_cars > 0 && o.minutes >= 5 && page_all.is_empty() {
            // (a run that measured no page drawing says so: one once went by with `page_ms` n 0 and passed)
            failures.push(
                "the browser watcher measured no page draw (page_ms n 0): see the notes and each watched car's page"
                    .to_string(),
            );
        }
        if sh.overview_behind > 0 {
            failures.push(format!("the connections page was behind a car's uploads {} times", sh.overview_behind));
        }
        if sh.browser_unread > 0 {
            // (a line it could not read may have been a draw: the page's measure is not to be trusted)
            failures.push(format!("the browser watcher could not read {} of its lines", sh.browser_unread));
        }
        let working_min = sh.full.working_ms as f64 / 60_000.0;
        let min_full = o.min_full_rebuild();
        if working_min < min_full {
            failures.push(format!("a full rebuild was working {working_min:.1} min in all, under {min_full:.1} min"));
        }
        let code = if counted > 0 {
            1
        } else if !failures.is_empty() {
            3
        } else {
            0
        };
        let summary = json!({
            "cars": cars.len(), "returned_car_digest": sh.returning["digest"], "minutes": o.minutes, "seed": o.seed, "threshold_ms": threshold,
            "exit_code": code,
            "settle": { "settled": run.settle.settled, "took_ms": run.settle.took_ms, "queued": run.settle.queued,
                        "logs_decoded": run.settle.decoded, "decoded_per_s": (run.settle.decoded_per_s * 10.0).round() / 10.0,
                        "expected_digest_ms": expected_digest_ms(&run.settle),
                        "check": match &settle_check { SettleCheck::Settled => "settled", SettleCheck::Backlog(_) => "backlog (a note)", SettleCheck::Failed(_) => "failed" },
                        "note": match &settle_check { SettleCheck::Backlog(n) => Some(n.as_str()), _ => None },
                        "backlog_cleared_minute": run.settle.backlog_cleared_minute,
                        "backlog_minutes": run.settle.backlog_minutes, "server": run.settle.server },
            "min_full_rebuild_mins": min_full,
            "logs_taken": sh.posted, "history_logs": sh.history_posted, "backlog_logs": sh.backlog_posted,
            "live_frames": sh.live_frames, "shown": all.len(),
            "latency_ms (due to shown)": { "p50": quantile(&mut all, 0.5), "p90": quantile(&mut all, 0.9), "p99": quantile(&mut all, 0.99), "max": all.iter().max() },
            "delivery_ms (server sent to seen)": { "n": delivery_all.len(), "p50": quantile(&mut delivery_all, 0.5), "p99": quantile(&mut delivery_all, 0.99), "max": delivery_all.iter().max() },
            "upload_ms (due to taken)": { "p50": quantile(&mut up_all, 0.5), "p99": quantile(&mut up_all, 0.99), "max": up_all.iter().max() },
            "upload_ms outside restarts (due to taken)": up_outside,
            "page_ms (due to drawn)": { "n": page_all.len(), "p50": quantile(&mut page_all, 0.5), "p99": quantile(&mut page_all, 0.99), "max": page_all.iter().max() },
            "stalls": sh.stalls.len(), "stalls_counted": counted, "captures": sh.capture_stats.json(),
            "restart_stalls_ended_by": state::restart_ends(&sh.stalls, &sh.restarts, &rules),
            "host_freezes": sh.freezes.iter().map(|&(a, b)| json!({ "from_ms": a, "to_ms": b, "ms": b - a })).collect::<Vec<_>>(),
            "stalls_still_open": sh.stalls.iter().filter(|x| x.ended_ms.is_none()).count(),
            "restarts": sh.restarts.len(), "stream_drops": sh.sse.drops, "stream_silent_drops": sh.sse.silent_drops,
            "overview_rows_behind": sh.overview_behind, "browser_unread_lines": sh.browser_unread,
            "full_rebuild": { "running_min": sh.full.running_ms as f64 / 60_000.0, "working_min": working_min,
                              "longest_working_min": sh.full.longest_working_ms as f64 / 60_000.0,
                              "phases_min": sh.full.phases_ms.iter().map(|(k, v)| (k.clone(), json!(*v as f64 / 60_000.0))).collect::<serde_json::Map<String, Value>>(),
                              "runs_seen": sh.full.runs_seen.len() },
            "mqtt": sh.mqtt,
            "lists_ms": lists["paths"],
            "page_load_ms": page_load["pages"],
            "web_requests": web.requests.load(Ordering::Relaxed), "web_throttled": web.throttled.load(Ordering::Relaxed),
            "signed_in_again": web.signed_in_again.load(Ordering::Relaxed),
        });
        let report = json!({
            "summary": summary,
            "checks": { "passed": failures.is_empty(), "failures": failures },
            "out": out.display().to_string(),
            "certificate_sha256": fp,
            "options": format!("{o:?}"),
            // (the browser is on unless --no-browser: the options' `browser` is only the old opt-in's flag)
            "browsing": o.browsing(),
            "stalls": stalls,
            "cars": per_car,
            "actions": actions,
            "restarts": restarts_json,
            "final_stop": { "ms": run.final_stop_ms, "needed_kill": run.final_stop_needed_kill },
            "returning_car": sh.returning,
            "lists": lists,
            "page_load": page_load,
            "delivery_minutes": sh.delivery_minutes,
            "cpu_minutes": sh.cpu_minutes,
            "rest_sweeps": sh.sweeps.iter().map(|w| w.json(&sh.restarts)).collect::<Vec<_>>(),
            "stream_reopens": crate::state::reopens_json(&sh.reopens),
            "stream": { "connects": sh.sse.connects, "drops": sh.sse.drops, "silent_drops": sh.sse.silent_drops,
                        "refused": sh.sse.refused.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<String, Value>>(),
                        "events": sh.sse.events, "now_events": sh.sse.now_events, "rest_nows": sh.sse.rest_nows,
                        "rest_now_errors": sh.sse.rest_now_errors, "last_error": sh.sse.last_error },
            "upload_errors": sh.upload_errors,
            "live_ended": sh.live_ended,
            "notes": sh.notes,
            "chaos_recent": sh.done,
        });
        (report, code)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_import_still_running_at_the_end_counts_and_one_stopped_before_does_not() {
        let s = state::shared();
        with(&s, |sh| {
            for (name, outcome) in [
                ("full_rebuild_all", "ok"),
                ("period_rebuild", "ok"),
                // importing as the run ended: under way, as a full rebuild still running is
                ("import_teslamate", "stopped:still running at the end"),
                // stopped while it was uploading: not under way
                ("import_teslafi", "stopped"),
                ("import_can", "failed:upload made up"),
            ] {
                let id = sh.begin(name, String::new());
                sh.end(id, outcome);
            }
        });
        let got = with(&s, |sh| never_ended_well(&sh.actions));
        assert_eq!(got, vec!["import_teslafi: never ended well", "import_can: never ended well"]);
    }

    fn unsettled(took_s: u64, queued: u64, per_s: f64) -> Settle {
        Settle {
            settled: false,
            took_ms: took_s * 1000,
            queued: json!({ "logs": queued }),
            decoded: (took_s as f64 * per_s) as u64,
            decoded_per_s: per_s,
            ..Settle::default()
        }
    }

    #[test]
    fn each_minute_ends_a_whole_minute_from_the_runs_start_however_long_the_last_took() {
        let t0 = tokio::time::Instant::now();
        let end = t0 + Duration::from_secs(15 * 60);
        assert_eq!(minute_due(t0, 0, end), t0 + Duration::from_secs(60));
        // (minute 3's line done late, at 3 min 10 s: minute 4 still ends at 4 min)
        assert_eq!(minute_due(t0, 3, end), t0 + Duration::from_secs(240));
        assert_eq!(minute_due(t0, 14, end), end);
        assert_eq!(minute_due(t0, 20, end), end);
    }

    #[test]
    fn a_short_settle_under_the_digest_time_is_a_note_and_a_long_one_still_fails() {
        // the 256-car leg: --settle-mins 1, 11 688 queued after 60 s at 124.7 a second (about 154 s in all)
        let st = unsettled(60, 11_688, 124.7);
        assert_eq!(expected_digest_ms(&st), Some(60_000 + 93_729));
        let SettleCheck::Backlog(note) = settle_check(&st, 1) else { panic!("{:?}", settle_check(&st, 1)) };
        assert!(note.starts_with("history still queued after 60 s (11688 queued"), "{note}");
        assert!(note.contains("the early minutes are measured with a backlog"), "{note}");
        // a settle as long as the default (or longer) that left the history queued: a failure, however slow
        assert!(matches!(settle_check(&unsettled(1_800, 500, 0.2), SETTLE_MINS), SettleCheck::Failed(_)));
        assert!(matches!(settle_check(&unsettled(3_600, 5, 1.0), 60), SettleCheck::Failed(_)));
        // any short settle that left the history queued: a note, its pace said
        let quick = unsettled(600, 10, 100.0);
        assert_eq!(expected_digest_ms(&quick), Some(600_100));
        let SettleCheck::Backlog(note) = settle_check(&quick, 10) else { panic!("not a note") };
        assert!(note.contains("about 600 s to digest it all"), "{note}");
        // nothing decoded in a short settle: its digest time is not known, a note
        let SettleCheck::Backlog(note) = settle_check(&unsettled(60, 300, 0.0), 1) else { panic!("not a note") };
        assert!(note.contains("not known"), "{note}");
        // settled: neither
        let done = Settle { settled: true, took_ms: 40_000, ..Settle::default() };
        assert_eq!(settle_check(&done, 1), SettleCheck::Settled);
        assert_eq!(expected_digest_ms(&done), Some(40_000));
        // the minutes' words
        assert_eq!(backlog_words(Some(812)), "history backlog 812 queued");
        assert_eq!(backlog_words(None), "history backlog (queue not read)");
    }

    /// A fresh folder of its own under the system's temp folder.
    fn fresh_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("soak-test-{name}-{}-{}", std::process::id(), now_ms()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_setup_failure_exits_2_with_a_report_that_says_why() {
        let out = fresh_dir("setup-failed");
        let why = "matching the TeslaMate cars: still 409 stale_version after 20 tries: {}";
        assert_eq!(finish(&out, Err(why.into())), 2);
        let r: Value = serde_json::from_slice(&std::fs::read(out.join("report.json")).unwrap()).unwrap();
        assert_eq!(r["setup_failed"], why);
        assert_eq!(r["summary"]["exit_code"], 2);
        // a report already there is kept
        assert_eq!(finish(&out, Err("later".into())), 2);
        let again: Value = serde_json::from_slice(&std::fs::read(out.join("report.json")).unwrap()).unwrap();
        assert_eq!(again["setup_failed"], why);
        // a run that reached its report keeps its own code and writes nothing more
        let done = fresh_dir("done");
        assert_eq!(finish(&done, Ok(3)), 3);
        assert!(!done.exists());
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn the_runner_script_exits_with_the_soaks_code_through_its_tee() {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("run-soak.sh");
        let dir = fresh_dir("runner");
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("s.out");
        let run = |code: &str| {
            std::process::Command::new("bash")
                .arg(&script)
                .arg(&log)
                .args(["bash", "-c", &format!("echo made-up line; exit {code}")])
                .output()
        };
        let Ok(o) = run("2") else { return }; // (no bash here)
        assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
        let kept = std::fs::read_to_string(&log).unwrap();
        assert!(kept.contains("made-up line") && kept.contains("soak exit 2"), "{kept}");
        assert_eq!(run("0").unwrap().status.code(), Some(0));
        assert_eq!(run("3").unwrap().status.code(), Some(3));
        // a log in a folder not made yet is made, and the code still comes through
        let deep = dir.join("not-yet").join("s.out");
        let o = std::process::Command::new("bash")
            .arg(&script)
            .arg(&deep)
            .args(["bash", "-c", "echo made-up line; exit 3"])
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(3));
        assert!(std::fs::read_to_string(&deep).unwrap().contains("soak exit 3"));
        // a log that cannot be opened fails at once with 2, before the command runs
        let blocked = log.join("s.out"); // under a file, not a folder
        let o = std::process::Command::new("bash")
            .arg(&script)
            .arg(&blocked)
            .args(["bash", "-c", "exit 0"])
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_full_rebuild_work_needed_scales_with_a_short_leg_and_the_flag_still_sets_it() {
        let o = |args: &[&str]| Opts::parse_from([&["soak"], args].concat());
        assert_eq!(o(&["--minutes", "15"]).min_full_rebuild(), 5.0);
        assert_eq!(o(&["--minutes", "6"]).min_full_rebuild(), 2.0);
        assert_eq!(o(&["--minutes", "120"]).min_full_rebuild(), 10.0);
        assert_eq!(o(&["--minutes", "15", "--min-full-rebuild-mins", "8"]).min_full_rebuild(), 8.0);
        assert_eq!(o(&["--minutes", "15", "--min-full-rebuild-mins", "0"]).min_full_rebuild(), 0.0);
        // the settle's default is the one the check names
        assert_eq!(o(&[]).settle_mins, SETTLE_MINS);
    }
}
