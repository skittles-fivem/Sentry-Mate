//! How fast the pages' API calls answer on a long history (docs/plans/performance.md): a data folder with made-up
//! SMO logs (`seed`) and a long made-up history (`history`: a TeslaMate import, a TeslaFi import, TeslaFi's API and
//! local TeslaMate), `serve` started in this process, and every page's calls timed: cold (the first call after the
//! server started) and warm (the median of the next three).
//!
//! - `perf_pages_stay_within_their_budget` (ignored, run weekly in release by the Full tests workflow): a smaller
//!   history, the time budget asserted.
//! - `measure_pages` (ignored, by hand, `--release`): the owner's size (about 3 million positions over a year);
//!   prints the table. `PERF_DATA=DIR` keeps the data folder there and uses it again on the next run.
//!   `PERF_RESTART_WAIT_S=20` waits that many seconds after the restart before its calls: they then come once the
//!   background pass went by, instead of beside it.
//! - `measure_tracks_of_a_year` (the same folder): the map's tracks alone, their time and the most memory they take.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::print_stdout)]

use super::e2e::{Client, free_port, listening, setup_code};
use super::*;
use serde_json::json;
use std::time::Instant;

const DAY: u64 = 86_400_000;

/// The history's end: a UTC midnight a few days before now (so "the last 30 days" are mostly inside it).
fn end_ms() -> u64 {
    let now = ingest::store::now_ms();
    (now / DAY - 2) * DAY
}

struct Size {
    smo_days: u32,
    history: history::Options,
}

/// Makes the data folder: made-up SMO logs for the history's last days, then the long history over them.
async fn make(data: &Path, keys: &Path, size: &Size) {
    std::fs::create_dir_all(data).unwrap();
    let (v, _) = Vault::create(data, keys, Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let t = Instant::now();
    {
        let store = Store::new(can_dir(data), v.clone());
        let judge = Judge::new(store.clone());
        let tokens = Tokens::open(tokens_file(data), v.clone()).await.unwrap();
        let o = seed::Options {
            days: size.smo_days,
            cars: 1,
            seed: 7,
            light: true,
            clean: false,
            candump: false,
            with_real_cars: false,
            start_ms: Some(size.history.end_ms - u64::from(size.smo_days) * DAY),
            awake_min: None,
            // (the logs carry on the odometer of the history before them)
            odometer_km: Some(size.history.end_odometer_km().ceil() as u32),
        };
        let gate = gate::Gate::memory();
        let enter = || -> Result<gate::Pass, Box<dyn std::error::Error>> { Ok(gate.enter(GATE_WAIT)?) };
        seed::run(&store, &judge, &tokens, &o, &enter, &mut Vec::new()).await.unwrap();
    }
    println!("perf: {} days of SMO logs in {:.1} s", size.smo_days, t.elapsed().as_secs_f64());
    let t = Instant::now();
    let db = db::Db::open(data, v.clone(), db::Options::default()).unwrap();
    let engine = engine::Engine::new(db, Store::new(can_dir(data), v), engine::Options::default());
    engine.start().unwrap();
    let c = history::run(&engine, &size.history).await.unwrap();
    println!("perf: history {c:?} in {:.1} s", t.elapsed().as_secs_f64());
    // the server looks once for imported drives that read above the car's own later ones and moves them off the car as
    // another car's: here that would take the history away, and make it again while the pages are timed
    for car in engine::rehome::car_ids(&engine).unwrap() {
        assert_eq!(engine::rehome::strays(&engine, car).unwrap(), [], "drives of the made-up car taken for another's");
    }
    // `serve` opens the same folder next: nothing here may still write it
    let stopping = engine.clone();
    let ended = tokio::task::spawn_blocking(move || stopping.stop_writers(Duration::from_secs(60))).await.unwrap();
    assert!(ended, "the engine's writers still ran a minute after it was stopped");
    drop(engine);
}

/// A server on the data folder, signed in as its admin.
struct Server {
    task: tokio::task::JoinHandle<Result<(), String>>,
    c: Client,
}

async fn start(data: &Path, keys: &Path, first: bool) -> Server {
    let (upload, web_port) = (free_port(), free_port());
    let (d, k) = (data.to_path_buf(), keys.to_path_buf());
    let task = tokio::spawn(async move {
        let net = Net { bind: "127.0.0.1".into(), upload, web: web_port };
        serve(&d, &k, &net, &[], &MoveEnv::default(), accounts::Hashing::FAST_FOR_TESTS, &Control::new())
            .await
            .map_err(|e| e.to_string())
    });
    listening(web_port, &task).await;
    let v = Vault::open(data, keys).unwrap();
    let id = Identity::load_or_create(&tls_dir(data), &[], &v).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    for c in &id.chain {
        roots.add(c.clone()).unwrap();
    }
    let tls = Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let mut c = Client { port: web_port, tls, cookie: None };
    let account = json!({ "name": "owner", "password": "correct horse battery staple" });
    if first {
        let code = setup_code(keys).await;
        let mut body = account.clone();
        body["code"] = json!(code);
        let r = c.request("POST", "/api/v1/setup", Some(body)).await;
        assert_eq!(r.status, 200, "setup: {}", r.text());
    } else {
        let r = c.request("POST", "/api/v1/session", Some(account)).await;
        assert_eq!(r.status, 200, "sign in: {}", r.text());
    }
    Server { task, c }
}

/// The made-up car, once the engine has nothing left to do for it. Says what it waits for every 30 s.
async fn settled_car(c: &mut Client) -> String {
    let mut said = Instant::now();
    // (the last answers: the car list's status, the health's status, the health)
    let (mut cars, mut status, mut health) = (0, 0, serde_json::Value::Null);
    for _ in 0..3000 {
        let r = c.get("/api/v1/cars").await;
        cars = r.status;
        if let Some(car) = r.json()["items"][0]["id"].as_str() {
            let h = c.get(&format!("/api/v1/cars/{car}/health")).await;
            (status, health) = (h.status, h.json());
            if health["logs_waiting"].as_u64() == Some(0) && health["rebuild_pending"] == json!(false) {
                return car.to_string();
            }
        }
        if said.elapsed() >= Duration::from_secs(30) {
            said = Instant::now();
            println!(
                "perf: not settled yet: logs_waiting {}, rebuild_pending {}, rebuild_speed {} (status of cars {cars}, \
                 of health {status})",
                health["logs_waiting"], health["rebuild_pending"], health["rebuild_speed"]
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    println!("perf: never settled (cars {cars}, health {status}): {health}");
    panic!("the engine never settled");
}

/// A page's name and its calls.
type Page = (&'static str, &'static [&'static str]);

/// Every page's calls, as the packs make them (`{c}` the car, `{y}` a year before the end, `{m}` 30 days, `{d}` a
/// day, `{to}` the end; `{w}` 7 days, and `{w6}` to `{to14}` a week from 6 h into a day to 14 h into another).
const PAGES: &[Page] = &[
    (
        "car",
        &[
            "/api/v1/cars/{c}",
            "/api/v1/cars/{c}/now",
            "/api/v1/cars/{c}/activity?from_ms={d}&to_ms={to}",
            "/api/v1/cars/{c}/series?fields=soc_pct,range_km,speed_kph,power_kw,outside_c&from_ms={d}&to_ms={to}&max_points=600",
            "/api/v1/cars/{c}/timeline?limit=20",
            "/api/v1/cars/{c}/health",
            "/api/v1/cars/{c}/totals",
            "/api/v1/cars/{c}/statistics?period=month&limit=12",
        ],
    ),
    (
        "timeline",
        &[
            "/api/v1/cars/{c}/timeline?from_ms={m}&to_ms={to}&limit=50",
            "/api/v1/cars/{c}/states?from_ms={m}&to_ms={to}",
            "/api/v1/cars/{c}/activity?from_ms={m}&to_ms={to}",
        ],
    ),
    (
        "drives",
        &[
            "/api/v1/cars/{c}/drives?limit=50",
            "/api/v1/cars/{c}/drives?sort=start&dir=desc&limit=3&summary=0",
            "/api/v1/cars/{c}/drives?from_ms={y}&to_ms={to}&limit=50",
            // (30 days, what the page opens on, before the year, which finds those days worked out: the two together
            // are what the year alone takes)
            "/api/v1/cars/{c}/drive-stats?from_ms={m}&to_ms={to}",
            "/api/v1/cars/{c}/drive-stats?from_ms={y}&to_ms={to}",
            "/api/v1/cars/{c}/gaps?limit=50",
        ],
    ),
    (
        "charges",
        &[
            "/api/v1/cars/{c}/charges?limit=50",
            "/api/v1/cars/{c}/charging-stats?from_ms={y}&to_ms={to}",
            "/api/v1/charging-stats/places?cars={c}",
            "/api/v1/cars/{c}/charging-stats/dc-curve?from_ms={y}&to_ms={to}",
        ],
    ),
    (
        "battery",
        &[
            "/api/v1/cars/{c}/battery",
            "/api/v1/cars/{c}/battery/capacity?group=day&x=odometer&limit=500",
            "/api/v1/cars/{c}/battery/capacity?group=month&x=odometer&limit=500",
            "/api/v1/cars/{c}/battery-level?from_ms={y}&to_ms={to}&bucket=day",
            "/api/v1/cars/{c}/projected-range?from_ms={y}&to_ms={to}",
            "/api/v1/cars/{c}/parked?limit=12",
            "/api/v1/cars/{c}/settings",
            "/api/v1/cars/{c}/efficiency",
        ],
    ),
    (
        "efficiency",
        &["/api/v1/cars/{c}/efficiency?from_ms={y}&to_ms={to}", "/api/v1/cars/{c}/temperatures?from_ms={y}&to_ms={to}"],
    ),
    (
        "statistics",
        &[
            "/api/v1/cars/{c}/statistics?period=month",
            "/api/v1/cars/{c}/statistics?period=year",
            "/api/v1/cars/{c}/statistics?period=all",
            "/api/v1/cars/{c}/mileage?group=month",
        ],
    ),
    (
        "travel",
        &[
            "/api/v1/visits?cars={c}&limit=50",
            "/api/v1/visits/days?cars={c}",
            "/api/v1/tracks?cars={c}&from_ms={m}&to_ms={to}&max_points=2000",
        ],
    ),
    (
        "software",
        &[
            "/api/v1/cars/{c}/updates",
            "/api/v1/cars/{c}/update-offers",
            "/api/v1/cars/{c}/firmware",
            "/api/v1/cars/{c}/firmware/history",
        ],
    ),
    ("places", &["/api/v1/places", "/api/v1/places/suggestions"]),
    ("health", &["/api/v1/cars/{c}/health", "/api/v1/cars/{c}/storage", "/api/v1/cars/{c}/gaps"]),
    (
        "series",
        &[
            "/api/v1/cars/{c}/series?fields=soc_pct,range_km,speed_kph,power_kw,outside_c&from_ms={d}&to_ms={to}&max_points=1000",
            "/api/v1/cars/{c}/series?fields=soc_pct,range_km,speed_kph,power_kw,outside_c&from_ms={m}&to_ms={to}&max_points=1000",
            "/api/v1/cars/{c}/series?fields=soc_pct,range_km,speed_kph,power_kw,outside_c&from_ms={y}&to_ms={to}&max_points=1000",
            "/api/v1/cars/{c}/series?fields=soc_pct,range_km,speed_kph,power_kw,outside_c&from_ms=0&to_ms={to}&max_points=1000",
        ],
    ),
    // (the charts of the Overview and of the Trip page)
    (
        "a week, whole days",
        &[
            "/api/v1/cars/{c}/series?fields=soc_pct,range_km,pack_v,pack_a&from_ms={w}&to_ms={to}&max_points=720",
            "/api/v1/cars/{c}/series?fields=soc_pct,range_km,elevation_m,lat,lon&from_ms={w}&to_ms={to}&max_points=1500",
        ],
    ),
    (
        "a week, from inside a day",
        &[
            "/api/v1/cars/{c}/series?fields=soc_pct,range_km,pack_v,pack_a&from_ms={w6}&to_ms={to14}&max_points=720",
            "/api/v1/cars/{c}/series?fields=soc_pct,range_km,elevation_m,lat,lon&from_ms={w6}&to_ms={to14}&max_points=1500",
        ],
    ),
];

/// Calls [`measure_pages`] times after the pages', with no budget: the map over a year (the last 30 days' routes are
/// there from the travel page's call).
const LONG: &[Page] = &[("travel, a year", &["/api/v1/tracks?cars={c}&from_ms={y}&to_ms={to}&max_points=40000"])];

/// More calls of the pages, timed by [`measure_pages`] alone: they have no budget yet.
const MORE_PAGES: &[Page] = &[
    ("all cars", &["/api/v1/cars?limit=50", "/api/v1/fleet/summary", "/api/v1/fleet/attention?limit=8"]),
    (
        "trip",
        &[
            "/api/v1/cars/{c}/trip?from_ms={w}&to_ms={to}",
            "/api/v1/cars/{c}/drives?sort=start&dir=desc&limit=3",
            "/api/v1/cars/{c}/drives?sort=start&dir=asc&limit=1",
            "/api/v1/cars/{c}/drives?sort=start&dir=asc&limit=50&from_ms={w}&to_ms={to}",
            "/api/v1/cars/{c}/charges?sort=start&dir=asc&limit=50&from_ms={w}&to_ms={to}",
        ],
    ),
    // (one page of up to 5000, as the pages ask now, and the first of the pages of 500 they asked for before)
    ("signals", &["/api/v1/cars/{c}/signals/latest?limit=5000", "/api/v1/cars/{c}/signals/latest?limit=500"]),
    ("places, the drives and stops", &["/api/v1/places?sort=drives", "/api/v1/visits/places?cars=all"]),
    (
        "travel, the lists",
        &[
            "/api/v1/visits/summary?cars=all&from_ms={y}&to_ms={to}",
            "/api/v1/visits/cities?cars=all&from_ms={y}&to_ms={to}",
            "/api/v1/visits/places?cars=all&from_ms={y}&to_ms={to}",
            "/api/v1/visits?cars=all&sort=arrived_desc&limit=15&from_ms={y}&to_ms={to}",
        ],
    ),
    ("software, the versions", &["/api/v1/fleet/versions"]),
    ("logs", &["/api/v1/cars/{c}/logs?limit=50", "/api/v1/cars/{c}/logs/totals"]),
];

fn fill(path: &str, car: &str, end: u64) -> String {
    path.replace("{c}", car)
        .replace("{y}", &(end - 365 * DAY).to_string())
        .replace("{m}", &(end - 30 * DAY).to_string())
        .replace("{d}", &(end - DAY).to_string())
        .replace("{w}", &(end - 7 * DAY).to_string())
        .replace("{w6}", &(end - 8 * DAY + DAY / 4).to_string())
        .replace("{to14}", &(end - DAY + 14 * DAY / 24).to_string())
        .replace("{to}", &end.to_string())
}

/// One call's time (ms); a call that fails fails the test.
async fn time(c: &mut Client, path: &str) -> f64 {
    let t = Instant::now();
    let r = c.get(path).await;
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(r.status, 200, "{path}: {}", r.text());
    ms
}

#[derive(Default)]
struct Row {
    page: &'static str,
    path: String,
    cold: f64,
    warm: f64,
}

/// Every call of the pages of `list` once (cold), then three more times (warm: the median); and each page's calls at
/// once, as a page makes them, warm (its slowest call is the page's time).
async fn measure(c: &mut Client, car: &str, end: u64, list: &[Page]) -> (Vec<Row>, Vec<(&'static str, f64)>) {
    let mut rows = Vec::new();
    for &(page, paths) in list {
        for p in paths {
            let path = fill(p, car, end);
            let cold = time(c, &path).await;
            rows.push(Row { page, path, cold, warm: 0.0 });
        }
    }
    for r in &mut rows {
        let mut w = [time(c, &r.path).await, time(c, &r.path).await, time(c, &r.path).await];
        w.sort_by(f64::total_cmp);
        r.warm = w[1];
    }
    let mut pages = Vec::new();
    for &(page, paths) in list {
        let t = Instant::now();
        // as the packs' client sends them: at most two of the answers that decode stored logs at once
        let turns = Arc::new(tokio::sync::Semaphore::new(2));
        let calls = paths.iter().map(|p| {
            let path = fill(p, car, end);
            let mut c2 = Client { port: c.port, tls: c.tls.clone(), cookie: c.cookie.clone() };
            let turns = turns.clone();
            async move {
                let _turn = match heavy(&path) {
                    true => Some(turns.acquire_owned().await.unwrap()),
                    false => None,
                };
                let r = c2.get(&path).await;
                assert_eq!(r.status, 200, "{path}: {}", r.text());
            }
        });
        futures_join(calls).await;
        pages.push((page, t.elapsed().as_secs_f64() * 1000.0));
    }
    (rows, pages)
}

/// The calls the packs' client sends two at a time (`HEAVY_PATH` in ui/shared/api.js).
fn heavy(path: &str) -> bool {
    let p = path.split('?').next().unwrap_or(path);
    let Some(rest) = p.strip_prefix("/api/v1/cars/").and_then(|r| r.split_once('/')).map(|x| x.1) else { return false };
    matches!(
        rest,
        "signals"
            | "signals/latest"
            | "battery"
            | "battery/capacity"
            | "battery-level"
            | "projected-range"
            | "efficiency"
    )
}

async fn futures_join<F: std::future::Future<Output = ()> + Send + 'static>(fs: impl Iterator<Item = F>) {
    let hs: Vec<_> = fs.map(tokio::spawn).collect();
    for h in hs {
        h.await.unwrap();
    }
}

fn table(rows: &[Row], restart: &[f64], pages: &[(&str, f64)]) -> String {
    let mut s = String::from(
        "| Page | Call | Cold, first start (ms) | Cold, after a restart (ms) | Warm (ms) |\n|---|---|---:|---:|---:|\n",
    );
    for (r, again) in rows.iter().zip(restart) {
        let path = r.path.split_once("/api/v1/").map_or(r.path.as_str(), |x| x.1);
        let path = path.split("from_ms=").next().unwrap_or(path).trim_end_matches(['&', '?']);
        s.push_str(&format!("| {} | `{}` | {:.0} | {:.0} | {:.0} |\n", r.page, path, r.cold, again, r.warm));
    }
    s.push_str("\n| Page | All its calls at once, warm (ms) |\n|---|---:|\n");
    for (p, ms) in pages {
        s.push_str(&format!("| {p} | {ms:.0} |\n"));
    }
    s
}

/// How long to wait after the restart before its calls (`PERF_RESTART_WAIT_S`; none unless set).
fn restart_wait() -> Duration {
    let s = std::env::var("PERF_RESTART_WAIT_S").ok().filter(|s| !s.is_empty());
    Duration::from_secs(s.map_or(0, |s| s.parse().expect("PERF_RESTART_WAIT_S: whole seconds")))
}

/// Times the pages of `list` on the data folder: a first start (nothing kept from before), then a restart.
async fn run(data: &Path, keys: &Path, fresh: bool, list: &[Page]) -> (Vec<Row>, Vec<f64>, Vec<(&'static str, f64)>) {
    let end = end_ms();
    let mut s = start(data, keys, fresh).await;
    let car = settled_car(&mut s.c).await;
    let (rows, pages) = measure(&mut s.c, &car, end, list).await;
    s.task.abort();
    let _ = s.task.await;
    let mut s = start(data, keys, false).await;
    let _ = settled_car(&mut s.c).await;
    let wait = restart_wait();
    if !wait.is_zero() {
        println!("perf: {} s waited after the restart", wait.as_secs());
        tokio::time::sleep(wait).await;
    }
    let mut restart = Vec::new();
    for r in &rows {
        restart.push(time(&mut s.c, &r.path).await);
    }
    s.task.abort();
    let _ = s.task.await;
    (rows, restart, pages)
}

/// Warm answers within this (ms), on 4 cores in a release build.
const WARM_MS: f64 = 300.0;
/// Cold answers within this (ms).
const COLD_MS: f64 = 2000.0;

/// A small history made as the timed ones are: `make` checks that none of its drives is taken for another car's and
/// that the engine ended, and the server started on it settles.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: full tests (cargo test -- --include-ignored)"]
async fn a_made_up_history_stays_with_its_car_and_the_server_settles_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    let size = Size {
        smo_days: 3,
        history: history::Options {
            days: 20,
            end_ms: end_ms(),
            seed: 3,
            drives: 60,
            charges: 12,
            drive_step_s: 5,
            teslafi_days: 5,
            api_days: 4,
            tesla_days: 0,
            tesla_sentry: false,
        },
    };
    make(&data, &keys, &size).await;
    let mut s = start(&data, &keys, true).await;
    let car = settled_car(&mut s.c).await;
    let drives = s.c.get(&format!("/api/v1/cars/{car}/drives?limit=500")).await;
    assert_eq!(drives.status, 200, "{}", drives.text());
    assert!(drives.json()["items"].as_array().is_some_and(|d| d.len() >= 40), "{}", drives.text());
    s.task.abort();
    let _ = s.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "perf: weekly in release (cargo test --release -p sentry-mate perf_ -- --ignored)"]
async fn perf_pages_stay_within_their_budget() {
    // `PERF_SMOKE_DATA=DIR` keeps the data folder there and uses it again (while working on the pages)
    let dir = tempfile::tempdir().unwrap();
    let base = std::env::var_os("PERF_SMOKE_DATA").map_or_else(|| dir.path().to_path_buf(), PathBuf::from);
    let (data, keys) = (base.join("data"), base.join("keys"));
    let fresh = !data.exists();
    let end = end_ms();
    let size = Size {
        smo_days: 4,
        history: history::Options {
            days: 120,
            end_ms: end,
            seed: 3,
            drives: 450,
            charges: 170,
            drive_step_s: 2,
            teslafi_days: 30,
            api_days: 10,
            tesla_days: 0,
            tesla_sentry: false,
        },
    };
    if fresh {
        make(&data, &keys, &size).await;
    }
    let (rows, restart, pages) = run(&data, &keys, fresh, PAGES).await;
    println!("{}", table(&rows, &restart, &pages));
    if cfg!(debug_assertions) {
        println!("perf: a debug build; the budget is for a release build and is not checked");
        return;
    }
    let mut over = Vec::new();
    for (r, again) in rows.iter().zip(&restart) {
        if r.warm > WARM_MS || r.cold > COLD_MS || *again > COLD_MS {
            over.push(format!(
                "{} {}: cold {:.0}, after a restart {:.0}, warm {:.0} ms",
                r.page, r.path, r.cold, again, r.warm
            ));
        }
    }
    for (p, ms) in &pages {
        if *ms > WARM_MS {
            over.push(format!("page {p}: its calls at once took {ms:.0} ms warm"));
        }
    }
    assert!(over.is_empty(), "over the budget:\n{}", over.join("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measurement by hand: cargo test --release -p sentry-mate measure_pages -- --ignored --nocapture"]
async fn measure_pages() {
    // what the server says of its work, beside the table
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
    let tmp = tempfile::tempdir().unwrap();
    let base = std::env::var_os("PERF_DATA").map_or_else(|| tmp.path().to_path_buf(), PathBuf::from);
    let (data, keys) = (base.join("data"), base.join("keys"));
    let fresh = !data.exists();
    if fresh {
        let size = Size { smo_days: 75, history: history::Options::big(end_ms()) };
        make(&data, &keys, &size).await;
    }
    let (rows, restart, pages) = run(&data, &keys, fresh, &[PAGES, MORE_PAGES, LONG].concat()).await;
    println!("{}", table(&rows, &restart, &pages));
}

/// A week's charts (the Overview's and the Trip page's) with nothing new, and with one live sample stored before each
/// call as while a car streams (docs/plans/performance.md, "A week's chart keeps its finished days"): the first call
/// and the median of nine more, over whole days and from inside a day to inside another. On `PERF_DATA`'s folder (as
/// [`measure_pages`] made it) or a new one; the second written over is put back at the end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measurement by hand: cargo test --release -p sentry-mate measure_week_chart -- --ignored --nocapture"]
async fn measure_week_chart() {
    use engine::query::series::{SeriesQuery, series};
    let tmp = tempfile::tempdir().unwrap();
    let base = std::env::var_os("PERF_DATA").map_or_else(|| tmp.path().to_path_buf(), PathBuf::from);
    let (data, keys) = (base.join("data"), base.join("keys"));
    let end = end_ms();
    if !data.exists() {
        make(&data, &keys, &Size { smo_days: 75, history: history::Options::big(end) }).await;
    }
    let v = Arc::new(Vault::open(&data, &keys).unwrap());
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let e = engine::Engine::new(db, Store::new(can_dir(&data), v), engine::Options::default());
    e.start().unwrap();
    e.idle().await;
    let car = e.db().fleet(&db::FleetQuery { search: None, limit: 10, after: None }).unwrap().cars[0].car.id;
    let charts =
        [("Overview", "soc_pct,range_km,pack_v,pack_a", 720), ("Trip", "soc_pct,range_km,elevation_m,lat,lon", 1500)];
    let weeks =
        [("whole days", end - 7 * DAY, end), ("from inside a day", end - 8 * DAY + DAY / 4, end - DAY + 14 * DAY / 24)];
    println!("| Chart | Week | First (ms) | Nothing new (ms) | A sample stored before each (ms) |");
    println!("|---|---|---:|---:|---:|");
    for (page, fields, max_points) in charts {
        for (week, from, to) in weeks {
            let q = SeriesQuery {
                fields: fields.split(',').map(String::from).collect(),
                from_ms: Some(from),
                to_ms: Some(to),
                max_points: Some(max_points),
                ..Default::default()
            };
            let call = || {
                let t = Instant::now();
                let s = series(&e, car, &q, to).unwrap();
                assert!(s.body.values["soc_pct"].iter().any(Option::is_some), "the week holds nothing");
                t.elapsed().as_secs_f64() * 1000.0
            };
            let median = |before: &dyn Fn(u64)| {
                let mut ms: Vec<f64> = (0..9)
                    .map(|i| {
                        before(i);
                        call()
                    })
                    .collect();
                ms.sort_by(f64::total_cmp);
                ms[4]
            };
            let first = call();
            let quiet = median(&|_| {});
            // (the newest minute of the period: a sample at one second of it, another figure each time)
            let (at, smo) = (to - 60_000, model::Stream::Smo);
            let was = e.db().read_points::<model::Sample>(car, smo, at, at + 1000).unwrap();
            let stored = median(&|i| {
                let s = model::Sample { t_ms: at, soc: Some(50.0 + i as f64), ..Default::default() };
                e.db().write_points(car, smo, at, at + 1000, &[s]).unwrap();
            });
            e.db().write_points(car, smo, at, at + 1000, &was).unwrap();
            println!("| {page} | {week} | {first:.0} | {quiet:.0} | {stored:.0} |");
        }
    }
    let ended = tokio::task::spawn_blocking(move || e.stop_writers(Duration::from_secs(60))).await.unwrap();
    assert!(ended, "the engine's writers still ran a minute after it was stopped");
}

/// The folder [`measure_tracks_of_a_year`]'s own processes read.
const TRACKS_FOLDER: &str = "PERF_TRACKS_FOLDER";

/// `/tracks` over the last year alone, as Travel opens: its time with nothing kept, and the most memory the process
/// held (`VmHWM`). Each round is a process of its own that opens the folder, asks once and ends, with no server, no
/// background work and no other page in it: a peak of `measure_pages` is the whole run's. The key printed is of the
/// answer, to hold one build's against another's on the same folder (`PERF_DATA`, as [`measure_pages`] made it).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measurement by hand: cargo test --release -p sentry-mate measure_tracks_of_a_year -- --ignored --nocapture"]
async fn measure_tracks_of_a_year() {
    const ROUNDS: usize = 3;
    let open = |base: &Path| {
        let (data, keys) = (base.join("data"), base.join("keys"));
        let v = Arc::new(Vault::open(&data, &keys).unwrap());
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        engine::Engine::new(db, Store::new(can_dir(&data), v), engine::Options::default())
    };
    if let Some(base) = std::env::var_os(TRACKS_FOLDER).map(PathBuf::from) {
        // (the engine is not started: nothing works beside the answer)
        let e = open(&base);
        let car = e.db().fleet(&db::FleetQuery { search: None, limit: 10, after: None }).unwrap().cars[0].car.id;
        let end = end_ms();
        let period = engine::query::Period::new(Some(end - 365 * DAY), Some(end));
        let (_, before) = super::perf_engine::memory_mb();
        let t = Instant::now();
        let tracks = engine::query::travel::tracks(&e, &[car], &period, Some(30_000)).unwrap();
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        let (_, most) = super::perf_engine::memory_mb();
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            serde_json::to_vec(&tracks).unwrap().hash(&mut h);
            h.finish()
        };
        println!(
            "perf: a year's tracks: {ms:.0} ms, {most:.0} MB at most ({before:.0} MB before them); {} drives, {} \
             points, key {key:016x}",
            tracks.drives.len(),
            tracks.points
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let base = std::env::var_os("PERF_DATA").map_or_else(|| tmp.path().to_path_buf(), PathBuf::from);
    if !base.join("data").exists() {
        let size = Size { smo_days: 75, history: history::Options::big(end_ms()) };
        make(&base.join("data"), &base.join("keys"), &size).await;
    }
    // everything the folder waits for done first
    let e = open(&base);
    e.start().unwrap();
    e.idle().await;
    let stopping = e.clone();
    let ended = tokio::task::spawn_blocking(move || stopping.stop_writers(Duration::from_secs(60))).await.unwrap();
    assert!(ended, "the engine's writers still ran a minute after it was stopped");
    drop(e);
    let name = format!("{}::measure_tracks_of_a_year", module_path!().split_once("::").unwrap().1);
    for _ in 0..ROUNDS {
        let ended = std::process::Command::new(std::env::current_exe().unwrap())
            .args([name.as_str(), "--exact", "--ignored", "--nocapture"])
            .env(TRACKS_FOLDER, &base)
            .status()
            .unwrap();
        assert!(ended.success(), "a round failed: {ended}");
    }
}

/// A Timeline that comes back as long as it was left (Back, a live refresh): its entries in one read of 300, and in six
/// reads of 50 one after the other as the pages asked before. Both give the same rows.
///
/// `cargo test --release -p sentry-mate measure_a_long_timeline -- --ignored --nocapture`; `PERF_DATA=DIR` as above.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measurement by hand: cargo test --release -p sentry-mate measure_a_long_timeline -- --ignored --nocapture"]
async fn measure_a_long_timeline() {
    const ROUNDS: usize = 9;
    let tmp = tempfile::tempdir().unwrap();
    let base = std::env::var_os("PERF_DATA").map_or_else(|| tmp.path().to_path_buf(), PathBuf::from);
    let (data, keys) = (base.join("data"), base.join("keys"));
    let fresh = !data.exists();
    let end = end_ms();
    if fresh {
        let history = history::Options {
            days: 120,
            end_ms: end,
            seed: 3,
            drives: 450,
            charges: 170,
            drive_step_s: 2,
            teslafi_days: 30,
            api_days: 10,
            tesla_days: 0,
            tesla_sentry: false,
        };
        make(&data, &keys, &Size { smo_days: 4, history }).await;
    }
    let mut s = start(&data, &keys, fresh).await;
    let car = settled_car(&mut s.c).await;
    let path = fill("/api/v1/cars/{c}/timeline?from_ms={y}&to_ms={to}", &car, end);
    let (mut one, mut six) = (Vec::new(), Vec::new());
    // (a round more, first: it warms what the server keeps)
    for round in 0..=ROUNDS {
        let t = Instant::now();
        let r = s.c.get(&format!("{path}&limit=300")).await;
        let one_ms = t.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(r.status, 200, "{}", r.text());
        let whole = r.json()["items"].as_array().unwrap().clone();
        assert_eq!(whole.len(), 300, "the made-up history has more than 300 entries");

        let (mut rows, mut after) = (Vec::new(), String::new());
        let t = Instant::now();
        for _ in 0..6 {
            let r = s.c.get(&format!("{path}&limit=50{after}")).await;
            assert_eq!(r.status, 200, "{}", r.text());
            let page = r.json();
            rows.extend(page["items"].as_array().unwrap().iter().cloned());
            after = format!("&after={}", page["next"].as_str().unwrap_or_default());
        }
        let six_ms = t.elapsed().as_secs_f64() * 1000.0;
        // (a row still going is as long as the time it is asked at: that alone may differ)
        let still = |rows: &mut Vec<serde_json::Value>| {
            for r in rows.iter_mut().filter(|r| r["end_ms"].is_null()) {
                r["duration_ms"] = serde_json::Value::Null;
                r["parked_ms"] = serde_json::Value::Null;
            }
        };
        let mut whole = whole;
        still(&mut rows);
        still(&mut whole);
        assert_eq!(rows.len(), whole.len(), "as many entries either way");
        for (i, (x, y)) in rows.iter().zip(&whole).enumerate() {
            assert_eq!(x, y, "entry {i} is the same either way");
        }
        if round > 0 {
            one.push(one_ms);
            six.push(six_ms);
        }
    }
    for v in [&mut one, &mut six] {
        v.sort_by(f64::total_cmp);
    }
    println!(
        "perf: 300 entries of the Timeline: {:.1} ms in one read, {:.1} ms in six of 50 (the median of {ROUNDS})",
        one[ROUNDS / 2],
        six[ROUNDS / 2]
    );
    s.task.abort();
    let _ = s.task.await;
}
