//! Car control's settings and who may do what (docs/car-control.md, F and G). The rules themselves are [`super::perm`]'s.
//!
//! | Route | |
//! |---|---|
//! | `GET`/`PUT /settings/car-control` (admin) | the switch for every car and each car's own settings, with who can do what on it |
//! | `GET`/`PUT /account/car-control` | the steps an account asks of itself before its own risky commands |
//! | `GET`/`PUT /accounts/{account}/car-control` (admin) | what another account may do on each car; one's own car-code slots |
//! | `POST /car-control/off`, `POST /cars/{car}/control/off` (admin) | off now, with the password alone |
//!
//! - **Kept** in the database setting [`KEY`], absent until something in it is not its default. One that can't be read
//!   is an error, never taken for an empty one (a minimum an admin set must not read as none).
//! - **Every change** asks for the password, and for a two-step code too unless it only takes rights away or adds
//!   protection ([`perm::level`]). It is tried first without saving (a mistake is said before a code is used up), then
//!   made under the settings' lock, where it must still ask for no more than was confirmed.
//! - **Who makes it** must still be what the guard found when it is made ([`unchanged`]): a body and a password take
//!   their time, and an admin may lose the role or a car meanwhile.
//! - **A grant**, and a car-code slot, goes with the account, and when the account no longer sees the car
//!   ([`account_changed`]): it does not come back with the car. One an admin has from before counts for nothing, and
//!   goes when the account is made a watch account again: no right comes back that nobody gave.
//! - Stopping the commands under way when something is turned off is the command service's: it is told of every change
//!   here, of the pairings and of an account's role or cars ([`super::service::rights_changed`]).

use super::pairing::{self, PairState, Pairing};
use super::perm::{self, Car, Control, Gained, Grant, GrantRole, Level, SLOT_FORM, Sched, Steps, Who};
use crate::accounts_admin::{account_seen, confirm_password, seen_account};
use crate::ctx::{Admin, CarParam, JsonBody, Viewer, audit_details, target, target_of_car};
use crate::resources::mqtt_broker as broker;
use crate::resources::notices::Notice;
use crate::resources::settings::CHANGES;
use crate::{ApiError, ApiResult, AppState, ids};
use accounts::{AccountId, AccountView, CarAccess, Role};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use carlink::registry::{Group, VERBS};
use engine::Engine;
use model::CarId;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The database setting (absent: nothing was ever set up).
pub const KEY: &str = "car_control";
/// How long the other admins are told that one came to see a car with control on.
pub const GAINED_MS: u64 = 7 * 86_400_000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/settings/car-control", get(read).put(change_settings))
        .route("/api/v1/account/car-control", get(read_own).put(change_own))
        .route("/api/v1/accounts/{account}/car-control", get(read_account).put(change_account))
        .route("/api/v1/car-control/off", post(all_off))
        .route("/api/v1/cars/{car}/control/off", post(car_off))
}

// ---- the setting

/// The saved settings, all off when there are none.
pub fn load(e: &Engine) -> ApiResult<Control> {
    match e.db().setting(KEY) {
        Ok(None) => Ok(Control::default()),
        Ok(Some(v)) => serde_json::from_value(v)
            .map_err(|e| ApiError::server(format!("car control's settings can't be read: {e}"))),
        Err(e) => Err(ApiError::server(format!("reading car control's settings: {e}"))),
    }
}

fn save(e: &Engine, c: &Control) -> ApiResult<()> {
    let r = if *c == Control::default() {
        e.db().remove_setting(KEY).map(|_| ())
    } else {
        e.db().set_setting(KEY, serde_json::to_value(c)?)
    };
    r.map_err(|e| ApiError::server(format!("saving car control's settings: {e}")))
}

/// Saves `after` unless it is what `before` was. What says nothing goes first, and so do the grants that count for
/// nothing (`gone`) in the cars that changed.
fn save_changed(
    e: &Engine,
    now: u64,
    before: &Control,
    after: &mut Control,
    gone: impl Fn(&str, &str) -> bool,
) -> ApiResult<()> {
    after.cars.retain(|_, c| *c != Car::default());
    after.steps.retain(|_, s| *s != Steps::default());
    if after == before {
        return Ok(());
    }
    for (slug, c) in &mut after.cars {
        if before.cars.get(slug) != Some(&*c) {
            c.grants.retain(|account, _| !gone(slug, account));
        }
    }
    after.cars.retain(|_, c| *c != Car::default());
    after.admin_gained.retain(|g| now.saturating_sub(g.at_ms) < GAINED_MS);
    save(e, after)
}

/// Whether a grant counts for nothing: its account is gone, or does not see the car.
fn grant_gone(app: &AppState, slug: &str, account: &str) -> bool {
    let Some(id) = ids::parse_account(account) else { return true };
    if app.accounts.account(id).is_none() {
        return true;
    }
    // (what an account lost went with the car already: this is what a crash between the two left)
    let sees = |cars: CarAccess| ids::parse_car(slug).is_some_and(|c| cars.allows(c));
    // (one that can't be read is kept)
    app.accounts.car_access(id).is_ok_and(|cars| !sees(cars))
}

pub(super) struct Changed {
    before: Control,
    after: Control,
}

/// That the request's session still signs its account in: it may have been ended since the guard looked (signed out
/// everywhere, a new password).
pub(super) fn signed_in_still(app: &AppState, v: &Viewer) -> ApiResult<()> {
    match app.accounts.authenticate(v.token(), v.client()) {
        Ok(s) if !s.two_step_setup_only && s.account.id == v.id() => Ok(()),
        _ => Err(ApiError::not_signed_in()),
    }
}

/// That `v` is still signed in and has the role and the cars the guard found: a change is refused that was sent before
/// it lost them. Called right before the change is made: under the settings' lock here, under the accounts' own for a
/// change of an account.
pub(crate) fn unchanged(app: &AppState, v: &Viewer) -> ApiResult<()> {
    signed_in_still(app, v)?;
    let now = Person::of(app, v.id()).ok_or_else(ApiError::not_signed_in)?;
    if v.is_admin() && now.view.role != Role::Admin {
        return Err(ApiError::admin_only());
    }
    if now.view.role != v.role() || now.cars != *v.cars() {
        return Err(changed_meanwhile("Your own account was changed just now. Load this again."));
    }
    Ok(())
}

fn changed_meanwhile(why: &str) -> ApiError {
    ApiError::conflict("changed_meanwhile", why)
}

type Change = Arc<dyn Fn(&AppState, &mut Control) -> ApiResult<()> + Send + Sync>;

/// `f` made under the settings' lock, when it asks for no more than `allowed` and `by` may still make it (`None`: the
/// server itself).
fn make(app: &AppState, by: Option<&Viewer>, allowed: Level, f: &Change) -> ApiResult<Changed> {
    let _one = CHANGES.lock().unwrap_or_else(|p| p.into_inner());
    by.map_or(Ok(()), |v| unchanged(app, v))?;
    let e = app.service::<Engine>()?;
    let before = load(&e)?;
    let mut after = before.clone();
    f(app, &mut after)?;
    if perm::level(&before, &after) > allowed {
        // (changed by another since it was tried)
        return Err(changed_meanwhile("Someone changed this just now. Load it again."));
    }
    save_changed(&e, app.now(), &before, &mut after, |slug, account| grant_gone(app, slug, account))?;
    super::service::rights_changed(app);
    super::sched::settle_up(app, &e);
    Ok(Changed { before, after })
}

/// A change from start to end: tried, confirmed as far as it asks for, made, and written in the audit log.
async fn changing(
    app: &AppState,
    v: &Viewer,
    body: &JsonBody,
    headers: &HeaderMap,
    f: impl Fn(&AppState, &mut Control) -> ApiResult<()> + Send + Sync + 'static,
) -> ApiResult<()> {
    let f: Change = Arc::new(f);
    let tried = f.clone();
    let level = app
        .blocking(move |app| {
            let before = load(&*app.service::<Engine>()?)?;
            let mut after = before.clone();
            tried(app, &mut after)?;
            Ok(perm::level(&before, &after))
        })
        .await?;
    match level {
        Level::Full => broker::reconfirm(app, v, body, headers).await?,
        Level::Password => {
            let password = confirm_password(Some(body), headers)?;
            let v = v.clone();
            app.blocking(move |app| Ok(app.accounts.confirm_password_only(v.signed_in(), &password)?)).await?;
        }
    }
    let v = v.clone();
    app.blocking(move |app| audit(app, &v, &make(app, Some(&v), level, &f)?)).await
}

// ---- what a body says

/// A JSON object inside a body, with where it is (`cars.c1`) for what is wrong in it.
struct Part<'a> {
    at: String,
    map: &'a Map<String, Value>,
}

impl<'a> Part<'a> {
    fn of(at: String, v: &'a Value) -> ApiResult<Part<'a>> {
        match v {
            Value::Object(map) => Ok(Part { at, map }),
            _ => Err(ApiError::bad_input(&at, "Must be an object.")),
        }
    }

    fn wrong(&self, key: &str, why: &str) -> ApiError {
        ApiError::bad_input(&format!("{}.{key}", self.at), why)
    }

    fn only(&self, allowed: &[&str]) -> ApiResult<()> {
        match self.map.keys().find(|k| !allowed.contains(&k.as_str())) {
            Some(k) => Err(self.wrong(k, "Unknown field.")),
            None => Ok(()),
        }
    }

    fn bool(&self, key: &str) -> ApiResult<Option<bool>> {
        match self.map.get(key) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(self.wrong(key, "Must be true or false.")),
        }
    }

    fn str(&self, key: &str) -> ApiResult<Option<&'a str>> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(self.wrong(key, "Must be text.")),
        }
    }

    fn names(&self, key: &str) -> ApiResult<Option<BTreeSet<String>>> {
        let Some(v) = self.map.get(key) else { return Ok(None) };
        let list = v.as_array().and_then(|l| l.iter().map(|n| n.as_str().map(str::to_string)).collect());
        list.map(Some).ok_or_else(|| self.wrong(key, "Must be a list of names."))
    }

    /// `{ password?, code? }`, this object itself.
    fn patch(&self) -> ApiResult<StepsPatch> {
        self.only(&["password", "code"])?;
        Ok(StepsPatch { password: self.bool("password")?, code: self.bool("code")? })
    }

    /// [`Part::patch`] of the object under `key`.
    fn steps(&self, key: &str) -> ApiResult<StepsPatch> {
        match self.map.get(key) {
            None => Ok(StepsPatch::default()),
            Some(v) => Part::of(format!("{}.{key}", self.at), v)?.patch(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct StepsPatch {
    password: Option<bool>,
    code: Option<bool>,
}

impl StepsPatch {
    fn on(self, s: &mut Steps) {
        s.password = self.password.unwrap_or(s.password);
        s.code = self.code.unwrap_or(s.code);
    }
}

/// The cars of a body's object `key` (`{ "c1": ... }`): each one `v` sees, else `404 no_such_car`.
fn cars_of<'a>(app: &AppState, v: &Viewer, body: &'a JsonBody, key: &str) -> ApiResult<Vec<(CarId, &'a Value)>> {
    let Some(given) = body.get(key) else { return Ok(Vec::new()) };
    let p = Part::of(key.to_string(), given)?;
    p.map
        .iter()
        .map(|(id, of)| match ids::parse_car(id).filter(|c| v.sees_existing(app, *c)) {
            Some(c) => Ok((c, of)),
            None => Err(ApiError::no_such_car()),
        })
        .collect()
}

fn refused(at: &str, (field, why): (&str, String)) -> ApiError {
    ApiError::bad_input(&format!("{at}.{field}"), &why)
}

/// A version of what an answer shows, for the change that carries it back.
fn version_of(shown: &impl Serialize) -> ApiResult<u64> {
    let d = Sha256::digest(serde_json::to_vec(shown)?);
    let mut b = [0u8; 8];
    b[2..].copy_from_slice(&d[..6]);
    Ok(u64::from_be_bytes(b).max(1))
}

// ---- the accounts

/// An account as the rules see it.
pub(super) struct Person {
    pub view: AccountView,
    id: String,
    cars: CarAccess,
    /// `false`: its list of cars is missing, and `cars` is no car.
    cars_known: bool,
}

impl Person {
    /// `None`: gone (or not readable now).
    pub fn of(app: &AppState, id: AccountId) -> Option<Person> {
        let view = app.accounts.account(id)?;
        let known = app.accounts.cars_known(id).ok()?;
        let cars_known = known.is_some();
        let cars = known.unwrap_or_else(|| CarAccess::from_list(Some(Vec::new())));
        Some(Person { view, id: ids::account(id), cars, cars_known })
    }

    pub fn who(&self, car: CarId) -> Who<'_> {
        Who { id: &self.id, admin: self.view.role == Role::Admin, sees: self.cars.allows(car) }
    }

    /// Whether `v` may know of it.
    pub fn known_to(&self, v: &Viewer) -> bool {
        account_seen(v, self.view.id, self.cars_known.then_some(&self.cars))
    }
}

/// The cars `v` sees, by id.
fn cars_seen(app: &AppState, v: &Viewer, s: &Control) -> Vec<CarId> {
    let all = app.cars_existing().unwrap_or_else(|| s.cars.keys().filter_map(|c| ids::parse_car(c)).collect());
    all.into_iter().filter(|c| v.sees_existing(app, *c)).collect()
}

// ---- every car's settings

/// What a change of the settings is compared with: the switch and what each of `cars` has, without who may use it.
fn settings_version(s: &Control, cars: &[CarId]) -> ApiResult<u64> {
    let shown: Vec<(String, Car)> = cars
        .iter()
        .map(|c| {
            let slug = ids::car(*c);
            let mut car = s.cars.get(&slug).cloned().unwrap_or_default();
            (car.grants, car.admin_cc) = Default::default();
            (slug, car)
        })
        .collect();
    version_of(&(s.enabled, s.outside_password, shown))
}

/// The groups that can be turned on, with their verbs (`tier`: the highest the verb can have).
fn catalog() -> Vec<Value> {
    Group::SWITCHABLE
        .iter()
        .map(|g| {
            let verbs: Vec<Value> = VERBS
                .iter()
                .filter(|v| !v.internal && v.group == *g)
                .map(|v| json!({ "verb": v.name, "tier": v.tier, "admin_only": v.admin_only() }))
                .collect();
            json!({ "group": g.name(), "admin_only": g.admin_only(), "verbs": verbs })
        })
        .collect()
}

/// `by` only for an admin who may know of that account.
fn grant_json(app: &AppState, v: &Viewer, g: &Grant) -> Value {
    let known = || ids::parse_account(&g.by).is_some_and(|id| seen_account(app, v, id).is_ok());
    let by = (v.sees_every_car() || known()).then_some(&g.by);
    json!({
        "role": g.role, "groups": g.groups, "allow": g.allow, "deny": g.deny, "sched": g.sched, "t2": g.t2,
        "cc_slot": g.cc_slot, "min": g.min, "expires_ms": g.expires_ms, "by": by, "at_ms": g.at_ms,
    })
}

/// What the account is asked for at home ([`Control::outside_password`] is told once, for every car).
fn asked_json(s: &Control, who: Who<'_>, slug: &str) -> Value {
    let a = perm::risky_steps(s, who, slug, false, false);
    json!({ "password": a.password, "code": a.code, "car_code": a.car_code, "slot": a.slot.is_some() })
}

/// What the Pi's last signed status says of its own switches (F.4), for beside ours; null while none came. Whether its
/// software knows remote start and each change of the car's keys is told because it has no switch of its own there.
fn pi_json(app: &AppState, car: CarId) -> ApiResult<Value> {
    app.control.with(app, |st| {
        st.link(app, car)?;
        let online = st.online(app, car);
        let Some(s) = st.links.get(&car).and_then(|l| l.status.as_ref()) else { return Ok(Value::Null) };
        let get = |k: &str| s.v.get(k).cloned().unwrap_or(Value::Null);
        let knows =
            |verb: &str| s.v.get("verbs").and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| x == verb));
        Ok(json!({
            "status_age_ms": app.now().saturating_sub(s.recv_ms), "online": online, "control_on": s.bool("control_on"),
            "allow": get("allow"), "car_code_required": s.bool("car_code_required"),
            "car_code_slots": s.num("car_code_slots"), "remote_start": knows("remote-start"), "version": get("version"),
            "key_add": knows("key-add"), "key_remove": knows("key-remove"), "key_temporary": knows("key-temporary"),
        }))
    })
}

fn view(app: &AppState, v: &Viewer) -> ApiResult<Json<Value>> {
    let e = app.service::<Engine>()?;
    let (s, pairings, now) = (load(&e)?, pairing::load(&e)?, app.now());
    let seen = cars_seen(app, v, &s);
    let broker = broker::load(&e)?;
    // (an admin of some cars is told of the accounts of their cars alone, and of the others only that there are some)
    let all = app.accounts.list(None, usize::MAX - 1);
    let (people, hidden): (Vec<Person>, Vec<Person>) =
        all.iter().filter_map(|a| Person::of(app, a.id)).partition(|p| p.known_to(v));
    let mut cars = Vec::with_capacity(seen.len());
    for car in &seen {
        let slug = ids::car(*car);
        let c = s.cars.get(&slug).cloned().unwrap_or_default();
        let who: Vec<Value> = people
            .iter()
            .filter_map(|p| {
                let who = p.who(*car);
                let role = perm::role(&s, who, &slug, now);
                // (a grant that ended is shown still: it can be given again)
                let g = c.grants.get(&p.id).filter(|_| who.sees && !who.admin);
                (role.is_some() || g.is_some()).then(|| {
                    json!({
                        "account": p.id, "name": p.view.name, "two_step": p.view.two_step, "role": role,
                        "grant": g.map(|g| grant_json(app, v, g)), "steps": asked_json(&s, who, &slug),
                    })
                })
            })
            .collect();
        let others = hidden.iter().any(|p| perm::role(&s, p.who(*car), &slug, now).is_some());
        let with = pairings.cars.get(&slug).and_then(|p| p.paired.as_ref());
        let paired = with.is_some();
        // (none while no Sentry USB is paired: there is no login to be there)
        let login_ok = with.map(|p| {
            let mut logins = broker.iter().flat_map(|b| &b.logins);
            logins.any(|l| l.is_carlink() && !l.disabled && l.username == p.login)
        });
        cars.push(json!({
            "car": slug, "pairing": pairing::state(pairings.cars.get(&slug), now)?, "login_ok": login_ok,
            "pi": if paired { pi_json(app, *car)? } else { Value::Null },
            "enabled": c.enabled, "auto_off": c.auto_off, "groups": c.groups, "verbs_off": c.verbs_off,
            "remote_start": c.remote_start, "key_mgmt": c.key_mgmt, "key_temporary": c.key_temporary,
            "schedules": c.schedules, "car_code": c.car_code, "min": c.min, "who": who, "others": others,
        }));
    }
    Ok(Json(json!({
        "version": settings_version(&s, &seen)?, "enabled": s.enabled, "can_turn_on": v.sees_every_car(),
        "outside_password": s.outside_password,
        "broker_on": broker.is_some_and(|b| b.enabled) && app.service::<broker::BrokerService>().is_ok(),
        "groups": catalog(), "cars": cars,
    })))
}

async fn viewed(app: &AppState, v: &Viewer) -> ApiResult<Json<Value>> {
    let v = v.clone();
    app.blocking(move |app| view(app, &v)).await
}

/// `GET /settings/car-control`: the switch, and each car the admin sees.
async fn read(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    viewed(&app, &v).await
}

struct CarPatch {
    enabled: Option<bool>,
    groups: Option<BTreeSet<String>>,
    verbs_off: Option<BTreeSet<String>>,
    remote_start: Option<bool>,
    key_mgmt: Option<bool>,
    key_temporary: Option<bool>,
    schedules: Option<bool>,
    /// `"auto_off": null`: turned back on.
    back_on: bool,
    car_code: Option<bool>,
    min: StepsPatch,
}

impl CarPatch {
    fn read(at: String, v: &Value) -> ApiResult<CarPatch> {
        let p = Part::of(at, v)?;
        p.only(&[
            "enabled",
            "groups",
            "verbs_off",
            "remote_start",
            "key_mgmt",
            "key_temporary",
            "schedules",
            "auto_off",
            "car_code",
            "min",
        ])?;
        if p.map.get("auto_off").is_some_and(|v| !v.is_null()) {
            return Err(p.wrong("auto_off", "Only the server sets it: null turns the car back on."));
        }
        let patch = CarPatch {
            enabled: p.bool("enabled")?,
            groups: p.names("groups")?,
            verbs_off: p.names("verbs_off")?,
            remote_start: p.bool("remote_start")?,
            key_mgmt: p.bool("key_mgmt")?,
            key_temporary: p.bool("key_temporary")?,
            schedules: p.bool("schedules")?,
            back_on: p.map.contains_key("auto_off"),
            car_code: p.bool("car_code")?,
            min: p.steps("min")?,
        };
        let named = Car {
            groups: patch.groups.clone().unwrap_or_default(),
            verbs_off: patch.verbs_off.clone().unwrap_or_default(),
            ..Car::default()
        };
        named.check().map_err(|why| refused(&p.at, why))?;
        Ok(patch)
    }

    /// Put on `c`. Turning it on (or back on) needs a pairing this server has the key for.
    fn on(&self, c: &mut Car, pairing: Option<&Pairing>) -> ApiResult<()> {
        let turned_on = self.enabled == Some(true) && !c.enabled;
        if turned_on || (self.back_on && c.auto_off.is_some()) {
            match pairing.and_then(|p| p.paired.as_ref()) {
                None => return Err(pairing::not_paired()),
                Some(d) if d.state == PairState::NeedsRepair => return Err(pairing::needs_repair()),
                Some(_) => c.auto_off = None,
            }
        }
        let set = |now: &mut bool, to: Option<bool>| *now = to.unwrap_or(*now);
        set(&mut c.enabled, self.enabled);
        set(&mut c.remote_start, self.remote_start);
        set(&mut c.key_mgmt, self.key_mgmt);
        set(&mut c.key_temporary, self.key_temporary);
        set(&mut c.schedules, self.schedules);
        set(&mut c.car_code, self.car_code);
        self.min.on(&mut c.min);
        if let Some(g) = &self.groups {
            c.groups = g.clone();
        }
        if let Some(v) = &self.verbs_off {
            c.verbs_off = v.clone();
        }
        Ok(())
    }
}

/// `PUT /settings/car-control`: `{ version, enabled?, outside_password?, cars?: { c1: {...} }, confirm_password, code? }`,
/// only what is to change.
async fn change_settings(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["version", "enabled", "outside_password", "cars", "confirm_password", "code"])?;
    let version = body.version()?;
    let enabled = body.bool("enabled")?;
    let outside = body.bool("outside_password")?;
    let patches: Vec<(String, CarPatch)> = cars_of(&app, &v, &body, "cars")?
        .into_iter()
        .map(|(c, p)| Ok((ids::car(c), CarPatch::read(format!("cars.{}", ids::car(c)), p)?)))
        .collect::<ApiResult<_>>()?;
    let v2 = v.clone();
    changing(&app, &v, &body, &headers, move |app, s| {
        let current = settings_version(s, &cars_seen(app, &v2, s))?;
        if version != current {
            return Err(ApiError::stale_version(current));
        }
        if enabled == Some(true) && !s.enabled {
            // (it turns cars this admin may not see back on)
            v2.every_car("Only an admin who sees every car can turn car control on.")?;
        }
        if outside == Some(false) && s.outside_password {
            // (it counts for the cars this admin may not see too)
            v2.every_car("Only an admin who sees every car can turn this off.")?;
        }
        s.enabled = enabled.unwrap_or(s.enabled);
        s.outside_password = outside.unwrap_or(s.outside_password);
        let pairings = pairing::load(&*app.service::<Engine>()?)?;
        for (slug, p) in &patches {
            p.on(s.cars.entry(slug.clone()).or_default(), pairings.cars.get(slug))?;
        }
        Ok(())
    })
    .await?;
    viewed(&app, &v).await
}

// ---- off

/// `POST /car-control/off`: every car, now.
async fn all_off(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["confirm_password"])?;
    changing(&app, &v, &body, &headers, |_, s| {
        s.enabled = false;
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "enabled": false })))
}

/// `POST /cars/{car}/control/off`: this car, now.
async fn car_off(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["confirm_password"])?;
    let slug = ids::car(car);
    let of = slug.clone();
    changing(&app, &v, &body, &headers, move |_, s| {
        if let Some(c) = s.cars.get_mut(&of) {
            c.enabled = false;
        }
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "car": slug, "enabled": false })))
}

// ---- one's own steps

fn own_view(app: &AppState, v: &Viewer) -> ApiResult<Json<Value>> {
    let e = app.service::<Engine>()?;
    let (s, pairings) = (load(&e)?, super::pairing::load(&e)?.cars);
    let me = Person::of(app, v.id()).ok_or_else(ApiError::not_signed_in)?;
    let cars: Vec<Value> = cars_seen(app, v, &s)
        .into_iter()
        .filter_map(|car| {
            let (who, slug) = (me.who(car), ids::car(car));
            let role = perm::role(&s, who, &slug, app.now())?;
            let car_code = s.cars.get(&slug).is_some_and(|c| c.car_code);
            let edits = who.admin
                || s.cars.get(&slug).and_then(|c| c.grants.get(who.id)).is_some_and(|g| g.sched == Sched::Edit);
            // (what the Schedules tab opens with; a page's menu asks this one route, not one for each car)
            let sched = match perm::may_view_sched(&s, who, &slug, app.now()) {
                false => "none",
                true if edits => "edit",
                true => "view",
            };
            let min = perm::minimum(&s, who, &slug);
            // (an admin has a role on every car: the menu shows nothing of control for one that was never paired)
            let paired = s.cars.contains_key(&slug) || pairings.get(&slug).is_some_and(|p| p.paired.is_some());
            // (whether the account may send a risky command at all: without one its own steps ask for nothing here)
            let grant = s.cars.get(&slug).and_then(|c| c.grants.get(who.id));
            let risky = who.admin || (role == "driver" && grant.is_some_and(|g| g.t2));
            Some(json!({
                "car": slug, "role": role, "min": min, "car_code": car_code, "sched": sched, "paired": paired,
                "risky": risky,
            }))
        })
        .collect();
    let own = s.steps.get(&me.id).copied().unwrap_or_default();
    Ok(Json(json!({
        "steps": own, "two_step": me.view.two_step, "outside_password": s.outside_password, "cars": cars,
    })))
}

/// `GET /account/car-control`: what the account asks of itself, and what an admin asks of it on each car it controls.
async fn read_own(State(app): State<AppState>, v: Viewer) -> ApiResult<Json<Value>> {
    app.blocking(move |app| own_view(app, &v)).await
}

/// `PUT /account/car-control`: `{ steps: { password?, code? }, confirm_password, code? }`.
async fn change_own(
    State(app): State<AppState>,
    v: Viewer,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["steps", "confirm_password", "code"])?;
    let patch = Part::of("steps".into(), body.get("steps").unwrap_or(&Value::Null))?.patch()?;
    let v2 = v.clone();
    changing(&app, &v, &body, &headers, move |app, s| {
        let me = Person::of(app, v2.id()).ok_or_else(ApiError::not_signed_in)?;
        let controls = |c: &CarId| perm::role(s, me.who(*c), &ids::car(*c), app.now()).is_some();
        if !cars_seen(app, &v2, s).iter().any(controls) {
            return Err(ApiError::new(403, "not_allowed", "Your account controls no car."));
        }
        let was = s.steps.get(&me.id).copied().unwrap_or_default();
        let mut own = was;
        patch.on(&mut own);
        if own.code && !was.code && !me.view.two_step {
            return Err(ApiError::invalid("steps.code", "Set up two-step sign-in for your account first."));
        }
        s.steps.insert(me.id, own);
        Ok(())
    })
    .await?;
    app.blocking(move |app| own_view(app, &v)).await
}

// ---- what another account may do

/// The cars both `v` and `p` see.
fn shared_cars(app: &AppState, v: &Viewer, p: &Person, s: &Control) -> Vec<CarId> {
    cars_seen(app, v, s).into_iter().filter(|c| p.cars.allows(*c)).collect()
}

/// What a change of an account's grants is compared with.
fn account_version(s: &Control, p: &Person, cars: &[CarId]) -> ApiResult<u64> {
    let shown: Vec<(String, Option<&Grant>, Option<&String>)> = cars
        .iter()
        .map(|c| {
            let slug = ids::car(*c);
            let car = s.cars.get(&slug);
            let (g, cc) = (car.and_then(|c| c.grants.get(&p.id)), car.and_then(|c| c.admin_cc.get(&p.id)));
            (slug, g, cc)
        })
        .collect();
    version_of(&(p.view.role == Role::Admin, shown))
}

/// The account of a path, as `v` may know of it: `404 no_such_account`.
fn person(app: &AppState, v: &Viewer, text: &str) -> ApiResult<Person> {
    let no = || ApiError::not_found("no_such_account");
    let id = ids::parse_account(text).ok_or_else(no)?;
    seen_account(app, v, id)?;
    Person::of(app, id).ok_or_else(no)
}

fn account_view(app: &AppState, v: &Viewer, account: &str) -> ApiResult<Json<Value>> {
    let p = person(app, v, account)?;
    let e = app.service::<Engine>()?;
    let (s, pairings) = (load(&e)?, pairing::load(&e)?.cars);
    let shared = shared_cars(app, v, &p, &s);
    let cars = shared
        .iter()
        .map(|car| {
            let (who, slug) = (p.who(*car), ids::car(*car));
            let c = s.cars.get(&slug).cloned().unwrap_or_default();
            Ok(json!({
                "car": slug, "role": perm::role(&s, who, &slug, app.now()), "on": s.enabled && c.on(),
                "pairing": pairing::state(pairings.get(&slug), app.now())?,
                "groups": c.groups, "grant": c.grants.get(&p.id).map(|g| grant_json(app, v, g)),
                "admin_cc": c.admin_cc.get(&p.id), "min": c.min, "car_code": c.car_code,
                "steps": asked_json(&s, who, &slug),
            }))
        })
        .collect::<ApiResult<Vec<Value>>>()?;
    Ok(Json(json!({
        "account": p.id, "name": p.view.name, "admin": p.view.role == Role::Admin, "own": p.view.id == v.id(),
        "two_step": p.view.two_step, "version": account_version(&s, &p, &shared)?, "cars": cars,
    })))
}

/// `GET /accounts/{account}/car-control`: what the account may do on each car it and the admin both see.
async fn read_account(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(account): Path<String>,
) -> ApiResult<Json<Value>> {
    app.blocking(move |app| account_view(app, &v, &account)).await
}

/// A grant as a body gives it, whole (`None`: none, `"role": "none"`).
fn read_grant(at: String, v: &Value) -> ApiResult<Option<Grant>> {
    let p = Part::of(at, v)?;
    p.only(&["role", "groups", "allow", "deny", "sched", "t2", "cc_slot", "min", "expires_ms"])?;
    let role = match p.str("role")? {
        Some("driver") => GrantRole::Driver,
        Some("viewer") => GrantRole::Viewer,
        Some("none") => {
            return match p.map.keys().find(|k| *k != "role") {
                Some(k) => Err(p.wrong(k, "Nothing more with \"role\": \"none\".")),
                None => Ok(None),
            };
        }
        _ => return Err(p.wrong("role", "Must be none, viewer or driver.")),
    };
    let sched = match p.str("sched")? {
        None | Some("none") => Sched::None,
        Some("view") => Sched::View,
        Some("edit") => Sched::Edit,
        Some(_) => return Err(p.wrong("sched", "Must be none, view or edit.")),
    };
    let expires_ms = match p.map.get("expires_ms") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .filter(|e| *e <= crate::query::MAX_MS)
                .ok_or_else(|| p.wrong("expires_ms", "Must be a time in ms."))?,
        ),
    };
    let mut min = Steps::default();
    p.steps("min")?.on(&mut min);
    let g = Grant {
        role,
        groups: p.names("groups")?.unwrap_or_default(),
        allow: p.names("allow")?.unwrap_or_default(),
        deny: p.names("deny")?.unwrap_or_default(),
        sched,
        t2: p.bool("t2")?.unwrap_or(false),
        cc_slot: p.str("cc_slot")?.map(str::to_string),
        min,
        expires_ms,
        ..Grant::default()
    };
    g.check().map_err(|why| refused(&p.at, why))?;
    Ok(Some(g))
}

/// Puts `new` in the place of the account's grant on `c`. One that says what the one there says leaves it as it is.
fn put_grant(c: &mut Car, at: &str, account: &str, new: Option<&Grant>, by: &str, now: u64) -> ApiResult<()> {
    let Some(new) = new else {
        c.grants.remove(account);
        return Ok(());
    };
    let was = c.grants.get(account);
    if was.is_some_and(|w| Grant { by: w.by.clone(), at_ms: w.at_ms, ..new.clone() } == *w) {
        return Ok(());
    }
    if new.expired(now) && was.is_none_or(|w| w.expires_ms != new.expires_ms) {
        return Err(ApiError::bad_input(&format!("{at}.expires_ms"), "That time is past already."));
    }
    c.grants.insert(account.to_string(), Grant { by: by.to_string(), at_ms: now, ..new.clone() });
    Ok(())
}

/// `PUT /accounts/{account}/car-control`: `{ version, cars?: { c1: grant }, confirm_password, code? }`, each named
/// car's grant whole; for one's own account `admin_cc?: { c1: slot or null }` alone.
async fn change_account(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(account): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    {
        let (v, account) = (v.clone(), account.clone());
        app.blocking(move |app| person(app, &v, &account).map(|_| ())).await?;
    }
    body.only(&["version", "cars", "admin_cc", "confirm_password", "code"])?;
    let version = body.version()?;
    let grants: Vec<(CarId, Option<Grant>)> = cars_of(&app, &v, &body, "cars")?
        .into_iter()
        .map(|(c, g)| Ok((c, read_grant(format!("cars.{}", ids::car(c)), g)?)))
        .collect::<ApiResult<_>>()?;
    let slots: Vec<(CarId, Option<String>)> = cars_of(&app, &v, &body, "admin_cc")?
        .into_iter()
        .map(|(c, slot)| match slot {
            Value::Null => Ok((c, None)),
            Value::String(s) if carlink::carcode::is_slot_id(s) => Ok((c, Some(s.clone()))),
            _ => Err(ApiError::bad_input(&format!("admin_cc.{}", ids::car(c)), SLOT_FORM)),
        })
        .collect::<ApiResult<_>>()?;
    let (v2, of) = (v.clone(), account.clone());
    changing(&app, &v, &body, &headers, move |app, s| {
        let p = person(app, &v2, &of)?;
        let own = p.view.id == v2.id();
        if own && !grants.is_empty() {
            return Err(ApiError::new(403, "not_allowed", "You can't change your own rights: ask another admin."));
        }
        if !own && !slots.is_empty() {
            return Err(ApiError::new(403, "not_allowed", "An admin's car-code slot is theirs to set."));
        }
        // (the admin sees each, as `cars_of` checked; the account must too)
        if grants.iter().any(|(c, _)| !p.cars.allows(*c)) {
            return Err(ApiError::no_such_car());
        }
        let current = account_version(s, &p, &shared_cars(app, &v2, &p, s))?;
        if version != current {
            return Err(ApiError::stale_version(current));
        }
        let (by, now) = (ids::account(v2.id()), app.now());
        for (car, new) in &grants {
            let slug = ids::car(*car);
            let at = format!("cars.{slug}");
            if new.is_some() && p.view.role == Role::Admin {
                return Err(ApiError::invalid(&at, "An admin can use everything turned on for the car already."));
            }
            put_grant(s.cars.entry(slug).or_default(), &at, &p.id, new.as_ref(), &by, now)?;
        }
        for (car, slot) in &slots {
            let c = s.cars.entry(ids::car(*car)).or_default();
            match slot {
                Some(slot) => c.admin_cc.insert(p.id.clone(), slot.clone()),
                None => c.admin_cc.remove(&p.id),
            };
        }
        Ok(())
    })
    .await?;
    app.blocking(move |app| account_view(app, &v, &account)).await
}

// ---- the audit log

/// The names, or a word for none of them.
fn listed(names: &BTreeSet<String>) -> String {
    if names.is_empty() { "none".into() } else { names.iter().cloned().collect::<Vec<_>>().join(", ") }
}

fn steps_said(s: Steps) -> &'static str {
    match (s.password, s.code) {
        (false, false) => "nothing more",
        (true, false) => "the password",
        (false, true) => "a 2FA code",
        (true, true) => "the password and a 2FA code",
    }
}

/// What changed in a car's own settings, each from what to what.
fn car_said(b: &Car, a: &Car) -> Vec<String> {
    let mut out = Vec::new();
    for (what, was, is) in [
        ("control", b.on(), a.on()),
        ("remote start", b.remote_start, a.remote_start),
        ("adding and removing keys", b.key_mgmt, a.key_mgmt),
        ("temporary keys", b.key_temporary, a.key_temporary),
        ("scheduled commands", b.schedules, a.schedules),
        ("the car code", b.car_code, a.car_code),
    ] {
        if was != is {
            out.push(format!("{what} {}", if is { "on" } else { "off" }));
        }
    }
    if b.enabled != a.enabled && b.on() == a.on() {
        // (off by itself already)
        out.push(format!("its switch {}", if a.enabled { "on" } else { "off" }));
    }
    for (what, was, is) in [("groups", &b.groups, &a.groups), ("commands off", &b.verbs_off, &a.verbs_off)] {
        if was != is {
            out.push(format!("{what} from {} to {}", listed(was), listed(is)));
        }
    }
    if b.min != a.min {
        out.push(format!("risky commands ask everyone for {}, before {}", steps_said(a.min), steps_said(b.min)));
    }
    out
}

/// A grant in words (never its slot's id).
fn grant_said(g: Option<&Grant>) -> String {
    let Some(g) = g else { return "nothing".into() };
    let mut out = vec![match g.role {
        GrantRole::Driver => format!("driver (groups: {})", listed(&g.groups)),
        GrantRole::Viewer => "viewer".into(),
    }];
    if !g.allow.is_empty() {
        out.push(format!("also {}", listed(&g.allow)));
    }
    if !g.deny.is_empty() {
        out.push(format!("never {}", listed(&g.deny)));
    }
    match g.sched {
        Sched::None => {}
        Sched::View => out.push("sees the schedules".into()),
        Sched::Edit => out.push("changes the schedules".into()),
    }
    if g.t2 {
        out.push("risky commands too".into());
    }
    if g.min != Steps::default() {
        out.push(format!("asked for {}", steps_said(g.min)));
    }
    if g.cc_slot.is_some() {
        out.push("with a car-code slot".into());
    }
    if let Some(e) = g.expires_ms {
        out.push(format!("until {}", crate::resources::tesla::utc_minute(e)));
    }
    out.join("; ")
}

/// The audit entries of a change: (code, target, sentence).
fn entries(app: &AppState, c: &Changed) -> Vec<(&'static str, String, String)> {
    let (b, a) = (&c.before, &c.after);
    let mut out = Vec::new();
    if b.enabled != a.enabled {
        let said = format!("Turned car control {} for every car.", if a.enabled { "on" } else { "off" });
        out.push(("car-control-switched", target("settings", None, KEY), said));
    }
    if b.outside_password != a.outside_password {
        let now = if a.outside_password { "now ask" } else { "no longer ask" };
        let said = format!("Risky car commands from outside the home network {now} for the password, on every car.");
        out.push(("car-control-switched", target("settings", None, KEY), said));
    }
    let account = |id: &str| {
        let named = ids::parse_account(id).and_then(|id| app.accounts.account(id)).map(|a| a.name);
        named.unwrap_or_else(|| "an account no longer here".into())
    };
    let accounts: BTreeSet<&String> = b.steps.keys().chain(a.steps.keys()).collect();
    for id in accounts {
        let of = |s: &Control| s.steps.get(id).copied().unwrap_or_default();
        if of(b) != of(a) {
            let (name, is, was) = (account(id), steps_said(of(a)), steps_said(of(b)));
            let said = format!("Risky car commands of {name} now ask for {is} (their own choice), before {was}.");
            out.push(("car-control-steps-changed", target("account", None, id), said));
        }
    }
    let slugs: BTreeSet<&String> = b.cars.keys().chain(a.cars.keys()).collect();
    let none = Car::default();
    for slug in slugs {
        let (was, is) = (b.cars.get(slug).unwrap_or(&none), a.cars.get(slug).unwrap_or(&none));
        let Some(car) = ids::parse_car(slug).filter(|_| was != is) else { continue };
        let name = app.car_name(car);
        let mut said = car_said(was, is);
        // (never whose: an admin of some cars reads this, and may not be told of that account)
        if is.admin_cc.iter().any(|(id, slot)| was.admin_cc.get(id) != Some(slot)) {
            said.push("an admin's car-code slot set".into());
        }
        if was.admin_cc.keys().any(|id| !is.admin_cc.contains_key(id)) {
            said.push("an admin's car-code slot removed".into());
        }
        if !said.is_empty() {
            let said = format!("Changed the control of {name}: {}.", said.join("; "));
            out.push(("car-control-changed", target("car", Some(car), ""), said));
        }
        let given: BTreeSet<&String> = was.grants.keys().chain(is.grants.keys()).collect();
        for id in given {
            let (x, y) = (was.grants.get(id), is.grants.get(id));
            if x != y {
                let (who, from, to) = (account(id), grant_said(x), grant_said(y));
                let said = format!("Changed what {who} may do with {name}: from {from} to {to}.");
                let target = target_of_car(&target("account", None, id), Some(car));
                out.push(("car-control-grant-changed", target, said));
            }
        }
    }
    out
}

/// Writes [`entries`]. Called off the async threads, after the settings' lock.
pub(super) fn audit(app: &AppState, v: &Viewer, c: &Changed) -> ApiResult<()> {
    v.mark_audited();
    if c.before == c.after {
        return Ok(());
    }
    entries(app, c).iter().try_for_each(|(code, target, said)| v.record(app, code, Some(target), said))
}

// ---- what other parts of the server tell it

/// Turns the control of the cars whose pairing needs a repair off by itself (B.4): it stays off once the car is paired
/// again, until an admin turns it back on. The caller holds the settings' lock.
pub(super) fn needs_repair_off(e: &Engine, now: u64, pairings: &BTreeMap<String, Pairing>) -> ApiResult<()> {
    let broken = |slug: &String| {
        let paired = pairings.get(slug).and_then(|p| p.paired.as_ref());
        paired.is_some_and(|d| d.state == PairState::NeedsRepair)
    };
    if !pairings.keys().any(broken) {
        return Ok(());
    }
    let before = match load(e) {
        Ok(s) => s,
        Err(e) => {
            // (nothing is sent on settings that can't be read)
            tracing::error!("car control: {e}");
            return Ok(());
        }
    };
    let mut after = before.clone();
    for (slug, c) in &mut after.cars {
        if broken(slug) && c.on() {
            c.auto_off = Some("needs_repair".into());
        }
    }
    save_changed(e, now, &before, &mut after, |_, _| false)
}

/// Turns a car's control off by itself (`why`: `takeover`, C.2) until an admin turns it back on, and says so in the
/// audit log. One that is off already stays as it is.
pub(super) async fn auto_off(app: &AppState, car: CarId, why: &'static str) -> ApiResult<()> {
    app.blocking(move |app| {
        let off = {
            let _one = CHANGES.lock().unwrap_or_else(|p| p.into_inner());
            let e = app.service::<Engine>()?;
            let before = load(&e)?;
            let mut after = before.clone();
            let on = after.cars.get_mut(&ids::car(car)).filter(|c| c.on());
            let off = on.map(|c| c.auto_off = Some(why.into())).is_some();
            save_changed(&e, app.now(), &before, &mut after, |_, _| false)?;
            super::service::rights_changed(app);
            off
        };
        if off {
            let said = format!(
                "Turned off the control of {} by itself: the Sentry USB's link was replaced several times ({why}).",
                app.car_name(car)
            );
            let details = audit_details(Some(&target("car", Some(car), "")), &said);
            app.accounts.audit().record(None, None, "car-control-changed", &details)?;
        }
        Ok(())
    })
    .await
}

/// A car is paired (again): pairing wiped the car codes on its Pi, so the slots known here are none any more. One that
/// was not paired (`first`) starts with its control off too, whatever an earlier pairing had (pairing turns nothing
/// on). The caller holds the settings' lock, and writes the audit log ([`audit`]).
pub(super) fn paired(e: &Engine, now: u64, car: &str, first: bool) -> ApiResult<Changed> {
    let before = load(e)?;
    let mut after = before.clone();
    if let Some(c) = after.cars.get_mut(car) {
        if first {
            (c.enabled, c.auto_off) = (false, None);
        }
        c.admin_cc.clear();
        c.grants.values_mut().for_each(|g| g.cc_slot = None);
    }
    save_changed(e, now, &before, &mut after, |_, _| false)?;
    Ok(Changed { before, after })
}

/// Whether anything of car control was ever kept (what can't be read counts). Asked before the settings' lock is taken:
/// where it was never set up, a change of an account waits for nothing.
fn ever_set_up(app: &AppState) -> bool {
    app.service::<Engine>().is_ok_and(|e| !matches!(e.db().setting(KEY), Ok(None)))
}

/// Before an account is made, changed or removed: a writer of the history for [`account_changed`] and
/// [`account_removed`], held through both, so that neither finds the history stopped halfway. `503 stopping`, with
/// nothing changed yet, while it stops.
pub(crate) fn account_changing(app: &AppState) -> ApiResult<Option<engine::HeldWriter>> {
    if ever_set_up(app) { app.history_writer() } else { Ok(None) }
}

/// Right after an account was made or changed (`was`: its role and cars before): what it had on cars it no longer sees
/// goes (on every car once it is no admin any more), and so do its commands under way that it may not send any more;
/// when an admin came to see cars with control on, an audit entry each and a notice for the other admins. Never fails
/// the account's change.
pub(crate) fn account_changed(app: &AppState, v: &Viewer, id: AccountId, was: Option<(Role, CarAccess)>) {
    if !ever_set_up(app) {
        return;
    }
    if let Err(e) = follow(app, v, id, was.as_ref()) {
        tracing::error!("car control: a change of an account could not be followed: {e}");
    }
    // (also when nothing was saved here: an admin needs no grant, and a role or a car lost ends what is under way)
    super::service::rights_changed(app);
}

fn follow(app: &AppState, v: &Viewer, id: AccountId, was: Option<&(Role, CarAccess)>) -> ApiResult<()> {
    let one = CHANGES.lock().unwrap_or_else(|p| p.into_inner());
    let e = app.service::<Engine>()?;
    let before = load(&e)?;
    let Some(p) = Person::of(app, id) else { return Ok(()) };
    let mut after = before.clone();
    let demoted = was.is_some_and(|(role, _)| *role == Role::Admin) && p.view.role != Role::Admin;
    for (slug, c) in &mut after.cars {
        if demoted || ids::parse_car(slug).is_some_and(|car| !p.cars.allows(car)) {
            c.grants.remove(&p.id);
            c.admin_cc.remove(&p.id);
        }
    }
    let had = |c: CarId| was.is_some_and(|(role, cars)| *role == Role::Admin && cars.allows(c));
    let on = before.cars.iter().filter(|(_, c)| c.enabled).filter_map(|(slug, _)| ids::parse_car(slug));
    let sees = |c: &CarId| p.view.role == Role::Admin && app.car_exists(*c) && p.cars.allows(*c);
    let gained: Vec<CarId> = on.filter(|c| sees(c) && !had(*c)).collect();
    for c in &gained {
        let g = Gained { car: ids::car(*c), account: p.id.clone(), at_ms: app.now() };
        after.admin_gained.retain(|o| (&o.car, &o.account) != (&g.car, &g.account));
        after.admin_gained.push(g);
    }
    let saved = save_changed(&e, app.now(), &before, &mut after, |_, _| false);
    drop(one);
    // (said in the audit log even when the notice could not be kept)
    for car in gained {
        let said = format!("{} now sees {} as an admin, and its control is on.", p.view.name, app.car_name(car));
        let target = target_of_car(&target("account", None, &p.id), Some(car));
        v.record(app, "car-control-admin-gained", Some(&target), &said)?;
    }
    saved?;
    audit(app, v, &Changed { before, after })
}

/// Right after an account was removed: its steps, grants and slots go. Never fails the removal.
pub(crate) fn account_removed(app: &AppState, v: &Viewer, id: AccountId) {
    if !ever_set_up(app) {
        return;
    }
    let account = ids::account(id);
    let f: Change = Arc::new(move |_, s| {
        s.steps.remove(&account);
        s.admin_gained.retain(|g| g.account != account);
        for c in s.cars.values_mut() {
            c.grants.remove(&account);
            c.admin_cc.remove(&account);
        }
        Ok(())
    });
    // (the steps it asked of itself go with it, which counts as less protection: the removal was confirmed in full)
    if let Err(e) = make(app, None, Level::Full, &f).and_then(|done| audit(app, v, &done)) {
        tracing::error!("car control: a removed account's grants could not be removed: {e}");
    }
}

/// For an admin: who else came to see a car of theirs with control on, in the last [`GAINED_MS`]. Whose account it is
/// is said only to an admin who may know of it.
pub(crate) fn notices(app: &AppState, v: &Viewer) -> Vec<Notice> {
    let Some(s) = app.service::<Engine>().ok().and_then(|e| load(&e).ok()) else { return Vec::new() };
    let now = app.now();
    let of = |g: &Gained| {
        let (car, id) = (ids::parse_car(&g.car)?, ids::parse_account(&g.account)?);
        if now.saturating_sub(g.at_ms) >= GAINED_MS || id == v.id() || !v.sees_existing(app, car) {
            return None;
        }
        let p = Person::of(app, id)?;
        let who = p.who(car);
        if !who.admin || !who.sees {
            return None;
        }
        let known = p.known_to(v);
        let name = if known { p.view.name.as_str() } else { "Another admin" };
        Some(Notice {
            code: "car_control_admin_gained",
            level: "warning",
            message: format!("{name} now sees {} as an admin, and its control is on.", app.car_name(car)),
            since_ms: Some(g.at_ms),
            fix_link: Some("/settings/server".into()),
            detail: Some(json!({ "car": g.car, "account": known.then_some(&g.account) })),
        })
    };
    s.admin_gained.iter().filter_map(of).collect()
}

#[cfg(all(test, feature = "testkit"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testkit::TestServer;

    /// A change confirmed with the password alone is not made once it needs the two-step code too: the settings
    /// changed between the two.
    #[tokio::test]
    async fn a_change_that_asks_for_more_by_now_is_not_made() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let e = Engine::new(db, ingest::Store::new(data.join("can"), v), engine::Options::default());
        let e2 = e.clone();
        let s = TestServer::start_with(move |b| b.service(Arc::new(e2))).await;
        let f: Change = Arc::new(|_, s| {
            s.steps.insert("a1".into(), Steps { password: true, code: false });
            Ok(())
        });
        let app = s.app.clone();
        let done = tokio::task::spawn_blocking(move || {
            // tried while the account asked for nothing: only more protection. By now it asks for the code as well,
            // which this would end
            let asked = Steps { password: false, code: true };
            let now = Control { steps: BTreeMap::from([("a1".to_string(), asked)]), ..Control::default() };
            save(&e, &now).unwrap();
            let refused = make(&app, None, Level::Password, &f).err().map(|e| (e.status, e.code));
            assert_eq!(refused, Some((409, "changed_meanwhile")));
            assert_eq!(load(&e).unwrap(), now);
            make(&app, None, Level::Full, &f).is_ok() && load(&e).unwrap() != now
        });
        assert!(done.await.unwrap());
    }
}
