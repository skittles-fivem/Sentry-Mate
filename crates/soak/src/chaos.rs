//! The chaos: every heavy thing an admin (or the server itself) can start, fired at random times through the real
//! HTTP API, overlapping, while the cars upload: full rebuilds (and inside one under way: paused and resumed, put
//! off and started again, cancelled, or the server restarted under it), rebuilds of a period, the drives table
//! repaired, GPS layouts changed and fitted, CAN keys assigned, moved and taken away, a key made preferred, the source
//! order changed, the server's time zone changed, years of made-up TeslaMate and TeslaFi history ending now imported
//! into a car (a new seed each), a Sentry Six Manager CAN export imported, the storage compacted, the heavy reads;
//! and the server restarted every so often, gracefully or killed.

use crate::http::Web;
use crate::server::Server;
use crate::setup;
use crate::state::{OpenRestart, Restart, S, with};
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
    /// Each measured car's bridge's uploader (a CAN export's key is sent from the car's address before its import).
    pub uploaders: Vec<Arc<crate::feed::Uploader>>,
    /// Only one import runs at a time on the server; the chaos keeps to that (an import waits its turn).
    pub import_busy: AsyncMutex<()>,
    pub can_exports: std::sync::atomic::AtomicU32,
    /// Each import's own seed (a new one every time: an import of data already here would only be skipped).
    pub import_seq: std::sync::atomic::AtomicU64,
    /// Asks the restarts for one now (a restart inside a full rebuild); `None` without restarts.
    pub restart_now: Option<Arc<tokio::sync::Notify>>,
    /// A full rebuild is followed this long at most (the run's length).
    pub follow_limit: Duration,
}

/// The actions and how often each is picked (weights).
const ACTIONS: &[(&str, u32)] = &[
    // (paused, resumed, put off and cancelled inside one under way: see `follow_full`)
    ("full_rebuild_all", 4),
    ("full_rebuild_car", 4),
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

/// The import kinds: one runs at a time, so the one picked is the kind that ended (well or failed) or is under way
/// or waiting its turn the fewest times (then the one started the fewest): each gets its turn however long another
/// takes, one that keeps failing does not take every turn, and one that never ends does not queue up behind itself.
const IMPORTS: &[&str] = &["import_teslamate", "import_teslafi", "import_can"];

fn fewest_ok_import(s: &S) -> &'static str {
    with(s, |sh| {
        IMPORTS
            .iter()
            .copied()
            .min_by_key(|k| {
                let now = sh.running.values().filter(|r| r.name == *k).count() as u64;
                sh.actions.get(*k).map_or((now, 0), |a| (a.ok + a.failed + now, a.started))
            })
            .unwrap_or("import_teslamate")
    })
}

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
        let mut name = first.pop().unwrap_or_else(|| pick(&mut rng));
        if IMPORTS.contains(&name) {
            name = fewest_ok_import(&c.s);
        }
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
    let outcome = match tokio::time::timeout(
        c.follow_limit.max(Duration::from_secs(3600)) + Duration::from_secs(600),
        one(&c, id, name, &car, &mut rng, stop),
    )
    .await
    {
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

async fn one(c: &Chaos, id: u64, name: &str, car: &str, rng: &mut Rng, mut stop: Stop) -> Result<String, String> {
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
            if o != "ok" {
                return Ok(o);
            }
            // the action stays "running" while the run does (a stall report lists it); how the run ended
            match follow_full(c, rng, &mut stop).await {
                Ok(o) | Err(o) => o,
            }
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
            // (waits its turn: one import at a time; refused only after half an hour of waiting. Listed as waiting
            // meanwhile, and timed from when it began)
            with(&c.s, |sh| sh.waiting(id));
            let _one = tokio::select! {
                g = tokio::time::timeout(Duration::from_secs(1800), c.import_busy.lock()) => match g {
                    Ok(g) => g,
                    Err(_) => return Ok("refused:import_running(here, 30 min)".into()),
                },
                _ = stop.changed() => return Ok("stopped:waiting for its turn".into()),
            };
            with(&c.s, |sh| sh.began(id));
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

/// Follows a full rebuild until it ends (or the run does), and acts inside it as an admin may while it runs: after a
/// while, at random, pauses it and resumes it, puts it off until tonight and starts it now again, cancels it, or has
/// the server restarted under it (then pauses and resumes it once it is back), or lets it be. Each such step is an
/// action of its own in the tally. How the run ended: `ok` (done), `refused:cancelled` (cancelled here), `stopped`
/// (still running when the run ended), else a failure.
async fn follow_full(c: &Chaos, rng: &mut Rng, stop: &mut Stop) -> Result<String, String> {
    let w = &*c.web;
    let t0 = tokio::time::Instant::now();
    let act_after = Duration::from_secs(20 + rng.below(160));
    let plan = rng.below(6);
    let mut acted = false;
    let mut cancelled = false;
    loop {
        if nap(stop, Duration::from_secs(5)).await {
            return Ok("stopped:still running at the end".into());
        }
        if t0.elapsed() > c.follow_limit {
            return Ok("stopped:followed for the run's length".into());
        }
        let st = match w.get("/api/v1/system/full-rebuild").await {
            Ok(r) if r.ok() => r.json(),
            _ => continue,
        };
        match st["state"].as_str().unwrap_or("") {
            "running" => {}
            "done" => return Ok("ok".into()),
            "cancelled" if cancelled => return Ok("refused:cancelled".into()),
            other => return Err(format!("failed:{other} {}", st["error"].as_str().unwrap_or("")).trim().to_string()),
        }
        if acted || t0.elapsed() < act_after {
            continue;
        }
        acted = true;
        let wait = Duration::from_secs(10 + rng.below(80));
        match plan {
            0 => {
                when(c, "full_rebuild_pause", "pause").await;
                nap(stop, wait).await;
                when(c, "full_rebuild_resume", "now").await;
            }
            1 => {
                when(c, "full_rebuild_tonight", "tonight").await;
                nap(stop, wait).await;
                when(c, "full_rebuild_resume", "now").await;
            }
            2 => {
                let id = with(&c.s, |sh| sh.begin("full_rebuild_cancel", String::new()));
                let o = match w.send("DELETE", "/api/v1/system/full-rebuild", json!({})).await {
                    Ok(r) => outcome(&r),
                    Err(e) => format!("unreachable: {}", e.chars().take(80).collect::<String>()),
                };
                cancelled = o == "ok";
                with(&c.s, |sh| sh.end(id, &o));
            }
            3 | 4 if c.restart_now.is_some() => {
                // a restart under it (it resumes on boot), then a pause and a resume once the server is back
                let id = with(&c.s, |sh| sh.begin("full_rebuild_restart", String::new()));
                let before = with(&c.s, |sh| sh.restarts.len());
                if let Some(n) = &c.restart_now {
                    n.notify_one();
                }
                let back = async {
                    while with(&c.s, |sh| sh.restarts.len()) == before {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                };
                let o = match tokio::time::timeout(Duration::from_secs(900), back).await {
                    Ok(()) => "ok",
                    Err(_) => "failed:the restart did not happen in 15 min",
                };
                with(&c.s, |sh| sh.end(id, o));
                if plan == 4 {
                    nap(stop, Duration::from_secs(5)).await;
                    when(c, "full_rebuild_pause", "pause").await;
                    nap(stop, wait).await;
                    when(c, "full_rebuild_resume", "now").await;
                }
            }
            _ => {}
        }
    }
}

/// `PATCH /system/full-rebuild { when }`, as an action of its own.
async fn when(c: &Chaos, name: &str, when: &str) {
    let id = with(&c.s, |sh| sh.begin(name, String::new()));
    let o = match c.web.send("PATCH", "/api/v1/system/full-rebuild", json!({ "when": when })).await {
        Ok(r) => outcome(&r),
        Err(e) => format!("unreachable: {}", e.chars().take(80).collect::<String>()),
    };
    with(&c.s, |sh| sh.end(id, &o));
}

/// How long an import's call that got no answer (the server down: a restart the chaos made) is sent again.
const IMPORT_DOWN_MAX: Duration = Duration::from_secs(180);

/// An import's call sent until it gets an answer, within [`IMPORT_DOWN_MAX`] (or the run stopping).
async fn answered(
    w: &Web,
    method: &str,
    path: &str,
    body: Option<&Value>,
    stop: &mut Stop,
) -> Result<crate::http::Resp, String> {
    let t0 = std::time::Instant::now();
    loop {
        match w.call(method, path, body, Duration::from_secs(300)).await {
            Ok(r) => return Ok(r),
            Err(e) => {
                if t0.elapsed() > IMPORT_DOWN_MAX || nap(stop, Duration::from_millis(500)).await {
                    return Err(e);
                }
            }
        }
    }
}

/// A checked import's cars matched (TeslaMate, TeslaFi) and the import started. `Err`: a call that got no answer;
/// `Ok(Err)`: an answer that ends the action (its outcome).
async fn start_checked(
    w: &Web,
    name: &str,
    id: &str,
    car: &str,
    start: &Value,
    stop: &mut Stop,
) -> Result<Result<(), String>, String> {
    // every imported car into the car this action picked: its history merged under the live one
    if name != "import_can" {
        let cars = answered(w, "GET", &format!("/api/v1/imports/{id}/cars"), None, stop).await?;
        if !cars.ok() {
            return Ok(Err(outcome(&cars)));
        }
        let items: Vec<Value> = cars.json()["items"]
            .as_array()
            .into_iter()
            .flatten()
            .take(1)
            .map(|x| json!({ "tm_car": x["tm_car"], "match": car }))
            .collect();
        let body = json!({ "items": items });
        let r = answered(w, "PUT", &format!("/api/v1/imports/{id}/cars"), Some(&body), stop).await?;
        if !r.ok() {
            return Ok(Err(outcome(&r)));
        }
    }
    let r = answered(w, "POST", &format!("/api/v1/imports/{id}/start"), Some(start), stop).await?;
    if r.ok() {
        return Ok(Ok(()));
    }
    // (a start sent again after a restart lost the first one's answer finds the import started)
    let now = answered(w, "GET", &format!("/api/v1/imports/{id}"), None, stop).await?;
    if now.ok() && matches!(now.json()["status"].as_str(), Some("importing" | "done")) {
        return Ok(Ok(()));
    }
    Ok(Err(outcome(&r)))
}

/// An import this action gave up on deleted, so the server's one import slot is free for the next.
async fn forget_import(w: &Web, id: &str, stop: &mut Stop) {
    let _ = answered(w, "DELETE", &format!("/api/v1/imports/{id}"), None, stop).await;
}

async fn import(c: &Chaos, name: &str, car: &str, _rng: &mut Rng, stop: &mut Stop) -> Result<String, String> {
    let w = &*c.web;
    // a new seed every time, the data ending now (over the live day and the history the cars have)
    let n = c.import_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let seed = c.seed.wrapping_mul(1000).wrapping_add(100 + n);
    let now = now_ms();
    let (files, start): (Vec<(String, PathBuf)>, Value) = match name {
        "import_teslamate" => {
            let p = setup::teslamate_dump_ending(&c.dir, seed, 1, c.import_days, now).await?;
            (vec![("made-up-teslamate.sql".into(), p)], json!({ "currency": "EUR" }))
        }
        "import_teslafi" => {
            let f = setup::teslafi_months_ending(&c.dir, seed, c.teslafi_months, now).await?;
            (f, json!({ "time_zone": "UTC" }))
        }
        _ => {
            // a new key every time (an export of logs already here would only be skipped), ending now, tied to the
            // picked car first, so its logs land in that car's live day beside its own key's: its first log sent by
            // a bridge with a token for a new car (the key then waits for a car, as a new bridge's does; a car's own
            // token takes only that car's key), then the key assigned to the car as an admin does on Settings → Cars
            let n = c.can_exports.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let start = now.saturating_sub(c.can_hours * 3_600_000);
            let (p, key, first) =
                setup::can_export(&c.dir, seed, 20_000 + n, start - start % 60_000, c.can_hours).await?;
            let i = c.cars.iter().position(|x| x == car).unwrap_or(0);
            if let (Some(log), Some(up)) = (first, c.uploaders.get(i)) {
                let tied = async {
                    let token = setup::new_car_token(w).await?;
                    up.deliver(&token, &log.name, &log.bytes, &c.s, stop, |_| {}).await?;
                    up.deliver(&token, &log.sidecar_name(), &log.sidecar_bytes(), &c.s, stop, |_| {}).await
                };
                if let Err(e) = tied.await {
                    let _ = std::fs::remove_file(&p);
                    return Err(format!("failed:tying the key to {car}: {e}"));
                }
            }
            // (the key is known once the server judged the log: a moment after it was stored)
            let mut r = w.send("PATCH", &format!("/api/v1/can-keys/{key}"), json!({ "car": car })).await?;
            for _ in 0..10 {
                if r.ok() || r.code() != "no_such_key" {
                    break;
                }
                nap(stop, Duration::from_secs(1)).await;
                r = w.send("PATCH", &format!("/api/v1/can-keys/{key}"), json!({ "car": car })).await?;
            }
            if !r.ok() {
                let _ = std::fs::remove_file(&p);
                return Err(format!("failed:assigning the key to {car}: {} {}", r.status, r.code()));
            }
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
        forget_import(w, &id, stop).await;
        return Err(format!("failed:check {}", e.chars().take(120).collect::<String>()));
    }
    // From here the server holds this import's one slot, so a failure deletes the job (a job left ready would hold
    // the slot for 2 h and every later import would be refused), and a call that got no answer (a restart the chaos
    // made) is sent again once the server is back.
    match start_checked(w, name, &id, car, &start, stop).await {
        Ok(Ok(())) => {}
        Ok(Err(answered)) => {
            forget_import(w, &id, stop).await;
            return Ok(answered);
        }
        Err(e) => {
            forget_import(w, &id, stop).await;
            return Err(format!("failed:no answer {}", e.chars().take(120).collect::<String>()));
        }
    }
    let done = match setup::wait_import(w, &id, &["done"], Duration::from_secs(3000), stop, Some(&start)).await {
        Ok(_) => Ok("ok".into()),
        Err(e) if e == "stopped" => Ok("stopped".into()),
        Err(e) => Err(format!("failed:{}", e.chars().take(160).collect::<String>())),
    };
    // (each import's files are its own: not kept)
    for (_, p) in &files {
        let _ = std::fs::remove_file(p);
    }
    done
}

/// Restarts the server every so often (a mean of `mean`, or never with `None`), and when a full rebuild asks for
/// one (`now`): a graceful stop (SIGTERM, as `docker stop`) or a kill (SIGKILL), at random, then waits for it to
/// listen again.
pub async fn restarts(
    server: Arc<AsyncMutex<Server>>,
    s: S,
    mean: Option<Duration>,
    now: Arc<tokio::sync::Notify>,
    mut rng: Rng,
    mut stop: Stop,
) {
    loop {
        let wait = mean.map_or(Duration::from_secs(365 * 86_400), |m| rng.wait(m));
        let why = tokio::select! {
            stopped = nap(&mut stop, wait) => { if stopped { return; } "chaos" }
            () = now.notified() => "inside a full rebuild",
        };
        let kill = rng.chance(0.5);
        let kind = if kill { "kill" } else { "graceful" };
        let at = now_ms();
        with(&s, |sh| sh.down_since = Some(at));
        let id = with(&s, |sh| sh.begin(if kill { "restart_kill" } else { "restart_graceful" }, why.to_string()));
        // (kept until the server listens again: one still under way when the run ends is recorded then)
        with(&s, |sh| sh.open_restart = Some(OpenRestart { kind, why, at_ms: at, id }));
        let mut srv = server.lock().await;
        let (took, needed_kill) = srv.stop(kill).await;
        let started = srv.start();
        let ready = match started {
            Ok(()) => srv.wait_ready(Duration::from_secs(600)).await,
            Err(e) => Err(e),
        };
        drop(srv);
        let up = now_ms();
        with(&s, |sh| {
            sh.down_since = None;
            sh.open_restart = None;
            sh.last_up_ms = up;
            let r = Restart {
                kind,
                why,
                at_ms: at,
                stop_ms: took.as_millis() as u64,
                down_ms: up - at,
                needed_kill,
                failed: ready.is_err(),
            };
            if r.bad(sh.rules.restart_max_ms) {
                sh.note(format!(
                    "restart {}: too long ({:.1} s to listen again, stop {:.1} s{})",
                    sh.restarts.len() + 1,
                    r.down_ms as f64 / 1000.0,
                    r.stop_ms as f64 / 1000.0,
                    if needed_kill { ", SIGTERM needed the kill" } else { "" }
                ));
            }
            sh.restarts.push(r);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_import_kind_picked_is_the_one_ended_or_under_way_the_fewest_times() {
        let s = crate::state::shared();
        // none yet: the first
        assert_eq!(fewest_ok_import(&s), "import_teslamate");
        with(&s, |sh| {
            for k in ["import_teslamate", "import_teslafi"] {
                let id = sh.begin(k, String::new());
                sh.end(id, "ok");
            }
            // a CAN import that never ends, under way
            sh.begin("import_can", String::new());
        });
        // each has one (ended or under way): the one started the fewest... all once, so the first
        assert_eq!(fewest_ok_import(&s), "import_teslamate");
        with(&s, |sh| {
            // one more waiting its turn behind it: the CAN kind is not picked again
            sh.begin("import_can", String::new());
            let id = sh.begin("import_teslamate", String::new());
            sh.end(id, "failed:check");
        });
        assert_eq!(fewest_ok_import(&s), "import_teslafi");
    }
}
