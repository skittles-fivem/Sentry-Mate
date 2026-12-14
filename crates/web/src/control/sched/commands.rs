//! `POST /api/v1/cars/{car}/schedules/commands`: the one way an edit of the schedules leaves this server, always
//! something a person just did (docs/car-control.md, S.3 and G.2). This part checks what is the schedules' own (the
//! verb, its values, who may, whether the list here already says otherwise); the limits, numbering, signing, sending
//! and keeping the command are the command service's, reached through [`Commands`] alone.

use super::pending::{Outcome, Row};
use super::{List, conflict_said, look};
use crate::control::issue::bad_args;
use crate::control::pairing::{PairState, Paired};
use crate::control::perm::{self, Who};
use crate::control::routes::read_command;
use crate::control::settings;
use crate::ctx::{CarParam, JsonBody, Viewer, target};
use crate::{ApiError, ApiResult, AppState, ids};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use carlink::registry::{self, Verb};
use engine::Engine;
use model::CarId;
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// The commands of this route: every other one goes by `/commands`.
pub const VERBS: [&str; 6] =
    ["sched-add", "sched-edit", "sched-delete", "warmup-set", "warmup-test-start", "warmup-test-stop"];

pub type Answer<'a, T> = Pin<Box<dyn Future<Output = ApiResult<T>> + Send + 'a>>;

/// Checks to run right before a command is signed (they read the database: from blocking work).
pub use crate::control::service::Gates;

/// A command to send for a person, its verb, values and permission checked.
pub struct Ask {
    pub viewer: Viewer,
    pub car: CarId,
    pub verb: &'static Verb,
    /// As they are sent (no key with `null`).
    pub args: Map<String, Value>,
    /// The `Idempotency-Key`, and the body it came with (a key used again with another body is refused).
    pub key: Option<String>,
    pub body: Map<String, Value>,
    /// The schedules' own checks of G.2 step 7, for between `not_in_park` and `busy`.
    pub gates: Gates,
}

/// What the schedules need of the command service (docs/car-control.md D, G): registered as [`Link`].
pub trait Commands: Send + Sync + 'static {
    /// G.2 step 2: refuses a missing or malformed key (and one used with another body), and gives the stored `202` body
    /// of one seen before (`replayed`: true).
    fn seen<'a>(
        &'a self,
        app: &'a AppState,
        viewer: &'a Viewer,
        car: CarId,
        key: Option<&'a str>,
        body: &'a Map<String, Value>,
    ) -> Answer<'a, Option<Value>>;

    /// G.2 from step 4: the rights as they are then, the limits, the early checks with [`Ask::gates`] among them, then
    /// signs, keeps and sends; the `202` body.
    fn issue<'a>(&'a self, app: &'a AppState, ask: Ask) -> Answer<'a, Value>;

    /// The car's commands of [`VERBS`] made since `since_ms`, the newest first (from blocking work).
    fn rows(&self, app: &AppState, car: CarId, since_ms: u64) -> ApiResult<Vec<Row>>;

    /// What the Pi's list tells of the edit `id` (H.3): told once, from blocking work, under no lock of the schedules.
    fn edit_seen(&self, app: &AppState, car: CarId, id: &str, outcome: Outcome);
}

/// The command service, as this part finds it ([`crate::Builder::service`]).
pub struct Link(pub Arc<dyn Commands>);

/// The car's recent commands here.
pub(super) fn rows(app: &AppState, car: CarId) -> Vec<Row> {
    let Ok(link) = app.service::<Link>() else { return Vec::new() };
    link.0.rows(app, car, app.now().saturating_sub(super::ROWS_MS)).unwrap_or_else(|e| {
        tracing::error!("car control: the schedules' commands could not be read: {e}");
        Vec::new()
    })
}

pub(super) fn seen(app: &AppState, car: CarId, edits: &[(String, Outcome)]) {
    if let Ok(link) = app.service::<Link>() {
        edits.iter().for_each(|(id, o)| link.0.edit_seen(app, car, id, *o));
    }
}

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/cars/{car}/schedules/commands", post(send))
}

// ---- the checks

/// The verb and its values (G.2 step 3, without the list).
fn asked(body: &Map<String, Value>) -> ApiResult<(&'static Verb, Map<String, Value>)> {
    let verb = body
        .get("verb")
        .and_then(Value::as_str)
        .filter(|v| VERBS.contains(v))
        .and_then(perm::command)
        .ok_or_else(|| ApiError::new(400, "unknown_verb", "There is no such command for the schedules."))?;
    let args: Map<String, Value> = match body.get("args") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect(),
        Some(_) => return Err(bad_args("args", "not_an_object")),
    };
    registry::validate_args(verb, &args).map_err(|e| bad_args(&e.field, e.why))?;
    // (none of these commands is a risky one: they ask for no step)
    if let Some(k) = ["confirm", "car_code"].into_iter().find(|k| body.get(*k).is_some_and(|v| !v.is_null())) {
        return Err(bad_args(k, "not_for_this_verb"));
    }
    Ok((verb, args))
}

/// Step 4: whether the account sees the schedules, then whether it may send this.
fn allowed(
    app: &AppState,
    (id, admin, car): (&str, bool, CarId),
    paired: Option<&Paired>,
    verb: &Verb,
    args: &Map<String, Value>,
) -> ApiResult<()> {
    let s = settings::load(&*app.service::<Engine>()?)?;
    let (who, slug) = (Who { id, admin, sees: true }, ids::car(car));
    if !perm::may_view_sched(&s, who, &slug, app.now()) {
        return Err(ApiError::no_such_car());
    }
    let verified = paired.is_some_and(|p| p.state == PairState::Verified);
    match perm::may(&s, who, &slug, verified, verb.name, args, app.now()) {
        Ok(_) => Ok(()),
        Err(why) => Err(ApiError::not_allowed().with("reason", why.reason())),
    }
}

/// Step 7, the schedules' own: the Pi shares them, and the list here does not show the item changed or gone since the
/// version the edit was made on (S.3; the Pi decides in the end).
fn unchanged(list: Option<&List>, verb: &str, args: &Map<String, Value>) -> ApiResult<()> {
    let Some(list) = list.filter(|l| l.shared) else {
        return Err(ApiError::conflict("sched_sharing_off", "The Sentry USB does not share its schedules now."));
    };
    let item = match verb {
        "warmup-set" => "wu",
        "sched-edit" | "sched-delete" => args.get("item").and_then(Value::as_str).unwrap_or_default(),
        _ => return Ok(()),
    };
    let base = args.get("base_version").and_then(Value::as_u64).unwrap_or(0);
    let ver = |id: &str| list.item(id).and_then(|i| i.get("ver")).and_then(Value::as_u64);
    // (the older scheduled charging and departure are one setting of the car)
    let other = match item {
        "lc" => ver("ld"),
        "ld" => ver("lc"),
        _ => None,
    };
    if ver(item).is_some_and(|v| v <= base) && other.is_none_or(|v| v <= base) {
        return Ok(());
    }
    Err(ApiError::conflict("changed_on_pi", "This changed on the Sentry USB or in the car since it was loaded.")
        .with("current_ver", list.ver))
}

async fn send(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam, req: Request) -> ApiResult<Response> {
    let (body, key) = read_command(req).await?;
    let body = JsonBody(body);
    body.only(&["verb", "args", "confirm", "car_code"])?;
    let body = body.0;
    let link = app.service::<Link>()?;
    if let Some(sent) = link.0.seen(&app, &v, car, key.as_deref(), &body).await? {
        v.mark_audited();
        return Ok((StatusCode::ACCEPTED, Json(sent)).into_response());
    }
    let (verb, args) = asked(&body)?;

    let (id, admin, of) = (ids::account(v.id()), v.is_admin(), args.clone());
    app.blocking_reads(move |app| {
        let seen = look(app, car)?;
        // (an account that may not see the list is not told its version)
        allowed(app, (&id, admin, car), seen.paired.as_ref(), verb, &of).or_else(|e| match e.code {
            "no_such_car" => Err(e),
            _ => above(seen.list.as_ref(), &of).and(Err(e)),
        })?;
        above(seen.list.as_ref(), &of)
    })
    .await?;

    let of = args.clone();
    let gates: Gates = Arc::new(move |app| unchanged(look(app, car)?.list.as_ref(), verb.name, &of));
    let item = match verb.name {
        "warmup-set" => Some("wu".to_string()),
        _ => args.get("item").and_then(Value::as_str).map(str::to_string),
    };
    let sent = link.0.issue(&app, Ask { viewer: v.clone(), car, verb, args, key, body, gates }).await;
    if sent.as_ref().is_err_and(|e| e.code == "changed_on_pi") {
        let said = conflict_said(&app.car_name(car), item.as_deref(), verb.name);
        v.audit(&app, "car-sched-edit-conflict", Some(&target("car", Some(car), "")), &said).await?;
    }
    Ok((StatusCode::ACCEPTED, Json(sent?)).into_response())
}

/// A version the list here does not have yet can't be what an edit was made on.
fn above(list: Option<&List>, args: &Map<String, Value>) -> ApiResult<()> {
    match args.get("base_version").and_then(Value::as_u64).zip(list) {
        Some((base, l)) if base > l.ver => Err(bad_args("base_version", "newer_than_the_list")),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::tests::{charge, list, warmup};
    use super::*;
    use serde_json::json;

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn an_edit_of_what_changed_since_is_refused_here() {
        let legacy = |id: &str, ver| json!({ "id": id, "type": "legacy_charge", "ver": ver });
        let l = list(9, vec![charge(1, 4), charge(2, 9), legacy("lc", 3), legacy("ld", 7), warmup(5)]);
        let go = |verb: &str, a: Value| unchanged(Some(&l), verb, &args(a)).map_err(|e| (e.code, e.extra));
        let no = Err(("changed_on_pi", args(json!({ "current_ver": 9 }))));
        assert_eq!(go("sched-edit", json!({ "base_version": 4, "item": "ch-1" })), Ok(()), "others changed, not it");
        assert_eq!(go("sched-edit", json!({ "base_version": 3, "item": "ch-1" })), no);
        assert_eq!(go("sched-delete", json!({ "base_version": 8, "item": "ch-2" })), no);
        assert_eq!(go("sched-delete", json!({ "base_version": 9, "item": "ch-7" })), no, "gone");
        assert_eq!(go("sched-edit", json!({ "base_version": 6, "item": "lc" })), no, "its other half changed");
        assert_eq!(go("sched-edit", json!({ "base_version": 7, "item": "lc" })), Ok(()));
        assert_eq!(go("warmup-set", json!({ "base_version": 4 })), no);
        assert_eq!(go("warmup-set", json!({ "base_version": 5 })), Ok(()));
        assert_eq!(go("sched-add", json!({ "base_version": 0 })), Ok(()), "an add never conflicts");
        let mut off = l.clone();
        off.shared = false;
        for l in [None, Some(&off)] {
            for verb in VERBS {
                let e = unchanged(l, verb, &args(json!({ "base_version": 9, "item": "ch-1" }))).unwrap_err();
                assert_eq!(e.code, "sched_sharing_off", "{verb}");
            }
        }
    }

    #[test]
    fn only_the_schedules_own_commands_with_good_values() {
        let code = |b: Value| asked(&args(b)).map(|_| ()).map_err(|e| (e.code, e.extra.get("field").cloned()));
        for verb in ["wake", "charge-schedule-add", "ping", "summon", "cancel", "x", ""] {
            assert_eq!(code(json!({ "verb": verb })), Err(("unknown_verb", None)), "{verb}");
        }
        assert_eq!(code(json!({ "args": {} })), Err(("unknown_verb", None)));
        assert_eq!(code(json!({ "verb": "warmup-test-start" })), Ok(()));
        assert_eq!(code(json!({ "verb": "warmup-test-start", "args": { "x": null } })), Ok(()), "null is absent");
        let del = |item: &str| json!({ "verb": "sched-delete", "args": { "base_version": 1, "item": item } });
        assert_eq!(code(del("ch-1")), Ok(()));
        for item in ["wu", "lc", "ld", "x"] {
            assert_eq!(code(del(item)), Err(("bad_args", Some(json!("item")))), "{item}");
        }
        let mut b = del("ch-1");
        b["confirm"] = json!({ "password": "x" });
        assert_eq!(code(b), Err(("bad_args", Some(json!("confirm")))));
        assert_eq!(code(json!({ "verb": "warmup-test-stop", "args": [] })), Err(("bad_args", Some(json!("args")))));
    }
}
