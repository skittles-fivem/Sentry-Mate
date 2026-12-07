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
use crate::state::{LEAKED_IMPORT, OpenRestart, Restart, S, with};
use crate::util::{Rng, Stop, lk, nap, now_ms, stopped};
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

async fn act(c: Arc<Chaos>, name: &'static str, arg: u64, mut stop: Stop) {
    let mut rng = Rng::new(arg);
    let car = rng.pick(&c.cars).cloned().unwrap_or_default();
    let id = with(&c.s, |sh| sh.begin(name, car.clone()));
    // An import first waits its turn (one at a time; refused only after half an hour of waiting), outside the
    // action's time limit. Listed as waiting meanwhile, and timed from when it began.
    let _turn = if IMPORTS.contains(&name) {
        with(&c.s, |sh| sh.waiting(id));
        let turn = tokio::select! {
            g = tokio::time::timeout(Duration::from_secs(1800), c.import_busy.lock()) => g.ok(),
            _ = stop.changed() => {
                with(&c.s, |sh| sh.end(id, "stopped:waiting for its turn"));
                return;
            }
        };
        let Some(turn) = turn else {
            with(&c.s, |sh| sh.end(id, "refused:import_running(here, 30 min)"));
            return;
        };
        with(&c.s, |sh| sh.began(id));
        Some(turn)
    } else {
        None
    };
    let held = Held { web: c.web.clone(), id: std::sync::Mutex::new(None) };
    let outcome = match tokio::time::timeout(
        c.follow_limit.max(Duration::from_secs(3600)) + Duration::from_secs(600),
        one(&c, name, &car, &mut rng, &held, stop),
    )
    .await
    {
        Ok(Ok(o) | Err(o)) => o,
        // (an import cut off here gives the server's import slot back before the next import takes its turn)
        Err(_) => match held.forget().await {
            Some(gone) => format!("timed out after an hour (its import: {gone})"),
            None => "timed out after an hour".into(),
        },
    };
    with(&c.s, |sh| sh.end(id, &outcome));
}

/// The import job an action made, as long as it may hold the server's one import slot (until it is done or failed,
/// or deleted here). Dropped while it still may (the action aborted as the run ended, or a panic), it is deleted then,
/// in a task of its own.
struct Held {
    web: Arc<Web>,
    id: std::sync::Mutex<Option<String>>,
}

impl Held {
    fn hold(&self, id: &str) {
        *lk(&self.id) = Some(id.to_string());
    }

    /// The job holds the slot no more (done or failed): nothing to delete.
    fn release(&self) {
        lk(&self.id).take();
    }

    /// The job deleted now ([`setup::forget_import`]): what was done, or None when none was held. Held until the
    /// delete is through, so one cut off (the action's time limit, or the run ending) is deleted again, by the next
    /// `forget` or on drop.
    async fn forget(&self) -> Option<String> {
        let id = lk(&self.id).clone()?;
        let gone = setup::forget_import(&self.web, &id).await;
        let mut held = lk(&self.id);
        if held.as_deref() == Some(id.as_str()) {
            held.take();
        }
        Some(gone)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let Some(id) = lk(&self.id).take() else { return };
        let web = self.web.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { setup::forget_import(&web, &id).await });
        }
    }
}

/// The made-up files an import sends, removed however it ends (each import's files are its own: not kept).
#[derive(Default)]
struct Scratch(Vec<PathBuf>);

impl Drop for Scratch {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// What an answer means for the tally: `ok`, `refused:<code>` (a 409/422/423 the server may give), or a failure.
fn outcome(r: &crate::http::Resp) -> String {
    match r.status {
        200..=299 => "ok".into(),
        409 | 422 | 423 => format!("refused:{}", r.code()),
        s => format!("failed:{s} {}", r.code()),
    }
}

async fn one(c: &Chaos, name: &str, car: &str, rng: &mut Rng, held: &Held, mut stop: Stop) -> Result<String, String> {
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
        // (its turn taken in `act`)
        "import_teslamate" | "import_teslafi" | "import_can" => import(c, name, car, held, &mut stop).await?,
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

/// How a checked import's start went ([`start_checked`]).
#[derive(Debug, PartialEq)]
enum Started {
    Yes,
    /// An answer that ends the action (its outcome): the job still holds the import slot.
    Answered(String),
    /// The import failed (its outcome): it holds the slot no more, and is kept as evidence.
    Failed(String),
    /// The run stopped first: not started.
    Stopped,
}

/// A checked import's cars matched (TeslaMate, TeslaFi) and the import started, its calls sent again through a
/// restart or a `503` ([`setup::answered`]). `Err`: a call that got no answer. Nothing more is sent once the run stops.
async fn start_checked(
    w: &Web,
    name: &str,
    id: &str,
    car: &str,
    start: &Value,
    stop: &mut Stop,
) -> Result<Started, String> {
    // every imported car into the car this action picked: its history merged under the live one
    if name != "import_can" {
        let cars = setup::answered(w, "GET", &format!("/api/v1/imports/{id}/cars"), None, stop).await?;
        if !cars.ok() {
            return Ok(Started::Answered(outcome(&cars)));
        }
        let items: Vec<Value> = cars.json()["items"]
            .as_array()
            .into_iter()
            .flatten()
            .take(1)
            .map(|x| json!({ "tm_car": x["tm_car"], "match": car }))
            .collect();
        if stopped(stop) {
            return Ok(Started::Stopped);
        }
        let body = json!({ "items": items });
        let r = setup::answered(w, "PUT", &format!("/api/v1/imports/{id}/cars"), Some(&body), stop).await?;
        if !r.ok() {
            return Ok(Started::Answered(outcome(&r)));
        }
    }
    if stopped(stop) {
        return Ok(Started::Stopped);
    }
    let r = setup::answered(w, "POST", &format!("/api/v1/imports/{id}/start"), Some(start), stop).await?;
    if r.ok() {
        return Ok(Started::Yes);
    }
    // (a start sent again after a restart lost the first one's answer finds the import started; or it failed)
    let now = setup::answered(w, "GET", &format!("/api/v1/imports/{id}"), None, stop).await?;
    if now.ok() {
        let j = now.json();
        match j["status"].as_str() {
            Some("importing" | "done") => return Ok(Started::Yes),
            Some("failed") => return Ok(Started::Failed(failed(&setup::failed_words(id, &j), 160))),
            _ => {}
        }
    }
    Ok(Started::Answered(outcome(&r)))
}

/// `failed:` and the start of `e`.
fn failed(e: &str, chars: usize) -> String {
    format!("failed:{}", e.chars().take(chars).collect::<String>())
}

/// The server refused a new import as another holds its one import slot (`409 import_running`): with the chaos
/// running one import at a time, that one was left behind (a leak). The imports holding the slot are named and
/// deleted (so the next import may run), and the failure noted: its outcome.
async fn leaked(c: &Chaos, name: &str) -> String {
    let what = match setup::clear_unfinished(&c.web).await {
        Ok(v) if v.is_empty() => "none held it when looked at after".to_string(),
        Ok(v) => format!("left behind: {}", v.join("; ")),
        Err(e) => format!("the imports not read: {}", e.chars().take(80).collect::<String>()),
    };
    with(&c.s, |sh| sh.note(format!("{name}: refused, another import held the server's import slot ({what})")));
    format!("{LEAKED_IMPORT} ({what})")
}

/// Why a chaos import was not made ([`make_import`]).
#[derive(Debug, PartialEq)]
enum NotMade {
    /// The run stopped first.
    Stopped,
    /// `409 import_running`: another import holds the server's one import slot.
    Running,
    /// Its outcome (a failure).
    Failed(String),
}

/// A chaos import made ([`setup::create_import`]), and the imports deleted on the way. A call that got no answer (a
/// restart dropped the connection) may have made the import all the same: this action holds the import turn, so one
/// holding the slot now is that one, deleted, and the import made again once it is gone (never two), within
/// [`setup::IMPORT_DOWN_MAX`].
async fn make_import(
    w: &Web,
    files: &[(String, PathBuf)],
    stop: &Stop,
) -> Result<(setup::Created, Vec<String>), NotMade> {
    let t0 = std::time::Instant::now();
    let mut cleared = Vec::new();
    loop {
        let e = match setup::create_import(w, files, stop).await {
            Ok(m) => return Ok((m, cleared)),
            Err(_) if stopped(stop) => return Err(NotMade::Stopped),
            Err(e) if e.contains("import_running") => return Err(NotMade::Running),
            Err(e) => e,
        };
        let left = setup::clear_unfinished(w).await;
        if let Ok(v) = &left {
            cleared.extend(v.iter().cloned());
        }
        if e.starts_with(setup::NO_ANSWER) && left.is_ok() && t0.elapsed() < setup::IMPORT_DOWN_MAX {
            if stopped(stop) {
                return Err(NotMade::Stopped);
            }
            tokio::time::sleep(setup::DOWN_RETRY).await;
            continue;
        }
        let made =
            if cleared.is_empty() { String::new() } else { format!(" (made all the same: {})", cleared.join("; ")) };
        let unknown = match left {
            Ok(_) => String::new(),
            Err(x) => format!(" (whether it was made not known: {})", x.chars().take(80).collect::<String>()),
        };
        return Err(NotMade::Failed(format!("{}{made}{unknown}", failed(&format!("upload {e}"), 120))));
    }
}

/// One import, as the Import page does it: made-up files made (removed however it ends), uploaded, checked, its cars
/// matched and started, and waited for. Once the server made the job, the job holds its one import slot: an import
/// given up on deletes it ([`Held`]), and the run stopping ends it as `stopped` (`stopped:still running at the end`
/// once it is importing).
async fn import(c: &Chaos, name: &str, car: &str, held: &Held, stop: &mut Stop) -> Result<String, String> {
    let w = &*c.web;
    let mut scratch = Scratch::default();
    // a new seed every time, the data ending now (over the live day and the history the cars have)
    let n = c.import_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let seed = c.seed.wrapping_mul(1000).wrapping_add(100 + n);
    let now = now_ms();
    let (files, start): (Vec<(String, PathBuf)>, Value) = match name {
        "import_teslamate" => {
            let p = setup::teslamate_dump_ending(&c.dir, seed, 1, c.import_days, now).await?;
            scratch.0.push(p.clone());
            (vec![("made-up-teslamate.sql".into(), p)], json!({ "currency": "EUR" }))
        }
        "import_teslafi" => {
            let f = setup::teslafi_months_ending(&c.dir, seed, c.teslafi_months, now).await?;
            scratch.0.extend(f.iter().map(|(_, p)| p.clone()));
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
            scratch.0.push(p.clone());
            let i = c.cars.iter().position(|x| x == car).unwrap_or(0);
            if let (Some(log), Some(up)) = (first, c.uploaders.get(i)) {
                let tied = async {
                    let token = setup::new_car_token(w).await?;
                    up.deliver(&token, &log.name, &log.bytes, &c.s, stop, |_| {}).await?;
                    up.deliver(&token, &log.sidecar_name(), &log.sidecar_bytes(), &c.s, stop, |_| {}).await
                };
                if let Err(e) = tied.await {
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
                return Err(format!("failed:assigning the key to {car}: {} {}", r.status, r.code()));
            }
            (vec![("made-up-can-export.zip".into(), p)], json!({}))
        }
    };
    if stopped(stop) {
        return Ok("stopped".into());
    }
    let made = match make_import(w, &files, stop).await {
        Ok((m, cleared)) => {
            if !cleared.is_empty() {
                let what = cleared.join("; ");
                with(&c.s, |sh| {
                    sh.note(format!("{name}: made again, its first lost to a restart and deleted ({what})"))
                });
            }
            m
        }
        Err(NotMade::Stopped) => return Ok("stopped".into()),
        Err(NotMade::Running) => return Err(leaked(c, name).await),
        Err(NotMade::Failed(o)) => return Err(o),
    };
    // From here the server holds this import's one slot until it is done or failed, so one given up on is deleted
    // (a job left uploading or ready holds the slot for 2 h and every later import is refused), and a call that got
    // no answer (a restart the chaos made) is sent again once the server is back.
    held.hold(&made.id);
    let id = made.id.clone();
    if let Err(e) = setup::send_files(w, &made, &files, stop).await {
        let gone = held.forget().await.unwrap_or_default();
        if e == "stopped" || stopped(stop) {
            return Ok("stopped".into());
        }
        return Err(format!("{} (import {id}: {gone})", failed(&format!("upload {e}"), 120)));
    }
    match setup::wait_import(w, &id, &["ready"], Duration::from_secs(1800), stop, None).await {
        Ok(_) => {}
        Err(e) => {
            // (a failed check is kept as it is: it holds no slot)
            held.forget().await;
            if e == "stopped" {
                return Ok("stopped".into());
            }
            return Err(failed(&format!("check {e}"), 120));
        }
    }
    match start_checked(w, name, &id, car, &start, stop).await {
        Ok(Started::Yes) => {}
        Ok(Started::Answered(o)) => {
            held.forget().await;
            return Ok(o);
        }
        Ok(Started::Failed(o)) => {
            held.release();
            return Err(o);
        }
        Ok(Started::Stopped) => {
            held.forget().await;
            return Ok("stopped".into());
        }
        Err(e) => {
            held.forget().await;
            if stopped(stop) {
                return Ok("stopped".into());
            }
            return Err(failed(&format!("no answer {e}"), 120));
        }
    }
    // (the restarts that cut it and that the server resumed it after: its id followed across each)
    let mut cuts: Vec<String> = Vec::new();
    loop {
        match setup::wait_import(w, &id, &["done"], Duration::from_secs(3000), stop, Some(&start)).await {
            Ok(j) => {
                held.release();
                let resumes = j["resumes"].as_u64().unwrap_or(0);
                if resumes > 0 || !cuts.is_empty() {
                    let after =
                        if cuts.is_empty() { String::new() } else { format!(" (cut off by {})", cuts.join(", ")) };
                    with(&c.s, |sh| {
                        sh.note(format!("{name} {id}: done, resumed {resumes} times by the server{after}"))
                    });
                }
                return Ok("ok".into());
            }
            // (still importing as the run ends: left to the run's last stop, as an admin's would be; under way, as a
            // full rebuild still running at the end is, so the kind counts as having gone well)
            Err(e) if e == "stopped" => {
                held.release();
                return Ok("stopped:still running at the end".into());
            }
            // failed: one a restart cut off is followed across it, as the server resumes a cut import on its own (a
            // CAN import starts again; `resumes` in its status), and graded by how it ends
            Err(e) if e.starts_with(&format!("import {id} failed: ")) => {
                let job = match w.get(&format!("/api/v1/imports/{id}")).await {
                    Ok(r) if r.ok() => r.json(),
                    _ => Value::Null,
                };
                let cut =
                    with(&c.s, |sh| cut_by(&job, &sh.restarts, sh.open_restart.as_ref().map(|o| o.at_ms), now_ms()));
                let Some(i) = cut else {
                    held.release();
                    return Err(failed(&e, 160));
                };
                match follow_cut(c, &id, i, stop).await {
                    Followed::Resumed(n) => {
                        cuts.push(format!("restart {} (resumed {n} times)", i + 1));
                        with(&c.s, |sh| {
                            sh.note(format!("{name} {id}: cut off by restart {}, resumed by the server", i + 1))
                        });
                    }
                    Followed::Done(n) => {
                        held.release();
                        with(&c.s, |sh| {
                            sh.note(format!("{name} {id}: cut off by restart {}, done (resumed {n} times)", i + 1))
                        });
                        return Ok("ok".into());
                    }
                    Followed::NotResumed => {
                        held.release();
                        let n = job["resumes"].as_u64().unwrap_or(0);
                        return Err(failed(
                            &format!("cut off by restart {} and not resumed (resumed {n} times before): {e}", i + 1),
                            200,
                        ));
                    }
                    Followed::Stopped => {
                        held.release();
                        return Err(failed(
                            &format!("cut off by restart {} and not resumed by the end: {e}", i + 1),
                            200,
                        ));
                    }
                }
            }
            // (given up: deleted by the wait)
            Err(e) => {
                held.release();
                return Err(failed(&e, 160));
            }
        }
    }
}

/// A failed import's end this long before a restart began, or until this long after the server listened again, was
/// that restart's: its stop cut the import off.
const CUT_LEAD_MS: u64 = 5_000;
const CUT_SLACK_MS: u64 = 15_000;

/// How long after the server listened again an import a restart cut off is followed for the server to resume it on
/// its own (it does so as it starts: a CAN import starts again, `resumes` one more); still failed then, it was not.
const RESUME_WAIT_MS: u64 = 60_000;

/// The restart (its index; the one under way, `open` its start, is the next index) whose stop cut off an import that
/// failed (`job`, as `GET /imports/{id}` answers it): one it failed in the window of ([`CUT_LEAD_MS`], [`CUT_SLACK_MS`])
/// by its `finished_ms` (else `now`). None: not a restart's.
fn cut_by(job: &Value, restarts: &[Restart], open: Option<u64>, now: u64) -> Option<usize> {
    let t = job["finished_ms"].as_u64().unwrap_or(now);
    if let Some(i) = restarts.iter().rposition(|r| r.at_ms <= t + CUT_LEAD_MS && t <= r.back_ms() + CUT_SLACK_MS) {
        return Some(i);
    }
    open.filter(|&at| at <= t + CUT_LEAD_MS).map(|_| restarts.len())
}

/// What a read of an import a restart cut off says ([`after_cut`]).
#[derive(Debug, PartialEq, Eq)]
enum AfterCut {
    /// The server took it up again (`importing`, or `ready`/`checking` for the wait to start again).
    Resumed,
    Done,
    /// Failed still: the server may not have started again yet.
    Wait,
    /// Failed still [`RESUME_WAIT_MS`] after the server listened again: not resumed.
    NotResumed,
}

/// [`AfterCut`] of `job` (its status read; Null: not read), the server back for `back_for_ms` (None: not yet).
fn after_cut(job: &Value, back_for_ms: Option<u64>) -> AfterCut {
    match job["status"].as_str() {
        Some("done") => AfterCut::Done,
        Some("failed") if back_for_ms.is_some_and(|b| b >= RESUME_WAIT_MS) => AfterCut::NotResumed,
        Some("failed") | None => AfterCut::Wait,
        Some(_) => AfterCut::Resumed,
    }
}

/// How following a cut import ended ([`follow_cut`]): its `resumes` when the server took it up.
#[derive(Debug, PartialEq, Eq)]
enum Followed {
    Resumed(u64),
    Done(u64),
    NotResumed,
    Stopped,
}

/// Follows import `id` that restart `i` cut off until the server took it up again, it is done, or it stayed failed
/// [`RESUME_WAIT_MS`] after the server listened again (the run stopping first: `Stopped`). An import never read is
/// waited for as one still failed.
async fn follow_cut(c: &Chaos, id: &str, i: usize, stop: &mut Stop) -> Followed {
    loop {
        let now = now_ms();
        let back_for = with(&c.s, |sh| {
            (sh.down_since.is_none()).then(|| sh.restarts.get(i).map(|r| now.saturating_sub(r.back_ms()))).flatten()
        });
        let job = match c.web.get(&format!("/api/v1/imports/{id}")).await {
            Ok(r) if r.ok() => r.json(),
            _ => Value::Null,
        };
        let resumes = job["resumes"].as_u64().unwrap_or(0);
        match after_cut(&job, back_for) {
            AfterCut::Resumed => return Followed::Resumed(resumes),
            AfterCut::Done => return Followed::Done(resumes),
            AfterCut::NotResumed => return Followed::NotResumed,
            AfterCut::Wait => {}
        }
        if nap(stop, Duration::from_secs(2)).await {
            return Followed::Stopped;
        }
    }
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
        if started.is_ok() {
            // (the process a record of the server's health comes from from now on)
            with(&s, |sh| sh.server_started_ms = now_ms());
        }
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

    use crate::setup::tests::{Stub, Told, deletes, stub_web};

    fn ready() -> Stub {
        let mut stub = Stub::new(Told::Body);
        stub.status = "ready";
        stub
    }

    #[tokio::test]
    async fn a_start_whose_answer_was_lost_finds_the_import_started() {
        // the first start stored but its answer lost to a restart: sent again, the server answers 409 (it is
        // importing already), and the import is read: started
        let mut stub = ready();
        stub.starts = vec![(0, "importing"), (409, "importing")];
        let (stub, web) = stub_web(stub).await;
        let (_tx, mut stop) = tokio::sync::watch::channel(false);
        let got = start_checked(&web, "import_teslamate", "i1", "c1", &json!({}), &mut stop).await;
        assert_eq!(got, Ok(Started::Yes));
        let starts = crate::util::lk(&stub).calls.iter().filter(|c| c.ends_with("/start")).count();
        assert_eq!(starts, 2);
    }

    #[tokio::test]
    async fn a_start_whose_import_failed_is_a_failure_and_the_job_kept() {
        // the start answered 409 and the import read failed: a failure with its error, not a refusal
        let mut stub = ready();
        stub.starts = vec![(409, "failed")];
        let (stub, web) = stub_web(stub).await;
        let (_tx, mut stop) = tokio::sync::watch::channel(false);
        let got = start_checked(&web, "import_teslafi", "i1", "c1", &json!({}), &mut stop).await;
        let Ok(Started::Failed(o)) = got else { panic!("{got:?}") };
        assert!(o.starts_with("failed:import i1 failed: ") && o.contains("made_up_error"), "{o}");
        // (nothing deleted: start_checked deletes nothing, and the import keeps a failed job)
        assert_eq!(deletes(&stub), (0, "failed"));
    }

    #[tokio::test]
    async fn no_import_is_started_once_the_run_stops() {
        let (stub, web) = stub_web(ready()).await;
        let (tx, mut stop) = tokio::sync::watch::channel(false);
        tx.send(true).unwrap();
        let got = start_checked(&web, "import_teslamate", "i1", "c1", &json!({}), &mut stop).await;
        assert_eq!(got, Ok(Started::Stopped));
        let calls = crate::util::lk(&stub).calls.clone();
        assert!(calls.iter().all(|c| c.starts_with("GET ")), "{calls:?}");
        // a CAN import (no cars to match): not even read
        let got = start_checked(&web, "import_can", "i1", "c1", &json!({}), &mut stop).await;
        assert_eq!(got, Ok(Started::Stopped));
        assert_eq!(crate::util::lk(&stub).calls.len(), calls.len());
    }

    #[tokio::test]
    async fn an_import_held_is_deleted_when_dropped_and_not_once_released() {
        let (stub, web) = stub_web(ready()).await;
        let web = Arc::new(web);
        // released (done or failed): nothing deleted
        let held = Held { web: web.clone(), id: std::sync::Mutex::new(None) };
        held.hold("i1");
        held.release();
        drop(held);
        // dropped while held (the action cut off): deleted in a task of its own
        let held = Held { web: web.clone(), id: std::sync::Mutex::new(None) };
        held.hold("i1");
        drop(held);
        for _ in 0..200 {
            if deletes(&stub).1 == "gone" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(deletes(&stub), (1, "gone"));
    }

    #[tokio::test]
    async fn an_import_whose_delete_was_cut_off_is_still_held_and_deleted_next_time() {
        // its DELETEs get no answer (the server down): the delete cut off (the action's time limit) leaves it held
        let mut stub = ready();
        stub.delete_fails = vec![0; 100_000];
        let (stub, web) = stub_web(stub).await;
        let held = Held { web: Arc::new(web), id: std::sync::Mutex::new(None) };
        held.hold("i1");
        assert!(tokio::time::timeout(Duration::from_millis(200), held.forget()).await.is_err());
        assert_eq!(lk(&held.id).as_deref(), Some("i1"));
        // a DELETE sent just before the cut reaches the stub all the same: it fails as the others did, before the
        // server is back (one that got through would leave the import gone already, which is right too, but then this
        // forget would not be the one that deletes it)
        for _ in 0..500 {
            if lk(&stub).open == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(lk(&stub).open, 0, "the stub is still busy with a request");
        // the server back: the next forget deletes it, and it is held no more
        lk(&stub).delete_fails.clear();
        assert_eq!(held.forget().await.as_deref(), Some("deleted"));
        assert_eq!(deletes(&stub).1, "gone");
        assert!(lk(&held.id).is_none());
    }

    #[tokio::test]
    async fn an_import_made_whose_answer_was_lost_is_deleted_and_made_again() {
        // the first POST makes the import but its answer is lost to a restart: the one made is deleted (it would
        // hold the slot for 2 h), and the import made again, once
        let mut stub = Stub::new(Told::Body);
        stub.status = "gone";
        stub.create_fails = vec![0];
        let (stub, web) = stub_web(stub).await;
        let p = std::env::temp_dir().join(format!("soak-make-{}.sql", std::process::id()));
        std::fs::write(&p, b"made up").unwrap();
        let _scratch = Scratch(vec![p.clone()]);
        let (_tx, stop) = tokio::sync::watch::channel(false);
        let got = make_import(&web, &[("made-up.sql".into(), p)], &stop).await;
        let (made, cleared) = match got {
            Ok(x) => x,
            Err(e) => panic!("{e:?}"),
        };
        assert_eq!(made.id, "i1");
        assert_eq!(cleared, vec!["i1 (uploading, made-up.sql): deleted".to_string()]);
        let st = lk(&stub);
        assert_eq!((st.creates, st.deletes, st.status), (2, 1, "uploading"));
    }

    fn restart(at_ms: u64, down_ms: u64) -> Restart {
        Restart { kind: "graceful", why: "chaos", at_ms, stop_ms: 300, down_ms, needed_kill: false, failed: false }
    }

    #[test]
    fn an_import_that_failed_as_a_restart_stopped_the_server_is_that_restarts() {
        // down from 100 s to 101 s (the soak's 256-car run: a CAN import failed `stopped` as the stop came)
        let r = [restart(10_000, 2_000), restart(100_000, 1_000)];
        let job = |at: u64| json!({ "status": "failed", "finished_ms": at, "error": { "code": "stopped" } });
        assert_eq!(cut_by(&job(100_400), &r, None, 500_000), Some(1));
        // a moment before the stop began (its last batch as the signal came), or while the server started again
        assert_eq!(cut_by(&job(96_000), &r, None, 500_000), Some(1));
        assert_eq!(cut_by(&job(115_000), &r, None, 500_000), Some(1));
        // far from any restart: a failure of its own
        assert_eq!(cut_by(&job(300_000), &r, None, 500_000), None);
        // no end time: when it was read; a restart under way is the next one
        assert_eq!(cut_by(&json!({ "status": "failed" }), &r, Some(400_000), 401_000), Some(2));
        assert_eq!(cut_by(&json!({ "status": "failed" }), &r, None, 101_500), Some(1));
        assert_eq!(cut_by(&job(300_000), &r, Some(400_000), 500_000), None);
    }

    #[test]
    fn an_import_a_restart_cut_off_is_graded_by_how_it_ends_once_the_server_is_back() {
        // the server took it up again as it started (a CAN import starts again: `resumes` one more)
        assert_eq!(after_cut(&json!({ "status": "importing", "resumes": 1 }), Some(3_000)), AfterCut::Resumed);
        // put back to ready (interrupted): the wait starts it again
        assert_eq!(after_cut(&json!({ "status": "ready" }), Some(3_000)), AfterCut::Resumed);
        assert_eq!(after_cut(&json!({ "status": "done", "resumes": 2 }), Some(3_000)), AfterCut::Done);
        // still failed: waited for while the server is down, or not long back, or the import not read
        assert_eq!(after_cut(&json!({ "status": "failed" }), None), AfterCut::Wait);
        assert_eq!(after_cut(&json!({ "status": "failed" }), Some(RESUME_WAIT_MS - 1)), AfterCut::Wait);
        assert_eq!(after_cut(&Value::Null, Some(RESUME_WAIT_MS * 10)), AfterCut::Wait);
        // failed still a minute after the server listened again: not resumed, a failure
        assert_eq!(after_cut(&json!({ "status": "failed" }), Some(RESUME_WAIT_MS)), AfterCut::NotResumed);
    }

    #[tokio::test]
    async fn a_cut_import_is_followed_until_the_server_takes_it_up_again() {
        // the stub's import is importing again (the server resumed it): followed once the server is back
        let mut stub = Stub::new(Told::Body);
        stub.status = "importing";
        let (_stub, web) = stub_web(stub).await;
        let s = crate::state::shared();
        with(&s, |sh| sh.restarts.push(restart(now_ms() - 5_000, 1_000)));
        let c = chaos_for(web, s.clone());
        let (_tx, mut stop) = tokio::sync::watch::channel(false);
        let got = tokio::time::timeout(Duration::from_secs(60), follow_cut(&c, "i1", 0, &mut stop)).await;
        assert_eq!(got.ok(), Some(Followed::Resumed(0)));
        // failed still, the server long back: not resumed
        let mut stub = Stub::new(Told::Body);
        stub.status = "failed";
        let (_stub, web) = stub_web(stub).await;
        with(&s, |sh| sh.restarts[0] = restart(now_ms() - RESUME_WAIT_MS - 10_000, 1_000));
        let c = chaos_for(web, s.clone());
        let got = tokio::time::timeout(Duration::from_secs(60), follow_cut(&c, "i1", 0, &mut stop)).await;
        assert_eq!(got.ok(), Some(Followed::NotResumed));
        // the server not back yet and the run stopping: stopped, not graded
        with(&s, |sh| sh.down_since = Some(now_ms()));
        let (tx, mut stop) = tokio::sync::watch::channel(false);
        tx.send(true).unwrap();
        let got = tokio::time::timeout(Duration::from_secs(60), follow_cut(&c, "i1", 0, &mut stop)).await;
        assert_eq!(got.ok(), Some(Followed::Stopped));
    }

    fn chaos_for(web: Web, s: S) -> Chaos {
        Chaos {
            web: Arc::new(web),
            s,
            cars: Vec::new(),
            own_keys: Vec::new(),
            spare_keys: Vec::new(),
            dir: std::env::temp_dir(),
            seed: 1,
            import_days: 1,
            teslafi_months: 1,
            can_hours: 1,
            mean: Duration::from_secs(1),
            uploaders: Vec::new(),
            import_busy: AsyncMutex::new(()),
            can_exports: std::sync::atomic::AtomicU32::new(0),
            import_seq: std::sync::atomic::AtomicU64::new(0),
            restart_now: None,
            follow_limit: Duration::from_secs(60),
        }
    }

    #[test]
    fn the_made_up_files_are_removed_however_the_import_ends() {
        let p = std::env::temp_dir().join(format!("soak-scratch-{}.sql", std::process::id()));
        std::fs::write(&p, b"made up").unwrap();
        drop(Scratch(vec![p.clone()]));
        assert!(!p.exists());
    }
}
