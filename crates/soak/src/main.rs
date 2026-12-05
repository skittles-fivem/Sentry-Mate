//! `soak`: the real Sentry Mate server run for a long time under made-up cars and every heavy action at once, to
//! find whatever makes a car's Overview stop updating.
//!
//! It starts the real `sentry-mate serve` on a fresh data folder and localhost ports, sets it up as an owner does
//! (the first admin from the setup code, the cars brought in from a made-up TeslaMate backup, each car's CAN Bridge
//! given an upload token from its own page), then for the whole run:
//!
//! - each car's made-up CAN Bridge uploads a log every minute over the upload port as its minute ends (drives,
//!   charges, parking: the `synth` car's day, kept awake so it always has a log), and some cars also stream live
//!   frames (`/api/can/live`: load only, it feeds the Stream Deck, not the Overview);
//! - the chaos fires every heavy action through the HTTP API at random, overlapping (see `chaos`), and restarts the
//!   server now and then (SIGTERM or SIGKILL);
//! - the watcher reads the live stream (`/api/v1/events`) as the Overview page does: a log posted is shown once a
//!   `now` of its car carries an `at_ms` at its newest values. A car whose oldest unshown data is older than the
//!   threshold is a STALL: `/system/health` (what holds each car, the live stats), the car's REST Now and health,
//!   the full rebuild, the chaos running and the server's log are written to a report of its own at once.
//!
//! A summary is printed every minute; `report.json` is written at the end. The exit code is 1 when a car stalled
//! outside a restart's grace, 0 when none did, 2 when the run itself failed. The same `--seed` makes the same cars,
//! logs and chaos choices (the timing is the machine's), so a stall can be played again.
//!
//! Everything is made up: the cars, VINs, keys, positions (open sea) and accounts.

mod chaos;
mod feed;
mod http;
mod live;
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
use tokio::sync::{Mutex as AsyncMutex, Semaphore, watch as tw};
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
    #[arg(long, default_value_t = 120)]
    minutes: u64,
    /// A car's newest posted data not on its Overview after this long is a stall.
    #[arg(long, default_value_t = 5.0)]
    threshold_secs: f64,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Where the data, logs and reports go (made fresh; default `soak-<seed>-<time>` here).
    #[arg(long)]
    out: Option<PathBuf>,
    /// The cars' day starts this long before the run: its logs are the backlog sent at the start (not measured).
    #[arg(long, default_value_t = 20)]
    backlog_minutes: u64,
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
    /// After a restart (from its stop until this long after it listens again), a stall is counted apart.
    #[arg(long, default_value_t = 90)]
    restart_grace_secs: u64,
    /// Days of made-up TeslaMate history an import brings into a car (from 2024-01-01).
    #[arg(long, default_value_t = 730)]
    import_days: u32,
    /// Months of made-up TeslaFi data an import brings into a car.
    #[arg(long, default_value_t = 24)]
    teslafi_months: u32,
    /// Hours of logs in a made-up CAN export.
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
    /// The server's RUST_LOG.
    #[arg(long, default_value = "info")]
    server_log: String,
    #[arg(long, default_value_t = 0)]
    upload_port: u16,
    #[arg(long, default_value_t = 0)]
    web_port: u16,
}

fn main() -> ExitCode {
    let o = Opts::parse();
    let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("soak: {e}");
            return ExitCode::from(2);
        }
    };
    match rt.block_on(run(o)) {
        Ok(stalled) => ExitCode::from(u8::from(stalled)),
        Err(e) => {
            eprintln!("soak: {e}");
            ExitCode::from(2)
        }
    }
}

fn free_port() -> Res<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    l.local_addr().map(|a| a.port()).map_err(|e| e.to_string())
}

fn say(s: &str) {
    println!("[{}] {s}", utc(now_ms()));
}

async fn run(o: Opts) -> Res<bool> {
    let bin = match &o.bin {
        Some(b) => b.clone(),
        None => std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("sentry-mate"),
    };
    if !bin.exists() {
        return Err(format!("no server binary at {} (build it: cargo build -p sentry-mate; or --bin)", bin.display()));
    }
    let out = o.out.clone().unwrap_or_else(|| PathBuf::from(format!("soak-{}-{}", o.seed, now_ms() / 1000)));
    if out.exists() && std::fs::read_dir(&out).map(|mut d| d.next().is_some()).unwrap_or(true) {
        return Err(format!("{} is not empty: give a fresh --out", out.display()));
    }
    let made = out.join("made-up");
    let stall_dir = out.join("stalls");
    for d in [&out, &made, &stall_dir] {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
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

    let mut srv = server::Server::new(bin, &out.join("server"), up_port, web_port, &o.server_log);
    srv.start()?;
    let took = srv.wait_ready(Duration::from_secs(300)).await?;
    say(&format!("server listening after {:.1} s", took.as_secs_f64()));
    let server = Arc::new(AsyncMutex::new(srv));
    let keys_dir = server.lock().await.keys.clone();

    let (tls, pin) = http::client()?;
    // a made-up admin of this throwaway server
    let web = Arc::new(http::Web::new(
        tls.clone(),
        web_port,
        "soak-admin",
        "made-up soak password harbour lantern 4471",
        o.web_rate,
    ));
    let (stop_tx, stop) = tw::channel(false);
    let mut stop_setup = stop.clone();
    setup::first_admin(&web, &keys_dir).await?;
    say("first admin set up with the setup code");

    let s: S = state::shared();
    let up = Arc::new(feed::Uploader { tls: tls.clone(), port: up_port, slots: Semaphore::new(16) });

    // the cars, from a made-up TeslaMate backup (each a new car), then each car's own upload token
    let t0 = now_ms();
    let cars = setup::make_cars(&web, &made, o.seed, o.cars, o.setup_import_days, &mut stop_setup).await?;
    let cars: Vec<String> = cars.into_iter().take(o.cars as usize).collect();
    say(&format!(
        "{} cars made by importing a made-up TeslaMate backup in {:.1} s: {}",
        cars.len(),
        (now_ms() - t0) as f64 / 1000.0,
        cars.join(" ")
    ));

    let start_ms = {
        let s0 = now_ms().saturating_sub(o.backlog_minutes * 60_000);
        s0 - s0 % 60_000
    };
    let live_from_ms = now_ms();
    let days = ((o.backlog_minutes + o.minutes + 30) * 60_000).div_ceil(86_400_000) as u32 + 1;
    let n_live = o.live_cars.unwrap_or((o.cars / 4).min(8)).min(cars.len() as u32) as usize;
    let mut bridges = Vec::new();
    let mut own_keys = Vec::new();
    for (i, car) in cars.iter().enumerate() {
        let token = setup::car_token(&web, car).await?;
        let sc = feed::scenario(o.seed, i as u32 + 1, start_ms, days);
        let key = sc.vehicle_key();
        own_keys.push(key.clone());
        with(&s, |sh| {
            sh.cars
                .insert(car.clone(), state::CarTrack { id: car.clone(), key, live: i < n_live, ..Default::default() })
        });
        bridges.push((car.clone(), token, sc));
    }
    say(&format!("upload tokens made on each car's page; {n_live} cars also stream live"));

    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(watch::events(web.clone(), s.clone(), stop.clone()));
    tasks.spawn(watch::overview(web.clone(), s.clone(), stop.clone()));
    let cap = Arc::new(watch::Capture {
        web: web.clone(),
        s: s.clone(),
        server: server.clone(),
        dir: stall_dir.clone(),
        grace_ms: o.restart_grace_secs * 1000,
    });
    tasks.spawn(watch::stalls(cap, stop.clone()));
    for (i, (car, token, sc)) in bridges.into_iter().enumerate() {
        if i < n_live {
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
        tasks.spawn(feed::run(
            feed::Bridge { car, token, scenario: sc },
            up.clone(),
            s.clone(),
            stop.clone(),
            live_from_ms,
        ));
    }

    // spare bridges: tokens for a new car, a few hours of yesterday's logs; their keys wait for a car
    let mut spares = tokio::task::JoinSet::new();
    for k in 0..o.spare_keys {
        let token = setup::new_car_token(&web).await?;
        let st = now_ms().saturating_sub(86_400_000);
        spares.spawn(feed::spare_key(
            o.seed,
            10_000 + k,
            st - st % 60_000,
            2,
            token,
            up.clone(),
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
            import_busy: AsyncMutex::new(()),
            can_exports: std::sync::atomic::AtomicU32::new(0),
        });
        tasks.spawn(chaos::run(c, rng.fork(1), stop.clone()));
    }
    if !o.no_restarts {
        tasks.spawn(chaos::restarts(
            server.clone(),
            s.clone(),
            Duration::from_secs_f64(o.restart_every_mins.max(0.5) * 60.0),
            rng.fork(2),
            stop.clone(),
        ));
    }
    with(&s, |sh| sh.last_up_ms = now_ms());
    say(&format!("running for {} min, stall threshold {:.1} s", o.minutes, o.threshold_secs));

    // the minutes: a summary each, until the duration is over (or Ctrl-C)
    let end = tokio::time::Instant::now() + Duration::from_secs(o.minutes * 60);
    let mut minute = 0u64;
    let mut summary = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out.join("summary.log"))
        .map_err(|e| e.to_string())?;
    let interrupted = loop {
        let next = (tokio::time::Instant::now() + Duration::from_secs(60)).min(end);
        tokio::select! {
            _ = tokio::time::sleep_until(next) => {}
            _ = tokio::signal::ctrl_c() => break true,
        }
        minute += 1;
        let line = minute_line(&s, &web, minute);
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
    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(120), async { while tasks.join_next().await.is_some() {} }).await;
    tasks.abort_all();
    let stop_took = server.lock().await.stop(false).await;
    say(&format!("server stopped in {:.1} s", stop_took.as_secs_f64()));

    let (report, stalled) = final_report(&s, &web, &o, &out, pin.fingerprint(), &cars);
    let file = out.join("report.json");
    std::fs::write(&file, serde_json::to_vec_pretty(&report).unwrap_or_default()).map_err(|e| e.to_string())?;
    say(&format!("report: {}", file.display()));
    println!("{}", serde_json::to_string_pretty(&report["summary"]).unwrap_or_default());
    Ok(stalled)
}

fn minute_line(s: &S, web: &http::Web, minute: u64) -> String {
    with(s, |sh| {
        let mut m = std::mem::take(&mut sh.lat_minute);
        let posted = std::mem::take(&mut sh.posted_minute);
        let open = sh.stalls.iter().filter(|x| x.ended_ms.is_none()).count();
        let waiting: usize = sh.cars.values().map(|t| t.marks.len()).sum();
        let ok: u64 = sh.actions.values().map(|a| a.ok).sum();
        let failed: u64 = sh.actions.values().map(|a| a.failed).sum();
        format!(
            "min {minute}: posted {posted} (total {}), shown {} p50 {} ms p99 {} ms max {} ms, waiting {waiting}, stalls {} ({} open), chaos running {} ok {ok} failed {failed}, restarts {}, stream drops {}, throttled {}",
            sh.posted,
            m.len(),
            quantile(&mut m, 0.5),
            quantile(&mut m, 0.99),
            m.iter().max().copied().unwrap_or(0),
            sh.stalls.len(),
            open,
            sh.running.len(),
            sh.restarts.len(),
            sh.sse.drops,
            web.throttled.load(Ordering::Relaxed),
        )
    })
}

fn final_report(
    s: &S,
    web: &http::Web,
    o: &Opts,
    out: &std::path::Path,
    fp: Option<String>,
    cars: &[String],
) -> (Value, bool) {
    with(s, |sh| {
        let mut all = sh.lat_all.clone();
        let stalls: Vec<Value> = sh.stalls.iter().map(|x| x.json()).collect();
        let real = sh.stalls.iter().filter(|x| !x.around_restart).count();
        let per_car: Vec<Value> = sh
            .cars
            .values()
            .map(|t| {
                let mut l = t.lat.clone();
                json!({
                    "car": t.id, "key": t.key, "live": t.live, "posted": t.posted, "shown": t.shown, "waiting": t.marks.len(),
                    "marks_dropped": t.marks_dropped, "p50_ms": quantile(&mut l, 0.5), "p99_ms": quantile(&mut l, 0.99),
                    "max_ms": l.iter().max(), "stalls": sh.stalls.iter().filter(|x| x.car == t.id).count(),
                    "sse_at_ms": t.sse_at_ms, "overview_last_ok_ms": t.overview_last_ok_ms,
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
        let summary = json!({
            "cars": cars.len(), "minutes": o.minutes, "seed": o.seed, "threshold_ms": (o.threshold_secs * 1000.0) as u64,
            "logs_posted": sh.posted, "backlog_logs": sh.backlog_posted, "live_frames": sh.live_frames,
            "shown": all.len(),
            "latency_ms": { "p50": quantile(&mut all, 0.5), "p90": quantile(&mut all, 0.9), "p99": quantile(&mut all, 0.99), "max": all.iter().max() },
            "stalls": sh.stalls.len(), "stalls_outside_restarts": real,
            "stalls_still_open": sh.stalls.iter().filter(|x| x.ended_ms.is_none()).count(),
            "restarts": sh.restarts.len(), "stream_drops": sh.sse.drops, "stream_silent_drops": sh.sse.silent_drops,
            "overview_rows_behind": sh.overview_behind,
            "web_requests": web.requests.load(Ordering::Relaxed), "web_throttled": web.throttled.load(Ordering::Relaxed),
            "signed_in_again": web.signed_in_again.load(Ordering::Relaxed),
        });
        let report = json!({
            "summary": summary,
            "out": out.display().to_string(),
            "certificate_sha256": fp,
            "options": format!("{o:?}"),
            "stalls": stalls,
            "cars": per_car,
            "actions": actions,
            "restarts": sh.restarts.iter().map(|r| json!({ "kind": r.kind, "at_ms": r.at_ms, "stop_ms": r.stop_ms, "down_ms": r.down_ms })).collect::<Vec<_>>(),
            "stream": { "connects": sh.sse.connects, "drops": sh.sse.drops, "silent_drops": sh.sse.silent_drops,
                        "refused": sh.sse.refused.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<String, Value>>(),
                        "events": sh.sse.events, "now_events": sh.sse.now_events, "last_error": sh.sse.last_error },
            "upload_errors": sh.upload_errors,
            "live_ended": sh.live_ended,
            "notes": sh.notes,
            "chaos_recent": sh.done,
        });
        (report, real > 0)
    })
}
