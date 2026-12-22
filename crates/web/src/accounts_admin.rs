//! Accounts, the two-step rule and the audit log, for admins (docs/ui-api.md, "Sign-in, accounts and
//! preferences"):
//!
//! | Route | |
//! |---|---|
//! | `GET /accounts` | `{ items, next, total }`, by name |
//! | `POST /accounts` | `{ name, password, role, cars, confirm_password }` -> 201 |
//! | `GET`/`PATCH`/`DELETE /accounts/{account}` | PATCH with `version`: `role`, `cars`, `password` |
//! | `DELETE /accounts/{account}/two-step` | turns another account's two-step sign-in off (a lost phone) |
//! | `GET`/`PUT /two-step-policy` | `{ everyone, outside }` |
//! | `GET /audit` | `{ items: [{ at_ms, account, action, group, target, summary, car, address }], next }`; `group=`, `who=` |
//!
//! An account is `{ id, name, role, cars, two_step, two_step_required, created_ms, version }`. Every change to an
//! account asks for the acting admin's own password again (`confirm_password` in the body, or the
//! `X-Sentry-Mate-Password` header): without it `403 password_needed`, a wrong one `403 wrong_password`. When the
//! acting admin has two-step sign-in on, a code from the app or a recovery code too (`code`, or the
//! `X-Sentry-Mate-Code` header; used up, one per request): without it or wrong `401 wrong_code`. Account
//! names can't be changed (remove the account and add it again). Two-step sign-in is required for everyone or from
//! outside the home network ([`/two-step-policy`]), not per account: `two_step_required: true` on one account is
//! `422`. That rule is for every account, so only an admin who sees every car changes it.
//!
//! What an admin gave out works without their account (the Stream Deck link, a login of the built-in MQTT broker, an
//! upload token), and goes on working when the account is removed, demoted or given other cars: a deck or a CAN Bridge
//! of the household is never cut off by itself. The answer of such a PATCH or DELETE lists them in `still_on`
//! (`still_on()` here), and a notice names such a link or login until it is turned off or made again.

use crate::auth::{parse_role, role_str};
use crate::control::settings as control;
use crate::ctx::{Admin, JsonBody, Viewer, cars_json, split_details};
use crate::error::{ApiError, ApiResult, Fields};
use crate::events::Event;
use crate::{AppState, Params, ids};
use accounts::{AccountId, AccountView, CarAccess, CodeOnce, Confirm, NewAccount};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use model::CarId;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub const PASSWORD_HEADER: &str = "x-sentry-mate-password";
pub const PASSWORD_ENCODED_HEADER: &str = "x-sentry-mate-password-encoded";
pub const CODE_HEADER: &str = "x-sentry-mate-code";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/accounts", get(list).post(create))
        .route("/api/v1/accounts/{account}", get(one).patch(patch).delete(remove))
        .route("/api/v1/accounts/{account}/two-step", delete(two_step_off))
        .route("/api/v1/two-step-policy", get(get_policy).put(put_policy))
        .route("/api/v1/audit", get(audit))
}

/// A header's value as text: its bytes as UTF-8 (a password is any text, not only visible ASCII). `Err` when the
/// bytes are not UTF-8 (a browser's `fetch` writes U+0080 to U+00FF as single bytes).
fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<Result<&'a str, ()>> {
    headers.get(name).map(|v| std::str::from_utf8(v.as_bytes()).map_err(|_| ()))
}

/// The acting admin's password asked again: `confirm_password` in the body, else the
/// `X-Sentry-Mate-Password-Encoded` header (percent-encoded UTF-8, for a request whose body is not JSON and a
/// password a header can't hold as it is), else the `X-Sentry-Mate-Password` header (UTF-8).
pub fn confirm_password(body: Option<&JsonBody>, headers: &HeaderMap) -> ApiResult<Zeroizing<String>> {
    if let Some(b) = body
        && let Some(p) = b.str("confirm_password")?
    {
        return Ok(Zeroizing::new(p.to_string()));
    }
    if let Some(raw) = headers.get(PASSWORD_ENCODED_HEADER) {
        return percent_encoding::percent_decode(raw.as_bytes())
            .decode_utf8()
            .map(|p| Zeroizing::new(p.into_owned()))
            .map_err(|_| {
                ApiError::bad_input("confirm_password", "X-Sentry-Mate-Password-Encoded is percent-encoded UTF-8.")
            });
    }
    match header_text(headers, PASSWORD_HEADER) {
        Some(Ok(p)) => Ok(Zeroizing::new(p.to_string())),
        Some(Err(())) => Err(ApiError::bad_input(
            "confirm_password",
            "X-Sentry-Mate-Password is not UTF-8: send the password percent-encoded in X-Sentry-Mate-Password-Encoded.",
        )),
        None => Err(ApiError::new(403, "password_needed", "Type your own password again to change this.").with_fields(
            Fields::one("confirm_password", "Your own password, again.").into_bad_input().fields.unwrap_or_default(),
        )),
    }
}

/// The two-step code that may come with it (`code` in the body, else the header).
pub fn confirm_code(body: Option<&JsonBody>, headers: &HeaderMap) -> ApiResult<Option<String>> {
    if let Some(b) = body
        && let Some(c) = b.str("code")?
    {
        return Ok(Some(c.to_string()));
    }
    // a code is digits or a recovery code: bytes that are not text are a wrong code, not a missing one
    Ok(header_text(headers, CODE_HEADER).map(|c| c.unwrap_or("\u{fffd}").to_string()))
}

fn version_of(a: &AccountView, cars: &CarAccess) -> u64 {
    let mut h = Sha256::new();
    h.update(a.name.as_bytes());
    h.update([0, a.role as u8, u8::from(a.two_step)]);
    match cars.to_list() {
        None => h.update(b"all"),
        Some(list) => {
            for c in list {
                h.update(c.to_le_bytes());
            }
        }
    }
    let d = h.finalize();
    let mut b = [0u8; 8];
    b[2..].copy_from_slice(&d[..6]);
    u64::from_be_bytes(b).max(1)
}

/// An account as the API writes it.
pub fn account_json(app: &AppState, a: &AccountView, cars: &CarAccess) -> Value {
    json!({
        "id": ids::account(a.id),
        "name": a.name,
        "role": role_str(a.role),
        "cars": cars_json(cars),
        "two_step": a.two_step,
        "two_step_required": app.accounts.two_step_policy().everyone,
        "password_needed": a.password_needed,
        "created_ms": a.created_ms,
        "version": version_of(a, cars),
    })
}

fn load(app: &AppState, id: AccountId) -> ApiResult<(AccountView, CarAccess)> {
    let a = app.accounts.account(id).ok_or_else(|| ApiError::not_found("no_such_account"))?;
    let cars = app.accounts.car_access(id)?;
    Ok((a, cars))
}

/// Whether `v` may know of the account `id`, which sees `cars` ([`accounts::Accounts::cars_known`]; `None`: its list of
/// cars is missing): an admin who sees every car each one, an admin of some cars their own and one that sees only cars
/// they see (another account's list would name cars they do not see, and one that sees every car, or whose cars are not
/// known, is not theirs to know of or change). Any other answers as one that does not exist.
pub(crate) fn account_seen(v: &Viewer, id: AccountId, cars: Option<&CarAccess>) -> bool {
    v.sees_every_car() || id == v.id() || matches!(cars, Some(CarAccess::Only(set)) if set.iter().all(|c| v.sees(*c)))
}

/// [`account_seen`], the account's cars read now (`false` when they can't be).
fn seen_now(app: &AppState, v: &Viewer, id: AccountId) -> bool {
    app.accounts.cars_known(id).is_ok_and(|cars| account_seen(v, id, cars.as_ref()))
}

/// Account `id` for `v` ([`account_seen`]): `404 no_such_account` as for one that does not exist.
pub(crate) fn seen_account(app: &AppState, v: &Viewer, id: AccountId) -> ApiResult<()> {
    // (asked first: an id that is no account reads no file)
    if app.accounts.account(id).is_some() && seen_now(app, v, id) {
        Ok(())
    } else {
        Err(ApiError::not_found("no_such_account"))
    }
}

/// The cars an admin of some cars gives an account: a list of cars they see, never every car (an account they make
/// or change would see cars they do not).
fn cars_given(v: &Viewer, cars: &Option<Option<Vec<CarId>>>, creating: bool, f: &mut Fields) {
    if v.sees_every_car() {
        return;
    }
    match cars {
        Some(Some(list)) if list.iter().all(|c| v.sees(*c)) => {}
        None if !creating => {}
        _ => f.add("cars", "Pick cars you see: an admin of some cars gives an account only those."),
    }
}

fn account_id(text: &str) -> ApiResult<AccountId> {
    ids::parse_account(text).ok_or_else(|| ApiError::not_found("no_such_account"))
}

async fn list(State(app): State<AppState>, Admin(v): Admin, q: Params) -> ApiResult<Response> {
    let paging = q.paging()?;
    let after: Option<String> = app.cursor(&q)?;
    // a CSV answer is every account, not one page
    let (limit, after) = if q.wants_csv()? { (usize::MAX - 1, None) } else { (paging.limit, after) };
    let q2 = q.clone();
    app.blocking_writes(move |app| {
        // pages over the accounts `v` is told of alone: a page of an admin of some cars is read on until it is full,
        // and its cursor names the last account it gives (never one they are not told of, nor a hint that one is
        // there)
        let chunk = limit.saturating_add(1);
        let mut from = after;
        let mut items = Vec::new();
        let mut last_name: Option<String> = None;
        let mut more = false;
        'read: loop {
            let raw = app.accounts.list(from.as_deref(), chunk);
            let end = raw.len() < chunk;
            for a in &raw {
                from = Some(a.name.clone());
                if !account_seen(&v, a.id, app.accounts.cars_known(a.id)?.as_ref()) {
                    continue;
                }
                if items.len() == limit {
                    more = true;
                    break 'read;
                }
                items.push(account_json(app, a, &app.accounts.car_access(a.id)?));
                last_name = Some(a.name.clone());
            }
            if end {
                break;
            }
        }
        let next = match (more, &last_name) {
            (true, Some(last)) => Some(app.next_cursor(&q2, last)?),
            _ => None,
        };
        // (an admin of some cars is told of the accounts of their cars alone, not how many others there are)
        let total = if v.sees_every_car() { json!(app.accounts.count()) } else { Value::Null };
        crate::csv::answer(&q2, "accounts", json!({ "items": items, "next": next, "total": total }))
    })
    .await
}

async fn one(State(app): State<AppState>, Admin(v): Admin, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let id = account_id(&id)?;
    app.blocking_writes(move |app| {
        seen_account(app, &v, id)?;
        let (a, cars) = load(app, id)?;
        Ok(Json(account_json(app, &a, &cars)))
    })
    .await
}

/// The cars of a body's `cars`, each one existing, as `v` gives them ([`cars_given`]). What an admin of some cars may
/// not give is said first: a car they do not see answers as one that does not exist, never "unknown" (which would
/// tell them which ids are cars).
fn body_cars(
    app: &AppState,
    v: &Viewer,
    body: &JsonBody,
    creating: bool,
    f: &mut Fields,
) -> ApiResult<Option<Option<Vec<CarId>>>> {
    let cars = body.cars("cars")?;
    cars_given(v, &cars, creating, f);
    if let Some(Some(list)) = &cars
        && list.iter().any(|c| !app.car_exists(*c))
    {
        f.add("cars", "Unknown car in the list.");
    }
    Ok(cars)
}

fn no_per_account_two_step(body: &JsonBody, f: &mut Fields) -> ApiResult<()> {
    if body.bool("two_step_required")? == Some(true) {
        f.add(
            "two_step_required",
            "Two-step sign-in is required for every account or from outside the home network (Accounts, \
             two-step rule), not for one account.",
        );
    }
    Ok(())
}

/// A name in use, as an admin of some cars is told it: whose it is (an account they may not be told of) is not said.
const NAME_IN_USE: &str = "That name can't be used here: pick another.";

async fn create(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Response> {
    body.only(&["name", "password", "role", "cars", "two_step_required", "confirm_password", "code"])?;
    let confirm = confirm_password(Some(&body), &headers)?;
    let code = confirm_code(Some(&body), &headers)?;
    let name = body.req_str("name")?.to_string();
    let password = body.req_str("password")?.to_string();
    let role = body.req_str("role")?;
    let mut f = Fields::new();
    let role = parse_role(role).unwrap_or_else(|| {
        f.add("role", "Must be admin or watch.");
        accounts::Role::WatchOnly
    });
    let given = body_cars(&app, &v, &body, true, &mut f)?;
    let cars = given.unwrap_or(None);
    no_per_account_two_step(&body, &mut f)?;
    f.invalid()?;
    v.mark_audited();
    let v2 = v.clone();
    let out = app
        .blocking_writes(move |app| {
            let _writer = control::account_changing(app)?;
            let one = one_change(app, &v2)?;
            let new = NewAccount { name: &name, password: &password, role, cars };
            let a = app.accounts.create_account(v2.signed_in(), Confirm::new(&confirm, code.as_deref()), new).map_err(
                |e| match e {
                    // names are one per server, also of the accounts an admin of some cars is not told of: that the
                    // name is in use is said (it must be), not that an account has it, nor whose
                    accounts::Error::NameTaken if !v2.sees_every_car() => ApiError::conflict("name_taken", NAME_IN_USE),
                    e => e.into(),
                },
            )?;
            drop(one);
            control::account_changed(app, &v2, a.id, None);
            let cars = app.accounts.car_access(a.id)?;
            Ok(account_json(app, &a, &cars))
        })
        .await?;
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// The account `name` while it is the one that made something at `made_ms` (a later one of the same name is another's)
/// and is an admin now; `None` when it is gone, another's or no longer an admin.
pub(crate) fn maker_now(app: &AppState, name: &str, made_ms: u64) -> Option<AccountView> {
    app.accounts.account_named(name).filter(|a| a.role == accounts::Role::Admin && a.created_ms <= made_ms)
}

/// What the account `a` (as it is now, or was when it was removed) gave out that still works though they may no longer
/// read it themselves, as `v` may know of it: `[{ kind, id, name, car }]`, kind `stream_deck`, `mqtt_login` or
/// `upload_token`. Not what an earlier account of the same name made. Blocking.
fn still_on(app: &AppState, v: &Viewer, a: &AccountView) -> Vec<Value> {
    let mut out: Vec<Value> = crate::resources::stream_deck::left_by(app, v, a).into_iter().collect();
    if v.sees_every_car() {
        out.extend(crate::resources::mqtt_broker::left_by(app, a));
    }
    out.extend(tokens_left_by(app, v, a));
    out
}

/// The upload tokens of [`still_on`]: those in use whose maker is recorded. Blocking, on a thread of the server's
/// runtime.
fn tokens_left_by(app: &AppState, v: &Viewer, a: &AccountView) -> Vec<Value> {
    let Ok(e) = app.service::<engine::Engine>() else { return Vec::new() };
    let Some(tokens) = e.tokens() else { return Vec::new() };
    let list = tokio::runtime::Handle::current().block_on(tokens.list());
    let mut out = Vec::new();
    for t in list.into_iter().filter(|t| !t.revoked && t.created_ms >= a.created_ms) {
        if t.made_by.as_deref() != Some(a.name.as_str()) {
            continue;
        }
        let car = engine::query::keys::car_of_token(&e, &t).ok().flatten();
        let theirs = maker_now(app, &a.name, t.created_ms).is_some_and(|a| {
            a.cars.is_none() || car.is_none_or(|c| app.accounts.car_access(a.id).is_ok_and(|cars| cars.allows(c)))
        });
        if !theirs && car.is_none_or(|c| v.sees(c)) {
            out.push(json!({ "kind": "upload_token", "id": t.id, "name": t.car, "car": car.map(ids::car) }));
        }
    }
    out
}

/// Held while an account change is compared with its version and made ([`one_change`]).
static PATCHING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One change of the accounts or their rule at a time, made by who `v` still is: the guard looked at their session,
/// role and cars before the body came, and that may have taken its time ([`control::unchanged`]). Asked once per
/// request, not before each step of it (an admin may change their own cars, role and password in one). Taken after
/// [`control::account_changing`], and let go before [`control::account_changed`] and [`control::account_removed`].
fn one_change(app: &AppState, v: &Viewer) -> ApiResult<std::sync::MutexGuard<'static, ()>> {
    let one = PATCHING.lock().unwrap_or_else(|e| e.into_inner());
    control::unchanged(app, v)?;
    Ok(one)
}

async fn patch(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    let id = account_id(&id)?;
    body.only(&["version", "name", "role", "cars", "password", "two_step_required", "confirm_password", "code"])?;
    let version = body.version()?;
    let mut f = Fields::new();
    let role = body.str("role")?.map(|r| {
        parse_role(r).unwrap_or_else(|| {
            f.add("role", "Must be admin or watch.");
            accounts::Role::WatchOnly
        })
    });
    {
        let v2 = v.clone();
        app.blocking_writes(move |app| seen_account(app, &v2, id)).await?;
    }
    let cars = body_cars(&app, &v, &body, false, &mut f)?;
    let password = body.str("password")?.filter(|p| !p.is_empty()).map(|p| Zeroizing::new(p.to_string()));
    if let Some(p) = &password
        && let Err(accounts::Error::WeakPassword(why)) = accounts::check_password("", p)
    {
        // refused before anything is changed: a 422 leaves the role and the cars as they were
        f.add("password", why);
    }
    let name = body.str("name")?.map(str::to_string);
    no_per_account_two_step(&body, &mut f)?;
    f.invalid()?;
    // asked for only when something really changes (a page may send the unchanged role and cars along)
    let confirm = confirm_password(Some(&body), &headers);
    let code = confirm_code(Some(&body), &headers)?;
    v.mark_audited();
    let v2 = v.clone();
    app.blocking_writes(move |app| {
        let _writer = control::account_changing(app)?;
        // one change at a time: the version is compared and the change made under one lock, so of two changes
        // sent with the same version one wins and the other gets 409
        let one = one_change(app, &v2)?;
        let (a, now_cars) = load(app, id)?;
        let current = version_of(&a, &now_cars);
        if version != current {
            return Err(ApiError::stale_version(current));
        }
        if let Some(n) = &name
            && n.trim() != a.name
        {
            return Err(ApiError::invalid("name", "Names can't be changed: add a new account instead."));
        }
        let changes = role.is_some_and(|r| r != a.role)
            || cars.as_ref().is_some_and(|c| CarAccess::from_list(c.clone()) != now_cars)
            || password.is_some();
        let confirm = if changes { confirm? } else { Zeroizing::new(String::new()) };
        // the code is used up by the first change; the others in this request ask for the password only
        let once = CodeOnce::default();
        let confirm = Confirm::in_request(&confirm, code.as_deref(), &once);
        // what would be refused is refused before the first step: the steps are saved one by one
        let every_car = cars.as_ref().map_or(now_cars == CarAccess::All, Option::is_none);
        app.accounts.may_become(id, role.unwrap_or(a.role), every_car)?;
        let own = id == v2.id();
        let password_changed = std::cell::Cell::new(false);
        let set_password = || -> ApiResult<()> {
            if let Some(p) = &password {
                app.accounts.set_password(v2.signed_in(), confirm, id, p).map_err(|e| match e {
                    accounts::Error::WeakPassword(why) => ApiError::invalid("password", why),
                    e => e.into(),
                })?;
                password_changed.set(true);
            }
            Ok(())
        };
        let set_role = || -> ApiResult<()> {
            if let Some(r) = role
                && r != a.role
            {
                app.accounts.set_role(v2.signed_in(), confirm, id, r)?;
            }
            Ok(())
        };
        let set_cars = || -> ApiResult<()> {
            if let Some(c) = &cars
                && CarAccess::from_list(c.clone()) != now_cars
            {
                app.accounts.set_cars(v2.signed_in(), confirm, id, c.clone())?;
            }
            Ok(())
        };
        // another account's password first: it is the step that can still fail (the hashing is busy), and then
        // nothing else has changed. One's own last: each step checks the acting password again, and after a new
        // own password the one typed would no longer be it. One's own role after the cars, which only an admin may
        // change.
        let steps = || -> ApiResult<()> {
            if own {
                set_cars()?;
                set_role()?;
                set_password()
            } else {
                set_password()?;
                set_role()?;
                set_cars()
            }
        };
        let done = steps();
        // what was saved is told here and at once, also when a later step failed, and whether or not the browser
        // that asked is still there
        let (now, cars) = load(app, id)?;
        drop(one);
        let changed = now.role != a.role || cars != now_cars;
        if changed {
            app.events.publish(Event::AccountCars { account: id });
        }
        if password_changed.get() {
            app.events.publish(Event::SessionsEnded { account: id });
        }
        if changed {
            control::account_changed(app, &v2, id, Some((a.role, now_cars)));
        }
        done?;
        let mut out = account_json(app, &now, &cars);
        let left = if changed { still_on(app, &v2, &now) } else { Vec::new() };
        if !left.is_empty() {
            out["still_on"] = Value::Array(left);
        }
        Ok(Json(out))
    })
    .await
}

async fn remove(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    let id = account_id(&id)?;
    body.only(&["confirm_password", "code", "version"])?;
    {
        let v2 = v.clone();
        app.blocking_writes(move |app| seen_account(app, &v2, id)).await?;
    }
    let confirm = confirm_password(Some(&body), &headers)?;
    let code = confirm_code(Some(&body), &headers)?;
    v.mark_audited();
    let v2 = v.clone();
    let left = app
        .blocking_writes(move |app| {
            let _writer = control::account_changing(app)?;
            let one = one_change(app, &v2)?;
            // (its cars may be others than when this was asked for)
            seen_account(app, &v2, id)?;
            let was = app.accounts.account(id);
            app.accounts.remove_account(v2.signed_in(), Confirm::new(&confirm, code.as_deref()), id)?;
            drop(one);
            app.events.publish(Event::SessionsEnded { account: id });
            control::account_removed(app, &v2, id);
            app.prefs.remove(id)?;
            Ok(was.map(|a| still_on(app, &v2, &a)).unwrap_or_default())
        })
        .await?;
    let mut out = json!({ "deleted": true, "id": ids::account(id) });
    if !left.is_empty() {
        out["still_on"] = Value::Array(left);
    }
    Ok(Json(out))
}

async fn two_step_off(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    let id = account_id(&id)?;
    body.only(&["confirm_password", "code"])?;
    {
        let v2 = v.clone();
        app.blocking_writes(move |app| seen_account(app, &v2, id)).await?;
    }
    let confirm = confirm_password(Some(&body), &headers)?;
    let code = confirm_code(Some(&body), &headers)?;
    v.mark_audited();
    let v2 = v.clone();
    let out = app
        .blocking_writes(move |app| {
            let _one = one_change(app, &v2)?;
            // (its cars may be others than when this was asked for)
            seen_account(app, &v2, id)?;
            app.accounts.disable_two_step(v2.signed_in(), Confirm::new(&confirm, code.as_deref()), id)?;
            let (a, cars) = load(app, id)?;
            Ok(Json(account_json(app, &a, &cars)))
        })
        .await?;
    // its open streams check again whether the two-step rules still let it in
    app.events.publish(Event::SessionsEnded { account: id });
    Ok(out)
}

async fn get_policy(State(app): State<AppState>, Admin(_): Admin) -> Json<Value> {
    let p = app.accounts.two_step_policy();
    Json(json!({ "everyone": p.everyone, "outside": p.outside }))
}

/// Why an admin of some cars may not change the two-step rule: it decides how every account signs in, also those that
/// see cars they do not.
const RULE_OF_ALL: &str = "The two-step rule is for every account: only an admin who sees every car can change it.";

async fn put_policy(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["everyone", "outside", "confirm_password", "code"])?;
    v.every_car(RULE_OF_ALL)?;
    let (everyone, outside) = (body.bool("everyone")?, body.bool("outside")?);
    let confirm = confirm_password(Some(&body), &headers)?;
    let code = confirm_code(Some(&body), &headers)?;
    v.mark_audited();
    let v2 = v.clone();
    let policy = app
        .blocking_writes(move |app| {
            let _one = one_change(app, &v2)?;
            let confirm = Confirm::new(&confirm, code.as_deref());
            Ok(app.accounts.change_two_step_policy(v2.signed_in(), confirm, everyone, outside)?)
        })
        .await?;
    // every open stream checks at once whether the new rule still lets its account in
    app.events.publish(Event::PolicyChanged);
    Ok(Json(json!({ "everyone": policy.everyone, "outside": policy.outside })))
}

/// Whether an admin who sees only `v`'s cars may read an entry `code` about `car`: one about a car they see,
/// and of the entries about no car only the sign-ins', the accounts' and the server settings' (an integration's,
/// an import's or a car's entry with no car may be about cars they do not see: a Tesla account added, a rate
/// limit, a lot of imported rows). An admin who sees every car reads every entry.
fn entry_seen(v: &crate::Viewer, code: &str, car: Option<&str>) -> bool {
    if v.sees_every_car() {
        return true;
    }
    match car {
        Some(c) => crate::ids::parse_car(c).is_some_and(|c| v.sees(c)),
        // (car control turned on or off for every car is a setting of the server, though it is listed with the cars' own)
        None if code == "car-control-switched" => true,
        None => matches!(crate::audit_codes::group_of(code), "sign-ins" | "accounts" | "settings"),
    }
}

async fn audit(State(app): State<AppState>, Admin(v): Admin, q: Params) -> ApiResult<Response> {
    let period = q.period(app.now(), None)?;
    let mut paging = q.paging()?;
    let mut start: Option<String> = app.cursor(&q)?;
    // a CSV answer is every matching entry of the period, not one page
    if q.wants_csv()? {
        (paging.limit, start) = (usize::MAX, None);
    }
    let filter = AuditFilter::of(&q)?;
    let q2 = q.clone();
    app.blocking_writes(move |app| {
        let audit = app.accounts.audit();
        // (an admin of some cars: the accounts they are told of, by name and as an entry's target)
        let seen = (!v.sees_every_car()).then(|| {
            let mut names = std::collections::HashSet::new();
            let mut targets = std::collections::HashSet::new();
            for a in app.accounts.list(None, usize::MAX - 1) {
                if seen_now(app, &v, a.id) {
                    targets.insert(format!("account:a{}", a.id));
                    names.insert(a.name);
                }
            }
            (names, targets)
        });
        let mut cursor = start;
        let mut items = Vec::new();
        let next: Option<String>;
        // newest first: skip what is newer than the period, stop at what is older; a filtered list reads on until
        // its page is full of matching entries
        'pages: loop {
            // (an admin of some cars skips the entries of other cars: read on in large pages, as a filtered list)
            let want = if filter.any() || !v.sees_every_car() {
                200
            } else {
                (paging.limit - items.len()).clamp(1, accounts::audit::MAX_PAGE)
            };
            let (entries, page_next) = audit.list_at(want, cursor.as_deref())?;
            let n = entries.len();
            for (i, (at, e)) in entries.into_iter().enumerate() {
                if e.t_ms >= period.to_ms {
                    continue;
                }
                if e.t_ms < period.from_ms {
                    next = None;
                    break 'pages;
                }
                let (target, summary, car) = split_details(&e.details);
                let mut row = crate::audit_codes::readable(&e.action, target, car, summary);
                // an account's entry may name the cars it sees, and count them: an admin of some cars reads only the
                // code's own sentence (which account it was is in `target`)
                if !v.sees_every_car() && crate::audit_codes::group_of(&row.action) == "accounts" {
                    row.summary = crate::audit_codes::said_of(&row.action);
                }
                let group = crate::audit_codes::group_of(&row.action);
                if !entry_seen(&v, &row.action, row.car.as_deref()) {
                    continue;
                }
                // an account they are not told of answers as missing: an entry about it, or one of its sign-ins, is
                // not theirs to read; another entry it made (their own account made, a setting) says neither who nor
                // from where
                let (mut account, mut address) = (e.account.clone(), e.address.clone());
                if let Some((names, targets)) = &seen {
                    let actor_seen = account.as_ref().is_none_or(|a| names.contains(a));
                    let target_seen =
                        row.target.as_deref().is_none_or(|t| !t.starts_with("account:") || targets.contains(t));
                    if !target_seen || (group == "sign-ins" && !actor_seen) {
                        continue;
                    }
                    if !actor_seen {
                        (account, address) = (None, None);
                    }
                }
                // (filtered by who as they read it: an account they are not told of is no one to them)
                if !filter.keeps(group, account.as_deref()) {
                    continue;
                }
                items.push(json!({
                    "at_ms": e.t_ms,
                    "account": account,
                    "action": row.action,
                    "group": group,
                    "target": row.target,
                    "summary": row.summary,
                    "car": row.car,
                    "address": address,
                }));
                if items.len() == paging.limit {
                    // the last of a page that was the oldest: nothing after it
                    next = if i + 1 == n && page_next.is_none() { None } else { Some(at) };
                    break 'pages;
                }
            }
            match page_next {
                Some(c) if n > 0 => cursor = Some(c),
                _ => {
                    next = None;
                    break;
                }
            }
        }
        let next = match next {
            Some(c) => Some(app.next_cursor(&q2, &c)?),
            None => None,
        };
        crate::csv::answer(&q2, "audit-log", json!({ "items": items, "next": next }))
    })
    .await
}

/// The audit list's filters: `group=<id>[,<id>]` (see [`crate::audit_codes::GROUPS`], and `other`) and
/// `who=<account name>` (`*server`: the entries the server wrote itself, with no account).
struct AuditFilter {
    groups: Option<Vec<String>>,
    who: Option<Option<String>>,
}

impl AuditFilter {
    fn of(q: &Params) -> ApiResult<AuditFilter> {
        let groups = match q.get("group").map(str::trim).filter(|g| !g.is_empty()) {
            None => None,
            Some(text) => {
                let mut list = Vec::new();
                for g in text.split(',').map(str::trim).filter(|g| !g.is_empty()) {
                    let known =
                        g == crate::audit_codes::OTHER || crate::audit_codes::GROUPS.iter().any(|(id, _)| *id == g);
                    if !known {
                        let ids: Vec<&str> = crate::audit_codes::GROUPS.iter().map(|(id, _)| *id).collect();
                        return Err(ApiError::bad_input(
                            "group",
                            &format!("Must be one of {}, other.", ids.join(", ")),
                        ));
                    }
                    list.push(g.to_string());
                }
                Some(list)
            }
        };
        let who = match q.get("who").map(str::trim).filter(|w| !w.is_empty()) {
            None => None,
            Some("*server") => Some(None),
            Some(name) => Some(Some(name.to_string())),
        };
        Ok(AuditFilter { groups, who })
    }

    fn any(&self) -> bool {
        self.groups.is_some() || self.who.is_some()
    }

    fn keeps(&self, group: &str, account: Option<&str>) -> bool {
        self.groups.as_ref().is_none_or(|g| g.iter().any(|x| x == group))
            && self.who.as_ref().is_none_or(|w| match (w, account) {
                (None, None) => true,
                (Some(w), Some(a)) => w.eq_ignore_ascii_case(a),
                _ => false,
            })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use axum::http::HeaderValue;

    fn headers(name: &'static str, value: &[u8]) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(name, HeaderValue::from_bytes(value).unwrap());
        h
    }

    #[test]
    fn the_password_header_is_utf8_or_percent_encoded() {
        let p = confirm_password(None, &headers(PASSWORD_HEADER, "pässwort 鍵".as_bytes())).unwrap();
        assert_eq!(p.as_str(), "pässwort 鍵");
        // what a browser's fetch writes for U+00E4: one byte, not UTF-8
        let e = confirm_password(None, &headers(PASSWORD_HEADER, b"p\xe4sswort")).unwrap_err();
        assert_eq!((e.status, e.code), (400, "bad_input"));
        let p = confirm_password(None, &headers(PASSWORD_ENCODED_HEADER, b"%20p%C3%A4ss%25wort+%E9%8D%B5")).unwrap();
        assert_eq!(p.as_str(), " päss%wort+鍵");
        let e = confirm_password(None, &headers(PASSWORD_ENCODED_HEADER, b"p%E4sswort")).unwrap_err();
        assert_eq!((e.status, e.code), (400, "bad_input"));
        let e = confirm_password(None, &HeaderMap::new()).unwrap_err();
        assert_eq!((e.status, e.code), (403, "password_needed"));
        // a code that is not text is a wrong code, never "no code"
        assert_eq!(confirm_code(None, &headers(CODE_HEADER, b"123456")).unwrap().as_deref(), Some("123456"));
        assert!(confirm_code(None, &headers(CODE_HEADER, b"\xe4")).unwrap().is_some());
        assert_eq!(confirm_code(None, &HeaderMap::new()).unwrap(), None);
    }
}
