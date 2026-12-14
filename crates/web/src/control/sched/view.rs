//! `GET /api/v1/cars/{car}/schedules` (docs/car-control.md, G.1): the list as the Pi sent it, how old it is, the edits
//! under way beside it, and what the account may do with it. It only reads.

use super::commands::VERBS;
use super::{FRESH_MS, Heard, Seen, Version, commands, lock, look, pending};
use crate::control::pairing::PairState;
use crate::control::perm::{self, Control, Who};
use crate::control::settings::{self, Person};
use crate::ctx::{CarParam, Viewer};
use crate::resources::mqtt_broker::BrokerService;
use crate::{ApiError, ApiResult, AppState, ids};
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use carlink::registry;
use engine::Engine;
use model::CarId;
use serde_json::{Map, Value, json};

/// The versions shown of those kept.
const RECENT: usize = 20;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/cars/{car}/schedules", get(read))
}

// (under the command service what the broker said last may be kept, so this counts as a write)
async fn read(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    app.blocking(move |app| view(app, &v, car)).await.map(Json)
}

fn view(app: &AppState, v: &Viewer, car: CarId) -> ApiResult<Value> {
    let e = app.service::<Engine>()?;
    let (s, slug, id, now) = (settings::load(&e)?, ids::car(car), ids::account(v.id()), app.now());
    let who = Who { id: &id, admin: v.is_admin(), sees: true };
    if !perm::may_view_sched(&s, who, &slug, now) {
        return Err(ApiError::no_such_car());
    }
    let rows = commands::rows(app, car);
    let seen = look(app, car)?;
    let heard = {
        let all = lock(&app.control_sched.heard);
        all.get(&car).filter(|h| seen.paired.as_ref().is_some_and(|p| p.login == h.login)).cloned()
    };
    let grant = s.cars.get(&slug).and_then(|c| c.grants.get(&id));
    let edits = who.admin || grant.is_some_and(|g| g.sched == perm::Sched::Edit);
    let list = seen.list.as_ref();
    let mut out = json!({
        "level": if edits { "edit" } else { "view" },
        "shared": list.map(|l| l.shared), "ver": list.map(|l| l.ver), "tz": list.map(|l| &l.tz),
        "recv_ms": list.map(|l| l.recv_ms), "pi_ms": list.map(|l| l.pi_ms),
        "car_read": list.and_then(|l| Some(car_read(l.car_read.as_ref()?, l.as_of_ms()))),
        "items": list.map(|l| l.items.as_slice()).unwrap_or_default(),
        "updating": heard.as_ref().is_some_and(Heard::updating),
        "warmup": {
            "settings": list.and_then(|l| l.item("wu")),
            "status": heard.as_ref().and_then(|h| h.warmup.as_ref()),
            "status_age_ms": heard.as_ref().filter(|h| h.warmup.is_some()).map(|h| now.saturating_sub(h.recv_ms)),
        },
        "pending": pending_rows(&seen, rows, who, now),
        "verbs": verbs(&s, who, &slug, &seen, heard.as_ref(), now),
        "why_not": if edits { why_not(&s, who, &slug, &seen, heard.as_ref(), now) } else { json!({}) },
        "recent": seen.record.versions.iter().rev().take(RECENT).map(|r| recent(app, r, v, who)).collect::<Vec<_>>(),
        "pi": {
            "online": online(app, &e, (&slug, &seen), heard.as_ref(), now)?,
            "ble": heard.as_ref().map(|h| &h.ble), "control_on": heard.as_ref().map(|h| h.control_on),
        },
    });
    if let Some(n) = list.and_then(|l| l.pi_invalid) {
        out["pi_invalid"] = json!(n);
    }
    Ok(out)
}

/// What the Pi says of its last read of the car, with when that was by this server's clock.
fn car_read(r: &Value, as_of_ms: Option<u64>) -> Value {
    let mut out = json!({ "state": r["state"], "ok_ms": r["ok_ms"], "as_of_ms": as_of_ms });
    for k in ["unaddressable", "truncated"] {
        if let Some(v) = r.get(k).filter(|v| !v.is_null()) {
            out[k] = v.clone();
        }
    }
    out
}

/// The commands under way, and those that ended in the last [`pending::SHOWN_MS`]: the account's own, for an admin
/// everyone's.
fn pending_rows(seen: &Seen, rows: Vec<pending::Row>, who: Who<'_>, now: u64) -> Vec<Value> {
    let of = |r: pending::Row| {
        let settled = seen.record.settled.get(&r.id).copied().or_else(|| {
            let o = pending::decide(&r, seen.list.as_ref(), now)?;
            // (decided by the list that is here, not noted with it: it ended when both were)
            let at = match (o, r.ended_ms) {
                (pending::Outcome::NotSeen, Some(t)) => t.saturating_add(pending::READ_BACK_MS),
                (_, t) => t.max(seen.list.as_ref().map(|l| l.recv_ms)).unwrap_or(now),
            };
            Some((o, at))
        });
        if pending::ended(&r, settled).is_some_and(|t| now >= t.saturating_add(pending::SHOWN_MS)) {
            return None;
        }
        let item = pending::item_of(&r).map(str::to_string);
        Some(json!({
            "id": r.id, "verb": r.verb, "item": item, "status": r.status, "ver": r.sched.as_ref().map(|s| s.ver),
            "read_back": r.sched.as_ref().map(|s| s.read_back), "outcome": settled.map(|s| s.0), "code": r.code,
            "msg": r.msg, "args": r.args, "at_ms": r.at_ms, "deadline_ms": r.exec_deadline_ms,
            "waiting": r.waiting, "cancel_why": r.cancel_why,
            "you": r.account == who.id,
        }))
    };
    rows.into_iter().filter(|r| who.admin || r.account == who.id).filter_map(of).collect()
}

/// What the account may send now, of the commands the Pi knows (as its last status says; all before one came). Each
/// with the least it asks: turning something off asks to confirm (tier 1) where this says 0.
fn verbs(s: &Control, who: Who<'_>, slug: &str, seen: &Seen, heard: Option<&Heard>, now: u64) -> Vec<Value> {
    let on: Map<String, Value> = ["enabled", "on"].map(|k| (k.to_string(), json!(true))).into_iter().collect();
    let verified = seen.paired.as_ref().is_some_and(|p| p.state == PairState::Verified);
    let known = |v: &str| heard.is_none_or(|h| h.verbs.iter().any(|k| k == v));
    let may = |v: &&str| known(v).then(|| perm::may(s, who, slug, verified, v, &on, now).ok()).flatten();
    VERBS.iter().filter_map(may).map(|v| json!({ "verb": v.name, "tier": registry::tier(v, &on) })).collect()
}

/// Why an account that may edit can't send one of the commands: the Sentry USB does not know it (`not_supported`), it
/// is turned off for the car (`verb_off`), or the reason of its `403`.
fn why_not(s: &Control, who: Who<'_>, slug: &str, seen: &Seen, heard: Option<&Heard>, now: u64) -> Value {
    let on: Map<String, Value> = ["enabled", "on"].map(|k| (k.to_string(), json!(true))).into_iter().collect();
    let verified = seen.paired.as_ref().is_some_and(|p| p.state == PairState::Verified);
    let of = |v: &&str| {
        if heard.is_some_and(|h| !h.verbs.iter().any(|k| k == *v)) {
            return Some((v.to_string(), json!("not_supported")));
        }
        let why = perm::may(s, who, slug, verified, v, &on, now).err()?;
        let off = s.cars.get(slug).is_some_and(|c| c.verbs_off.contains(*v));
        Some((v.to_string(), json!(if off { "verb_off" } else { why.reason() })))
    };
    Value::Object(VERBS.iter().filter_map(of).collect())
}

/// A version as the page lists it: who made it only to an admin who may know of the account, and to the one it was.
fn recent(app: &AppState, v: &Version, viewer: &Viewer, who: Who<'_>) -> Value {
    let mut out = json!({
        "ver": v.ver, "origin": v.origin, "at_ms": v.at_ms, "first": v.first, "added": v.added,
        "changed": v.changed, "removed": v.removed, "names": v.names, "details": v.details,
        "you": v.by.as_deref() == Some(who.id),
    });
    if who.admin {
        let by = |id: &String| match ids::parse_account(id).and_then(|id| Person::of(app, id)) {
            Some(p) if !p.known_to(viewer) => json!({ "account": null, "name": null, "hidden": true }),
            p => json!({ "account": id, "name": p.map(|p| p.view.name), "hidden": false }),
        };
        out["by"] = json!(v.by.as_ref().map(by));
    }
    out
}

/// D.7: its last status is fresh and its connection takes commands.
fn online(app: &AppState, e: &Engine, (slug, seen): (&str, &Seen), heard: Option<&Heard>, now: u64) -> ApiResult<bool> {
    let (Some(p), Some(h)) = (&seen.paired, heard) else { return Ok(false) };
    if now.saturating_sub(h.recv_ms) > FRESH_MS {
        return Ok(false);
    }
    let (Some(login), Ok(broker)) = (super::login_id(e, p)?, app.service::<BrokerService>()) else { return Ok(false) };
    Ok(broker.broker().subscribed(&login, &carlink::envelope::Kind::Req.topic(slug)))
}
