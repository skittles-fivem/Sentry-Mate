//! The command service's routes (docs/car-control.md, G.1; docs/ui-api.md, "Car commands").
//!
//! | Route | |
//! |---|---|
//! | `POST /cars/{car}/commands` | sends one ([`super::service::issue`]): `202` |
//! | `GET /cars/{car}/commands`, `GET /cars/{car}/commands/{id}` | what was sent: an admin sees every command, a driver its own |
//! | `GET /cars/{car}/control` | what the account may send, what is known of the car and of its Sentry USB |
//! | `GET /cars/{car}/control/last-known` | what the car's newest stored logs last said of its state |
//! | `GET /cars/{car}/control/pi-log` | the Sentry USB's own log beside the history |
//! | `POST /cars/{car}/control/acknowledge` (admin) | one of the link's warnings was looked at: it goes, and no other |
//!
//! An account with no control role on the car gets the `404` of a car it does not see.

use super::confirm;
use super::ingest;
use super::limits::Key;
use super::pairing::{self, PairState};
use super::perm;
use super::service::{self, Ask, By, Link, Route, St};
use super::settings::{self, Person};
use super::store::{self, Origin, Row};
use crate::ctx::{Admin, CarParam, JsonBody, Viewer, read_body, target};
use crate::resources::mqtt_broker::{self as broker, BrokerService};
use crate::resources::now::failed;
use crate::{ApiError, ApiResult, AppState, Params, ids};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use carlink::registry::{self, Group, VERBS};
use engine::Engine;
use engine::query::signals::{LastKey, LastValues};
use model::CarId;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

/// How many entries of the Pi's log one answer looks at, and how many hours of the history that have commands.
const LOOK: u64 = 5000;
const LOOK_HOURS: usize = 200;
/// The Pi's own limit of the commands that open something, in an hour (I.4; its owner may set less, which it does not
/// say).
const OPENINGS: u64 = 3;
const HOUR_MS: u64 = 3_600_000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cars/{car}/commands", get(history).post(send))
        .route("/api/v1/cars/{car}/commands/{id}", get(one))
        .route("/api/v1/cars/{car}/control", get(control))
        .route("/api/v1/cars/{car}/control/last-known", get(last_known))
        .route("/api/v1/cars/{car}/control/pi-log", get(pi_log))
        .route("/api/v1/cars/{car}/control/acknowledge", post(acknowledge))
}

/// The JSON object of a command's request and its `Idempotency-Key`: anything but `application/json` is
/// `415 json_only` (a form of another site can't send that).
pub async fn read_command(req: Request) -> ApiResult<(Map<String, Value>, Option<String>)> {
    let key = command_key(req.headers())?;
    let bytes = read_body(req, crate::MAX_BODY).await?;
    Ok((JsonBody::parse(&bytes, None)?.0, key))
}

fn command_key(h: &HeaderMap) -> ApiResult<Option<String>> {
    let text = |v: &axum::http::HeaderValue| v.to_str().ok().map(str::to_string);
    let kind = h.get(header::CONTENT_TYPE).and_then(text).unwrap_or_default();
    if !kind.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json") {
        return Err(ApiError::new(415, "json_only", "Send the command as JSON (Content-Type: application/json)."));
    }
    Ok(h.get("idempotency-key").and_then(text))
}

async fn send(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    req: Request,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (body, key) = read_command(req).await?;
    let ask = Ask { by: By::Person(v), car, route: Route::Commands, body, key, gates: None };
    Ok((StatusCode::ACCEPTED, Json(service::issue(&app, ask).await?)))
}

/// What an account may see of a car's commands.
struct Role {
    word: &'static str,
    account: u64,
    viewer: Viewer,
}

impl Role {
    /// `404 no_such_car` without a control role.
    fn of(app: &AppState, v: &Viewer, car: CarId) -> ApiResult<Role> {
        let s = settings::load(&*app.service::<Engine>()?)?;
        let p = Person::of(app, v.id()).ok_or_else(ApiError::not_signed_in)?;
        let word = perm::role(&s, p.who(car), &ids::car(car), app.now()).ok_or_else(ApiError::no_such_car)?;
        Ok(Role { word, account: v.id(), viewer: v.clone() })
    }

    fn admin(&self) -> bool {
        self.word == "admin"
    }

    fn sees(&self, row: &Row) -> bool {
        let own = row.origin == Origin::Person && row.account == Some(self.account) && self.word == "driver";
        row.origin != Origin::System && (self.admin() || own)
    }
}

/// A command as the pages get it.
fn shown(app: &AppState, st: &St, car: CarId, role: &Role, r: &Row) -> Value {
    let actor = match (role.admin(), r.origin) {
        (false, _) => Value::Null,
        (true, Origin::Schedule) => json!({ "kind": "sched", "name": r.schedule, "hidden": false }),
        (true, _) => match r.account.map(|a| Person::of(app, a)) {
            // (an admin of some cars is not told of an account that has others too)
            Some(Some(p)) if !p.known_to(&role.viewer) => json!({ "kind": "account", "name": null, "hidden": true }),
            p => json!({ "kind": "account", "name": p.flatten().map(|p| p.view.name), "hidden": false }),
        },
    };
    let in_log = if role.admin() { ingest::in_log(st, car, r, app.now()) } else { None };
    json!({
        "id": r.id, "car": r.car, "verb": r.verb, "args": r.args, "tier": r.tier, "group": r.group,
        "status": r.status, "code": r.code, "msg": r.msg.as_deref().unwrap_or_default(),
        "sent_ms": r.sent_ms, "accepted_ms": r.accepted_ms, "final_ms": r.final_ms,
        "exec_deadline_ms": r.exec_deadline_ms, "answer_by_ms": service::answer_by(r), "waiting": r.waiting,
        "cancel_why": r.cancel_why, "cancel_told": r.cancel_told,
        "took_ms": r.took_ms, "woke": r.woke, "attempts": r.attempts,
        "before": r.before.clone().unwrap_or_default(), "after": r.after.clone().unwrap_or_default(),
        "confirm": r.confirm, "late": r.late.is_some(), "late_status": r.late, "conflict": r.signed_conflict.is_some(),
        "sched": r.sched, "in_pi_log": in_log, "actor": actor,
    })
}

async fn history(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    params: Params,
) -> ApiResult<Json<Value>> {
    let limit = params.uint("limit", 1, 100)?.unwrap_or(50) as usize;
    let before = params.text("before", 26)?.map(str::to_string);
    if before.as_deref().is_some_and(|b| !carlink::enc::is_ulid(b)) {
        return Err(ApiError::bad_input("before", "Must be the id of a command."));
    }
    app.blocking(move |app| {
        let role = Role::of(app, &v, car)?;
        app.control.with(app, |st| {
            let (rows, next) = st.page(app, car, before.as_deref(), (limit, LOOK_HOURS), |r| role.sees(r))?;
            let items: Vec<Value> = rows.iter().map(|r| shown(app, st, car, &role, r)).collect();
            Ok(Json(json!({ "items": items, "more": next.is_some(), "next": next })))
        })
    })
    .await
}

async fn one(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    Path((_, id)): Path<(String, String)>,
    params: Params,
) -> ApiResult<Json<Value>> {
    let wait = Duration::from_secs(params.uint("wait", 0, 10)?.unwrap_or(0));
    let no = || ApiError::not_found("not_found");
    let (who, of) = (v.clone(), id.clone());
    let read = move |app: &AppState| {
        let role = Role::of(app, &who, car)?;
        app.control.with(app, |st| {
            let row = st.row(app, car, &of)?.filter(|r| role.sees(r)).ok_or_else(no)?;
            Ok((shown(app, st, car, &role, &row), row))
        })
    };
    let again = read.clone();
    let (now, row) = app.blocking(move |app| read(app)).await?;
    if wait.is_zero() || !row.in_flight() {
        return Ok(Json(now));
    }
    service::changed_until(&app, car, &id, wait, |r| r.status != row.status).await?;
    // (what it may see is asked again: ten seconds are long enough to lose it)
    Ok(Json(app.blocking(move |app| again(app)).await?.0))
}

/// The args a verb's group and tier depend on.
fn cases(verb: &str) -> Vec<Map<String, Value>> {
    let one = |k: &str, v: &str| Map::from_iter([(k.to_string(), json!(v))]);
    match verb {
        "sunroof" | "tonneau" => vec![one("action", "open"), one("action", "close")],
        "climate-keeper" => vec![one("mode", "dog"), one("mode", "off")],
        _ => vec![Map::new()],
    }
}

/// The commands an account may send now, each once per group it can be in, without those the Pi does not know.
fn verbs(app: &AppState, st: &St, car: CarId, role: &Role) -> ApiResult<Vec<Value>> {
    let s = settings::load(&*app.service::<Engine>()?)?;
    let p = Person::of(app, role.account).ok_or_else(ApiError::not_signed_in)?;
    let l = st.links.get(&car);
    let verified = l.is_some_and(|l| l.paired.state == PairState::Verified);
    let known = l.and_then(|l| l.status.as_ref()).and_then(|s| s.v.get("verbs")).and_then(Value::as_array);
    let mut out = Vec::new();
    for v in VERBS.iter().filter(|v| !v.internal && v.group != Group::System && !service::is_schedule_verb(v.name)) {
        if known.is_some_and(|k| !k.iter().any(|x| x == v.name)) {
            continue;
        }
        let mut fits: BTreeMap<&str, u8> = BTreeMap::new();
        for args in cases(v.name) {
            if perm::may(&s, p.who(car), &ids::car(car), verified, v.name, &args, app.now()).is_ok() {
                let tier = fits.entry(registry::group(v, &args).name()).or_default();
                *tier = (*tier).max(registry::tier(v, &args));
            }
        }
        out.extend(fits.into_iter().map(|(g, t)| json!({ "verb": v.name, "tier": t, "group": g })));
    }
    Ok(out)
}

/// The car's state: from its CAN frames where they say it, else as the Pi read it, each with where it is from and how
/// old it is.
fn car_state(app: &AppState, l: Option<&Link>, car: CarId) -> Value {
    let now = app.now();
    // (state key -> value, when)
    let mut pi: BTreeMap<String, (Value, u64)> = l.map(|l| l.said.clone()).unwrap_or_default();
    let mut put = |k: &str, v: &Value, at: u64| {
        if !v.is_null() && pi.get(k).is_none_or(|(_, was)| *was <= at) {
            pi.insert(k.to_string(), (v.clone(), at));
        }
    };
    if let Some(s) = l.and_then(|l| l.status.as_ref())
        && let Some(car) = s.v.get("vehicle").and_then(Value::as_object)
    {
        for k in ["asleep", "user_present"] {
            put(k, car.get(k).unwrap_or(&Value::Null), s.recv_ms);
        }
        let gear_age = car.get("gear_age_ms").and_then(Value::as_u64).unwrap_or(0);
        put("gear", car.get("gear").unwrap_or(&Value::Null), s.recv_ms.saturating_sub(gear_age));
    }
    let mut out = Map::new();
    for (k, (v, at)) in pi {
        out.insert(k, json!({ "value": v, "source": "pi", "age_ms": now.saturating_sub(at) }));
    }
    for (k, v, age) in confirm::can_state(app, car) {
        let older = out.get(k).and_then(|o| o["age_ms"].as_u64()).is_none_or(|pi| pi >= age);
        if older {
            out.insert(k.to_string(), json!({ "value": v, "source": "can", "age_ms": age }));
        }
    }
    Value::Object(out)
}

async fn control(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    app.blocking(move |app| {
        let role = Role::of(app, &v, car)?;
        app.control.with(app, |st| control_view(app, st, car, &role)).map(Json)
    })
    .await
}

/// What is stored of the car last said of its state, for what neither its frames nor its Sentry USB say now: its newest
/// logs, its other newest values, and its last AC charge. The logs are decoded in a turn ([`crate::heavy`]) once, and
/// again when there is a newer one; not for a car that is not paired.
async fn last_known(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    let who = v.clone();
    let known = app.blocking(move |app| {
        Role::of(app, &who, car)?;
        let e = app.service::<Engine>()?;
        let paired = pairing::load(&e)?.cars.get(&ids::car(car)).is_some_and(|p| p.paired.is_some());
        let key = if paired { engine::query::signals::last_key(&e, car).map_err(failed)? } else { LastKey::default() };
        // (a paired car without a log has other values stored: its key says which car it is, unlike the empty one)
        let last = if key.none() {
            Some(Arc::new(LastValues { key, ..LastValues::default() }))
        } else {
            app.control.logged(car, &key)
        };
        last.map(|l| confirm::logged_view(&e, car, &l).map_err(failed)).transpose()
    });
    if let Some(known) = known.await? {
        return Ok(Json(known));
    }
    let turn = app.heavy.turn(v.id()).await?;
    let (writer, of) = (app.history_writer()?, app.clone());
    let decoded = crate::heavy::blocking(writer, turn, move || {
        // (what it may see is asked again: the turn may have been long in coming, and another request may have
        // worked it out meanwhile)
        Role::of(&of, &v, car)?;
        let e = of.service::<Engine>()?;
        let key = engine::query::signals::last_key(&e, car).map_err(failed)?;
        let last = match of.control.logged(car, &key) {
            Some(l) => l,
            None => {
                let l = Arc::new(confirm::logged(&e, car).map_err(failed)?);
                of.control.keep_logged(car, l.clone());
                l
            }
        };
        confirm::logged_view(&e, car, &last).map_err(failed)
    });
    Ok(Json(decoded.await?))
}

/// How many more commands the account may send to the car now, all in all, risky ones and (as far as the Pi's last
/// status tells) ones that open something, each with when the next may go while none may.
fn limits_view(app: &AppState, st: &mut St, car: CarId, role: &Role) -> ApiResult<Value> {
    let (slug, who, now) = (ids::car(car), format!("a{}", role.account), app.now());
    let (mut left, mut next) = st.buckets.left(&[Key::Car(slug.clone()), Key::Actor(who.clone())], now);
    let (room, free_ms) = st.room(app, car);
    if room == 0 {
        next = next.max(Some(free_ms));
    }
    left = left.min(room as u64);
    let (risky, risky_next) = st.buckets.left(&[Key::CarT2(slug.clone()), Key::ActorT2(who)], now);
    let (alert, alert_next) = st.buckets.left(&[Key::Alert(slug.clone())], now);
    let told = st.fresh(car, now).map(|s| (s.num("access_used_hour"), s.recv_ms));
    let (mut opening, mut opening_next) = (None, None);
    if let Some((used, at)) = told {
        let opens = |r: &Row| registry::row(&r.verb).is_some_and(|v| registry::opening(v, &r.args));
        // (one the Pi took counts there from when it took it, whatever became of it)
        let since = now.saturating_sub(HOUR_MS);
        let ours = st.list(app, car, (since, None), 50, |r| r.accepted_ms.is_some_and(|t| t > since) && opens(r))?;
        let times: Vec<u64> = ours.iter().filter_map(|r| r.accepted_ms).collect();
        let used = (used + times.iter().filter(|t| **t > at).count() as u64).max(times.len() as u64);
        opening = Some(OPENINGS.saturating_sub(used));
        if used >= OPENINGS {
            // (the newest first; one that Sentry Mate did not send has a time it does not know)
            opening_next = times.get(OPENINGS as usize - 1).map(|t| t + HOUR_MS);
        }
    }
    Ok(json!({
        "car_left": left, "car_next_ms": next.filter(|_| left == 0),
        "risky_left": risky, "risky_next_ms": risky_next.filter(|_| risky == 0),
        "opening_left": opening, "opening_next_ms": opening_next,
        "alert_left": alert, "alert_next_ms": alert_next.filter(|_| alert == 0),
        "steps_locked_until_ms": st.failures.locked(role.account, now),
    }))
}

fn control_view(app: &AppState, st: &mut St, car: CarId, role: &Role) -> ApiResult<Value> {
    let (slug, now) = (ids::car(car), app.now());
    let e = app.service::<Engine>()?;
    let s = settings::load(&e)?;
    let state = pairing::load(&e)?.cars.remove(&slug).and_then(|p| p.paired).map(|p| p.state);
    st.link(app, car)?;
    let limits = limits_view(app, st, car, role)?;
    let online = st.online(app, car);
    let broker = broker::load(&e)?.is_some_and(|b| b.enabled) && app.service::<BrokerService>().is_ok();
    // (who unlocked the car is told that it may still be unlocked, as every admin is)
    let relock = match st.relock_of(car).cloned() {
        Some(r) if role.admin() || st.row(app, car, &r.id)?.is_some_and(|row| role.sees(&row)) => Some(r),
        _ => None,
    };
    let l = st.links.get(&car);
    let status = l.and_then(|l| l.status.as_ref());
    let get = |k: &str| status.and_then(|s| s.v.get(k)).cloned().unwrap_or(Value::Null);
    let c = s.cars.get(&slug);
    let word = match state {
        None => "unpaired",
        Some(PairState::NeedsRepair) => "needs_repair",
        Some(_) if !s.enabled => "off",
        Some(_) => match c {
            Some(c) if c.auto_off.is_some() => c.auto_off.as_deref().unwrap_or("car_off"),
            Some(c) if c.on() => "on",
            _ => "car_off",
        },
    };
    // (after a restart, until the next status: when one came last, as it was written down)
    let heard = status.map(|s| s.recv_ms).or_else(|| l.and_then(|l| l.rec.heard_ms));
    let clock = app.service::<service::ServerClock>().ok().and_then(|c| (c.0)()).unwrap_or(true);
    let skewed = l.and_then(Link::skewed);
    let takeover = l.and_then(|l| l.takeover(now));
    let gear = confirm::gear(app, car).filter(|(_, age)| *age <= 5000).map(|(g, _)| g.to_string());
    let gear = gear.or_else(|| {
        let g = st.fresh(car, now)?.v.get("vehicle")?.get("gear")?.as_str()?;
        Some(g.to_string()).filter(|g| ["R", "N", "D"].contains(&g.as_str()))
    });

    let mut banners = Vec::new();
    let mut banner = |code: &str, at: Option<u64>| banners.push(json!({ "code": code, "at_ms": at }));
    if matches!(word, "unpaired" | "needs_repair") {
        banner(word, None);
    } else {
        if word != "on" {
            banner("control_off", None);
        } else if c.is_some_and(|c| c.groups.is_empty()) {
            banner("no_groups", None);
        }
        if !broker {
            banner("broker_off", None);
        } else if l.is_some_and(|l| l.login.is_none()) {
            banner("no_login", None);
        } else if state.is_some_and(|s| s != PairState::Verified) {
            banner("not_verified", None);
        } else if !online {
            banner("pi_offline", heard);
        } else {
            if get("control_on") == json!(false) {
                banner("pi_control_off", heard);
            }
            if get("ble") != json!("connected") {
                banner("ble_down", heard);
            }
            if gear.as_deref().is_some_and(|g| g != "P") {
                banner("not_in_park", Some(now));
            }
            if skewed.is_some() || get("clock_synced") == json!(false) {
                banner("clock", heard);
            }
        }
        if !clock {
            banner("server_clock", Some(now));
        }
    }
    if let Some(t) = takeover {
        let mut b = json!({ "code": "takeover", "at_ms": t.at_ms });
        if role.admin() {
            b["address"] = json!(t.ip);
        }
        banners.push(b);
    }
    if let Some(r) = relock {
        banners.push(json!({ "code": "relock_failed", "at_ms": r.at_ms }));
    }
    if let Some(at) = l.and_then(|l| l.rec.bad_signature_ms) {
        banners.push(json!({ "code": "bad_signature", "at_ms": at }));
    }
    if let Some(l) = l.filter(|l| role.admin() && !l.rec.strangers.is_empty()) {
        let (at, ids) = (l.rec.strangers.values().max(), l.rec.strangers.keys().collect::<Vec<_>>());
        banners.push(json!({ "code": "not_in_history", "at_ms": at, "ids": ids }));
    }

    let p = Person::of(app, role.account).ok_or_else(ApiError::not_signed_in)?;
    let pi_asks = status.is_some_and(|s| s.bool("car_code_required"));
    let asked = perm::risky_steps(&s, p.who(car), &slug, pi_asks);
    let least = perm::minimum(&s, p.who(car), &slug);
    let set = [("password", least.password), ("code", least.code), ("car_code", asked.car_code)];
    // (only somebody who may send a risky command is asked for anything)
    let verbs = if role.word == "viewer" { Vec::new() } else { verbs(app, st, car, role)? };
    let pending = st.live.values().filter(|r| r.car == slug && r.in_flight() && role.sees(r)).map(|r| &r.id);
    Ok(json!({
        "car": slug,
        "role": role.word,
        "verbs": verbs,
        "limits": limits,
        "driver_right": confirm::right_hand(&e, car),
        "steps": {
            "password": asked.password, "code": asked.code, "car_code": asked.car_code && role.word != "viewer",
            "car_code_slot": asked.slot.is_some(),
            "set_by_admin": set.iter().filter(|(_, on)| *on).map(|(k, _)| *k).collect::<Vec<_>>(),
        },
        "reachability": {
            "control": word, "online": online, "status_age_ms": heard.map(|t| now.saturating_sub(t)),
            "ble": get("ble"), "ble_why": status.and_then(|s| s.ble_why()),
            "sched_off": status.and_then(|s| s.sched_off()), "rssi": get("rssi"), "session": get("session"), "clock_synced": get("clock_synced"),
            "clock_skew_ms": status.map(|s| s.skew_ms), "server_clock_ok": clock, "control_on": get("control_on"),
            "takeover_ms": takeover.map(|t| t.at_ms),
        },
        "car_state": car_state(app, l, car),
        "pi": {
            "version": get("version"), "allow": status.map_or_else(|| json!([]), |_| get("allow")),
            "clock_synced": get("clock_synced"), "car_code_required": get("car_code_required"),
            "relock_s": status.and_then(|s| s.v.get("relock_s")).and_then(Value::as_u64).unwrap_or(60),
            "verbs": status.map_or_else(|| json!([]), |_| get("verbs")),
        },
        "pending": pending.collect::<Vec<_>>(),
        "banners": banners,
    }))
}

async fn pi_log(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    params: Params,
) -> ApiResult<Json<Value>> {
    let limit = params.uint("limit", 1, 100)?.unwrap_or(50) as usize;
    let before = params.uint("before_n", 1, i64::MAX as u64)?;
    let segment = params.uint("segment", 1, u64::from(u32::MAX))?.map(|s| s as u32);
    app.blocking(move |app| {
        let role = Role::of(app, &v, car)?;
        app.control.with(app, |st| log_view(app, st, car, &role, limit, before, segment)).map(Json)
    })
    .await
}

fn log_view(
    app: &AppState,
    st: &mut St,
    car: CarId,
    role: &Role,
    limit: usize,
    before: Option<u64>,
    segment: Option<u32>,
) -> ApiResult<Value> {
    let none = || Ok(json!({ "items": [], "more": false, "next": null, "gaps": [] }));
    let e = app.service::<Engine>()?;
    let slug = ids::car(car);
    if role.word == "viewer" || e.db().kv().unused() {
        return none();
    }
    // (the log that was held stays to be read when the car is not paired any more)
    let rec = match st.link(app, car)? {
        Some(l) => l.rec.clone(),
        None => match store::link(e.db(), &slug)? {
            Some(r) => r,
            None => return none(),
        },
    };
    if role.admin() && !crate::moving::data_moved(app) {
        ingest::look_for_strangers(app, st, car)?;
    }
    let now = st.links.get(&car).map_or(&rec, |l| &l.rec);
    let strangers: BTreeSet<String> = now.strangers.keys().chain(&now.seen_strangers).cloned().collect();
    let seg = segment.unwrap_or(rec.log.seg).min(rec.log.seg);
    let top = if seg == rec.log.seg { rec.log.last_n + 1 } else { i64::MAX as u64 };
    let from = (seg, before.unwrap_or(top).min(top));
    // (the entries of an hour are beside each other: its commands are read once)
    let mut held: Option<(u64, BTreeSet<String>)> = None;
    let mut own = |v: &Map<String, Value>| {
        let of = v.get("kind").and_then(Value::as_str).is_some_and(|k| matches!(k, "cmd" | "sched"));
        let Some(id) = v.get("id").and_then(Value::as_str).filter(|_| of) else { return false };
        let Some(hour) = store::hour_of(id) else { return false };
        if held.as_ref().is_none_or(|h| h.0 != hour) {
            let rows = store::rows(e.db(), &slug, hour).unwrap_or_default();
            // (a later try of a command has an id of its own there, and belongs to who sent the command)
            let its = |r: &Row| match &r.try_of {
                Some(of) => match rows.iter().find(|o| o.id == *of) {
                    Some(o) => role.sees(o),
                    None => store::get(e.db(), &slug, of).ok().flatten().is_some_and(|o| role.sees(&o)),
                },
                None => role.sees(r),
            };
            held = Some((hour, rows.iter().filter(|r| its(r)).map(|r| r.id.clone()).collect()));
        }
        held.as_ref().is_some_and(|h| h.1.contains(id))
    };
    let (found, next) = store::pi_entries(e.db(), &slug, from, limit, LOOK, |entry| {
        role.admin() || carlink::log::parse_entry(entry.line.as_bytes()).is_ok_and(|v| own(&v))
    })?;
    let items: Vec<Value> = found
        .iter()
        .map(|(seg, entry)| {
            let mut v = carlink::log::parse_entry(entry.line.as_bytes()).unwrap_or_default();
            v.remove("prev");
            let mut flags = Vec::new();
            if role.admin() {
                if v.get("id").and_then(Value::as_str).is_some_and(|id| strangers.contains(id)) {
                    flags.push("not_in_history");
                }
                let at =
                    |g: &&store::Gap| g.seg == *seg && g.kind != "rotated" && (g.from_n..=g.to_n).contains(&entry.n);
                flags.extend(rec.log.gaps.iter().filter(at).map(|g| if g.kind == "gap" { "gap" } else { "new_log" }));
            } else {
                // (who sent it is the same account: its id in the log says nothing to it)
                v.remove("actor");
            }
            v.insert("segment".into(), json!(seg));
            v.insert("flags".into(), json!(flags));
            Value::Object(v)
        })
        .collect();
    let gaps = if role.admin() { json!(rec.log.gaps) } else { json!([]) };
    let next = next.map(|(segment, before_n)| json!({ "segment": segment, "before_n": before_n }));
    Ok(json!({ "items": items, "more": next.is_some(), "next": next, "gaps": gaps }))
}

/// What an admin has looked at: `bad_signature`, `pi_log`, `takeover` or `relock`. Without a word (a page of an older
/// version), the first of the two it knew.
fn looked_at(body: &[u8]) -> ApiResult<Option<String>> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let body = JsonBody::parse(body, None)?;
    body.only(&["what"])?;
    let said = || ApiError::bad_input("what", "One of: bad_signature, pi_log, takeover, relock.");
    match body.0.get("what") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if ["bad_signature", "pi_log", "takeover", "relock"].contains(&s.as_str()) => {
            Ok(Some(s.clone()))
        }
        Some(_) => Err(said()),
    }
}

async fn acknowledge(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    req: Request,
) -> ApiResult<Json<Value>> {
    let what = looked_at(&read_body(req, crate::MAX_BODY).await?)?;
    let did = app
        .blocking(move |app| {
            app.control.with(app, |st| {
                let now = app.now();
                let Some(l) = st.link(app, car)? else { return Err(pairing::not_paired()) };
                let before = l.rec.clone();
                let what = match what.as_deref() {
                    Some(w) => w,
                    None if l.rec.bad_signature_ms.is_some() => "bad_signature",
                    None => "pi_log",
                };
                let mut unlocked = None;
                let did = match what {
                    "bad_signature" if l.rec.bad_signature_ms.take().is_some() => Some(
                        "Checked the message that {name}'s Sentry USB did not sign: commands may go to the car again.",
                    ),
                    "pi_log" if !l.rec.strangers.is_empty() => {
                        // (a command that is not in the history stays marked in the log; its notice goes)
                        l.rec.seen_strangers.extend(std::mem::take(&mut l.rec.strangers).into_keys());
                        Some("Checked the commands in the log of {name}'s Sentry USB that Sentry Mate did not send.")
                    }
                    "takeover" if l.takeover(now).is_some() => {
                        l.rec.takeover_seen_ms = l.rec.takeovers.last().map(|t| t.at_ms);
                        Some("Checked the new connection that took the place of {name}'s Sentry USB.")
                    }
                    "relock" if l.rec.relock.is_some() => {
                        unlocked = l.rec.relock.take();
                        l.rec.relock_seen_ms = unlocked.as_ref().map(|r| r.at_ms);
                        l.rec.relock_seen_said_ms = unlocked.as_ref().and_then(|r| r.said_ms);
                        Some("Checked {name}, which its Sentry USB could not lock again by itself.")
                    }
                    _ => None,
                };
                if did.is_some() {
                    if let Err(e) = st.save_link(app, car) {
                        // (not written down: it is not acknowledged here either, and can be again)
                        if let Some(l) = st.links.get_mut(&car) {
                            l.rec = before;
                        }
                        return Err(e);
                    }
                    st.tell_links(app);
                    if let Some(r) = unlocked {
                        st.tell_of(app, car, &r.id);
                    }
                }
                Ok(did)
            })
        })
        .await?;
    v.mark_audited();
    if let Some(said) = did {
        let name = app.blocking(move |app| Ok(app.car_name(car))).await?;
        let said = said.replace("{name}", &name);
        v.audit(&app, "car-link-acknowledged", Some(&target("car", Some(car), "")), &said).await?;
    }
    Ok(Json(json!({ "car": ids::car(car), "acknowledged": true })))
}
