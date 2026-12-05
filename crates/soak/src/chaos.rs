//! The chaos: every heavy thing an admin (or the server itself) can start, fired at random times through the real
//! HTTP API, overlapping, while the cars upload: full rebuilds (started, paused, put off, resumed, cancelled),
//! rebuilds of a period, the drives table repaired, GPS layouts changed and fitted, CAN keys assigned, moved and
//! taken away, a key made preferred, the source order changed, the server's time zone changed, years of made-up
//! TeslaMate and TeslaFi history imported into a car, a Sentry Six Manager CAN export imported, the storage
//! compacted, the heavy reads; and the server restarted every so often, gracefully or killed.

use crate::http::Web;
use crate::server::Server;
use crate::setup;
use crate::state::{Restart, S, with};
use crate::util::{Rng, Stop, nap, now_ms, stopped};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;

pub struct Chaos {
    pub web: Arc<Web>,
    pub s: S,
    pub cars: Vec<String>,
    /// Each measured car's own CAN key (made preferred now and then; never moved or taken away).
    pub own_keys: Vec<String>,
    /// The spare bridges' keys: the ones assigned, moved and taken away.
    pub spare_keys: Vec<String>,
    pub dir: PathBuf,
    pub seed: u64,
    pub import_days: u32,
    pub teslafi_months: u32,
    pub can_hours: u64,
    pub mean: Duration,
    /// Only one import runs at a time on the server; the chaos keeps to that.
    pub import_busy: AsyncMutex<()>,
    pub can_exports: std::sync::atomic::AtomicU32,
}

/// The actions and how often each is picked (weights).
const ACTIONS: &[(&str, u32)] = &[
    ("full_rebuild_all", 3),
    ("full_rebuild_car", 4),
    ("full_rebuild_pause", 2),
    ("full_rebuild_resume", 2),
    ("full_rebuild_tonight", 1),
    ("full_rebuild_cancel", 2),
    ("period_rebuild", 8),
    ("repair_drives", 3),
    ("gps_layout", 4),
    ("gps_fit", 2),
    ("key_assign", 4),
    ("key_move", 3),
    ("key_unassign", 3),
    ("key_preferred", 2),
    ("source_order", 4),
    ("server_time_zone", 2),
    ("import_teslamate", 2),
    ("import_teslafi", 2),
    ("import_can", 2),
    ("storage_compact", 1),
    ("reads", 6),
];

fn pick(rng: &mut Rng) -> &'static str {
    let total: u32 = ACTIONS.iter().map(|(_, w)| w).sum();
    let mut x = rng.below(u64::from(total)) as u32;
    for (name, w) in ACTIONS {
        if x < *w {
            return name;
        }
        x -= w;
    }
    "reads"
}

/// Fires actions until the run stops; waits up to a minute for those running then. Every action once first (in a
/// shuffled order, so a short run tries them all), then by weight.
pub async fn run(c: Arc<Chaos>, mut rng: Rng, mut stop: Stop) {
    let mut tasks = tokio::task::JoinSet::new();
    let mut first: Vec<&'static str> = ACTIONS.iter().map(|(n, _)| *n).collect();
    for i in (1..first.len()).rev() {
        first.swap(i, rng.below(i as u64 + 1) as usize);
    }
    while !nap(&mut stop, rng.wait(c.mean)).await {
        let name = first.pop().unwrap_or_else(|| pick(&mut rng));
        let arg = rng.next_u64();
        let (c2, stop2) = (c.clone(), stop.clone());
        tasks.spawn(async move { act(c2, name, arg, stop2).await });
        // (finished ones taken out, so the set stays small)
        while tasks.try_join_next().is_some() {}
    }
    let _ = tokio::time::timeout(Duration::from_secs(60), async { while tasks.join_next().await.is_some() {} }).await;
    tasks.abort_all();
}

async fn act(c: Arc<Chaos>, name: &'static str, arg: u64, stop: Stop) {
    let mut rng = Rng::new(arg);
    let car = rng.pick(&c.cars).cloned().unwrap_or_default();
    let id = with(&c.s, |sh| sh.begin(name, car.clone()));
    let outcome = match tokio::time::timeout(Duration::from_secs(3600), one(&c, name, &car, &mut rng, stop)).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => e,
        Err(_) => "timed out after an hour".into(),
    };
    with(&c.s, |sh| sh.end(id, &outcome));
}

/// What an answer means for the tally: `ok`, `refused:<code>` (a 409/422/423 the server may give), or a failure.
fn outcome(r: &crate::http::Resp) -> String {
    match r.status {
        200..=299 => "ok".into(),
        409 | 422 | 423 => format!("refused:{}", r.code()),
        s => format!("failed:{s} {}", r.code()),
    }
}

async fn one(c: &Chaos, name: &str, car: &str, rng: &mut Rng, mut stop: Stop) -> Result<String, String> {
    let w = &*c.web;
    let pw = w.password().to_string();
    let net = |e: String| format!("unreachable: {}", e.chars().take(80).collect::<String>());
    Ok(match name {
        "full_rebuild_all" | "full_rebuild_car" => {
            let path = if name == "full_rebuild_all" {
                "/api/v1/system/full-rebuild".to_string()
            } else {
                format!("/api/v1/cars/{car}/full-rebuild")
            };
            let r = w.send("POST", &path, json!({ "confirm_password": pw })).await.map_err(net)?;
            let o = outcome(&r);
            if o == "ok" {
                // the action stays "running" while the run does (a stall report lists it)
                follow_full(w, &mut stop).await;
            }
            o
        }
        "full_rebuild_pause" | "full_rebuild_resume" | "full_rebuild_tonight" => {
            let when = match name {
                "full_rebuild_pause" => "pause",
                "full_rebuild_tonight" => "tonight",
                _ => "now",
            };
            outcome(&w.send("PATCH", "/api/v1/system/full-rebuild", json!({ "when": when })).await.map_err(net)?)
        }
        "full_rebuild_cancel" => {
            outcome(&w.send("DELETE", "/api/v1/system/full-rebuild", json!({})).await.map_err(net)?)
        }
        "period_rebuild" => {
            let now = now_ms();
            let back = 3_600_000 * (1 + rng.below(72));
            let body = json!({ "from_ms": now.saturating_sub(back), "to_ms": now });
            outcome(&w.send("POST", &format!("/api/v1/cars/{car}/rebuild"), body).await.map_err(net)?)
        }
        "repair_drives" => outcome(
            &w.send("POST", &format!("/api/v1/cars/{car}/repair"), json!({ "table": "drives" })).await.map_err(net)?,
        ),
        "gps_layout" => {
            let layout =
                if rng.chance(0.5) { Value::Null } else { json!("lat 0|28@1- (1e-06,0); lon 28|28@1- (1e-06,0)") };
            outcome(
                &w.send("PUT", &format!("/api/v1/cars/{car}/gps-layout"), json!({ "layout": layout }))
                    .await
                    .map_err(net)?,
            )
        }
        "gps_fit" => {
            let days = 1 + rng.below(30);
            outcome(
                &w.send("POST", &format!("/api/v1/cars/{car}/gps-layout/fit"), json!({ "days": days }))
                    .await
                    .map_err(net)?,
            )
        }
        "key_assign" | "key_move" | "key_unassign" => {
            let keys = setup::can_keys(w).await.map_err(net)?;
            let spare: Vec<(String, Option<String>)> =
                keys.into_iter().filter(|(k, _)| c.spare_keys.contains(k)).collect();
            let (want_car, pool): (Option<String>, Vec<&(String, Option<String>)>) = match name {
                "key_assign" => (Some(car.to_string()), spare.iter().filter(|(_, c)| c.is_none()).collect()),
                "key_move" => (
                    Some(car.to_string()),
                    spare.iter().filter(|(_, x)| x.is_some() && x.as_deref() != Some(car)).collect(),
                ),
                _ => (None, spare.iter().filter(|(_, c)| c.is_some()).collect()),
            };
            let Some((key, _)) = rng.pick(&pool).copied() else { return Ok("refused:no_key_to_change".into()) };
            let body = json!({ "car": want_car });
            outcome(&w.send("PATCH", &format!("/api/v1/can-keys/{key}"), body).await.map_err(net)?)
        }
        "key_preferred" => {
            let i = c.cars.iter().position(|x| x == car).unwrap_or(0);
            let Some(key) = c.own_keys.get(i) else { return Ok("refused:no_key".into()) };
            let body = json!({ "car": car, "preferred": true });
            outcome(&w.send("PATCH", &format!("/api/v1/can-keys/{key}"), body).await.map_err(net)?)
        }
        "source_order" => {
            let mut words = vec!["smo", "tesla_api", "teslafi_api", "teslamate_local"];
            for i in (1..words.len()).rev() {
                words.swap(i, rng.below(i as u64 + 1) as usize);
            }
            let order = if rng.chance(0.25) { Value::Null } else { json!(words) };
            patch_versioned(w, &format!("/api/v1/cars/{car}/settings"), json!({ "source_order": order }))
                .await
                .map_err(net)?
        }
        "server_time_zone" => {
            let z = *rng
                .pick(&["UTC", "America/Chicago", "Europe/Berlin", "Asia/Tokyo", "Australia/Adelaide"])
                .unwrap_or(&"UTC");
            patch_versioned(w, "/api/v1/settings", json!({ "default_time_zone": z })).await.map_err(net)?
        }
        "import_teslamate" | "import_teslafi" | "import_can" => {
            let Ok(_one) = c.import_busy.try_lock() else { return Ok("refused:import_running(here)".into()) };
            import(c, name, car, rng, &mut stop).await?
        }
        "storage_compact" => outcome(&w.send("POST", "/api/v1/system/storage/compact", json!({})).await.map_err(net)?),
        _ => {
            // the heavy reads pages make: each car's health, firmware, storage, timeline; the system's
            let now = now_ms();
            let day = 86_400_000;
            let paths = [
                format!("/api/v1/cars/{car}/health"),
                format!("/api/v1/cars/{car}/firmware"),
                format!("/api/v1/cars/{car}/storage"),
                format!("/api/v1/cars/{car}/timeline?from_ms={}&to_ms={now}", now.saturating_sub(7 * day)),
                format!("/api/v1/cars/{car}/drives?limit=100"),
                format!("/api/v1/cars/{car}/overlaps"),
                "/api/v1/system/health".into(),
                "/api/v1/system/storage".into(),
                "/api/v1/integrations/overview".into(),
            ];
            let mut bad = Vec::new();
            for p in paths {
                match w.get(&p).await {
                    Ok(r) if r.ok() || r.status == 404 => {}
                    Ok(r) => bad.push(format!("{} {}", r.status, p.split('?').next().unwrap_or(&p))),
                    Err(e) => return Err(net(e)),
                }
            }
            if bad.is_empty() { "ok".into() } else { format!("failed:{}", bad.join(", ")) }
        }
    })
}

/// A PATCH of a resource with a `version`: read, then written with the version read (once more when it changed
/// meanwhile).
async fn patch_versioned(w: &Web, path: &str, mut change: Value) -> crate::util::Res<String> {
    let mut last = String::new();
    for _ in 0..2 {
        let r = w.get(path).await?;
        if !r.ok() {
            return Ok(outcome(&r));
        }
        change["version"] = r.json()["version"].clone();
        let r = w.send("PATCH", path, change.clone()).await?;
        last = outcome(&r);
        if r.code() != "stale_version" {
            break;
        }
    }
    Ok(last)
}

/// Keeps the action open while a full rebuild runs (at most 30 minutes).
async fn follow_full(w: &Web, stop: &mut Stop) {
    for _ in 0..360 {
        if nap(stop, Duration::from_secs(5)).await {
            return;
        }
        match w.get("/api/v1/system/full-rebuild").await {
            Ok(r) if r.ok() && r.json()["state"] != "running" => return,
            _ => {}
        }
    }
}

async fn import(c: &Chaos, name: &str, car: &str, rng: &mut Rng, stop: &mut Stop) -> Result<String, String> {
    let w = &*c.web;
    let seed = c.seed.wrapping_add(rng.below(4));
    let (files, start): (Vec<(String, PathBuf)>, Value) = match name {
        "import_teslamate" => {
            let p = setup::teslamate_dump(&c.dir, seed, 1, c.import_days).await?;
            (vec![("made-up-teslamate.sql".into(), p)], json!({ "currency": "EUR" }))
        }
        "import_teslafi" => {
            let f = setup::teslafi_months(&c.dir, seed, c.teslafi_months).await?;
            (f, json!({ "time_zone": "UTC" }))
        }
        _ => {
            // a new key every time (an export of logs already here would only be skipped)
            let n = c.can_exports.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let start = now_ms().saturating_sub(3 * 86_400_000);
            let (p, _key) = setup::can_export(&c.dir, c.seed, 20_000 + n, start - start % 60_000, c.can_hours).await?;
            (vec![("made-up-can-export.zip".into(), p)], json!({}))
        }
    };
    let id = match setup::upload_import(w, &files, stop).await {
        Ok(id) => id,
        Err(e) if e.contains("import_running") => return Ok("refused:import_running".into()),
        Err(e) => return Err(format!("failed:upload {}", e.chars().take(120).collect::<String>())),
    };
    let ready = setup::wait_import(w, &id, &["ready"], Duration::from_secs(1800), stop, None).await;
    if let Err(e) = ready {
        let _ = w.call("DELETE", &format!("/api/v1/imports/{id}"), None, Duration::from_secs(60)).await;
        return Err(format!("failed:check {}", e.chars().take(120).collect::<String>()));
    }
    // every imported car into the car this action picked: its history merged under the live one
    if name != "import_can" {
        let cars = w.get(&format!("/api/v1/imports/{id}/cars")).await?.json();
        let items: Vec<Value> = cars["items"]
            .as_array()
            .into_iter()
            .flatten()
            .take(1)
            .map(|x| json!({ "tm_car": x["tm_car"], "match": car }))
            .collect();
        let r = w.send("PUT", &format!("/api/v1/imports/{id}/cars"), json!({ "items": items })).await?;
        if !r.ok() {
            let _ = w.call("DELETE", &format!("/api/v1/imports/{id}"), None, Duration::from_secs(60)).await;
            return Ok(outcome(&r));
        }
    }
    let r = w.send("POST", &format!("/api/v1/imports/{id}/start"), start.clone()).await?;
    if !r.ok() {
        return Ok(outcome(&r));
    }
    match setup::wait_import(w, &id, &["done"], Duration::from_secs(3000), stop, Some(&start)).await {
        Ok(_) => Ok("ok".into()),
        Err(e) if e == "stopped" => Ok("stopped".into()),
        Err(e) => Err(format!("failed:{}", e.chars().take(160).collect::<String>())),
    }
}

/// Restarts the server every so often (a mean of `mean`): a graceful stop (SIGTERM, as `docker stop`) or a kill
/// (SIGKILL), at random, then waits for it to listen again.
pub async fn restarts(server: Arc<AsyncMutex<Server>>, s: S, mean: Duration, mut rng: Rng, mut stop: Stop) {
    while !nap(&mut stop, rng.wait(mean)).await {
        let kill = rng.chance(0.5);
        let kind = if kill { "kill" } else { "graceful" };
        let at = now_ms();
        with(&s, |sh| sh.down_since = Some(at));
        let id = with(&s, |sh| sh.begin(if kill { "restart_kill" } else { "restart_graceful" }, String::new()));
        let mut srv = server.lock().await;
        let took = srv.stop(kill).await;
        let started = srv.start();
        let ready = match started {
            Ok(()) => srv.wait_ready(Duration::from_secs(600)).await,
            Err(e) => Err(e),
        };
        drop(srv);
        let up = now_ms();
        with(&s, |sh| {
            sh.down_since = None;
            sh.last_up_ms = up;
            sh.restarts.push(Restart { kind, at_ms: at, stop_ms: took.as_millis() as u64, down_ms: up - at });
            sh.end(id, if ready.is_ok() { "ok" } else { "failed:did not start again" });
            if let Err(e) = &ready {
                sh.note(format!("restart: {e}"));
            }
        });
        if ready.is_err() || stopped(&stop) {
            return;
        }
    }
}
